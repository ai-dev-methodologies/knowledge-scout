//! Selection: hard filters, the score, and the three bands.
//!
//! An auto-accept gets an auto decision and a pending queue row with priority `π = w_t · S`; an auto-reject gets an
//! auto decision; a review candidate gets neither and waits for a person (see `digest`).
use super::canonical::{candidate_id, canonical_url};
use super::clock::{format_ts, Ts, DAY};
use super::config::{SelectionConfig, Topic};
use super::filter::{hard_filter, Known, Verdict};
use super::novelty::{Novelty, STOPWORDS};
use super::provider::PollItem;
use super::score::{bm25, freshness, gap_bonus, novelty, relevance, source_prior, subtopics_of, tokenize, Corpus, Doc, Profile};
use super::store::{Band, By, CandidateRow, Decision, DecisionRow, QueueRow, QueueState, Score, State};
use std::collections::{BTreeMap, HashMap};

/// `S ≥ hi`: accept; `S ≤ lo`: reject; between: a person reviews it.
pub fn band(s: f64, hi: f64, lo: f64) -> Band {
    if s >= hi {
        Band::Accept
    } else if s <= lo {
        Band::Reject
    } else {
        Band::Review
    }
}

/// One listed item and the channel (of `topic`) that listed it.
#[derive(Debug, Clone)]
pub struct Incoming {
    pub channel: String,
    pub topic: String,
    pub item: PollItem,
}

/// The rows one selection run appends.
#[derive(Debug, Clone, Default)]
pub struct Selection {
    pub candidates: Vec<CandidateRow>,
    pub decisions: Vec<DecisionRow>,
    pub queue: Vec<QueueRow>,
    /// Items per channel that were not known before (recorded candidates, hard-filter rejects included).
    pub new_per_channel: BTreeMap<String, u64>,
    /// Items dropped without a row, by reason.
    pub dropped: BTreeMap<String, u64>,
}

/// A new item that passed deduplication.
struct Fresh<'a> {
    id: String,
    canonical: String,
    item: &'a PollItem,
    topic: &'a Topic,
    /// The other topics whose hard filters it passes (`selection.best_topic`).
    others: Vec<&'a Topic>,
    /// The topic of the channel that listed it, when the article was filed under another one.
    listed_under: Option<&'a str>,
    channels: Vec<String>,
    verdict: Verdict,
}

/// What people have taught the policy about one topic and its sources.
#[derive(Default)]
struct Evidence {
    exemplars: HashMap<String, Vec<String>>,
    covered: HashMap<String, BTreeMap<String, u32>>,
    authors: HashMap<String, (u32, u32)>,
    publications: HashMap<String, (u32, u32)>,
}

fn evidence(st: &State, cfg: &SelectionConfig) -> Evidence {
    let mut ev = Evidence::default();
    let mut term_counts: HashMap<String, BTreeMap<String, usize>> = HashMap::new();
    for (c, d) in st.human_outcomes() {
        let count = |m: &mut HashMap<String, (u32, u32)>, k: &Option<String>| {
            if let Some(k) = k.as_deref().filter(|k| !k.is_empty()) {
                let e = m.entry(k.to_string()).or_default();
                if d == Decision::Accept {
                    e.0 += 1
                } else {
                    e.1 += 1
                }
            }
        };
        count(&mut ev.authors, &c.author);
        count(&mut ev.publications, &c.publication);
        if d != Decision::Accept {
            continue;
        }
        let Some(topic) = st.topics.get(&c.topic) else { continue };
        let doc = Doc::of(&c.title, c.subtitle.as_deref().unwrap_or(""), &c.tags, "");
        for s in subtopics_of(topic, &doc) {
            *ev.covered.entry(c.topic.clone()).or_default().entry(s.to_string()).or_default() += 1;
        }
        let terms = term_counts.entry(c.topic.clone()).or_default();
        let mut words = tokenize(&c.title);
        words.extend(c.tags.iter().flat_map(|t| tokenize(t)));
        words.sort();
        words.dedup();
        for w in words.into_iter().filter(|w| w.chars().count() >= 3 && !STOPWORDS.contains(&w.as_str())) {
            *terms.entry(w).or_default() += 1;
        }
    }
    for (topic, counts) in term_counts {
        let mut v: Vec<(String, usize)> = counts.into_iter().collect();
        v.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        ev.exemplars.insert(topic, v.into_iter().take(cfg.exemplar_terms).map(|(w, _)| w).collect());
    }
    ev
}

