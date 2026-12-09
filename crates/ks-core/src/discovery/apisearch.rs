//! API search providers: a search engine's official HTTP API as a discovery provider (no browser, no CAPTCHA).
//!
//! `ApiSearchProvider` does everything the engines share: key file (mode 0600 or refused, content never printed),
//! query caps persisted in the discovery directory, one HTTPS request through the guarded http agent, error
//! mapping, and the marker semantics of a ranked list. An `ApiAdapter` supplies what differs: endpoint, key header,
//! query parameters and how results and errors look. The first adapter is `brave` (kind `brave.search`);
//! docs/discover-api-search.md records the source of every field.
//!
//! Safety: the endpoint is the adapter's own https URL, exactly (`check_endpoint`); only a test can replace it, through
//! `ApiCtx::test_loopback` (the CLI sets that from `TEST_ENDPOINT_ENV` alone, never from discovery.yaml); redirects are never followed, so the
//! key cannot be sent anywhere else; the key travels only in the adapter's header; every message that leaves this
//! module is scrubbed of the key.
use super::clock::{format_ts, parse_ts, Ts, DAY, HOUR};
use super::config::ApiSearchConfig;
use super::provider::{PollEnd, PollItem, PollRequest, PollResult, Provider, Stop};
use crate::fetch::addr::GuardedResolver;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;
use url::Url;

pub const BRAVE_HOST: &str = "api.search.brave.com";
pub const BRAVE_ENDPOINT: &str = "https://api.search.brave.com/res/v1/web/search";
/// TEST ONLY: the environment variable through which the CLI tests point a provider at a fake API on 127.0.0.1. It is
/// the only way to replace the endpoint from outside the code; discovery.yaml has no endpoint key.
pub const TEST_ENDPOINT_ENV: &str = "KS_TEST_BRAVE_ENDPOINT";
/// Error bodies are read up to this many bytes.
const ERROR_BODY_MAX: u64 = 64 << 10;
/// After a monthly-quota or credit error the provider waits this long before it asks again.
const QUOTA_PAUSE: Ts = 12 * HOUR;
/// The longest wait after a per-second rate limit.
const RATE_PAUSE_MAX: Ts = HOUR;
/// Limits of the Brave `q` parameter (OpenAPI spec: 600 characters, 75 words).
const QUERY_MAX_CHARS: usize = 600;
const QUERY_MAX_WORDS: usize = 75;

/// How an API says a request did not work.
#[derive(Debug, Clone, PartialEq)]
pub enum Failure {
    /// Ask again after this many seconds (`quota`: a long pause, not a per-second limit).
    RetryLater {
        secs: Ts,
        note: String,
    },
    /// The key is wrong or not allowed: a person has to act.
    Blocked(String),
    Failed(String),
}

