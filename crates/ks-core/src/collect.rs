//! Candidate collection (port of collect_candidates.mjs).
use crate::normalize::{js_cmp, js_len, js_trim};
use crate::passages::{Meaning, PassageHit};
use crate::{card::Card, vocab::Vocab, Error, Result};
use regex::Regex;
use serde::Serialize;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Query {
    pub qid: String,
    pub query: String,
    pub terms: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Candidate {
    pub card_key: String,
    pub path: Option<String>,
    pub title: Option<String>,
    pub matched_terms: Vec<String>,
    pub text_hits: Vec<String>,
    pub rank: usize,
    /// The passage of the long summary that found the card, if one did (see `passages`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub passage: Option<PassageHit>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ScopeCount {
    pub l1_cards: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct QueryResult {
    pub qid: String,
    pub scope: ScopeCount,
    pub candidates: Vec<Candidate>,
    /// Query terms the vocabulary did not resolve (normalization and aliases included); they can only match as text.
    pub unknown_terms: Vec<String>,
    /// See `Ranking::meaning_search`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub meaning_search: Option<Meaning>,
}

/// Validate `[{qid, query, terms?}]` with the same rules as the node collector.
pub fn parse_queries(v: &Value) -> Result<Vec<Query>> {
    let list = v.as_array().ok_or_else(|| Error::msg("--queries must be a JSON array of {qid, query, terms?}"))?;
    let mut out = Vec::with_capacity(list.len());
    for (i, q) in list.iter().enumerate() {
        let qid = match q.get("qid").and_then(Value::as_str) {
            Some(s) if !s.is_empty() => s.to_string(),
            _ => return Err(Error::msg(format!("query {i}: qid required"))),
        };
        let query = q.get("query").and_then(Value::as_str).ok_or_else(|| Error::msg(format!("query {qid}: query must be a string")))?.to_string();
        let terms = match q.get("terms") {
            None => None,
            Some(Value::Array(a)) if a.iter().all(Value::is_string) => Some(a.iter().map(|t| t.as_str().unwrap().to_string()).collect()),
            Some(_) => return Err(Error::msg(format!("query {qid}: terms must be an array of strings"))),
        };
        let q = Query { qid, query, terms };
        check_query_limits(&q)?;
        out.push(q);
    }
    Ok(out)
}

pub const MAX_TERMS: usize = 32;
pub const MAX_TERM_CHARS: usize = 64;
pub const MAX_QUERY_CHARS: usize = 512;

/// Input caps for one query (CLI and MCP): at most 32 terms of at most 64 characters each, and a query
/// text of at most 512 characters. Every term (or query word) becomes an infix clause in the Redis
/// query, so unbounded input would mean unbounded server work.
pub fn check_query_limits(q: &Query) -> Result<()> {
    if q.query.chars().count() > MAX_QUERY_CHARS {
        return Err(Error::msg(format!("query {}: query must be at most {MAX_QUERY_CHARS} characters", q.qid)));
    }
    if let Some(ts) = &q.terms {
        if ts.len() > MAX_TERMS {
            return Err(Error::msg(format!("query {}: at most {MAX_TERMS} terms", q.qid)));
        }
        if ts.iter().any(|t| t.chars().count() > MAX_TERM_CHARS) {
            return Err(Error::msg(format!("query {}: each term must be at most {MAX_TERM_CHARS} characters", q.qid)));
        }
    }
    Ok(())
}

pub(crate) static NON_WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[^\p{L}\p{N}]+").unwrap());

fn uniq(xs: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut seen = HashSet::new();
    xs.into_iter().filter(|x| seen.insert(x.clone())).collect()
}

/// Korean particles (josa) and the plural suffix 들, stripped from the end of a query word: longer endings first, so
/// "으로" is tried before "로" and "에서" before "에".
const JOSA: [&str; 16] = ["에서", "으로", "들", "로", "를", "을", "은", "는", "이", "가", "의", "에", "와", "과", "도", "만"];
/// The endings of `JOSA` another particle can follow ("에서는", "으로도", "들이", "와는", "만을"); the others end a word, so a
/// second strip only removes one of these ("재시도를" -> "재시도", not on to "재시").
const INNER_JOSA: [&str; 8] = ["에서", "으로", "들", "로", "에", "와", "과", "만"];

/// A query word without its Korean particles, at most two of them ("에이전트에서는" -> "에이전트"; the second one only from
/// `INNER_JOSA`). An ending is only removed when two or more characters (UTF-16 units) stay, so a short word that merely
/// ends in a particle's syllable ("평가", "정의") is kept whole, and not after a 하/되 verb stem, where 는/은 are verb
/// endings ("유지하는" stays). A word the vocabulary knows is kept as it is, before and after each strip.
fn strip_josa<'w>(word: &'w str, vocab: &Vocab) -> &'w str {
    let mut w = word;
    for endings in [&JOSA[..], &INNER_JOSA[..]] {
        if vocab.resolve(w).is_some() {
            break;
        }
        match endings.iter().find_map(|j| w.strip_suffix(j).filter(|stem| js_len(stem) >= 2 && !stem.ends_with(['하', '되']))) {
            Some(stem) => w = stem,
            None => break,
        }
    }
    w
}