/// Files each article under the topic it matches best. Every topic is measured on one corpus (all candidates plus this
/// batch), so the values compare; a tie, or no match at all, keeps the topic whose channel listed the article.
fn assign_topics(st: &State, fresh: &mut [Fresh], ev: &Evidence, cfg: &SelectionConfig, now: Ts) {
    let mut docs: Vec<Doc> = st.candidates.values().map(doc_of_candidate).collect();
    docs.extend(fresh.iter().map(|f| doc_of(f.item)));
    let docs: Vec<&Doc> = docs.iter().collect();
    let mut profiles: HashMap<&str, (Profile, Corpus)> = HashMap::new();
    for f in fresh.iter_mut().filter(|f| !f.others.is_empty()) {
        let doc = doc_of(f.item);
        let age = age_days(f.item, now);
        let mut match_of = |t: &Topic, id| {
            let (profile, corpus) = profiles.entry(id).or_insert_with(|| {
                let p = Profile::new(t, ev.exemplars.get(&t.id).map_or(&[][..], Vec::as_slice), cfg.exemplar_weight);
                let c = Corpus::build(&p, &docs, cfg.background_docs);
                (p, c)
            });
            let r = relevance(bm25(profile, &doc, corpus, cfg.bm25_k1, cfg.bm25_b), cfg.bm25_saturation);
            // R · F, the part of S that depends on the topic: a short half-life must not take an article only to reject it
            r * age.map_or(1.0, |a| freshness(Some(a), t.half_life_days, cfg.unknown_age_days))
        };
        let listed = f.topic;
        let mut best = if f.verdict == Verdict::Pass { match_of(listed, listed.id.as_str()) } else { 0.0 };
        for &t in &f.others {
            let m = match_of(t, t.id.as_str());
            if m > best {
                best = m;
                f.topic = t;
            }
        }
        if f.topic.id != listed.id {
            f.listed_under = Some(&listed.id);
            f.verdict = Verdict::Pass;
        }
    }
}

fn doc_of_candidate(c: &CandidateRow) -> Doc {
    Doc::of(&c.title, c.subtitle.as_deref().unwrap_or(""), &c.tags, c.snippet.as_deref().unwrap_or(""))
}

fn age_days(item: &PollItem, now: Ts) -> Option<f64> {
    item.published_at.as_deref().and_then(State::ts).map(|t| (now - t) as f64 / DAY as f64)
}

fn doc_of(item: &PollItem) -> Doc {
    Doc::of(&item.title, item.subtitle.as_deref().unwrap_or(""), &item.tags, item.snippet.as_deref().unwrap_or(""))
}

fn candidate_row(f: &Fresh, now: Ts, score: Option<Score>, band: Band, reason: String) -> CandidateRow {
    let i = f.item;
    CandidateRow {
        id: f.id.clone(),
        url: i.url.clone(),
        canonical_url: f.canonical.clone(),
        title: i.title.clone(),
        subtitle: i.subtitle.clone(),
        author: i.author.clone(),
        publication: i.publication.clone(),
        published_at: i.published_at.clone(),
        tags: i.tags.clone(),
        member_only: i.member_only,
        snippet: i.snippet.clone(),
        reading_time_min: i.reading_time_min,
        topic: f.topic.id.clone(),
        channels: f.channels.clone(),
        first_seen_at: format_ts(now),
        score,
        band,
        reason,
    }
}

