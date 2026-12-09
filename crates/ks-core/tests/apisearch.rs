//! API search provider (`brave.search`) against a fake API on 127.0.0.1 (the test-only `allow_http` switch). The real
//! API is never called: there is no key. Field names follow docs/discover-api-search.md (UNVERIFIED ones are marked there).
use ks_core::discovery::apisearch::{brave, check_endpoint, fixed_clock, status, ApiCtx, ApiSearchProvider, Clock, BRAVE_ENDPOINT};
use ks_core::discovery::canonical::{candidate_id, canonical_url};
use ks_core::discovery::clock::parse_ts;
use ks_core::discovery::config::{ApiSearchConfig, DiscoveryConfig};
use ks_core::discovery::provider::{ChannelRef, PollRequest, Provider, Stop};
use serde_json::json;
use std::collections::HashSet;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

const KEY: &str = "BSA-secret-key-0123456789";

/// (status, extra header lines, body)
type Reply = (u16, Vec<(&'static str, String)>, String);
struct Fake {
    base: String,
    /// The raw request heads, in order.
    log: Arc<Mutex<Vec<String>>>,
}

fn fake(reply: impl Fn(usize, &str) -> Reply + Send + 'static) -> Fake {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    let log = Arc::new(Mutex::new(vec![]));
    let log2 = log.clone();
    std::thread::spawn(move || {
        for c in l.incoming() {
            let Ok(mut c) = c else { continue };
            let mut buf = vec![];
            let mut b = [0u8; 1024];
            while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                match c.read(&mut b) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => buf.extend_from_slice(&b[..n]),
                }
            }
            let head = String::from_utf8_lossy(&buf).into_owned();
            let n = {
                let mut g = log2.lock().unwrap();
                g.push(head.clone());
                g.len() - 1
            };
            let (status, headers, body) = reply(n, &head);
            let extra: String = headers.iter().map(|(k, v)| format!("{k}: {v}\r\n")).collect();
            let _ = write!(c, "HTTP/1.1 {status} X\r\nConnection: close\r\nContent-Type: application/json\r\n{extra}Content-Length: {}\r\n\r\n{body}", body.len());
        }
    });
    Fake { base, log }
}

fn ok_body() -> String {
    json!({"type": "search", "query": {"original": "agent memory", "more_results_available": true}, "web": {"type": "search", "results": [
        {"title": "New <strong>agent</strong> memory", "url": "https://blog.example.com/new?utm=1", "description": "About <strong>memory</strong>.", "page_age": "2026-12-01T08:30:00", "age": "1 day ago",
         "profile": {"name": "Example Blog", "url": "https://blog.example.com", "long_name": "blog.example.com"}, "meta_url": {"hostname": "blog.example.com"}},
        {"title": "Bare", "url": "https://other.example.org/x"},
        {"title": "Old", "url": "https://blog.example.com/old/", "description": "", "page_age": "garbage"},
        {"title": "Not http", "url": "ftp://x.example.org/f"}
    ]}})
    .to_string()
}

