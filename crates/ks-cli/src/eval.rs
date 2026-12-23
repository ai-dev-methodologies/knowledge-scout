//! `ks eval`: score the search against a golden file (recall@k, MRR, nDCG@10, latency) and, with `--baseline`, fail when
//! a macro metric fell. The metrics, the golden format and the comparison are `ks_core::eval`; this file runs the engines.
//! The lexical engine is `ks search` (Redis, or the file backend for tests); `--engine fusion|both` runs `ks fusion`'s
//! ranker over an index that already exists and skips itself, loudly, when there is none.
use crate::Backend;
use anyhow::{anyhow, bail, Context, Result};
use clap::{Args, ValueEnum};
use ks_core::card::Card;
use ks_core::collect::collect;
use ks_core::eval::{build_report, compare, parse_golden, render_comparison, render_markdown, render_report, render_side_by_side, Golden, Report, RunQuery, MIN_DEPTH, SCHEMA, VERSION};
use ks_core::fusion::embed::{Embedder, HttpEmbedder, NoEmbedder};
use ks_core::fusion::model::DIM;
use ks_core::fusion::redis::{check_prefix_with, connect, inspect, Searcher, DEFAULT_PREFIX};
use ks_core::fusion::switch::{Mode, Switch, SystemClock};
use ks_core::index::{cards_fingerprint, env_url_and_prefix, Fingerprints, Index};
use ks_core::passages::PassageSearch;
use ks_core::pool::load_pool;
use ks_core::vocab::Vocab;
use serde_json::json;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Instant;

#[derive(Clone, Copy, ValueEnum, PartialEq)]
enum Format {
    Text,
    Json,
    /// tables, without latency (what examples/sample-data/BASELINE.md is)
    Markdown,
}

#[derive(Clone, Copy, ValueEnum, PartialEq)]
enum EngineArg {
    /// `ks search`
    Lexical,
    /// `ks fusion search` over an existing fusion index (skipped when there is none)
    Fusion,
    /// both, then the two side by side
    Both,
}

#[derive(Args)]
pub struct EvalArgs {
    /// Golden queries: the `ks search --queries` file with `expect` (card ids), and optionally `partial` and `type`, per query
    #[arg(long)]
    golden: PathBuf,
    /// Data directory: its cards/ are the pool the golden file's card ids refer to
    #[arg(long)]
    data: PathBuf,
    /// Vocabulary file; default <data>/vocab/terms.yaml|yml|json
    #[arg(long)]
    vocab: Option<PathBuf>,
    /// recall@k cutoff (1 to 400). nDCG is always @10; MRR is read over the top max(k, 40)
    #[arg(long, default_value_t = 10)]
    k: usize,
    #[arg(long, value_enum, default_value = "text")]
    format: Format,
    /// An earlier `--format json` report: exit 1 when a macro metric is lower than in it by more than --tolerance, after listing the queries that got worse
    #[arg(long)]
    baseline: Option<PathBuf>,
    /// The largest fall of a macro metric (absolute, 0 to 1) that still passes
    #[arg(long, default_value_t = 0.02)]
    tolerance: f64,
    #[arg(long, value_enum, default_value = "lexical")]
    engine: EngineArg,
    /// Where the lexical engine searches. `file` is for tests and cross-checks only
    #[arg(long, value_enum, default_value = "redis", hide_possible_values = true)]
    backend: Backend,
    /// Key prefix of the fusion index (ksf: or ksf-<name>:)
    #[arg(long, default_value = DEFAULT_PREFIX)]
    fusion_prefix: String,
    /// Embedding switch of the fusion engine: auto (embedding while --embed-url answers, lexical otherwise), on, off
    #[arg(long, value_parser = ["auto", "on", "off"], default_value = "auto")]
    fusion_switch: String,
    /// Local llama-server for the fusion engine's query embedding (http://127.0.0.1:<port>)
    #[arg(long)]
    embed_url: Option<String>,
}

enum Fusion {
    Ran(Report),
    Skipped(String),
}