/// What differs between search APIs.
pub trait ApiAdapter {
    fn name(&self) -> &'static str;
    /// The channel kind this adapter serves.
    fn kind(&self) -> &'static str;
    /// The only host the key may be sent to.
    fn host(&self) -> &'static str;
    fn endpoint(&self) -> &'static str;
    /// The header that carries the key.
    fn key_header(&self) -> &'static str;
    fn params(&self, query: &str, cfg: &ApiSearchConfig) -> Vec<(&'static str, String)>;
    /// The listed items; `None` when the body is not the shape the adapter knows.
    fn items(&self, body: &Value) -> Option<Vec<PollItem>>;
    /// The failure a non-2xx answer means; `reset_secs` is the first value of `X-RateLimit-Reset` when sent.
    fn classify(&self, status: u16, body: &Value, reset_secs: Option<Ts>) -> Failure;
}

/// The Brave Search Web Search API (https://api.search.brave.com/res/v1/web/search).
pub fn brave() -> Box<dyn ApiAdapter> {
    Box::new(Brave)
}

struct Brave;

fn strip_tags(s: &str) -> String {
    let tags = regex::Regex::new(r"<[^>]*>").expect("static regex");
    let t = tags.replace_all(s, "");
    t.replace("&amp;", "&").replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&#x27;", "'").replace("&#39;", "'").trim().to_string()
}

fn text(v: &Value) -> Option<String> {
    v.as_str().map(strip_tags).filter(|s| !s.is_empty())
}

/// `page_age` is an ISO date-time; the documented examples carry no zone (UNVERIFIED: read as UTC). Anything that is not
/// a date-time is dropped, never guessed.
fn iso(s: &str) -> Option<String> {
    if parse_ts(s).is_some() {
        return Some(s.to_string());
    }
    let z = format!("{s}Z");
    parse_ts(&z).map(|_| z)
}

impl ApiAdapter for Brave {
    fn name(&self) -> &'static str {
        "brave"
    }
    fn kind(&self) -> &'static str {
        "brave.search"
    }
    fn host(&self) -> &'static str {
        BRAVE_HOST
    }
    fn endpoint(&self) -> &'static str {
        BRAVE_ENDPOINT
    }
    fn key_header(&self) -> &'static str {
        "X-Subscription-Token"
    }
    fn params(&self, query: &str, cfg: &ApiSearchConfig) -> Vec<(&'static str, String)> {
        vec![("q", query.to_string()), ("count", cfg.count.to_string()), ("freshness", cfg.freshness.clone()), ("text_decorations", "false".into())]
    }
    fn items(&self, body: &Value) -> Option<Vec<PollItem>> {
        let obj = body.as_object()?;
        // no `web` object: the query found nothing
        let Some(results) = obj.get("web").and_then(|w| w.get("results")) else { return Some(vec![]) };
        let mut out = vec![];
        for r in results.as_array()? {
            let Some(url) = r["url"].as_str().filter(|u| super::canonical::canonical_url(u).is_some()) else { continue };
            out.push(PollItem {
                url: url.to_string(),
                title: text(&r["title"]).unwrap_or_default(),
                snippet: text(&r["description"]),
                published_at: r["page_age"].as_str().and_then(iso),
                // web results carry no author. `profile.name` names the site (UNVERIFIED as a publication name)
                author: None,
                publication: text(&r["profile"]["name"]),
                ..PollItem::default()
            });
        }
        Some(out)
    }
    fn classify(&self, status: u16, body: &Value, reset_secs: Option<Ts>) -> Failure {
        let code = body["error"]["code"].as_str().unwrap_or("");
        let detail = body["error"]["detail"].as_str().unwrap_or("");
        let said = if detail.is_empty() { code.to_string() } else { format!("{code}: {detail}") };
        match (status, code) {
            (401 | 403, _) => {
                Failure::Blocked(format!("HTTP {status}: check the key (is it valid, active and allowed for Web Search?){}", if said.is_empty() { String::new() } else { format!(" [{said}]") }))
            }
            (429, "QUOTA_LIMITED") | (402, _) => Failure::RetryLater { secs: QUOTA_PAUSE, note: format!("HTTP {status}: plan quota, credit or usage limit exhausted [{said}]") },
            // RATE_LIMITED, or a 429 without a recognised code: the per-second limit
            (429, _) => Failure::RetryLater { secs: reset_secs.unwrap_or(1).clamp(1, RATE_PAUSE_MAX), note: format!("HTTP 429: rate limited [{said}]") },
            (s, _) => Failure::Failed(format!("HTTP {s}{}", if said.is_empty() { String::new() } else { format!(" [{said}]") })),
        }
    }
}

/// The endpoint a provider may call: exactly `real` (scheme, host, default port, path; no query, fragment or
/// credentials), or with `test_loopback` (tests only) the same path on `http(s)://127.0.0.1:<port>`.
pub fn check_endpoint(endpoint: &str, real: &str, test_loopback: bool) -> Result<Url, String> {
    let u = Url::parse(endpoint).map_err(|_| "endpoint is not a URL".to_string())?;
    let r = Url::parse(real).map_err(|_| "the adapter's endpoint is not a URL".to_string())?;
    if !u.username().is_empty() || u.password().is_some() {
        return Err("endpoint must not carry credentials".into());
    }
    let plain = u.query().is_none() && u.fragment().is_none();
    let test = test_loopback && matches!(u.scheme(), "http" | "https") && u.host_str() == Some("127.0.0.1") && u.path() == r.path();
    if plain && (u == r || test) {
        Ok(u)
    } else {
        Err(format!("endpoint must be {real} (got {}://{}{})", u.scheme(), u.host_str().unwrap_or(""), u.path()))
    }
}

