//! The built-in http fetcher against an in-process server on 127.0.0.1 (no other network is ever touched), on a fake
//! clock: robots.txt, throttling and resumption, caps, content types, extraction and the fetch events.
use ks_core::discovery::config::CollectConfig;
use ks_core::discovery::store::{Dir, QueueRow, QueueState};
use ks_core::fetch::engine::{Collector, RunReport};
use ks_core::fetch::Clock;
use serde_json::Value;
use std::cell::{Cell, RefCell};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

const START: i64 = 1_800_000_000_000;

struct FakeClock {
    now: Cell<i64>,
    slept: RefCell<Vec<i64>>,
}
impl FakeClock {
    fn new() -> Rc<FakeClock> {
        Rc::new(FakeClock { now: Cell::new(START), slept: RefCell::new(vec![]) })
    }
}
impl Clock for FakeClock {
    fn now_ms(&self) -> i64 {
        self.now.get()
    }
    fn sleep_ms(&self, ms: i64) {
        self.slept.borrow_mut().push(ms);
        self.now.set(self.now.get() + ms);
    }
    fn jitter_ms(&self, _max: i64) -> i64 {
        0
    }
}

#[derive(Clone, Debug)]
struct Req {
    path: String,
    user_agent: String,
}
struct Resp {
    status: u16,
    headers: Vec<(&'static str, String)>,
    body: Vec<u8>,
    /// Send no Content-Length: the body ends when the connection closes.
    close_delimited: bool,
}
fn html(body: &str) -> Resp {
    Resp { status: 200, headers: vec![("Content-Type", "text/html; charset=utf-8".into())], body: body.as_bytes().to_vec(), close_delimited: false }
}
fn status(code: u16) -> Resp {
    Resp { status: code, headers: vec![], body: b"nope".to_vec(), close_delimited: false }
}
fn redirect(to: &str) -> Resp {
    Resp { status: 302, headers: vec![("Location", to.into())], body: vec![], close_delimited: false }
}

struct Server {
    base: String,
    log: Arc<Mutex<Vec<Req>>>,
}
impl Server {
    fn start(handler: impl Fn(&Req) -> Resp + Send + Sync + 'static) -> Server {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", l.local_addr().unwrap());
        let log = Arc::new(Mutex::new(vec![]));
        let log2 = log.clone();
        std::thread::spawn(move || {
            for conn in l.incoming() {
                let Ok(mut c) = conn else { continue };
                let mut buf = vec![];
                let mut b = [0u8; 1024];
                while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    match c.read(&mut b) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => buf.extend_from_slice(&b[..n]),
                    }
                }
                let text = String::from_utf8_lossy(&buf).to_string();
                let path = text.split_whitespace().nth(1).unwrap_or("").to_string();
                let ua = text.lines().find_map(|l| l.strip_prefix("User-Agent: ").or_else(|| l.strip_prefix("user-agent: "))).unwrap_or("").to_string();
                let req = Req { path, user_agent: ua };
                log2.lock().unwrap().push(req.clone());
                let r = handler(&req);
                let mut head = format!("HTTP/1.1 {} X\r\nConnection: close\r\n", r.status);
                for (k, v) in &r.headers {
                    head += &format!("{k}: {v}\r\n");
                }
                if !r.close_delimited {
                    head += &format!("Content-Length: {}\r\n", r.body.len());
                }
                head += "\r\n";
                let _ = c.write_all(head.as_bytes());
                let _ = c.write_all(&r.body);
            }
        });
        Server { base, log }
    }
    fn url(&self, p: &str) -> String {
        format!("{}{p}", self.base)
    }
    /// Paths requested, robots.txt left out.
    fn pages(&self) -> Vec<String> {
        self.log.lock().unwrap().iter().map(|r| r.path.clone()).filter(|p| p != "/robots.txt").collect()
    }
}

