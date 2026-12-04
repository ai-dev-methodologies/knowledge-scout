//! Search-quality evaluation: golden queries with graded relevance, the metrics, a report, and the comparison of a report
//! with a committed baseline.
//!
//! The golden file is the query file `ks search --queries` reads (`[{qid, query, terms?}]`), extended with the labels:
//!   `expect`   card ids the query is answered by (grade 2, "directly answers"); at least one
//!   `partial`  card ids that help without answering it (grade 1, "partially useful"); optional
//!   `type`     a free label (title, concept, korean, ...) the report groups by; optional
//! Other fields (`kind`, `top`, `evidence`) are the pool's own and are ignored here.
//!
//! Metrics, as in the search lab's harness so the numbers mean the same there and here: recall@k = labeled cards in the
//! top k over all labeled cards (any grade); MRR = 1 / rank of the first labeled card (0 when none is retrieved); nDCG@10
//! with gain = grade and a log2(rank + 1) discount, normalized by the ideal ranking of the labeled cards. A card that
//! appears twice in a ranking counts at its first position. A retrieved card without a label is not relevant (grade 0).
use crate::collect::{parse_queries, Query};
use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};
use std::fmt::Write;

pub const SCHEMA: &str = "ks-eval";
pub const VERSION: u32 = 1;
/// The nDCG cutoff; recall@k takes its k from the caller.
pub const NDCG_K: usize = 10;
/// How deep a run retrieves at least: MRR is read over this many results (or k, when larger).
pub const MIN_DEPTH: usize = 40;
pub const DIRECT: u8 = 2;
pub const PARTIAL: u8 = 1;

/// Metric values are written with six decimals so a report is the same text on every machine.
fn r6(x: f64) -> f64 {
    (x * 1e6).round() / 1e6
}

// ---- golden file ----

#[derive(Debug, Clone)]
pub struct GoldenQuery {
    pub query: Query,
    pub qtype: Option<String>,
    /// card id -> grade (`DIRECT` or `PARTIAL`); never empty
    pub relevant: BTreeMap<String, u8>,
}

#[derive(Debug, Clone)]
pub struct Golden {
    pub queries: Vec<GoldenQuery>,
    /// sha256 of the file text: a baseline is only comparable with the golden file it was made from
    pub sha256: String,
}

fn id_list(q: &Value, qid: &str, field: &str, required: bool) -> Result<Vec<String>> {
    let bad = || Error::msg(format!("query {qid}: {field} must be {}an array of card ids (non-empty strings)", if required { "a non-empty array, " } else { "" }));
    match q.get(field) {
        None if !required => Ok(vec![]),
        Some(Value::Array(a)) if !(required && a.is_empty()) && a.iter().all(|x| x.as_str().is_some_and(|s| !s.is_empty())) => Ok(a.iter().map(|x| x.as_str().unwrap().to_string()).collect()),
        _ => Err(bad()),
    }
}

pub fn parse_golden(text: &str) -> Result<Golden> {
    let doc: Value = serde_json::from_str(text).map_err(|e| Error::msg(format!("golden file: not JSON ({e})")))?;
    let queries = parse_queries(&doc)?;
    if queries.is_empty() {
        return Err(Error::msg("golden file: no queries"));
    }
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(queries.len());
    for (query, raw) in queries.into_iter().zip(doc.as_array().expect("parse_queries accepted an array")) {
        let qid = query.qid.clone();
        if !seen.insert(qid.clone()) {
            return Err(Error::msg(format!("query {qid}: duplicate qid")));
        }
        let qtype = match raw.get("type") {
            None => None,
            Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
            Some(_) => return Err(Error::msg(format!("query {qid}: type must be a non-empty string"))),
        };
        let mut relevant = BTreeMap::new();
        for (field, grade, required) in [("expect", DIRECT, true), ("partial", PARTIAL, false)] {
            for id in id_list(raw, &qid, field, required)? {
                if relevant.insert(id.clone(), grade).is_some() {
                    return Err(Error::msg(format!("query {qid}: card {id} is labeled twice (expect and partial are disjoint, and each id appears once)")));
                }
            }
        }
        out.push(GoldenQuery { query, qtype, relevant });
    }
    Ok(Golden { queries: out, sha256: hex::encode(Sha256::digest(text.as_bytes())) })
}

