//! `discovery.yaml` (providers, budget, selection and scheduler settings) and `topics.yaml` (the human-approved
//! topics). Both are written by a person, or by a session on their behalf; ks only reads them. Unknown keys are
//! errors, so a typo never silently falls back to a default.
use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiscoveryConfig {
    /// Provider name -> how to run it and which channel kinds it serves.
    #[serde(default)]
    pub providers: BTreeMap<String, ProviderConfig>,
    #[serde(default)]
    pub budget: BudgetConfig,
    #[serde(default)]
    pub selection: SelectionConfig,
    #[serde(default)]
    pub scheduler: SchedulerConfig,
    /// The ks data directory whose cards count as already collected and feed novelty.
    #[serde(default)]
    pub cards: Option<CardsConfig>,
    /// `ks collect`: which fetcher serves which host, rate limits and the output directory.
    #[serde(default)]
    pub collect: CollectConfig,
}

/// The `collect:` section. Without it every URL goes to the built-in `http` fetcher with the defaults below.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct CollectConfig {
    /// Where articles are written (`<out>/<topic>/<id>.md`), relative to the discovery directory.
    pub out: PathBuf,
    pub user_agent: String,
    /// TEST ONLY (off by default): allow plain `http://` URLs and the literal host `127.0.0.1`, for the in-process
    /// test server. Off: only HTTPS to public addresses is fetched (`fetch::addr`).
    pub allow_http: bool,
    pub timeout_secs: u64,
    pub max_redirects: u32,
    pub max_bytes: u64,
    /// Accepted `Content-Type`s (media type only).
    pub content_types: Vec<String>,
    /// Extracted text shorter than this many characters is `noise`.
    pub min_chars: usize,
    pub rate: RateConfig,
    /// First matching rule wins; a URL no rule matches goes to the built-in `http` fetcher.
    pub rules: Vec<CollectRule>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct RateConfig {
    /// Least seconds between two requests to one host.
    pub min_interval_secs: f64,
    /// Up to this many seconds are added at random to each interval.
    pub jitter_secs: f64,
    pub per_hour: u32,
    pub per_day: u32,
    /// After a 429/403/challenge: wait base·2^n seconds (n = consecutive throttles), at most `backoff_max_secs`.
    pub backoff_base_secs: f64,
    pub backoff_max_secs: f64,
    /// Throttles in a row (the first answer included) before the run stops; the others are retried after the backoff.
    pub max_throttles: u32,
    /// A wait longer than this (an interval, a backoff) stops the run instead of sleeping; the state file keeps it.
    pub max_wait_secs: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CollectRule {
    /// Host patterns: `example.com`, or `*.example.com` (the domain and its subdomains).
    pub hosts: Vec<String>,
    /// `http` (built in) or `exec` (an external program, see docs/collect.md).
    pub fetcher: String,
    #[serde(default)]
    pub exec: Option<Vec<String>>,
    #[serde(default)]
    pub cwd: Option<PathBuf>,
    #[serde(default = "d_timeout")]
    pub timeout_secs: u64,
}

impl Default for CollectConfig {
    fn default() -> Self {
        CollectConfig {
            out: PathBuf::from("articles"),
            user_agent: format!("knowledge-scout/{} (+https://github.com/ai-dev-methodologies/knowledge-scout; ks collect)", env!("CARGO_PKG_VERSION")),
            allow_http: false,
            timeout_secs: 20,
            max_redirects: 5,
            max_bytes: 2 << 20,
            content_types: vec!["text/html".into(), "application/xhtml+xml".into()],
            min_chars: 200,
            rate: RateConfig::default(),
            rules: vec![],
        }
    }
}

impl Default for RateConfig {
    fn default() -> Self {
        RateConfig { min_interval_secs: 5.0, jitter_secs: 3.0, per_hour: 60, per_day: 400, backoff_base_secs: 60.0, backoff_max_secs: 3600.0, max_throttles: 3, max_wait_secs: 120.0 }
    }
}

impl CollectConfig {
    /// A `collect:` section from YAML, validated (for tests and tools).
    pub fn parse_for_test(yaml: &str) -> CollectConfig {
        let c: CollectConfig = serde_yaml::from_str(yaml).expect("collect yaml");
        c.validate().expect("valid collect config");
        c
    }

    pub fn validate(&self) -> Result<()> {
        let at = |m: &str| Error::msg(format!("collect: {m}"));
        let r = &self.rate;
        if self.user_agent.trim().is_empty() || self.user_agent.contains(['\r', '\n']) {
            return Err(at("user_agent must be one non-empty line"));
        }
        if self.timeout_secs < 1 || self.max_bytes < 1 || self.content_types.is_empty() {
            return Err(at("timeout_secs and max_bytes must be at least 1, content_types must not be empty"));
        }
        if !(r.min_interval_secs >= 0.0 && r.jitter_secs >= 0.0 && r.backoff_base_secs > 0.0 && r.backoff_max_secs >= r.backoff_base_secs && r.max_wait_secs >= 0.0) || r.per_hour < 1 || r.per_day < 1
        {
            return Err(at("rate: intervals ≥ 0, backoff_base_secs > 0, backoff_max_secs ≥ backoff_base_secs, per_hour and per_day ≥ 1"));
        }
        for (i, rule) in self.rules.iter().enumerate() {
            let at = |m: &str| Error::msg(format!("collect.rules[{i}]: {m}"));
            if rule.hosts.is_empty() || rule.hosts.iter().any(|h| h.trim().is_empty() || h.contains('/')) {
                return Err(at("hosts must be host patterns like example.com or *.example.com"));
            }
            match (rule.fetcher.as_str(), &rule.exec) {
                ("http", None) => {}
                ("http", Some(_)) => return Err(at("exec is only for fetcher: exec")),
                ("exec", Some(argv)) => {
                    let first = argv.first().map(String::as_str).unwrap_or("");
                    if first.is_empty() {
                        return Err(at("exec must start with an interpreter or a binary"));
                    }
                    if looks_like_script(first) {
                        return Err(at(&format!("exec[0] {first:?} is a script, which would run through its shebang; start exec with its interpreter")));
                    }
                }
                ("exec", None) => return Err(at("fetcher exec needs exec: [argv]")),
                (f, _) => return Err(at(&format!("unknown fetcher {f:?} (known: http, exec)"))),
            }
            if rule.timeout_secs < 1 {
                return Err(at("timeout_secs must be at least 1"));
            }
        }
        Ok(())
    }

    /// The rule serving `host` (lower case), if any.
    pub fn rule_for(&self, host: &str) -> Option<&CollectRule> {
        self.rules.iter().find(|r| r.hosts.iter().any(|p| host_matches(p, host)))
    }
}

/// `example.com` matches that host only; `*.example.com` matches the domain and its subdomains.
pub fn host_matches(pattern: &str, host: &str) -> bool {
    let (p, h) = (pattern.trim().to_ascii_lowercase(), host.to_ascii_lowercase());
    match p.strip_prefix("*.") {
        Some(dom) => h == dom || h.ends_with(&format!(".{dom}")),
        None => h == p,
    }
}

/// One provider: either an external program (`exec`, the contract-v1 protocol) or a built-in one (`builtin`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderConfig {
    /// argv; the first element is an interpreter or a compiled binary, never a script run through its shebang.
    #[serde(default)]
    pub exec: Option<Vec<String>>,
    /// Working directory of `exec`, relative to the discovery directory.
    #[serde(default)]
    pub cwd: Option<PathBuf>,
    /// `google` for the built-in Google search provider.
    #[serde(default)]
    pub builtin: Option<String>,
    /// Channel kinds this provider polls, e.g. `medium.tag`.
    pub kinds: Vec<String>,
    /// A poll that runs longer is killed and counts as failed.
    #[serde(default = "d_timeout")]
    pub timeout_secs: u64,
    /// Items one page shows; `L_c` = items_per_page × pages per poll.
    #[serde(default = "d_items_per_page")]
    pub items_per_page: u32,
    /// Built-in google: the browser profile.
    #[serde(default)]
    pub profile: Option<String>,
    /// Built-in google: only results from the last N days (`after:` in the query).
    #[serde(default = "d_window_days")]
    pub window_days: u32,
    /// Built-in `brave` (an API search provider): its settings. Absent: all defaults.
    #[serde(default)]
    pub api: Option<ApiSearchConfig>,
}

