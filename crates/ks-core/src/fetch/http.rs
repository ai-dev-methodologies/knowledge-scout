//! The built-in `http` fetcher: public pages over HTTPS, politely.
//!
//! Every request (robots.txt, each redirect hop, the page) first passes the persistent limiter of its host. robots.txt
//! is read once per host and run; a disallowed URL is a recorded skip and is never requested. A 429, 403 or challenge
//! page backs the host off exponentially (bounded); when that repeats, or the wait is longer than the run may sleep,
//! the run stops and the limiter file remembers the backoff, so the next run resumes politely. Redirects are followed
//! by hand (capped), so each hop is limited and checked against robots.txt too. Nothing here logs in or gets round a
//! wall: a 401/402 or a redirect to a login page is `login_required`.
use super::addr::{literal_refusal, GuardedResolver};
use super::extract::{extract, front_matter, Meta};
use super::limiter::{HostStop, Limiter, Verdict};
use super::robots::{product_token, Robots};
use super::{Clock, FetchRequest, Fetcher, Outcome};
use crate::discovery::canonical::canonical_url;
use crate::discovery::clock::format_ts;
use crate::discovery::config::CollectConfig;
use crate::Result;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;
use url::Url;

/// RFC 9309 §2.5: the parsing limit must be at least 500 KiB. A larger robots.txt is parsed up to here, never refused.
pub const ROBOTS_MAX: u64 = 500 << 10;
const ERROR_BODY_MAX: u64 = 64 << 10;
const CHALLENGE_BODY_MAX: usize = 20_000;
/// In the `<title>`: the page is a challenge.
const CHALLENGE_TITLES: &[&str] = &["just a moment...", "attention required! | cloudflare", "verify you are human", "are you a robot", "are you a human"];
/// Anywhere in the page: a challenge only when the page has less text than an article (`min_chars`), since articles
/// can mention CAPTCHAs or carry a reCAPTCHA comment form.
const CHALLENGE_MARKERS: &[&str] = &["cf-challenge", "challenge-form", "cf_chl_opt", "g-recaptcha", "h-captcha", "verify you are human", "unusual traffic from your computer"];

pub struct HttpFetcher {
    cfg: CollectConfig,
    limiter: Limiter,
    state_path: PathBuf,
    clock: Rc<dyn Clock>,
    /// robots.txt per host for this run; `Err`: unreadable now (a temporary full disallow), with the reason.
    robots: HashMap<String, std::result::Result<Robots, String>>,
    agent: ureq::Agent,
    token: String,
}

enum SendError {
    /// DNS, connect, TLS, reset, timeout, a body cut short: may work later.
    Transport(String),
    /// The host resolves to an address that is not public: never.
    Refused(String),
}

struct Raw {
    status: u16,
    location: Option<String>,
    content_type: Option<String>,
    cf_mitigated: bool,
    body: Vec<u8>,
    /// Why the body was not read (wrong content type, too large).
    refused: Option<String>,
}

/// `host` or `host:port` (a non-default port): the unit a limiter and robots.txt apply to.
pub fn host_key(u: &Url) -> String {
    let h = u.host_str().unwrap_or("").to_ascii_lowercase();
    match u.port() {
        Some(p) => format!("{h}:{p}"),
        None => h,
    }
}

fn ms(secs: f64) -> i64 {
    (secs * 1000.0).round() as i64
}

