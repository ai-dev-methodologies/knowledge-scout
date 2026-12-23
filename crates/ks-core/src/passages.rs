//! Passages of the long summaries (`<data>/long`), searched by words and by meaning beside the cards.
//!
//! A long summary is cut every `STEP` characters into passages of `SIZE` characters; the text of a passage is the card's
//! title, a newline and the slice. Only the summaries `pool::long_summary` accepts for the served, eligible cards count.
//!
//! * words: BM25 over the passages (`tokens`), kept as one packed posting list per token (`Words`), so no passage text is
//!   stored in Redis; the scores are computed here;
//! * meaning: bge-m3 vectors of the passage texts in a FLAT index, used while the embedding server at `KS_EMBED_URL`
//!   answers (`PassageSearch`). The vectors are kept in a file beside the data (`VectorCache`), found by the passage text.
//!
//! A card ranks by its best passage. `rrf` merges the card, word and meaning rankings. `index` stores and searches all this.
use crate::card::Card;
use crate::fusion::embed::{norm, Embedder, HttpEmbedder};
use crate::fusion::model::SwitchConfig;
pub use crate::fusion::model::DIM;
use crate::fusion::payload::{f16_to_f32, to_f16_bytes};
use crate::fusion::switch::{Begin, Mode, Switch, SystemClock};
use crate::pool::long_summary;
use crate::{Error, Result};
use regex::Regex;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{BufReader, Read, Write};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

pub const SIZE: usize = 1200;
pub const STEP: usize = 1000;
/// How many cards the word ranking and the meaning ranking each give the merge ...
pub const TOP: usize = 100;
/// ... and how many the card ranking gives it.
pub const CARD_TOP: usize = 40;
/// Meaning search is used when at least this share of the passages have a vector.
pub const MIN_VECTOR_SHARE: f64 = 0.8;
/// The longest passage text a result carries, in characters.
pub const SHOWN: usize = 400;
const RRF_K: usize = 60;
const K1: f64 = 1.2;
const B: f64 = 0.75;
/// How many texts one embedding call carries, and how many calls in a row may fail before the rest is given up.
const EMBED_BATCH: usize = 16;
const MAX_FAILURES: usize = 3;
/// One record of the vector file: sha256 of the passage text, then `DIM` little-endian FLOAT16 values.
const RECORD: usize = 32 + DIM * 2;
/// The model the vectors come from. Vectors of another model cannot be compared with these.
pub const MODEL: &str = "bge-m3";
/// The vector file starts with `MAGIC` and the model name, zero-padded to `HEADER` bytes in all.
const MAGIC: &[u8; 8] = b"KSVEC1\n\0";
const HEADER: usize = 64;

pub type Hash = [u8; 32];

/// The passage of a long summary that found a card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PassageHit {
    /// The part of the passage that holds the most query words, without the title line, at most `SHOWN` characters.
    pub text: String,
    /// The ranking that found the card: `words`, `meaning` or `both`.
    pub by: &'static str,
}

/// Whether a question was searched by meaning and, if not, why.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Meaning {
    pub used: bool,
    /// Set when `used` is false: `no-server`, `no-passages`, `few-vectors` or `no-question` (see `PassageSearch::begin`), or
    /// the reason of `fusion::switch::Decision`: `embed-timeout`, `embed-error`, `dim-mismatch`, `breaker-open`, `breaker-probe`.
    /// `file-backend`: the hidden backend for tests.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<&'static str>,
}

impl Meaning {
    pub(crate) const USED: Meaning = Meaning { used: true, reason: None };

    /// The file backend ranks the cards alone, long summaries or not.
    pub const FILE_BACKEND: Meaning = Meaning { used: false, reason: Some("file-backend") };

    pub(crate) fn off(reason: &'static str) -> Meaning {
        Meaning { used: false, reason: Some(reason) }
    }
}

// ---- text ----

/// (start, text) of every passage of a trimmed body; positions count Unicode code points.
pub fn slices(body: &str) -> Vec<(usize, &str)> {
    let at: Vec<usize> = body.char_indices().map(|(i, _)| i).chain([body.len()]).collect();
    let len = at.len() - 1;
    (0..len.saturating_sub(SIZE - STEP).max(1)).step_by(STEP).map(|s| (s, &body[at[s]..at[(s + SIZE).min(len)]])).collect()
}

