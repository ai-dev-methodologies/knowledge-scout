//! N's input: how close a new article is to the cards we already have, measured with ks's own search, so the engine
//! curates its own collection.
//!
//! The article's title and subtitle become a `ks search` query (words of at least three letters, stopwords removed);
//! the similarity is the share of those words the best-matching card contains, among the top [`TOP_CARDS`] cards
//! search ranks (search orders by a score in which a rare vocabulary term can outweigh several words, so the card that
//! contains the most words need not rank first).
//! [`CardsNovelty`] searches the card files, [`IndexNovelty`] the Redis index; both rank exactly as `ks search` does.
use super::score::tokenize;
use crate::card::Card;
use crate::collect::{collect_ranked, Query, Ranking, MAX_TERMS, MAX_TERM_CHARS};
use crate::index::{Checked, Index};
use crate::vocab::Vocab;

/// The highest similarity, in [0, 1], between an article and an existing card; `None` when no index is available.
pub trait Novelty {
    fn max_similarity(&mut self, title: &str, subtitle: &str) -> Option<f64>;
}

/// No index: N falls back to its neutral value and the score says so.
pub struct Unavailable(pub String);

impl Novelty for Unavailable {
    fn max_similarity(&mut self, _title: &str, _subtitle: &str) -> Option<f64> {
        None
    }
}

/// The share of an article's query terms the best card matched.
pub fn similarity(hits: usize, terms: usize) -> f64 {
    if terms == 0 {
        0.0
    } else {
        (hits as f64 / terms as f64).min(1.0)
    }
}

pub(crate) const STOPWORDS: &[&str] = &[
    "the", "and", "for", "with", "you", "your", "how", "what", "why", "when", "are", "was", "from", "this", "that", "into", "its", "our", "can", "use", "using", "not", "but", "all", "new", "one",
    "two", "via", "about", "more", "most", "than", "will", "should", "could", "would", "have", "has",
];

/// The query terms of an article: distinct words of three or more characters, stopwords removed, at most
/// `MAX_TERMS`, each at most `MAX_TERM_CHARS` long (the limits every ks search query has).
pub fn query_terms(title: &str, subtitle: &str) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for t in tokenize(&format!("{title} {subtitle}")) {
        if t.chars().count() >= 3 && t.chars().count() <= MAX_TERM_CHARS && !STOPWORDS.contains(&t.as_str()) && !out.contains(&t) {
            out.push(t);
        }
    }
    out.truncate(MAX_TERMS);
    out
}

fn query(terms: &[String]) -> Query {
    Query { qid: "novelty".into(), query: terms.join(" "), terms: Some(terms.to_vec()) }
}

/// How many of the top-ranked cards N compares with. Ceiling: a near-duplicate ranked below this many cards (each
/// scoring higher, for example by rarer vocabulary terms of the title) is missed; raise it if reviews show such misses.
pub const TOP_CARDS: usize = 20;

/// The highest similarity among the cards of one ranking (text hits over query terms).
fn best(r: &Ranking, terms: usize) -> f64 {
    r.found.iter().map(|f| similarity(f.text_hits.len(), terms)).fold(0.0, f64::max)
}

/// ks search over the card files: give it the cards `ks search --backend file` serves (`pool::load_pool`).
pub struct CardsNovelty {
    pub cards: Vec<Card>,
    pub vocab: Vocab,
}

impl Novelty for CardsNovelty {
    fn max_similarity(&mut self, title: &str, subtitle: &str) -> Option<f64> {
        let terms = query_terms(title, subtitle);
        if terms.is_empty() {
            return Some(0.0);
        }
        let r = collect_ranked(&self.cards, &self.vocab, &[query(&terms)], TOP_CARDS);
        Some(r.first().map_or(0.0, |r| best(r, terms.len())))
    }
}

/// ks search over the Redis index, checked fresh against the card files once when built. A search that fails turns
/// novelty off for the rest of the run (the reason is kept), instead of failing the poll.
pub struct IndexNovelty {
    pub index: Index,
    pub checked: Checked,
    pub vocab: Vocab,
    pub failed: Option<String>,
}

impl Novelty for IndexNovelty {
    fn max_similarity(&mut self, title: &str, subtitle: &str) -> Option<f64> {
        if self.failed.is_some() {
            return None;
        }
        let terms = query_terms(title, subtitle);
        if terms.is_empty() {
            return Some(0.0);
        }
        match self.index.search_checked(&self.checked, &self.vocab, &[query(&terms)], TOP_CARDS) {
            Ok(r) => Some(r.first().map_or(0.0, |r| best(r, terms.len()))),
            Err(e) => {
                self.failed = Some(e.to_string());
                None
            }
        }
    }
}
