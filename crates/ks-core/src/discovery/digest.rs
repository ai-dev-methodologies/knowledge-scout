//! The review digest: a short numbered list a person answers in one line ("1,3 accept; rest reject").
//!
//! A digest shows, in order: the review band (at most `review_cap_per_day` different items per UTC day, highest S
//! first; the rest wait for a later day and never get an automatic decision), audit samples (a few auto decisions
//! per day, to measure the policy) and retirement proposals. Each digest is kept in `digests.jsonl`, so a reply's
//! numbers map back to ids even after the state has moved on.
use super::clock::{day, format_ts, parse_ts, Ts};
use super::schedule::retirement_proposals;
use super::store::{By, CandidateRow, ChannelRow, ChannelStatus, Decision, DecisionRow, DigestRow, QueueRow, QueueState, State};
use crate::{Error, Result};
use sha2::{Digest as _, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashSet};

pub use super::store::{DigestItem, ItemKind};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    Accept,
    Reject,
    /// Agree with the proposal: the auto decision of an audit item, or a retirement.
    Ok,
}

/// The rows a reply or a single decision appends.
#[derive(Debug, Clone, Default)]
pub struct Applied {
    pub decisions: Vec<DecisionRow>,
    pub queue: Vec<QueueRow>,
    pub channels: Vec<ChannelRow>,
}

fn s_of(c: &CandidateRow) -> f64 {
    c.score.map_or(0.0, |s| s.s)
}

fn by_score_desc(a: &&CandidateRow, b: &&CandidateRow) -> std::cmp::Ordering {
    s_of(b).total_cmp(&s_of(a)).then_with(|| a.id.cmp(&b.id))
}

/// Ids of the items of `kind` in the digests created on `today` (or on any day when `today` is `None`).
fn shown(st: &State, kind: ItemKind, today: Option<&str>) -> Vec<String> {
    let mut seen = BTreeSet::new();
    st.digests
        .iter()
        .filter(|d| today.is_none_or(|t| parse_ts(&d.created_at).is_some_and(|c| day(c) == t)))
        .flat_map(|d| &d.items)
        .filter(|i| i.kind == kind && seen.insert(i.id.clone()))
        .map(|i| i.id.clone())
        .collect()
}

/// Today's digest: the review band (capped per day), audit samples and retirement proposals.
pub fn build(st: &State, now: Ts) -> DigestRow {
    let cfg = &st.config.selection;
    let today = day(now);
    let fin = st.final_decisions();
    let person = |id: &str| fin.get(id).is_some_and(|d| d.by != By::Auto);

    // review: today's shown-and-unanswered items, then new ones while today's cap lasts
    let shown_today = shown(st, ItemKind::Review, Some(&today));
    let undecided: Vec<&CandidateRow> = st.candidates.values().filter(|c| c.band == super::store::Band::Review && !fin.contains_key(c.id.as_str())).collect();
    let room = cfg.review_cap_per_day.saturating_sub(shown_today.len());
    let mut fresh: Vec<&CandidateRow> = undecided.iter().copied().filter(|c| !shown_today.contains(&c.id)).collect();
    fresh.sort_by(by_score_desc);
    let mut review: Vec<&CandidateRow> = undecided.iter().copied().filter(|c| shown_today.contains(&c.id)).collect();
    review.extend(fresh.into_iter().take(room));
    review.sort_by(by_score_desc);

    // audit: auto decisions of scored candidates nobody has answered; never shown before, except today's
    let audited_today = shown(st, ItemKind::Audit, Some(&today));
    let audited_ever: HashSet<String> = shown(st, ItemKind::Audit, None).into_iter().collect();
    let room = cfg.audit_per_day.saturating_sub(audited_today.len());
    let mut accepts: Vec<(&CandidateRow, String)> = vec![];
    let mut rejects: Vec<(&CandidateRow, String)> = vec![];
    for c in st.candidates.values().filter(|c| c.score.is_some() && !person(&c.id) && !audited_ever.contains(&c.id)) {
        let Some(d) = fin.get(c.id.as_str()) else { continue };
        // a stable pseudo-random order: the same state samples the same items, a new day samples afresh
        let key = hex::encode(Sha256::digest(format!("{today}\n{}", c.id)));
        if d.decision == Decision::Accept {
            accepts.push((c, key))
        } else {
            rejects.push((c, key))
        }
    }
    accepts.sort_by(|a, b| a.1.cmp(&b.1));
    rejects.sort_by(|a, b| a.1.cmp(&b.1));
    let want_accepts = room.div_ceil(2).min(accepts.len());
    let want_rejects = (room - want_accepts).min(rejects.len());
    let want_accepts = (room - want_rejects).min(accepts.len());
    // today's earlier samples keep their place, so a rebuilt digest keeps its numbers and its id
    let mut audit: Vec<&CandidateRow> = audited_today.iter().filter(|id| !person(id)).filter_map(|id| st.candidates.get(id)).collect();
    audit.extend(accepts.iter().take(want_accepts).map(|x| x.0));
    audit.extend(rejects.iter().take(want_rejects).map(|x| x.0));

    let mut items: Vec<DigestItem> = vec![];
    let mut push = |kind, id: &str, title: String, auto, score| items.push(DigestItem { n: items.len() + 1, kind, id: id.to_string(), title, auto, score });
    for c in review {
        push(ItemKind::Review, &c.id, c.title.clone(), None, c.score.map(|s| s.s));
    }
    for c in audit {
        push(ItemKind::Audit, &c.id, c.title.clone(), fin.get(c.id.as_str()).map(|d| d.decision), c.score.map(|s| s.s));
    }
    for p in retirement_proposals(st) {
        push(ItemKind::Retire, &p.channel, format!("retire channel {}? accept rate {:.3} after {} polls", p.channel, p.acceptance, p.polls), None, None);
    }
    let key: String = items.iter().map(|i| format!("{:?}:{}\n", i.kind, i.id)).collect();
    let digest_id = format!("d-{}-{}", today.replace('-', ""), &hex::encode(Sha256::digest(key))[..8]);
    DigestRow { digest_id, created_at: format_ts(now), items }
}