/// The text of one passage: the title as the card file spells it (its YAML, outer quotes removed), a newline, the slice.
/// The vector file is keyed by this text, so changing it means embedding every passage again.
pub fn passage_text(card: &Card, slice: &str) -> String {
    #[derive(Serialize)]
    struct Title<'a> {
        title: &'a Option<String>,
    }
    let yaml = serde_yaml::to_string(&Title { title: &card.title }).expect("a title serializes");
    let title = yaml.lines().next().and_then(|l| l.strip_prefix("title: ")).unwrap_or_default();
    format!("{}\n{slice}", title.trim_matches(['\'', '"']))
}

pub fn passage_hash(text: &str) -> Hash {
    Sha256::digest(text.as_bytes()).into()
}

/// The name of a vector in Redis: 8 bytes of the hash of its text, then 8 of the hash of the vector itself, so a text
/// embedded again under another vector is another key. All zeros in the table: the passage has no vector.
type VectorKey = [u8; 16];

/// A vector of length one, finite in every value.
fn is_unit(v: &[f32]) -> bool {
    v.len() == DIM && (0.9..=1.1).contains(&norm(v)) // false for NaN
}

fn header() -> [u8; HEADER] {
    let mut h = [0u8; HEADER];
    h[..8].copy_from_slice(MAGIC);
    h[8..8 + MODEL.len()].copy_from_slice(MODEL.as_bytes());
    h
}

static LATIN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[a-z0-9][a-z0-9.+#_-]*[a-z0-9]|[a-z0-9]").unwrap());
static HANGUL: LazyLock<Regex> = LazyLock::new(|| Regex::new("[가-힣]+").unwrap());

/// The words of a text: lowercase Latin and digit words with inner `. + # _ -`, the parts of the hyphenated ones, and
/// every two-character piece of a Hangul run (a one-character run stays whole), so a word is found with any particle.
pub fn tokens(s: &str) -> Vec<String> {
    let s = s.to_lowercase();
    let mut out: Vec<String> = LATIN.find_iter(&s).map(|m| m.as_str().to_string()).collect();
    let parts: Vec<String> = out.iter().filter(|w| w.contains('-')).flat_map(|w| w.split('-')).filter(|p| !p.is_empty()).map(str::to_string).collect();
    out.extend(parts);
    for run in HANGUL.find_iter(&s) {
        let c: Vec<char> = run.as_str().chars().collect();
        out.extend(c.windows(c.len().min(2)).map(|w| w.iter().collect::<String>()));
    }
    out
}

/// The distinct tokens of a query, sorted: the question and its terms.
pub fn query_tokens(query: &str, terms: Option<&[String]>) -> BTreeSet<String> {
    tokens(&format!("{query} {}", terms.unwrap_or_default().join(" "))).into_iter().collect()
}

/// Reciprocal rank fusion with equal weights: every list adds 1 / (60 + rank) to its cards. Ties by id.
pub fn rrf(lists: &[&[String]]) -> Vec<String> {
    let mut score: HashMap<&str, f64> = HashMap::new();
    for list in lists {
        for (i, id) in list.iter().enumerate() {
            *score.entry(id).or_default() += 1.0 / (RRF_K + i + 1) as f64;
        }
    }
    let mut out: Vec<(&str, f64)> = score.into_iter().collect();
    out.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(b.0)));
    out.into_iter().map(|(id, _)| id.to_string()).collect()
}

// ---- the word index ----

fn put_varint(out: &mut Vec<u8>, mut x: u32) {
    while x >= 0x80 {
        out.push(x as u8 | 0x80);
        x >>= 7;
    }
    out.push(x as u8);
}

fn varint(b: &[u8], at: &mut usize) -> Option<u32> {
    let mut x = 0u32;
    for shift in (0..32).step_by(7) {
        let c = *b.get(*at)?;
        *at += 1;
        x |= u32::from(c & 0x7f) << shift;
        if c < 0x80 {
            return Some(x);
        }
    }
    None
}

