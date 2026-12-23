//! `ks eval` on the public sample pool. The file backend needs no Redis; the Redis and fusion tests run only with
//! KS_TEST_REDIS_URL (through scripts/ks-redis-test.sh) and use their own key prefixes.
use ks_core::card::Card;
use ks_core::fusion::analyzer::{fnv1a32, tokenize};
use ks_core::fusion::features::{FEATURES, LEXICAL};
use ks_core::fusion::model::{compiled_analyzer, DIM, RECIPE};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::OnceLock;

static N: AtomicUsize = AtomicUsize::new(0);

fn pool() -> &'static Path {
    static P: OnceLock<PathBuf> = OnceLock::new();
    P.get_or_init(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/sample-data"))
}
fn golden() -> &'static Path {
    static P: OnceLock<PathBuf> = OnceLock::new();
    P.get_or_init(|| pool().join("queries.json"))
}
fn baseline() -> &'static Path {
    static P: OnceLock<PathBuf> = OnceLock::new();
    P.get_or_init(|| pool().join("baseline.json"))
}

fn ks(args: &[&str], env: &[(&str, &str)]) -> Output {
    let mut c = Command::new(env!("CARGO_BIN_EXE_ks"));
    c.args(args);
    for k in ["KS_REDIS_URL", "KS_REDIS_PASSWORD", "KS_REDIS_HOST", "KS_REDIS_PORT", "KS_KEY_PREFIX", "KS_EMBED_URL"] {
        c.env_remove(k);
    }
    // a dead port unless the test names a Redis: nothing else on this machine can be reached by accident
    c.env("KS_REDIS_URL", "redis://127.0.0.1:1");
    for (k, v) in env {
        c.env(k, v);
    }
    c.output().unwrap()
}
fn out(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}
fn err(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}
fn s(p: &Path) -> &str {
    p.to_str().unwrap()
}
fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("ks-eval-{}-{}-{name}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
    fs::create_dir_all(&d).unwrap();
    d
}

/// `ks eval` over the sample pool with the file backend.
fn eval(extra: &[&str]) -> Output {
    let mut a = vec!["eval", "--golden", s(golden()), "--data", s(pool()), "--backend", "file"];
    a.extend_from_slice(extra);
    ks(&a, &[])
}
fn report(extra: &[&str]) -> Value {
    let mut a = vec!["--format", "json"];
    a.extend_from_slice(extra);
    let o = eval(&a);
    assert!(o.status.success(), "{}", err(&o));
    serde_json::from_slice(&o.stdout).unwrap_or_else(|e| panic!("stdout is not JSON ({e}): {}", out(&o)))
}
fn without_latency(mut v: Value) -> Value {
    v.as_object_mut().unwrap().remove("latency_ms");
    v
}

#[test]
fn json_report_has_macro_metrics_per_query_scores_and_latency() {
    let r = report(&[]);
    assert_eq!((r["schema"].clone(), r["version"].clone(), r["engine"].clone(), r["k"].clone()), (json!("ks-eval"), json!(1), json!("lexical"), json!(10)));
    let n = r["golden"]["queries"].as_u64().unwrap();
    assert!(n >= 30, "{n}");
    assert_eq!(r["queries"].as_array().unwrap().len() as u64, n);
    for m in ["recall@10", "mrr", "ndcg@10"] {
        let v = r["macro"][m].as_f64().unwrap_or_else(|| panic!("no macro {m}: {r}"));
        assert!((0.0..=1.0).contains(&v) && v > 0.0, "{m} = {v}");
    }
    let (p50, p95) = (r["latency_ms"]["p50"].as_f64().unwrap(), r["latency_ms"]["p95"].as_f64().unwrap());
    assert!(p50 >= 0.0 && p95 >= p50, "{p50} {p95}");
    for t in ["title", "concept", "korean", "english", "multi-term", "hard-negative"] {
        assert!(r["by_type"][t]["queries"].as_u64().unwrap() >= 1, "no {t} group in {}", r["by_type"]);
    }
    let q = &r["queries"][0];
    assert_eq!(q["qid"], "G01");
    assert!(q["metrics"]["ndcg@10"].is_number() && q["ranks"].is_object());
}