fn answer_of(word: &str) -> Option<Answer> {
    match word.to_lowercase().as_str() {
        "accept" | "a" | "yes" | "y" | "채택" => Some(Answer::Accept),
        "reject" | "r" | "no" | "n" | "제외" => Some(Answer::Reject),
        "ok" => Some(Answer::Ok),
        _ => None,
    }
}

/// Parse a reply into one answer per item number, in number order.
///
/// Clauses are separated by `;` or new lines; each is `<items> <answer>`. Items: numbers and ranges (`1,3`, `2-4`),
/// `all` (전부, 모두) or `rest` (나머지: every item no other clause names). Answers: `accept` (채택), `reject` (제외)
/// or `ok`. An item answered twice, a number outside the digest or an unknown word is an error, and nothing is
/// recorded.
pub fn parse_reply(reply: &str, items: usize) -> Result<Vec<(usize, Answer)>> {
    let mut out: BTreeMap<usize, Answer> = BTreeMap::new();
    let mut rest: Option<Answer> = None;
    let add = |n: usize, a: Answer, out: &mut BTreeMap<usize, Answer>| -> Result<()> {
        if n == 0 || n > items {
            return Err(Error::msg(format!("item {n} is not in the digest (1-{items})")));
        }
        if out.insert(n, a).is_some() {
            return Err(Error::msg(format!("item {n} is answered twice")));
        }
        Ok(())
    };
    for clause in reply.split([';', '\n']).map(str::trim).filter(|c| !c.is_empty()) {
        let (sel, word) = clause.rsplit_once(char::is_whitespace).ok_or_else(|| Error::msg(format!("{clause:?}: expected <items> <accept|reject|ok>")))?;
        let answer = answer_of(word).ok_or_else(|| Error::msg(format!("{clause:?}: unknown answer {word:?} (accept, reject or ok)")))?;
        match sel.trim().to_lowercase().as_str() {
            "all" | "전부" | "모두" => {
                for n in 1..=items {
                    add(n, answer, &mut out)?;
                }
            }
            "rest" | "나머지" | "others" => {
                if rest.replace(answer).is_some() {
                    return Err(Error::msg("rest is answered twice"));
                }
            }
            list => {
                for part in list.split([',', ' ']).map(str::trim).filter(|p| !p.is_empty()) {
                    let num = |s: &str| s.trim().parse::<usize>().map_err(|_| Error::msg(format!("{clause:?}: {s:?} is not an item number")));
                    match part.split_once('-') {
                        Some((a, b)) => {
                            let (a, b) = (num(a)?, num(b)?);
                            if a > b {
                                return Err(Error::msg(format!("{clause:?}: range {a}-{b} runs backwards")));
                            }
                            for n in a..=b {
                                add(n, answer, &mut out)?;
                            }
                        }
                        None => add(num(part)?, answer, &mut out)?,
                    }
                }
            }
        }
    }
    if let Some(a) = rest {
        for n in 1..=items {
            out.entry(n).or_insert(a);
        }
    }
    if out.is_empty() {
        return Err(Error::msg("the reply answers no item"));
    }
    Ok(out.into_iter().collect())
}