pub fn run(a: EvalArgs) -> Result<ExitCode> {
    if a.k == 0 || a.k > 400 {
        bail!("--k must be between 1 and 400");
    }
    if !(0.0..=1.0).contains(&a.tolerance) {
        bail!("--tolerance must be a number from 0 to 1");
    }
    if a.baseline.is_some() && a.engine == EngineArg::Both {
        bail!("--baseline gates one engine: use --engine lexical or --engine fusion");
    }
    if a.format == Format::Markdown && a.engine == EngineArg::Both {
        bail!("--format markdown shows one engine: use --engine lexical or --engine fusion");
    }
    let text = std::fs::read_to_string(&a.golden).with_context(|| format!("{}: cannot read the golden file", a.golden.display()))?;
    let golden = parse_golden(&text).with_context(|| a.golden.display().to_string())?;
    // the baseline is read before any search, so a bad path fails at once
    let baseline: Option<Report> = match &a.baseline {
        Some(p) => {
            let t = std::fs::read_to_string(p).with_context(|| format!("{}: cannot read the baseline", p.display()))?;
            Some(serde_json::from_str(&t).with_context(|| format!("{}: not a ks eval report (made with --format json)", p.display()))?)
        }
        None => None,
    };
    // the cards `ks search` and `ks index rebuild` serve: files the validation gate excludes are not scored
    let cards = load_pool(&a.data.join("cards"))?.cards;
    check_labels(&golden, &cards, &a)?;
    let depth = a.k.max(MIN_DEPTH);

    match a.engine {
        EngineArg::Lexical => finish(&a, lexical(&a, &golden, &cards, depth)?, baseline.as_ref()),
        EngineArg::Fusion => match fusion(&a, &golden, depth)? {
            Fusion::Ran(r) => finish(&a, r, baseline.as_ref()),
            Fusion::Skipped(why) => {
                eprintln!("ks eval: fusion skipped: {why}");
                if baseline.is_some() {
                    eprintln!("ks eval: the baseline was not compared (nothing was measured)");
                }
                if a.format == Format::Json {
                    crate::print_json(&json!({"schema": SCHEMA, "version": VERSION, "engine": "fusion", "skipped": why}));
                }
                Ok(ExitCode::SUCCESS)
            }
        },
        EngineArg::Both => {
            let lex = lexical(&a, &golden, &cards, depth)?;
            let fus = fusion(&a, &golden, depth)?;
            if let Fusion::Skipped(why) = &fus {
                eprintln!("ks eval: fusion skipped: {why}");
            }
            if a.format == Format::Json {
                let fj = match &fus {
                    Fusion::Ran(r) => serde_json::to_value(r)?,
                    Fusion::Skipped(why) => json!({"engine": "fusion", "skipped": why}),
                };
                crate::print_json(&json!({"lexical": lex, "fusion": fj}));
            } else {
                print!("{}", render_report(&lex));
                if let Fusion::Ran(f) = &fus {
                    print!("\n{}\n{}", render_report(f), render_side_by_side(&lex, f));
                }
            }
            Ok(ExitCode::SUCCESS)
        }
    }
}

/// Print the report, compare it with the baseline when there is one, and pick the exit code (1 for a regression).
fn finish(a: &EvalArgs, report: Report, baseline: Option<&Report>) -> Result<ExitCode> {
    let comparison = baseline.map(|b| compare(b, &report, a.tolerance)).transpose()?;
    let diff = comparison.as_ref().map(render_comparison);
    match a.format {
        Format::Text => {
            print!("{}", render_report(&report));
            if let Some(d) = &diff {
                print!("\n{d}");
            }
        }
        // stdout stays the document alone, so `ks eval --format json > baseline.json` makes a baseline
        Format::Json | Format::Markdown => {
            if a.format == Format::Json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                print!("{}", render_markdown(&report));
            }
            if let Some(d) = &diff {
                eprint!("{d}");
            }
        }
    }
    Ok(if comparison.is_some_and(|c| c.regressed()) { ExitCode::from(1) } else { ExitCode::SUCCESS })
}

/// Every card the golden file labels must be a searchable card of the pool: a label that can never be found would
/// be a permanent miss that no ranking change could fix.
fn check_labels(golden: &Golden, cards: &[Card], a: &EvalArgs) -> Result<()> {
    let ids: HashSet<&str> = cards.iter().filter(|c| c.skip_reason.is_none()).map(|c| c.id.as_str()).collect();
    let missing: Vec<String> = golden.queries.iter().flat_map(|g| g.relevant.keys().filter(|id| !ids.contains(id.as_str())).map(move |id| format!("query {}: card {id}", g.query.qid))).collect();
    if !missing.is_empty() {
        bail!("the golden file labels cards that are not in the pool ({}): {}", a.data.join("cards").display(), missing.join("; "));
    }
    Ok(())
}

fn ms_since(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1000.0
}