/// `~/` is the home directory.
pub fn expand_home(p: &Path) -> PathBuf {
    match (p.strip_prefix("~"), std::env::var_os("HOME")) {
        (Ok(rest), Some(h)) if !h.is_empty() => Path::new(&h).join(rest),
        _ => p.to_path_buf(),
    }
}

/// Why there is no usable key.
#[derive(Debug, Clone, PartialEq)]
pub enum KeyIssue {
    Missing(String),
    Refused(String),
}

impl KeyIssue {
    pub fn note(&self) -> &str {
        match self {
            KeyIssue::Missing(m) | KeyIssue::Refused(m) => m,
        }
    }
}

/// Read the key: the file must exist, be a regular file with no group or other permissions (0600), and hold one
/// printable-ASCII line. The messages name the file, never its content.
pub fn load_key(path: &Path) -> Result<String, KeyIssue> {
    let p = expand_home(path);
    let shown = p.display().to_string();
    let md = match std::fs::metadata(&p) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(KeyIssue::Missing(format!("no key: {shown} does not exist"))),
        Err(e) => return Err(KeyIssue::Refused(format!("key file {shown} cannot be read ({})", e.kind()))),
    };
    if !md.is_file() {
        return Err(KeyIssue::Refused(format!("key file {shown} is not a regular file")));
    }
    let mode = md.permissions().mode() & 0o777;
    if mode & 0o077 != 0 {
        return Err(KeyIssue::Refused(format!("key file {shown} has mode {mode:04o}; it must be 0600 (chmod 600 {shown})")));
    }
    let raw = std::fs::read_to_string(&p).map_err(|e| KeyIssue::Refused(format!("key file {shown} cannot be read ({})", e.kind())))?;
    let key = raw.trim();
    if key.is_empty() {
        return Err(KeyIssue::Missing(format!("no key: {shown} is empty")));
    }
    if key.len() > 256 || !key.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(KeyIssue::Refused(format!("key file {shown} must hold one line of printable ASCII (at most 256 characters)")));
    }
    Ok(key.to_string())
}

/// `api-search-state.json` in the discovery directory: what each provider asked today and how it last ended.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StateFile {
    #[serde(default)]
    pub providers: BTreeMap<String, Entry>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    /// Unix times of the requests sent in the last two days (a request counts when it is booked, answered or not).
    #[serde(default)]
    pub requests: Vec<Ts>,
    #[serde(default)]
    pub last_at: Option<String>,
    #[serde(default)]
    pub last_status: Option<String>,
    /// No request before this time (a rate limit or quota answer).
    #[serde(default)]
    pub retry_after: Option<Ts>,
}