/// The longest vocabulary phrase a query may spell as separate words ("claude code" -> `claude-code`). The vocabulary
/// has terms of up to five words; a longer one is still found from its first five words only if that prefix is a term.
const MAX_PHRASE_WORDS: usize = 5;

/// Canonical terms of a query's words, read left to right: at each word the longest run of 2 to `MAX_PHRASE_WORDS`
/// words that resolves as one term (joined with `-`) wins and consumes its words; otherwise the word alone is resolved
/// (words shorter than two characters are not terms on their own). So "claude code" gives `claude-code`, not also `claude`.
fn phrase_terms(words: &[&str], vocab: &Vocab) -> Vec<String> {
    let mut out = vec![];
    let mut i = 0;
    while i < words.len() {
        let phrase = (2..=MAX_PHRASE_WORDS.min(words.len() - i)).rev().find_map(|n| vocab.resolve(&words[i..i + n].join("-")).map(|r| (n, r.term)));
        match phrase {
            Some((n, term)) => {
                out.push(term);
                i += n;
            }
            None => {
                if js_len(words[i]) >= 2 {
                    out.extend(vocab.resolve(words[i]).map(|r| r.term));
                }
                i += 1;
            }
        }
    }
    out
}

/// A query reduced to what matching uses: lowercased text terms and the canonical vocabulary terms they resolve to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryTerms {
    pub text_terms: Vec<String>,
    pub canon: Vec<String>,
    /// Explicit `terms` only (empty for a query text): for each text term, the concept it asks for. Concept `i` below
    /// `canon.len()` is `canon[i]` (with every given term that resolves to it); a term the vocabulary does not resolve is
    /// a concept of its own, numbered from `canon.len()` up.
    pub concept_of: Vec<usize>,
}

impl QueryTerms {
    /// How many distinct concepts explicit `terms` ask for; 0 for a query text.
    pub fn concepts(&self) -> usize {
        if self.concept_of.is_empty() {
            0
        } else {
            self.canon.len() + self.concept_of.iter().filter(|&&c| c >= self.canon.len()).count()
        }
    }
}

/// Explicit `terms` are used as given (trimmed, lowercased), each resolved whole. Without them the query text is split
/// into words (`[^\p{L}\p{N}]+`), Korean particles are stripped from each word (`strip_josa`), the text terms are the
/// words of two or more UTF-16 units that are not a particle themselves ("에서는" -> "에서", in most Korean cards), and
/// the canonical terms come from `phrase_terms`.
pub fn query_terms(q: &Query, vocab: &Vocab) -> QueryTerms {
    match &q.terms {
        Some(ts) => {
            let raw: Vec<String> = ts.iter().map(|t| js_trim(t).to_lowercase()).filter(|t| !t.is_empty()).collect();
            let canon = uniq(raw.iter().filter_map(|t| vocab.resolve(t).map(|r| r.term)));
            let text_terms = uniq(raw);
            let mut own = canon.len();
            let concept_of = text_terms
                .iter()
                .map(|t| {
                    vocab.resolve(t).and_then(|r| canon.iter().position(|c| *c == r.term)).unwrap_or_else(|| {
                        own += 1;
                        own - 1
                    })
                })
                .collect();
            QueryTerms { text_terms, canon, concept_of }
        }
        None => {
            let lower = q.query.to_lowercase();
            let words: Vec<&str> = NON_WORD.split(&lower).filter(|w| !w.is_empty()).map(|w| strip_josa(w, vocab)).collect();
            let text_terms = uniq(words.iter().filter(|w| js_len(w) >= 2 && !JOSA.contains(w)).map(|w| w.to_string()));
            QueryTerms { text_terms, canon: uniq(phrase_terms(&words, vocab)), concept_of: vec![] }
        }
    }
}