static N: AtomicUsize = AtomicUsize::new(0);
fn tmp() -> Dir {
    let p = std::env::temp_dir().join(format!("ks-collect-http-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).unwrap();
    Dir::new(&p)
}
fn cfg() -> CollectConfig {
    let mut c = CollectConfig { allow_http: true, user_agent: "ks-test-collector/1.0 (+test)".into(), ..CollectConfig::default() };
    c.rate.min_interval_secs = 5.0;
    c.rate.jitter_secs = 0.0;
    c
}
fn row(id: &str, url: String) -> QueueRow {
    QueueRow { id: id.into(), url, topic: "mem".into(), priority: 0.5, enqueued_at: "2026-12-07T00:00:00Z".into(), state: QueueState::Pending }
}
fn rows(p: PathBuf) -> Vec<Value> {
    std::fs::read_to_string(p).unwrap_or_default().lines().map(|l| serde_json::from_str(l).unwrap()).collect()
}
fn run(d: &Dir, c: &CollectConfig, clock: &Rc<FakeClock>, r: &[QueueRow]) -> RunReport {
    Collector::new(d, c, clock.clone()).unwrap().run(r, None, false).unwrap()
}

const PARA: &str = "Agent memory systems store what an agent learned so that later runs can reuse it without repeating the work, and they decide what to forget.";
fn article(title: &str) -> String {
    format!(
        r#"<html><head><title>{title}</title><meta name="author" content="Ada"><meta property="article:published_time" content="2026-11-30T09:00:00Z"></head><body><nav><a href="/">Home</a></nav><article><h1>{title}</h1><p>{PARA}</p><p>{PARA} More.</p></article></body></html>"#
    )
}
fn robots_404(req: &Req) -> Option<Resp> {
    (req.path == "/robots.txt").then(|| status(404))
}

#[test]
fn a_page_becomes_a_markdown_file_and_a_fetched_event_with_every_contract_field() {
    let s = Server::start(|r| robots_404(r).unwrap_or_else(|| html(&article("Memory notes"))));
    let (d, clock) = (tmp(), FakeClock::new());
    let rep = run(&d, &cfg(), &clock, &[row("abc123", s.url("/posts/a"))]);
    assert_eq!((rep.fetched, rep.stopped.is_none()), (1, true), "{rep:?}");

    let ev = rows(d.fetch_events());
    assert_eq!(ev.len(), 1);
    let e = ev[0].as_object().unwrap();
    let mut keys: Vec<&str> = e.keys().map(String::as_str).collect();
    keys.sort();
    assert_eq!(keys, ["at", "event", "id", "path", "sha256", "title", "url"]);
    assert_eq!((e["id"].as_str(), e["event"].as_str(), e["title"].as_str()), (Some("abc123"), Some("fetched"), Some("Memory notes")));
    assert_eq!(e["url"], s.url("/posts/a"));
    assert_eq!(e["path"], "articles/mem/abc123.md", "relative to the discovery directory");
    assert!(ks_core::discovery::clock::parse_ts(e["at"].as_str().unwrap()).is_some());

    let md = std::fs::read_to_string(d.path().join("articles/mem/abc123.md")).unwrap();
    let (fm, body) = md.strip_prefix("---\n").unwrap().split_once("\n---\n").unwrap();
    let fm: serde_yaml::Value = serde_yaml::from_str(fm).unwrap();
    assert_eq!((fm["title"].as_str(), fm["author"].as_str(), fm["published_at"].as_str(), fm["fetcher"].as_str()), (Some("Memory notes"), Some("Ada"), Some("2026-11-30T09:00:00Z"), Some("http")));
    assert_eq!(fm["url"].as_str(), Some(s.url("/posts/a").as_str()));
    assert!(fm["canonical"].as_str().unwrap().ends_with("/posts/a"));
    assert!(fm["fetched_at"].as_str().unwrap().starts_with("2027-01-1"), "fetched_at comes from the clock");
    assert_eq!(fm["sha256"].as_str(), e["sha256"].as_str());
    assert!(body.contains("# Memory notes") && body.contains(PARA) && !body.contains("Home"));
    let want = {
        use sha2::{Digest, Sha256};
        hex::encode(Sha256::digest(body.trim_start_matches('\n').trim_end_matches('\n').as_bytes()))
    };
    assert_eq!(e["sha256"].as_str(), Some(want.as_str()), "sha256 is of the Markdown body");

    let log = s.log.lock().unwrap();
    assert!(log.iter().all(|r| r.user_agent == "ks-test-collector/1.0 (+test)"), "{log:?}");
    assert_eq!(rows(d.collect_log())[0]["result"], "fetched");
}

#[test]
fn requests_to_one_host_are_spaced_by_the_interval_and_the_state_is_kept_on_disk() {
    let s = Server::start(|r| robots_404(r).unwrap_or_else(|| html(&article("T"))));
    let (d, clock) = (tmp(), FakeClock::new());
    let rep = run(&d, &cfg(), &clock, &[row("a1", s.url("/a")), row("a2", s.url("/b"))]);
    assert_eq!(rep.fetched, 2);
    assert_eq!(*clock.slept.borrow(), vec![5000, 5000], "robots → page and page → page each wait the 5 s interval");
    let state: Value = serde_json::from_str(&std::fs::read_to_string(d.collect_state()).unwrap()).unwrap();
    let host = s.base.trim_start_matches("http://");
    assert_eq!(state["hosts"][host]["requests"].as_array().unwrap().len(), 3);
}

#[test]
fn robots_disallow_is_a_recorded_skip_and_the_page_is_never_requested() {
    let s = Server::start(|r| if r.path == "/robots.txt" { html("User-agent: *\nDisallow: /private\n") } else { html(&article("T")) });
    let (d, clock) = (tmp(), FakeClock::new());
    let rep = run(&d, &cfg(), &clock, &[row("p1", s.url("/private/x")), row("p2", s.url("/public/y"))]);
    assert_eq!((rep.skipped_robots, rep.fetched), (1, 1), "{rep:?}");
    assert_eq!(s.pages(), ["/public/y"], "the disallowed path was never requested");
    let ev = rows(d.fetch_events());
    assert_eq!((ev[0]["id"].as_str(), ev[0]["event"].as_str()), (Some("p1"), Some("skipped")));
    assert!(ev[0]["reason"].as_str().unwrap().contains("/private/x"), "contract §10: skipped carries a reason: {}", ev[0]);
    let log = rows(d.collect_log());
    assert_eq!(log[0]["result"], "skipped_robots");
    assert!(log[0]["detail"].as_str().unwrap().contains("/private/x"));
    assert!(!d.path().join("articles/mem/p1.md").exists());
}

#[test]
fn robots_group_of_our_own_user_agent_applies_too() {
    let s = Server::start(|r| if r.path == "/robots.txt" { html("User-agent: ks-test-collector\nDisallow: /\n") } else { html(&article("T")) });
    let (d, clock) = (tmp(), FakeClock::new());
    let rep = run(&d, &cfg(), &clock, &[row("p1", s.url("/a"))]);
    assert_eq!(rep.skipped_robots, 1);
    assert!(s.pages().is_empty());
}

fn host_of(s: &Server) -> String {
    s.base.trim_start_matches("http://").to_string()
}
fn state(d: &Dir) -> Value {
    serde_json::from_str(&std::fs::read_to_string(d.collect_state()).unwrap()).unwrap()
}

#[test]
fn a_robots_5xx_defers_that_host_for_the_run_without_an_event_and_other_hosts_go_on() {
    let bad = Server::start(|r| if r.path == "/robots.txt" { status(503) } else { html(&article("T")) });
    let good = Server::start(|r| robots_404(r).unwrap_or_else(|| html(&article("T"))));
    let (d, clock) = (tmp(), FakeClock::new());
    let rep = run(&d, &cfg(), &clock, &[row("a1", bad.url("/a")), row("a2", bad.url("/b")), row("b1", good.url("/c"))]);
    assert_eq!((rep.fetched, rep.failed, rep.skipped_robots, rep.deferred), (1, 0, 0, 2), "{rep:?}");
    assert!(bad.pages().is_empty(), "a temporary full disallow: no page of that host is requested");
    assert_eq!(bad.log.lock().unwrap().len(), 1, "robots.txt is asked once per run, not once per row");
    let ev = rows(d.fetch_events());
    assert_eq!(ev.len(), 1, "no terminal event for the deferred rows: {ev:?}");
    assert_eq!(ev[0]["id"], "b1");
    assert!(rep.hosts_stopped[&host_of(&bad)].contains("503"), "{rep:?}");
    assert!(rep.stopped.as_deref().unwrap().contains(&host_of(&bad)));
    let st = state(&d);
    assert_eq!(st["hosts"][host_of(&bad)]["stop"]["kind"], "deferred", "the resumable state says why: {st}");
}

#[test]
fn a_network_error_is_a_deferral_of_the_host_not_a_failed_event() {
    let closed = {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let good = Server::start(|r| robots_404(r).unwrap_or_else(|| html(&article("T"))));
    let (d, clock) = (tmp(), FakeClock::new());
    let dead = format!("http://127.0.0.1:{closed}");
    let rep = run(&d, &cfg(), &clock, &[row("x1", format!("{dead}/a")), row("x2", format!("{dead}/b")), row("g1", good.url("/c"))]);
    assert_eq!((rep.fetched, rep.failed, rep.deferred), (1, 0, 2), "{rep:?}");
    let ev = rows(d.fetch_events());
    assert_eq!((ev.len(), ev[0]["id"].as_str()), (1, Some("g1")), "{ev:?}");
    assert!(rep.hosts_stopped[&format!("127.0.0.1:{closed}")].contains("request failed"), "{rep:?}");
}

#[test]
fn a_page_that_answers_with_a_connection_drop_after_robots_is_deferred_too() {
    let s = Server::start(|r| {
        robots_404(r).unwrap_or_else(|| Resp {
            status: 200,
            headers: vec![("Content-Type", "text/html".into()), ("Content-Length", "100000".into())],
            body: b"<html>short".to_vec(),
            close_delimited: true,
        })
    });
    let (d, clock) = (tmp(), FakeClock::new());
    let rep = run(&d, &cfg(), &clock, &[row("t1", s.url("/a"))]);
    assert_eq!((rep.failed, rep.deferred), (0, 1), "a body cut short is transient: {rep:?}");
    assert!(rows(d.fetch_events()).is_empty());
}

#[test]
fn a_429_backs_off_exponentially_then_stops_with_a_blocked_event_and_a_resumable_state() {
    let ok = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let ok2 = ok.clone();
    let s = Server::start(move |r| robots_404(r).unwrap_or_else(|| if ok2.load(Ordering::SeqCst) { html(&article("Back")) } else { status(429) }));
    let (d, clock) = (tmp(), FakeClock::new());
    let mut c = cfg();
    c.rate.min_interval_secs = 0.0;
    c.rate.backoff_base_secs = 10.0;
    c.rate.max_throttles = 3;
    let rep = run(&d, &c, &clock, &[row("t1", s.url("/a")), row("t2", s.url("/b"))]);
    assert_eq!((rep.blocked, rep.fetched, rep.deferred), (1, 0, 1), "the host stops at the first blocked page: {rep:?}");
    assert!(rep.stopped.is_some());
    assert_eq!(s.pages(), ["/a", "/a", "/a"], "three tries, then stop; /b (same host) was never tried");
    assert_eq!(*clock.slept.borrow(), vec![10_000, 20_000], "10 s, then 20 s");
    let ev = rows(d.fetch_events());
    assert_eq!((ev.len(), ev[0]["event"].as_str()), (1, Some("blocked")));
    let state: Value = serde_json::from_str(&std::fs::read_to_string(d.collect_state()).unwrap()).unwrap();
    let h = &state["hosts"][s.base.trim_start_matches("http://")];
    assert_eq!(h["throttles"], 3);
    assert_eq!(h["blocked_until"].as_i64().unwrap(), clock.now_ms() + 40_000, "the next backoff (40 s) is remembered");

    // a new run with a short sleep allowance does not touch the host: the wait is longer than it may sleep
    let before = s.log.lock().unwrap().len();
    ok.store(true, Ordering::SeqCst);
    let mut short = c.clone();
    short.rate.max_wait_secs = 1.0;
    let rep = run(&d, &short, &clock, &[row("t1", s.url("/a"))]);
    assert!(rep.stopped.as_deref().unwrap().contains("backoff until"), "{rep:?}");
    assert_eq!(s.log.lock().unwrap().len(), before, "no request while backed off");
    assert_eq!(rows(d.fetch_events()).len(), 1, "a resumable stop writes no event");

    // once the backoff is over the run resumes and fetches
    clock.now.set(clock.now.get() + 60_000);
    let rep = run(&d, &c, &clock, &[row("t1", s.url("/a"))]);
    assert_eq!(rep.fetched, 1, "{rep:?}");
    let state: Value = serde_json::from_str(&std::fs::read_to_string(d.collect_state()).unwrap()).unwrap();
    assert_eq!(state["hosts"][s.base.trim_start_matches("http://")]["throttles"], 0, "success ends the run of throttles");
}

#[test]
fn a_challenge_page_counts_as_a_throttle_even_with_status_200() {
    let s = Server::start(|r| robots_404(r).unwrap_or_else(|| html("<html><title>Just a moment...</title><body>Checking your browser</body></html>")));
    let (d, clock) = (tmp(), FakeClock::new());
    let mut c = cfg();
    c.rate.min_interval_secs = 0.0;
    c.rate.max_throttles = 2;
    let rep = run(&d, &c, &clock, &[row("c1", s.url("/a"))]);
    assert_eq!(rep.blocked, 1, "{rep:?}");
    assert!(!d.path().join("articles/mem/c1.md").exists());
}

#[test]
fn the_hourly_cap_stops_the_run_without_an_event() {
    let s = Server::start(|r| robots_404(r).unwrap_or_else(|| html(&article("T"))));
    let (d, clock) = (tmp(), FakeClock::new());
    let mut c = cfg();
    c.rate.min_interval_secs = 0.0;
    c.rate.per_hour = 2; // robots.txt and the first page use both
    let other = Server::start(|r| robots_404(r).unwrap_or_else(|| html(&article("T"))));
    let rep = run(&d, &c, &clock, &[row("h1", s.url("/a")), row("h2", s.url("/b")), row("h3", s.url("/c")), row("o1", other.url("/d"))]);
    assert_eq!((rep.fetched, rep.deferred, rep.items.len()), (2, 1, 4), "{rep:?}");
    assert_eq!(rep.items[1].result, "rate_stop");
    assert!(rep.hosts_stopped[&host_of(&s)].contains("hourly_cap"), "only the capped host stops: {rep:?}");
    assert!(!rep.hosts_stopped.contains_key(&host_of(&other)));
    assert_eq!(rows(d.fetch_events()).len(), 2);
    assert_eq!(s.pages(), ["/a"]);
    assert_eq!(other.pages(), ["/d"], "the other host is not starved by the cap");
    assert_eq!(state(&d)["hosts"][host_of(&s)]["stop"]["kind"], "rate_stop");
}

#[test]
fn a_permanent_403_stops_only_its_host_and_is_failed_when_it_repeats_on_the_next_run() {
    let a = Server::start(|r| robots_404(r).unwrap_or_else(|| if r.path == "/forbidden" { status(403) } else { html(&article("A")) }));
    let b = Server::start(|r| robots_404(r).unwrap_or_else(|| html(&article("B"))));
    let (d, clock) = (tmp(), FakeClock::new());
    let mut c = cfg();
    c.rate.min_interval_secs = 0.0;
    c.rate.backoff_base_secs = 10.0;
    c.rate.max_throttles = 3;
    let mut first = row("f1", a.url("/forbidden"));
    first.priority = 0.9;
    let rep = run(&d, &c, &clock, &[first.clone(), row("a2", a.url("/ok")), row("b1", b.url("/b"))]);
    assert_eq!((rep.blocked, rep.deferred, rep.fetched), (1, 1, 1), "{rep:?}");
    assert_eq!(b.pages(), ["/b"], "the other host goes on");
    assert_eq!(a.pages(), ["/forbidden", "/forbidden", "/forbidden"], "a2 waits for a later run");
    assert_eq!(state(&d)["hosts"][host_of(&a)]["stop"]["kind"], "blocked");

    // after the backoff the same URL is still 403: now it is a terminal failure, and the host's other rows go on
    clock.now.set(clock.now.get() + 2 * 3_600_000);
    let rep = run(&d, &c, &clock, &[first, row("a2", a.url("/ok"))]);
    assert_eq!((rep.failed, rep.blocked, rep.fetched), (1, 0, 1), "{rep:?}");
    assert!(rep.items[0].detail.as_deref().unwrap().contains("403"), "{rep:?}");
    let kinds: Vec<String> = rows(d.fetch_events()).iter().map(|e| format!("{}:{}", e["id"].as_str().unwrap(), e["event"].as_str().unwrap())).collect();
    assert_eq!(kinds, ["f1:blocked", "b1:fetched", "f1:failed", "a2:fetched"]);
}

#[test]
fn a_403_backs_off_like_a_429() {
    let s = Server::start(|r| robots_404(r).unwrap_or_else(|| status(403)));
    let (d, clock) = (tmp(), FakeClock::new());
    let mut c = cfg();
    c.rate.min_interval_secs = 0.0;
    c.rate.backoff_base_secs = 10.0;
    c.rate.max_throttles = 2;
    let rep = run(&d, &c, &clock, &[row("x", s.url("/a"))]);
    assert_eq!(rep.blocked, 1, "{rep:?}");
    assert_eq!(*clock.slept.borrow(), vec![10_000], "one backoff, then blocked");
}

#[test]
fn redirects_are_followed_by_hand_up_to_the_cap() {
    let s = Server::start(|r| {
        robots_404(r).unwrap_or_else(|| match r.path.as_str() {
            "/old" => redirect("/new"),
            "/new" => html(&article("Moved")),
            p if p.starts_with("/loop/") => redirect(&format!("/loop/{}", p[6..].parse::<u32>().unwrap() + 1)),
            _ => status(404),
        })
    });
    let (d, clock) = (tmp(), FakeClock::new());
    let mut c = cfg();
    c.rate.min_interval_secs = 0.0;
    c.max_redirects = 3;
    let rep = run(&d, &c, &clock, &[row("r1", s.url("/old")), row("r2", s.url("/loop/0"))]);
    assert_eq!((rep.fetched, rep.failed), (1, 1), "{rep:?}");
    let fm = std::fs::read_to_string(d.path().join("articles/mem/r1.md")).unwrap();
    assert!(fm.contains(&format!("url: \"{}\"", s.url("/old"))), "the front matter keeps the queued URL: {fm}");
    assert!(fm.contains("/new\""), "and the canonical falls back to the final URL");
    let loops: Vec<String> = s.pages().into_iter().filter(|p| p.starts_with("/loop/")).collect();
    assert_eq!(loops, ["/loop/0", "/loop/1", "/loop/2", "/loop/3"], "the cap of 3 redirects allows 4 requests");
    assert!(rep.items[1].detail.as_deref().unwrap().contains("too many redirects"));
}

#[test]
fn a_body_over_the_size_cap_is_refused_whether_or_not_the_server_says_how_long_it_is() {
    let big = "x".repeat(5000);
    let s = Server::start(move |r| {
        robots_404(r).unwrap_or_else(|| {
            let mut h = html(&big);
            h.close_delimited = r.path == "/nolen";
            h
        })
    });
    let (d, clock) = (tmp(), FakeClock::new());
    let mut c = cfg();
    c.rate.min_interval_secs = 0.0;
    c.max_bytes = 1000;
    let rep = run(&d, &c, &clock, &[row("s1", s.url("/len")), row("s2", s.url("/nolen"))]);
    assert_eq!(rep.failed, 2, "{rep:?}");
    for it in &rep.items {
        assert!(it.detail.as_deref().unwrap().contains("too large"), "{it:?}");
    }
}

#[test]
fn a_content_type_that_is_not_html_is_refused() {
    let s = Server::start(|r| robots_404(r).unwrap_or(Resp { status: 200, headers: vec![("Content-Type", "application/pdf".into())], body: b"%PDF-1.4".to_vec(), close_delimited: false }));
    let (d, clock) = (tmp(), FakeClock::new());
    let rep = run(&d, &cfg(), &clock, &[row("f1", s.url("/a.pdf"))]);
    assert_eq!(rep.failed, 1);
    assert!(rep.items[0].detail.as_deref().unwrap().contains("application/pdf"), "{rep:?}");
    assert_eq!(rows(d.fetch_events())[0]["event"], "failed");
}

#[test]
fn thin_pages_are_noise_and_login_walls_are_login_required_without_stopping_the_run() {
    let s = Server::start(|r| {
        robots_404(r).unwrap_or_else(|| match r.path.as_str() {
            "/thin" => html("<html><title>x</title><body><p>Hello</p></body></html>"),
            "/wall" => status(401),
            "/sso" => redirect("/login?next=/sso"),
            _ => html(&article("After")),
        })
    });
    let (d, clock) = (tmp(), FakeClock::new());
    let mut c = cfg();
    c.rate.min_interval_secs = 0.0;
    let rep = run(&d, &c, &clock, &[row("n1", s.url("/thin")), row("n2", s.url("/wall")), row("n3", s.url("/sso")), row("n4", s.url("/ok"))]);
    assert_eq!((rep.noise, rep.login_required, rep.fetched, rep.stopped.is_none()), (1, 2, 1, true), "{rep:?}");
    let kinds: Vec<String> = rows(d.fetch_events()).iter().map(|e| e["event"].as_str().unwrap().to_string()).collect();
    assert_eq!(kinds, ["noise", "login_required", "login_required", "fetched"]);
}

#[test]
fn plain_http_is_refused_unless_allowed_and_nothing_is_requested() {
    let s = Server::start(|_| html(&article("T")));
    let (d, clock) = (tmp(), FakeClock::new());
    let mut c = cfg();
    c.allow_http = false;
    let rep = run(&d, &c, &clock, &[row("h1", s.url("/a"))]);
    assert_eq!(rep.failed, 1);
    assert!(s.log.lock().unwrap().is_empty());
}

#[test]
fn an_id_or_topic_that_is_not_a_safe_file_name_is_a_failure_not_a_path_escape() {
    let s = Server::start(|_| html(&article("T")));
    let (d, clock) = (tmp(), FakeClock::new());
    let mut bad = row("ok1", s.url("/a"));
    bad.topic = "../../etc".into();
    let rep = run(&d, &cfg(), &clock, &[bad]);
    assert_eq!(rep.failed, 1);
    assert!(s.log.lock().unwrap().is_empty());
}

#[test]
fn dry_run_names_the_fetcher_and_touches_nothing() {
    let s = Server::start(|_| html(&article("T")));
    let (d, clock) = (tmp(), FakeClock::new());
    let rep = Collector::new(&d, &cfg(), clock).unwrap().run(&[row("a", s.url("/a"))], Some(5), true).unwrap();
    assert_eq!((rep.items[0].result.as_str(), rep.items[0].fetcher.as_str()), ("planned", "http"));
    assert!(s.log.lock().unwrap().is_empty() && !d.fetch_events().exists() && !d.collect_state().exists());
}

#[test]
fn hosts_route_to_the_first_matching_rule_and_the_rest_to_http() {
    let c = CollectConfig::parse_for_test(
        "rules:\n  - hosts: ['*.medium.com', 'towardsdatascience.com']\n    fetcher: exec\n    exec: [python3, m.py]\n  - hosts: [blog.example.com]\n    fetcher: http\n",
    );
    let (d, clock) = (tmp(), FakeClock::new());
    let col = Collector::new(&d, &c, clock).unwrap();
    use ks_core::fetch::engine::Route;
    assert_eq!(col.route("https://x.medium.com/p/1"), Route::Exec(0));
    assert_eq!(col.route("https://MEDIUM.com/p/1"), Route::Exec(0));
    assert_eq!(col.route("https://towardsdatascience.com/a"), Route::Exec(0));
    assert_eq!(col.route("https://blog.example.com/a"), Route::Http);
    assert_eq!(col.route("https://notmedium.com/a"), Route::Http);
}

/// robots.txt text: `head`, then comment filler up to `at` bytes, then `tail`.
fn big_robots(head: &str, at: usize, tail: &str) -> String {
    let mut s = head.to_string();
    while s.len() + 40 < at {
        s += "# filler filler filler filler filler\n";
    }
    s += &"#".repeat(at - s.len() - 1);
    s += "\n";
    s + tail
}
const KIB500: usize = 500 << 10;

#[test]
fn a_robots_txt_over_500_kib_keeps_the_rules_of_its_first_500_kib() {
    let txt = big_robots("User-agent: *\nDisallow: /secret\n", KIB500 + (20 << 10), "Disallow: /late\n");
    for close_delimited in [false, true] {
        let t = txt.clone();
        let s = Server::start(move |r| {
            if r.path == "/robots.txt" {
                let mut h = html(&t);
                h.close_delimited = close_delimited;
                h
            } else {
                html(&article("T"))
            }
        });
        let (d, clock) = (tmp(), FakeClock::new());
        let rep = run(&d, &cfg(), &clock, &[row("s1", s.url("/secret")), row("l1", s.url("/late")), row("o1", s.url("/ok"))]);
        assert_eq!((rep.skipped_robots, rep.fetched), (1, 2), "close_delimited {close_delimited}: {rep:?}");
        assert_eq!(s.pages(), ["/late", "/ok"], "the Disallow in the first 500 KiB holds; the one after the limit is not read");
    }
}

#[test]
fn a_rule_just_inside_500_kib_applies_and_a_line_cut_by_the_limit_is_dropped() {
    // the last full line ends just before 500 KiB; the next line ("Allow: /secret-x...") is cut by the limit, and its
    // first bytes ("Allow: /se") must not become a rule that would allow /secret
    let head = "User-agent: *\nDisallow: /s\n";
    let mut txt = big_robots(head, KIB500 - 25, "Disallow: /end\n");
    txt += "Allow: /secret-and-much-more-than-fits\n";
    assert!(txt[..KIB500].ends_with("\nAllow: /se"), "{:?}", &txt[KIB500 - 30..KIB500]);
    let s = Server::start(move |r| if r.path == "/robots.txt" { html(&txt) } else { html(&article("T")) });
    let (d, clock) = (tmp(), FakeClock::new());
    let rep = run(&d, &cfg(), &clock, &[row("e1", s.url("/end")), row("s1", s.url("/secret")), row("o1", s.url("/ok"))]);
    assert_eq!((rep.skipped_robots, rep.fetched), (2, 1), "{rep:?}");
    assert_eq!(s.pages(), ["/ok"]);
}

#[test]
fn non_public_addresses_are_refused_before_connecting_even_with_the_test_switch_on() {
    let s = Server::start(|_| html(&article("T")));
    let port = s.base.rsplit(':').next().unwrap().to_string();
    let (d, clock) = (tmp(), FakeClock::new());
    let mut c = cfg();
    c.timeout_secs = 2;
    let urls = [
        "http://10.0.0.1/x".to_string(),
        "http://169.254.169.254/latest/meta-data".into(),
        "http://192.168.1.1/x".into(),
        "http://172.16.0.1/x".into(),
        "http://100.64.0.1/x".into(),
        "http://[fe80::1]/x".into(),
        "http://[fd00::1]/x".into(),
        format!("http://[::1]:{port}/x"),
        format!("http://[::ffff:127.0.0.1]:{port}/x"),
        format!("http://127.0.0.2:{port}/x"),
        format!("http://0.0.0.0:{port}/x"),
        format!("http://[::]:{port}/x"),
        format!("http://localhost:{port}/x"),
    ];
    let rs: Vec<QueueRow> = urls.iter().enumerate().map(|(i, u)| row(&format!("p{i}"), u.clone())).collect();
    let t = std::time::Instant::now();
    let rep = run(&d, &c, &clock, &rs);
    assert_eq!((rep.failed, rep.deferred), (urls.len(), 0), "{rep:#?}");
    for it in &rep.items {
        assert!(it.detail.as_deref().unwrap().contains("not a public address"), "{it:?}");
    }
    assert!(s.log.lock().unwrap().is_empty(), "nothing reached the server through another loopback form");
    assert!(t.elapsed().as_secs() < 2, "refused before connecting, not after a timeout");
    assert!(!d.collect_state().exists() || state(&d)["hosts"].as_object().unwrap().keys().all(|k| k.contains("localhost")), "no request was booked for an IP literal");
}

#[test]
fn a_redirect_to_a_private_address_or_to_a_name_that_resolves_to_one_is_refused() {
    let port = Arc::new(Mutex::new(String::new()));
    let p2 = port.clone();
    let s = Server::start(move |r| {
        robots_404(r).unwrap_or_else(|| match r.path.as_str() {
            "/r1" => redirect(&format!("http://localhost:{}/admin", p2.lock().unwrap())),
            "/r2" => redirect("http://10.1.2.3/admin"),
            "/r3" => redirect(&format!("http://[::ffff:7f00:1]:{}/admin", p2.lock().unwrap())),
            _ => html("<html><body><article><p>INTERNAL ADMIN PAGE</p></article></body></html>"),
        })
    });
    *port.lock().unwrap() = s.base.rsplit(':').next().unwrap().to_string();
    let (d, clock) = (tmp(), FakeClock::new());
    let mut c = cfg();
    c.timeout_secs = 2;
    c.min_chars = 1;
    let rep = run(&d, &c, &clock, &[row("r1", s.url("/r1")), row("r2", s.url("/r2")), row("r3", s.url("/r3"))]);
    assert_eq!(rep.failed, 3, "{rep:#?}");
    assert!(rep.items.iter().all(|it| it.detail.as_deref().unwrap().contains("not a public address")), "{rep:#?}");
    assert!(!s.pages().contains(&"/admin".to_string()), "{:?}", s.pages());
    assert!(!d.path().join("articles").exists());
}

#[test]
fn the_loopback_test_switch_is_off_by_default_and_https_to_loopback_is_refused_without_a_connection() {
    assert!(!CollectConfig::default().allow_http);
    let (d, clock) = (tmp(), FakeClock::new());
    let mut c = cfg();
    c.allow_http = false;
    let rep = run(&d, &c, &clock, &[row("l1", "https://127.0.0.1:9/x".into())]);
    assert_eq!(rep.failed, 1, "{rep:?}");
    assert!(rep.items[0].detail.as_deref().unwrap().contains("not a public address"), "not a connection error: {rep:?}");
}

#[test]
fn a_bot_banned_by_its_own_group_stays_out_even_where_star_allows_and_encoded_paths_do_not_slip_past() {
    let s = Server::start(|r| {
        if r.path == "/robots.txt" {
            html("User-agent: ks-test-collector\nDisallow: /pub/secret\nDisallow: /~private\nDisallow: /café\n\nUser-agent: *\nAllow: /pub\nDisallow: /\n")
        } else {
            html(&article("T"))
        }
    });
    let (d, clock) = (tmp(), FakeClock::new());
    let mut c = cfg();
    c.rate.min_interval_secs = 0.0;
    let rep = run(&d, &c, &clock, &[row("a", s.url("/pub/secret/1")), row("b", s.url("/%7Eprivate/x")), row("c", s.url("/caf%C3%A9/x")), row("d", s.url("/café/y")), row("e", s.url("/open"))]);
    assert_eq!((rep.skipped_robots, rep.fetched), (4, 1), "{rep:#?}");
    assert_eq!(s.pages(), ["/open"], "our group alone applies: `*`'s Disallow: / does not");
}

#[test]
fn an_article_that_mentions_captchas_is_an_article_and_a_short_challenge_page_is_still_a_challenge() {
    let s = Server::start(|r| {
        robots_404(r).unwrap_or_else(|| match r.path.as_str() {
            "/post" => html(&format!(
                r#"<html><head><title>How CAPTCHAs work</title></head><body><article><h1>How CAPTCHAs work</h1><p>{PARA}</p><p>Sites ask you to verify you are human, often with g-recaptcha, and Cloudflare shows "Just a moment..." while it checks.</p></article><form><div class="g-recaptcha"></div></form></body></html>"#
            )),
            "/widget" => html(r#"<html><head><title>Example</title></head><body><div class="g-recaptcha" data-sitekey="x"></div><p>One moment.</p></body></html>"#),
            _ => html(r#"<html><head><title>Attention Required! | Cloudflare</title></head><body><p>Sorry, you have been blocked.</p></body></html>"#),
        })
    });
    let (d, clock) = (tmp(), FakeClock::new());
    let mut c = cfg();
    c.rate.min_interval_secs = 0.0;
    c.rate.backoff_base_secs = 1.0;
    c.rate.max_throttles = 1;
    let rep = run(&d, &c, &clock, &[row("p1", s.url("/post"))]);
    assert_eq!((rep.fetched, rep.blocked, rep.stopped.is_none()), (1, 0, true), "the words in an article are not a challenge: {rep:#?}");
    for path in ["/widget", "/cf"] {
        let (d, clock) = (tmp(), FakeClock::new());
        let rep = run(&d, &c, &clock, &[row("w1", s.url(path))]);
        assert_eq!(rep.blocked, 1, "{path}: {rep:#?}");
    }
}

#[test]
fn a_cf_mitigated_challenge_header_is_a_throttle_whatever_the_body() {
    let s = Server::start(|r| {
        robots_404(r).unwrap_or_else(|| {
            let mut h = html(&article("Looks fine"));
            h.headers.push(("cf-mitigated", "challenge".into()));
            h
        })
    });
    let (d, clock) = (tmp(), FakeClock::new());
    let mut c = cfg();
    c.rate.min_interval_secs = 0.0;
    c.rate.max_throttles = 1;
    let rep = run(&d, &c, &clock, &[row("c1", s.url("/a"))]);
    assert_eq!((rep.blocked, rep.fetched), (1, 0), "{rep:#?}");
}

#[test]
fn each_request_is_booked_on_disk_before_it_is_sent() {
    let d = tmp();
    let state_path = d.collect_state();
    let seen = Arc::new(Mutex::new(vec![]));
    let seen2 = seen.clone();
    let s = Server::start(move |r| {
        // what a crash right now would leave: the state file must already hold this request
        let st: Value = serde_json::from_str(&std::fs::read_to_string(&state_path).unwrap_or_else(|_| "{}".into())).unwrap();
        let n = st["hosts"].as_object().and_then(|h| h.values().next()).map_or(0, |h| h["requests"].as_array().unwrap().len());
        seen2.lock().unwrap().push((r.path.clone(), n));
        robots_404(r).unwrap_or_else(|| html(&article("T")))
    });
    let clock = FakeClock::new();
    let rep = run(&d, &cfg(), &clock, &[row("a", s.url("/a")), row("b", s.url("/b"))]);
    assert_eq!(rep.fetched, 2);
    assert_eq!(*seen.lock().unwrap(), [("/robots.txt".to_string(), 1), ("/a".into(), 2), ("/b".into(), 3)]);
}

#[test]
fn a_limiter_state_that_cannot_be_saved_means_no_request_is_sent() {
    let s = Server::start(|r| robots_404(r).unwrap_or_else(|| html(&article("T"))));
    let (d, clock) = (tmp(), FakeClock::new());
    std::fs::create_dir_all(d.collect_state().with_extension("json.tmp")).unwrap(); // the temporary file cannot be written
    let rep = run(&d, &cfg(), &clock, &[row("a", s.url("/a"))]);
    assert_eq!((rep.fetched, rep.items[0].result.as_str()), (0, "rate_stop"), "{rep:#?}");
    assert!(rep.items[0].detail.as_deref().unwrap().contains("cannot be saved"), "{rep:#?}");
    assert!(s.log.lock().unwrap().is_empty(), "an unrecorded request would bypass the caps next run");
    assert!(rows(d.fetch_events()).is_empty());
}

#[test]
fn every_redirect_hop_is_checked_against_the_robots_txt_of_its_own_host() {
    let b = Server::start(|r| if r.path == "/robots.txt" { html("User-agent: *\nDisallow: /x\n") } else { html(&article("B")) });
    let target = b.url("/x");
    let a = Server::start(move |r| robots_404(r).unwrap_or_else(|| if r.path == "/go" { redirect(&target) } else { html(&article("A")) }));
    let (d, clock) = (tmp(), FakeClock::new());
    let mut c = cfg();
    c.rate.min_interval_secs = 0.0;
    let rep = run(&d, &c, &clock, &[row("a1", a.url("/a")), row("g1", a.url("/go")), row("b1", b.url("/y"))]);
    assert_eq!((rep.fetched, rep.skipped_robots), (2, 1), "{rep:#?}");
    assert_eq!(rep.items[1].result, "skipped_robots", "the second hop is disallowed by B's rules, not A's: {rep:#?}");
    assert_eq!(b.pages(), ["/y"], "B's /x was never requested");
}

#[test]
fn a_robots_txt_redirect_to_a_url_that_is_not_fetched_defers_the_host() {
    let s = Server::start(|r| if r.path == "/robots.txt" { redirect("ftp://files.example/robots.txt") } else { html(&article("T")) });
    let (d, clock) = (tmp(), FakeClock::new());
    let rep = run(&d, &cfg(), &clock, &[row("a", s.url("/a"))]);
    assert_eq!(rep.deferred, 1, "{rep:#?}");
    assert!(rep.items[0].detail.as_deref().unwrap().contains("redirects to a URL that is not fetched (ftp)"), "refused before any request: {rep:#?}");
    assert!(s.pages().is_empty());
}

#[test]
fn payment_and_proxy_walls_are_login_required() {
    let s = Server::start(|r| robots_404(r).unwrap_or_else(|| status(r.path[1..].parse().unwrap())));
    let (d, clock) = (tmp(), FakeClock::new());
    let mut c = cfg();
    c.rate.min_interval_secs = 0.0;
    let rep = run(&d, &c, &clock, &[row("p402", s.url("/402")), row("p407", s.url("/407")), row("p404", s.url("/404"))]);
    let got: Vec<&str> = rep.items.iter().map(|i| i.result.as_str()).collect();
    assert_eq!(got, ["login_required", "login_required", "failed"], "{rep:#?}");
}

#[test]
fn an_id_or_topic_starting_with_a_dot_is_refused() {
    let s = Server::start(|_| html(&article("T")));
    let (d, clock) = (tmp(), FakeClock::new());
    let mut up = row("ok1", s.url("/a"));
    up.topic = "..".into();
    let rep = run(&d, &cfg(), &clock, &[up, row("..", s.url("/b")), row(".hidden", s.url("/c"))]);
    assert_eq!(rep.failed, 3, "{rep:#?}");
    assert!(rep.items.iter().all(|i| i.detail.as_deref().unwrap().contains("unsafe id or topic")));
    assert!(s.log.lock().unwrap().is_empty());
}
