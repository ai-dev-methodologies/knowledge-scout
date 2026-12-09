//! One poll cycle: plan → providers → selection → queue, and the fetch events that come back from the collector.
//!
//! Write order is what makes a crash safe: candidates, decisions and queue rows are appended before the channel rows
//! that move the markers. A cycle killed in between lists the same articles again next time, and they are dropped
//! as duplicates; it never skips past articles it did not record. A cycle killed between the candidates and the
//! decisions or queue rows is completed by `recover` at the start of the next command.
use super::calibrate;
use super::clock::{format_ts, Ts};
use super::digest::queue_effect;
use super::novelty::Novelty;
use super::provider::{ChannelRef, PollRequest, Provider, Skip, Stop};
use super::schedule::{self, after_poll, plan_available, truncate_at_marker, PollOutcome};
use super::select::{select, Incoming};
use super::store::{append_jsonl, latest_by_id, Band, By, CalibrationRow, ChannelRow, Decision, DecisionRow, Dir, FetchKind, Lock, PollRow, QueueRow, QueueState, State};
use crate::Result;
use serde::Serialize;
use std::collections::{BTreeMap, HashSet};

/// The providers of this run, by the channel kinds they serve.
#[derive(Default)]
pub struct ProviderSet {
    entries: Vec<(String, Vec<String>, Box<dyn Provider>)>,
}

impl ProviderSet {
    pub fn add(&mut self, name: &str, kinds: &[&str], p: Box<dyn Provider>) {
        self.entries.push((name.to_string(), kinds.iter().map(|k| k.to_string()).collect(), p));
    }

    /// Every channel kind some provider serves.
    pub fn kinds(&self) -> HashSet<String> {
        self.entries.iter().flat_map(|e| e.1.iter().cloned()).collect()
    }

    /// The kinds whose provider cannot poll now (`Provider::unavailable`), with the provider and why.
    pub fn unavailable_kinds(&mut self) -> BTreeMap<String, (String, Skip)> {
        let mut out = BTreeMap::new();
        for (name, kinds, p) in &mut self.entries {
            if let Some(why) = p.unavailable() {
                out.extend(kinds.iter().map(|k| (k.clone(), (name.clone(), why.clone()))));
            }
        }
        out
    }

    fn get(&mut self, kind: &str) -> Option<(&str, &mut Box<dyn Provider>)> {
        self.entries.iter_mut().find(|e| e.1.iter().any(|k| k == kind)).map(|e| (e.0.as_str(), &mut e.2))
    }
}

/// Queue rows to append for the collector's events.
#[derive(Debug, Clone, Default)]
pub struct Ingest {
    pub queue: Vec<QueueRow>,
    /// Events for ids that are not in the queue.
    pub unknown: usize,
    /// Ids whose latest event says the collector stopped (signed out or blocked).
    pub collector_stops: usize,
}

/// The queue state each id's latest fetch event implies. `skipped` (not fetched on purpose) is terminal and no failure. `login_required` and `blocked` mean the collector stopped
/// before the article: it stays pending. Idempotent: an event already reflected in the queue adds nothing.
pub fn ingest_fetch_events(st: &State) -> Ingest {
    let mut out = Ingest::default();
    for (id, ev) in latest_by_id(st.events.clone(), |e| e.id.clone()) {
        let Some(q) = st.queue.get(&id) else {
            out.unknown += 1;
            continue;
        };
        let state = match ev.event {
            FetchKind::Fetched => QueueState::Fetched,
            FetchKind::Failed => QueueState::Failed,
            FetchKind::Noise => QueueState::Noise,
            FetchKind::Skipped => QueueState::Skipped,
            FetchKind::LoginRequired | FetchKind::Blocked => {
                out.collector_stops += 1;
                continue;
            }
        };
        if q.state != state {
            out.queue.push(QueueRow { state, ..q.clone() });
        }
    }
    out
}