#[test]
fn the_same_pool_gives_the_same_scores_every_time() {
    assert_eq!(without_latency(report(&[])), without_latency(report(&[])));
}

#[test]
fn k_sets_the_recall_cutoff() {
    let r = report(&["--k", "3"]);
    assert_eq!(r["k"], 3);
    assert!(r["macro"]["recall@3"].is_number() && r["macro"].get("recall@10").is_none(), "{}", r["macro"]);
    assert!(r["macro"]["recall@3"].as_f64() <= report(&[])["macro"]["recall@10"].as_f64());
}

#[test]
fn text_format_prints_the_macro_table() {
    let o = eval(&[]);
    assert!(o.status.success(), "{}", err(&o));
    let t = out(&o);
    for want in ["macro average", "recall@10", "mrr", "ndcg@10", "p50", "p95", "by query type", "hard-negative", "G01"] {
        assert!(t.contains(want), "{want} missing from:\n{t}");
    }
}

#[test]
fn markdown_format_prints_the_tables_that_baseline_md_is_made_of() {
    let o = eval(&["--format", "markdown"]);
    assert!(o.status.success(), "{}", err(&o));
    let t = out(&o);
    for want in ["| mrr | ndcg@10 | recall@10 |", "| qid | type | first relevant rank |", "| G01 |", "| hard-negative |"] {
        assert!(t.contains(want), "{want} missing from:\n{t}");
    }
    assert!(!t.to_lowercase().contains("latency"), "{t}");
    let o = ks(&["eval", "--golden", s(golden()), "--data", s(pool()), "--backend", "file", "--engine", "both", "--format", "markdown"], &[]);
    assert_eq!(o.status.code(), Some(2), "markdown shows one engine");
}

#[test]
fn the_committed_baseline_is_current() {
    // The file backend returns what Redis returns (sample_pool.rs), so the committed baseline made with Redis must
    // hold here too; the CI job runs the same comparison against Redis.
    let o = eval(&["--baseline", s(baseline())]);
    assert!(o.status.success(), "regression against the committed baseline:\n{}{}", out(&o), err(&o));
    assert!(out(&o).contains("no regression"), "{}", out(&o));
}

/// The current report with every score raised, so the run looks like a drop from it.
fn inflated_baseline(by: f64) -> PathBuf {
    let mut r = report(&[]);
    for v in r["macro"].as_object_mut().unwrap().values_mut() {
        *v = json!(v.as_f64().unwrap() + by);
    }
    for q in r["queries"].as_array_mut().unwrap() {
        for v in q["metrics"].as_object_mut().unwrap().values_mut() {
            *v = json!(v.as_f64().unwrap() + by);
        }
    }
    let p = tmp("baseline").join("baseline.json");
    fs::write(&p, serde_json::to_string_pretty(&r).unwrap()).unwrap();
    p
}

#[test]
fn a_drop_beyond_the_tolerance_exits_1_and_lists_the_queries_that_got_worse() {
    let b = inflated_baseline(0.1);
    let o = eval(&["--baseline", s(&b)]);
    assert_eq!(o.status.code(), Some(1), "{}{}", out(&o), err(&o));
    let t = out(&o);
    assert!(t.contains("REGRESSION") && t.contains("queries that got worse") && t.contains("G01"), "{t}");
    // the default tolerance is 0.02; a wider one accepts the same drop, and the queries are still listed
    let o = eval(&["--baseline", s(&b), "--tolerance", "0.2"]);
    assert_eq!(o.status.code(), Some(0), "{}{}", out(&o), err(&o));
    assert!(out(&o).contains("no regression") && out(&o).contains("queries that got worse"), "{}", out(&o));
}