/// One posting list per token: for each passage that holds the token, in order, a varint of (distance from the passage
/// before it) * 2, plus 1 when the token occurs more than once, and then a varint of the count.
#[derive(Default)]
struct Words(HashMap<String, (u32, Vec<u8>)>);

impl Words {
    /// Add passage `n` (passages come in order); returns its number of tokens.
    fn add(&mut self, n: u32, text: &str) -> u32 {
        let mut count: HashMap<String, u32> = HashMap::new();
        let toks = tokens(text);
        let len = toks.len() as u32;
        for t in toks {
            *count.entry(t).or_default() += 1;
        }
        for (t, c) in count {
            let (next, list) = self.0.entry(t).or_default();
            put_varint(list, (n - *next) << 1 | u32::from(c > 1));
            if c > 1 {
                put_varint(list, c);
            }
            *next = n + 1;
        }
        len
    }
}

fn postings(b: &[u8], passages: usize) -> Result<Vec<(usize, u32)>> {
    let bad = || Error::msg("redis: a passage posting list is damaged; rebuild the index");
    let (mut out, mut at, mut next) = (vec![], 0, 0usize);
    while at < b.len() {
        let x = varint(b, &mut at).ok_or_else(bad)?;
        let n = next + (x >> 1) as usize;
        let count = if x & 1 == 1 { varint(b, &mut at).ok_or_else(bad)? } else { 1 };
        if n >= passages {
            return Err(bad());
        }
        out.push((n, count));
        next = n + 1;
    }
    Ok(out)
}

/// The card, start and token count of every passage, in passage order (the passages of a card follow each other).
pub(crate) struct Table {
    ids: Vec<String>,
    starts: Vec<u32>,
    lens: Vec<u32>,
    avg: f64,
    /// vector key (hex) -> the passages with that vector
    by_vector: HashMap<String, Vec<u32>>,
}

impl Table {
    /// 32 bytes per passage: the card id (8), the start and the token count (little-endian u32 each), the vector key (16).
    pub(crate) fn decode(b: &[u8]) -> Result<Table> {
        let (rows, []) = b.as_chunks::<32>() else { return Err(Error::msg("redis: the passage table is damaged; rebuild the index")) };
        let u = |r: &[u8; 32], at: usize| u32::from_le_bytes([r[at], r[at + 1], r[at + 2], r[at + 3]]);
        let lens: Vec<u32> = rows.iter().map(|r| u(r, 12)).collect();
        let avg = lens.iter().map(|&l| f64::from(l)).sum::<f64>() / lens.len().max(1) as f64;
        let mut by_vector: HashMap<String, Vec<u32>> = HashMap::new();
        for (p, r) in rows.iter().enumerate().filter(|(_, r)| r[16..] != [0; 16]) {
            by_vector.entry(hex::encode(&r[16..])).or_default().push(p as u32);
        }
        Ok(Table { ids: rows.iter().map(|r| hex::encode(&r[..8])).collect(), starts: rows.iter().map(|r| u(r, 8)).collect(), lens, avg, by_vector })
    }

    pub(crate) fn len(&self) -> usize {
        self.ids.len()
    }

    /// The passages with this vector; none when it is a vector of another build.
    pub(crate) fn passages_of(&self, key: &str) -> &[u32] {
        self.by_vector.get(key).map_or(&[], Vec::as_slice)
    }

    pub(crate) fn uses(&self, key: &str) -> bool {
        self.by_vector.contains_key(key)
    }

    /// The `TOP` cards of a scored set of passages, each with its best passage: score descending, then card id.
    pub(crate) fn top_cards(&self, scored: impl Iterator<Item = (usize, f64)>) -> Vec<(String, usize)> {
        let mut best: HashMap<&str, (f64, usize)> = HashMap::new();
        for (p, s) in scored {
            let b = best.entry(&self.ids[p]).or_insert((s, p));
            if s > b.0 || (s == b.0 && p < b.1) {
                *b = (s, p);
            }
        }
        let mut out: Vec<(&str, (f64, usize))> = best.into_iter().collect();
        out.sort_by(|a, b| b.1 .0.total_cmp(&a.1 .0).then(a.0.cmp(b.0)));
        out.into_iter().take(TOP).map(|(id, (_, p))| (id.to_string(), p)).collect()
    }

