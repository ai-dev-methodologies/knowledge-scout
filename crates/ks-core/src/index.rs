//! Redis index: cards as RedisJSON documents, a Query Engine index over them, and the application-record stream.
//!
//! Search parity: Redis only fetches a candidate set, the final ranking is `collect::rank_entries` (the same code the
//! file backend uses). The candidate set is a guaranteed superset of the cards that can match:
//!
//! * canonical terms: TAG match on the resolved query terms. The `terms` TAG holds `collect::card_terms(card, vocab)`
//!   computed at `rebuild` (the same function `Entry::new` uses), not the terms stored in the card file;
//! * text terms: `text.contains(term)` is a substring test, so every letter/digit run ("piece") of the term must
//!   occur inside one Redis token. Each piece becomes an infix query `*piece*` over the TEXT fields, which are
//!   indexed with STOPWORDS 0, NOSTEM and WITHSUFFIXTRIE. A term with no piece of 2+ characters (`x`, `++`) can
//!   match anywhere, so every eligible card is fetched;
//! * except common text terms (`collect::common_terms`): every countable term (one piece) is counted first, in one
//!   pipelined round trip, and a common one gets no clause. Its count is the exact number of cards containing it, and
//!   `rank_entries` uses it, so the score and the dropping of cards only it matches are the same as on the file backend.
//!
//! The Rust matcher then re-checks every candidate, so extra candidates cost time but never change the output.
//!
//! Keys, all under one prefix (`KS_KEY_PREFIX`, default `ks:`; `<P>` below):
//!
//! * `<P>meta` (HASH): the build that serves. `schema_version`, card counts, `build_id`, the input fingerprints, and the
//!   `index` and `doc_prefix` of that build. Searches read it first and again at the end (`check_fresh`,
//!   `search_checked`);
//! * one build per rebuild: the RediSearch index `<P>idx:v<schema>:<ms>-<rand>` over the JSON documents
//!   `<P>doc:v<schema>:<ms>-<rand>:<card id>`;
//! * `<P>builds` (SET): every build index that may exist, registered before it is created, so a build that crashed half
//!   way is still found and removed;
//! * `<P>meta-next:<tag>` (HASH, transient, one per build), `<P>rebuild-lock` (string with a TTL), `<P>apply` (the
//!   application stream) and `<P>auth:*` (API keys, see `auth`).
//!
//! A rebuild never touches the build that serves until the new one is complete: it writes and verifies a new build, then
//! switches `<P>meta` to it in one step (RENAME of its staged `<P>meta-next:<tag>`, while the lock still holds the
//! rebuild's token), and only then drops the other builds. The lock token fences every step that touches what another
//! rebuild may own: the switch, the sweep's list of builds, and each of its delete batches (see `sweep`). A rebuild that
//! fails before the switch removes its own build and the old one keeps serving. Index schema 1 (ks 0.3.0 and earlier:
//! one index `<P>idx` over `<P>card:<id>`, rebuilt in place) is refused by `check_fresh` and removed by the next rebuild.
use crate::card::Card;
use crate::collect::{card_terms, common_terms, countable, md_paths, query_terms, rank_entries, unknown_terms, Entry, Found, Query, QueryTerms, Ranking, NON_WORD};
use crate::vocab::Vocab;
use crate::{Error, Result};
use redis::{Connection, Value};
use serde::Serialize;
use serde_json::{json, Map};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// The index layout this binary writes and reads (see the module docs). `check_fresh` and `check_schema` refuse an index
/// whose meta records another version: bump it whenever the key layout, the document shape or the candidate query
/// changes, so an index built by another `ks` is rebuilt instead of silently searched.
pub const SCHEMA_VERSION: &str = "2";
pub const VERDICTS: [&str; 5] = ["A", "B", "C", "excluded", "unknown"];
pub const OUTCOMES: [&str; 3] = ["success", "failed", "partial"];
pub const MAX_TEXT_BYTES: usize = 2048;
pub const MAX_APPLICATIONS: usize = 100_000;
const DEFAULT_PREFIX: &str = "ks:";
const TEXT_FIELDS: [&str; 5] = ["title", "summary", "problems", "limits", "elements"];
const PAGE: usize = 1000;
const BATCH: usize = 500;
/// How long `<prefix>rebuild-lock` lives. A rebuild of about a thousand cards takes well under a second, and even a
/// pool twenty times larger takes seconds; one Redis call may wait up to the 300 s read timeout before it fails.
/// 15 minutes outlasts any rebuild that can still succeed by a wide margin, and is the longest a crashed `ks` (which
/// never releases it) blocks the next rebuild.
const REBUILD_LOCK_MS: u64 = 15 * 60 * 1000;
/// Delete the lock only while it still holds the caller's token, in one step (a lock that expired and was taken by
/// another rebuild is left alone).
const UNLOCK_LUA: &str = "if redis.call('GET', KEYS[1]) == ARGV[1] then return redis.call('DEL', KEYS[1]) else return 0 end";
/// The switch: replace the meta hash (KEYS[3]) with the staged one (KEYS[2]) only while the lock (KEYS[1]) still holds
/// the caller's token ARGV[1]; returns 1 when switched. RENAME is one atomic step that either happens whole or not at
/// all, so no search ever reads a half-written meta, and no field of the earlier meta is left.
const SWITCH_META_LUA: &str = "if redis.call('GET', KEYS[1]) ~= ARGV[1] then redis.call('DEL', KEYS[2]) return 0 end \
     redis.call('RENAME', KEYS[2], KEYS[3]) return 1";
/// The sweep's list of builds: SMEMBERS of KEYS[2] only while the lock (KEYS[1]) holds ARGV[1], else nil. A build
/// another rebuild registers after taking the lock is never in it.
const SWEEP_BUILDS_LUA: &str = "if redis.call('GET', KEYS[1]) ~= ARGV[1] then return false end return redis.call('SMEMBERS', KEYS[2])";
/// UNLINK KEYS[2..] only while the lock (KEYS[1]) holds ARGV[1]; returns how many keys were asked for, or -1.
const UNLINK_LOCKED_LUA: &str = "if redis.call('GET', KEYS[1]) ~= ARGV[1] then return -1 end \
     for i = 2, #KEYS do redis.call('UNLINK', KEYS[i]) end return #KEYS - 1";

/// One build of the index: its RediSearch index and the key prefix of its JSON documents.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Build {
    index: String,
    docs: String,
}

impl Build {
    /// A new build under `prefix`: `<prefix>idx:v<schema>:<unix ms>-<8 hex>` over `<prefix>doc:v<schema>:<same tag>:`.
    /// The random part keeps two builds apart even if the clock repeats a millisecond.
    fn new(prefix: &str) -> Result<Build> {
        let ms = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
        let tag = format!("v{SCHEMA_VERSION}:{ms}-{}", &random_hex()?[..8]);
        Ok(Build { index: format!("{prefix}idx:{tag}"), docs: format!("{prefix}doc:{tag}:") })
    }

    /// The build a meta names, if it names one (index schema 2 always does).
    fn of_meta(meta: &BTreeMap<String, String>) -> Option<Build> {
        Some(Build { index: meta.get("index")?.clone(), docs: meta.get("doc_prefix")?.clone() })
    }
}

/// The schema check shared by `check_fresh` and `check_schema`.
fn schema_matches(meta: &BTreeMap<String, String>, rebuild_hint: &str) -> Result<()> {
    match meta.get("schema_version") {
        Some(v) if v == SCHEMA_VERSION => Ok(()),
        v => Err(Error::msg(format!(
            "redis: the card index was built for index schema {} but this `ks` reads index schema {SCHEMA_VERSION} (it was built by another `ks` version); run `{rebuild_hint}`",
            v.map_or("(none)", String::as_str)
        ))),
    }
}

fn missing_index() -> Error {
    Error::msg("redis: the card index does not exist; run `ks index rebuild --data <dir>` first (it reads <dir>/vocab/terms.yaml|yml|json, or pass --vocab <file>)")
}