/// The `api:` block of an API search provider (`builtin: brave`, channel kind `brave.search`; docs/discover-api-search.md).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ApiSearchConfig {
    /// The file holding the API key (one line). Must be mode 0600 or it is refused; its content is never logged.
    /// A leading `~/` is the home directory.
    pub key_file: PathBuf,
    /// Most queries per UTC day (persisted in `api-search-state.json`).
    pub per_day: u32,
    /// Most queries in any rolling hour.
    pub per_hour: u32,
    /// Only pages of this age: `pd` (24 h), `pw` (7 days), `pm` (31 days), `py` (365 days) or `YYYY-MM-DDtoYYYY-MM-DD`.
    pub freshness: String,
    /// Results per query, 1..=20.
    pub count: u32,
    pub timeout_secs: u64,
    /// TEST ONLY, never read from discovery.yaml (an `endpoint` key there is an unknown key): replaces the adapter's
    /// endpoint. The CLI sets it only from `apisearch::TEST_ENDPOINT_ENV`; `apisearch::check_endpoint` decides.
    #[serde(skip)]
    pub endpoint: Option<String>,
}

impl Default for ApiSearchConfig {
    fn default() -> Self {
        ApiSearchConfig { key_file: PathBuf::from("~/.ks/keys/brave-search.key"), per_day: 50, per_hour: 10, freshness: "pw".into(), count: 20, timeout_secs: 20, endpoint: None }
    }
}