    /// BM25 of every passage that holds one of the query's tokens; `lists` are their posting lists.
    pub(crate) fn bm25(&self, lists: &[Vec<u8>]) -> Result<Vec<(usize, f64)>> {
        let n = self.len() as f64;
        let mut score = vec![0f64; self.len()];
        for list in lists {
            let hits = postings(list, self.len())?;
            let idf = (1.0 + (n - hits.len() as f64 + 0.5) / (hits.len() as f64 + 0.5)).ln();
            for (p, count) in hits {
                let tf = f64::from(count);
                score[p] += idf * tf * (K1 + 1.0) / (tf + K1 * (1.0 - B + B * f64::from(self.lens[p]) / self.avg));
            }
        }
        Ok(score.into_iter().enumerate().filter(|(_, s)| *s > 0.0).collect())
    }

    /// What a result shows of passage `p` of `card`, read from the long summary itself: of the windows of `SHOWN`
    /// characters that start every half window, the first with the most distinct words of the query.
    pub(crate) fn shown(&self, data: &Path, card: &Card, p: usize, query: &BTreeSet<String>) -> Option<String> {
        let passage: Vec<char> = long_summary(data, card)?.chars().skip(self.starts[p] as usize).take(SIZE).collect();
        let windows = (0..passage.len().saturating_sub(SHOWN / 2).max(1)).step_by(SHOWN / 2);
        let texts = windows.map(|s| passage[s..(s + SHOWN).min(passage.len())].iter().collect::<String>());
        texts.rev().max_by_key(|t| tokens(t).into_iter().filter(|w| query.contains(w)).collect::<HashSet<_>>().len())
    }
}

// ---- vectors ----

/// The vectors of passage texts already embedded: a header that names the model, then appended `RECORD`s. A cut-off last
/// record and a vector that is not finite or not of length one are ignored; the last record of a text counts. Records of texts no longer in the pool
/// stay in the file; delete it to start over.
pub struct VectorCache {
    path: PathBuf,
    file: Option<File>,
    /// text -> its record and vector key
    at: HashMap<Hash, (u64, VectorKey)>,
    records: u64,
}

fn vector_key(text: &Hash, vector: &[u8]) -> VectorKey {
    let mut k = [0u8; 16];
    k[..8].copy_from_slice(&text[..8]);
    k[8..].copy_from_slice(&Sha256::digest(vector)[..8]);
    k
}

/// Where record `i` starts.
fn offset(i: u64) -> u64 {
    HEADER as u64 + i * RECORD as u64
}

