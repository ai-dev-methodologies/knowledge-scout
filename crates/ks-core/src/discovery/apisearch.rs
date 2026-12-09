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
use super::provider::{PollEnd, PollItem, PollRequest, PollResult, Provider, Skip, Stop};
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
/// Longest title and snippet kept, in characters.
const TITLE_MAX: usize = 300;
const SNIPPET_MAX: usize = 1000;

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

/// Control, bidi and line-separator characters: shown as spaces.
fn odd(c: char) -> bool {
    c.is_control() || matches!(c, '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{2028}' | '\u{2029}')
}

/// Untrusted text as one plain line of at most `max` characters. Entities are decoded once and tags removed after,
/// so an encoded tag (`&lt;script&gt;`, `&amp;lt;img…`) never comes back as markup.
fn plain(s: &str, max: usize) -> String {
    let ent = regex::Regex::new(r"&(amp|lt|gt|quot|#x27|#39);").expect("static regex");
    let decoded = ent.replace_all(s, |c: &regex::Captures| match &c[1] {
        "amp" => "&",
        "lt" => "<",
        "gt" => ">",
        "quot" => "\"",
        _ => "'",
    });
    let tags = regex::Regex::new(r"<[^>]*>").expect("static regex");
    let t: String = tags.replace_all(&decoded, "").chars().map(|c| if odd(c) { ' ' } else { c }).collect();
    t.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(max).collect()
}

fn text(v: &Value, max: usize) -> Option<String> {
    v.as_str().map(|s| plain(s, max)).filter(|s| !s.is_empty())
}

/// `page_age` is an ISO date-time; the documented examples carry no zone (UNVERIFIED: read as UTC). A date alone is
/// its midnight UTC. Stored as RFC 3339 UTC; anything else is dropped, never guessed.
fn iso(s: &str) -> Option<String> {
    let s = s.trim();
    let t = parse_ts(s).or_else(|| parse_ts(&format!("{s}Z"))).or_else(|| if s.len() == 10 { parse_ts(&format!("{s}T00:00:00Z")) } else { None })?;
    Some(format_ts(t))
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
                title: text(&r["title"], TITLE_MAX).unwrap_or_default(),
                snippet: text(&r["description"], SNIPPET_MAX),
                published_at: r["page_age"].as_str().and_then(iso),
                // web results carry no author. `profile.name` names the site (UNVERIFIED as a publication name)
                author: None,
                publication: text(&r["profile"]["name"], TITLE_MAX),
                ..PollItem::default()
            });
        }
        Some(out)
    }
    fn classify(&self, status: u16, body: &Value, reset_secs: Option<Ts>) -> Failure {
        // only a short code is kept: the API's free-text detail may echo the key in any form, so it is never stored
        let code = body["error"]["code"].as_str().filter(|c| (1..=40).contains(&c.len()) && c.bytes().all(|b| b.is_ascii_uppercase() || b == b'_')).unwrap_or("");
        let said = code.to_string();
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
///
/// The file is opened once, never through a symlink and without blocking (a FIFO), and the checks are made on the open
/// file, which is the one read: nothing can be swapped in between. It must belong to the user ks runs as.
pub fn load_key(path: &Path) -> Result<String, KeyIssue> {
    use std::io::Read;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    let p = expand_home(path);
    let shown = p.display().to_string();
    let f = match std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(&p) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(KeyIssue::Missing(format!("no key: {shown} does not exist"))),
        Err(e) if e.raw_os_error() == Some(libc::ELOOP) => return Err(KeyIssue::Refused(format!("key file {shown} is a symlink; set key_file to the file itself"))),
        Err(e) => return Err(KeyIssue::Refused(format!("key file {shown} cannot be read ({})", e.kind()))),
    };
    let md = f.metadata().map_err(|e| KeyIssue::Refused(format!("key file {shown} cannot be read ({})", e.kind())))?;
    if !md.is_file() {
        return Err(KeyIssue::Refused(format!("key file {shown} is not a regular file")));
    }
    if md.uid() != unsafe { libc::geteuid() } {
        return Err(KeyIssue::Refused(format!("key file {shown} belongs to another user")));
    }
    let mode = md.permissions().mode() & 0o777;
    if mode & 0o077 != 0 {
        return Err(KeyIssue::Refused(format!("key file {shown} has mode {mode:04o}; it must be 0600 (chmod 600 {shown})")));
    }
    let mut raw = String::new();
    f.take(4096).read_to_string(&mut raw).map_err(|e| KeyIssue::Refused(format!("key file {shown} cannot be read ({})", e.kind())))?;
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
    /// The booking time of a request whose outcome is not recorded yet. Set with the booking, cleared with the outcome.
    /// Still set later means the outcome was lost (the state could not be written, or ks was killed mid-request), and
    /// the provider waits as after a quota answer (fail closed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unsettled: Option<Ts>,
}