impl ApiSearchConfig {
    pub fn validate(&self) -> std::result::Result<(), String> {
        if self.per_day < 1 || self.per_hour < 1 || self.timeout_secs < 1 {
            return Err("api: per_day, per_hour and timeout_secs must be at least 1".into());
        }
        if !(1..=20).contains(&self.count) {
            return Err("api: count must be 1..=20".into());
        }
        let f = &self.freshness;
        let range = regex::Regex::new(r"^\d{4}-\d{2}-\d{2}to\d{4}-\d{2}-\d{2}$").expect("static regex");
        let day = |d: &str| crate::discovery::clock::parse_ts(&format!("{d}T00:00:00Z"));
        // a range of real dates, the first not after the second (the API would answer 422 to every query)
        let real_range = range.is_match(f) && matches!((day(&f[..10]), day(&f[12..])), (Some(a), Some(b)) if a <= b);
        if !(matches!(f.as_str(), "pd" | "pw" | "pm" | "py") || real_range) {
            return Err(format!("api: freshness {f:?} must be pd, pw, pm, py or YYYY-MM-DDtoYYYY-MM-DD (real dates, the first not after the second)"));
        }
        if self.key_file.as_os_str().is_empty() {
            return Err("api: key_file must not be empty".into());
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct BudgetConfig {
    /// B: page loads per day. The budget is split between discovery and collection, but only discovery's share is enforced;
    /// `ks collect` is limited per host by its own limiter.
    pub pages_per_day: u32,
    /// Q*: the pending queue length at which discovery gets its smallest share.
    pub queue_target: usize,
    pub discovery_share_min: f64,
    pub discovery_share_max: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct SelectionConfig {
    /// S ≥ tau_hi: auto-accept. Calibration moves it within [tau_hi_min, tau_hi_max].
    pub tau_hi: f64,
    /// S ≤ tau_lo: auto-reject.
    pub tau_lo: f64,
    pub tau_hi_min: f64,
    pub tau_hi_max: f64,
    /// One calibration move.
    pub tau_step: f64,
    /// Target precision of auto-accepts, measured on audit samples.
    pub precision_target: f64,
    /// Audit answers needed before τ_hi moves.
    pub calibration_min_samples: usize,
    /// M: review items shown per day; the rest wait.
    pub review_cap_per_day: usize,
    /// Auto decisions put into the digest per day for a human check.
    pub audit_per_day: usize,
    pub bm25_k1: f64,
    pub bm25_b: f64,
    /// R = 1 − exp(−bm25 / bm25_saturation).
    pub bm25_saturation: f64,
    /// Documents without any profile term added to the corpus for idf (see `score::Corpus`).
    pub background_docs: usize,
    /// The age an undated article is given for F. It lowers the rank; it never rejects an article by itself.
    pub unknown_age_days: f64,
    /// N when no novelty index is available.
    pub novelty_neutral: f64,
    /// The most N gains for a subtopic nothing has covered yet.
    pub gap_bonus: f64,
    /// Terms taken from human-accepted articles into the topic profile.
    pub exemplar_terms: usize,
    pub exemplar_weight: f64,
    /// Score a new article against every topic and file it under the one it matches best; off = only under the topic of
    /// the channel that listed it.
    pub best_topic: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct SchedulerConfig {
    /// EWMA weight of the newest arrival rate.
    pub ewma_alpha: f64,
    /// Beta prior of a channel's acceptance rate.
    pub prior_alpha: f64,
    pub prior_beta: f64,
    /// β of the UCB bonus β·sqrt(ln(N+1)/(n_c+1)).
    pub ucb_beta: f64,
    /// λΔt ≥ urgency_ratio·L: the list may overflow before the next poll.
    pub urgency_ratio: f64,
    pub urgency_boost: f64,
    /// The first poll has no previous one; its rate is taken over this window.
    pub initial_window_hours: f64,
    /// The most pages one poll may read.
    pub max_pages_per_poll: u32,
    /// The kind of channel auto-expansion creates for a tag.
    pub expand_kind: String,
    /// m: accepted articles a tag must appear in.
    pub expand_min_cooccur: usize,
    pub expand_max_per_topic: usize,
    /// n: polls before a channel can be proposed for retirement.
    pub retire_min_polls: u64,
    /// Acceptance below this after n polls: propose retirement.
    pub retire_floor: f64,
    pub new_topic_min_count: usize,
    pub new_topic_window_days: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CardsConfig {
    /// The ks data directory (cards under `<data>/cards`), relative to the discovery directory.
    pub data: PathBuf,
    /// Vocabulary for novelty search; default `<data>/vocab/terms.yaml|yml|json`.
    #[serde(default)]
    pub vocab: Option<PathBuf>,
    #[serde(default)]
    pub novelty: NoveltyBackend,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NoveltyBackend {
    /// ks search over the Redis index (`KS_REDIS_URL`).
    #[default]
    Redis,
    /// The same search over the card files, without Redis.
    File,
    Off,
}

fn d_timeout() -> u64 {
    600
}
fn d_items_per_page() -> u32 {
    10
}
fn d_window_days() -> u32 {
    7
}

impl Default for BudgetConfig {
    fn default() -> Self {
        BudgetConfig { pages_per_day: 600, queue_target: 200, discovery_share_min: 0.2, discovery_share_max: 0.6 }
    }
}

impl Default for SelectionConfig {
    fn default() -> Self {
        SelectionConfig {
            tau_hi: 0.55,
            tau_lo: 0.15,
            tau_hi_min: 0.35,
            tau_hi_max: 0.9,
            tau_step: 0.05,
            precision_target: 0.9,
            calibration_min_samples: 5,
            review_cap_per_day: 10,
            audit_per_day: 3,
            bm25_k1: 1.2,
            bm25_b: 0.75,
            bm25_saturation: 2.0,
            background_docs: 50,
            unknown_age_days: 30.0,
            novelty_neutral: 0.9,
            gap_bonus: 0.1,
            exemplar_terms: 20,
            exemplar_weight: 0.3,
            best_topic: true,
        }
    }
}

impl Default for SchedulerConfig {
    fn default() -> Self {
        SchedulerConfig {
            ewma_alpha: 0.3,
            prior_alpha: 1.0,
            prior_beta: 1.0,
            ucb_beta: 0.5,
            urgency_ratio: 0.8,
            urgency_boost: 1.5,
            initial_window_hours: 168.0,
            max_pages_per_poll: 3,
            expand_kind: "medium.tag".into(),
            expand_min_cooccur: 3,
            expand_max_per_topic: 3,
            retire_min_polls: 10,
            retire_floor: 0.05,
            new_topic_min_count: 5,
            new_topic_window_days: 14.0,
        }
    }
}

impl DiscoveryConfig {
    pub fn parse(yaml: &str) -> Result<DiscoveryConfig> {
        let c: DiscoveryConfig = if yaml.trim().is_empty() { DiscoveryConfig::default() } else { serde_yaml::from_str(yaml).map_err(|e| Error::msg(format!("discovery.yaml: {e}")))? };
        c.validate()?;
        Ok(c)
    }

    pub fn load(path: &Path) -> Result<DiscoveryConfig> {
        let s = std::fs::read_to_string(path).map_err(|e| Error::msg(format!("{}: {e}", path.display())))?;
        DiscoveryConfig::parse(&s).map_err(|e| Error::msg(format!("{}: {e}", path.display())))
    }

    pub fn validate(&self) -> Result<()> {
        let mut served: BTreeMap<&str, &str> = BTreeMap::new();
        for (name, p) in &self.providers {
            let at = |m: &str| Error::msg(format!("providers.{name}: {m}"));
            match (&p.exec, &p.builtin) {
                (Some(argv), None) => {
                    let first = argv.first().map(String::as_str).unwrap_or("");
                    if first.is_empty() {
                        return Err(at("exec must start with an interpreter or a binary"));
                    }
                    if p.api.is_some() {
                        return Err(at("api: is only for builtin: brave"));
                    }
                    if looks_like_script(first) {
                        return Err(at(&format!("exec[0] {first:?} is a script, which would run through its shebang; start exec with its interpreter, e.g. [python3, {first}]")));
                    }
                }
                (None, Some(b)) if b == "google" => {
                    if p.api.is_some() {
                        return Err(at("api: is only for builtin: brave"));
                    }
                }
                (None, Some(b)) if b == "brave" => {
                    if let Some(a) = &p.api {
                        a.validate().map_err(|m| at(&m))?;
                    }
                    if let Some(k) = p.kinds.iter().find(|k| k.as_str() != "brave.search") {
                        return Err(at(&format!("builtin brave serves the kind brave.search, not {k}")));
                    }
                }
                (None, Some(b)) => return Err(at(&format!("unknown builtin {b:?} (known: google, brave)"))),
                _ => return Err(at("set exactly one of exec and builtin")),
            }
            if p.kinds.is_empty() {
                return Err(at("kinds must list the channel kinds it polls"));
            }
            for k in &p.kinds {
                if let Some(other) = served.insert(k, name) {
                    return Err(at(&format!("kind {k} is already served by provider {other}")));
                }
            }
            check(p.timeout_secs >= 1 && p.items_per_page >= 1 && p.window_days >= 1, &format!("providers.{name}: timeout_secs, items_per_page and window_days must be at least 1"))?;
        }
        self.collect.validate()?;
        let s = &self.selection;
        check((0.0..=1.0).contains(&s.tau_lo) && s.tau_lo < s.tau_hi && s.tau_hi <= 1.0, "selection: need 0 ≤ tau_lo < tau_hi ≤ 1")?;
        check(s.tau_hi_min <= s.tau_hi && s.tau_hi <= s.tau_hi_max && s.tau_hi_max <= 1.0, "selection: need tau_hi_min ≤ tau_hi ≤ tau_hi_max ≤ 1")?;
        check(s.tau_step > 0.0 && s.precision_target > 0.0 && s.precision_target <= 1.0, "selection: tau_step must be > 0 and precision_target in (0, 1]")?;
        check(s.bm25_saturation > 0.0 && s.bm25_k1 >= 0.0 && (0.0..=1.0).contains(&s.bm25_b), "selection: need bm25_saturation > 0, bm25_k1 ≥ 0, 0 ≤ bm25_b ≤ 1")?;
        let unit = [s.novelty_neutral, s.gap_bonus];
        check(
            unit.iter().all(|x| (0.0..=1.0).contains(x)) && s.exemplar_weight >= 0.0 && s.unknown_age_days >= 0.0,
            "selection: novelty_neutral and gap_bonus must be in [0, 1], exemplar_weight and unknown_age_days ≥ 0",
        )?;
        let b = &self.budget;
        check(0.0 <= b.discovery_share_min && b.discovery_share_min <= b.discovery_share_max && b.discovery_share_max <= 1.0, "budget: need 0 ≤ discovery_share_min ≤ discovery_share_max ≤ 1")?;
        check(b.queue_target >= 1, "budget: queue_target must be at least 1")?;
        let c = &self.scheduler;
        check(c.ewma_alpha > 0.0 && c.ewma_alpha <= 1.0, "scheduler: ewma_alpha must be in (0, 1]")?;
        check(c.prior_alpha > 0.0 && c.prior_beta > 0.0 && c.initial_window_hours > 0.0, "scheduler: prior_alpha, prior_beta and initial_window_hours must be > 0")?;
        check(
            c.max_pages_per_poll >= 1 && c.urgency_ratio > 0.0 && c.urgency_boost >= 1.0 && c.ucb_beta >= 0.0,
            "scheduler: need max_pages_per_poll ≥ 1, urgency_ratio > 0, urgency_boost ≥ 1, ucb_beta ≥ 0",
        )?;
        Ok(())
    }

    /// The provider serving `kind`, if any.
    pub fn provider_for(&self, kind: &str) -> Option<(&str, &ProviderConfig)> {
        self.providers.iter().find(|(_, p)| p.kinds.iter().any(|k| k == kind)).map(|(n, p)| (n.as_str(), p))
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Topics {
    #[serde(default)]
    pub topics: Vec<Topic>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Topic {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub purpose: String,
    /// w_t: scales a channel's value and an accepted candidate's queue priority.
    #[serde(default = "d_weight")]
    pub weight: f64,
    #[serde(default = "d_half_life")]
    pub half_life_days: f64,
    /// Older articles are rejected by the hard filter; `null` turns the window off.
    #[serde(default = "d_max_age")]
    pub max_age_days: Option<f64>,
    #[serde(default = "d_languages")]
    pub languages: Vec<String>,
    #[serde(default)]
    pub keywords: Keywords,
    #[serde(default)]
    pub subtopics: Vec<Subtopic>,
    /// Seed channels.
    #[serde(default)]
    pub channels: Vec<SeedChannel>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Keywords {
    #[serde(default)]
    pub core: Vec<String>,
    #[serde(default)]
    pub adjacent: Vec<String>,
    #[serde(default)]
    pub exclude: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Subtopic {
    pub id: String,
    #[serde(default)]
    pub keywords: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SeedChannel {
    pub kind: String,
    pub arg: String,
}

fn d_weight() -> f64 {
    1.0
}
fn d_half_life() -> f64 {
    90.0
}
fn d_max_age() -> Option<f64> {
    Some(365.0)
}
fn d_languages() -> Vec<String> {
    vec!["en".into(), "ko".into()]
}

impl Topics {
    pub fn parse(yaml: &str) -> Result<Topics> {
        let t: Topics = if yaml.trim().is_empty() { Topics::default() } else { serde_yaml::from_str(yaml).map_err(|e| Error::msg(format!("topics.yaml: {e}")))? };
        t.validate()?;
        Ok(t)
    }

    pub fn load(path: &Path) -> Result<Topics> {
        let s = std::fs::read_to_string(path).map_err(|e| Error::msg(format!("{}: {e}", path.display())))?;
        Topics::parse(&s).map_err(|e| Error::msg(format!("{}: {e}", path.display())))
    }

    pub fn validate(&self) -> Result<()> {
        let mut ids = std::collections::BTreeSet::new();
        for t in &self.topics {
            let at = |m: &str| Error::msg(format!("topic {:?}: {m}", t.id));
            if t.id.trim().is_empty() {
                return Err(Error::msg("a topic needs a non-empty id"));
            }
            if !ids.insert(t.id.as_str()) {
                return Err(at("duplicate topic id"));
            }
            if !(t.weight.is_finite() && t.weight > 0.0 && t.half_life_days > 0.0 && t.max_age_days.is_none_or(|d| d > 0.0)) {
                return Err(at("weight, half_life_days and max_age_days must be positive"));
            }
            let mut subs = std::collections::BTreeSet::new();
            if let Some(s) = t.subtopics.iter().find(|s| !subs.insert(s.id.as_str())) {
                return Err(at(&format!("duplicate subtopic id {:?}", s.id)));
            }
            if t.channels.iter().any(|c| c.kind.trim().is_empty() || c.arg.trim().is_empty()) {
                return Err(at("every channel needs a kind and an arg"));
            }
        }
        Ok(())
    }

    pub fn get(&self, id: &str) -> Option<&Topic> {
        self.topics.iter().find(|t| t.id == id)
    }
}

/// YAML read as a type the caller owns (the answers file of `ks discover init`).
pub fn from_yaml<T: serde::de::DeserializeOwned>(yaml: &str) -> Result<T> {
    serde_yaml::from_str(yaml).map_err(|e| Error::msg(e.to_string()))
}

fn check(ok: bool, msg: &str) -> Result<()> {
    if ok {
        Ok(())
    } else {
        Err(Error::msg(msg))
    }
}

/// A file name a shebang would run: ks always starts a provider through an explicit interpreter or a binary.
fn looks_like_script(argv0: &str) -> bool {
    let ext = Path::new(argv0).extension().and_then(|e| e.to_str()).unwrap_or("");
    matches!(ext, "py" | "sh" | "bash" | "zsh" | "js" | "mjs" | "cjs" | "ts" | "rb" | "pl")
}

/// The `discovery.yaml` that `ks discover init` writes: every setting at its default, with what it does.
pub const DISCOVERY_TEMPLATE: &str = r#"# ks discover settings. Every value is the default; delete a line to keep it.

# Providers poll channels. An external provider runs as an argv whose first element is an interpreter or a binary
# (never a script run through its shebang) and speaks the discovery protocol v1 on stdin/stdout.
# Nothing is enabled by default: until you uncomment a provider here AND add a channel in topics.yaml, `ks discover poll`
# makes no network request. Enabling a provider is your explicit opt-in.
providers: {}
  # Google through the ks browser daemon (`ks auth google` first). Automated Google queries may violate Google's terms:
  # enable it only if you accept that. It starts a headless Chrome.
  # google:
  #   builtin: google
  #   kinds: [google.search]
  #   window_days: 7           # only results from the last 7 days (an after: date in the query)
  #   items_per_page: 10
  #   timeout_secs: 600
  # An API search provider (no browser, no CAPTCHA): see docs/discover-api-search.md. Save the key to key_file with mode 0600.
  # brave:                   # (a paid or quota-limited API: each query spends your quota)
  #   builtin: brave
  #   kinds: [brave.search]
  #   api:
  #     key_file: ~/.ks/keys/brave-search.key
  #     per_day: 50
  #     per_hour: 10
  #     freshness: pw          # pd | pw | pm | py | YYYY-MM-DDtoYYYY-MM-DD
  #     count: 20
  #     timeout_secs: 20
  # my-provider:
  #   exec: [python3, site_provider.py]
  #   cwd: ../my-provider
  #   kinds: [medium.tag, medium.search, medium.pub, medium.author]
  #   items_per_page: 10
  #   timeout_secs: 600

# The ks data directory whose cards count as already collected; novelty searches them (redis | file | off).
# cards:
#   data: ../my-cards
#   novelty: redis

budget:
  pages_per_day: 600         # B: page loads per day; only discovery's share is enforced (collection has per-host limits)
  queue_target: 200          # Q*: with this many accepted articles waiting, discovery gets its smallest share
  discovery_share_min: 0.2
  discovery_share_max: 0.6

selection:
  tau_hi: 0.55               # S at or above: accepted without review (calibration moves it)
  tau_lo: 0.15               # S at or below: rejected without review
  tau_hi_min: 0.35
  tau_hi_max: 0.9
  tau_step: 0.05
  precision_target: 0.9      # auto-accept precision on audit samples
  calibration_min_samples: 5
  review_cap_per_day: 10     # M: review items shown per day; the rest wait
  audit_per_day: 3           # auto decisions shown for a check per day
  bm25_k1: 1.2
  bm25_b: 0.75
  bm25_saturation: 2.0       # R = 1 - exp(-bm25 / 2.0)
  background_docs: 50
  unknown_age_days: 30       # an undated article counts as a month old
  novelty_neutral: 0.9       # N without a card index
  gap_bonus: 0.1
  exemplar_terms: 20
  exemplar_weight: 0.3
  best_topic: true           # file an article under the topic it matches best, not the one whose channel listed it

scheduler:
  ewma_alpha: 0.3
  prior_alpha: 1.0
  prior_beta: 1.0
  ucb_beta: 0.5
  urgency_ratio: 0.8
  urgency_boost: 1.5
  initial_window_hours: 168
  max_pages_per_poll: 3
  expand_kind: medium.tag
  expand_min_cooccur: 3
  expand_max_per_topic: 3
  retire_min_polls: 10
  retire_floor: 0.05
  new_topic_min_count: 5
  new_topic_window_days: 14

# `ks collect`: fetchers by host. Without rules every URL goes to the built-in HTTPS fetcher (robots.txt respected,
# per-host rate limits). Defaults are shown; see docs/collect.md.
# collect:
#   out: articles
#   rate: {min_interval_secs: 5, jitter_secs: 3, per_hour: 60, per_day: 400}
#   rules:
#     - hosts: ["*.example.com"]
#       fetcher: exec
#       exec: [python3, /path/to/site_fetcher.py]
"#;

/// The `topics.yaml` that `ks discover init` writes: one example topic to edit.
pub const TOPICS_TEMPLATE: &str = r#"# Topics approved by a person. ks reads this file and never writes it.
topics:
  - id: example-topic
    title: Example topic
    purpose: Replace with what this topic is for and what a good article looks like
    weight: 1.0              # w_t
    half_life_days: 90       # F halves every 90 days of age
    max_age_days: 365        # older articles are rejected
    languages: [en, ko]
    keywords:
      core: [agent memory]
      adjacent: [retrieval augmented generation]
      exclude: [crypto]
    subtopics:
      - {id: episodic, keywords: [episodic memory]}
    # Opt in: enable a provider in discovery.yaml, then add a channel it serves, for example
    #   - {kind: brave.search, arg: '"agent memory"'}
    #   - {kind: google.search, arg: '"agent memory" site:example.com'}
    channels: []
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_collector_user_agent_names_the_project_page() {
        let ua = CollectConfig::default().user_agent;
        assert!(ua.contains("(+https://github.com/ai-dev-methodologies/knowledge-scout; ks collect)"), "{ua}");
    }

    #[test]
    fn the_templates_parse_and_state_the_defaults() {
        let c = DiscoveryConfig::parse(DISCOVERY_TEMPLATE).unwrap();
        fn j<T: serde::Serialize>(v: &T) -> serde_json::Value {
            serde_json::to_value(v).unwrap()
        }
        assert_eq!(j(&c.budget), j(&BudgetConfig::default()));
        assert_eq!(j(&c.selection), j(&SelectionConfig::default()));
        assert_eq!(j(&c.scheduler), j(&SchedulerConfig::default()));
        assert_eq!(Topics::parse(TOPICS_TEMPLATE).unwrap().topics.len(), 1);
    }
}