// ---- metrics ----

/// `ranked` with each id kept at its first position only.
fn dedupe(ranked: &[String]) -> Vec<&str> {
    let mut seen = HashSet::new();
    ranked.iter().map(String::as_str).filter(|id| seen.insert(*id)).collect()
}

/// Labeled cards in the top `k` over all labeled cards. 0 when nothing is labeled.
pub fn recall_at_k(ranked: &[String], rel: &BTreeMap<String, u8>, k: usize) -> f64 {
    if rel.is_empty() {
        return 0.0;
    }
    let found = dedupe(ranked).into_iter().take(k).filter(|id| rel.contains_key(*id)).count();
    found as f64 / rel.len() as f64
}

/// 1-based rank of the first labeled card, over the deduplicated ranking.
pub fn first_relevant_rank(ranked: &[String], rel: &BTreeMap<String, u8>) -> Option<usize> {
    dedupe(ranked).iter().position(|id| rel.contains_key(*id)).map(|i| i + 1)
}

pub fn reciprocal_rank(ranked: &[String], rel: &BTreeMap<String, u8>) -> f64 {
    first_relevant_rank(ranked, rel).map_or(0.0, |r| 1.0 / r as f64)
}

/// nDCG with gain = grade. 0 when nothing is labeled (there is no ideal ranking to divide by).
pub fn ndcg_at_k(ranked: &[String], rel: &BTreeMap<String, u8>, k: usize) -> f64 {
    let discount = |i: usize| ((i + 2) as f64).log2();
    let dcg: f64 = dedupe(ranked).into_iter().take(k).enumerate().map(|(i, id)| f64::from(rel.get(id).copied().unwrap_or(0)) / discount(i)).sum();
    let mut gains: Vec<u8> = rel.values().copied().collect();
    gains.sort_unstable_by(|a, b| b.cmp(a));
    let ideal: f64 = gains.into_iter().take(k).enumerate().map(|(i, g)| f64::from(g) / discount(i)).sum();
    if ideal == 0.0 {
        0.0
    } else {
        dcg / ideal
    }
}

/// Nearest-rank percentile (p in 0..=100) of `values`; 0 for no values.
pub fn percentile(values: &[f64], p: f64) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let mut v = values.to_vec();
    v.sort_by(f64::total_cmp);
    let rank = ((p / 100.0) * v.len() as f64).ceil().max(1.0) as usize;
    v[rank.min(v.len()) - 1]
}

fn recall_name(k: usize) -> String {
    format!("recall@{k}")
}
fn ndcg_name() -> String {
    format!("ndcg@{NDCG_K}")
}