#[test]
fn json_output_stays_a_clean_report_and_the_diff_goes_to_stderr() {
    let b = inflated_baseline(0.1);
    let o = eval(&["--format", "json", "--baseline", s(&b)]);
    assert_eq!(o.status.code(), Some(1));
    let v: Value = serde_json::from_slice(&o.stdout).expect("stdout is only the report, so `> baseline.json` works");
    assert_eq!(v["schema"], "ks-eval");
    assert!(err(&o).contains("REGRESSION") && err(&o).contains("G01"), "{}", err(&o));
}

#[test]
fn a_baseline_from_another_golden_file_is_refused_not_compared() {
    let dir = tmp("golden");
    let text = fs::read_to_string(golden()).unwrap().replacen("roll back a bad Kubernetes release", "roll back a broken Kubernetes release", 1);
    let g = dir.join("queries.json");
    fs::write(&g, text).unwrap();
    let o = ks(&["eval", "--golden", s(&g), "--data", s(pool()), "--backend", "file", "--baseline", s(baseline())], &[]);
    assert_eq!(o.status.code(), Some(2), "{}{}", out(&o), err(&o));
    assert!(err(&o).contains("golden file") && err(&o).contains("regenerate"), "{}", err(&o));
}

#[test]
fn a_baseline_that_would_gate_nothing_is_refused_with_exit_2() {
    // the review's case: no macro metrics, every per-query score raised to 1.0; it used to print "no regression"
    let mut r = report(&[]);
    r["macro"] = json!({});
    for q in r["queries"].as_array_mut().unwrap() {
        for v in q["metrics"].as_object_mut().unwrap().values_mut() {
            *v = json!(1.0);
        }
    }
    let dir = tmp("gate-nothing");
    let p = dir.join("baseline.json");
    fs::write(&p, serde_json::to_string_pretty(&r).unwrap()).unwrap();
    let o = eval(&["--baseline", s(&p), "--tolerance", "0"]);
    assert_eq!(o.status.code(), Some(2), "{}{}", out(&o), err(&o));
    assert!(err(&o).contains("macro") && err(&o).contains("recall@10"), "{}", err(&o));
    assert!(!out(&o).contains("no regression"), "{}", out(&o));
    // one metric missing
    let mut r = report(&[]);
    r["macro"].as_object_mut().unwrap().remove("mrr");
    fs::write(&p, serde_json::to_string_pretty(&r).unwrap()).unwrap();
    let o = eval(&["--baseline", s(&p)]);
    assert_eq!(o.status.code(), Some(2), "{}{}", out(&o), err(&o));
    assert!(err(&o).contains("mrr"), "{}", err(&o));
    // an empty golden set scores nothing, so it is refused before any search
    let g = dir.join("empty.json");
    fs::write(&g, "[]").unwrap();
    let o = ks(&["eval", "--golden", s(&g), "--data", s(pool()), "--backend", "file", "--baseline", s(baseline())], &[]);
    assert_eq!(o.status.code(), Some(2), "{}{}", out(&o), err(&o));
    assert!(err(&o).contains("no queries"), "{}", err(&o));
}

