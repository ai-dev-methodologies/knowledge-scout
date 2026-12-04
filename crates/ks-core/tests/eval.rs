//! `ks_core::eval`: golden-file parsing, the metrics (hand-computed values), the report, and the baseline comparison.
//! Nothing here touches Redis or the clock, so every number is exact and repeatable.
use ks_core::eval::*;
use std::collections::BTreeMap;

fn rel(pairs: &[(&str, u8)]) -> BTreeMap<String, u8> {
    pairs.iter().map(|(id, g)| (id.to_string(), *g)).collect()
}
fn ids(xs: &[&str]) -> Vec<String> {
    xs.iter().map(|x| x.to_string()).collect()
}
// reports round to six decimals
fn close(a: f64, b: f64) {
    assert!((a - b).abs() < 1e-6, "{a} != {b}");
}

// ---- metrics ----

#[test]
fn recall_counts_labeled_cards_in_the_top_k() {
    let r = rel(&[("a", 2), ("b", 1)]);
    let ranked = ids(&["x", "a", "y", "b"]);
    close(recall_at_k(&ranked, &r, 1), 0.0);
    close(recall_at_k(&ranked, &r, 2), 0.5);
    close(recall_at_k(&ranked, &r, 4), 1.0);
}

#[test]
fn a_repeated_card_counts_once() {
    let r = rel(&[("a", 1), ("b", 1)]);
    // deduplicated: a, b -> both inside the top 2
    close(recall_at_k(&ids(&["a", "a", "b"]), &r, 2), 1.0);
    close(reciprocal_rank(&ids(&["x", "x", "b"]), &r), 1.0 / 2.0);
}

#[test]
fn reciprocal_rank_is_the_first_labeled_card() {
    let r = rel(&[("a", 2), ("b", 1)]);
    close(reciprocal_rank(&ids(&["b", "a"]), &r), 1.0);
    close(reciprocal_rank(&ids(&["x", "y", "a"]), &r), 1.0 / 3.0);
    close(reciprocal_rank(&ids(&["x", "y"]), &r), 0.0);
    assert_eq!(first_relevant_rank(&ids(&["x", "y", "a"]), &r), Some(3));
    assert_eq!(first_relevant_rank(&ids(&["x"]), &r), None);
}

#[test]
fn ndcg_uses_the_grade_as_gain_and_a_log2_discount() {
    // one labeled card at rank 3: DCG = 1/log2(4) = 0.5, ideal = 1/log2(2) = 1
    close(ndcg_at_k(&ids(&["x", "y", "a"]), &rel(&[("a", 1)]), 10), 0.5);
    // the ideal ranking scores 1
    let r = rel(&[("a", 2), ("b", 1)]);
    close(ndcg_at_k(&ids(&["a", "b"]), &r, 10), 1.0);
    // swapped: DCG = 1/log2(2) + 2/log2(3); ideal = 2/log2(2) + 1/log2(3)
    let want = (1.0 + 2.0 / 3f64.log2()) / (2.0 + 1.0 / 3f64.log2());
    close(ndcg_at_k(&ids(&["b", "a"]), &r, 10), want);
    // nothing relevant retrieved
    close(ndcg_at_k(&ids(&["x"]), &r, 10), 0.0);
}

#[test]
fn the_cutoff_is_part_of_the_definition() {
    let r = rel(&[("a", 2)]);
    let mut ranked: Vec<String> = (0..10).map(|i| format!("x{i}")).collect();
    ranked.push("a".into()); // rank 11
    close(recall_at_k(&ranked, &r, 10), 0.0);
    close(recall_at_k(&ranked, &r, 11), 1.0);
    close(ndcg_at_k(&ranked, &r, 10), 0.0);
    close(reciprocal_rank(&ranked, &r), 1.0 / 11.0);
}

#[test]
fn percentile_is_nearest_rank() {
    let v: Vec<f64> = (1..=20).map(f64::from).collect();
    close(percentile(&v, 50.0), 10.0);
    close(percentile(&v, 95.0), 19.0);
    close(percentile(&[4.0, 1.0, 3.0, 2.0], 50.0), 2.0); // unsorted input
    close(percentile(&[7.0], 95.0), 7.0);
    close(percentile(&[], 50.0), 0.0);
}

