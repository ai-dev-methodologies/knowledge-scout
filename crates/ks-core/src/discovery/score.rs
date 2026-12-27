//! The score `S = R · F · N · P`, each factor in [0, 1].
//!
//! - **R, relevance**: Okapi BM25 of the listing (title, subtitle, tags, snippet) against the topic profile (core
//!   keywords weight 1, adjacent 0.5, terms of human-accepted articles `exemplar_weight`), saturated as
//!   `1 − exp(−bm25 / K)`.
//! - **F, freshness**: `2^(−age / half_life)`.
//! - **N, novelty**: `1 − max similarity to the cards we have`, plus a bonus for a subtopic few accepted articles
//!   cover. Without a card index N is a neutral constant and the candidate's reason says so.
//! - **P, source prior**: the Beta(1, 1) posterior mean of the author's and the publication's accept rates, mapped
//!   to `0.5 + 0.5·mean`, so a source nobody has judged yet (0.75) does not halve every score.
use super::config::Topic;
use crate::collect::NON_WORD;
use crate::normalize::js_len;
use std::collections::{BTreeMap, HashMap};

/// Lowercased words of at least two characters (the tokenizer `ks search` uses for query text), plus single digits:
/// without them the keyword "opus 5.6" would be just "opus".
pub fn tokenize(s: &str) -> Vec<String> {
    NON_WORD.split(&s.to_lowercase()).filter(|t| js_len(t) >= 2 || t.chars().all(|c| c.is_ascii_digit()) && !t.is_empty()).map(str::to_string).collect()
}

/// The title counts twice: it is the one field every listing has, and the one an author chooses most carefully.
const TITLE_WEIGHT: f64 = 2.0;

/// The text of one listed article, as weighted token fields. A phrase never spans two fields (or two tags).
#[derive(Debug, Clone)]
pub struct Doc {
    fields: Vec<(Vec<String>, f64)>,
}

impl Doc {
    pub fn of(title: &str, subtitle: &str, tags: &[String], snippet: &str) -> Doc {
        let mut fields = vec![(tokenize(title), TITLE_WEIGHT), (tokenize(subtitle), 1.0), (tokenize(snippet), 1.0)];
        fields.extend(tags.iter().map(|t| (tokenize(t), 1.0)));
        Doc { fields }
    }

    /// Weighted count of `phrase` (consecutive tokens).
    pub fn tf(&self, phrase: &[String]) -> f64 {
        if phrase.is_empty() {
            return 0.0;
        }
        self.fields.iter().map(|(toks, w)| w * toks.windows(phrase.len()).filter(|win| *win == phrase).count() as f64).sum()
    }

    /// Weighted length in tokens.
    pub fn len(&self) -> f64 {
        self.fields.iter().map(|(toks, w)| w * toks.len() as f64).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0.0
    }
}

/// The weighted phrases of a topic profile.
#[derive(Debug, Clone)]
pub struct Profile {
    pub terms: Vec<(Vec<String>, f64)>,
}

impl Profile {
    pub fn new(topic: &Topic, exemplar_terms: &[String], exemplar_weight: f64) -> Profile {
        let mut terms: Vec<(Vec<String>, f64)> = vec![];
        let weighted = topic.keywords.core.iter().map(|k| (k, 1.0)).chain(topic.keywords.adjacent.iter().map(|k| (k, 0.5))).chain(exemplar_terms.iter().map(|k| (k, exemplar_weight)));
        for (k, w) in weighted {
            let phrase = tokenize(k);
            if phrase.is_empty() || w <= 0.0 {
                continue;
            }
            // a phrase listed twice keeps its highest weight
            match terms.iter_mut().find(|(p, _)| *p == phrase) {
                Some(t) => t.1 = t.1.max(w),
                None => terms.push((phrase, w)),
            }
        }
        Profile { terms }
    }
}

/// Document frequencies of the profile phrases over a corpus: the current batch plus the candidates seen before.
///
/// The corpus is padded with `background` documents that contain no profile phrase. Without them a cold start (a
/// corpus of a handful of listings), or a tag channel where every listing carries the tag, would push the idf of a
/// core keyword to almost nothing; with them a phrase in every real document still keeps a modest positive weight,
/// and the rarer phrase still weighs more.
#[derive(Debug, Clone)]
pub struct Corpus {
    docs: usize,
    background: usize,
    total_len: f64,
    df: HashMap<Vec<String>, usize>,
}

impl Corpus {
    pub fn build(profile: &Profile, docs: &[&Doc], background: usize) -> Corpus {
        let mut df = HashMap::new();
        for (phrase, _) in &profile.terms {
            df.insert(phrase.clone(), docs.iter().filter(|d| d.tf(phrase) > 0.0).count());
        }
        Corpus { docs: docs.len(), background, total_len: docs.iter().map(|d| d.len()).sum(), df }
    }