/// The terms of `t` the vocabulary does not know: no normalization, alias or plural fold resolves them, so they can only
/// match as text. Reported with every result so that a term missing from the vocabulary is not a silent empty result.
pub fn unknown_terms(t: &QueryTerms, vocab: &Vocab) -> Vec<String> {
    t.text_terms.iter().filter(|x| vocab.resolve(x).is_none()).cloned().collect()
}

/// One card prepared for matching: its canonical terms and its lowercased searchable text.
pub struct Entry<'a> {
    card: &'a Card,
    terms: HashSet<String>,
    text: String,
    title: String,
}

/// The canonical terms of a card under `vocab`: `tech_keywords` and `reusable_elements[].term` classified now, not the
/// `entities`/`techniques`/`domains` stored in the card (those are only as current as the vocabulary at import time).
/// The one definition of a card's terms: file matching (`Entry`) and the Redis `terms` TAG both use it.
pub fn card_terms(card: &Card, vocab: &Vocab) -> Vec<String> {
    let mut kw = card.tech_keywords.clone();
    kw.extend(card.reusable_elements.iter().map(|e| e.term.clone()));
    let set = vocab.classify_terms(&kw);
    set.entities.into_iter().chain(set.techniques).chain(set.domains).collect()
}

impl<'a> Entry<'a> {
    pub fn new(card: &'a Card, vocab: &Vocab) -> Entry<'a> {
        let mut parts: Vec<&str> = vec![];
        parts.extend(card.title.as_deref());
        parts.extend(card.summary.iter().map(String::as_str));
        parts.extend(card.problems.iter().map(String::as_str));
        parts.push(&card.limits);
        parts.extend(card.reusable_elements.iter().map(|e| e.desc.as_str()));
        Entry { card, terms: card_terms(card, vocab).into_iter().collect(), text: parts.join("\n").to_lowercase(), title: card.title.as_deref().unwrap_or("").to_lowercase() }
    }
}

/// A ranked card with the evidence that matched it.
#[derive(Debug, Clone)]
pub struct Found {
    pub card: Card,
    pub matched_terms: Vec<String>,
    pub text_hits: Vec<String>,
    pub rank: usize,
    /// See `Candidate::passage`. A card only a passage found has no `matched_terms` and no `text_hits`.
    pub passage: Option<PassageHit>,
}

/// The ranked candidates of one query and the size of the searched pool.
#[derive(Debug, Clone)]
pub struct Ranking {
    pub qid: String,
    pub l1_cards: usize,
    pub found: Vec<Found>,
    /// The query's terms that `vocab.resolve` could not resolve, in query order (see `QueryResult::unknown_terms`).
    pub unknown_terms: Vec<String>,
    /// Whether the question was searched by meaning. None when the cards alone were ranked, as for a reader, who
    /// must not learn about the passages.
    pub meaning_search: Option<Meaning>,
}

impl Ranking {
    pub fn into_result(self) -> QueryResult {
        QueryResult {
            qid: self.qid,
            scope: ScopeCount { l1_cards: self.l1_cards },
            candidates: self
                .found
                .into_iter()
                .map(|f| Candidate {
                    card_key: f.card.card_key,
                    path: f.card.source_path,
                    title: f.card.title,
                    matched_terms: f.matched_terms,
                    text_hits: f.text_hits,
                    rank: f.rank,
                    passage: f.passage,
                })
                .collect(),
            unknown_terms: self.unknown_terms,
            meaning_search: self.meaning_search,
        }
    }
}

struct Ranked<'e, 'a> {
    e: &'e Entry<'a>,
    matched: Vec<String>,
    hits: Vec<String>,
    score: f64,
    rarest: usize,
    /// The share of the asked concepts the card matched (explicit `terms`), else 1.
    coord: f64,
}

/// BM25's term-frequency saturation: the second occurrence of a word adds less than the first, the tenth almost nothing.
const K1: f64 = 1.2;
/// An occurrence in the title counts 1 + TITLE_BOOST times (BM25F-style field weight; the title is also part of the text).
const TITLE_BOOST: f64 = 0.5;

/// A text term is common when more than this share of the searchable cards contain it ...
const COMMON_SHARE: f64 = 0.1;
/// ... and more than this many cards (one page of Redis candidates): fetching fewer is cheap, so a small pool is never cut.
const COMMON_MIN_DF: usize = 1000;

/// A text term the Redis backend can count exactly: one run of two or more letters or digits, so the infix query
/// `*term*` finds exactly the cards whose text contains it.
pub fn countable(term: &str) -> bool {
    term.chars().count() >= 2 && !NON_WORD.is_match(term)
}

/// The common text terms of `t` in a pool of `n` cards, with their document frequency `df(term)` (None: not counted):
/// countable terms in more than `COMMON_SHARE` of the pool and more than `COMMON_MIN_DF` cards. They still add to a
/// card's score, but a card they alone match is not a candidate, so a query word like "the" or "으로" does not pull in
/// most of the pool (on a large private pool, 9 of 10 query texts matched over 4,400 cards this way). None when every
/// text term is common and `t` has no canonical term: then the common words are all the query has, and they match as
/// usual.
pub fn common_terms(t: &QueryTerms, n: usize, df: &dyn Fn(&str) -> Option<usize>) -> HashMap<String, usize> {
    let common: HashMap<String, usize> =
        t.text_terms.iter().filter(|w| countable(w)).filter_map(|w| df(w).filter(|&d| d > COMMON_MIN_DF && d as f64 > COMMON_SHARE * n as f64).map(|d| (w.clone(), d))).collect();
    if t.canon.is_empty() && common.len() == t.text_terms.len() {
        HashMap::new()
    } else {
        common
    }
}

/// BM25's inverse document frequency over `n` cards: rare evidence weighs more, and it is never negative.
fn idf(n: usize, df: usize) -> f64 {
    (1.0 + (n.saturating_sub(df) as f64 + 0.5) / (df as f64 + 0.5)).ln()
}

/// Rank `entries` for one query by a score: the sum of the evidence that matched, each part weighed by its rarity among
/// the `n` searchable cards (BM25 without length normalization, with the title as a boosted field):
///
/// * a matched canonical term `t`: `idf(df(t))`, `df` from the caller;
/// * a text hit `w` (the card's text contains the query word): `idf(df_text(w)) * tf * (K1 + 1) / (tf + K1)` with
///   `tf` = occurrences of `w` in the text + `TITLE_BOOST` * occurrences in the title. `df_text(w)` is the number of
///   cards in the whole pool whose text contains `w`: `counted[w]` when the caller counted it, else the count over
///   `entries`, which hold every card that contains a term the caller did not count (see below).
///
/// A card that matches no canonical term and only common text terms (`common_terms`, decided on the same counts) is
/// dropped. The Redis backend counts the common terms instead of fetching their cards and passes them as `counted`; the
/// file backend passes every card and nothing counted, so both decide alike.
///
/// With explicit `terms` the sum is multiplied by the share of the asked concepts the card matched (`concept_of`; a
/// concept is matched by its term or by any given term the card spells): a given term is both a canonical term and a
/// text term, so a card that carries a term and also spells it counts it twice, and without this one term matched twice
/// would outrank three distinct terms matched once. A query text is not coordinated (its words include ones that are not
/// asked concepts).
///
/// So a card whose title spells the query outranks one that only shares a vocabulary term, and a rare word outweighs
/// several common ones. Ties: more matched terms, more text hits, rarest matched term (lowest `df`) asc, card_key asc
/// (UTF-16 order). Truncate to `limit` after ranking. Entries that match nothing are dropped, so `entries` may be any
/// superset of the candidate cards. The score is summed in query order, so the same inputs give the same order.
pub fn rank_entries(entries: &[&Entry], terms: &QueryTerms, n: usize, limit: usize, df: &dyn Fn(&str) -> usize, counted: &HashMap<String, usize>) -> Vec<Found> {
    let mut ranked: Vec<Ranked> = vec![];
    let mut df_text = vec![0usize; terms.text_terms.len()];
    for &e in entries {
        let mut asked = vec![false; terms.concepts()];
        let mut matched = vec![];
        for (i, t) in terms.canon.iter().enumerate() {
            if e.terms.contains(t) {
                matched.push(t.clone());
                if let Some(a) = asked.get_mut(i) {
                    *a = true;
                }
            }
        }
        let mut hits = vec![];
        for (i, t) in terms.text_terms.iter().enumerate() {
            if e.text.contains(t.as_str()) {
                df_text[i] += 1;
                hits.push(t.clone());
                if let Some(&c) = terms.concept_of.get(i) {
                    asked[c] = true;
                }
            }
        }
        if matched.is_empty() && hits.is_empty() {
            continue;
        }
        let rarest = matched.iter().map(|t| df(t)).min().unwrap_or(usize::MAX);
        let coord = if asked.is_empty() { 1.0 } else { asked.iter().filter(|&&a| a).count() as f64 / asked.len() as f64 };
        ranked.push(Ranked { e, matched, hits, score: 0.0, rarest, coord });
    }
    for (t, d) in terms.text_terms.iter().zip(&mut df_text) {
        if let Some(&c) = counted.get(t) {
            *d = c;
        }
    }
    let common = common_terms(terms, n, &|w| terms.text_terms.iter().position(|t| t == w).map(|i| df_text[i]));
    ranked.retain(|r| !r.matched.is_empty() || r.hits.iter().any(|h| !common.contains_key(h)));
    let text_idf: HashMap<&str, f64> = terms.text_terms.iter().zip(&df_text).map(|(t, &d)| (t.as_str(), idf(n, d))).collect();
    for r in &mut ranked {
        let term_part: f64 = r.matched.iter().map(|t| idf(n, df(t))).sum();
        let text_part: f64 = r
            .hits
            .iter()
            .map(|w| {
                let tf = r.e.text.matches(w.as_str()).count() as f64 + TITLE_BOOST * r.e.title.matches(w.as_str()).count() as f64;
                text_idf[w.as_str()] * tf * (K1 + 1.0) / (tf + K1)
            })
            .sum();
        r.score = (term_part + text_part) * r.coord;
    }
    ranked.sort_by(|x, y| {
        y.score
            .total_cmp(&x.score)
            .then(y.matched.len().cmp(&x.matched.len()))
            .then(y.hits.len().cmp(&x.hits.len()))
            .then(x.rarest.cmp(&y.rarest))
            .then_with(|| js_cmp(&x.e.card.card_key, &y.e.card.card_key))
    });
    ranked.into_iter().take(limit).enumerate().map(|(i, r)| Found { card: r.e.card.clone(), matched_terms: r.matched, text_hits: r.hits, rank: i + 1, passage: None }).collect()
}

/// Candidate pool = cards with `skip_reason` null, ranked as described on [`rank_entries`].
pub fn collect_ranked(cards: &[Card], vocab: &Vocab, queries: &[Query], limit: usize) -> Vec<Ranking> {
    let entries: Vec<Entry> = cards.iter().filter(|c| c.skip_reason.is_none()).map(|c| Entry::new(c, vocab)).collect();
    let mut df: HashMap<&str, usize> = HashMap::new();
    for e in &entries {
        for t in &e.terms {
            *df.entry(t.as_str()).or_default() += 1;
        }
    }
    let all: Vec<&Entry> = entries.iter().collect();
    queries
        .iter()
        .map(|q| {
            let t = query_terms(q, vocab);
            Ranking {
                qid: q.qid.clone(),
                l1_cards: entries.len(),
                found: rank_entries(&all, &t, entries.len(), limit, &|term| df[term], &HashMap::new()),
                unknown_terms: unknown_terms(&t, vocab),
                meaning_search: None,
            }
        })
        .collect()
}

pub fn collect(cards: &[Card], vocab: &Vocab, queries: &[Query], limit: usize) -> Vec<QueryResult> {
    collect_ranked(cards, vocab, queries, limit).into_iter().map(Ranking::into_result).collect()
}

/// Paths of every `*.md` under `dir`, recursive, in sorted path order. Symlinks (to files or
/// directories) are skipped, never followed: cards are only the regular files inside `dir`.
pub fn md_paths(dir: &Path) -> Result<Vec<PathBuf>> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
        let rd = std::fs::read_dir(dir).map_err(|e| Error::msg(format!("{}: {e}", dir.display())))?;
        let mut entries: Vec<PathBuf> = rd.map(|e| e.map(|e| e.path())).collect::<std::io::Result<_>>().map_err(|e| Error::msg(format!("{}: {e}", dir.display())))?;
        entries.sort();
        for p in entries {
            let ft = std::fs::symlink_metadata(&p).map_err(|e| Error::msg(format!("{}: {e}", p.display())))?.file_type();
            if ft.is_dir() {
                walk(&p, out)?;
            } else if ft.is_file() && p.extension().is_some_and(|x| x == "md") {
                out.push(p);
            }
        }
        Ok(())
    }
    let mut out = vec![];
    walk(dir, &mut out)?;
    Ok(out)
}

/// Load every `*.md` card under `dir` (recursive, sorted by path). A file that fails to parse is an error.
pub fn load_cards(dir: &Path) -> Result<Vec<Card>> {
    md_paths(dir)?
        .into_iter()
        .map(|p| {
            let src = std::fs::read_to_string(&p).map_err(|e| Error::msg(format!("{}: {e}", p.display())))?;
            Card::parse(&src).map_err(|e| Error::msg(format!("{}: {e}", p.display())))
        })
        .collect()
}
