//! The numbers `ks discover stats` reports: what discovery costs and what it yields.
use super::calibrate;
use super::store::{Band, Decision, QueueState, State};
use serde_json::{json, Value};
use std::collections::BTreeMap;

fn ratio(a: f64, b: f64) -> Value {
    if b > 0.0 {
        json!(a / b)
    } else {
        Value::Null
    }
}

/// - `yield_per_100_pages`: accepted candidates (final decision, noise excluded) per 100 discovery page loads;
/// - `review_share`: scored candidates that went to the review band;
/// - `precision`: the calibration report (auto-accept precision on audit samples, agreement, τ);
/// - `cost_per_poll`: mean pages per poll, overall and per provider.
pub fn stats(st: &State) -> Value {
    let pages: u64 = st.polls.iter().map(|p| u64::from(p.pages_used)).sum();
    let fin = st.final_decisions();
    let accepted = st
        .candidates
        .values()
        .filter(|c| fin.get(c.id.as_str()).is_some_and(|d| d.decision == Decision::Accept))
        .filter(|c| st.queue.get(&c.id).is_none_or(|q| q.state != QueueState::Noise))
        .count();
    let scored: Vec<_> = st.candidates.values().filter(|c| c.score.is_some()).collect();
    let review = scored.iter().filter(|c| c.band == Band::Review).count();
    let mut bands: BTreeMap<&str, usize> = BTreeMap::new();
    for c in st.candidates.values() {
        *bands.entry(match c.band {
            Band::Accept => "accept",
            Band::Reject => "reject",
            Band::Review => "review",
        })
        .or_default() += 1;
    }
    let mut queue: BTreeMap<String, usize> = BTreeMap::new();
    for q in st.queue.values() {
        *queue.entry(serde_json::to_value(q.state).ok().and_then(|v| v.as_str().map(String::from)).unwrap_or_default()).or_default() += 1;
    }
    let mut per_provider: BTreeMap<&str, (u64, u64)> = BTreeMap::new();
    for p in &st.polls {
        let e = per_provider.entry(&p.provider).or_default();
        e.0 += 1;
        e.1 += u64::from(p.pages_used);
    }
    let undecided_review = st.candidates.values().filter(|c| c.band == Band::Review && !fin.contains_key(c.id.as_str())).count();
    json!({
        "candidates": st.candidates.len(),
        "bands": bands,
        "accepted": accepted,
        "undecided_review": undecided_review,
        "discovery_pages": pages,
        "polls": st.polls.len(),
        "yield_per_100_pages": ratio(100.0 * accepted as f64, pages as f64),
        "review_share": ratio(review as f64, scored.len() as f64),
        "precision": calibrate::report(st),
        "cost_per_poll": {
            "pages": ratio(pages as f64, st.polls.len() as f64),
            "by_provider": per_provider.into_iter().map(|(k, (n, pg))| (k.to_string(), json!({"polls": n, "pages": pg, "pages_per_poll": ratio(pg as f64, n as f64)}))).collect::<BTreeMap<_, _>>(),
        },
        "queue": queue,
        "channels": st.channels.len(),
        "tau_hi_changes": st.calibration.len(),
    })
}