pub fn select(st: &State, incoming: &[Incoming], novelty_index: &mut dyn Novelty, now: Ts) -> Selection {
    let cfg = &st.config.selection;
    let (hi, lo) = (st.tau_hi(), cfg.tau_lo);
    let mut out = Selection::default();
    let mut known = Known::from_state(st);

    // 1. deduplicate and apply the hard filters, keeping listing order
    let mut fresh: Vec<Fresh> = vec![];
    for inc in incoming {
        let Some(canonical) = canonical_url(&inc.item.url) else {
            *out.dropped.entry("not an http(s) url".into()).or_default() += 1;
            continue;
        };
        let id = candidate_id(&canonical);
        if let Some(f) = fresh.iter_mut().find(|f| f.id == id) {
            // the same article from a second channel in this cycle: one candidate, both channels
            if !f.channels.contains(&inc.channel) {
                f.channels.push(inc.channel.clone());
                *out.new_per_channel.entry(inc.channel.clone()).or_default() += 1;
            }
            continue;
        }
        let Some(topic) = st.topics.get(&inc.topic) else {
            *out.dropped.entry("unknown topic".into()).or_default() += 1;
            continue;
        };
        let verdict = hard_filter(&inc.item, &canonical, &id, topic, &known, now);
        if let Verdict::Drop(why) = verdict {
            *out.dropped.entry(why).or_default() += 1;
            continue;
        }
        let others = if cfg.best_topic { st.topics.topics.iter().filter(|t| t.id != topic.id && hard_filter(&inc.item, &canonical, &id, t, &known, now) == Verdict::Pass).collect() } else { vec![] };
        known.insert(&id, &inc.item.title);
        *out.new_per_channel.entry(inc.channel.clone()).or_default() += 1;
        fresh.push(Fresh { id, canonical, item: &inc.item, topic, others, listed_under: None, channels: vec![inc.channel.clone()], verdict });
    }

    // 2. what people decided so far, and the BM25 corpus (earlier candidates plus this batch; per topic without best_topic)
    let ev = evidence(st, cfg);
    assign_topics(st, &mut fresh, &ev, cfg, now);
    let mut profiles: HashMap<&str, (Profile, Corpus)> = HashMap::new();
    for f in &fresh {
        if profiles.contains_key(f.topic.id.as_str()) {
            continue;
        }
        let profile = Profile::new(f.topic, ev.exemplars.get(&f.topic.id).map_or(&[][..], Vec::as_slice), cfg.exemplar_weight);
        // with best_topic a topic's own articles are filed by its keywords, so a corpus of only those would make its core keyword a common word
        let mut docs: Vec<Doc> = st.candidates.values().filter(|c| cfg.best_topic || c.topic == f.topic.id).map(doc_of_candidate).collect();
        docs.extend(fresh.iter().filter(|g| cfg.best_topic || (g.topic.id == f.topic.id && g.verdict == Verdict::Pass)).map(|g| doc_of(g.item)));
        let corpus = Corpus::build(&profile, &docs.iter().collect::<Vec<_>>(), cfg.background_docs);
        profiles.insert(&f.topic.id, (profile, corpus));
    }

    // 3. score and band
    for f in &fresh {
        if let Verdict::Reject(why) = &f.verdict {
            let reason = format!("hard filter: {why}");
            out.decisions.push(DecisionRow { id: f.id.clone(), decision: Decision::Reject, by: By::Auto, reason: reason.clone(), score: None, digest_id: None, at: format_ts(now) });
            out.candidates.push(candidate_row(f, now, None, Band::Reject, reason));
            continue;
        }
        let (profile, corpus) = &profiles[f.topic.id.as_str()];
        let doc = doc_of(f.item);
        let r = relevance(bm25(profile, &doc, corpus, cfg.bm25_k1, cfg.bm25_b), cfg.bm25_saturation);
        let age = age_days(f.item, now);
        let fr = freshness(age, f.topic.half_life_days, cfg.unknown_age_days);
        let sim = novelty_index.max_similarity(&f.item.title, f.item.subtitle.as_deref().unwrap_or(""));
        let empty = BTreeMap::new();
        let bonus = gap_bonus(f.topic, &doc, ev.covered.get(&f.topic.id).unwrap_or(&empty), cfg.gap_bonus);
        let n = novelty(sim, cfg.novelty_neutral, bonus);
        let hist = |m: &HashMap<String, (u32, u32)>, k: &Option<String>| k.as_ref().map(|k| m.get(k).copied().unwrap_or((0, 0)));
        let p = source_prior(hist(&ev.authors, &f.item.author), hist(&ev.publications, &f.item.publication));
        let s = r * fr * n * p;
        // an unknown date may lower the rank, not reject: without the assumed age the article would reach review
        let undated_kept = age.is_none() && band(s, hi, lo) == Band::Reject && band(r * n * p, hi, lo) != Band::Reject;
        let b = if undated_kept { Band::Review } else { band(s, hi, lo) };
        let mut reason = format!(
            "S {s:.3} = R {r:.3} · F {fr:.3} · N {n:.3} · P {p:.3}: {}",
            match b {
                Band::Accept => format!("at or above τ_hi {hi:.2}, accepted"),
                Band::Reject => format!("at or below τ_lo {lo:.2}, rejected"),
                Band::Review if undated_kept => format!("at or below τ_lo {lo:.2} only by the age assumed for no date, review"),
                Band::Review => format!("between τ_lo {lo:.2} and τ_hi {hi:.2}, review"),
            }
        );
        if let Some(listed) = f.listed_under {
            reason.push_str(&format!("; best of {} topics (listed under {listed})", st.topics.topics.len()));
        }
        if sim.is_none() {
            reason.push_str(&format!("; novelty unavailable: N is the neutral {:.2}", cfg.novelty_neutral));
        }
        if bonus > 0.0 {
            reason.push_str(&format!("; subtopic gap bonus {bonus:.3}"));
        }
        let score = Score { r, f: fr, n, p, s };
        if b != Band::Review {
            let decision = if b == Band::Accept { Decision::Accept } else { Decision::Reject };
            out.decisions.push(DecisionRow { id: f.id.clone(), decision, by: By::Auto, reason: reason.clone(), score: Some(s), digest_id: None, at: format_ts(now) });
        }
        if b == Band::Accept {
            out.queue.push(QueueRow { id: f.id.clone(), url: f.item.url.clone(), topic: f.topic.id.clone(), priority: f.topic.weight * s, enqueued_at: format_ts(now), state: QueueState::Pending });
        }
        out.candidates.push(candidate_row(f, now, Some(score), b, reason));
    }
    out
}
