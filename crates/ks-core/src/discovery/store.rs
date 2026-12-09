//! The discovery directory (interface contract v1) and its row types.
//!
//! | file | written by | rows |
//! |---|---|---|
//! | `discovery.yaml`, `topics.yaml` | a person | settings and topics (`config`) |
//! | `channels.jsonl` | ks | [`ChannelRow`], the latest row per id wins |
//! | `candidates.jsonl` | ks | [`CandidateRow`], append-only, the latest row per id wins |
//! | `decisions.jsonl` | ks (auto) and `ks discover decide` (human) | [`DecisionRow`], append-only, all kept |
//! | `queue.jsonl` | ks | [`QueueRow`], the latest row per id wins |
//! | `fetch-events.jsonl` | the collector | [`FetchEvent`], read only |
//!
//! Three more ks-written files are not in contract v1 (the collector never reads them): `digests.jsonl` (what each
//! numbered digest showed, so a reply like "1,3 accept" maps back to ids), `calibration.jsonl` (every τ_hi change)
//! and `polls.jsonl` (one row per provider poll: pages spent, status; the basis of `stats`).
//!
//! A line that does not parse is an error, never skipped: skipping would hide damage and could decide or queue an
//! article twice. Two exceptions, each skipped with a warning: a last line without its newline, which is a write cut
//! short (`append_jsonl` removes it before its next write), and any damaged line of `fetch-events.jsonl`, which the
//! collector appends without the lock and ks never writes.
use super::clock::{parse_ts, Ts};
use super::config::{DiscoveryConfig, Topics};
use crate::{Error, Result};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

/// The discovery directory and the path of each file in it.
#[derive(Debug, Clone)]
pub struct Dir(PathBuf);