#[test]
fn bad_input_is_an_error_not_a_score() {
    let dir = tmp("bad");
    let g = dir.join("queries.json");
    fs::write(&g, r#"[{"qid": "Q1", "kind": "natural", "query": "x", "expect": ["0000000000000000"]}]"#).unwrap();
    let o = ks(&["eval", "--golden", s(&g), "--data", s(pool()), "--backend", "file"], &[]);
    assert_eq!(o.status.code(), Some(2));
    assert!(err(&o).contains("Q1") && err(&o).contains("0000000000000000") && err(&o).contains("not in the pool"), "{}", err(&o));

    assert_eq!(eval(&["--k", "0"]).status.code(), Some(2));
    assert_eq!(eval(&["--k", "401"]).status.code(), Some(2));
    assert_eq!(eval(&["--tolerance", "1.5"]).status.code(), Some(2));
    let o = eval(&["--baseline", s(&dir.join("missing.json"))]);
    assert_eq!(o.status.code(), Some(2));
    assert!(err(&o).contains("missing.json"), "{}", err(&o));
    fs::write(dir.join("not-json.json"), "nope").unwrap();
    assert_eq!(eval(&["--baseline", s(&dir.join("not-json.json"))]).status.code(), Some(2));
    // the labeled queries are the only input: an unreadable golden file is an error too
    assert_eq!(ks(&["eval", "--golden", s(&dir.join("absent.json")), "--data", s(pool()), "--backend", "file"], &[]).status.code(), Some(2));
}

#[test]
fn baseline_markdown_table_shows_the_baseline_numbers() {
    let b: Value = serde_json::from_str(&fs::read_to_string(baseline()).unwrap()).unwrap();
    let md = fs::read_to_string(pool().join("BASELINE.md")).expect("BASELINE.md sits next to baseline.json");
    for m in ["recall@10", "mrr", "ndcg@10"] {
        let v = format!("{:.4}", b["macro"][m].as_f64().unwrap());
        assert!(md.contains(&v), "BASELINE.md does not show {m} = {v}; regenerate it from baseline.json");
    }
    for q in b["queries"].as_array().unwrap() {
        assert!(md.contains(q["qid"].as_str().unwrap()), "BASELINE.md has no row for {}", q["qid"]);
    }
}

/// A copy of the sample pool under `<dir>/data` (same topic directories, same vocabulary).
fn copy_pool(dir: &Path) -> PathBuf {
    let data = dir.join("data");
    fs::create_dir_all(data.join("vocab")).unwrap();
    fs::copy(pool().join("vocab/terms.json"), data.join("vocab/terms.json")).unwrap();
    for e in fs::read_dir(pool().join("cards")).unwrap() {
        let topic = e.unwrap().path();
        let to = data.join("cards").join(topic.file_name().unwrap());
        fs::create_dir_all(&to).unwrap();
        for f in fs::read_dir(&topic).unwrap() {
            let f = f.unwrap().path();
            fs::copy(&f, to.join(f.file_name().unwrap())).unwrap();
        }
    }
    data
}

/// `ks eval` scores the cards `ks search` and the index serve: card files the validation gate excludes (here a
/// topicless copy of every sample card under another source) change no rank.
#[test]
fn excluded_card_files_are_not_scored() {
    let dir = tmp("excluded");
    let data = copy_pool(&dir);
    for e in fs::read_dir(pool().join("cards")).unwrap() {
        let topic = e.unwrap().path();
        for f in fs::read_dir(&topic).unwrap() {
            let mut c = Card::parse(&fs::read_to_string(f.unwrap().path()).unwrap()).unwrap();
            c.card_key = format!("{}#copy", c.card_key);
            c.id = ks_core::card::card_id(&c.card_key);
            c.topic = None;
            fs::write(data.join("cards").join(topic.file_name().unwrap()).join(format!("{}.md", c.id)), c.render()).unwrap();
        }
    }
    let o = ks(&["eval", "--golden", s(golden()), "--data", s(&data), "--backend", "file", "--format", "json"], &[]);
    assert!(o.status.success(), "{}", err(&o));
    let got: Value = serde_json::from_slice(&o.stdout).unwrap();
    let want = report(&[]);
    assert_eq!((&got["queries"], &got["macro"]), (&want["queries"], &want["macro"]), "excluded card files changed the scores");
    let _ = fs::remove_dir_all(&dir);
}

// ---- Redis ----

struct Purge(String, String);
impl Drop for Purge {
    fn drop(&mut self) {
        if let Ok(mut i) = ks_core::index::Index::connect(&self.0, &self.1) {
            let _ = i.purge();
        }
    }
}
fn test_redis() -> Option<(String, String)> {
    let url = ks_core::testkit::test_redis_url()?;
    Some((url, format!("kstest-eval-{}-{}:", std::process::id(), N.fetch_add(1, Ordering::SeqCst))))
}

#[test]
fn redis_and_file_backends_score_the_same() {
    let Some((url, prefix)) = test_redis() else { return };
    let _purge = Purge(url.clone(), prefix.clone());
    let env = [("KS_REDIS_URL", url.as_str()), ("KS_KEY_PREFIX", prefix.as_str())];
    let vocab = pool().join("vocab/terms.json");
    let o = ks(&["index", "rebuild", "--data", s(pool()), "--vocab", s(&vocab)], &env);
    assert!(o.status.success(), "{}", err(&o));
    let o = ks(&["eval", "--golden", s(golden()), "--data", s(pool()), "--format", "json", "--baseline", s(baseline())], &env);
    assert!(o.status.success(), "Redis run against the committed baseline:\n{}", err(&o));
    let redis: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(without_latency(redis), without_latency(report(&[])), "Redis and file backend give identical scores");
    // fail closed, as `ks search` does: an index built from other card files is refused
    let dir = tmp("stale");
    let data = copy_pool(&dir);
    fs::create_dir_all(data.join("cards/t")).unwrap();
    fs::write(data.join("cards/t/extra.md"), Card::new("https://example.com/extra").render()).unwrap();
    let o = ks(&["eval", "--golden", s(golden()), "--data", s(&data)], &env);
    assert_eq!(o.status.code(), Some(2), "{}", out(&o));
    assert!(err(&o).contains("ks index rebuild"), "{}", err(&o));
}

// ---- fusion ----

/// A model that only has to load: linear weights of 1 over a probe set, as in fusion.rs. No real model is committed.
fn toy_model() -> String {
    let lin = |names: &[&str]| json!({"kind": "linear", "names": names, "mean": vec![0.0; names.len()], "std": vec![1.0; names.len()], "w": vec![1.0; names.len()]});
    let t = "Redis 캐시 tests";
    let toks = tokenize(t, false, false);
    json!({
        "schema": "ks-fusion-model", "version": 1, "id": "test", "recipe": RECIPE, "features": FEATURES.to_vec(), "lexical_features": LEXICAL,
        "models": {"off": {"query": {"final": lin(&["q_f"]), "dense": null}, "terms": {"final": lin(&["t_f"]), "dense": null}},
                   "on": {"query": {"final": lin(&["q_f", "e_cos"]), "dense": "q"}, "terms": {"final": lin(&["e_cos"]), "dense": "qt"}}},
        "folds": {"models": {"off": {"query": [], "terms": []}, "on": {"query": [], "terms": []}}, "of": {}},
        "analyzer": compiled_analyzer(),
        "switch": {"timeout_ms": 700, "cooldown_ms": 5000, "on_timeout_ms": 10000, "min_vector_share": 0.8},
        "vectors": {"dim": DIM},
        "probes": [{"text": t, "tokens": toks, "tokens_tri_pair": tokenize(t, true, true), "hashes": toks.iter().map(|x| fnv1a32(x)).collect::<Vec<_>>()}],
    })
    .to_string()
}

fn drop_fusion_prefix(url: &str, prefix: &str) {
    let mut con = redis::Client::open(url).unwrap().get_connection().unwrap();
    let _: redis::RedisResult<()> = redis::cmd("FT.DROPINDEX").arg(format!("{prefix}idx")).query(&mut con);
    let keys: Vec<String> = redis::cmd("KEYS").arg(format!("{prefix}*")).query(&mut con).unwrap();
    if !keys.is_empty() {
        let _: () = redis::cmd("DEL").arg(keys).query(&mut con).unwrap();
    }
}

#[test]
fn fusion_without_an_index_is_skipped_with_a_message() {
    let Some((url, _)) = test_redis() else { return };
    let prefix = format!("ksf-evalskip-{}:", std::process::id());
    let env = [("KS_REDIS_URL", url.as_str())];
    let base = ["eval", "--golden", s(golden()), "--data", s(pool()), "--backend", "file", "--fusion-prefix", prefix.as_str()];
    for engine in ["fusion", "both"] {
        let mut a = base.to_vec();
        a.extend(["--engine", engine]);
        let o = ks(&a, &env);
        assert_eq!(o.status.code(), Some(0), "{engine}: {}{}", out(&o), err(&o));
        let e = err(&o);
        assert!(e.contains("fusion skipped") && e.contains(&prefix) && e.contains("ks fusion build"), "{engine}: {e}");
        if engine == "both" {
            assert!(out(&o).contains("recall@10"), "the lexical report is still printed:\n{}", out(&o));
        }
    }
    let mut a = base.to_vec();
    a.extend(["--engine", "fusion", "--format", "json"]);
    let v: Value = serde_json::from_slice(&ks(&a, &env).stdout).unwrap();
    assert_eq!((v["engine"].clone(), v["skipped"].is_string()), (json!("fusion"), true), "{v}");
    // a skipped engine is not a pass against a baseline
    a.extend(["--baseline", s(baseline())]);
    let o = ks(&a, &env);
    assert!(o.status.success() && err(&o).contains("baseline was not compared"), "{}", err(&o));
}

#[test]
fn fusion_and_lexical_are_compared_on_the_same_golden_set() {
    let Some((url, _)) = test_redis() else { return };
    let dir = tmp("fusion");
    fs::write(dir.join("model.json"), toy_model()).unwrap();
    let prefix = format!("ksf-evaltest-{}:", std::process::id());
    let env = [("KS_REDIS_URL", url.as_str())];
    let vocab = pool().join("vocab/terms.json");
    let o = ks(&["fusion", "build", "--data", s(pool()), "--vocab", s(&vocab), "--model", s(&dir.join("model.json")), "--prefix", &prefix], &env);
    assert!(o.status.success(), "{}", err(&o));
    let run = |extra: &[&str]| {
        let mut a = vec!["eval", "--golden", s(golden()), "--data", s(pool()), "--backend", "file", "--fusion-prefix", prefix.as_str(), "--fusion-switch", "off"];
        a.extend_from_slice(extra);
        ks(&a, &env)
    };
    let o = run(&["--engine", "fusion", "--format", "json"]);
    assert!(o.status.success(), "{}", err(&o));
    let f: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(f["engine"], "fusion");
    assert_eq!(f["golden"]["sha256"], report(&[])["golden"]["sha256"], "the same golden file");
    assert_eq!(f["detail"]["prefix"], json!(prefix));
    assert_eq!(f["queries"].as_array().unwrap().len(), report(&[])["queries"].as_array().unwrap().len());
    assert!(f["macro"]["ndcg@10"].as_f64().unwrap() > 0.0, "{}", f["macro"]);
    // a lexical baseline is not a fusion baseline
    let o = run(&["--engine", "fusion", "--baseline", s(baseline())]);
    assert_eq!(o.status.code(), Some(2));
    assert!(err(&o).contains("engine"), "{}", err(&o));
    // both: the two reports and their comparison
    let o = run(&["--engine", "both"]);
    assert!(o.status.success(), "{}", err(&o));
    let t = out(&o);
    assert!(t.contains("lexical against fusion") || t.contains("fusion against lexical"), "{t}");
    let o = run(&["--engine", "both", "--format", "json"]);
    let both: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!((both["lexical"]["engine"].clone(), both["fusion"]["engine"].clone()), (json!("lexical"), json!("fusion")));
    assert_eq!(run(&["--engine", "both", "--baseline", s(baseline())]).status.code(), Some(2), "a baseline gates one engine, not both");
    drop_fusion_prefix(&url, &prefix);
}