// ---- report ----

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GoldenInfo {
    pub sha256: String,
    pub queries: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Latency {
    pub p50: f64,
    pub p95: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueryScore {
    pub qid: String,
    #[serde(rename = "type", default, skip_serializing_if = "Option::is_none")]
    pub qtype: Option<String>,
    pub relevant: usize,
    pub metrics: BTreeMap<String, f64>,
    pub first_relevant_rank: Option<usize>,
    /// labeled card id -> its 1-based rank in the retrieved list, null when it was not retrieved
    pub ranks: BTreeMap<String, Option<usize>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TypeScore {
    pub queries: usize,
    #[serde(rename = "macro")]
    pub macro_avg: BTreeMap<String, f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Report {
    pub schema: String,
    pub version: u32,
    pub engine: String,
    pub golden: GoldenInfo,
    pub k: usize,
    pub depth: usize,
    #[serde(rename = "macro")]
    pub macro_avg: BTreeMap<String, f64>,
    pub by_type: BTreeMap<String, TypeScore>,
    /// wall time of one search call per query; informational, never compared with a baseline
    pub latency_ms: Latency,
    pub queries: Vec<QueryScore>,
    /// what the engine ran with (the fusion index and its embedding switch)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<Value>,
}

/// One query's ranking (card ids, best first) and how long the search took.
#[derive(Debug, Clone)]
pub struct RunQuery {
    pub qid: String,
    pub ranked: Vec<String>,
    pub ms: f64,
}

fn macro_of<'a>(scores: impl Iterator<Item = &'a QueryScore> + Clone, names: &[String]) -> BTreeMap<String, f64> {
    let n = scores.clone().count().max(1) as f64;
    names.iter().map(|m| (m.clone(), r6(scores.clone().map(|s| s.metrics[m]).sum::<f64>() / n))).collect()
}

/// Score `runs` (one per golden query, in order) against `golden`. `depth` is how many results each run retrieved at most.
pub fn build_report(engine: &str, golden: &Golden, k: usize, depth: usize, runs: &[RunQuery]) -> Result<Report> {
    if k == 0 {
        return Err(Error::msg("k must be at least 1"));
    }
    if runs.len() != golden.queries.len() || runs.iter().zip(&golden.queries).any(|(r, g)| r.qid != g.query.qid) {
        return Err(Error::msg("the run does not match the golden file: one ranking per query, in the golden file's order"));
    }
    let names = [recall_name(k), "mrr".to_string(), ndcg_name()];
    let mut queries = Vec::with_capacity(runs.len());
    for (run, g) in runs.iter().zip(&golden.queries) {
        let ranked = &run.ranked[..run.ranked.len().min(depth)];
        let rel = &g.relevant;
        let deduped = dedupe(ranked);
        let metrics =
            BTreeMap::from([(names[0].clone(), r6(recall_at_k(ranked, rel, k))), (names[1].clone(), r6(reciprocal_rank(ranked, rel))), (names[2].clone(), r6(ndcg_at_k(ranked, rel, NDCG_K)))]);
        let ranks = rel.keys().map(|id| (id.clone(), deduped.iter().position(|x| x == id).map(|i| i + 1))).collect();
        queries.push(QueryScore { qid: run.qid.clone(), qtype: g.qtype.clone(), relevant: rel.len(), metrics, first_relevant_rank: first_relevant_rank(ranked, rel), ranks });
    }
    let mut groups: BTreeMap<&str, Vec<&QueryScore>> = BTreeMap::new();
    for q in &queries {
        if let Some(t) = &q.qtype {
            groups.entry(t).or_default().push(q);
        }
    }
    let by_type = groups.into_iter().map(|(t, qs)| (t.to_string(), TypeScore { queries: qs.len(), macro_avg: macro_of(qs.iter().copied(), &names) })).collect();
    let ms: Vec<f64> = runs.iter().map(|r| r.ms).collect();
    let r3 = |x: f64| (x * 1e3).round() / 1e3;
    Ok(Report {
        schema: SCHEMA.into(),
        version: VERSION,
        engine: engine.into(),
        golden: GoldenInfo { sha256: golden.sha256.clone(), queries: golden.queries.len() },
        k,
        depth,
        macro_avg: macro_of(queries.iter(), &names),
        by_type,
        latency_ms: Latency { p50: r3(percentile(&ms, 50.0)), p95: r3(percentile(&ms, 95.0)) },
        queries,
        detail: None,
    })
}

// ---- baseline comparison ----

#[derive(Debug, Clone, PartialEq)]
pub struct MetricChange {
    pub metric: String,
    pub baseline: f64,
    pub current: f64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RankMove {
    pub id: String,
    pub baseline: Option<usize>,
    pub current: Option<usize>,
}

/// A query that scores lower than in the baseline: the metrics that fell and the labeled cards that moved down.
#[derive(Debug, Clone)]
pub struct QueryDiff {
    pub qid: String,
    pub changes: Vec<MetricChange>,
    pub rank_moves: Vec<RankMove>,
}

#[derive(Debug, Clone)]
pub struct Comparison {
    pub tolerance: f64,
    /// every macro metric, baseline against now
    pub macro_changes: Vec<MetricChange>,
    /// the macro metrics that fell by more than the tolerance
    pub regressions: Vec<MetricChange>,
    /// every query that scores lower than in the baseline, by any amount
    pub worse: Vec<QueryDiff>,
}

impl Comparison {
    pub fn regressed(&self) -> bool {
        !self.regressions.is_empty()
    }
}

/// Scores are rounded to 1e-6; anything closer than this is the same number.
const EPS: f64 = 1e-9;

/// Compare a run with the baseline. Only macro recall@k, MRR and nDCG@10 decide (a fall of more than `tolerance`, in
/// absolute score); latency never does. Reports of different runs (engine, k, golden file) are refused rather than compared, and
/// so is a baseline that lacks one of the three macro metrics or holds a value that is not a finite number.
pub fn compare(baseline: &Report, current: &Report, tolerance: f64) -> Result<Comparison> {
    if !(0.0..=1.0).contains(&tolerance) {
        return Err(Error::msg("the tolerance must be a number from 0 to 1"));
    }
    if (baseline.schema.as_str(), baseline.version) != (SCHEMA, VERSION) {
        return Err(Error::msg(format!("the baseline is not a {SCHEMA} version {VERSION} report")));
    }
    if baseline.engine != current.engine {
        return Err(Error::msg(format!("the baseline is for engine {} but this run used {}", baseline.engine, current.engine)));
    }
    if (baseline.k, baseline.depth) != (current.k, current.depth) {
        return Err(Error::msg(format!("the baseline was made with k={} (depth {}), this run uses k={} (depth {})", baseline.k, baseline.depth, current.k, current.depth)));
    }
    if baseline.golden.sha256 != current.golden.sha256 {
        return Err(Error::msg("the golden file is not the one the baseline was made from; regenerate the baseline (see docs/eval.md) and commit it with the golden change"));
    }
    if baseline.queries.len() != current.queries.len() || baseline.queries.iter().zip(&current.queries).any(|(b, c)| b.qid != c.qid) {
        return Err(Error::msg("the baseline lists other queries than this run; regenerate the baseline (see docs/eval.md)"));
    }
    // the gate is only as wide as the baseline's metric set: a missing metric is never compared, and NaN or an infinity
    // compares false with everything, so either would let any fall pass
    let missing: Vec<String> = [recall_name(baseline.k), "mrr".to_string(), ndcg_name()].into_iter().filter(|m| !baseline.macro_avg.contains_key(m)).collect();
    if !missing.is_empty() {
        return Err(Error::msg(format!("the baseline has no macro {}, so those metrics would not be gated; regenerate the baseline (see docs/eval.md)", missing.join(", "))));
    }
    for (whose, r) in [("the baseline's", baseline), ("this run's", current)] {
        if let Some((m, v)) = r.macro_avg.iter().find(|(_, v)| !v.is_finite()) {
            return Err(Error::msg(format!("{whose} macro {m} is {v}, not a finite number, so it cannot be compared")));
        }
    }
    let change = |metric: &String, b: f64, c: f64| MetricChange { metric: metric.clone(), baseline: b, current: c };
    let mut macro_changes = vec![];
    for (m, b) in &baseline.macro_avg {
        let c = current.macro_avg.get(m).ok_or_else(|| Error::msg(format!("this run has no macro metric {m}")))?;
        macro_changes.push(change(m, *b, *c));
    }
    let regressions = macro_changes.iter().filter(|c| c.baseline - c.current > tolerance + EPS).cloned().collect();
    let mut worse = vec![];
    for (b, c) in baseline.queries.iter().zip(&current.queries) {
        let changes: Vec<MetricChange> = b.metrics.iter().filter_map(|(m, bv)| c.metrics.get(m).filter(|cv| **cv < bv - EPS).map(|cv| change(m, *bv, *cv))).collect();
        let key = |r: &Option<usize>| r.unwrap_or(usize::MAX);
        let rank_moves: Vec<RankMove> =
            b.ranks.iter().filter_map(|(id, br)| c.ranks.get(id).filter(|cr| key(cr) > key(br)).map(|cr| RankMove { id: id.clone(), baseline: *br, current: *cr })).collect();
        if !changes.is_empty() {
            worse.push(QueryDiff { qid: b.qid.clone(), changes, rank_moves });
        }
    }
    Ok(Comparison { tolerance, macro_changes, regressions, worse })
}

// ---- text ----

fn rank_text(r: Option<usize>) -> String {
    r.map_or_else(|| "not retrieved".to_string(), |r| r.to_string())
}

fn metric_columns(r: &Report) -> Vec<&String> {
    r.macro_avg.keys().collect()
}

pub fn render_report(r: &Report) -> String {
    let mut s = String::new();
    let cols = metric_columns(r);
    let _ = writeln!(s, "ks eval: engine {}, {} queries, k={}, depth {}, golden sha256 {}", r.engine, r.golden.queries, r.k, r.depth, &r.golden.sha256[..12.min(r.golden.sha256.len())]);
    if let Some(d) = &r.detail {
        let _ = writeln!(s, "  {d}");
    }
    let _ = writeln!(s, "\nmacro average");
    for c in &cols {
        let _ = writeln!(s, "  {c:<10} {:.4}", r.macro_avg[*c]);
    }
    let _ = writeln!(s, "  latency    p50 {:.3} ms, p95 {:.3} ms (one search call per query)", r.latency_ms.p50, r.latency_ms.p95);
    if !r.by_type.is_empty() {
        let _ = write!(s, "\nby query type\n  {:<14} {:>3}", "type", "n");
        for c in &cols {
            let _ = write!(s, " {c:>10}");
        }
        let _ = writeln!(s);
        for (t, ts) in &r.by_type {
            let _ = write!(s, "  {t:<14} {:>3}", ts.queries);
            for c in &cols {
                let _ = write!(s, " {:>10.4}", ts.macro_avg[*c]);
            }
            let _ = writeln!(s);
        }
    }
    let _ = write!(s, "\nper query\n  {:<6} {:<14} {:>5}", "qid", "type", "first");
    for c in &cols {
        let _ = write!(s, " {c:>10}");
    }
    let _ = writeln!(s);
    for q in &r.queries {
        let _ = write!(s, "  {:<6} {:<14} {:>5}", q.qid, q.qtype.as_deref().unwrap_or("-"), q.first_relevant_rank.map_or("-".to_string(), |x| x.to_string()));
        for c in &cols {
            let _ = write!(s, " {:>10.4}", q.metrics[*c]);
        }
        let _ = writeln!(s);
    }
    s
}

/// The report as Markdown tables: macro averages, averages by query type, one row per query. No latency, so the text is the
/// same on every machine and can be committed next to the baseline it shows.
pub fn render_markdown(r: &Report) -> String {
    let cols = metric_columns(r);
    let head = |first: &[&str], s: &mut String| {
        let names: Vec<&str> = first.iter().copied().chain(cols.iter().map(|c| c.as_str())).collect();
        let _ = writeln!(s, "| {} |", names.join(" | "));
        let _ = writeln!(s, "|{}", " --- |".repeat(names.len()));
    };
    let nums = |m: &BTreeMap<String, f64>| cols.iter().map(|c| format!("{:.4}", m[*c])).collect::<Vec<_>>().join(" | ");
    let mut s = String::new();
    let _ = writeln!(s, "Engine `{}`, {} queries, k={}, golden sha256 `{}`.\n", r.engine, r.golden.queries, r.k, &r.golden.sha256[..12.min(r.golden.sha256.len())]);
    head(&[], &mut s);
    let _ = writeln!(s, "| {} |", nums(&r.macro_avg));
    if !r.by_type.is_empty() {
        let _ = writeln!(s);
        head(&["type", "queries"], &mut s);
        for (t, ts) in &r.by_type {
            let _ = writeln!(s, "| {t} | {} | {} |", ts.queries, nums(&ts.macro_avg));
        }
    }
    let _ = writeln!(s);
    head(&["qid", "type", "first relevant rank"], &mut s);
    for q in &r.queries {
        let _ = writeln!(s, "| {} | {} | {} | {} |", q.qid, q.qtype.as_deref().unwrap_or("-"), q.first_relevant_rank.map_or("-".to_string(), |x| x.to_string()), nums(&q.metrics));
    }
    s
}

pub fn render_comparison(c: &Comparison) -> String {
    let mut s = String::new();
    let _ = writeln!(s, "baseline comparison (tolerance {})", c.tolerance);
    for m in &c.macro_changes {
        let flag = if c.regressions.iter().any(|r| r.metric == m.metric) { "  REGRESSION" } else { "" };
        let _ = writeln!(s, "  {:<10} {:.4} -> {:.4} ({:+.4}){flag}", m.metric, m.baseline, m.current, m.current - m.baseline);
    }
    if !c.worse.is_empty() {
        let _ = writeln!(s, "\nqueries that got worse");
        for w in &c.worse {
            let _ = writeln!(s, "  {}", w.qid);
            for m in &w.changes {
                let _ = writeln!(s, "    {:<10} {:.4} -> {:.4}", m.metric, m.baseline, m.current);
            }
            for r in &w.rank_moves {
                let _ = writeln!(s, "    card {}: rank {} -> {}", r.id, rank_text(r.baseline), rank_text(r.current));
            }
        }
    }
    if c.regressed() {
        let _ = writeln!(s, "\nREGRESSION: {} macro metric(s) fell by more than {}", c.regressions.len(), c.tolerance);
    } else {
        let _ = writeln!(s, "\nno regression: every macro metric is within {} of the baseline", c.tolerance);
    }
    s
}

/// Two engines on the same golden set: the macro averages side by side, then the queries where their nDCG differs.
pub fn render_side_by_side(a: &Report, b: &Report) -> String {
    let mut s = String::new();
    let _ = writeln!(s, "{} against {} on {} queries (k={})", a.engine, b.engine, a.golden.queries, a.k);
    let _ = writeln!(s, "  {:<10} {:>10} {:>10} {:>9}", "", a.engine, b.engine, "diff");
    for (m, av) in &a.macro_avg {
        let bv = b.macro_avg.get(m).copied().unwrap_or(f64::NAN);
        let _ = writeln!(s, "  {m:<10} {av:>10.4} {bv:>10.4} {:>+9.4}", bv - av);
    }
    let _ = writeln!(s, "  {:<10} {:>10.3} {:>10.3} (p50 ms)", "latency", a.latency_ms.p50, b.latency_ms.p50);
    let _ = writeln!(s, "  {:<10} {:>10.3} {:>10.3} (p95 ms)", "", a.latency_ms.p95, b.latency_ms.p95);
    let nd = ndcg_name();
    let differing: Vec<_> = a.queries.iter().zip(&b.queries).filter(|(x, y)| (x.metrics[&nd] - y.metrics[&nd]).abs() > EPS).collect();
    if differing.is_empty() {
        let _ = writeln!(s, "\nthe two engines score every query the same");
    } else {
        let _ = writeln!(s, "\nqueries where {nd} differs\n  {:<6} {:<14} {:>10} {:>10}", "qid", "type", a.engine, b.engine);
        for (x, y) in differing {
            let _ = writeln!(s, "  {:<6} {:<14} {:>10.4} {:>10.4}", x.qid, x.qtype.as_deref().unwrap_or("-"), x.metrics[&nd], y.metrics[&nd]);
        }
    }
    s
}