impl Dir {
    pub fn new(p: &Path) -> Dir {
        Dir(p.to_path_buf())
    }
    pub fn path(&self) -> &Path {
        &self.0
    }
    /// A path from a settings file: relative paths are relative to the discovery directory.
    pub fn resolve(&self, p: &Path) -> PathBuf {
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            self.0.join(p)
        }
    }
    pub fn config(&self) -> PathBuf {
        self.0.join("discovery.yaml")
    }
    pub fn topics(&self) -> PathBuf {
        self.0.join("topics.yaml")
    }
    pub fn channels(&self) -> PathBuf {
        self.0.join("channels.jsonl")
    }
    pub fn candidates(&self) -> PathBuf {
        self.0.join("candidates.jsonl")
    }
    pub fn decisions(&self) -> PathBuf {
        self.0.join("decisions.jsonl")
    }
    pub fn queue(&self) -> PathBuf {
        self.0.join("queue.jsonl")
    }
    pub fn fetch_events(&self) -> PathBuf {
        self.0.join("fetch-events.jsonl")
    }
    pub fn digests(&self) -> PathBuf {
        self.0.join("digests.jsonl")
    }
    pub fn calibration(&self) -> PathBuf {
        self.0.join("calibration.jsonl")
    }
    pub fn polls(&self) -> PathBuf {
        self.0.join("polls.jsonl")
    }
    /// `flock`ed by every command that writes, so two runs never interleave their rows.
    /// What the API search providers asked today and how they last ended (`discovery::apisearch`).
    pub fn api_search_state(&self) -> PathBuf {
        self.0.join("api-search-state.json")
    }
    pub fn lock_file(&self) -> PathBuf {
        self.0.join(".lock")
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Marker {
    pub url: String,
    #[serde(default)]
    pub published_at: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Origin {
    #[default]
    Seed,
    Auto,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChannelStatus {
    #[default]
    Active,
    Exploring,
    Retired,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ChannelRow {
    pub id: String,
    pub topic: String,
    pub kind: String,
    pub arg: String,
    pub origin: Origin,
    pub status: ChannelStatus,
    pub polls: u64,
    pub items_seen: u64,
    pub new_items: u64,
    pub accepted: u64,
    pub rejected: u64,
    pub lambda_per_hour: f64,
    pub last_polled_at: Option<String>,
    pub marker: Option<Marker>,
    /// k_c: an EWMA of the pages one poll used.
    pub pages_per_poll: f64,
    /// Not in contract v1: the poll count at which a person last kept the channel after a retirement proposal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retire_reviewed_at_polls: Option<u64>,
}

/// Each factor in [0, 1].
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct Score {
    #[serde(rename = "R")]
    pub r: f64,
    #[serde(rename = "F")]
    pub f: f64,
    #[serde(rename = "N")]
    pub n: f64,
    #[serde(rename = "P")]
    pub p: f64,
    #[serde(rename = "S")]
    pub s: f64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Band {
    Accept,
    Reject,
    #[default]
    Review,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CandidateRow {
    pub id: String,
    pub url: String,
    pub canonical_url: String,
    pub title: String,
    pub subtitle: Option<String>,
    pub author: Option<String>,
    pub publication: Option<String>,
    pub published_at: Option<String>,
    pub tags: Vec<String>,
    pub member_only: Option<bool>,
    pub snippet: Option<String>,
    pub reading_time_min: Option<f64>,
    pub topic: String,
    pub channels: Vec<String>,
    pub first_seen_at: String,
    /// `null` when a hard filter rejected the article before it was scored.
    pub score: Option<Score>,
    pub band: Band,
    pub reason: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Decision {
    Accept,
    Reject,
}

/// Who decided: the selection policy, a person answering the review band, or a person checking an auto decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum By {
    Auto,
    Human,
    Audit,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DecisionRow {
    pub id: String,
    pub decision: Decision,
    pub by: By,
    pub reason: String,
    pub score: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub digest_id: Option<String>,
    pub at: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum QueueState {
    Pending,
    Fetched,
    Failed,
    Noise,
    Skipped,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QueueRow {
    pub id: String,
    pub url: String,
    pub topic: String,
    /// π = w_t · S; the collector takes the highest first.
    pub priority: f64,
    pub enqueued_at: String,
    pub state: QueueState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FetchKind {
    Fetched,
    Failed,
    Noise,
    /// Deliberately not fetched (robots.txt disallows it, or policy). Terminal; `reason` is required.
    Skipped,
    LoginRequired,
    Blocked,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FetchEvent {
    pub id: String,
    pub url: String,
    pub event: FetchKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Why, required for `skipped`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub at: String,
}

/// What one numbered digest showed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DigestRow {
    pub digest_id: String,
    pub created_at: String,
    pub items: Vec<DigestItem>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ItemKind {
    /// A candidate in the review band.
    Review,
    /// An auto decision shown for a human check.
    Audit,
    /// A channel proposed for retirement.
    Retire,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DigestItem {
    /// 1-based, the number a reply uses.
    pub n: usize,
    pub kind: ItemKind,
    /// A candidate id, or a channel id for `retire`.
    pub id: String,
    pub title: String,
    /// The auto decision an audit item checks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto: Option<Decision>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub score: Option<f64>,
}

/// One τ_hi change and the evidence for it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CalibrationRow {
    pub at: String,
    pub tau_hi_old: f64,
    pub tau_hi_new: f64,
    /// Auto-accept precision on the audit samples at or above the old τ_hi.
    pub precision: Option<f64>,
    pub samples: usize,
    /// Human accept rate in [τ_hi − step, τ_hi).
    pub near_band_accept_rate: Option<f64>,
    pub near_band_samples: usize,
    pub reason: String,
}

/// One provider poll of one channel.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PollRow {
    pub poll_id: String,
    pub at: String,
    pub channel: String,
    pub provider: String,
    /// `ok`, `rate_limited`, `blocked` or `failed`.
    pub status: String,
    pub pages_used: u32,
    pub items: u64,
    pub new_items: u64,
    pub reached_marker: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// Every row of a JSONL file ks writes. A missing file is an empty table. A line that does not parse is an error
/// naming the file and line, except a last line without its newline: that is a write cut short (the writer was
/// killed), so its row was never written. It is skipped with a warning, and the next `append_jsonl` removes it.
pub fn read_jsonl<T: DeserializeOwned>(path: &Path, warnings: &mut Vec<String>) -> Result<Vec<T>> {
    read_lines(path, false, warnings)
}

/// Every row of a file another program appends to without the directory lock (`fetch-events.jsonl`). ks cannot repair
/// it, so its damage never stops ks: a line that does not parse, wherever it is, is skipped with a warning naming the
/// file and line.
pub fn read_foreign_jsonl<T: DeserializeOwned>(path: &Path, warnings: &mut Vec<String>) -> Result<Vec<T>> {
    read_lines(path, true, warnings)
}

fn read_lines<T: DeserializeOwned>(path: &Path, foreign: bool, warnings: &mut Vec<String>) -> Result<Vec<T>> {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => return Err(io_err(path, e)),
    };
    let lines: Vec<&[u8]> = bytes.split(|&b| b == b'\n').collect();
    // the part after the last newline: empty when the file ends with one
    let unterminated = lines.len() - 1;
    let mut rows = vec![];
    for (i, line) in lines.into_iter().enumerate() {
        let parsed = std::str::from_utf8(line).map_err(|e| e.to_string()).and_then(|s| if s.trim().is_empty() { Ok(None) } else { serde_json::from_str::<T>(s).map(Some).map_err(|e| e.to_string()) });
        match parsed {
            Ok(Some(r)) => rows.push(r),
            Ok(None) => {}
            Err(e) if i == unterminated => warnings.push(format!("{}: line {}: skipped a last line cut short, with no newline ({e})", path.display(), i + 1)),
            Err(e) if foreign => warnings.push(format!("{}: line {}: skipped a line that does not parse ({e})", path.display(), i + 1)),
            Err(e) => return Err(Error::msg(format!("{}: line {}: {e}", path.display(), i + 1))),
        }
    }
    Ok(rows)
}

/// One JSON line. U+2028/2029 and the bidi controls are escaped (as in `queue::QueueEntry::to_line`), so a reader
/// that splits on Unicode line ends, or a terminal showing a title, sees one intact line.
pub(crate) fn json_line<T: Serialize>(row: &T) -> String {
    let json = serde_json::to_string(row).expect("rows serialize");
    let mut out = String::with_capacity(json.len());
    for c in json.chars() {
        if matches!(c, '\u{2028}' | '\u{2029}' | '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}') {
            out.push_str(&format!("\\u{:04x}", c as u32));
        } else {
            out.push(c);
        }
    }
    out
}

/// Where the last line of a file of `len` bytes starts: just after its last newline, or 0.
fn last_line_start(f: &mut std::fs::File, len: u64) -> std::io::Result<u64> {
    use std::io::{Read, Seek, SeekFrom};
    let mut buf = [0u8; 8192];
    let mut end = len;
    while end > 0 {
        let start = end.saturating_sub(buf.len() as u64);
        let n = (end - start) as usize;
        f.seek(SeekFrom::Start(start))?;
        f.read_exact(&mut buf[..n])?;
        if let Some(i) = buf[..n].iter().rposition(|&b| b == b'\n') {
            return Ok(start + i as u64 + 1);
        }
        end = start;
    }
    Ok(0)
}

/// Append `rows` as one write. The file is created with mode 0600 and never written through a symlink. A last line
/// without its newline (a writer killed mid-way) is settled first, so rows never merge: a whole row gets its
/// newline, and a row cut short (one that does not parse, which `read_jsonl` skips) is removed.
pub fn append_jsonl<T: Serialize + DeserializeOwned>(path: &Path, rows: &[T]) -> Result<()> {
    use std::io::{Read, Seek, SeekFrom, Write};
    use std::os::unix::fs::OpenOptionsExt;
    if rows.is_empty() {
        return Ok(());
    }
    let mut f = std::fs::OpenOptions::new().read(true).append(true).create(true).mode(0o600).custom_flags(libc::O_NOFOLLOW).open(path).map_err(|e| io_err(path, e))?;
    let mut out = String::new();
    let len = f.metadata().map_err(|e| io_err(path, e))?.len();
    let start = last_line_start(&mut f, len).map_err(|e| io_err(path, e))?;
    if start < len {
        let mut tail = vec![0u8; (len - start) as usize];
        f.seek(SeekFrom::Start(start)).and_then(|_| f.read_exact(&mut tail)).map_err(|e| io_err(path, e))?;
        if serde_json::from_slice::<T>(&tail).is_ok() {
            out.push('\n');
        } else {
            f.set_len(start).map_err(|e| io_err(path, e))?;
        }
    }
    for r in rows {
        out.push_str(&json_line(r));
        out.push('\n');
    }
    f.write_all(out.as_bytes()).map_err(|e| io_err(path, e))
}

/// The latest row per id, in id order.
pub fn latest_by_id<T>(rows: Vec<T>, id: impl Fn(&T) -> String) -> BTreeMap<String, T> {
    let mut out = BTreeMap::new();
    for r in rows {
        out.insert(id(&r), r);
    }
    out
}

/// An exclusive `flock` on the directory's lock file, held until dropped.
pub struct Lock(#[allow(dead_code)] std::fs::File);

impl Lock {
    pub fn acquire(dir: &Dir) -> Result<Lock> {
        use std::os::unix::fs::OpenOptionsExt;
        use std::os::unix::io::AsRawFd;
        let p = dir.lock_file();
        let f = std::fs::OpenOptions::new().write(true).create(true).truncate(false).mode(0o600).custom_flags(libc::O_NOFOLLOW).open(&p).map_err(|e| io_err(&p, e))?;
        while unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX) } != 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() != std::io::ErrorKind::Interrupted {
                return Err(io_err(&p, e));
            }
        }
        Ok(Lock(f))
    }
}

/// Everything in a discovery directory, loaded once per command.
#[derive(Debug, Clone)]
pub struct State {
    pub config: DiscoveryConfig,
    pub topics: Topics,
    pub channels: BTreeMap<String, ChannelRow>,
    pub candidates: BTreeMap<String, CandidateRow>,
    pub decisions: Vec<DecisionRow>,
    pub queue: BTreeMap<String, QueueRow>,
    pub events: Vec<FetchEvent>,
    pub digests: Vec<DigestRow>,
    pub calibration: Vec<CalibrationRow>,
    pub polls: Vec<PollRow>,
    /// Ids of the cards we already have (from `cards.data`).
    pub known_cards: HashSet<String>,
    /// What was left out while loading (a line skipped, see `read_jsonl`; a card file that is not a card), one message
    /// each, for the person running ks.
    pub warnings: Vec<String>,
}

impl State {
    pub fn new(config: DiscoveryConfig, topics: Topics) -> State {
        State {
            config,
            topics,
            channels: BTreeMap::new(),
            candidates: BTreeMap::new(),
            decisions: vec![],
            queue: BTreeMap::new(),
            events: vec![],
            digests: vec![],
            calibration: vec![],
            polls: vec![],
            known_cards: HashSet::new(),
            warnings: vec![],
        }
    }

    /// Read every file of `dir`, and the ids of the cards under `cards.data` when it is set.
    pub fn load(dir: &Dir) -> Result<State> {
        let mut st = State::new(DiscoveryConfig::load(&dir.config())?, Topics::load(&dir.topics())?);
        let mut w = vec![];
        if let Some(c) = &st.config.cards {
            // every card file counts as collected, valid or not; a file that is not a card at all is left out with a
            // warning, as `ks card validate` leaves it out, instead of stopping discovery
            for p in crate::collect::md_paths(&dir.resolve(&c.data).join("cards"))? {
                match std::fs::read_to_string(&p).map_err(|e| e.to_string()).and_then(|md| crate::card::Card::parse(&md).map_err(|e| e.to_string())) {
                    Ok(card) => {
                        st.known_cards.insert(card.id);
                    }
                    Err(e) => w.push(format!("{}: left out, not a card ({e})", p.display())),
                }
            }
        }
        st.channels = latest_by_id(read_jsonl(&dir.channels(), &mut w)?, |r: &ChannelRow| r.id.clone());
        st.candidates = latest_by_id(read_jsonl(&dir.candidates(), &mut w)?, |r: &CandidateRow| r.id.clone());
        st.decisions = read_jsonl(&dir.decisions(), &mut w)?;
        st.queue = latest_by_id(read_jsonl(&dir.queue(), &mut w)?, |r: &QueueRow| r.id.clone());
        st.events = read_foreign_jsonl(&dir.fetch_events(), &mut w)?;
        st.digests = read_jsonl(&dir.digests(), &mut w)?;
        st.calibration = read_jsonl(&dir.calibration(), &mut w)?;
        st.polls = read_jsonl(&dir.polls(), &mut w)?;
        st.warnings = w;
        Ok(st)
    }

    /// The decision that stands for `id`: a person's (human or audit) beats the policy's, whatever the order; within
    /// each, the latest row wins.
    pub fn final_decision(&self, id: &str) -> Option<&DecisionRow> {
        let person = self.decisions.iter().rev().find(|d| d.id == id && d.by != By::Auto);
        person.or_else(|| self.auto_decision(id))
    }

    /// The final decisions of every decided id.
    pub fn final_decisions(&self) -> BTreeMap<&str, &DecisionRow> {
        let mut out: BTreeMap<&str, &DecisionRow> = BTreeMap::new();
        for d in &self.decisions {
            match out.get(d.id.as_str()) {
                Some(prev) if prev.by != By::Auto && d.by == By::Auto => {}
                _ => {
                    out.insert(&d.id, d);
                }
            }
        }
        out
    }

    /// The auto decision for `id`, if the policy decided it.
    pub fn auto_decision(&self, id: &str) -> Option<&DecisionRow> {
        self.decisions.iter().rev().find(|d| d.id == id && d.by == By::Auto)
    }

    /// τ_hi now: the last calibration change, else the configured value.
    pub fn tau_hi(&self) -> f64 {
        self.calibration.last().map_or(self.config.selection.tau_hi, |c| c.tau_hi_new)
    }

    /// Outcomes that came from outside the policy, the evidence for exemplar terms and source priors: a person's
    /// decision, or the collector finding an accepted article to be noise (a reject). Auto decisions alone are left
    /// out, so the policy never learns from itself.
    pub fn human_outcomes(&self) -> Vec<(&CandidateRow, Decision)> {
        let fin = self.final_decisions();
        self.candidates
            .values()
            .filter_map(|c| {
                let d = fin.get(c.id.as_str())?;
                let noise = self.queue.get(&c.id).is_some_and(|q| q.state == QueueState::Noise);
                match (noise, d.by) {
                    (true, _) => Some((c, Decision::Reject)),
                    (false, By::Auto) => None,
                    (false, _) => Some((c, d.decision)),
                }
            })
            .collect()
    }

    /// The topic weight w_t (1 for a topic no longer in `topics.yaml`).
    pub fn weight(&self, topic: &str) -> f64 {
        self.topics.get(topic).map_or(1.0, |t| t.weight)
    }

    pub(crate) fn ts(s: &str) -> Option<Ts> {
        parse_ts(s)
    }
}

pub(crate) fn io_err(path: &Path, e: impl std::fmt::Display) -> Error {
    Error::msg(format!("{}: {e}", path.display()))
}