impl StateFile {
    pub fn load(path: &Path) -> Result<StateFile, String> {
        match std::fs::read_to_string(path) {
            Ok(s) => serde_json::from_str(&s).map_err(|e| format!("{}: damaged ({e}); fix or delete it", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(StateFile::default()),
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    }

    /// Write through a new temporary file (mode 0600, never through a symlink), synced before it replaces the state.
    /// The caller holds the directory lock, so a temporary file left over is a killed writer's and is removed.
    fn save(&self, path: &Path) -> Result<(), String> {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let err = |e: std::io::Error| format!("{}: {e}", path.display());
        let tmp = path.with_extension("json.tmp");
        match std::fs::remove_file(&tmp) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(err(e)),
            _ => {}
        }
        let s = serde_json::to_string_pretty(self).expect("state serializes");
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).custom_flags(libc::O_NOFOLLOW).open(&tmp).map_err(err)?;
        f.write_all(s.as_bytes()).and_then(|_| f.sync_all()).map_err(err)?;
        std::fs::rename(&tmp, path).map_err(err)?;
        // the rename survives a power loss once the directory is synced
        if let Some(d) = path.parent() {
            std::fs::File::open(d).and_then(|d| d.sync_all()).map_err(err)?;
        }
        Ok(())
    }
}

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

    fn stop(stop: Stop, detail: String) -> PollResult {
        PollResult { items: vec![], end: None, stop: Some((stop, detail)) }
    }

    /// A stop after the request went out: the API counted it, so it uses one page of the budget.
    fn sent_stop(stop: Stop, detail: String) -> PollResult {
        PollResult { items: vec![], end: Some(PollEnd { pages_used: 1, marker: None, reached_marker: false, status: stop.as_str().into(), detail: None }), stop: Some((stop, detail)) }
    }