impl HttpFetcher {
    /// Loads the limiter state from `state_path` (a damaged file is an error, never reset silently).
    pub fn new(cfg: CollectConfig, state_path: &Path, clock: Rc<dyn Clock>) -> Result<HttpFetcher> {
        let config = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(cfg.timeout_secs)))
            .max_redirects(0)
            .max_redirects_will_error(false)
            .http_status_as_error(false)
            .proxy(None)
            .user_agent(cfg.user_agent.clone())
            .build();
        // every resolved address is checked, and only checked addresses are connected to (see `addr`)
        let resolver = GuardedResolver { inner: Default::default(), test_loopback: cfg.allow_http };
        let agent = ureq::Agent::with_parts(config, ureq::unversioned::transport::DefaultConnector::new(), resolver);
        let token = product_token(&cfg.user_agent);
        Ok(HttpFetcher { limiter: Limiter::load(state_path)?, state_path: state_path.to_path_buf(), cfg, clock, robots: HashMap::new(), agent, token })
    }

    pub fn limiter(&self) -> &Limiter {
        &self.limiter
    }

    /// Remember in the state file why this run stopped working on `host`.
    pub fn note_stop(&mut self, host: &str, kind: &str, detail: &str) {
        let at = self.clock.now_ms();
        self.limiter.record_stop(host, HostStop { at, kind: kind.into(), detail: detail.into() });
        self.save();
    }

    fn save(&self) {
        // a failed save only loses spacing information for the next run; the fetch itself is not undone
        if let Err(e) = self.limiter.save(&self.state_path) {
            eprintln!("ks collect: {e}");
        }
    }

    /// Wait until the host may be requested, then book the request. `Err`: the wait is longer than a run may sleep.
    fn acquire(&mut self, key: &str) -> std::result::Result<(), Outcome> {
        let rate = self.cfg.rate.clone();
        if self.limiter.repair(key, self.clock.now_ms(), &rate) {
            eprintln!("ks collect: {key}: times in the future in the limiter state (the clock jumped?) were clamped");
        }
        loop {
            let now = self.clock.now_ms();
            match self.limiter.check(key, now, &rate) {
                Verdict::Go => break,
                Verdict::Wait(t, why) => {
                    if t - now > ms(rate.max_wait_secs) {
                        return Err(Outcome::RateStop { host: Some(key.to_string()), detail: format!("{key}: {} until {}", why.as_str(), format_ts(t / 1000)) });
                    }
                    self.clock.sleep_ms(t - now);
                }
            }
        }
        let now = self.clock.now_ms();
        let jitter = self.clock.jitter_ms(ms(rate.jitter_secs));
        self.limiter.record_request(key, now, jitter, &rate);
        // the booking must be on disk before the request is sent: a request the next run does not know about would
        // let it exceed the caps. A state that cannot be saved means no request (fail closed).
        self.limiter.save(&self.state_path).map_err(|e| Outcome::RateStop { host: Some(key.to_string()), detail: format!("{key}: the limiter state cannot be saved, so no request is sent ({e})") })
    }

    fn send(&self, url: &Url, is_robots: bool) -> std::result::Result<Raw, SendError> {
        let mut resp = self.agent.get(url.as_str()).header("Accept", "text/html,application/xhtml+xml;q=0.9,*/*;q=0.1").call().map_err(|e| match e {
            // the address guard refused the host: permanent, not a transport failure
            ureq::Error::Io(io) if io.kind() == std::io::ErrorKind::PermissionDenied && io.to_string().contains(super::addr::REFUSED) => SendError::Refused(io.to_string()),
            e => SendError::Transport(format!("request failed: {e}")),
        })?;
        let status = resp.status().as_u16();
        let header = |n: &str| resp.headers().get(n).and_then(|v| v.to_str().ok()).map(str::to_string);
        let content_type = header("content-type").map(|c| c.split(';').next().unwrap_or("").trim().to_ascii_lowercase());
        let length = header("content-length").and_then(|l| l.trim().parse::<u64>().ok());
        let mut raw = Raw {
            status,
            location: header("location"),
            cf_mitigated: header("cf-mitigated").is_some_and(|v| v.eq_ignore_ascii_case("challenge")),
            content_type: content_type.clone(),
            body: vec![],
            refused: None,
        };
        let limit = if is_robots { ROBOTS_MAX } else { self.cfg.max_bytes };
        if (200..300).contains(&status) && is_robots {
            raw.body = robots_prefix(resp.body_mut().as_reader()).map_err(|e| SendError::Transport(format!("reading robots.txt failed: {e}")))?;
        } else if (200..300).contains(&status) {
            if !is_robots && !content_type.as_deref().is_some_and(|c| self.cfg.content_types.iter().any(|t| t.eq_ignore_ascii_case(c))) {
                raw.refused = Some(format!("content-type {} is not accepted", content_type.as_deref().unwrap_or("(none)")));
            } else if length.is_some_and(|l| l > limit) {
                raw.refused = Some(format!("too large: content-length {} > {limit} bytes", length.unwrap_or(0)));
            } else {
                match resp.body_mut().with_config().limit(limit).read_to_vec() {
                    Ok(b) => raw.body = b,
                    Err(ureq::Error::BodyExceedsLimit(_)) => raw.refused = Some(format!("too large: more than {limit} bytes")),
                    Err(e) => return Err(SendError::Transport(format!("reading the body failed: {e}"))),
                }
            }
        } else if status >= 400 {
            raw.body = resp.body_mut().with_config().limit(ERROR_BODY_MAX).read_to_vec().unwrap_or_default();
        }
        Ok(raw)
    }

    /// One limited request, retried after a backoff while the host throttles. `Err`: the outcome that ends this URL.
    fn request(&mut self, url: &Url, is_robots: bool) -> std::result::Result<Raw, Outcome> {
        let key = host_key(url);
        loop {
            self.acquire(&key)?;
            // a transport failure (DNS, refused, reset, timeout, a body cut short) says nothing about the page
            let raw = self.send(url, is_robots).map_err(|e| match e {
                SendError::Transport(detail) => Outcome::Deferred { host: key.clone(), detail },
                SendError::Refused(detail) => Outcome::Failed(detail),
            })?;
            if self.is_throttle(&raw, url) {
                let now = self.clock.now_ms();
                let until = self.limiter.record_throttle(&key, now, &self.cfg.rate);
                self.save();
                if self.limiter.hosts.get(&key).is_some_and(|h| h.throttles >= self.cfg.rate.max_throttles) {
                    let detail = format!("{key}: http {} (throttled or challenged {} times in a row); backing off until {}", raw.status, self.cfg.rate.max_throttles, format_ts(until / 1000));
                    let forbidden = !is_robots && raw.status == 403 && !raw.cf_mitigated && !self.looks_like_challenge(&raw, url);
                    return Err(Outcome::Blocked { host: Some(key), detail, forbidden });
                }
                continue;
            }
            self.limiter.record_ok(&key);
            self.save();
            return Ok(raw);
        }
    }

    /// robots.txt of `url`'s host (read once per run), with up to 5 redirects (RFC 9309 §2.3.1.2).
    ///
    /// - 2xx: its rules. 4xx: "unavailable", everything is allowed (§2.3.1.3).
    /// - 5xx, a network error, a redirect loop or a redirect to a URL we may not fetch: "unreachable", a *temporary*
    ///   full disallow (§2.3.1.4): `Deferred`, so the host's rows stay pending for a later run. Remembered for the run.
    fn robots_for(&mut self, url: &Url) -> std::result::Result<&Robots, Outcome> {
        let key = host_key(url);
        if !self.robots.contains_key(&key) {
            let got = match self.read_robots(url) {
                Ok(r) => Ok(r),
                Err(Outcome::Deferred { detail, .. }) => Err(detail),
                Err(other) => return Err(other),
            };
            self.robots.insert(key.clone(), got);
        }
        match &self.robots[&key] {
            Ok(r) => Ok(r),
            Err(detail) => Err(Outcome::Deferred { host: key, detail: detail.clone() }),
        }
    }

    fn read_robots(&mut self, url: &Url) -> std::result::Result<Robots, Outcome> {
        let key = host_key(url);
        let unreachable = |detail: String| Outcome::Deferred { host: key.clone(), detail: format!("robots.txt unreachable, a temporary full disallow: {detail}") };
        let mut at = url.join("/robots.txt").map_err(|e| unreachable(e.to_string()))?;
        for _ in 0..=5 {
            let raw = match self.request(&at, true) {
                Ok(r) => r,
                Err(Outcome::Deferred { detail, .. }) => return Err(unreachable(detail)),
                Err(o) => return Err(o),
            };
            match raw.status {
                200..=299 => return Ok(Robots::parse(&String::from_utf8_lossy(&raw.body), &self.token)),
                300..=399 => {
                    let next = raw.location.as_deref().and_then(|l| at.join(l).ok()).ok_or_else(|| unreachable(format!("http {} without a usable Location", raw.status)))?;
                    if !self.scheme_ok(&next) {
                        return Err(unreachable(format!("redirects to a URL that is not fetched ({})", next.scheme())));
                    }
                    at = next;
                }
                400..=499 => return Ok(Robots::allow_all()),
                s => return Err(unreachable(format!("http {s}"))),
            }
        }
        Err(unreachable("more than 5 redirects".into()))
    }

    fn scheme_ok(&self, u: &Url) -> bool {
        u.scheme() == "https" || (u.scheme() == "http" && self.cfg.allow_http)
    }

    fn is_throttle(&self, raw: &Raw, url: &Url) -> bool {
        matches!(raw.status, 429 | 403) || raw.cf_mitigated || self.looks_like_challenge(raw, url)
    }

    /// A short HTML page whose title says challenge, or which carries challenge markup and less text than an article.
    fn looks_like_challenge(&self, raw: &Raw, url: &Url) -> bool {
        let htmlish = raw.content_type.as_deref().is_none_or(|c| c.contains("html"));
        if !(matches!(raw.status, 200 | 403 | 503) && htmlish && !raw.body.is_empty() && raw.body.len() < CHALLENGE_BODY_MAX) {
            return false;
        }
        let html = String::from_utf8_lossy(&raw.body);
        let lower = html.to_ascii_lowercase();
        let title = lower.split_once("<title").and_then(|(_, t)| t.split_once('>')).and_then(|(_, t)| t.split_once("</title")).map_or("", |(t, _)| t);
        if CHALLENGE_TITLES.iter().any(|m| title.contains(m)) {
            return true;
        }
        CHALLENGE_MARKERS.iter().any(|m| lower.contains(m)) && extract(&html, url).markdown.chars().count() < self.cfg.min_chars
    }

    fn write(&self, req: &FetchRequest, final_url: &Url, html: &str) -> Outcome {
        let x = extract(html, final_url);
        if x.markdown.chars().count() < self.cfg.min_chars {
            return Outcome::Noise(format!("only {} characters of text (minimum {})", x.markdown.chars().count(), self.cfg.min_chars));
        }
        let sha = hex::encode(Sha256::digest(x.markdown.as_bytes()));
        let canonical = x.canonical.clone().or_else(|| canonical_url(final_url.as_str()));
        let fetched_at = format_ts(self.clock.now_ms() / 1000);
        let x = super::extract::Extracted { canonical, ..x };
        let text = format!("{}\n{}\n", front_matter(&x, &Meta { url: &req.url, fetched_at: &fetched_at, sha256: &sha, fetcher: "http" }), x.markdown);
        match write_atomic(&req.out_path, text.as_bytes()) {
            Ok(()) => Outcome::Fetched { path: req.out_path.clone(), sha256: sha, title: x.title },
            Err(e) => Outcome::Failed(format!("{}: {e}", req.out_path.display())),
        }
    }
}