/// 128 random bits as hex, for rebuild lock tokens and build ids.
fn random_hex() -> Result<String> {
    use std::io::Read;
    let mut b = [0u8; 16];
    std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut b)).map_err(|e| Error::msg(format!("/dev/urandom: {e}")))?;
    Ok(hex::encode(b))
}

pub(crate) fn rerr(e: redis::RedisError) -> Error {
    // RedisError's Display never contains the connection URL (and so never the password).
    Error::msg(format!("redis: {e}"))
}

/// The Redis URL and key prefix `Index::from_env` uses (see there). The URL may embed the password: never print it.
pub fn env_url_and_prefix() -> Result<(String, String)> {
    let env = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
    let url = match env("KS_REDIS_URL") {
        Some(u) => u,
        None => {
            let mut u = url::Url::parse(&format!("redis://{}:{}", env("KS_REDIS_HOST").unwrap_or_else(|| "127.0.0.1".into()), env("KS_REDIS_PORT").unwrap_or_else(|| "6379".into())))
                .map_err(|_| Error::msg("redis: invalid KS_REDIS_HOST/KS_REDIS_PORT"))?;
            if let Some(pw) = env("KS_REDIS_PASSWORD") {
                let _ = u.set_password(Some(&pw));
            }
            u.to_string()
        }
    };
    Ok((url, env("KS_KEY_PREFIX").unwrap_or_else(|| DEFAULT_PREFIX.into())))
}

pub struct Index {
    con: Connection,
    prefix: String,
    search_config_checked: bool,
}

/// The `meta` that `check_fresh` accepted, for `search_checked`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checked(BTreeMap<String, String>);

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RebuildReport {
    pub cards: usize,
    pub eligible: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub git_sha: Option<String>,
    /// Set when the new build serves but removing the older builds failed. They waste memory only; the next rebuild
    /// removes them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cleanup_error: Option<String>,
}

/// What an index was built from, as two cheap fingerprints: `rebuild_with` stores them in `meta`, `check_fresh` compares
/// them with the files as they are now, so a search never runs against an index that no longer matches its inputs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fingerprints {
    /// sha256 (hex) of the vocabulary file's bytes.
    pub vocab_fp: String,
    /// sha256 (hex) over the sorted card file list with each file's size and modification time (see `cards_fingerprint`).
    pub cards_fp: String,
}

impl Fingerprints {
    /// Fingerprints of the files as they are on disk now. Take them before reading the files for a rebuild: a file that
    /// changes in between then makes the index read as stale instead of passing as current.
    pub fn of_files(vocab_file: &Path, cards_dir: &Path) -> Result<Fingerprints> {
        let bytes = std::fs::read(vocab_file).map_err(|e| Error::msg(format!("{}: cannot read vocabulary ({e})", vocab_file.display())))?;
        Ok(Fingerprints { vocab_fp: hex::encode(Sha256::digest(bytes)), cards_fp: cards_fingerprint(cards_dir)? })
    }
}