// ---- golden file ----

const GOLDEN: &str = r#"[
  {"qid": "Q1", "kind": "keyword", "type": "english", "query": "retry", "terms": ["retry"], "expect": ["a"], "partial": ["b"], "top": 3},
  {"qid": "Q2", "kind": "natural", "type": "korean", "query": "재시도", "expect": ["b", "c"]},
  {"qid": "Q3", "kind": "natural", "query": "x", "expect": ["c"]}
]"#;

#[test]
fn golden_extends_the_query_file_with_graded_labels() {
    let g = parse_golden(GOLDEN).unwrap();
    assert_eq!(g.queries.len(), 3);
    let q1 = &g.queries[0];
    assert_eq!((q1.query.qid.as_str(), q1.query.query.as_str()), ("Q1", "retry"));
    assert_eq!(q1.query.terms, Some(vec!["retry".to_string()]));
    assert_eq!(q1.qtype.as_deref(), Some("english"));
    assert_eq!(q1.relevant, rel(&[("a", DIRECT), ("b", PARTIAL)]));
    assert_eq!(g.queries[1].relevant, rel(&[("b", DIRECT), ("c", DIRECT)]));
    assert_eq!(g.queries[2].qtype, None);
    assert_eq!(g.sha256.len(), 64);
    assert_eq!(g.sha256, parse_golden(GOLDEN).unwrap().sha256, "the digest is of the file text");
    assert_ne!(g.sha256, parse_golden(&GOLDEN.replace("\"x\"", "\"y\"")).unwrap().sha256);
}