impl VectorCache {
    /// Read `path`; a missing file is an empty cache. With `append` the file is created, locked against another writer
    /// until this is dropped, and cut back to whole records. A file that does not start with the header of `MODEL` is
    /// refused before anything is written to it; an empty one gets the header.
    pub fn open(path: &Path, append: bool) -> Result<VectorCache> {
        let err = |e: std::io::Error| Error::msg(format!("{}: {e}", path.display()));
        let file = if append {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir).map_err(err)?;
            }
            let f = OpenOptions::new().read(true).append(true).create(true).open(path).map_err(err)?;
            f.try_lock().map_err(|_| Error::msg(format!("{}: another `ks index rebuild` is adding vectors to this file; wait until it ends", path.display())))?;
            Some(f)
        } else {
            match File::open(path) {
                Ok(f) => Some(f),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                Err(e) => return Err(err(e)),
            }
        };
        let mut c = VectorCache { path: path.to_path_buf(), file, at: HashMap::new(), records: 0 };
        let Some(mut f) = c.file.as_ref() else { return Ok(c) };
        let len = f.metadata().map_err(err)?.len();
        if len == 0 {
            if append {
                f.write_all(&header()).map_err(err)?;
            }
            return Ok(c);
        }
        let mut r = BufReader::with_capacity(1 << 20, f);
        let mut head = [0u8; HEADER];
        if len < HEADER as u64 || r.read_exact(&mut head).is_err() || !head.starts_with(MAGIC) {
            return Err(Error::msg(format!("{}: not a vector file of `ks index rebuild` (it has no KSVEC1 header); it was left as it is", path.display())));
        }
        if head != header() {
            let model = String::from_utf8_lossy(&head[8..]).trim_end_matches('\0').to_string();
            return Err(Error::msg(format!("{}: holds vectors of the model {model:?}, but this `ks` uses {MODEL:?}; name another file with --vectors", path.display())));
        }
        let whole = (len - HEADER as u64) / RECORD as u64;
        let mut rec = vec![0u8; RECORD];
        for i in 0..whole {
            r.read_exact(&mut rec).map_err(err)?;
            let (hash, v) = rec.split_at(32);
            let values: Vec<f32> = v.as_chunks::<2>().0.iter().map(|x| f16_to_f32(u16::from_le_bytes(*x))).collect();
            if is_unit(&values) {
                let hash: Hash = hash.try_into().expect("32 bytes");
                c.at.insert(hash, (i, vector_key(&hash, v)));
            }
        }
        c.records = whole;
        if append {
            f.set_len(offset(whole)).map_err(err)?;
        }
        Ok(c)
    }

    /// How many texts have a usable vector.
    pub fn len(&self) -> usize {
        self.at.len()
    }

    pub fn is_empty(&self) -> bool {
        self.at.is_empty()
    }

    fn has(&self, h: &Hash) -> bool {
        self.at.contains_key(h)
    }

    /// The vector of a text, as stored: `DIM` little-endian FLOAT16 values.
    fn get(&self, h: &Hash) -> Result<Option<Vec<u8>>> {
        let (Some(&(i, _)), Some(f)) = (self.at.get(h), &self.file) else { return Ok(None) };
        let mut v = vec![0u8; DIM * 2];
        f.read_exact_at(&mut v, offset(i) + 32).map_err(|e| Error::msg(format!("{}: {e}", self.path.display())))?;
        Ok(Some(v))
    }

    fn append(&mut self, batch: &[(Hash, Vec<f32>)]) -> Result<()> {
        let records: Vec<(Hash, Vec<u8>)> = batch.iter().map(|(h, v)| (*h, to_f16_bytes(v))).collect();
        let bytes: Vec<u8> = records.iter().flat_map(|(h, v)| h.iter().chain(v).copied()).collect();
        let f = self.file.as_mut().expect("opened for appending");
        if let Err(e) = f.write_all(&bytes) {
            let _ = f.set_len(offset(self.records)); // the next batch starts at a record boundary
            return Err(Error::msg(format!("{}: {e}", self.path.display())));
        }
        for (h, v) in records {
            self.at.insert(h, (self.records, vector_key(&h, &v)));
            self.records += 1;
        }
        Ok(())
    }
}

/// Everything `ks index rebuild` puts into Redis for the passages of one pool.
pub struct PassageSet {
    /// The first 16 bytes of each table row (see `Table::decode`); the vector key follows once the vectors are known.
    rows: Vec<[u8; 16]>,
    hashes: Vec<Hash>,
    words: Words,
    cache: VectorCache,
    /// The texts without a vector, kept only to embed them.
    missing: HashMap<Hash, String>,
}

impl PassageSet {
    /// The passages of the cards that search serves (`skip_reason` null, the first card of an id). `embed` keeps the texts
    /// `cache` has no vector for, for `embed_missing`.
    pub fn load(data: &Path, cards: &[Card], cache: VectorCache, embed: bool) -> Result<PassageSet> {
        let mut s = PassageSet { rows: vec![], hashes: vec![], words: Words::default(), cache, missing: HashMap::new() };
        let mut seen = HashSet::new();
        for card in cards.iter().filter(|c| seen.insert(c.id.as_str()) && c.skip_reason.is_none()) {
            let Some(body) = long_summary(data, card) else { continue };
            let id = hex::decode(&card.id).map_err(|_| Error::msg(format!("card id {} is not hexadecimal", card.id)))?;
            for (start, slice) in slices(&body) {
                let text = passage_text(card, slice);
                let len = s.words.add(s.hashes.len() as u32, &text);
                let hash = passage_hash(&text);
                let mut row = [0u8; 16];
                row[..8].copy_from_slice(&id);
                row[8..12].copy_from_slice(&(start as u32).to_le_bytes());
                row[12..].copy_from_slice(&len.to_le_bytes());
                s.rows.push(row);
                s.hashes.push(hash);
                if embed && !s.cache.has(&hash) {
                    s.missing.insert(hash, text);
                }
            }
        }
        Ok(s)
    }