impl StateFile {
    pub fn load(path: &Path) -> Result<StateFile, String> {
        match std::fs::read_to_string(path) {
            Ok(s) => serde_json::from_str(&s).map_err(|e| format!("{}: damaged ({e}); fix or delete it", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(StateFile::default()),
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    }

    fn save(&self, path: &Path) -> Result<(), String> {
        let tmp = path.with_extension("json.tmp");
        let s = serde_json::to_string_pretty(self).expect("state serializes");
        std::fs::write(&tmp, s).and_then(|_| std::fs::rename(&tmp, path)).map_err(|e| format!("{}: {e}", path.display()))
    }
}

/// A booking dated after `now` means the clock stepped back (or a replay runs at an earlier time): it counts for the
/// hour and for today, so a clock that goes back never frees a cap.
impl Entry {
    pub fn used_today(&self, now: Ts) -> u32 {
        self.requests.iter().filter(|t| t.div_euclid(DAY) == now.div_euclid(DAY) || **t > now).count() as u32
    }
    pub fn used_hour(&self, now: Ts) -> u32 {
        self.requests.iter().filter(|t| **t > now - HOUR).count() as u32
    }
    /// Bookings dated after `now`.
    pub fn ahead(&self, now: Ts) -> usize {
        self.requests.iter().filter(|t| **t > now).count()
    }
}

/// The time source: the system clock, read whenever a time is needed, or a fixed time (replays, tests).
pub type Clock = std::sync::Arc<dyn Fn() -> Ts + Send + Sync>;

pub fn system_clock() -> Clock {
    std::sync::Arc::new(super::clock::system_now)
}

pub fn fixed_clock(t: Ts) -> Clock {
    std::sync::Arc::new(move || t)
}

/// What the provider needs from its surroundings.
pub struct ApiCtx {
    pub state_path: PathBuf,
    /// TEST ONLY: lets `cfg.endpoint` be `http(s)://127.0.0.1:<port>` with the real path, and the resolver reach
    /// loopback. The CLI sets it only when `TEST_ENDPOINT_ENV` is set, never from discovery.yaml.
    pub test_loopback: bool,
    /// Largest response body read (`collect.max_bytes`).
    pub max_bytes: u64,
    /// Candidate ids already known: a result among them means the list reached what an earlier poll saw.
    pub seen: HashSet<String>,
    /// Read when a request is checked against the caps and booked, and when its outcome is recorded, so a booking
    /// carries the time it was sent, not the time the run started.
    pub clock: Clock,
}

pub struct ApiSearchProvider {
    name: String,
    adapter: Box<dyn ApiAdapter>,
    cfg: ApiSearchConfig,
    ctx: ApiCtx,
    endpoint: Url,
    agent: ureq::Agent,
}

fn short(s: &str) -> String {
    let one: String = s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    one.chars().take(300).collect()
}

impl ApiSearchProvider {
    pub fn new(name: &str, adapter: Box<dyn ApiAdapter>, cfg: ApiSearchConfig, ctx: ApiCtx) -> Result<ApiSearchProvider, String> {
        cfg.validate().map_err(|m| format!("providers.{name}: {m}"))?;
        let endpoint = check_endpoint(cfg.endpoint.as_deref().unwrap_or(adapter.endpoint()), adapter.endpoint(), ctx.test_loopback).map_err(|m| format!("providers.{name}: {m}"))?;
        // no redirects (the key must not leave the API host), no proxy, every resolved address checked
        let config = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(cfg.timeout_secs)))
            .max_redirects(0)
            .max_redirects_will_error(false)
            .http_status_as_error(false)
            .proxy(None)
            .user_agent(format!("knowledge-scout/{} (+ks discover)", env!("CARGO_PKG_VERSION")))
            .build();
        let resolver = GuardedResolver { inner: Default::default(), test_loopback: ctx.test_loopback };
        let agent = ureq::Agent::with_parts(config, ureq::unversioned::transport::DefaultConnector::new(), resolver);
        Ok(ApiSearchProvider { name: name.to_string(), adapter, cfg, ctx, endpoint, agent })
    }

    /// `Err`: why no request may be sent now, as the stop a poll would report.
    fn gate(&self) -> Result<String, (Stop, String)> {
        gate_at(&self.name, &self.cfg, &self.ctx.state_path, (self.ctx.clock)())
    }

    fn stop(stop: Stop, detail: String) -> PollResult {
        PollResult { items: vec![], end: None, stop: Some((stop, detail)) }
    }

    /// Remember how a request ended. A state that cannot be written only loses the note.
    fn record(&self, status: String, retry_after: Option<Ts>) {
        let Ok(mut st) = StateFile::load(&self.ctx.state_path) else { return };
        let e = st.providers.entry(self.name.clone()).or_default();
        e.last_at = Some(format_ts((self.ctx.clock)()));
        e.last_status = Some(short(&status));
        e.retry_after = retry_after;
        let _ = st.save(&self.ctx.state_path);
    }

    /// Send one request; `Ok` is the parsed 2xx body.
    fn send(&self, key: &str, query: &str) -> Result<Value, Failure> {
        let mut url = self.endpoint.clone();
        url.query_pairs_mut().clear().extend_pairs(self.adapter.params(query, &self.cfg));
        let mut resp = self.agent.get(url.as_str()).header(self.adapter.key_header(), key).header("Accept", "application/json").call().map_err(|e| Failure::Failed(format!("request failed: {e}")))?;
        let status = resp.status().as_u16();
        let reset = resp.headers().get("x-ratelimit-reset").and_then(|v| v.to_str().ok()).and_then(|v| v.split(',').next()).and_then(|v| v.trim().parse::<Ts>().ok());
        let len = resp.headers().get("content-length").and_then(|v| v.to_str().ok()).and_then(|v| v.trim().parse::<u64>().ok());
        if (300..400).contains(&status) {
            return Err(Failure::Failed(format!("unexpected redirect (HTTP {status}); not followed")));
        }
        if !(200..300).contains(&status) {
            let body = resp.body_mut().with_config().limit(ERROR_BODY_MAX).read_to_vec().unwrap_or_default();
            let v: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
            return Err(self.adapter.classify(status, &v, reset));
        }
        let limit = self.ctx.max_bytes;
        if len.is_some_and(|l| l > limit) {
            return Err(Failure::Failed(format!("response too large: content-length {} > {limit} bytes", len.unwrap_or(0))));
        }
        let body = match resp.body_mut().with_config().limit(limit).read_to_vec() {
            Ok(b) => b,
            Err(ureq::Error::BodyExceedsLimit(_)) => return Err(Failure::Failed(format!("response too large: more than {limit} bytes"))),
            Err(e) => return Err(Failure::Failed(format!("reading the response failed: {e}"))),
        };
        serde_json::from_slice(&body).map_err(|_| Failure::Failed(format!("HTTP {status} body is not valid JSON")))
    }
}

/// The key, or why provider `name` may not send a request at `now` (as the stop a poll would report).
fn gate_at(name: &str, cfg: &ApiSearchConfig, state_path: &Path, now: Ts) -> Result<String, (Stop, String)> {
    let key = load_key(&cfg.key_file).map_err(|e| (Stop::Blocked, e.note().to_string()))?;
    let state = StateFile::load(state_path).map_err(|m| (Stop::Failed, m))?;
    let e = state.providers.get(name).cloned().unwrap_or_default();
    if let Some(t) = e.retry_after.filter(|t| *t > now) {
        return Err((Stop::RateLimited, format!("retry later: paused until {} ({})", format_ts(t), e.last_status.as_deref().unwrap_or("rate limited"))));
    }
    let (h, d) = (e.used_hour(now), e.used_today(now));
    let ahead = match e.ahead(now) {
        0 => String::new(),
        n => format!("; {n} booked after {}: did the clock step back?", format_ts(now)),
    };
    if h >= cfg.per_hour {
        return Err((Stop::RateLimited, format!("retry later: per_hour cap reached ({h} of {} queries in the last hour{ahead})", cfg.per_hour)));
    }
    if d >= cfg.per_day {
        return Err((Stop::RateLimited, format!("retry later: per_day cap reached ({d} of {} queries today, UTC{ahead})", cfg.per_day)));
    }
    Ok(key)
}

/// Why provider `name` would skip a poll at `now` (what `Provider::unavailable` says), without building it: for the
/// dry run `ks discover plan`.
pub fn unavailable_at(name: &str, cfg: &ApiSearchConfig, state_path: &Path, now: Ts) -> Option<String> {
    gate_at(name, cfg, state_path, now).err().map(|(_, m)| format!("{name}: {m}"))
}

fn check_query(q: &str) -> Result<(), String> {
    if q.trim().is_empty() {
        return Err("the channel arg (the query) is empty".into());
    }
    if q.chars().count() > QUERY_MAX_CHARS || q.split_whitespace().count() > QUERY_MAX_WORDS {
        return Err(format!("the query is longer than the API allows ({QUERY_MAX_CHARS} characters, {QUERY_MAX_WORDS} words)"));
    }
    Ok(())
}

impl Provider for ApiSearchProvider {
    fn lists_newest_first(&self) -> bool {
        false
    }

