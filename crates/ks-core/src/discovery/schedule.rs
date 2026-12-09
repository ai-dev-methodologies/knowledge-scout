//! Channel scheduling: where to look, and when.
//!
//! Per channel c: `λ_c` (new items per hour, an EWMA over polls), `a_c` (the Beta posterior mean of its accept
//! rate), `n_c` (polls), `L_c` (items one poll can show) and `k_c` (pages one poll uses). One poll is worth
//!
//! ```text
//! V_c = w_t · a_c · min(λ_c·Δt_c, L_c) / k_c · u_c  +  β · sqrt(ln(N + 1) / (n_c + 1))
//! ```
//!
//! where `Δt_c` is the time since the last poll, so a list that has piled up new items is worth more, and `u_c` is
//! an urgency boost once `λ_c·Δt_c` nears `L_c` (articles about to scroll out of the list). The second term is a UCB
//! exploration bonus, so a new channel gets tried; `+1` keeps it finite for a channel never polled. The first term
//! is already value per page, so the plan ranks by `V_c` itself.
//!
//! The day's page budget B is split between discovery and collection: discovery gets
//! `s = clamp(1 − Q/Q*, min, max)`, so a long queue of accepted articles shifts pages to collecting them.
use super::canonical::canonical_url;
use super::clock::{day, format_ts, parse_ts, Ts, DAY, HOUR};
use super::config::SchedulerConfig;
use super::provider::PollItem;
use super::score::tokenize;
use super::store::{ChannelRow, ChannelStatus, Decision, Marker, Origin, QueueState, State};
use crate::normalize::norm_keyword;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet, HashSet};

/// `<topic>/<kind>/<arg>`.
pub fn channel_id(topic: &str, kind: &str, arg: &str) -> String {
    format!("{topic}/{kind}/{arg}")
}

/// What one poll of a channel returned.
#[derive(Debug, Clone)]
pub struct PollOutcome {
    pub items: u64,
    pub new_items: u64,
    pub pages_used: u32,
    pub marker: Option<Marker>,
    /// The poll ended normally; only then does the marker move.
    pub ok: bool,
}

fn hours_since(last: Option<&str>, now: Ts) -> Option<f64> {
    last.and_then(parse_ts).map(|t| (now - t) as f64 / HOUR as f64)
}

/// The channel row after one poll. The first poll has no previous one, so its rate is taken over
/// `initial_window_hours`; later polls update λ as an EWMA. The marker only moves after a poll that ended normally:
/// a list that stopped early may not have reached the old marker, and moving it would skip the articles in between.
pub fn after_poll(ch: &ChannelRow, o: &PollOutcome, now: Ts, cfg: &SchedulerConfig) -> ChannelRow {
    let a = cfg.ewma_alpha;
    let prev = hours_since(ch.last_polled_at.as_deref(), now);
    let rate = o.new_items as f64 / prev.unwrap_or(cfg.initial_window_hours).max(1.0 / 60.0);
    let first = ch.polls == 0 || prev.is_none();
    let mut next = ch.clone();
    next.lambda_per_hour = if first { rate } else { a * rate + (1.0 - a) * ch.lambda_per_hour };
    next.pages_per_poll = if first { f64::from(o.pages_used.max(1)) } else { (a * f64::from(o.pages_used) + (1.0 - a) * ch.pages_per_poll).max(1.0) };
    next.polls += 1;
    next.items_seen += o.items;
    next.new_items += o.new_items;
    next.last_polled_at = Some(format_ts(now));
    if o.ok && o.marker.is_some() {
        next.marker = o.marker.clone();
    }
    next
}

/// The parts of V_c.
#[derive(Debug, Clone, Serialize)]
pub struct Value {
    pub value: f64,
    pub exploit: f64,
    pub bonus: f64,
    pub acceptance: f64,
    pub expected_new: f64,
    pub urgent: bool,
}

/// The Beta posterior mean of the channel's accept rate.
pub fn acceptance(ch: &ChannelRow, cfg: &SchedulerConfig) -> f64 {
    (cfg.prior_alpha + ch.accepted as f64) / (cfg.prior_alpha + cfg.prior_beta + (ch.accepted + ch.rejected) as f64)
}