    pub fn len(&self) -> usize {
        self.hashes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.hashes.is_empty()
    }

    pub fn with_vector(&self) -> usize {
        self.hashes.iter().filter(|h| self.cache.has(h)).count()
    }

    /// Embed the texts without a vector, shortest first, and append each batch to the cache at once, so an interrupted run
    /// goes on where it stopped. A failed batch is left out (the next rebuild tries it again) and `MAX_FAILURES` in a row end
    /// the run. Returns how many texts were embedded and the last failure; `progress` gets (texts done, texts to do).
    pub fn embed_missing(&mut self, e: &dyn Embedder, progress: &mut dyn FnMut(usize, usize)) -> (usize, Option<String>) {
        let mut todo: Vec<(Hash, String)> = std::mem::take(&mut self.missing).into_iter().collect();
        todo.sort_by_key(|(h, t)| (t.len(), *h));
        let (mut embedded, mut failures, mut last) = (0, 0, None);
        for (i, batch) in todo.chunks(EMBED_BATCH).enumerate() {
            let texts: Vec<String> = batch.iter().map(|(_, t)| t.clone()).collect();
            let got = e.embed(&texts, Duration::from_secs(300)).and_then(|vs| {
                if vs.len() != batch.len() || !vs.iter().all(|v| is_unit(v)) {
                    return Err(format!("the embedding server did not return a usable vector of {DIM} values per text"));
                }
                self.cache.append(&batch.iter().map(|(h, _)| *h).zip(vs).collect::<Vec<_>>()).map_err(|e| e.to_string())
            });
            match got {
                Ok(()) => (embedded, failures) = (embedded + batch.len(), 0),
                Err(m) => {
                    last = Some(m);
                    failures += 1;
                    if failures == MAX_FAILURES {
                        break;
                    }
                }
            }
            progress((i + 1) * EMBED_BATCH, todo.len());
        }
        (embedded, last)
    }

    /// See `Table::decode`.
    pub(crate) fn table(&self) -> Vec<u8> {
        self.rows.iter().zip(&self.hashes).flat_map(|(r, h)| r.iter().copied().chain(self.cache.at.get(h).map_or([0; 16], |x| x.1))).collect()
    }

    /// Whether enough passages have a vector for meaning search (`MIN_VECTOR_SHARE`).
    pub fn meaning(&self) -> bool {
        enough(self.len(), self.with_vector())
    }

    /// (token, posting list) of every token.
    pub(crate) fn words(&self) -> impl ExactSizeIterator<Item = (&str, &[u8])> {
        self.words.0.iter().map(|(t, (_, list))| (t.as_str(), list.as_slice()))
    }

    /// (vector key in hex, text hash) of every distinct passage text that has a vector.
    pub(crate) fn vectors(&self) -> Vec<(String, Hash)> {
        let mut seen = HashSet::new();
        self.hashes.iter().filter(|h| seen.insert(**h)).filter_map(|h| Some((hex::encode(self.cache.at.get(h)?.1), *h))).collect()
    }

    pub(crate) fn vector(&self, h: &Hash) -> Result<Vec<u8>> {
        self.cache.get(h)?.ok_or_else(|| Error::msg("a passage vector is gone from the vector file"))
    }
}

// ---- searching ----

/// What a passage search needs besides the index: the data directory (the passage texts are read from its long summaries)
/// and the embedding server. Keep one for the life of the process: it holds the circuit breaker (`fusion::switch`).
pub struct PassageSearch {
    pub(crate) data: PathBuf,
    switch: Option<Switch>,
}

fn enough(passages: usize, with_vector: usize) -> bool {
    with_vector > 0 && with_vector as f64 >= MIN_VECTOR_SHARE * passages as f64
}