    fn unavailable(&mut self) -> Option<String> {
        self.gate().err().map(|(_, m)| format!("{}: {m}", self.name))
    }

    fn poll(&mut self, req: &PollRequest) -> PollResult {
        // checked and booked at the time of sending; the caller holds the directory lock, so no other run books in between
        let now = (self.ctx.clock)();
        let key = match gate_at(&self.name, &self.cfg, &self.ctx.state_path, now) {
            Ok(k) => k,
            Err((s, m)) => return Self::stop(s, m),
        };
        let scrub = |s: String| short(&s.replace(&key, "[key]"));
        let query = req.channel.arg.trim();
        if let Err(m) = check_query(query) {
            return Self::stop(Stop::Failed, m);
        }
        // the booking is on disk before the request is sent: a request the next run does not know about would let it
        // exceed the caps. A state that cannot be saved means no request.
        let booked = StateFile::load(&self.ctx.state_path).and_then(|mut st| {
            let e = st.providers.entry(self.name.clone()).or_default();
            e.requests.retain(|t| *t > now - 2 * DAY);
            e.requests.push(now);
            st.save(&self.ctx.state_path)
        });
        if let Err(m) = booked {
            return Self::stop(Stop::Failed, format!("no request sent: the query count cannot be saved ({m})"));
        }
        match self.send(&key, query) {
            Ok(body) => match self.adapter.items(&body) {
                Some(items) => {
                    self.record(format!("ok ({} items)", items.len()), None);
                    let reached = items.iter().any(|i| super::canonical::canonical_url(&i.url).is_some_and(|c| self.ctx.seen.contains(&super::canonical::candidate_id(&c))));
                    // no position marker: results come by relevance, and a new one may rank below last time's top result
                    PollResult { end: Some(PollEnd { pages_used: 1, marker: None, reached_marker: reached, status: "ok".into(), detail: None }), stop: None, items }
                }
                None => {
                    self.record("failed: unexpected response shape".into(), None);
                    Self::stop(Stop::Failed, "unexpected response shape (UNVERIFIED field names changed?)".into())
                }
            },
            Err(Failure::RetryLater { secs, note }) => {
                let detail = scrub(format!("retry later: {note}"));
                self.record(format!("rate_limited: {detail}"), Some((self.ctx.clock)() + secs));
                Self::stop(Stop::RateLimited, detail)
            }
            Err(Failure::Blocked(note)) => {
                let detail = scrub(note);
                self.record(format!("blocked: {detail}"), None);
                Self::stop(Stop::Blocked, detail)
            }
            Err(Failure::Failed(note)) => {
                let detail = scrub(note);
                self.record(format!("failed: {detail}"), None);
                Self::stop(Stop::Failed, detail)
            }
        }
    }
}

/// One provider's state, for `ks discover providers`. Holds no secret.
#[derive(Debug, Clone, Serialize)]
pub struct ProviderStatus {
    pub provider: String,
    pub kind: String,
    /// The URL requests go to (a test's fake API shows here).
    pub endpoint: String,
    pub key_present: bool,
    /// `present`, `missing`, or `refused: <why>`.
    pub key: String,
    pub used_today: u32,
    pub used_hour: u32,
    pub per_day: u32,
    pub per_hour: u32,
    pub last_status: Option<String>,
    pub last_at: Option<String>,
    pub retry_after: Option<String>,
}

pub fn status(name: &str, cfg: &ApiSearchConfig, state_path: &Path, now: Ts) -> ProviderStatus {
    let key = match load_key(&cfg.key_file) {
        Ok(_) => "present".to_string(),
        Err(KeyIssue::Missing(_)) => "missing".to_string(),
        Err(KeyIssue::Refused(m)) => format!("refused: {m}"),
    };
    let e = StateFile::load(state_path).ok().and_then(|s| s.providers.get(name).cloned()).unwrap_or_default();
    ProviderStatus {
        provider: name.to_string(),
        kind: "brave.search".to_string(),
        endpoint: cfg.endpoint.clone().unwrap_or_else(|| BRAVE_ENDPOINT.to_string()),
        key_present: key == "present",
        key,
        used_today: e.used_today(now),
        used_hour: e.used_hour(now),
        per_day: cfg.per_day,
        per_hour: cfg.per_hour,
        last_status: e.last_status,
        last_at: e.last_at,
        retry_after: e.retry_after.filter(|t| *t > now).map(format_ts),
    }
}
