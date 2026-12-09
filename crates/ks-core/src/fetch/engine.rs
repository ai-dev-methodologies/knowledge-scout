//! The collection run: pending queue rows → fetcher by host rule → article file, fetch event, log row.
use super::exec::ExecFetcher;
use super::http::HttpFetcher;
use super::{Clock, FetchRequest, Fetcher, Outcome};
use crate::discovery::canonical::{candidate_id, canonical_url};
use crate::discovery::clock::format_ts;
use crate::discovery::config::{CollectConfig, DiscoveryConfig};
use crate::discovery::store::{append_jsonl, latest_by_id, read_foreign_jsonl, read_jsonl, Dir, FetchEvent, FetchKind, QueueRow, QueueState};
use crate::{Error, Result};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

impl Dir {
    pub fn collect_state(&self) -> PathBuf {
        self.path().join("collect-state.json")
    }
    pub fn collect_log(&self) -> PathBuf {
        self.path().join("collect-log.jsonl")
    }
    pub fn collect_lock(&self) -> PathBuf {
        self.path().join("collect.lock")
    }
}

/// The queue rows `ks collect` should fetch, highest priority first (then oldest, then id). A row counts when its
/// latest state is `pending` and the latest fetch event for its id does not already settle it: `ks discover` has not
/// necessarily folded that event into the queue yet.
pub fn pending(queue: &BTreeMap<String, QueueRow>, events: &[FetchEvent]) -> Vec<QueueRow> {
    let settled = latest_by_id(events.to_vec(), |e| e.id.clone());
    let mut rows: Vec<QueueRow> = queue
        .values()
        .filter(|r| r.state == QueueState::Pending)
        .filter(|r| !settled.get(&r.id).is_some_and(|e| matches!(e.event, FetchKind::Fetched | FetchKind::Failed | FetchKind::Noise | FetchKind::Skipped)))
        .cloned()
        .collect();
    rows.sort_by(|a, b| b.priority.total_cmp(&a.priority).then_with(|| a.enqueued_at.cmp(&b.enqueued_at)).then_with(|| a.id.cmp(&b.id)));
    rows
}

/// An exclusive, non-blocking lock on `collect.lock`: one `ks collect` per directory.
pub struct CollectLock(#[allow(dead_code)] std::fs::File);

impl CollectLock {
    pub fn acquire(dir: &Dir) -> Result<CollectLock> {
        use std::os::unix::fs::OpenOptionsExt;
        use std::os::unix::io::AsRawFd;
        let p = dir.collect_lock();
        let f = std::fs::OpenOptions::new().write(true).create(true).truncate(false).mode(0o600).custom_flags(libc::O_NOFOLLOW).open(&p).map_err(|e| Error::msg(format!("{}: {e}", p.display())))?;
        if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err(Error::msg(format!("{}: another ks collect is running in this directory", p.display())));
        }
        Ok(CollectLock(f))
    }
}