/// V_c of one channel; `total_polls` is N, `items_per_page` sets L_c.
pub fn value(ch: &ChannelRow, topic_weight: f64, total_polls: u64, now: Ts, cfg: &SchedulerConfig, items_per_page: u32) -> Value {
    let a = acceptance(ch, cfg);
    let k = ch.pages_per_poll.max(1.0);
    let l = f64::from(items_per_page) * k.ceil();
    let (expected_new, urgent) = match hours_since(ch.last_polled_at.as_deref(), now) {
        // never polled: assume a full list
        None => (l, false),
        Some(dt) => {
            let arrived = ch.lambda_per_hour * dt.max(0.0);
            (arrived.min(l), arrived >= cfg.urgency_ratio * l)
        }
    };
    let exploit = topic_weight * a * expected_new / k * if urgent { cfg.urgency_boost } else { 1.0 };
    let bonus = cfg.ucb_beta * (((total_polls + 1) as f64).ln() / (ch.polls + 1) as f64).sqrt();
    Value { value: exploit + bonus, exploit, bonus, acceptance: a, expected_new, urgent }
}

/// s = clamp(1 − Q/Q*, min, max).
pub fn discovery_share(queue: usize, queue_target: usize, min: f64, max: f64) -> f64 {
    (1.0 - queue as f64 / queue_target.max(1) as f64).clamp(min, max)
}