fn lexical(a: &EvalArgs, golden: &Golden, cards: &[Card], depth: usize) -> Result<Report> {
    let vocab_path = crate::mcp::vocab_path(&a.data, a.vocab.clone())?;
    let (vocab, vocab_fp) = Vocab::load_with_fingerprint(&vocab_path)?;
    let id_of: HashMap<&str, &str> = cards.iter().map(|c| (c.card_key.as_str(), c.id.as_str())).collect();
    let ids = |r: ks_core::collect::QueryResult| -> Vec<String> {
        r.candidates.iter().map(|c| id_of.get(c.card_key.as_str()).map_or_else(|| ks_core::card::card_id(&c.card_key), |id| (*id).to_string())).collect()
    };
    let mut runs = Vec::with_capacity(golden.queries.len());
    let mut detail = None;
    match a.backend {
        Backend::File => {
            for g in &golden.queries {
                let t = Instant::now();
                let r = collect(cards, &vocab, std::slice::from_ref(&g.query), depth).remove(0);
                runs.push(RunQuery { qid: g.query.qid.clone(), ms: ms_since(t), ranked: ids(r) });
            }
        }
        Backend::Redis => {
            let mut idx = Index::from_env()?;
            // fail closed, as `ks search` does: never score an index built from other cards or vocabulary than these
            let now = Fingerprints::with_vocab(vocab_fp, &a.data)?;
            let checked = idx.check_fresh(&now, &crate::rebuild_hint(&a.data, &vocab_path))?;
            let ps = PassageSearch::from_env(&a.data)?;
            for g in &golden.queries {
                let t = Instant::now();
                let r = idx.search_passages(&checked, &vocab, std::slice::from_ref(&g.query), depth, &ps)?.remove(0).into_result();
                runs.push(RunQuery { qid: g.query.qid.clone(), ms: ms_since(t), ranked: ids(r) });
            }
            if checked.count("passages") > 0 {
                detail = Some(json!({"passages": checked.count("passages"), "with_vector": checked.count("passage_vectors"), "queries_by_meaning": ps.embedded()}));
            }
        }
    }
    let mut report = build_report("lexical", golden, a.k, depth, &runs)?;
    report.detail = detail;
    Ok(report)
}

fn fusion(a: &EvalArgs, golden: &Golden, depth: usize) -> Result<Fusion> {
    let (url, ks_prefix) = env_url_and_prefix()?;
    check_prefix_with(&a.fusion_prefix, Some(&ks_prefix))?;
    let mut con = connect(&url)?;
    // "no index here" and "an index that cannot answer" skip the engine; an unreachable Redis is an error above and below
    if !inspect(&mut con, &a.fusion_prefix)?.fusion_meta {
        return Ok(Fusion::Skipped(format!(
            "no fusion index under {p}; build one with `ks fusion build --data {} --model <model file> --prefix {p}` (no model is shipped with this repository)",
            a.data.display(),
            p = a.fusion_prefix
        )));
    }
    let mut searcher = match Searcher::open(con, &a.fusion_prefix, None) {
        Ok(s) => s,
        Err(e) => return Ok(Fusion::Skipped(e.to_string())),
    };
    if let Err(e) = searcher.check_cards_fp(&cards_fingerprint(&a.data.join("cards"))?) {
        return Ok(Fusion::Skipped(e.to_string()));
    }
    let mode = Mode::parse(&a.fusion_switch)?;
    let embed: Arc<dyn Embedder> = match &a.embed_url {
        Some(u) => Arc::new(HttpEmbedder::new(u).map_err(|m| anyhow!(m))?),
        None => Arc::new(NoEmbedder),
    };
    let sw = Switch::new(mode, &searcher.model.switch, embed, Arc::new(SystemClock::new()), DIM);
    let mut paths: BTreeMap<&str, usize> = BTreeMap::new();
    let mut runs = Vec::with_capacity(golden.queries.len());
    for g in &golden.queries {
        let t = Instant::now();
        let r = searcher.search(&sw, &g.query.query, g.query.terms.as_deref(), depth, false).with_context(|| format!("fusion: query {}", g.query.qid))?;
        let ms = ms_since(t);
        *paths.entry(r.path).or_default() += 1;
        runs.push(RunQuery { qid: g.query.qid.clone(), ms, ranked: r.results.iter().map(|h| h.id.clone()).collect() });
    }
    let mut report = build_report("fusion", golden, a.k, depth, &runs)?;
    report.detail = Some(json!({"prefix": a.fusion_prefix, "model": searcher.model.id, "switch": mode.as_str(), "cards": searcher.n, "vectors": searcher.vectors, "paths": paths}));
    Ok(Fusion::Ran(report))
}