/// Load what a run needs: the config and the pending rows (the topics file is not needed).
pub fn load(dir: &Dir) -> Result<(DiscoveryConfig, Vec<QueueRow>, Vec<String>)> {
    let cfg = DiscoveryConfig::load(&dir.config())?;
    let mut w = vec![];
    let queue = latest_by_id(read_jsonl(&dir.queue(), &mut w)?, |r: &QueueRow| r.id.clone());
    let events: Vec<FetchEvent> = read_foreign_jsonl(&dir.fetch_events(), &mut w)?;
    Ok((cfg, pending(&queue, &events), w))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    Http,
    Exec(usize),
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Item {
    pub id: String,
    pub url: String,
    pub fetcher: String,
    /// `fetched`, `failed`, `noise`, `login_required`, `blocked`, `skipped_robots`, `rate_stop`, `deferred` (the host
    /// is unreachable now, or stopped earlier in this run: the row stays pending), or `planned` (dry run)
    pub result: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct RunReport {
    pub considered: usize,
    pub fetched: usize,
    pub failed: usize,
    pub noise: usize,
    pub login_required: usize,
    pub skipped_robots: usize,
    pub blocked: usize,
    /// Rows left pending, without an event, because their host was unreachable or stopped earlier in the run.
    pub deferred: usize,
    /// Some rows were left for a later run (resumable): every stopped host and why, `; `-joined.
    pub stopped: Option<String>,
    /// Each host (or `exec#<rule>` fetcher) this run stopped working on, and why. Other hosts went on.
    pub hosts_stopped: BTreeMap<String, String>,
    pub items: Vec<Item>,
}

/// The run stops working on `key` (a host, or `exec#<rule>`); `kind` as in `HostStop`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stop {
    pub key: String,
    pub kind: &'static str,
    pub detail: String,
}

pub struct Collector {
    dir: Dir,
    cfg: CollectConfig,
    http: HttpFetcher,
    execs: Vec<ExecFetcher>,
    /// rule index → index in `execs`
    exec_of_rule: BTreeMap<usize, usize>,
    clock: Rc<dyn Clock>,
    /// The latest fetch event kind per id (from the file, then this run's).
    last_event: BTreeMap<String, FetchKind>,
}

fn safe_component(s: &str) -> bool {
    !s.is_empty() && !s.starts_with('.') && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

impl Collector {
    pub fn new(dir: &Dir, cfg: &CollectConfig, clock: Rc<dyn Clock>) -> Result<Collector> {
        let http = HttpFetcher::new(cfg.clone(), &dir.collect_state(), clock.clone())?;
        let (mut execs, mut exec_of_rule) = (vec![], BTreeMap::new());
        for (i, r) in cfg.rules.iter().enumerate() {
            if r.fetcher == "exec" {
                exec_of_rule.insert(i, execs.len());
                execs.push(ExecFetcher {
                    argv: r.exec.clone().unwrap_or_default(),
                    cwd: Some(r.cwd.as_ref().map(|c| dir.resolve(c)).unwrap_or_else(|| dir.path().to_path_buf())),
                    timeout: Duration::from_secs(r.timeout_secs),
                });
            }
        }
        let events: Vec<FetchEvent> = read_foreign_jsonl(&dir.fetch_events(), &mut vec![])?;
        let last_event = latest_by_id(events, |e| e.id.clone()).into_iter().map(|(id, e)| (id, e.event)).collect();
        Ok(Collector { dir: dir.clone(), cfg: cfg.clone(), http, execs, exec_of_rule, clock, last_event })
    }

    pub fn route(&self, url: &str) -> Route {
        let host = url::Url::parse(url).ok().and_then(|u| u.host_str().map(str::to_ascii_lowercase)).unwrap_or_default();
        match self.cfg.rules.iter().position(|r| r.hosts.iter().any(|p| crate::discovery::config::host_matches(p, &host))) {
            Some(i) => self.exec_of_rule.get(&i).map_or(Route::Http, |&e| Route::Exec(e)),
            None => Route::Http,
        }
    }

    pub fn http(&self) -> &HttpFetcher {
        &self.http
    }

    /// What a stop of `url`'s row applies to: its host for the http fetcher, the plugin for exec.
    pub fn stop_key(&self, url: &str) -> String {
        match self.route(url) {
            Route::Exec(i) => format!("exec#{i}"),
            Route::Http => url::Url::parse(url).map(|u| super::http::host_key(&u)).unwrap_or_default(),
        }
    }

    fn fetcher_name(&self, url: &str) -> &'static str {
        if self.route(url) == Route::Http {
            "http"
        } else {
            "exec"
        }
    }

    fn out_path(&self, row: &QueueRow) -> Option<PathBuf> {
        (safe_component(&row.id) && safe_component(&row.topic)).then(|| self.dir.resolve(&self.cfg.out).join(&row.topic).join(format!("{}.md", row.id)))
    }

    /// Fetch one row and record the result (event and log). Returns the item and, when the run should stop working on
    /// a host (or a plugin), which and why.
    pub fn collect_one(&mut self, row: &QueueRow) -> Result<(Item, Option<Stop>)> {
        let route = self.route(&row.url);
        let mut name = if route == Route::Http { "http" } else { "exec" };
        let outcome = match self.out_path(row) {
            None => Outcome::Failed(format!("unsafe id or topic for a file name ({:?}, {:?})", row.id, row.topic)),
            Some(out_path) => {
                let req = FetchRequest { id: row.id.clone(), url: row.url.clone(), topic: row.topic.clone(), out_path };
                let first = match route {
                    Route::Http => self.http.fetch(&req),
                    Route::Exec(i) => self.execs[i].fetch(&req),
                };
                match first {
                    // the http fetcher was redirected into a host a plugin owns: the plugin fetches the target
                    Outcome::Handoff(to) => match self.route(&to) {
                        Route::Exec(i) if route == Route::Http => {
                            name = "exec";
                            self.execs[i].fetch(&FetchRequest { url: to, ..req })
                        }
                        _ => Outcome::Failed(format!("handoff to {to}, which no plugin takes")),
                    },
                    o => o,
                }
            }
        };
        self.record(row, name, outcome)
    }

    fn record(&mut self, row: &QueueRow, fetcher: &str, outcome: Outcome) -> Result<(Item, Option<Stop>)> {
        let own = self.stop_key(&row.url);
        let stop = |kind: &'static str, key: &str, d: &str| Some(Stop { key: key.to_string(), kind, detail: d.to_string() });
        let at = format_ts(self.clock.now_ms() / 1000);
        let rel = |p: &Path| p.strip_prefix(self.dir.path()).unwrap_or(p).display().to_string();
        let ev = |event: FetchKind| FetchEvent { id: row.id.clone(), url: row.url.clone(), event, path: None, sha256: None, title: None, reason: None, at: at.clone() };
        let (event, result, detail, stop) = match outcome {
            Outcome::Fetched { path, sha256, title } => (Some(FetchEvent { path: Some(rel(&path)), sha256: Some(sha256), title, ..ev(FetchKind::Fetched) }), "fetched", None, None),
            Outcome::Failed(d) => (Some(ev(FetchKind::Failed)), "failed", Some(d), None),
            Outcome::Noise(d) => (Some(ev(FetchKind::Noise)), "noise", Some(d), None),
            Outcome::LoginRequired { detail, stop: s } => {
                let st = if s { stop("login_required", &own, &detail) } else { None };
                (Some(ev(FetchKind::LoginRequired)), "login_required", Some(detail), st)
            }
            // contract §10: a robots refusal is a terminal `skipped` event with its reason
            Outcome::Skipped(d) => (Some(FetchEvent { reason: Some(d.clone()), ..ev(FetchKind::Skipped) }), "skipped_robots", Some(d), None),
            // a plain 403 for this page in two runs in a row: the page is forbidden, not the host throttling us
            Outcome::Blocked { detail, forbidden: true, .. } if self.last_event.get(&row.id) == Some(&FetchKind::Blocked) => {
                (Some(ev(FetchKind::Failed)), "failed", Some(format!("{detail}; forbidden again after an earlier blocked run, so it is a failure")), None)
            }
            Outcome::Blocked { host, detail, .. } => {
                let st = stop("blocked", host.as_deref().unwrap_or(&own), &detail);
                (Some(ev(FetchKind::Blocked)), "blocked", Some(detail), st)
            }
            Outcome::RateStop { host, detail } => {
                let st = stop("rate_stop", host.as_deref().unwrap_or(&own), &detail);
                (None, "rate_stop", Some(detail), st)
            }
            Outcome::Deferred { host, detail } => {
                let st = stop("deferred", &host, &detail);
                (None, "deferred", Some(detail), st)
            }
            Outcome::Handoff(to) => (Some(ev(FetchKind::Failed)), "failed", Some(format!("unhandled handoff to {to}")), None),
        };
        if let Some(st) = &stop {
            if !st.key.starts_with("exec#") {
                self.http.note_stop(&st.key, st.kind, &st.detail);
            }
        }
        if let Some(e) = &event {
            append_jsonl(&self.dir.fetch_events(), std::slice::from_ref(e))?;
            self.last_event.insert(e.id.clone(), e.event);
        }
        append_jsonl(&self.dir.collect_log(), &[json!({"at": at, "id": row.id, "url": row.url, "fetcher": fetcher, "result": result, "detail": detail})])?;
        Ok((Item { id: row.id.clone(), url: row.url.clone(), fetcher: fetcher.into(), result: result.into(), detail }, stop))
    }

    /// Fetch up to `max` rows in order. A dry run only reports which fetcher would take each.
    pub fn run(&mut self, rows: &[QueueRow], max: Option<usize>, dry_run: bool) -> Result<RunReport> {
        let mut rep = RunReport::default();
        for row in rows.iter().take(max.unwrap_or(usize::MAX)) {
            rep.considered += 1;
            if dry_run {
                rep.items.push(Item { id: row.id.clone(), url: row.url.clone(), fetcher: self.fetcher_name(&row.url).into(), result: "planned".into(), detail: None });
                continue;
            }
            let key = self.stop_key(&row.url);
            if let Some(why) = rep.hosts_stopped.get(&key) {
                rep.deferred += 1;
                let detail = Some(format!("{key} was stopped earlier in this run: {why}"));
                rep.items.push(Item { id: row.id.clone(), url: row.url.clone(), fetcher: self.fetcher_name(&row.url).into(), result: "deferred".into(), detail });
                continue;
            }
            let (item, stop) = self.collect_one(row)?;
            match item.result.as_str() {
                "fetched" => rep.fetched += 1,
                "failed" => rep.failed += 1,
                "noise" => rep.noise += 1,
                "login_required" => rep.login_required += 1,
                "skipped_robots" => rep.skipped_robots += 1,
                "blocked" => rep.blocked += 1,
                "deferred" => rep.deferred += 1,
                _ => {}
            }
            rep.items.push(item);
            // only that host (or plugin) stops; the other hosts' rows go on in priority order
            if let Some(st) = stop {
                rep.hosts_stopped.insert(st.key, st.detail);
            }
        }
        if !rep.hosts_stopped.is_empty() {
            let why = |(k, v): (&String, &String)| if v.starts_with(k.as_str()) { v.clone() } else { format!("{k}: {v}") };
            rep.stopped = Some(rep.hosts_stopped.iter().map(why).collect::<Vec<_>>().join("; "));
        }
        Ok(rep)
    }
}

/// An id and topic for a URL fetched by hand: the queue's row when the URL is queued, else a made-up one.
pub fn adhoc_row(queue: &BTreeMap<String, QueueRow>, url: &str, now: &str) -> Result<QueueRow> {
    let canon = canonical_url(url).ok_or_else(|| Error::msg(format!("{url}: not an http(s) URL")))?;
    let id = candidate_id(&canon);
    Ok(queue.get(&id).cloned().map(|r| QueueRow { url: url.to_string(), ..r }).unwrap_or(QueueRow {
        id,
        url: url.to_string(),
        topic: "adhoc".into(),
        priority: 0.0,
        enqueued_at: now.into(),
        state: QueueState::Pending,
    }))
}

/// What `ks collect status` prints: queue counts, event counts and the limiter's view of each host.
pub fn status(dir: &Dir, now_ms: i64) -> Result<Value> {
    let mut w = vec![];
    let queue = latest_by_id(read_jsonl(&dir.queue(), &mut w)?, |r: &QueueRow| r.id.clone());
    let events: Vec<FetchEvent> = read_foreign_jsonl(&dir.fetch_events(), &mut w)?;
    let mut by_state: BTreeMap<String, usize> = BTreeMap::new();
    for r in queue.values() {
        *by_state.entry(serde_json::to_value(r.state).expect("state serializes").as_str().unwrap_or("").to_string()).or_default() += 1;
    }
    let mut by_event: BTreeMap<String, usize> = BTreeMap::new();
    for (_, e) in latest_by_id(events.clone(), |e| e.id.clone()) {
        *by_event.entry(serde_json::to_value(e.event).expect("event serializes").as_str().unwrap_or("").to_string()).or_default() += 1;
    }
    let limiter = super::limiter::Limiter::load(&dir.collect_state())?;
    let hosts: BTreeMap<&String, Value> = limiter
        .hosts
        .iter()
        .map(|(h, s)| {
            let n = |window: i64| s.requests.iter().filter(|&&t| t > now_ms - window).count();
            let until = |t: i64| (t > now_ms).then(|| format_ts(t / 1000));
            (h, json!({"requests_last_hour": n(3_600_000), "requests_last_day": n(86_400_000), "throttles_in_a_row": s.throttles, "blocked_until": until(s.blocked_until), "next_request_not_before": until(s.next_at), "stop": s.stop}))
        })
        .collect();
    Ok(json!({"pending": pending(&queue, &events).len(), "queue": by_state, "events": by_event, "hosts": hosts, "warnings": w}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: &str, priority: f64, at: &str, state: QueueState) -> QueueRow {
        QueueRow { id: id.into(), url: format!("https://e.com/{id}"), topic: "t".into(), priority, enqueued_at: at.into(), state }
    }
    fn event(id: &str, event: FetchKind) -> FetchEvent {
        FetchEvent { id: id.into(), url: format!("https://e.com/{id}"), event, path: None, sha256: None, title: None, reason: None, at: "2026-12-07T00:00:00Z".into() }
    }
    fn queue(rows: Vec<QueueRow>) -> BTreeMap<String, QueueRow> {
        latest_by_id(rows, |r| r.id.clone())
    }

    #[test]
    fn pending_rows_come_highest_priority_first_then_oldest_then_id() {
        let q = queue(vec![
            row("c", 0.5, "2026-12-02T00:00:00Z", QueueState::Pending),
            row("a", 0.9, "2026-12-03T00:00:00Z", QueueState::Pending),
            row("b", 0.5, "2026-12-01T00:00:00Z", QueueState::Pending),
            row("d", 0.5, "2026-12-01T00:00:00Z", QueueState::Pending),
        ]);
        let ids: Vec<String> = pending(&q, &[]).into_iter().map(|r| r.id).collect();
        assert_eq!(ids, ["a", "b", "d", "c"]);
    }

    #[test]
    fn the_latest_row_per_id_wins_and_only_pending_counts() {
        let q = queue(vec![
            row("a", 0.9, "t", QueueState::Pending),
            row("a", 0.9, "t", QueueState::Fetched),
            row("b", 0.1, "t", QueueState::Failed),
            row("c", 0.2, "t", QueueState::Pending),
            row("c", 0.7, "t", QueueState::Pending),
        ]);
        let p = pending(&q, &[]);
        assert_eq!(p.len(), 1);
        assert_eq!((p[0].id.as_str(), p[0].priority), ("c", 0.7));
    }

    #[test]
    fn an_id_settled_by_a_fetch_event_is_not_fetched_again_but_a_stop_event_leaves_it_pending() {
        let q = queue(vec![row("a", 0.9, "t", QueueState::Pending), row("b", 0.8, "t", QueueState::Pending), row("c", 0.7, "t", QueueState::Pending), row("d", 0.6, "t", QueueState::Pending)]);
        let ev = [event("a", FetchKind::Fetched), event("b", FetchKind::Blocked), event("c", FetchKind::Failed), event("c", FetchKind::LoginRequired), event("d", FetchKind::Noise)];
        let ids: Vec<String> = pending(&q, &ev).into_iter().map(|r| r.id).collect();
        assert_eq!(ids, ["b", "c"], "the latest event of c is a stop, so c is pending again; noise settles d");
        let failed_only = [event("a", FetchKind::Failed)];
        assert!(!pending(&q, &failed_only).iter().any(|r| r.id == "a"), "failed settles");
    }

    #[test]
    fn events_are_written_without_absent_optional_fields() {
        let line = crate::discovery::store::json_line(&event("a", FetchKind::LoginRequired));
        assert_eq!(line, r#"{"id":"a","url":"https://e.com/a","event":"login_required","at":"2026-12-07T00:00:00Z"}"#);
    }
}