#[derive(Debug, Clone, Serialize)]
pub struct PlanBudget {
    pub pages_per_day: u32,
    pub queue_pending: usize,
    pub queue_target: usize,
    pub discovery_share: f64,
    pub discovery_pages: u32,
    pub used_today: u32,
    pub remaining: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct PlanEntry {
    pub channel: String,
    pub topic: String,
    pub kind: String,
    pub arg: String,
    pub status: ChannelStatus,
    #[serde(skip)]
    pub value: f64,
    #[serde(flatten)]
    pub parts: Value,
    /// Pages reserved for one poll: ⌈k_c⌉.
    pub pages: f64,
    pub chosen: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skipped: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Plan {
    pub budget: PlanBudget,
    pub entries: Vec<PlanEntry>,
}

/// Every channel that can be polled: the rows, plus seed channels without a row yet; retired ones left out.
pub fn live_channels(st: &State) -> Vec<ChannelRow> {
    let mut all: Vec<ChannelRow> = st.channels.values().cloned().collect();
    all.extend(missing_seed_channels(st));
    all.retain(|c| c.status != ChannelStatus::Retired);
    all
}

/// Pages polls spent on the UTC day of `now`.
pub fn pages_used_today(st: &State, now: Ts) -> u32 {
    let today = day(now);
    st.polls.iter().filter(|p| parse_ts(&p.at).is_some_and(|t| day(t) == today)).map(|p| p.pages_used).sum()
}

/// Choose channels by V_c, highest first, until the discovery pages left today are spent. `kinds` are the channel
/// kinds some provider serves.
pub fn plan(st: &State, now: Ts, kinds: &HashSet<String>) -> Plan {
    plan_available(st, now, kinds, &BTreeMap::new())
}

/// `plan`, where `unavailable` maps the kinds whose provider cannot poll now (no key, a cap, a pause) to why. Their
/// channels are skipped with that note and reserve no pages, so only channels that can be polled compete for the budget.
pub fn plan_available(st: &State, now: Ts, kinds: &HashSet<String>, unavailable: &BTreeMap<String, String>) -> Plan {
    let b = &st.config.budget;
    let pending = st.queue.values().filter(|q| q.state == QueueState::Pending).count();
    let share = discovery_share(pending, b.queue_target, b.discovery_share_min, b.discovery_share_max);
    let discovery_pages = (share * f64::from(b.pages_per_day)).floor() as u32;
    let used_today = pages_used_today(st, now);
    let remaining = discovery_pages.saturating_sub(used_today);

    let channels = live_channels(st);
    let total_polls: u64 = channels.iter().map(|c| c.polls).sum();
    let mut entries: Vec<PlanEntry> = channels
        .iter()
        .map(|c| {
            let per_page = st.config.provider_for(&c.kind).map_or(10, |(_, p)| p.items_per_page);
            let parts = value(c, st.weight(&c.topic), total_polls, now, &st.config.scheduler, per_page);
            PlanEntry {
                channel: c.id.clone(),
                topic: c.topic.clone(),
                kind: c.kind.clone(),
                arg: c.arg.clone(),
                status: c.status,
                value: parts.value,
                parts,
                pages: c.pages_per_poll.max(1.0).ceil(),
                chosen: false,
                skipped: None,
            }
        })
        .collect();
    entries.sort_by(|x, y| y.value.total_cmp(&x.value).then_with(|| x.channel.cmp(&y.channel)));
    let mut left = f64::from(remaining);
    for e in &mut entries {
        if !kinds.contains(&e.kind) {
            e.skipped = Some(format!("no provider serves {}", e.kind));
        } else if let Some(why) = unavailable.get(&e.kind) {
            e.skipped = Some(format!("skipped: {why}"));
        } else if e.pages > left {
            e.skipped = Some(format!("needs {} pages, {left} left today", e.pages));
        } else {
            e.chosen = true;
            left -= e.pages;
        }
    }
    Plan { budget: PlanBudget { pages_per_day: b.pages_per_day, queue_pending: pending, queue_target: b.queue_target, discovery_share: share, discovery_pages, used_today, remaining }, entries }
}

/// Keep the items above the marker (lists are newest first). An item that is the marker, or older than the marker's
/// date, ends the list. Returns the kept items and whether the marker was reached.
pub fn truncate_at_marker(mut items: Vec<PollItem>, marker: Option<&Marker>) -> (Vec<PollItem>, bool) {
    let Some(m) = marker else { return (items, false) };
    let m_url = canonical_url(&m.url);
    let m_at = m.published_at.as_deref().and_then(parse_ts);
    let stop = items.iter().position(|it| {
        let same = m_url.is_some() && canonical_url(&it.url) == m_url;
        let older = matches!((it.published_at.as_deref().and_then(parse_ts), m_at), (Some(a), Some(b)) if a < b);
        same || older
    });
    match stop {
        Some(i) => {
            items.truncate(i);
            (items, true)
        }
        None => (items, false),
    }
}

/// Seed channels of `topics.yaml` that have no row yet.
pub fn missing_seed_channels(st: &State) -> Vec<ChannelRow> {
    let mut out: Vec<ChannelRow> = vec![];
    for t in &st.topics.topics {
        for s in &t.channels {
            let id = channel_id(&t.id, &s.kind, &s.arg);
            if !st.channels.contains_key(&id) && !out.iter().any(|c| c.id == id) {
                out.push(ChannelRow {
                    id,
                    topic: t.id.clone(),
                    kind: s.kind.clone(),
                    arg: s.arg.clone(),
                    origin: Origin::Seed,
                    status: ChannelStatus::Active,
                    pages_per_poll: 1.0,
                    ..ChannelRow::default()
                });
            }
        }
    }
    out
}

/// The final outcome of every decided candidate: its decision, except that an accepted article the collector found to
/// be noise counts as a reject.
fn outcomes(st: &State) -> BTreeMap<&str, Decision> {
    st.final_decisions()
        .into_iter()
        .map(|(id, d)| {
            let noise = st.queue.get(id).is_some_and(|q| q.state == QueueState::Noise);
            (id, if noise { Decision::Reject } else { d.decision })
        })
        .collect()
}

/// Channels whose accepted / rejected counts differ from the decisions and fetch events. Counted afresh each time,
/// so a person overriding an auto decision moves the count instead of adding to it.
pub fn recount(st: &State) -> Vec<ChannelRow> {
    let fin = outcomes(st);
    let mut counts: BTreeMap<&str, (u64, u64)> = BTreeMap::new();
    for c in st.candidates.values() {
        let Some(d) = fin.get(c.id.as_str()) else { continue };
        for ch in &c.channels {
            let e = counts.entry(ch).or_default();
            if *d == Decision::Accept {
                e.0 += 1
            } else {
                e.1 += 1
            }
        }
    }
    st.channels
        .values()
        .filter_map(|ch| {
            let (a, r) = counts.get(ch.id.as_str()).copied().unwrap_or((0, 0));
            ((ch.accepted, ch.rejected) != (a, r)).then(|| ChannelRow { accepted: a, rejected: r, ..ch.clone() })
        })
        .collect()
}

/// New `exploring` channels for tags common among a topic's accepted articles: a tag in at least `m` of them that is
/// not yet a channel of the topic (nor an exclude keyword), up to `expand_max_per_topic` auto channels per topic.
/// Nothing when no provider serves `expand_kind`.
pub fn expansions(st: &State, kind_supported: bool) -> Vec<ChannelRow> {
    let cfg = &st.config.scheduler;
    if !kind_supported {
        return vec![];
    }
    let fin = outcomes(st);
    let mut out = vec![];
    for t in &st.topics.topics {
        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        for c in st.candidates.values().filter(|c| c.topic == t.id && fin.get(c.id.as_str()) == Some(&Decision::Accept)) {
            let tags: BTreeSet<String> = c.tags.iter().map(|x| norm_keyword(x)).filter(|x| !x.is_empty()).collect();
            for tag in tags {
                *counts.entry(tag).or_default() += 1;
            }
        }
        let mut existing: HashSet<String> = st.channels.values().filter(|c| c.topic == t.id && c.kind == cfg.expand_kind).map(|c| norm_keyword(&c.arg)).collect();
        existing.extend(t.channels.iter().filter(|s| s.kind == cfg.expand_kind).map(|s| norm_keyword(&s.arg)));
        let excluded: HashSet<String> = t.keywords.exclude.iter().map(|k| norm_keyword(k)).collect();
        let autos = st.channels.values().filter(|c| c.topic == t.id && c.origin == Origin::Auto && c.status != ChannelStatus::Retired).count();
        let mut picks: Vec<(String, usize)> = counts.into_iter().filter(|(tag, n)| *n >= cfg.expand_min_cooccur && !existing.contains(tag) && !excluded.contains(tag)).collect();
        picks.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        for (tag, _) in picks.into_iter().take(cfg.expand_max_per_topic.saturating_sub(autos)) {
            out.push(ChannelRow {
                id: channel_id(&t.id, &cfg.expand_kind, &tag),
                topic: t.id.clone(),
                kind: cfg.expand_kind.clone(),
                arg: tag,
                origin: Origin::Auto,
                status: ChannelStatus::Exploring,
                pages_per_poll: 1.0,
                ..ChannelRow::default()
            });
        }
    }
    out
}

/// Exploring channels that reached `retire_min_polls` with an accept rate at or above the floor become active.
pub fn promotions(st: &State) -> Vec<ChannelRow> {
    let cfg = &st.config.scheduler;
    st.channels
        .values()
        .filter(|c| c.status == ChannelStatus::Exploring && c.polls >= cfg.retire_min_polls && acceptance(c, cfg) >= cfg.retire_floor)
        .map(|c| ChannelRow { status: ChannelStatus::Active, ..c.clone() })
        .collect()
}

#[derive(Debug, Clone, Serialize)]
pub struct Proposal {
    pub channel: String,
    pub polls: u64,
    pub acceptance: f64,
}

/// Channels polled at least `retire_min_polls` times (since a person last kept them) whose accept rate is below
/// `retire_floor`. Only a proposal: a person answers it in the digest; nothing is retired here.
pub fn retirement_proposals(st: &State) -> Vec<Proposal> {
    let cfg = &st.config.scheduler;
    st.channels
        .values()
        .filter(|c| c.status != ChannelStatus::Retired && c.polls >= c.retire_reviewed_at_polls.unwrap_or(0) + cfg.retire_min_polls)
        .map(|c| Proposal { channel: c.id.clone(), polls: c.polls, acceptance: acceptance(c, cfg) })
        .filter(|p| p.acceptance < cfg.retire_floor)
        .collect()
}

#[derive(Debug, Clone, Serialize)]
pub struct Signal {
    pub tag: String,
    pub count: usize,
}

/// Tags seen on at least `new_topic_min_count` recent candidates that no topic keyword and no channel covers: a
/// subject the topics may be missing. A signal for a person, never a change.
pub fn new_topic_signals(st: &State, now: Ts) -> Vec<Signal> {
    let cfg = &st.config.scheduler;
    let since = now - (cfg.new_topic_window_days * DAY as f64) as Ts;
    let mut phrases: Vec<Vec<String>> = vec![];
    for t in &st.topics.topics {
        let k = &t.keywords;
        let words = k.core.iter().chain(&k.adjacent).chain(&k.exclude).chain(t.subtopics.iter().flat_map(|s| &s.keywords)).chain(t.channels.iter().map(|c| &c.arg));
        phrases.extend(words.map(|w| tokenize(w)).filter(|p| !p.is_empty()));
    }
    phrases.extend(st.channels.values().map(|c| tokenize(&c.arg)).filter(|p| !p.is_empty()));
    let covered = |tag: &[String]| phrases.iter().any(|p| p.len() <= tag.len() && tag.windows(p.len()).any(|w| w == p.as_slice()));
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for c in st.candidates.values().filter(|c| parse_ts(&c.first_seen_at).is_some_and(|t| t >= since)) {
        let tags: BTreeSet<String> = c.tags.iter().map(|x| norm_keyword(x)).filter(|x| !x.is_empty()).collect();
        for tag in tags {
            *counts.entry(tag).or_default() += 1;
        }
    }
    let mut out: Vec<Signal> = counts.into_iter().filter(|(tag, n)| *n >= cfg.new_topic_min_count && !covered(&tokenize(tag))).map(|(tag, count)| Signal { tag, count }).collect();
    out.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.tag.cmp(&b.tag)));
    out
}