    /// Remember how the booked request ended, in the state read for its booking (the lock is held), and settle it.
    /// `Err`: the note could not be saved; the booking stays unsettled on disk, so the provider waits (fail closed).
    fn record(&self, st: &mut StateFile, status: String, retry_after: Option<Ts>) -> Result<(), String> {
        let e = st.providers.entry(self.name.clone()).or_default();
        e.last_at = Some(format_ts((self.ctx.clock)()));
        e.last_status = Some(short(&status));
        e.retry_after = retry_after;
        e.unsettled = None;
        st.save(&self.ctx.state_path)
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

/// The key and the state, or why provider `name` may not send a request at `now`. A missing key, a cap or a pause is a
/// quiet skip; a refused key or a state that cannot be read needs a person.
fn gate_at(name: &str, cfg: &ApiSearchConfig, state_path: &Path, now: Ts) -> Result<(String, StateFile), Skip> {
    let key = load_key(&cfg.key_file).map_err(|e| match e {
        KeyIssue::Missing(m) => Skip::quiet(m),
        KeyIssue::Refused(m) => Skip::person(m),
    })?;
    let state = StateFile::load(state_path).map_err(Skip::person)?;
    let e = state.providers.get(name).cloned().unwrap_or_default();
    if let Some(t) = e.unsettled.filter(|t| t + QUOTA_PAUSE > now) {
        return Err(Skip::quiet(format!(
            "retry later: the outcome of the request sent at {} was not recorded (the state could not be written, or ks was stopped mid-request); paused until {} as after a quota answer",
            format_ts(t),
            format_ts(t + QUOTA_PAUSE)
        )));
    }
    if let Some(t) = e.retry_after.filter(|t| *t > now) {
        return Err(Skip::quiet(format!("retry later: paused until {} ({})", format_ts(t), e.last_status.as_deref().unwrap_or("rate limited"))));
    }
    let (h, d) = (e.used_hour(now), e.used_today(now));
    let ahead = match e.ahead(now) {
        0 => String::new(),
        n => format!("; {n} booked after {}: did the clock step back?", format_ts(now)),
    };
    if h >= cfg.per_hour {
        return Err(Skip::quiet(format!("retry later: per_hour cap reached ({h} of {} queries in the last hour{ahead})", cfg.per_hour)));
    }
    if d >= cfg.per_day {
        return Err(Skip::quiet(format!("retry later: per_day cap reached ({d} of {} queries today, UTC{ahead})", cfg.per_day)));
    }
    Ok((key, state))
}

/// Why provider `name` would skip a poll at `now` (what `Provider::unavailable` says), without building it: for the
/// dry run `ks discover plan` and `ks discover providers`.
pub fn unavailable_at(name: &str, cfg: &ApiSearchConfig, state_path: &Path, now: Ts) -> Option<Skip> {
    gate_at(name, cfg, state_path, now).err().map(|s| Skip { note: format!("{name}: {}", s.note), ..s })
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

    fn unavailable(&mut self) -> Option<Skip> {
        unavailable_at(&self.name, &self.cfg, &self.ctx.state_path, (self.ctx.clock)())
    }

    fn poll(&mut self, req: &PollRequest) -> PollResult {
        // checked and booked at the time of sending; the caller holds the directory lock, so no other run books in between
        let now = (self.ctx.clock)();
        let (key, mut st) = match gate_at(&self.name, &self.cfg, &self.ctx.state_path, now) {
            Ok(k) => k,
            Err(s) => return PollResult::not_sent(s),
        };
        let scrub = |s: String| short(&s.replace(&key, "[key]"));
        let query = req.channel.arg.trim();
        if let Err(m) = check_query(query) {
            return Self::stop(Stop::Failed, m);
        }
        // the booking is on disk before the request is sent: a request the next run does not know about would let it
        // exceed the caps. A state that cannot be saved means no request, and a person has to look.
        let e = st.providers.entry(self.name.clone()).or_default();
        e.requests.retain(|t| *t > now - 2 * DAY);
        e.requests.push(now);
        e.unsettled = Some(now);
        if let Err(m) = st.save(&self.ctx.state_path) {
            return PollResult::not_sent(Skip::person(format!("no request sent: the query count cannot be saved ({m})")));
        }
        // the outcome is recorded with the request settled; a note that cannot be saved is said, and the booking stays
        // unsettled on disk, so the next run waits
        let lost = |r: Result<(), String>| r.err().map(|m| format!(" (this outcome cannot be saved: {m}; the next runs wait as after a quota answer)")).unwrap_or_default();
        match self.send(&key, query) {
            Ok(body) => match self.adapter.items(&body) {
                Some(mut items) => {
                    // a date more than a day ahead is not a date this page has
                    for i in &mut items {
                        if i.published_at.as_deref().and_then(parse_ts).is_some_and(|p| p > now + DAY) {
                            i.published_at = None;
                        }
                    }
                    let note = lost(self.record(&mut st, format!("ok ({} items)", items.len()), None));
                    let reached = items.iter().any(|i| super::canonical::canonical_url(&i.url).is_some_and(|c| self.ctx.seen.contains(&super::canonical::candidate_id(&c))));
                    // no position marker: results come by relevance, and a new one may rank below last time's top result
                    let detail = Some(note.trim().to_string()).filter(|d| !d.is_empty());
                    PollResult { end: Some(PollEnd { pages_used: 1, marker: None, reached_marker: reached, status: "ok".into(), detail }), stop: None, items }
                }
                None => {
                    let note = lost(self.record(&mut st, "failed: unexpected response shape".into(), None));
                    Self::sent_stop(Stop::Failed, format!("unexpected response shape (UNVERIFIED field names changed?){note}"))
                }
            },
            Err(Failure::RetryLater { secs, note }) => {
                let detail = scrub(format!("retry later: {note}"));
                let lost = lost(self.record(&mut st, format!("rate_limited: {detail}"), Some((self.ctx.clock)() + secs)));
                Self::sent_stop(Stop::RateLimited, format!("{detail}{lost}"))
            }
            Err(Failure::Blocked(note)) => {
                let detail = scrub(note);
                let lost = lost(self.record(&mut st, format!("blocked: {detail}"), None));
                Self::sent_stop(Stop::Blocked, format!("{detail}{lost}"))
            }
            Err(Failure::Failed(note)) => {
                let detail = scrub(note);
                let lost = lost(self.record(&mut st, format!("failed: {detail}"), None));
                Self::sent_stop(Stop::Failed, format!("{detail}{lost}"))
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
    /// What a poll would skip with now (`None`: it would send), e.g. a damaged state file.
    pub unavailable: Option<String>,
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
        unavailable: unavailable_at(name, cfg, state_path, now).map(|s| s.note),
    }
}