/// The embedding server `KS_EMBED_URL` names (`http://127.0.0.1:<port>` or `unix:<socket path>`), if it is set.
pub fn env_embedder() -> Result<Option<HttpEmbedder>> {
    match std::env::var("KS_EMBED_URL").ok().filter(|u| !u.is_empty()) {
        Some(u) => HttpEmbedder::local(&u).map(Some).map_err(|e| Error::msg(format!("KS_EMBED_URL: {e}"))),
        None => Ok(None),
    }
}

impl PassageSearch {
    /// `embed` None: words only.
    pub fn new(data: &Path, embed: Option<Arc<dyn Embedder>>) -> PassageSearch {
        // 3 s, not the 700 ms of `ks fusion`: an idle embedding server can be slow to wake, and a late answer costs meaning search
        let cfg = SwitchConfig { timeout_ms: 3000, cooldown_ms: 5000, on_timeout_ms: 3000, min_vector_share: MIN_VECTOR_SHARE };
        PassageSearch { data: data.to_path_buf(), switch: embed.map(|e| Switch::new(Mode::Auto, &cfg, e, Arc::new(SystemClock::new()), DIM)) }
    }

    pub fn from_env(data: &Path) -> Result<PassageSearch> {
        Ok(PassageSearch::new(data, env_embedder()?.map(|e| Arc::new(e) as Arc<dyn Embedder>)))
    }

    /// How many queries were searched by meaning so far.
    pub fn embedded(&self) -> u64 {
        self.switch.as_ref().and_then(|s| s.state().counts.get("on").copied()).unwrap_or(0)
    }

    /// Start embedding a question on its own thread; Err(why) when this search goes by words only.
    pub(crate) fn begin(&self, question: &str, passages: usize, with_vector: usize) -> std::result::Result<Begin, &'static str> {
        let switch = self.switch.as_ref().ok_or("no-server")?;
        if !enough(passages, with_vector) {
            return Err("few-vectors");
        }
        if question.trim().is_empty() {
            return Err("no-question");
        }
        Ok(switch.begin(question))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bm25_scores_equal_the_reference() {
        let texts = ["T one\nredis ttl redis cache", "T one\nqueue", "T two\n레디스 캐시 ttl", "T three\nredis-stack notes and more words here to be long"];
        let mut w = Words::default();
        let mut table = vec![];
        for (i, t) in texts.iter().enumerate() {
            let len = w.add(i as u32, t);
            table.extend([i.min(1) as u8; 8].into_iter().chain(0u32.to_le_bytes()).chain(len.to_le_bytes()).chain([i as u8; 16]));
        }
        let t = Table::decode(&table).unwrap();
        assert_eq!(t.lens, [6, 3, 6, 13]);
        let lists: Vec<Vec<u8>> = query_tokens("redis ttl", Some(&["redis 캐시".into()])).iter().filter_map(|q| w.0.get(q).map(|x| x.1.clone())).collect();
        assert_eq!(lists.len(), 3, "a repeated query word counts once");
        let got = t.bm25(&lists).unwrap();
        // from the Python reference; the second passage holds none of the words
        let want = [(0, 1.729143744415299), (2, 2.0148722598098328), (3, 0.5131955086838056)];
        assert_eq!(got.iter().map(|x| x.0).collect::<Vec<_>>(), want.map(|x| x.0));
        assert!(got.iter().zip(want).all(|(g, w)| (g.1 - w.1).abs() < 1e-12), "{got:?}");
        // the last three passages are one card: it ranks by the best of them
        assert_eq!(t.top_cards(got.into_iter()), [("01".repeat(8), 2), ("00".repeat(8), 0)]);
    }

    #[test]
    fn posting_lists_keep_gaps_and_counts_and_damage_is_an_error() {
        let mut w = Words::default();
        for (n, text) in [(0, "x"), (3, "x x x"), (70_000, "x")] {
            w.add(n, text);
        }
        let list = &w.0["x"].1;
        assert_eq!(postings(list, 70_001).unwrap(), [(0, 1), (3, 3), (70_000, 1)]);
        assert!(postings(list, 70_000).is_err(), "a passage outside the table");
        assert!(postings(&list[..list.len() - 1], 70_001).is_err(), "cut off");
        assert!(Table::decode(&[0; 33]).is_err());
    }
}