#[test]
fn golden_errors_name_the_query() {
    let bad = |src: &str, want: &str| {
        let e = match parse_golden(src) {
            Ok(_) => panic!("accepted: {src}"),
            Err(e) => e.to_string(),
        };
        assert!(e.contains(want), "{e:?} should contain {want:?}");
    };
    bad(r#"{"qid": "Q"}"#, "JSON array");
    bad(r#"[{"qid": "Q1", "query": "x"}]"#, "Q1: expect");
    bad(r#"[{"qid": "Q1", "query": "x", "expect": []}]"#, "Q1: expect");
    bad(r#"[{"qid": "Q1", "query": "x", "expect": [1]}]"#, "Q1: expect");
    bad(r#"[{"qid": "Q1", "query": "x", "expect": ["a"], "partial": "b"}]"#, "Q1: partial");
    bad(r#"[{"qid": "Q1", "query": "x", "expect": ["a"], "partial": ["a"]}]"#, "Q1: card a is labeled twice");
    bad(r#"[{"qid": "Q1", "query": "x", "expect": ["a", "a"]}]"#, "Q1: card a is labeled twice");
    bad(r#"[{"qid": "Q1", "query": "x", "expect": ["a"], "type": 3}]"#, "Q1: type");
    bad(r#"[{"qid": "Q1", "query": "x", "expect": ["a"]}, {"qid": "Q1", "query": "y", "expect": ["a"]}]"#, "Q1: duplicate qid");
    bad(r#"[]"#, "no queries");
    // the query rules of `ks search` still apply
    bad(r#"[{"qid": "", "query": "x", "expect": ["a"]}]"#, "qid required");
}

// ---- report ----

fn golden3() -> Golden {
    parse_golden(GOLDEN).unwrap()
}
fn runs(rows: &[(&str, &[&str], f64)]) -> Vec<RunQuery> {
    rows.iter().map(|(q, r, ms)| RunQuery { qid: q.to_string(), ranked: ids(r), ms: *ms }).collect()
}

#[test]
fn the_report_holds_per_query_scores_and_macro_averages() {
    let g = golden3();
    let rs = runs(&[("Q1", &["a", "b"], 1.0), ("Q2", &["x", "b"], 2.0), ("Q3", &["x", "y", "c"], 3.0)]);
    let r = build_report("lexical", &g, 10, 40, &rs).unwrap();
    assert_eq!((r.schema.as_str(), r.version, r.engine.as_str(), r.k, r.depth), ("ks-eval", 1, "lexical", 10, 40));
    assert_eq!((r.golden.queries, r.golden.sha256.as_str()), (3, g.sha256.as_str()));
    let q1 = &r.queries[0];
    assert_eq!(q1.qid, "Q1");
    close(q1.metrics["recall@10"], 1.0);
    close(q1.metrics["mrr"], 1.0);
    close(q1.metrics["ndcg@10"], 1.0);
    assert_eq!(q1.ranks, BTreeMap::from([("a".to_string(), Some(1)), ("b".to_string(), Some(2))]));
    let q2 = &r.queries[1];
    close(q2.metrics["recall@10"], 0.5); // b found, c missing
    close(q2.metrics["mrr"], 0.5);
    assert_eq!(q2.ranks["c"], None);
    assert_eq!(q2.first_relevant_rank, Some(2));
    let q3 = &r.queries[2];
    close(q3.metrics["ndcg@10"], 0.5);
    close(r.macro_avg["recall@10"], (1.0 + 0.5 + 1.0) / 3.0);
    close(r.macro_avg["mrr"], (1.0 + 0.5 + 1.0 / 3.0) / 3.0);
    assert_eq!(r.macro_avg.keys().collect::<Vec<_>>(), ["mrr", "ndcg@10", "recall@10"]);
}

#[test]
fn the_report_groups_typed_queries_and_times_the_search() {
    let g = golden3();
    let rs = runs(&[("Q1", &["a"], 1.0), ("Q2", &["b"], 2.0), ("Q3", &["c"], 9.0)]);
    let r = build_report("lexical", &g, 10, 40, &rs).unwrap();
    assert_eq!(r.by_type.keys().collect::<Vec<_>>(), ["english", "korean"], "an untyped query has no group");
    assert_eq!(r.by_type["english"].queries, 1);
    close(r.by_type["korean"].macro_avg["recall@10"], 0.5);
    close(r.latency_ms.p50, 2.0);
    close(r.latency_ms.p95, 9.0);
}

#[test]
fn a_run_that_does_not_match_the_golden_set_is_refused() {
    let g = golden3();
    assert!(build_report("lexical", &g, 10, 40, &runs(&[("Q1", &["a"], 1.0)])).is_err());
    let swapped = runs(&[("Q2", &["a"], 1.0), ("Q1", &["a"], 1.0), ("Q3", &["a"], 1.0)]);
    assert!(build_report("lexical", &g, 10, 40, &swapped).is_err());
    assert!(build_report("lexical", &g, 0, 40, &runs(&[("Q1", &[], 0.0), ("Q2", &[], 0.0), ("Q3", &[], 0.0)])).is_err(), "k must be at least 1");
}

#[test]
fn the_report_survives_a_json_round_trip() {
    let g = golden3();
    let r = build_report("lexical", &g, 10, 40, &runs(&[("Q1", &["a"], 1.0), ("Q2", &["b"], 2.0), ("Q3", &["c"], 3.0)])).unwrap();
    let text = serde_json::to_string_pretty(&r).unwrap();
    let back: Report = serde_json::from_str(&text).unwrap();
    assert_eq!(serde_json::to_value(&back).unwrap(), serde_json::to_value(&r).unwrap());
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert!(v["macro"]["ndcg@10"].is_number() && v["queries"][0]["type"] == "english", "{text}");
    assert!(v["queries"][2].get("type").is_none(), "an untyped query writes no type");
}

// ---- baseline comparison ----

fn report(rows: &[(&str, &[&str], f64)]) -> Report {
    build_report("lexical", &golden3(), 10, 40, &runs(rows)).unwrap()
}
fn good() -> Report {
    report(&[("Q1", &["a", "b"], 1.0), ("Q2", &["b", "c"], 1.0), ("Q3", &["c"], 1.0)])
}

#[test]
fn an_unchanged_ranking_does_not_regress() {
    let c = compare(&good(), &good(), 0.02).unwrap();
    assert!(!c.regressed() && c.regressions.is_empty() && c.worse.is_empty());
    assert_eq!(c.macro_changes.len(), 3);
}

#[test]
fn an_improvement_is_not_a_regression() {
    let worse = report(&[("Q1", &["a"], 1.0), ("Q2", &["b"], 1.0), ("Q3", &["x", "c"], 1.0)]);
    let c = compare(&worse, &good(), 0.0).unwrap();
    assert!(!c.regressed() && c.worse.is_empty());
}

#[test]
fn a_macro_drop_beyond_the_tolerance_fails_and_names_the_queries() {
    let bad = report(&[("Q1", &["a", "b"], 1.0), ("Q2", &["x", "y", "b"], 1.0), ("Q3", &["c"], 1.0)]);
    let c = compare(&good(), &bad, 0.02).unwrap();
    assert!(c.regressed());
    let names: Vec<&str> = c.regressions.iter().map(|m| m.metric.as_str()).collect();
    assert!(names.contains(&"mrr") && names.contains(&"ndcg@10"), "{names:?}");
    assert_eq!(c.regressions.len(), 3, "{names:?}");
    assert_eq!(c.worse.len(), 1);
    let w = &c.worse[0];
    assert_eq!(w.qid, "Q2");
    let m = w.changes.iter().find(|m| m.metric == "mrr").unwrap();
    close(m.baseline, 1.0);
    close(m.current, 1.0 / 3.0);
    // b moved from rank 1 to rank 3; c dropped out of the retrieved list
    assert!(w.rank_moves.iter().any(|r| r.id == "b" && r.baseline == Some(1) && r.current == Some(3)), "{:?}", w.rank_moves);
    assert!(w.rank_moves.iter().any(|r| r.id == "c" && r.baseline == Some(2) && r.current.is_none()), "{:?}", w.rank_moves);
}

#[test]
fn a_per_query_drop_inside_the_tolerance_is_listed_but_does_not_fail() {
    // one worse query among many: the macro drop is small, the query is still reported
    let mut base = good();
    let mut cur = good();
    for m in base.macro_avg.values_mut() {
        *m = 0.90;
    }
    for (name, m) in cur.macro_avg.iter_mut() {
        *m = if name == "mrr" { 0.88 } else { 0.90 };
    }
    cur.queries[0].metrics.insert("mrr".into(), 0.5);
    let c = compare(&base, &cur, 0.02).unwrap();
    assert!(!c.regressed(), "a drop of exactly the tolerance passes: {:?}", c.regressions);
    assert_eq!(c.worse.len(), 1);
    cur.macro_avg.insert("mrr".into(), 0.879);
    assert!(compare(&base, &cur, 0.02).unwrap().regressed(), "just beyond the tolerance fails");
}

#[test]
fn latency_is_not_gated() {
    let slow = report(&[("Q1", &["a", "b"], 900.0), ("Q2", &["b", "c"], 900.0), ("Q3", &["c"], 900.0)]);
    assert!(!compare(&good(), &slow, 0.0).unwrap().regressed());
}

#[test]
fn reports_of_different_runs_cannot_be_compared() {
    let mut other_engine = good();
    other_engine.engine = "fusion".into();
    let e = compare(&good(), &other_engine, 0.02).unwrap_err().to_string();
    assert!(e.contains("engine"), "{e}");

    let mut other_k = good();
    other_k.k = 5;
    assert!(compare(&good(), &other_k, 0.02).unwrap_err().to_string().contains("k=10"));

    // a changed golden file: the baseline must be regenerated, not silently compared
    let mut other_golden = good();
    other_golden.golden.sha256 = "0".repeat(64);
    let e = compare(&good(), &other_golden, 0.02).unwrap_err().to_string();
    assert!(e.contains("golden") && e.contains("regenerate"), "{e}");

    // the same digest but a different list of queries: a hand-edited baseline is refused too
    let mut fewer = good();
    fewer.queries.pop();
    assert!(compare(&fewer, &good(), 0.02).unwrap_err().to_string().contains("queries"));
    let mut renamed = good();
    renamed.queries[1].qid = "QX".into();
    assert!(compare(&renamed, &good(), 0.02).is_err());

    assert!(compare(&good(), &good(), -0.1).is_err() && compare(&good(), &good(), f64::NAN).is_err(), "the tolerance is a number from 0 to 1");
    assert!(compare(&good(), &good(), 1.5).is_err());
}

#[test]
fn a_baseline_that_would_gate_nothing_is_refused() {
    // no macro metrics at all: nothing would be compared, so every run would pass
    let mut empty = good();
    empty.macro_avg.clear();
    let e = compare(&empty, &good(), 0.0).unwrap_err().to_string();
    assert!(e.contains("macro") && e.contains("recall@10") && e.contains("mrr") && e.contains("ndcg@10"), "{e}");
    // one metric missing: that metric would never be gated
    let mut missing = good();
    missing.macro_avg.remove("ndcg@10");
    let e = compare(&missing, &good(), 0.0).unwrap_err().to_string();
    assert!(e.contains("ndcg@10"), "{e}");
    // NaN or an infinity compares false with everything, so a fall would never be seen
    for bad in [f64::NAN, f64::NEG_INFINITY] {
        let mut b = good();
        b.macro_avg.insert("mrr".into(), bad);
        let e = compare(&b, &good(), 0.0).unwrap_err().to_string();
        assert!(e.contains("mrr") && e.contains("not a finite number"), "{e}");
        let mut c = good();
        c.macro_avg.insert("mrr".into(), bad);
        assert!(compare(&good(), &c, 0.0).is_err(), "a run scored {bad} is not a pass");
    }
}

// ---- text ----

#[test]
fn the_text_report_shows_the_macro_numbers_and_every_query() {
    let t = render_report(&good());
    for want in ["lexical", "recall@10", "mrr", "ndcg@10", "p50", "p95", "Q1", "Q2", "Q3", "english", "korean"] {
        assert!(t.contains(want), "{want} missing from:\n{t}");
    }
}

#[test]
fn the_text_diff_lists_what_got_worse() {
    let bad = report(&[("Q1", &["a", "b"], 1.0), ("Q2", &["x", "y", "b"], 1.0), ("Q3", &["c"], 1.0)]);
    let t = render_comparison(&compare(&good(), &bad, 0.02).unwrap());
    for want in ["REGRESSION", "Q2", "mrr", "rank 1 -> 3", "not retrieved"] {
        assert!(t.contains(want), "{want} missing from:\n{t}");
    }
    assert!(!t.contains("Q1"), "a query that did not get worse is not listed:\n{t}");
    assert!(render_comparison(&compare(&good(), &good(), 0.02).unwrap()).contains("no regression"));
}

#[test]
fn the_side_by_side_compares_two_engines_on_the_same_queries() {
    let a = good();
    let mut b = report(&[("Q1", &["b", "a"], 1.0), ("Q2", &["b", "c"], 1.0), ("Q3", &["c"], 1.0)]);
    b.engine = "fusion".into();
    let t = render_side_by_side(&a, &b);
    for want in ["lexical", "fusion", "ndcg@10", "Q1"] {
        assert!(t.contains(want), "{want} missing from:\n{t}");
    }
    assert!(!t.contains("Q3"), "only the queries where the two differ are listed:\n{t}");
}

#[test]
fn the_markdown_table_has_the_macro_numbers_and_one_row_per_query_and_no_latency() {
    let md = render_markdown(&good());
    assert!(md.contains("| mrr | ndcg@10 | recall@10 |"), "{md}");
    assert!(md.contains("| 1.0000 | 1.0000 | 1.0000 |"), "{md}");
    for q in ["Q1", "Q2", "Q3"] {
        assert_eq!(md.lines().filter(|l| l.starts_with(&format!("| {q} |"))).count(), 1, "{q} has one row:\n{md}");
    }
    assert!(md.contains("| english |") && md.contains("| korean |"), "{md}");
    assert!(!md.to_lowercase().contains("latency") && !md.contains(" ms"), "the table is the same text on every machine:\n{md}");
    assert_eq!(md, render_markdown(&good()));
    // a missed card shows as a dash, not a rank
    let miss = report(&[("Q1", &["x"], 1.0), ("Q2", &["b"], 1.0), ("Q3", &["c"], 1.0)]);
    assert!(render_markdown(&miss).lines().any(|l| l.starts_with("| Q1 |") && l.contains("| - |")), "{}", render_markdown(&miss));
}