static N: AtomicUsize = AtomicUsize::new(0);
struct Tmp(PathBuf);
impl Tmp {
    fn new() -> Tmp {
        let p = std::env::temp_dir().join(format!("ks-apisearch-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Tmp(p)
    }
    fn key(&self, mode: u32) -> PathBuf {
        let p = self.0.join("brave.key");
        std::fs::write(&p, format!("{KEY}\n")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(mode)).unwrap();
        p
    }
    fn state(&self) -> PathBuf {
        self.0.join("api-search-state.json")
    }
}
impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const NOW: &str = "2026-12-09T12:00:00Z";

fn cfg(_t: &Tmp, f: &Fake, key: PathBuf) -> ApiSearchConfig {
    ApiSearchConfig { key_file: key, endpoint: Some(format!("{}/res/v1/web/search", f.base)), per_day: 100, per_hour: 100, timeout_secs: 5, ..ApiSearchConfig::default() }
}

fn provider(t: &Tmp, c: ApiSearchConfig, seen: HashSet<String>, now: &str) -> ApiSearchProvider {
    ApiSearchProvider::new("brave", brave(), c, ApiCtx { state_path: t.state(), test_loopback: true, max_bytes: 1 << 20, seen, clock: fixed_clock(parse_ts(now).unwrap()) }).unwrap()
}

fn req(arg: &str) -> PollRequest {
    PollRequest { version: 1, op: "poll".into(), channel: ChannelRef { id: "c1".into(), kind: "brave.search".into(), arg: arg.into() }, marker: None, max_pages: 3 }
}

fn all_text(r: &impl std::fmt::Debug, t: &Tmp, f: &Fake) -> String {
    format!("{r:?}\n{}\n{}", std::fs::read_to_string(t.state()).unwrap_or_default(), f.log.lock().unwrap().len())
}

#[test]
fn results_become_items_and_the_request_follows_the_documented_shape() {
    let t = Tmp::new();
    let f = fake(|_, _| (200, vec![], ok_body()));
    let seen: HashSet<String> = [candidate_id(&canonical_url("https://blog.example.com/old").unwrap())].into();
    let mut p = provider(&t, cfg(&t, &f, t.key(0o600)), seen, NOW);
    assert!(!p.lists_newest_first(), "a search ranks by relevance");
    assert_eq!(p.unavailable(), None);
    let r = p.poll(&req("agent memory site:blog.example.com"));
    assert!(r.stop.is_none(), "{r:?}");
    assert_eq!(r.items.len(), 3, "the ftp URL is dropped");
    let a = &r.items[0];
    assert_eq!((a.url.as_str(), a.title.as_str()), ("https://blog.example.com/new?utm=1", "New agent memory"));
    assert_eq!(a.snippet.as_deref(), Some("About memory."));
    assert_eq!(a.published_at.as_deref(), Some("2026-12-01T08:30:00Z"));
    assert_eq!(a.publication.as_deref(), Some("Example Blog"));
    assert_eq!(a.author, None, "the API gives no author: never invented");
    let b = &r.items[1];
    assert_eq!((b.snippet.clone(), b.published_at.clone(), b.publication.clone(), b.author.clone()), (None, None, None, None));
    assert_eq!(r.items[2].published_at, None, "an unparseable date is null, not guessed");
    let end = r.end.unwrap();
    assert!(end.reached_marker, "a result seen before marks the incremental stop");
    assert!(end.marker.is_none(), "no position marker");
    assert_eq!((end.pages_used, end.status.as_str()), (1, "ok"));

    let log = f.log.lock().unwrap();
    assert_eq!(log.len(), 1);
    let head = &log[0];
    assert!(head.starts_with("GET /res/v1/web/search?"), "{head}");
    for want in ["q=agent+memory+site%3Ablog.example.com", "count=20", "freshness=pw", "text_decorations=false"] {
        assert!(head.contains(want) || head.contains(&want.replace('+', "%20")), "{want} in {head}");
    }
    assert!(head.to_ascii_lowercase().contains(&format!("x-subscription-token: {}", KEY.to_ascii_lowercase())));
    assert!(!head.split_once("\r\n").unwrap().0.contains(KEY), "the key is in the header only, never in the URL");
}

#[test]
fn a_poll_with_nothing_seen_does_not_reach_the_marker() {
    let t = Tmp::new();
    let f = fake(|_, _| (200, vec![], ok_body()));
    let mut p = provider(&t, cfg(&t, &f, t.key(0o600)), HashSet::new(), NOW);
    let end = p.poll(&req("q")).end.unwrap();
    assert!(!end.reached_marker);
}

#[test]
fn caps_persist_across_runs_and_the_hour_window_slides() {
    let t = Tmp::new();
    let f = fake(|_, _| (200, vec![], ok_body()));
    let key = t.key(0o600);
    let mut c = cfg(&t, &f, key);
    c.per_day = 3;
    c.per_hour = 2;
    // two polls in one run, a fresh provider (a new process) for the third
    let mut p = provider(&t, c.clone(), HashSet::new(), NOW);
    assert!(p.poll(&req("a")).stop.is_none());
    assert!(p.poll(&req("b")).stop.is_none());
    let mut p = provider(&t, c.clone(), HashSet::new(), "2026-12-09T12:10:00Z");
    let why = p.unavailable().expect("per_hour reached");
    assert!(why.contains("per_hour") && why.contains("2"), "{why}");
    assert_eq!(f.log.lock().unwrap().len(), 2, "no request was sent for a capped poll");
    // polling anyway is refused too (a caller that skips unavailable())
    let r = p.poll(&req("c"));
    assert_eq!(r.stop.as_ref().map(|s| s.0), Some(Stop::RateLimited), "{r:?}");
    assert_eq!(f.log.lock().unwrap().len(), 2);
    // an hour later the hour window is free, the day has one left
    let mut p = provider(&t, c.clone(), HashSet::new(), "2026-12-09T13:30:00Z");
    assert_eq!(p.unavailable(), None);
    assert!(p.poll(&req("c")).stop.is_none());
    let mut p = provider(&t, c.clone(), HashSet::new(), "2026-12-09T15:00:00Z");
    assert!(p.unavailable().unwrap().contains("per_day"));
    // the next UTC day starts empty
    let mut p = provider(&t, c, HashSet::new(), "2026-12-10T00:05:00Z");
    assert_eq!(p.unavailable(), None);
    let s = status("brave", &p_cfg(&t, &f), &t.state(), parse_ts("2026-12-09T15:00:00Z").unwrap());
    assert_eq!((s.used_today, s.used_hour), (3, 0));
}

fn p_cfg(t: &Tmp, f: &Fake) -> ApiSearchConfig {
    cfg(t, f, t.0.join("brave.key"))
}

#[test]
fn a_429_is_rate_limited_with_a_retry_later_and_the_provider_waits() {
    let t = Tmp::new();
    let f = fake(|_, _| {
        (
            429,
            vec![("X-RateLimit-Reset", "7, 1419704".into())],
            json!({"type": "ErrorResponse", "error": {"code": "RATE_LIMITED", "status": 429, "detail": "Request rate limit exceeded for plan"}}).to_string(),
        )
    });
    let key = t.key(0o600);
    let mut p = provider(&t, cfg(&t, &f, key.clone()), HashSet::new(), NOW);
    let r = p.poll(&req("q"));
    let (stop, detail) = r.stop.clone().unwrap();
    assert_eq!(stop, Stop::RateLimited);
    assert!(detail.contains("retry later"), "{detail}");
    assert!(r.items.is_empty());
    // the same cycle: the provider says it must wait; 5 seconds later it still does, 10 seconds later it does not
    let why = p.unavailable().expect("waiting");
    assert!(why.contains("retry later") && why.contains("2026-12-09T12:00:07Z"), "{why}");
    let mut later = provider(&t, cfg(&t, &f, key.clone()), HashSet::new(), "2026-12-09T12:00:10Z");
    assert_eq!(later.unavailable(), None);
    let s = status("brave", &cfg(&t, &f, key), &t.state(), parse_ts(NOW).unwrap());
    assert!(s.last_status.as_deref().is_some_and(|l| l.starts_with("rate_limited")), "{s:?}");
    assert_eq!(s.used_today, 1, "a refused request still counts");
}

#[test]
fn quota_and_credit_errors_wait_much_longer() {
    for (code, body) in [(429, json!({"error": {"code": "QUOTA_LIMITED", "status": 429}})), (402, json!({"error": {"code": "CREDIT_EXHAUSTED", "status": 402}}))] {
        let t = Tmp::new();
        let b = body.to_string();
        let f = fake(move |_, _| (code, vec![], b.clone()));
        let mut p = provider(&t, cfg(&t, &f, t.key(0o600)), HashSet::new(), NOW);
        let r = p.poll(&req("q"));
        assert_eq!(r.stop.as_ref().map(|s| s.0), Some(Stop::RateLimited), "{r:?}");
        assert!(r.stop.unwrap().1.contains("retry later"));
        let mut later = provider(&t, cfg(&t, &f, t.0.join("brave.key")), HashSet::new(), "2026-12-09T13:00:00Z");
        assert!(later.unavailable().unwrap().contains("retry later"), "an hour later it is still paused");
    }
}

#[test]
fn a_401_or_403_is_blocked_with_a_check_the_key_note() {
    for code in [401, 403] {
        let t = Tmp::new();
        let f = fake(move |_, _| (code, vec![], json!({"error": {"code": "SUBSCRIPTION_TOKEN_INVALID", "detail": format!("bad token {KEY}")}}).to_string()));
        let mut p = provider(&t, cfg(&t, &f, t.key(0o600)), HashSet::new(), NOW);
        let r = p.poll(&req("q"));
        let (stop, detail) = r.stop.clone().unwrap();
        assert_eq!(stop, Stop::Blocked, "{code}");
        assert!(detail.contains("check the key") && detail.contains(&code.to_string()), "{detail}");
        assert!(!all_text(&r, &t, &f).contains(KEY), "the key never appears in what is reported or stored");
    }
}

#[test]
fn other_failures_are_failed_and_never_echo_the_key() {
    let t = Tmp::new();
    let f = fake(|n, _| match n {
        0 => (500, vec![], format!("internal error for token {KEY}")),
        1 => (200, vec![], format!("not json {KEY}")),
        2 => (302, vec![("Location", "https://evil.example/steal".into())], String::new()),
        _ => (200, vec![], "x".repeat(2 << 20)),
    });
    let mut p = provider(&t, cfg(&t, &f, t.key(0o600)), HashSet::new(), NOW);
    // a body over collect.max_bytes is refused on its content-length, before it is read
    for (i, want) in ["500", "not valid JSON", "redirect", "too large: content-length"].iter().enumerate() {
        let r = p.poll(&req("q"));
        let (stop, detail) = r.stop.clone().unwrap_or_else(|| panic!("{i}: {r:?}"));
        assert_eq!(stop, Stop::Failed, "{i} {detail}");
        assert!(detail.contains(want), "{i}: {detail}");
        assert!(!all_text(&r, &t, &f).contains(KEY), "{i}: key leaked");
    }
    assert_eq!(f.log.lock().unwrap().len(), 4, "the redirect was not followed");
}

#[test]
fn a_missing_key_skips_with_a_note_and_sends_nothing() {
    let t = Tmp::new();
    let f = fake(|_, _| (200, vec![], ok_body()));
    let mut p = provider(&t, cfg(&t, &f, t.0.join("absent.key")), HashSet::new(), NOW);
    let why = p.unavailable().unwrap();
    assert!(why.contains("no key"), "{why}");
    let r = p.poll(&req("q"));
    assert!(r.items.is_empty() && r.stop.is_some());
    assert_eq!(f.log.lock().unwrap().len(), 0);
    // an empty key file is a missing key
    std::fs::write(t.0.join("absent.key"), "\n").unwrap();
    std::fs::set_permissions(t.0.join("absent.key"), std::fs::Permissions::from_mode(0o600)).unwrap();
    assert!(provider(&t, cfg(&t, &f, t.0.join("absent.key")), HashSet::new(), NOW).unavailable().unwrap().contains("no key"));
    let s = status("brave", &cfg(&t, &f, t.0.join("nope.key")), &t.state(), parse_ts(NOW).unwrap());
    assert_eq!(s.key, "missing");
}

#[test]
fn a_key_file_readable_by_others_is_refused() {
    for mode in [0o644, 0o640, 0o604, 0o660, 0o700 | 0o007] {
        let t = Tmp::new();
        let f = fake(|_, _| (200, vec![], ok_body()));
        let c = cfg(&t, &f, t.key(mode));
        let mut p = provider(&t, c.clone(), HashSet::new(), NOW);
        let why = p.unavailable().unwrap_or_else(|| panic!("mode {mode:o} must be refused"));
        assert!(why.contains("0600") && why.contains("chmod 600"), "{why}");
        assert!(!why.contains(KEY));
        assert!(p.poll(&req("q")).stop.is_some());
        assert_eq!(f.log.lock().unwrap().len(), 0);
        assert!(status("brave", &c, &t.state(), parse_ts(NOW).unwrap()).key.starts_with("refused"));
    }
    // 0400 is fine (owner only)
    let t = Tmp::new();
    let f = fake(|_, _| (200, vec![], ok_body()));
    assert_eq!(provider(&t, cfg(&t, &f, t.key(0o400)), HashSet::new(), NOW).unavailable(), None);
}

#[test]
fn the_endpoint_is_https_on_the_api_host_only() {
    assert!(check_endpoint("https://api.search.brave.com/res/v1/web/search", BRAVE_ENDPOINT, false).is_ok());
    for bad in [
        "http://api.search.brave.com/res/v1/web/search",
        "https://evil.example/res/v1/web/search",
        "https://api.search.brave.com.evil.example/res/v1/web/search",
        "https://user:pw@api.search.brave.com/res/v1/web/search",
        "https://api.search.brave.com:8443/res/v1/web/search",
        "https://api.search.brave.com/res/v1/summarizer/search",
        "https://api.search.brave.com/res/v1/web/search?q=x",
        "https://api.search.brave.com/res/v1/web/search#x",
        "http://127.0.0.1:9/res/v1/web/search",
        "ftp://api.search.brave.com/res/v1/web/search",
        "not a url",
    ] {
        assert!(check_endpoint(bad, BRAVE_ENDPOINT, false).is_err(), "{bad}");
    }
    assert!(check_endpoint("http://127.0.0.1:9/res/v1/web/search", BRAVE_ENDPOINT, true).is_ok(), "the test switch lets 127.0.0.1 through");
    for bad in ["http://127.0.0.1:9/x", "http://127.0.0.2:9/res/v1/web/search", "https://evil.example/res/v1/web/search", "http://u:p@127.0.0.1:9/res/v1/web/search"] {
        assert!(check_endpoint(bad, BRAVE_ENDPOINT, true).is_err(), "the switch opens nothing else: {bad}");
    }
    // the provider refuses to be built on a bad endpoint
    let t = Tmp::new();
    let mut c = ApiSearchConfig { key_file: t.key(0o600), endpoint: Some("https://evil.example/x".into()), ..ApiSearchConfig::default() };
    let ctx = || ApiCtx { state_path: t.state(), test_loopback: false, max_bytes: 1 << 20, seen: HashSet::new(), clock: fixed_clock(0) };
    assert!(ApiSearchProvider::new("brave", brave(), c.clone(), ctx()).is_err());
    c.endpoint = Some("http://127.0.0.1:9/res/v1/web/search".into());
    assert!(ApiSearchProvider::new("brave", brave(), c, ctx()).is_err(), "plain http needs test_loopback");
}

#[test]
fn a_query_the_api_would_refuse_is_failed_before_any_request() {
    let t = Tmp::new();
    let f = fake(|_, _| (200, vec![], ok_body()));
    let mut p = provider(&t, cfg(&t, &f, t.key(0o600)), HashSet::new(), NOW);
    for q in ["".to_string(), "x".repeat(601), vec!["w"; 76].join(" ")] {
        let r = p.poll(&req(&q));
        assert_eq!(r.stop.map(|s| s.0), Some(Stop::Failed));
    }
    assert_eq!(f.log.lock().unwrap().len(), 0);
}

#[test]
fn config_block_is_strict_and_validated() {
    let ok = DiscoveryConfig::parse("providers:\n  brave:\n    builtin: brave\n    kinds: [brave.search]\n").unwrap();
    assert!(ok.providers["brave"].api.is_none());
    let full = "providers:\n  brave:\n    builtin: brave\n    kinds: [brave.search]\n    api: {key_file: ~/k, per_day: 5, per_hour: 2, freshness: pm, count: 10, timeout_secs: 9}\n";
    let c = DiscoveryConfig::parse(full).unwrap();
    assert_eq!(c.providers["brave"].api.as_ref().unwrap().per_day, 5);
    let d = ApiSearchConfig::default();
    assert_eq!((d.key_file.to_str().unwrap(), d.freshness.as_str(), d.count), ("~/.ks/keys/brave-search.key", "pw", 20));
    for bad in [
        "api: {tyop: 1}",
        "api: {count: 0}",
        "api: {count: 21}",
        "api: {per_day: 0}",
        "api: {freshness: yesterday}",
        "api: {endpoint: 'https://evil.example/x'}",
        "api: {endpoint: 'http://127.0.0.1:1/x'}",
    ] {
        let y = format!("providers:\n  brave:\n    builtin: brave\n    kinds: [brave.search]\n    {bad}\n");
        assert!(DiscoveryConfig::parse(&y).is_err(), "{bad}");
    }
    assert!(DiscoveryConfig::parse("providers:\n  brave:\n    builtin: brave\n    kinds: [google.search]\n").is_err(), "wrong kind");
    assert!(DiscoveryConfig::parse("providers:\n  g:\n    builtin: google\n    kinds: [google.search]\n    api: {count: 5}\n").is_err());
    assert!(DiscoveryConfig::parse("providers:\n  brave:\n    builtin: brave\n    kinds: [brave.search]\n    api: {freshness: 2026-12-01to2026-12-08}\n").is_ok());
}

#[test]
fn a_clock_stepped_back_never_lets_a_cap_be_exceeded() {
    // per_hour = per_day = 1: a booking made at 12:00, then the clock steps back to 11:55
    let t = Tmp::new();
    let f = fake(|_, _| (200, vec![], ok_body()));
    let mut c = cfg(&t, &f, t.key(0o600));
    (c.per_day, c.per_hour) = (1, 1);
    assert!(provider(&t, c.clone(), HashSet::new(), NOW).poll(&req("a")).stop.is_none());
    let mut back = provider(&t, c.clone(), HashSet::new(), "2026-12-09T11:55:00Z");
    assert!(back.unavailable().is_some_and(|w| w.contains("cap reached")), "a booking dated after now still counts");
    assert_eq!(back.poll(&req("b")).stop.map(|s| s.0), Some(Stop::RateLimited));
    assert_eq!(f.log.lock().unwrap().len(), 1, "requests sent");
    // the day cap alone: a booking just after midnight, the clock back on the day before
    let t = Tmp::new();
    let f = fake(|_, _| (200, vec![], ok_body()));
    let mut c = cfg(&t, &f, t.key(0o600));
    c.per_day = 1;
    assert!(provider(&t, c.clone(), HashSet::new(), "2026-12-10T00:05:00Z").poll(&req("a")).stop.is_none());
    let mut back = provider(&t, c.clone(), HashSet::new(), "2026-12-09T22:00:00Z");
    assert!(back.unavailable().is_some_and(|w| w.contains("per_day")), "a future booking counts for today");
    assert!(back.poll(&req("b")).stop.is_some());
    assert_eq!(f.log.lock().unwrap().len(), 1, "requests sent");
    let s = status("brave", &c, &t.state(), parse_ts("2026-12-09T22:00:00Z").unwrap());
    assert_eq!((s.used_today, s.used_hour), (1, 1));
}

/// A clock the test moves.
fn moving(at: &str) -> (Clock, Arc<std::sync::atomic::AtomicI64>) {
    let t = Arc::new(std::sync::atomic::AtomicI64::new(parse_ts(at).unwrap()));
    let t2 = t.clone();
    (Arc::new(move || t2.load(Ordering::SeqCst)), t)
}

#[test]
fn a_request_is_booked_at_the_time_it_is_sent_not_when_the_run_started() {
    let t = Tmp::new();
    let f = fake(|_, _| (200, vec![], ok_body()));
    let mut c = cfg(&t, &f, t.key(0o600));
    (c.per_day, c.per_hour) = (1, 1);
    let ctx = |clock: Clock| ApiCtx { state_path: t.state(), test_loopback: true, max_bytes: 1 << 20, seen: HashSet::new(), clock };
    // the run starts at 12:00; slow providers ahead of it (or a wait for the lock) take 40 minutes
    let (clock, at) = moving(NOW);
    let mut p = ApiSearchProvider::new("brave", brave(), c.clone(), ctx(clock)).unwrap();
    at.store(parse_ts("2026-12-09T12:40:00Z").unwrap(), Ordering::SeqCst);
    assert!(p.poll(&req("a")).stop.is_none());
    // the next run, 61 minutes after the first started but 21 after the request went out: the hour is not free
    let (clock, _) = moving("2026-12-09T13:01:00Z");
    let mut next = ApiSearchProvider::new("brave", brave(), c.clone(), ctx(clock)).unwrap();
    assert!(next.unavailable().is_some_and(|w| w.contains("per_hour")), "booked at 12:40");
    assert!(next.poll(&req("b")).stop.is_some());
    assert_eq!(f.log.lock().unwrap().len(), 1, "requests sent");
    // a run that starts on one UTC day and sends on the next books the request on the day it was sent
    let t = Tmp::new();
    let mut c = cfg(&t, &f, t.key(0o600));
    c.per_day = 1;
    let ctx = |clock: Clock| ApiCtx { state_path: t.state(), test_loopback: true, max_bytes: 1 << 20, seen: HashSet::new(), clock };
    let (clock, at) = moving("2026-12-09T23:55:00Z");
    let mut p = ApiSearchProvider::new("brave", brave(), c.clone(), ctx(clock)).unwrap();
    at.store(parse_ts("2026-12-10T00:10:00Z").unwrap(), Ordering::SeqCst);
    assert!(p.poll(&req("a")).stop.is_none());
    let (clock, _) = moving("2026-12-10T05:00:00Z");
    let mut next = ApiSearchProvider::new("brave", brave(), c, ctx(clock)).unwrap();
    assert!(next.unavailable().is_some_and(|w| w.contains("per_day")), "booked on 12-10");
    assert_eq!(f.log.lock().unwrap().len(), 2, "requests sent");
}

#[test]
fn no_discovery_yaml_can_move_the_endpoint() {
    for (collect, ep) in [
        ("collect: {test_loopback: true}\n", "http://127.0.0.1:8080/res/v1/web/search"),
        ("", "https://api.search.brave.com/res/v1/summarizer/search"),
        ("", "https://api.search.brave.com:8443/res/v1/web/search"),
        ("", "https://api.search.brave.com/res/v1/web/search"),
    ] {
        let y = format!("{collect}providers:\n  brave:\n    builtin: brave\n    kinds: [brave.search]\n    api: {{endpoint: '{ep}'}}\n");
        assert!(DiscoveryConfig::parse(&y).is_err(), "{collect}{ep}");
    }
}

/// The state's temporary file, which `save` writes before it renames: a directory there makes every save fail.
fn state_tmp(t: &Tmp) -> PathBuf {
    t.0.join("api-search-state.json.tmp")
}

#[test]
fn nothing_is_sent_when_the_booking_cannot_be_saved() {
    let t = Tmp::new();
    let f = fake(|_, _| (200, vec![], ok_body()));
    let mut p = provider(&t, cfg(&t, &f, t.key(0o600)), HashSet::new(), NOW);
    std::fs::create_dir(state_tmp(&t)).unwrap();
    let r = p.poll(&req("q"));
    assert_eq!(f.log.lock().unwrap().len(), 0, "no request without a booking on disk");
    let (stop, detail) = r.stop.clone().unwrap();
    assert_eq!(stop, Stop::Blocked, "a state that cannot be written needs a person: {detail}");
    assert!(detail.contains("no request sent"), "{detail}");
    assert_eq!(r.end.as_ref().map(|e| (e.status.as_str(), e.pages_used)), Some(("not_sent", 0)), "a skip, not a poll: {r:?}");
}

#[test]
fn a_quota_pause_survives_a_state_that_cannot_be_written_after_the_send() {
    let t = Tmp::new();
    let tmp = state_tmp(&t);
    let f = fake(move |_, _| {
        // the disk fills up while the request is out
        std::fs::create_dir(&tmp).unwrap();
        (429, vec![], json!({"error": {"code": "QUOTA_LIMITED", "status": 429}}).to_string())
    });
    let key = t.key(0o600);
    let r = provider(&t, cfg(&t, &f, key.clone()), HashSet::new(), NOW).poll(&req("q"));
    let (stop, detail) = r.stop.unwrap();
    assert_eq!(stop, Stop::RateLimited);
    assert!(detail.contains("cannot be saved"), "the lost note is reported: {detail}");
    std::fs::remove_dir(state_tmp(&t)).unwrap();
    // the disk is fine again an hour later: still paused, nothing sent
    let mut later = provider(&t, cfg(&t, &f, key), HashSet::new(), "2026-12-09T13:00:00Z");
    assert!(later.unavailable().is_some_and(|w| w.contains("not recorded")), "fail closed");
    assert!(later.poll(&req("q")).stop.is_some());
    assert_eq!(f.log.lock().unwrap().len(), 1, "requests sent");
}

#[test]
fn the_state_is_written_owner_only_and_never_through_a_symlink() {
    let t = Tmp::new();
    let f = fake(|_, _| (200, vec![], ok_body()));
    let victim = t.0.join("victim.txt");
    std::fs::write(&victim, "keep me").unwrap();
    std::os::unix::fs::symlink(&victim, state_tmp(&t)).unwrap();
    let r = provider(&t, cfg(&t, &f, t.key(0o600)), HashSet::new(), NOW).poll(&req("q"));
    assert!(r.stop.is_none(), "{r:?}");
    assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep me");
    let md = std::fs::symlink_metadata(t.state()).unwrap();
    assert!(md.is_file());
    assert_eq!(md.permissions().mode() & 0o777, 0o600);
}

fn odd(c: char) -> bool {
    c.is_control() || matches!(c, '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{2028}' | '\u{2029}')
}

#[test]
fn mapped_text_is_plain_and_bounded_and_dates_are_rfc3339_and_not_far_ahead() {
    let t = Tmp::new();
    let body = json!({"web": {"results": [
        {"title": "&lt;script&gt;alert(1)&lt;/script&gt; T\u{1b}[31mRED\u{7}\u{202e}evil", "url": "https://a.example.com/1", "description": "&amp;lt;img src=x onerror=alert(1)&amp;gt; <b>bold</b>", "page_age": "2026-12-01"},
        {"title": "x".repeat(5000), "url": "https://a.example.com/2", "description": "y".repeat(500_000), "page_age": "2026-12-01 08:00:00"},
        {"title": "Far ahead", "url": "https://a.example.com/3", "page_age": "9999-12-31T00:00:00"},
        {"title": "A few hours ahead", "url": "https://a.example.com/4", "page_age": "2026-12-09T20:00:00"}
    ]}})
    .to_string();
    let f = fake(move |_, _| (200, vec![], body.clone()));
    let r = provider(&t, cfg(&t, &f, t.key(0o600)), HashSet::new(), NOW).poll(&req("q"));
    let it = &r.items;
    assert_eq!(it.len(), 4, "{r:?}");
    for i in it {
        for s in [Some(&i.title), i.snippet.as_ref(), i.publication.as_ref()].into_iter().flatten() {
            assert!(!s.contains('<') && !s.contains('>') && !s.chars().any(odd), "markup or control characters: {s:?}");
        }
    }
    assert!(it[0].title.contains("evil") && it[0].snippet.as_deref().is_some_and(|s| s.contains("bold")), "{:?}", it[0]);
    assert!(it[1].title.chars().count() <= 300 && it[1].snippet.as_ref().unwrap().chars().count() <= 1000, "bounded");
    let dates: Vec<Option<&str>> = it.iter().map(|i| i.published_at.as_deref()).collect();
    assert_eq!(dates, [Some("2026-12-01T00:00:00Z"), Some("2026-12-01T08:00:00Z"), None, Some("2026-12-09T20:00:00Z")]);
}

#[test]
fn a_key_file_is_read_once_never_through_a_symlink_and_must_be_short() {
    let t = Tmp::new();
    let f = fake(|_, _| (200, vec![], ok_body()));
    let real = t.key(0o600);
    let link = t.0.join("link.key");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let why = provider(&t, cfg(&t, &f, link), HashSet::new(), NOW).unavailable().expect("a symlink is refused");
    assert!(why.needs_person && why.contains("symlink"), "{why}");
    // a directory is not a key file
    let dir = t.0.join("dir.key");
    std::fs::create_dir(&dir).unwrap();
    assert!(provider(&t, cfg(&t, &f, dir), HashSet::new(), NOW).unavailable().is_some_and(|w| w.contains("not a regular file")));
    // one line of at most 256 characters
    for (len, ok) in [(256, true), (257, false)] {
        std::fs::write(&real, "k".repeat(len)).unwrap();
        assert_eq!(provider(&t, cfg(&t, &f, real.clone()), HashSet::new(), NOW).unavailable().is_none(), ok, "{len}");
    }
    assert_eq!(f.log.lock().unwrap().len(), 0);
}

#[test]
fn api_error_details_are_never_stored_only_a_short_code() {
    let lower = KEY.to_ascii_lowercase();
    let enc = KEY.replace('-', "%2D");
    let t = Tmp::new();
    let (l2, e2) = (lower.clone(), enc.clone());
    let f = fake(move |n, _| match n {
        0 => (500, vec![], json!({"error": {"code": "INTERNAL", "detail": format!("token {l2}")}}).to_string()),
        1 => (401, vec![], json!({"error": {"code": "SUBSCRIPTION_TOKEN_INVALID", "detail": format!("token {e2}")}}).to_string()),
        _ => (422, vec![], json!({"error": {"code": format!("<b>{l2}</b>"), "detail": "x"}}).to_string()),
    });
    let key = t.key(0o600);
    for want in ["INTERNAL", "SUBSCRIPTION_TOKEN_INVALID", "422"] {
        let r = provider(&t, cfg(&t, &f, key.clone()), HashSet::new(), NOW).poll(&req("q"));
        let text = all_text(&r, &t, &f);
        assert!(r.stop.as_ref().unwrap().1.contains(want), "{r:?}");
        assert!(!text.contains(&lower) && !text.contains(&enc) && !text.contains("<b>"), "{text}");
    }
}

#[test]
fn a_request_that_was_sent_counts_one_page_even_when_it_failed() {
    let t = Tmp::new();
    let f = fake(|_, _| (500, vec![], String::new()));
    let r = provider(&t, cfg(&t, &f, t.key(0o600)), HashSet::new(), NOW).poll(&req("q"));
    assert_eq!(r.stop.as_ref().map(|s| s.0), Some(Stop::Failed));
    assert_eq!(r.end.map(|e| e.pages_used), Some(1), "the API counted it");
}

#[test]
fn freshness_ranges_are_real_dates_in_order_and_api_is_only_for_brave() {
    let y = |api: &str| format!("providers:\n  brave:\n    builtin: brave\n    kinds: [brave.search]\n    api: {{{api}}}\n");
    for bad in ["freshness: 2026-99-99to0000-00-00", "freshness: 2026-12-08to2026-12-01", "freshness: 2026-02-30to2026-03-01"] {
        assert!(DiscoveryConfig::parse(&y(bad)).is_err(), "{bad}");
    }
    assert!(DiscoveryConfig::parse(&y("freshness: 2026-12-01to2026-12-01")).is_ok());
    assert!(DiscoveryConfig::parse("providers:\n  x:\n    exec: [/usr/bin/true]\n    kinds: [medium.tag]\n    api: {count: 5}\n").is_err(), "api: on an exec provider");
}

#[test]
fn a_rate_limit_reset_is_bounded_to_an_hour_whatever_the_api_says() {
    for reset in ["999999999999", "9223372036854775807"] {
        let t = Tmp::new();
        let f = fake(move |_, _| (429, vec![("X-RateLimit-Reset", reset.to_string())], json!({"error": {"code": "RATE_LIMITED"}}).to_string()));
        let key = t.key(0o600);
        let r = provider(&t, cfg(&t, &f, key.clone()), HashSet::new(), NOW).poll(&req("q"));
        assert_eq!(r.stop.map(|s| s.0), Some(Stop::RateLimited));
        assert!(provider(&t, cfg(&t, &f, key.clone()), HashSet::new(), "2026-12-09T12:59:59Z").unavailable().is_some(), "{reset}: paused for the hour");
        assert_eq!(provider(&t, cfg(&t, &f, key), HashSet::new(), "2026-12-09T13:00:01Z").unavailable(), None, "{reset}: never longer than an hour");
    }
}

#[test]
fn a_quota_answer_pauses_twelve_hours() {
    let t = Tmp::new();
    let f = fake(|_, _| (429, vec![], json!({"error": {"code": "QUOTA_LIMITED"}}).to_string()));
    let key = t.key(0o600);
    provider(&t, cfg(&t, &f, key.clone()), HashSet::new(), NOW).poll(&req("q"));
    let at = |now: &str| provider(&t, cfg(&t, &f, key.clone()), HashSet::new(), now).unavailable();
    assert!(at("2026-12-09T23:59:00Z").is_some_and(|w| w.contains("2026-12-10T00:00:00Z")), "still paused just before 12 h");
    assert_eq!(at("2026-12-10T00:00:01Z"), None);
}

#[test]
fn an_error_body_over_64_kib_is_not_read() {
    let t = Tmp::new();
    // a quota code after 100 KiB of padding: never reached, so the answer is a plain 429
    let body = json!({"pad": "x".repeat(100 << 10), "error": {"code": "QUOTA_LIMITED"}}).to_string();
    let f = fake(move |_, _| (429, vec![], body.clone()));
    let r = provider(&t, cfg(&t, &f, t.key(0o600)), HashSet::new(), NOW).poll(&req("q"));
    let detail = r.stop.unwrap().1;
    assert!(detail.contains("rate limited") && !detail.contains("QUOTA"), "{detail}");
}
