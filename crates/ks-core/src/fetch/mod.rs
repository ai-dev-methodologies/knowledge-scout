//! `ks collect`: fetch what discovery queued (design §12).
//!
//! ```text
//! D/queue.jsonl (pending, highest priority first) ─▶ engine ─▶ fetcher by host rule
//!    ├─ http  (built in): robots.txt, persistent per-host limiter, caps, extraction ─▶ <out>/<topic>/<id>.md
//!    └─ exec  (plugin):   one JSON request on stdin, one JSON result on stdout (docs/collect.md)
//! ─▶ D/fetch-events.jsonl (event contract: docs/collect.md)   D/collect-log.jsonl (why, for people)   D/collect-state.json (limiter)
//! ```
//! Only one `ks collect` runs per directory (a lock file), so no host is ever requested twice at once.
pub mod addr;
pub mod engine;
pub mod exec;
pub mod extract;
pub mod http;
pub mod limiter;
pub mod robots;

use std::path::PathBuf;

/// What one URL needs from a fetcher.
#[derive(Debug, Clone)]
pub struct FetchRequest {
    pub id: String,
    pub url: String,
    pub topic: String,
    /// Where the article goes: `<out>/<topic>/<id>.md` (absolute).
    pub out_path: PathBuf,
}

/// How a fetch ended. The engine turns it into a fetch event and decides whether the run goes on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Fetched {
        path: PathBuf,
        sha256: String,
        title: Option<String>,
    },
    Failed(String),
    /// Fetched but not an article (too little text).
    Noise(String),
    /// A page behind a login or payment wall. `stop`: the fetcher cannot go on (a plugin signed out).
    LoginRequired {
        detail: String,
        stop: bool,
    },
    /// robots.txt forbids it: recorded, never fetched.
    Skipped(String),
    /// Throttled or challenged again and again: the run stops working on `host` (None: the row's own host or plugin),
    /// the limiter state keeps the backoff. `forbidden`: the answers were plain 403s for this page (no challenge).
    Blocked {
        host: Option<String>,
        detail: String,
        forbidden: bool,
    },
    /// A limit says wait longer than the run may: the run stops working on `host` (None: the row's own) without an
    /// event, the article stays pending.
    RateStop {
        host: Option<String>,
        detail: String,
    },
    /// The host cannot be worked on now: robots.txt answered 5xx or could not be read, or the request failed in
    /// transit (DNS, refused, reset, timeout). No event: the article stays pending, and the engine leaves the rest of
    /// `host`'s rows for a later run (RFC 9309 §2.3.1.4: an unreachable robots.txt is a temporary full disallow).
    Deferred {
        host: String,
        detail: String,
    },
    /// A redirect led into a host an `exec` rule owns: that plugin fetches this URL, under its own limiter.
    Handoff(String),
}

/// Time as the limiter sees it; tests use a fake one.
pub trait Clock {
    fn now_ms(&self) -> i64;
    fn sleep_ms(&self, ms: i64);
    /// A random number in `0..=max_ms`.
    fn jitter_ms(&self, max_ms: i64) -> i64;
}

pub struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> i64 {
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
    }
    fn sleep_ms(&self, ms: i64) {
        if ms > 0 {
            std::thread::sleep(std::time::Duration::from_millis(ms as u64));
        }
    }
    fn jitter_ms(&self, max_ms: i64) -> i64 {
        if max_ms <= 0 {
            return 0;
        }
        // no random-number dependency: the sub-second part of the clock, mixed, is jitter enough for spacing requests
        let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.subsec_nanos() as u64).unwrap_or(0);
        ((n.wrapping_mul(2_654_435_761) >> 7) % (max_ms as u64 + 1)) as i64
    }
}

pub trait Fetcher {
    fn name(&self) -> &str;
    fn fetch(&mut self, req: &FetchRequest) -> Outcome;
}