    /// `ln(1 + (N − n + 0.5) / (n + 0.5))`, N counting the background documents.
    pub fn idf(&self, phrase: &[String]) -> f64 {
        let n = self.df.get(phrase).copied().unwrap_or(0) as f64;
        let total = (self.docs + self.background) as f64;
        (1.0 + (total - n + 0.5) / (n + 0.5)).ln()
    }

    pub fn avgdl(&self) -> f64 {
        if self.docs == 0 || self.total_len == 0.0 {
            1.0
        } else {
            self.total_len / self.docs as f64
        }
    }
}

/// Okapi BM25 of `doc` against the profile: `Σ w · idf · tf(k1 + 1) / (tf + k1(1 − b + b·dl/avgdl))`.
pub fn bm25(profile: &Profile, doc: &Doc, corpus: &Corpus, k1: f64, b: f64) -> f64 {
    let norm = k1 * (1.0 - b + b * doc.len() / corpus.avgdl());
    profile
        .terms
        .iter()
        .map(|(phrase, w)| {
            let tf = doc.tf(phrase);
            if tf == 0.0 {
                0.0
            } else {
                w * corpus.idf(phrase) * tf * (k1 + 1.0) / (tf + norm)
            }
        })
        .sum()
}

/// R: BM25 saturated into [0, 1). `saturation` is the BM25 score that gives R = 1 − 1/e ≈ 0.63.
pub fn relevance(bm25: f64, saturation: f64) -> f64 {
    if bm25 <= 0.0 {
        0.0
    } else {
        1.0 - (-bm25 / saturation).exp()
    }
}

/// F = 2^(−age / half_life). A future date counts as today; an unknown one as `unknown_age_days` old.
pub fn freshness(age_days: Option<f64>, half_life_days: f64, unknown_age_days: f64) -> f64 {
    let age = age_days.unwrap_or(unknown_age_days).max(0.0);
    (-age / half_life_days).exp2()
}

/// The oldest age in days at which `most · F` is still at least `tau`, `most` being the highest `N · P` an article can
/// have. R is at most 1, so no such article reaches `tau` when older. `None` when `most` is not above `tau`.
pub fn reach_days(half_life_days: f64, most: f64, tau: f64) -> Option<f64> {
    (most > tau).then(|| half_life_days * (most / tau).log2())
}

/// P from (accepted, rejected) counts of the author and the publication: `0.5 + 0.5 · m`, where m is the mean of the
/// Beta(1, 1) posterior means of the sources present (0.5 when there is none).
pub fn source_prior(author: Option<(u32, u32)>, publication: Option<(u32, u32)>) -> f64 {
    let means: Vec<f64> = [author, publication].into_iter().flatten().map(|(a, r)| (1.0 + a as f64) / (2.0 + a as f64 + r as f64)).collect();
    let m = if means.is_empty() { 0.5 } else { means.iter().sum::<f64>() / means.len() as f64 };
    0.5 + 0.5 * m
}

/// N = (1 − max similarity, or `neutral` without an index) + `bonus`, clamped to [0, 1].
pub fn novelty(max_similarity: Option<f64>, neutral: f64, bonus: f64) -> f64 {
    let base = max_similarity.map_or(neutral, |s| 1.0 - s.clamp(0.0, 1.0));
    (base + bonus).clamp(0.0, 1.0)
}

/// `bonus · (1 − covered_s / max_covered)` for the least covered subtopic the article matches; 0 when it matches
/// none. `covered` counts human-accepted articles per subtopic.
pub fn gap_bonus(topic: &Topic, doc: &Doc, covered: &BTreeMap<String, u32>, bonus: f64) -> f64 {
    let max = topic.subtopics.iter().map(|s| covered.get(&s.id).copied().unwrap_or(0)).max().unwrap_or(0).max(1) as f64;
    topic.subtopics.iter().filter(|s| s.keywords.iter().any(|k| doc.tf(&tokenize(k)) > 0.0)).map(|s| bonus * (1.0 - covered.get(&s.id).copied().unwrap_or(0) as f64 / max)).fold(0.0, f64::max)
}

/// The subtopics of `topic` an article matches.
pub fn subtopics_of<'t>(topic: &'t Topic, doc: &Doc) -> Vec<&'t str> {
    topic.subtopics.iter().filter(|s| s.keywords.iter().any(|k| doc.tf(&tokenize(k)) > 0.0)).map(|s| s.id.as_str()).collect()
}