#[derive(Debug, Clone, Serialize)]
pub struct Polled {
    pub channel: String,
    pub provider: String,
    pub status: String,
    pub items: u64,
    pub new_items: u64,
    pub pages_used: u32,
    pub reached_marker: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct Stopped {
    pub provider: String,
    pub channel: String,
    pub status: String,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct PollReport {
    pub polled: Vec<Polled>,
    /// Providers that stopped this cycle; their remaining channels wait for the next one.
    pub stopped: Vec<Stopped>,
    /// Chosen channels that were not polled, and why.
    pub not_polled: Vec<(String, String)>,
    pub accepted: usize,
    pub review: usize,
    pub rejected: usize,
    pub dropped: BTreeMap<String, u64>,
    /// Decision and queue rows a killed run left out, written at the start of this cycle (see `recover`).
    pub recovered: usize,
    pub queue_updates_from_fetch_events: usize,
    pub calibration: Option<CalibrationRow>,
    pub new_channels: Vec<String>,
    pub promoted_channels: Vec<String>,
    pub retirement_proposals: Vec<schedule::Proposal>,
    pub new_topic_signals: Vec<schedule::Signal>,
}

impl PollReport {
    /// A skipped channel: noted, and a skip that needs a person stops the provider as `blocked` (once per provider).
    fn skip(&mut self, provider: &str, channel: &str, why: &Skip) {
        self.not_polled.push((channel.to_string(), format!("skipped: {why}")));
        if why.needs_person && !self.stopped.iter().any(|s| s.provider == provider) {
            self.stopped.push(Stopped { provider: provider.to_string(), channel: channel.to_string(), status: Stop::Blocked.as_str().into(), detail: why.note.clone() });
        }
    }

    /// A provider needs a person (blocked or signed out).
    pub fn needs_human(&self) -> bool {
        self.stopped.iter().any(|s| s.status == Stop::Blocked.as_str())
    }
}

/// Insert rows into `st` and append them to `path`.
fn put_channels(dir: &Dir, st: &mut State, rows: Vec<ChannelRow>) -> Result<()> {
    append_jsonl(&dir.channels(), &rows)?;
    for r in rows {
        st.channels.insert(r.id.clone(), r);
    }
    Ok(())
}

/// What one channel's poll left for after the selection.
struct Pending {
    channel: ChannelRow,
    provider: String,
    items: u64,
    pages_used: u32,
    marker: Option<super::store::Marker>,
    reached_marker: bool,
    status: String,
    detail: Option<String>,
}

/// Run one cycle on `dir` and append its rows. Holds the directory lock throughout.
pub fn poll(dir: &Dir, providers: &mut ProviderSet, novelty: &mut dyn Novelty, now: Ts, max_channels: Option<usize>) -> Result<PollReport> {
    let _lock = Lock::acquire(dir)?;
    let mut st = State::load(dir)?;
    let mut report = PollReport::default();
    let rec = recover_and_write(dir, &mut st, now)?;
    report.recovered = rec.decisions.len() + rec.queue.len();

    // what the collector reported since the last cycle, then calibration, then the channel table
    let ing = ingest_fetch_events(&st);
    append_jsonl(&dir.queue(), &ing.queue)?;
    report.queue_updates_from_fetch_events = ing.queue.len();
    for q in ing.queue {
        st.queue.insert(q.id.clone(), q);
    }
    if let Some(row) = calibrate::adjust(&st, now) {
        append_jsonl(&dir.calibration(), std::slice::from_ref(&row))?;
        st.calibration.push(row.clone());
        report.calibration = Some(row);
    }
    let seeds = schedule::missing_seed_channels(&st);
    put_channels(dir, &mut st, seeds)?;
    let counted = schedule::recount(&st);
    put_channels(dir, &mut st, counted)?;

    // plan and poll
    let cfg = st.config.scheduler.clone();
    // a provider that cannot poll (no key, a cap, a pause) is asked first: its channels take no pages and no slots
    let unavailable = providers.unavailable_kinds();
    if providers.kinds().is_empty() {
        report.not_polled.push(("-".into(), "no provider enabled: nothing was requested. Enable one in discovery.yaml (providers:) and add a channel in topics.yaml".into()));
    }
    let p = plan_available(&st, now, &providers.kinds(), &unavailable.iter().map(|(k, (_, why))| (k.clone(), why.note.clone())).collect());
    let mut left = p.budget.remaining;
    // the plan's choice, made again as the run goes: pages are reserved only for channels that are really polled, so
    // a channel skipped or stopped mid-run hands its pages to the next channel that fits (as the plan would have)
    let mut reserve = f64::from(p.budget.remaining);
    let mut taken = 0usize;
    let mut stopped: HashSet<String> = HashSet::new();
    let mut incoming: Vec<Incoming> = vec![];
    let mut pending: Vec<Pending> = vec![];
    for e in &p.entries {
        if let Some((name, why)) = unavailable.get(&e.kind) {
            report.skip(name, &e.channel, why);
            continue;
        }
        if e.pages > reserve || taken >= max_channels.unwrap_or(usize::MAX) {
            continue;
        }
        let Some(ch) = st.channels.get(&e.channel).cloned() else { continue };
        let Some((name, provider)) = providers.get(&ch.kind) else { continue };
        let name = name.to_string();
        if stopped.contains(&name) {
            report.not_polled.push((ch.id.clone(), format!("provider {name} stopped earlier in this cycle")));
            continue;
        }
        if let Some(why) = provider.unavailable() {
            if why.needs_person {
                stopped.insert(name.clone());
            }
            report.skip(&name, &ch.id, &why);
            continue;
        }
        reserve -= e.pages;
        taken += 1;
        let max_pages = cfg.max_pages_per_poll.min(left);
        if max_pages == 0 {
            report.not_polled.push((ch.id.clone(), "no discovery pages left today".into()));
            continue;
        }
        let req = PollRequest { version: 1, op: "poll".into(), channel: ChannelRef { id: ch.id.clone(), kind: ch.kind.clone(), arg: ch.arg.clone() }, marker: ch.marker.clone(), max_pages };
        let res = provider.poll(&req);
        if res.is_not_sent() {
            // nothing was sent: a skip, not a poll; the pages and the slot go to the next channel
            let (s, note) = res.stop.unwrap_or((Stop::RateLimited, "not sent".into()));
            stopped.insert(name.clone());
            report.skip(&name, &ch.id, &Skip { note: format!("{name}: {note}"), needs_person: s == Stop::Blocked });
            reserve += e.pages;
            taken -= 1;
            continue;
        }
        let newest_first = provider.lists_newest_first();
        // a provider that stopped without a poll_end but listed items did load pages: count the most it may have
        let pages_used = res.end.as_ref().map_or(if res.items.is_empty() { 0 } else { max_pages }, |e| e.pages_used);
        left = left.saturating_sub(pages_used);
        // the marker is enforced here too: nothing at or below it is new (in a list that is newest first)
        let (kept, reached) = if newest_first { truncate_at_marker(res.items, ch.marker.as_ref()) } else { (res.items, false) };
        let reached_marker = reached || res.end.as_ref().is_some_and(|e| e.reached_marker);
        let (status, detail) = match &res.stop {
            Some((s, d)) => {
                stopped.insert(name.clone());
                report.stopped.push(Stopped { provider: name.clone(), channel: ch.id.clone(), status: s.as_str().into(), detail: d.clone() });
                (s.as_str().to_string(), Some(d.clone()))
            }
            None => ("ok".to_string(), res.end.as_ref().and_then(|e| e.detail.clone()).filter(|d| !d.is_empty())),
        };
        pending.push(Pending {
            provider: name,
            items: kept.len() as u64,
            pages_used,
            marker: if res.stop.is_none() && newest_first { res.end.and_then(|e| e.marker) } else { None },
            reached_marker,
            status,
            detail,
            channel: ch.clone(),
        });
        incoming.extend(kept.into_iter().map(|item| Incoming { channel: ch.id.clone(), topic: ch.topic.clone(), item }));
    }

    // select, then record: candidates, decisions and queue first, channel markers last
    let sel = select(&st, &incoming, novelty, now);
    append_jsonl(&dir.candidates(), &sel.candidates)?;
    append_jsonl(&dir.decisions(), &sel.decisions)?;
    append_jsonl(&dir.queue(), &sel.queue)?;
    for c in &sel.candidates {
        match c.band {
            Band::Accept => report.accepted += 1,
            Band::Review => report.review += 1,
            Band::Reject => report.rejected += 1,
        }
        st.candidates.insert(c.id.clone(), c.clone());
    }
    st.decisions.extend(sel.decisions.iter().cloned());
    for q in &sel.queue {
        st.queue.insert(q.id.clone(), q.clone());
    }
    report.dropped = sel.dropped.clone();

    let poll_id = format!("p-{now}");
    let mut polls = vec![];
    for pd in pending {
        let new_items = sel.new_per_channel.get(&pd.channel.id).copied().unwrap_or(0);
        let ok = pd.status == "ok";
        let next = after_poll(&pd.channel, &PollOutcome { items: pd.items, new_items, pages_used: pd.pages_used, marker: pd.marker, ok }, now, &cfg);
        st.channels.insert(next.id.clone(), next);
        polls.push(PollRow {
            poll_id: poll_id.clone(),
            at: super::clock::format_ts(now),
            channel: pd.channel.id.clone(),
            provider: pd.provider.clone(),
            status: pd.status.clone(),
            pages_used: pd.pages_used,
            items: pd.items,
            new_items,
            reached_marker: pd.reached_marker,
            detail: pd.detail,
        });
        report.polled.push(Polled { channel: pd.channel.id, provider: pd.provider, status: pd.status, items: pd.items, new_items, pages_used: pd.pages_used, reached_marker: pd.reached_marker });
    }
    // the polled channels with their new counts, in one row each
    let recounted: BTreeMap<String, ChannelRow> = schedule::recount(&st).into_iter().map(|c| (c.id.clone(), c)).collect();
    let touched: Vec<ChannelRow> =
        st.channels.values().filter(|c| recounted.contains_key(&c.id) || polls.iter().any(|p| p.channel == c.id)).map(|c| recounted.get(&c.id).cloned().unwrap_or_else(|| c.clone())).collect();
    put_channels(dir, &mut st, touched)?;
    append_jsonl(&dir.polls(), &polls)?;

    // let the channel table follow what was accepted
    let promoted = schedule::promotions(&st);
    report.promoted_channels = promoted.iter().map(|c| c.id.clone()).collect();
    put_channels(dir, &mut st, promoted)?;
    let expanded = schedule::expansions(&st, providers.kinds().contains(&cfg.expand_kind));
    report.new_channels = expanded.iter().map(|c| c.id.clone()).collect();
    put_channels(dir, &mut st, expanded)?;
    report.retirement_proposals = schedule::retirement_proposals(&st);
    report.new_topic_signals = schedule::new_topic_signals(&st, now);
    Ok(report)
}

/// What `recover` adds.
#[derive(Debug, Clone, Default)]
pub struct Recovered {
    pub decisions: Vec<DecisionRow>,
    pub queue: Vec<QueueRow>,
}

/// The rows a run killed between its appends left out, derived from what it did write; added to `st` and returned.
///
/// A cycle appends candidates, then decisions, then queue rows, and `ks discover decide` decisions, then queue rows.
/// Killed in between, the candidate is already known (the next listing drops it as a duplicate) but its decision or
/// queue row is missing. So: a candidate in the accept or reject band with no decision at all gets the auto decision
/// its band stands for, and the queue row each final decision implies (as a person's decision would set it) is added
/// where it is missing. The review band needs nothing: a review candidate without a decision is in the digest.
/// A consistent directory recovers nothing.
pub fn recover(st: &mut State, now: Ts) -> Recovered {
    let mut out = Recovered::default();
    let decided: HashSet<&str> = st.decisions.iter().map(|d| d.id.as_str()).collect();
    for c in st.candidates.values().filter(|c| !decided.contains(c.id.as_str())) {
        let decision = match c.band {
            Band::Accept => Decision::Accept,
            Band::Reject => Decision::Reject,
            Band::Review => continue,
        };
        let reason = format!("{}; recorded later: the run that selected it stopped before writing this decision", c.reason);
        out.decisions.push(DecisionRow { id: c.id.clone(), decision, by: By::Auto, reason, score: c.score.map(|s| s.s), digest_id: None, at: format_ts(now) });
    }
    st.decisions.extend(out.decisions.iter().cloned());
    out.queue = st.final_decisions().into_iter().filter_map(|(id, d)| queue_effect(st, st.candidates.get(id)?, d.decision, now)).collect();
    for q in &out.queue {
        st.queue.insert(q.id.clone(), q.clone());
    }
    out
}

/// `recover`, with its rows appended (decisions first). Call it holding the directory lock.
pub fn recover_and_write(dir: &Dir, st: &mut State, now: Ts) -> Result<Recovered> {
    let rec = recover(st, now);
    append_jsonl(&dir.decisions(), &rec.decisions)?;
    append_jsonl(&dir.queue(), &rec.queue)?;
    Ok(rec)
}