/// The queue row a person's decision implies: an accept queues an article that is not queued (or was taken off),
/// a reject takes a pending article off the queue.
pub(crate) fn queue_effect(st: &State, c: &CandidateRow, decision: Decision, now: Ts) -> Option<QueueRow> {
    let q = st.queue.get(&c.id);
    match decision {
        Decision::Accept if q.is_none_or(|q| q.state == QueueState::Skipped) => {
            Some(QueueRow { id: c.id.clone(), url: c.url.clone(), topic: c.topic.clone(), priority: st.weight(&c.topic) * s_of(c), enqueued_at: format_ts(now), state: QueueState::Pending })
        }
        Decision::Reject => q.filter(|q| q.state == QueueState::Pending).map(|q| QueueRow { state: QueueState::Skipped, ..q.clone() }),
        Decision::Accept => None,
    }
}

impl Applied {
    /// A person's decision on `c`, and the queue row it implies.
    #[allow(clippy::too_many_arguments)]
    fn record(&mut self, st: &State, c: &CandidateRow, decision: Decision, by: By, reason: String, digest_id: Option<&str>, now: Ts) {
        self.decisions.push(DecisionRow { id: c.id.clone(), decision, by, reason, score: c.score.map(|s| s.s), digest_id: digest_id.map(String::from), at: format_ts(now) });
        if let Some(q) = queue_effect(st, c, decision, now) {
            self.queue.push(q);
        }
    }
}

/// The rows a reply to `digest` appends. Every answer is checked before anything is returned.
pub fn apply(st: &State, digest: &DigestRow, answers: &[(usize, Answer)], now: Ts) -> Result<Applied> {
    let mut out = Applied::default();
    for &(n, answer) in answers {
        let item = digest.items.iter().find(|i| i.n == n).ok_or_else(|| Error::msg(format!("item {n} is not in digest {}", digest.digest_id)))?;
        let reason = format!("digest {} item {n}", digest.digest_id);
        match item.kind {
            ItemKind::Review | ItemKind::Audit => {
                let c = st.candidates.get(&item.id).ok_or_else(|| Error::msg(format!("item {n}: no candidate {}", item.id)))?;
                let (decision, by) = match (item.kind, answer) {
                    (ItemKind::Review, Answer::Ok) => return Err(Error::msg(format!("item {n} is a review item with no proposal to say ok to: answer accept or reject"))),
                    (ItemKind::Audit, Answer::Ok) => (item.auto.ok_or_else(|| Error::msg(format!("item {n}: no auto decision to agree with")))?, By::Audit),
                    (kind, a) => (if a == Answer::Accept { Decision::Accept } else { Decision::Reject }, if kind == ItemKind::Audit { By::Audit } else { By::Human }),
                };
                out.record(st, c, decision, by, reason, Some(&digest.digest_id), now);
            }
            ItemKind::Retire => {
                let ch = st.channels.get(&item.id).ok_or_else(|| Error::msg(format!("item {n}: no channel {}", item.id)))?;
                out.channels.push(match answer {
                    Answer::Ok | Answer::Accept => ChannelRow { status: ChannelStatus::Retired, ..ch.clone() },
                    Answer::Reject => ChannelRow { retire_reviewed_at_polls: Some(ch.polls), ..ch.clone() },
                });
            }
        }
    }
    Ok(out)
}

/// `ks discover decide --id X --accept|--reject`: a person's decision outside a digest.
pub fn decide_one(st: &State, id: &str, decision: Decision, reason: &str, now: Ts) -> Result<Applied> {
    let c = st.candidates.get(id).ok_or_else(|| Error::msg(format!("no candidate with id {id}")))?;
    let mut out = Applied::default();
    let reason = if reason.trim().is_empty() { "decided by id".to_string() } else { reason.to_string() };
    out.record(st, c, decision, By::Human, reason, None, now);
    Ok(out)
}