/// The first `ROBOTS_MAX` bytes of a robots.txt. When the file is longer, the line the limit cuts is dropped: its
/// first bytes could be a shorter, wider rule than the line says (`Allow: /se` of `Allow: /secret-x`).
fn robots_prefix(r: impl std::io::Read) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let mut body = Vec::new();
    r.take(ROBOTS_MAX + 1).read_to_end(&mut body)?;
    if body.len() as u64 > ROBOTS_MAX {
        body.truncate(ROBOTS_MAX as usize);
        let keep = body.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
        body.truncate(keep);
    }
    Ok(body)
}

fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("md.tmp");
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)
}

fn is_login_path(u: &Url) -> bool {
    let p = u.path().to_ascii_lowercase();
    ["/login", "/signin", "/sign-in", "/sign_in", "/sso", "/accounts/login"].iter().any(|s| p.starts_with(s) || p.contains(&format!("{s}/")))
}

impl Fetcher for HttpFetcher {
    fn name(&self) -> &str {
        "http"
    }

    fn fetch(&mut self, req: &FetchRequest) -> Outcome {
        let Ok(mut cur) = Url::parse(&req.url) else { return Outcome::Failed(format!("not a URL: {}", req.url)) };
        for _hop in 0..=self.cfg.max_redirects {
            if !self.scheme_ok(&cur) {
                return Outcome::Failed(format!("only https URLs are fetched ({})", cur.scheme()));
            }
            if let Some(why) = literal_refusal(&cur, self.cfg.allow_http) {
                return Outcome::Failed(why);
            }
            let target = match cur.query() {
                Some(q) => format!("{}?{q}", cur.path()),
                None => cur.path().to_string(),
            };
            match self.robots_for(&cur) {
                Err(o) => return o,
                Ok(r) if !r.allowed(&target) => return Outcome::Skipped(format!("robots.txt of {} disallows {}", host_key(&cur), cur.path())),
                Ok(_) => {}
            }
            let raw = match self.request(&cur, false) {
                Ok(r) => r,
                Err(o) => return o,
            };
            match raw.status {
                300..=399 => {
                    let Some(next) = raw.location.as_deref().and_then(|l| cur.join(l).ok()) else { return Outcome::Failed(format!("http {} without a usable Location", raw.status)) };
                    if is_login_path(&next) {
                        return Outcome::LoginRequired { detail: format!("redirected to a login page ({})", next.path()), stop: false };
                    }
                    // a host an exec plugin owns is never requested by this fetcher: two limiters must not share a host
                    if self.cfg.rule_for(next.host_str().unwrap_or("")).is_some_and(|r| r.fetcher == "exec") {
                        return Outcome::Handoff(next.to_string());
                    }
                    cur = next;
                }
                200..=299 => {
                    if let Some(why) = raw.refused {
                        return Outcome::Failed(why);
                    }
                    return self.write(req, &cur, &String::from_utf8_lossy(&raw.body));
                }
                401 | 402 | 407 => return Outcome::LoginRequired { detail: format!("http {}", raw.status), stop: false },
                s => return Outcome::Failed(format!("http {s}")),
            }
        }
        Outcome::Failed(format!("too many redirects (more than {})", self.cfg.max_redirects))
    }
}