/// sha256 over every `*.md` file under `dir` (the files `collect::load_cards` reads): relative path, size and modification
/// time in nanoseconds, in sorted path order. Only `stat` calls, no file is read. Ceiling: a card rewritten with the same
/// size inside the filesystem's timestamp granularity (or with its mtime restored) is not noticed; upgrade to hashing
/// the contents if that ever happens in practice.
pub fn cards_fingerprint(dir: &Path) -> Result<String> {
    let mut h = Sha256::new();
    for p in md_paths(dir)? {
        let md = std::fs::symlink_metadata(&p).map_err(|e| Error::msg(format!("{}: {e}", p.display())))?;
        let mtime = md.modified().map_err(|e| Error::msg(format!("{}: {e}", p.display())))?;
        let nanos = mtime.duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let rel = p.strip_prefix(dir).unwrap_or(&p).to_string_lossy();
        h.update(format!("{rel}\0{}\0{nanos}\n", md.len()));
    }
    Ok(hex::encode(h.finalize()))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Application {
    pub task: String,
    pub card: String,
    pub verdict: String,
    pub reason: String,
    pub outcome: Option<String>,
}

impl Application {
    /// Checks done before anything is sent: task, card and reason present; card a 16-hex card id;
    /// task and reason at most 2048 bytes each; known verdict and outcome.
    pub fn validate(&self) -> Result<()> {
        let blank = |s: &str| s.trim().is_empty();
        if blank(&self.task) || blank(&self.card) || blank(&self.reason) {
            return Err(Error::msg("record: task, card and reason must not be empty"));
        }
        if self.card.len() != 16 || !self.card.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(Error::msg("record: card must be a card id of 16 hex characters"));
        }
        if self.task.len() > MAX_TEXT_BYTES || self.reason.len() > MAX_TEXT_BYTES {
            return Err(Error::msg(format!("record: task and reason must be at most {MAX_TEXT_BYTES} bytes each")));
        }
        if !VERDICTS.contains(&self.verdict.as_str()) {
            return Err(Error::msg(format!("record: verdict must be one of {}", VERDICTS.join("|"))));
        }
        if let Some(o) = &self.outcome {
            if !OUTCOMES.contains(&o.as_str()) {
                return Err(Error::msg(format!("record: outcome must be one of {}", OUTCOMES.join("|"))));
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Dump {
    pub appended: usize,
    pub total: usize,
}

/// A card as stored in `$.card`: the frontmatter fields plus the two body sections.
pub fn card_to_json(card: &Card) -> serde_json::Value {
    let mut v = serde_json::to_value(card).expect("card serializes");
    v["summary"] = json!(card.summary);
    v["limits"] = json!(card.limits);
    v
}

pub fn card_from_json(v: &serde_json::Value) -> Result<Card> {
    let mut card: Card = serde_json::from_value(v.clone()).map_err(|e| Error::msg(format!("indexed card: {e}")))?;
    card.summary = v.get("summary").and_then(|s| s.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default();
    card.limits = v.get("limits").and_then(|s| s.as_str()).unwrap_or_default().to_string();
    Ok(card)
}

/// Backslash-escape everything Redis query syntax treats as punctuation or space (ASCII), except `_`.
pub fn escape_tag(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if (c.is_ascii_punctuation() && c != '_') || c.is_whitespace() {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// The Redis clause that matches every card whose text contains `term` (and maybe more), or None when the term has no
/// piece of two or more characters and can match anywhere.
fn text_clause(term: &str) -> Option<String> {
    let pieces: Vec<String> = NON_WORD.split(term).filter(|p| p.chars().count() >= 2).map(|p| format!("*{p}*")).collect();
    (!pieces.is_empty()).then(|| format!("@{}:({})", TEXT_FIELDS.join("|"), pieces.join(" ")))
}

/// The Redis query that fetches a superset of the candidate cards of `t` (see the module docs), or None when the query
/// has no terms at all. The `common` text terms (`collect::common_terms`) get no clause: they are counted, not fetched.
pub fn candidate_query(t: &QueryTerms, common: &HashMap<String, usize>) -> Option<String> {
    let mut clauses: Vec<String> = vec![];
    if !t.canon.is_empty() {
        clauses.push(format!("@terms:{{{}}}", t.canon.iter().map(|c| escape_tag(c)).collect::<Vec<_>>().join("|")));
    }
    for term in t.text_terms.iter().filter(|w| !common.contains_key(*w)) {
        match text_clause(term) {
            Some(c) => clauses.push(c),
            None => return Some("@eligible:{1}".to_string()),
        }
    }
    if clauses.is_empty() {
        return None;
    }
    Some(format!("@eligible:{{1}} ({})", clauses.join(" | ")))
}

fn lower(s: &str) -> String {
    s.to_lowercase()
}

fn doc(card: &Card, vocab: &Vocab) -> serde_json::Value {
    let terms = card_terms(card, vocab);
    json!({
        "id": card.id,
        "eligible": if card.skip_reason.is_none() { "1" } else { "0" },
        "terms": terms,
        "title": lower(card.title.as_deref().unwrap_or("")),
        "summary": lower(&card.summary.join("\n")),
        "problems": lower(&card.problems.join("\n")),
        "limits": lower(&card.limits),
        "elements": lower(&card.reusable_elements.iter().map(|e| e.desc.as_str()).collect::<Vec<_>>().join("\n")),
        "card": card_to_json(card),
    })
}

fn as_string(v: &Value) -> Option<String> {
    match v {
        Value::BulkString(b) => String::from_utf8(b.clone()).ok(),
        Value::SimpleString(s) => Some(s.clone()),
        _ => None,
    }
}

fn git_sha(dir: &Path) -> Option<String> {
    let git = |args: &[&str]| -> Option<String> {
        let o = std::process::Command::new("git").arg("-C").arg(dir).args(args).output().ok()?;
        o.status.success().then(|| String::from_utf8_lossy(&o.stdout).trim().to_string()).filter(|s| !s.is_empty())
    };
    let top = std::fs::canonicalize(git(&["rev-parse", "--show-toplevel"])?).ok()?;
    (top == std::fs::canonicalize(dir).ok()?).then(|| git(&["rev-parse", "HEAD"])).flatten()
}

pub(crate) fn glob_escape(s: &str) -> String {
    s.chars().flat_map(|c| if "*?[]\\".contains(c) { vec!['\\', c] } else { vec![c] }).collect()
}

impl Index {
    pub fn connect(url: &str, prefix: &str) -> Result<Index> {
        if prefix.is_empty() {
            return Err(Error::msg("redis key prefix must not be empty"));
        }
        let client = redis::Client::open(url).map_err(rerr)?;
        let con = client.get_connection_with_timeout(Duration::from_secs(5)).map_err(rerr)?;
        con.set_read_timeout(Some(Duration::from_secs(300))).map_err(rerr)?;
        Ok(Index { con, prefix: prefix.to_string(), search_config_checked: false })
    }

    /// `KS_REDIS_URL`, or `redis://[:KS_REDIS_PASSWORD@]KS_REDIS_HOST:KS_REDIS_PORT` (127.0.0.1:6379 by default).
    /// Key prefix: `KS_KEY_PREFIX` (default `ks:`). The password is only ever read from the environment.
    pub fn from_env() -> Result<Index> {
        let (url, prefix) = env_url_and_prefix()?;
        Index::connect(&url, &prefix)
    }

    fn k(&mut self, suffix: &str) -> String {
        format!("{}{suffix}", self.prefix)
    }

    fn q<T: redis::FromRedisValue>(&mut self, cmd: &redis::Cmd) -> Result<T> {
        cmd.query(&mut self.con).map_err(rerr)
    }

    /// FT.DROPINDEX (the documents stay; callers delete them), a missing index included.
    fn drop_index(&mut self, name: &str) -> Result<()> {
        match redis::cmd("FT.DROPINDEX").arg(name).query::<()>(&mut self.con) {
            Ok(()) => Ok(()),
            Err(e) if ["index not found", "unknown index", "no such index"].iter().any(|m| e.to_string().to_lowercase().contains(m)) => Ok(()),
            Err(e) => Err(rerr(e)),
        }
    }

    fn unlink_matching(&mut self, pattern: &str) -> Result<()> {
        self.unlink_matching_if(pattern, |_| true)
    }

    /// UNLINK every key that matches the glob `pattern` and for which `unlink` returns true.
    fn unlink_matching_if(&mut self, pattern: &str, unlink: impl Fn(&str) -> bool) -> Result<()> {
        let mut cursor: u64 = 0;
        loop {
            let (next, mut keys): (u64, Vec<String>) = redis::cmd("SCAN").arg(cursor).arg("MATCH").arg(pattern).arg("COUNT").arg(1000).query(&mut self.con).map_err(rerr)?;
            keys.retain(|k| unlink(k));
            if !keys.is_empty() {
                redis::cmd("UNLINK").arg(&keys).query::<()>(&mut self.con).map_err(rerr)?;
            }
            if next == 0 {
                return Ok(());
            }
            cursor = next;
        }
    }

    /// `unlink_matching_if` for the sweep: each batch is deleted in one step that first checks that
    /// `<prefix>rebuild-lock` still holds `token` (`UNLINK_LOCKED_LUA`). Another rebuild writes keys only after it took
    /// the lock, so no key it wrote is ever deleted here. Fails at the first batch the lock no longer allows.
    fn unlink_locked(&mut self, token: &str, pattern: &str, unlink: impl Fn(&str) -> bool) -> Result<()> {
        let lock = self.k("rebuild-lock");
        let mut cursor: u64 = 0;
        loop {
            let (next, mut keys): (u64, Vec<String>) = redis::cmd("SCAN").arg(cursor).arg("MATCH").arg(pattern).arg("COUNT").arg(1000).query(&mut self.con).map_err(rerr)?;
            keys.retain(|k| unlink(k));
            for chunk in keys.chunks(BATCH) {
                let n: i64 = self.q(redis::cmd("EVAL").arg(UNLINK_LOCKED_LUA).arg(chunk.len() + 1).arg(&lock).arg(chunk).arg(token))?;
                if n < 0 {
                    return Err(Error::msg("the rebuild lock expired during the cleanup, so the rest was left alone"));
                }
            }
            if next == 0 {
                return Ok(());
            }
            cursor = next;
        }
    }

    /// Build a new index over `cards`, verify it, switch `meta` to it, then drop the older builds (see the module docs);
    /// until the switch the build that serves now keeps serving, also when this rebuild fails. One document per card id:
    /// the first card with an id wins, the rule `pool::load_pool` and `ks_get` apply. The application stream and the API
    /// keys are kept. Cards are not validated here: `ks index rebuild` passes the cards `pool::load_pool` accepted.
    /// The `terms` TAG is `collect::card_terms(card, vocab)`, the same terms file matching uses, so the vocabulary at
    /// rebuild time is the one `search` must be given: after the vocabulary changes, rebuild.
    /// The `meta` written here has no fingerprints, so `check_fresh` refuses it; `ks` uses `rebuild_with`.
    pub fn rebuild(&mut self, cards: &[Card], vocab: &Vocab, data_dir: Option<&Path>) -> Result<RebuildReport> {
        self.rebuild_inner(cards, vocab, data_dir, None)
    }

    /// `rebuild`, and record `fp` (the fingerprints of the vocabulary file and card files that `cards` and `vocab` were
    /// read from, taken before reading them) in `meta` for `check_fresh`.
    pub fn rebuild_with(&mut self, cards: &[Card], vocab: &Vocab, data_dir: Option<&Path>, fp: &Fingerprints) -> Result<RebuildReport> {
        self.rebuild_inner(cards, vocab, data_dir, Some(fp))
    }

    /// Take `<prefix>rebuild-lock` (`SET NX PX` with a fresh random token) and return the token for `unlock_rebuild`.
    /// Refused while another rebuild holds it. `rebuild` and `rebuild_with` take and release it themselves.
    pub fn lock_rebuild(&mut self) -> Result<String> {
        let key = self.k("rebuild-lock");
        let token = random_hex()?;
        let got: Option<String> = self.q(redis::cmd("SET").arg(&key).arg(&token).arg("NX").arg("PX").arg(REBUILD_LOCK_MS))?;
        match got {
            Some(_) => Ok(token),
            None => Err(Error::msg(format!(
                "redis: another `ks index rebuild` is running on this index ({key} is held); wait until it ends, then rebuild again; \
                 if no other rebuild is running, the lock was left by a rebuild that crashed: it expires by itself at most {} minutes after it was taken",
                REBUILD_LOCK_MS / 60_000
            ))),
        }
    }

    /// Release `<prefix>rebuild-lock` if it still holds `token`; returns whether it did.
    pub fn unlock_rebuild(&mut self, token: &str) -> Result<bool> {
        let key = self.k("rebuild-lock");
        let n: i64 = self.q(redis::cmd("EVAL").arg(UNLOCK_LUA).arg(1).arg(&key).arg(token))?;
        Ok(n == 1)
    }

    fn rebuild_inner(&mut self, cards: &[Card], vocab: &Vocab, data_dir: Option<&Path>, fp: Option<&Fingerprints>) -> Result<RebuildReport> {
        let token = self.lock_rebuild()?;
        let res = self.rebuild_locked(&token, cards, vocab, data_dir, fp);
        let unlocked = self.unlock_rebuild(&token);
        let report = res?;
        match unlocked {
            Ok(true) => Ok(report),
            Ok(false) => Err(Error::msg("redis: the rebuild lock expired before this rebuild ended, so another rebuild may have run at the same time; rebuild again")),
            Err(e) => Err(Error::msg(format!("{e} (the index was rebuilt, but its rebuild lock could not be released; it expires by itself)"))),
        }
    }

    fn rebuild_locked(&mut self, token: &str, cards: &[Card], vocab: &Vocab, data_dir: Option<&Path>, fp: Option<&Fingerprints>) -> Result<RebuildReport> {
        let mut seen: HashSet<&str> = HashSet::new();
        let unique: Vec<&Card> = cards.iter().filter(|c| seen.insert(c.id.as_str())).collect();
        let docs: Vec<(String, serde_json::Value)> = unique.iter().map(|c| (c.id.clone(), doc(c, vocab))).collect();
        let eligible = unique.iter().filter(|c| c.skip_reason.is_none()).count();
        let sha = data_dir.and_then(git_sha);
        let mut fields: Vec<(&str, String)> = vec![("schema_version", SCHEMA_VERSION.to_string()), ("card_count", docs.len().to_string()), ("eligible_count", eligible.to_string())];
        // new on every rebuild, so `search_checked` notices a rebuild even from the very same files
        fields.push(("build_id", random_hex()?));
        if let Some(s) = &sha {
            fields.push(("git_sha", s.clone()));
        }
        if let Some(fp) = fp {
            fields.push(("vocab_fp", fp.vocab_fp.clone()));
            fields.push(("cards_fp", fp.cards_fp.clone()));
        }
        let cleanup_error = self.build_and_switch(token, &docs, eligible, fields)?;
        Ok(RebuildReport { cards: docs.len(), eligible, git_sha: sha, cleanup_error })
    }

    /// Write `docs` (card id, document) into a new build, verify it holds `docs.len()` documents of which `eligible` are
    /// eligible, and switch `meta` to it (`meta_fields` plus the build's `index` and `doc_prefix`). Any failure up to
    /// and including the switch removes the new build and returns the error: the build that served keeps serving. After
    /// the switch the other builds are dropped; a failure there is returned as `Ok(Some(message))`.
    fn build_and_switch(&mut self, token: &str, docs: &[(String, serde_json::Value)], eligible: usize, mut meta_fields: Vec<(&str, String)>) -> Result<Option<String>> {
        let b = Build::new(&self.prefix)?;
        meta_fields.push(("index", b.index.clone()));
        meta_fields.push(("doc_prefix", b.docs.clone()));
        let built = self.write_build(&b, docs).and_then(|()| self.verify_build(&b, docs.len(), eligible)).and_then(|()| self.write_meta(token, &b, &meta_fields));
        if let Err(e) = built {
            return Err(match self.remove_build(&b) {
                Ok(()) => e,
                Err(c) => Error::msg(format!("{e} (removing the unfinished build {} also failed: {c}; the next rebuild removes it)", b.index)),
            });
        }
        Ok(self.sweep(token, &b).err().map(|e| format!("the new index serves, but the older builds could not be removed: {e}; the next rebuild removes them")))
    }

    /// Register `b` in `<prefix>builds`, create its index over its (empty) document prefix, then write the documents.
    fn write_build(&mut self, b: &Build, docs: &[(String, serde_json::Value)]) -> Result<()> {
        // registered before it exists, so a rebuild that crashes from here on leaves a build the next sweep finds
        let builds = self.k("builds");
        self.q::<()>(redis::cmd("SADD").arg(&builds).arg(&b.index))?;
        let mut create = redis::cmd("FT.CREATE");
        create.arg(&b.index).arg("ON").arg("JSON").arg("PREFIX").arg(1).arg(&b.docs).arg("STOPWORDS").arg(0).arg("SCHEMA");
        create.arg("$.terms[*]").arg("AS").arg("terms").arg("TAG");
        create.arg("$.eligible").arg("AS").arg("eligible").arg("TAG");
        for f in TEXT_FIELDS {
            create.arg(format!("$.{f}")).arg("AS").arg(f).arg("TEXT").arg("NOSTEM").arg("WITHSUFFIXTRIE");
        }
        self.q::<()>(&create)?;
        for chunk in docs.chunks(BATCH) {
            let mut pipe = redis::pipe();
            for (id, d) in chunk {
                pipe.cmd("JSON.SET").arg(format!("{}{id}", b.docs)).arg("$").arg(d.to_string()).ignore();
            }
            pipe.query::<()>(&mut self.con).map_err(rerr)?;
        }
        Ok(())
    }

    /// The new index must hold every document that was written, with the expected number of eligible ones. A document
    /// the Query Engine could not index (it counts it as an indexing failure and leaves it out) would otherwise vanish
    /// from search without an error. The index was created over an empty key prefix before any document was written,
    /// so each document was indexed as it was written (there is no background scan to wait for): the counts are final.
    fn verify_build(&mut self, b: &Build, total: usize, eligible: usize) -> Result<()> {
        let got = (self.count(b, "*")?, self.count(b, "@eligible:{1}")?);
        if got != (total, eligible) {
            return Err(Error::msg(format!(
                "redis: verification failed: the new index {} holds {} cards ({} eligible) but {total} ({eligible} eligible) were written; \
                 the index that served before keeps serving; see FT.INFO {} (hash_indexing_failures) and rebuild again",
                b.index, got.0, got.1, b.index
            )));
        }
        Ok(())
    }

    /// Drop the index of `b`, delete its documents and the staged meta, and unregister it. A missing index is fine.
    fn remove_build(&mut self, b: &Build) -> Result<()> {
        self.drop_index(&b.index)?;
        self.unlink_matching(&format!("{}*", glob_escape(&b.docs)))?;
        let (next, builds) = (self.staged_meta(b), self.k("builds"));
        self.q::<()>(redis::cmd("DEL").arg(&next))?;
        self.q::<()>(redis::cmd("SREM").arg(&builds).arg(&b.index))
    }

    /// After a switch to `keep`: drop every other registered build and the index of schema 1 (`<prefix>idx`), then
    /// delete every document that is not `keep`'s (`<prefix>doc:*`, which also catches the documents of a build whose
    /// index is already gone, and the schema 1 `<prefix>card:*`) and the staged metas crashed builds left
    /// (`<prefix>meta-next:*`), and only then unregister the dropped builds. A rebuild that took an expired lock must not
    /// lose its build under it, so this is fenced by the lock token: the list of builds is read in the same step that
    /// checks the token (a build registered later is not in it), and every delete batch checks it again
    /// (`unlink_locked`). Dropping a listed index needs no check: only builds registered while this rebuild held the
    /// lock are listed, and none of them serves after the switch.
    fn sweep(&mut self, token: &str, keep: &Build) -> Result<()> {
        let (lock, builds) = (self.k("rebuild-lock"), self.k("builds"));
        let listed: Option<Vec<String>> = self.q(redis::cmd("EVAL").arg(SWEEP_BUILDS_LUA).arg(2).arg(&lock).arg(&builds).arg(token))?;
        let Some(listed) = listed else {
            return Err(Error::msg("the rebuild lock expired, so the other builds were left alone"));
        };
        let others: Vec<String> = listed.into_iter().filter(|n| *n != keep.index).collect();
        for name in &others {
            self.drop_index(name)?;
        }
        let legacy = self.k("idx");
        self.drop_index(&legacy)?;
        let (docs, legacy_docs, staged) = (self.k("doc:"), self.k("card:"), self.k("meta-next:"));
        let pattern = format!("{}*", glob_escape(&self.prefix));
        self.unlink_locked(token, &pattern, |k| (k.starts_with(&docs) && !k.starts_with(&keep.docs)) || k.starts_with(&legacy_docs) || k.starts_with(&staged))?;
        if !others.is_empty() {
            self.q::<()>(redis::cmd("SREM").arg(&builds).arg(&others))?;
        }
        Ok(())
    }

    /// Where the meta of `b` is staged before the switch: `<prefix>meta-next:<b's tag>`, one key per build, so a rebuild
    /// whose lock expired can neither overwrite nor delete the meta another rebuild staged.
    fn staged_meta(&mut self, b: &Build) -> String {
        let idx = self.k("idx:");
        let tag = b.index.strip_prefix(&idx).unwrap_or(&b.index).to_string();
        self.k(&format!("meta-next:{tag}"))
    }

    /// The switch: stage `fields` (`stage_meta`), then replace `meta` with them in one step while
    /// `<prefix>rebuild-lock` still holds `token` (`switch_meta`). A rebuild whose lock expired (and may have been
    /// taken by another rebuild meanwhile) switches nothing and fails.
    fn write_meta(&mut self, token: &str, b: &Build, fields: &[(&str, String)]) -> Result<()> {
        self.stage_meta(b, fields)?;
        self.switch_meta(token, b)
    }

    fn stage_meta(&mut self, b: &Build, fields: &[(&str, String)]) -> Result<()> {
        let next = self.staged_meta(b);
        let mut stage = redis::pipe();
        stage.cmd("DEL").arg(&next).ignore();
        stage.cmd("HSET").arg(&next);
        for (k, v) in fields {
            stage.arg(*k).arg(v);
        }
        stage.ignore();
        stage.query::<()>(&mut self.con).map_err(rerr)
    }

    /// RENAME the staged meta of `b` over `meta` while the lock holds `token` (`SWITCH_META_LUA`).
    fn switch_meta(&mut self, token: &str, b: &Build) -> Result<()> {
        let (lock, next, meta) = (self.k("rebuild-lock"), self.staged_meta(b), self.k("meta"));
        let switched: i64 = self.q(redis::cmd("EVAL").arg(SWITCH_META_LUA).arg(3).arg(&lock).arg(&next).arg(&meta).arg(token))?;
        if switched != 1 {
            return Err(Error::msg(
                "redis: the rebuild lock expired before this rebuild could write the index meta, so another rebuild may have run at the same time; the meta was not written; rebuild again",
            ));
        }
        Ok(())
    }

    pub fn meta(&mut self) -> Result<BTreeMap<String, String>> {
        let key = self.k("meta");
        self.q(redis::cmd("HGETALL").arg(key))
    }

    /// Fail closed when the index no longer matches the vocabulary file and card files it was built from: `current` are
    /// their fingerprints now (`Fingerprints::of_files`), `rebuild_hint` is the command that rebuilds (shown in the
    /// error). An index built for another `SCHEMA_VERSION` (by another `ks` version) is refused first. An index without
    /// fingerprints (built by `rebuild`, or by an older `ks`) or without a build id (an older `ks`: `search_checked`
    /// could not tell a rebuild from the same files) cannot be checked and is refused too. Call it right before
    /// `search_checked` on every Redis search; the file backend has no index to go stale.
    pub fn check_fresh(&mut self, current: &Fingerprints, rebuild_hint: &str) -> Result<Checked> {
        let meta = self.meta()?;
        if meta.is_empty() {
            return Err(Error::msg(format!("redis: the card index does not exist; run `{rebuild_hint}`")));
        }
        schema_matches(&meta, rebuild_hint)?;
        if Build::of_meta(&meta).is_none() {
            return Err(Error::msg(format!("redis: the card index meta names no index; run `{rebuild_hint}`")));
        }
        let (Some(vocab_fp), Some(cards_fp), Some(_)) = (meta.get("vocab_fp"), meta.get("cards_fp"), meta.get("build_id")) else {
            return Err(Error::msg(format!(
                "redis: the card index was built without fingerprints or a build id (by an older `ks index rebuild`), so it cannot be checked against the vocab file and card files; run `{rebuild_hint}`"
            )));
        };
        let changed: Vec<&str> = [("the vocab file", *vocab_fp != current.vocab_fp), ("the card files", *cards_fp != current.cards_fp)].into_iter().filter(|(_, c)| *c).map(|(what, _)| what).collect();
        if changed.is_empty() {
            return Ok(Checked(meta));
        }
        Err(Error::msg(format!("redis: the card index is stale: {} changed since it was built; run `{rebuild_hint}`", changed.join(" and "))))
    }

    /// Refuse an index built for another `SCHEMA_VERSION`, with the command that rebuilds it. For reads that do not go
    /// through `check_fresh` (`ks_get`), so they refuse the same index search refuses. A missing index passes: there is
    /// nothing to disagree with.
    pub fn check_schema(&mut self, rebuild_hint: &str) -> Result<()> {
        let meta = self.meta()?;
        if meta.is_empty() {
            return Ok(());
        }
        schema_matches(&meta, rebuild_hint)
    }

    /// Queries are only a superset filter if wildcard expansion is not capped and a timeout fails instead of returning
    /// partial results (both are silent defaults in the Query Engine); the timeout itself must be finite so a runaway
    /// query cannot hang the server. These come from the server's own config (docker-compose.yml): verify, never change.
    fn ensure_search_config(&mut self) -> Result<()> {
        if self.search_config_checked {
            return Ok(());
        }
        type Check = (&'static str, &'static str, fn(&str) -> bool);
        let checks: [Check; 3] = [
            ("search-max-prefix-expansions", "at least 1000000", |v| v.parse::<u64>().is_ok_and(|n| n >= 1_000_000)),
            ("search-timeout", "a finite timeout above 0 ms (10000)", |v| v.parse::<u64>().is_ok_and(|n| n > 0)),
            ("search-on-timeout", "FAIL", |v| v.eq_ignore_ascii_case("fail")),
        ];
        for (name, want, ok) in checks {
            let cur: Vec<String> = self.q(redis::cmd("CONFIG").arg("GET").arg(name))?;
            let cur = cur.get(1).cloned().unwrap_or_default();
            if !ok(&cur) {
                return Err(Error::msg(format!(
                    "redis: refusing to search: {name} is {cur:?} but must be {want}. The settings come from docker-compose.yml \
                     (loadmodule ... MAXPREFIXEXPANSIONS 1000000000 TIMEOUT 10000 ON_TIMEOUT FAIL); restart the container with them: \
                     docker compose up -d --force-recreate redis"
                )));
            }
        }
        self.search_config_checked = true;
        Ok(())
    }

    fn search_cmd(&mut self, b: &Build, query: &str, offset: usize, count: usize) -> Result<(usize, Vec<String>)> {
        let reply: Vec<Value> = redis::cmd("FT.SEARCH").arg(&b.index).arg(query).arg("NOCONTENT").arg("LIMIT").arg(offset).arg(count).arg("DIALECT").arg(2).query(&mut self.con).map_err(|e| {
            if e.to_string().to_lowercase().contains("index not found") {
                missing_index()
            } else {
                rerr(e)
            }
        })?;
        let total = match reply.first() {
            Some(Value::Int(n)) => *n as usize,
            _ => return Err(Error::msg("redis: unexpected FT.SEARCH reply")),
        };
        let ids = reply[1..].iter().filter_map(as_string).map(|k| k.strip_prefix(&b.docs).unwrap_or(&k).to_string()).collect();
        Ok((total, ids))
    }

    fn candidate_ids(&mut self, b: &Build, query: &str) -> Result<Vec<String>> {
        let mut ids: Vec<String> = vec![];
        loop {
            let (total, page) = self.search_cmd(b, query, ids.len(), PAGE)?;
            let done = page.is_empty();
            ids.extend(page);
            if done || ids.len() >= total {
                return Ok(ids);
            }
        }
    }

    fn count(&mut self, b: &Build, query: &str) -> Result<usize> {
        Ok(self.search_cmd(b, query, 0, 0)?.0)
    }

    /// `count` of several queries in one round trip.
    fn counts(&mut self, b: &Build, queries: &[String]) -> Result<Vec<usize>> {
        if queries.is_empty() {
            return Ok(vec![]);
        }
        let mut p = redis::pipe();
        for q in queries {
            p.cmd("FT.SEARCH").arg(&b.index).arg(q).arg("NOCONTENT").arg("LIMIT").arg(0).arg(0).arg("DIALECT").arg(2);
        }
        let replies: Vec<Vec<Value>> = p.query(&mut self.con).map_err(|e| if e.to_string().to_lowercase().contains("index not found") { missing_index() } else { rerr(e) })?;
        replies
            .iter()
            .map(|r| match r.first() {
                Some(Value::Int(n)) => Ok(*n as usize),
                _ => Err(Error::msg("redis: unexpected FT.SEARCH reply")),
            })
            .collect()
    }

    fn fetch_cards(&mut self, b: &Build, ids: &[String]) -> Result<Vec<Card>> {
        let mut out = Vec::with_capacity(ids.len());
        for chunk in ids.chunks(BATCH) {
            let mut cmd = redis::cmd("JSON.MGET");
            for id in chunk {
                cmd.arg(format!("{}{id}", b.docs));
            }
            cmd.arg("$.card");
            let replies: Vec<Option<String>> = self.q(&cmd)?;
            for r in replies.into_iter().flatten() {
                let v: serde_json::Value = serde_json::from_str(&r).map_err(|e| Error::msg(format!("indexed card: {e}")))?;
                let v = match v {
                    serde_json::Value::Array(mut a) if a.len() == 1 => a.remove(0),
                    v => v,
                };
                out.push(card_from_json(&v)?);
            }
        }
        Ok(out)
    }

    /// `search` on the build `check_fresh` accepted, kept only if `meta` is still the one it accepted. A rebuild switches
    /// `meta` to a new build (new `build_id`) and then drops the old build, so a changed or missing `meta` means the
    /// search may have read a build that was being dropped under it: the results (or the error that caused) are dropped
    /// and the search fails with "search again".
    pub fn search_checked(&mut self, checked: &Checked, vocab: &Vocab, queries: &[Query], limit: usize) -> Result<Vec<Ranking>> {
        let b = Build::of_meta(&checked.0).ok_or_else(missing_index)?;
        let out = self.search_in(&b, vocab, queries, limit);
        if self.meta()? != checked.0 {
            return Err(Error::msg("redis: the card index was rebuilt while this search ran, so its results were dropped; search again"));
        }
        out
    }

    /// Same results as `collect::collect_ranked` over the cards that were indexed (see the module docs), from the build
    /// `meta` names now. Unchecked: `ks` uses `check_fresh` and `search_checked`.
    pub fn search(&mut self, vocab: &Vocab, queries: &[Query], limit: usize) -> Result<Vec<Ranking>> {
        let meta = self.meta()?;
        let b = Build::of_meta(&meta).ok_or_else(missing_index)?;
        self.search_in(&b, vocab, queries, limit)
    }

    fn search_in(&mut self, b: &Build, vocab: &Vocab, queries: &[Query], limit: usize) -> Result<Vec<Ranking>> {
        self.ensure_search_config()?;
        let terms: Vec<QueryTerms> = queries.iter().map(|q| query_terms(q, vocab)).collect();
        let l1_cards = self.count(b, "@eligible:{1}")?;
        let mut countables: Vec<&str> = vec![];
        for w in terms.iter().flat_map(|t| &t.text_terms) {
            if countable(w) && !countables.contains(&w.as_str()) {
                countables.push(w);
            }
        }
        let clauses: Vec<String> = countables.iter().map(|w| format!("@eligible:{{1}} {}", text_clause(w).expect("a countable term has a piece"))).collect();
        let pool_df: HashMap<&str, usize> = countables.iter().copied().zip(self.counts(b, &clauses)?).collect();
        let common: Vec<HashMap<String, usize>> = terms.iter().map(|t| common_terms(t, l1_cards, &|w| pool_df.get(w).copied())).collect();
        let mut ids_per_query: Vec<Vec<String>> = vec![];
        for (t, c) in terms.iter().zip(&common) {
            ids_per_query.push(match candidate_query(t, c) {
                Some(q) => self.candidate_ids(b, &q)?,
                None => vec![],
            });
        }
        let mut union: Vec<String> = vec![];
        let mut seen: HashSet<&str> = HashSet::new();
        for id in ids_per_query.iter().flatten() {
            if seen.insert(id) {
                union.push(id.clone());
            }
        }
        let cards = self.fetch_cards(b, &union)?;
        let entries: Vec<Entry> = cards.iter().map(|c| Entry::new(c, vocab)).collect();
        let by_id: HashMap<&str, usize> = cards.iter().enumerate().map(|(i, c)| (c.id.as_str(), i)).collect();

        let mut df: HashMap<String, usize> = HashMap::new();
        for t in terms.iter().flat_map(|t| &t.canon) {
            if !df.contains_key(t) {
                let n = self.count(b, &format!("@eligible:{{1}} @terms:{{{}}}", escape_tag(t)))?;
                df.insert(t.clone(), n);
            }
        }
        Ok(queries
            .iter()
            .zip(&terms)
            .zip(&ids_per_query)
            .zip(&common)
            .map(|(((q, t), ids), c)| {
                let subset: Vec<&Entry> = ids.iter().filter_map(|id| by_id.get(id.as_str()).map(|&i| &entries[i])).collect();
                let found: Vec<Found> = rank_entries(&subset, t, l1_cards, limit, &|term| df.get(term).copied().unwrap_or(0), c);
                Ranking { qid: q.qid.clone(), l1_cards, found, unknown_terms: unknown_terms(t, vocab) }
            })
            .collect())
    }

    /// XADD one application record to `<prefix>apply`; returns the stream id.
    pub fn record(&mut self, a: &Application) -> Result<String> {
        a.validate()?;
        let key = self.k("apply");
        let mut cmd = redis::cmd("XADD");
        // bounded: older records are trimmed (approximately) once the stream passes MAX_APPLICATIONS
        cmd.arg(key).arg("MAXLEN").arg("~").arg(MAX_APPLICATIONS).arg("*").arg("task").arg(&a.task).arg("card").arg(&a.card).arg("verdict").arg(&a.verdict).arg("reason").arg(&a.reason);
        if let Some(o) = &a.outcome {
            cmd.arg("outcome").arg(o);
        }
        self.q(&cmd)
    }

    /// Append stream entries that are not yet in `<out_dir>/applications.jsonl`. Existing lines are never rewritten;
    /// a file with a line that is not a JSON object with an `id` is refused untouched.
    pub fn dump_applications(&mut self, out_dir: &Path) -> Result<Dump> {
        use std::io::Write;
        let path = out_dir.join("applications.jsonl");
        let existing = match std::fs::read_to_string(&path) {
            Ok(s) => s,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(Error::msg(format!("{}: {e}", path.display()))),
        };
        let mut have: HashSet<String> = HashSet::new();
        let mut lines = 0usize;
        for (n, l) in existing.lines().enumerate().filter(|(_, l)| !l.trim().is_empty()) {
            let id = serde_json::from_str::<serde_json::Value>(l).ok().and_then(|v| v.get("id").and_then(|i| i.as_str().map(str::to_string)));
            match id {
                Some(id) => {
                    have.insert(id);
                    lines += 1;
                }
                None => return Err(Error::msg(format!("{}:{}: not an application record; refusing to touch the file", path.display(), n + 1))),
            }
        }
        let key = self.k("apply");
        let mut fresh = String::new();
        let mut appended = 0usize;
        let mut start = "-".to_string();
        loop {
            let page: Vec<(String, Vec<String>)> = self.q(redis::cmd("XRANGE").arg(&key).arg(&start).arg("+").arg("COUNT").arg(PAGE))?;
            let Some(last) = page.last().map(|(id, _)| id.clone()) else { break };
            let n = page.len();
            for (id, fields) in page {
                if have.contains(&id) {
                    continue;
                }
                let mut m = Map::new();
                m.insert("id".into(), json!(id));
                for kv in fields.chunks(2) {
                    if let [k, v] = kv {
                        m.insert(k.clone(), json!(v));
                    }
                }
                fresh.push_str(&serde_json::Value::Object(m).to_string());
                fresh.push('\n');
                appended += 1;
            }
            if n < PAGE {
                break;
            }
            start = format!("({last}");
        }
        if appended > 0 {
            std::fs::create_dir_all(out_dir).map_err(|e| Error::msg(format!("{}: {e}", out_dir.display())))?;
            let mut f = std::fs::OpenOptions::new().create(true).append(true).open(&path).map_err(|e| Error::msg(format!("{}: {e}", path.display())))?;
            if !existing.is_empty() && !existing.ends_with('\n') {
                fresh.insert(0, '\n');
            }
            f.write_all(fresh.as_bytes()).map_err(|e| Error::msg(format!("{}: {e}", path.display())))?;
        }
        Ok(Dump { appended, total: lines + appended })
    }

    /// Delete the index and every key under this prefix, including the application stream. For tests and manual cleanup.
    pub fn purge(&mut self) -> Result<()> {
        let (set, legacy) = (self.k("builds"), self.k("idx"));
        let builds: Vec<String> = self.q(redis::cmd("SMEMBERS").arg(&set))?;
        for name in builds.iter().chain([&legacy]) {
            self.drop_index(name)?;
        }
        let pat = format!("{}*", glob_escape(&self.prefix));
        self.unlink_matching(&pat)
    }
}

#[cfg(test)]
mod tests {
    //! Needs the private meta write and build steps, so it lives here. Runs only when KS_TEST_REDIS_URL is set; its key prefix is purged
    //! afterwards.
    use super::*;

    struct Purge(String, String);
    impl Drop for Purge {
        fn drop(&mut self) {
            if let Ok(mut i) = Index::connect(&self.0, &self.1) {
                let _ = i.purge();
            }
        }
    }

    fn meta_of(idx: &mut Index) -> Vec<(String, String)> {
        idx.meta().unwrap().into_iter().collect()
    }

    #[test]
    fn meta_is_written_whole_and_only_while_the_rebuild_lock_still_holds_the_token() {
        let Some(url) = crate::testkit::test_redis_url() else { return };
        let prefix = format!("kstest-unit-{}:", std::process::id());
        let _purge = Purge(url.clone(), prefix.clone());
        let mut idx = Index::connect(&url, &prefix).unwrap();
        let (lock, meta) = (format!("{prefix}rebuild-lock"), format!("{prefix}meta"));
        let mut con = redis::Client::open(url.as_str()).unwrap().get_connection().unwrap();
        let old = vec![("stale".to_string(), "1".to_string())];
        let new = [("card_count", "3".to_string()), ("build_id", "b".to_string())];
        redis::cmd("HSET").arg(&meta).arg("stale").arg("1").query::<()>(&mut con).unwrap();
        let b = Build::new(&prefix).unwrap();

        // the lock expired: nobody holds it
        let e = idx.write_meta("mine", &b, &new).unwrap_err().to_string();
        assert!(e.contains("lock expired") && e.contains("rebuild again"), "{e}");
        assert_eq!(meta_of(&mut idx), old, "meta written without the lock");
        // the lock expired and another rebuild took it
        redis::cmd("SET").arg(&lock).arg("theirs").query::<()>(&mut con).unwrap();
        assert!(idx.write_meta("mine", &b, &new).is_err());
        assert_eq!(meta_of(&mut idx), old, "meta written under another rebuild's lock");
        // still ours: the meta is replaced whole, no field of the old one is left
        redis::cmd("SET").arg(&lock).arg("mine").query::<()>(&mut con).unwrap();
        idx.write_meta("mine", &b, &new).unwrap();
        assert_eq!(meta_of(&mut idx), vec![("build_id".to_string(), "b".to_string()), ("card_count".to_string(), "3".to_string())]);

        // a whole rebuild whose lock is gone by the time it switches leaves the meta as it was, and no trace of its build
        redis::cmd("SET").arg(&lock).arg("theirs").query::<()>(&mut con).unwrap();
        let card = Card::new("path:x");
        let vocab = Vocab::from_json(r#"{"version":1,"terms":[]}"#, "t").unwrap();
        let e = idx.rebuild_locked("mine", &[card], &vocab, None, None).unwrap_err().to_string();
        assert!(e.contains("lock expired"), "{e}");
        assert_eq!(meta_of(&mut idx), vec![("build_id".to_string(), "b".to_string()), ("card_count".to_string(), "3".to_string())], "meta switched by a rebuild that lost its lock");
        assert_eq!(keys(&mut con, &format!("{prefix}doc:*")), 0, "documents of the abandoned build");
        assert_eq!(keys(&mut con, &format!("{prefix}meta-next*")), 0);
        let builds: Vec<String> = redis::cmd("SMEMBERS").arg(format!("{prefix}builds")).query(&mut con).unwrap();
        assert!(builds.is_empty(), "{builds:?}");
    }

    fn keys(con: &mut redis::Connection, pattern: &str) -> usize {
        redis::cmd("KEYS").arg(pattern).query::<Vec<String>>(con).unwrap().len()
    }

    fn titled(key: &str, title: &str) -> Card {
        let mut c = Card::new(key);
        c.title = Some(title.into());
        c
    }

    fn titles(idx: &mut Index, vocab: &Vocab) -> Vec<String> {
        let q = Query { qid: "q".into(), query: "x".into(), terms: Some(vec!["notes".into()]) };
        idx.search(vocab, &[q], 40).unwrap().remove(0).found.into_iter().map(|f| f.card.title.unwrap_or_default()).collect()
    }

    #[test]
    fn a_build_that_fails_verification_is_removed_and_the_serving_build_stays() {
        let Some(url) = crate::testkit::test_redis_url() else { return };
        let prefix = format!("kstest-unit-verify-{}:", std::process::id());
        let _purge = Purge(url.clone(), prefix.clone());
        let mut idx = Index::connect(&url, &prefix).unwrap();
        let mut con = redis::Client::open(url.as_str()).unwrap().get_connection().unwrap();
        let vocab = Vocab::from_json(r#"{"version":1,"terms":[]}"#, "t").unwrap();
        let card = titled("path:a", "Old notes");
        idx.rebuild(std::slice::from_ref(&card), &vocab, None).unwrap();
        let meta = idx.meta().unwrap();

        // a document the Query Engine refuses to index (a TEXT field holding a number): written, but not searchable
        let good = doc(&card, &vocab);
        let mut bad = good.clone();
        bad["title"] = json!(5);
        let docs = vec![("aaaaaaaaaaaaaaaa".to_string(), good), ("bbbbbbbbbbbbbbbb".to_string(), bad)];
        let token = idx.lock_rebuild().unwrap();
        let e = idx.build_and_switch(&token, &docs, 2, vec![("schema_version", SCHEMA_VERSION.to_string())]).unwrap_err().to_string();
        assert!(idx.unlock_rebuild(&token).unwrap());
        assert!(e.contains("verification failed") && e.contains("holds 1 cards") && e.contains("keeps serving"), "{e}");
        assert_eq!(idx.meta().unwrap(), meta, "the switch happened anyway");
        assert_eq!(titles(&mut idx, &vocab), ["Old notes"]);
        assert_eq!(keys(&mut con, &format!("{prefix}doc:*")), 1, "documents of the failed build were left behind");
        let builds: Vec<String> = redis::cmd("SMEMBERS").arg(format!("{prefix}builds")).query(&mut con).unwrap();
        assert_eq!(builds, vec![meta["index"].clone()]);
    }

    #[test]
    fn the_serving_build_answers_every_search_until_the_switch() {
        let Some(url) = crate::testkit::test_redis_url() else { return };
        let prefix = format!("kstest-unit-switch-{}:", std::process::id());
        let _purge = Purge(url.clone(), prefix.clone());
        let mut idx = Index::connect(&url, &prefix).unwrap();
        let mut con = redis::Client::open(url.as_str()).unwrap().get_connection().unwrap();
        let vocab = Vocab::from_json(r#"{"version":1,"terms":[]}"#, "t").unwrap();
        idx.rebuild(&[titled("path:a", "Old notes")], &vocab, None).unwrap();
        let old = Build::of_meta(&idx.meta().unwrap()).unwrap();

        // the steps of a rebuild, one at a time, with a search after each
        let token = idx.lock_rebuild().unwrap();
        let new = Build::new(&prefix).unwrap();
        let card = titled("path:a", "New notes");
        idx.write_build(&new, &[(card.id.clone(), doc(&card, &vocab))]).unwrap();
        assert_eq!(titles(&mut idx, &vocab), ["Old notes"], "written, not switched");
        idx.verify_build(&new, 1, 1).unwrap();
        assert_eq!(titles(&mut idx, &vocab), ["Old notes"], "verified, not switched");
        let fields = [("schema_version", SCHEMA_VERSION.to_string()), ("index", new.index.clone()), ("doc_prefix", new.docs.clone())];
        idx.write_meta(&token, &new, &fields).unwrap();
        assert_eq!(titles(&mut idx, &vocab), ["New notes"], "switched");
        // the old build still exists until the sweep, so a search that started before the switch could finish on it
        assert!(redis::cmd("FT.INFO").arg(&old.index).query::<Value>(&mut con).is_ok());
        idx.sweep(&token, &new).unwrap();
        assert!(redis::cmd("FT.INFO").arg(&old.index).query::<Value>(&mut con).is_err());
        assert_eq!(keys(&mut con, &format!("{}*", old.docs)), 0);
        assert_eq!(titles(&mut idx, &vocab), ["New notes"]);
        assert!(idx.unlock_rebuild(&token).unwrap());
    }

    #[test]
    fn sweep_drops_nothing_once_the_lock_is_not_its_own() {
        let Some(url) = crate::testkit::test_redis_url() else { return };
        let prefix = format!("kstest-unit-sweep-{}:", std::process::id());
        let _purge = Purge(url.clone(), prefix.clone());
        let mut idx = Index::connect(&url, &prefix).unwrap();
        let mut con = redis::Client::open(url.as_str()).unwrap().get_connection().unwrap();
        let vocab = Vocab::from_json(r#"{"version":1,"terms":[]}"#, "t").unwrap();
        idx.rebuild(&[titled("path:a", "Old notes")], &vocab, None).unwrap();
        let old = Build::of_meta(&idx.meta().unwrap()).unwrap();
        // this rebuild wrote its build; its lock then expired and another rebuild took it
        let new = Build::new(&prefix).unwrap();
        let card = titled("path:a", "New notes");
        idx.write_build(&new, &[(card.id.clone(), doc(&card, &vocab))]).unwrap();
        redis::cmd("SET").arg(format!("{prefix}rebuild-lock")).arg("theirs").query::<()>(&mut con).unwrap();
        let e = idx.sweep("mine", &new).unwrap_err().to_string();
        assert!(e.contains("lock expired"), "{e}");
        assert!(redis::cmd("FT.INFO").arg(&old.index).query::<Value>(&mut con).is_ok(), "the other build's index was dropped");
        assert_eq!(keys(&mut con, &format!("{}*", old.docs)), 1, "the other build's documents were deleted");
        let builds: Vec<String> = redis::cmd("SMEMBERS").arg(format!("{prefix}builds")).query(&mut con).unwrap();
        assert!(builds.contains(&old.index), "the other build was unregistered: {builds:?}");
    }

    #[test]
    fn verify_counts_the_eligible_documents_as_well_as_the_total() {
        let Some(url) = crate::testkit::test_redis_url() else { return };
        let prefix = format!("kstest-unit-eligible-{}:", std::process::id());
        let _purge = Purge(url.clone(), prefix.clone());
        let mut idx = Index::connect(&url, &prefix).unwrap();
        let vocab = Vocab::from_json(r#"{"version":1,"terms":[]}"#, "t").unwrap();
        let shown = titled("path:a", "Shown notes");
        let mut skipped = titled("path:b", "Skipped notes");
        skipped.skip_reason = Some("not_technical".into());
        let b = Build::new(&prefix).unwrap();
        idx.write_build(&b, &[(shown.id.clone(), doc(&shown, &vocab)), (skipped.id.clone(), doc(&skipped, &vocab))]).unwrap();
        idx.verify_build(&b, 2, 1).unwrap();
        // the right total but the wrong number of eligible documents
        let e = idx.verify_build(&b, 2, 2).unwrap_err().to_string();
        assert!(e.contains("verification failed") && e.contains("holds 2 cards (1 eligible)"), "{e}");
    }

    #[test]
    fn rebuild_keeps_the_first_card_of_an_id() {
        let Some(url) = crate::testkit::test_redis_url() else { return };
        let prefix = format!("kstest-unit-dup-{}:", std::process::id());
        let _purge = Purge(url.clone(), prefix.clone());
        let mut idx = Index::connect(&url, &prefix).unwrap();
        let vocab = Vocab::from_json(r#"{"version":1,"terms":[]}"#, "t").unwrap();
        // the rule pool::load_pool and find_card apply, so a direct caller gets the card ks_get would return
        let r = idx.rebuild(&[titled("path:a", "First notes"), titled("path:a", "Second notes")], &vocab, None).unwrap();
        assert_eq!((r.cards, r.eligible), (1, 1));
        assert_eq!(titles(&mut idx, &vocab), ["First notes"]);
    }

    #[test]
    fn two_rebuilds_after_a_lock_expiry_never_cross_their_staged_metas() {
        let Some(url) = crate::testkit::test_redis_url() else { return };
        let prefix = format!("kstest-unit-stage-{}:", std::process::id());
        let _purge = Purge(url.clone(), prefix.clone());
        let mut idx = Index::connect(&url, &prefix).unwrap();
        let mut con = redis::Client::open(url.as_str()).unwrap().get_connection().unwrap();
        let lock = format!("{prefix}rebuild-lock");
        // rebuild A's lock expired and rebuild B took it; both reach the switch
        redis::cmd("SET").arg(&lock).arg("b-token").query::<()>(&mut con).unwrap();
        let (a, b) = (Build::new(&prefix).unwrap(), Build::new(&prefix).unwrap());
        let meta_a = [("build_id", "a".to_string()), ("index", a.index.clone())];
        let meta_b = [("build_id", "b".to_string()), ("index", b.index.clone())];
        // B stages, then A stages late (before B's switch)
        idx.stage_meta(&b, &meta_b).unwrap();
        idx.stage_meta(&a, &meta_a).unwrap();
        idx.switch_meta("b-token", &b).unwrap();
        assert_eq!(meta_of(&mut idx), vec![("build_id".to_string(), "b".to_string()), ("index".to_string(), b.index.clone())], "B switched meta to A's build");
        // A cannot switch, and removing A's build leaves B's staged meta alone
        assert!(idx.switch_meta("a-token", &a).is_err());
        idx.stage_meta(&b, &meta_b).unwrap();
        idx.remove_build(&a).unwrap();
        idx.switch_meta("b-token", &b).unwrap_or_else(|e| panic!("A's cleanup removed B's staged meta: {e}"));
        assert_eq!(meta_of(&mut idx)[0], ("build_id".to_string(), "b".to_string()));
    }

    #[test]
    fn the_sweep_deletes_only_while_the_lock_holds_its_token() {
        let Some(url) = crate::testkit::test_redis_url() else { return };
        let prefix = format!("kstest-unit-unlink-{}:", std::process::id());
        let _purge = Purge(url.clone(), prefix.clone());
        let mut idx = Index::connect(&url, &prefix).unwrap();
        let mut con = redis::Client::open(url.as_str()).unwrap().get_connection().unwrap();
        let lock = format!("{prefix}rebuild-lock");
        for i in 0..3 {
            redis::cmd("SET").arg(format!("{prefix}doc:x:{i}")).arg("1").query::<()>(&mut con).unwrap();
        }
        let pattern = format!("{prefix}doc:*");
        // the lock passed to another rebuild after the sweep's first check: the documents it may have written stay
        redis::cmd("SET").arg(&lock).arg("theirs").query::<()>(&mut con).unwrap();
        let e = idx.unlink_locked("mine", &pattern, |_| true).unwrap_err().to_string();
        assert!(e.contains("lock expired"), "{e}");
        assert_eq!(keys(&mut con, &pattern), 3, "deleted under another rebuild's lock");
        // while the lock is its own, everything that matches goes
        redis::cmd("SET").arg(&lock).arg("mine").query::<()>(&mut con).unwrap();
        idx.unlink_locked("mine", &pattern, |_| true).unwrap();
        assert_eq!(keys(&mut con, &pattern), 0);
    }
}
