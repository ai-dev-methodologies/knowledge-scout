mod browser;
mod collect;
mod discover;
mod eval;
mod fusion;
mod http;
mod keep_warm;
mod mcp;

use anyhow::{bail, Context, Result};
use clap::{Args, Parser, Subcommand, ValueEnum};
use ks_core::auth::{KeyStore, Role};
use ks_core::card::{card_id, card_key_of, parse_kit_line, Card, Scope};
use ks_core::collect::{collect, md_paths, parse_queries};
use ks_core::index::{Application, Fingerprints, Index};
use ks_core::normalize::js_trim;
use ks_core::passages::{env_embedder, Meaning, PassageSearch, PassageSet, VectorCache, MIN_VECTOR_SHARE};
use ks_core::period::Policy;
use ks_core::pool::{load_pool, ExcludedKind, Pool};
use ks_core::validate::validate_card;
use ks_core::vocab::Vocab;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

#[derive(Parser)]
#[command(name = "ks", version, about = "knowledge-scout: search a private pool of technical knowledge cards")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Card storage operations
    #[command(subcommand)]
    Card(CardCmd),
    /// Collect ranked candidate cards for each query
    Search(SearchArgs),
    /// Measure search quality on a golden file (recall@k, MRR, nDCG@10, latency); with --baseline, fail when it got worse
    Eval(eval::EvalArgs),
    /// Redis index operations
    #[command(subcommand)]
    Index(IndexCmd),
    /// Fusion ranker (Redis + CPU, switchable CPU embedding) on its own key prefix (default ksf:)
    #[command(subcommand)]
    Fusion(fusion::FusionCmd),
    /// Record how a card was judged for a task (XADD to the application stream), or dump the records
    #[command(args_conflicts_with_subcommands = true)]
    Record(RecordCmd),
    /// MCP server
    #[command(subcommand)]
    Mcp(McpCmd),
    /// API keys for `ks mcp serve --http` (Redis keeps only their SHA-256 and metadata)
    #[command(subcommand)]
    Key(KeyCmd),
    /// Browser daemon for the google-browser engine
    #[command(subcommand)]
    Browser(browser::BrowserCmd),
    /// Sign the browser profile in or out (you sign in yourself in a visible window)
    #[command(subcommand)]
    Auth(browser::AuthCmd),
    /// Bring up the browser window so you can handle an interrupt (CAPTCHA, consent, 2-step prompt)
    Handoff {
        /// AUTH_REQUIRED, AUTH_EXPIRED, CAPTCHA, CONSENT, MFA_PROMPT, BLOCKED, ENGINE_SWITCH or DAEMON_REPLACE
        event: String,
        #[command(flatten)]
        p: browser::ProfileArg,
    },
    /// Re-read the page after you handled an interrupt and hand control back
    Resume {
        #[command(flatten)]
        p: browser::ProfileArg,
    },
    /// Browser daemon state, unresolved interrupt and the last 10 events
    Status {
        #[command(flatten)]
        p: browser::ProfileArg,
    },
    /// Web collection
    #[command(subcommand)]
    Research(browser::ResearchCmd),
    /// Choose what to collect: plan and poll channels, score candidates, review, queue
    #[command(subcommand)]
    Discover(discover::DiscoverCmd),
    /// Fetch what discovery queued: built-in polite HTTPS fetcher (robots.txt, rate limits) or an exec plugin per host
    #[command(subcommand)]
    Collect(collect::CollectCmd),
}

#[derive(Subcommand)]
enum IndexCmd {
    /// Build a new Redis index from the cards under <data>/cards that pass validation, verify it and switch to it (the current index serves until then)
    Rebuild(RebuildArgs),
}

#[derive(Subcommand)]
enum McpCmd {
    /// Serve ks_search, ks_get, ks_record and ks_search_web over stdio, or with --http only ks_search and ks_get over stateless HTTP
    Serve(ServeArgs),
}

#[derive(Subcommand)]
enum KeyCmd {
    /// Issue a key. It is printed once (or written to a new 0600 file with --out) and never stored: Redis keeps its SHA-256 and the metadata
    #[command(visible_alias = "create")]
    Issue(IssueArgs),
    /// List the keys' metadata (never a key or its hash)
    List,
    /// Revoke a key by its id; refused from the next request on
    Revoke { id: String },
}

#[derive(Clone, Copy, ValueEnum)]
enum RoleArg {
    /// public cards only, without source fields
    Reader,
    /// every card, full Markdown
    Admin,
    /// every card, full Markdown (the pool's owner)
    Owner,
}

impl RoleArg {
    fn role(self) -> Role {
        match self {
            RoleArg::Reader => Role::Reader,
            RoleArg::Admin => Role::Admin,
            RoleArg::Owner => Role::Owner,
        }
    }
}

#[derive(Args)]
struct IssueArgs {
    #[arg(long, value_enum)]
    role: RoleArg,
    /// What the key is for (kept with the key's metadata on the operator's side)
    #[arg(long, visible_alias = "label")]
    purpose: String,
    /// Who the key is for (kept with the key's metadata on the operator's side)
    #[arg(long, visible_alias = "subject")]
    user: String,
    /// Write the key to this new file (mode 0600; an existing file is refused) instead of printing it
    #[arg(long)]
    out: Option<PathBuf>,
}

#[derive(Clone, Copy, ValueEnum)]
pub(crate) enum Backend {
    Redis,
    /// For tests and cross-checks only; product search requires Redis
    #[value(hide = true)]
    File,
}

#[derive(Args)]
struct RebuildArgs {
    #[arg(long)]
    data: PathBuf,
    /// Vocabulary file the card terms are classified with (use the one `search` and `mcp serve` use); default <data>/vocab/terms.yaml|yml|json
    #[arg(long)]
    vocab: Option<PathBuf>,
    /// Refuse to rebuild (exit 1, nothing written to Redis) when any card file is excluded; by default excluded files are reported and skipped
    #[arg(long)]
    strict: bool,
    /// File that keeps the vectors (bge-m3) of the long-summary passages; missing ones are embedded and added when KS_EMBED_URL names a local server. Default <data>/.cache/passages-bge-m3.vec
    #[arg(long)]
    vectors: Option<PathBuf>,
}

#[derive(Args)]
struct ServeArgs {
    #[arg(long)]
    data: PathBuf,
    /// Vocabulary file; default <data>/vocab/terms.yaml|yml|json
    #[arg(long)]
    vocab: Option<PathBuf>,
    #[arg(long, value_enum, default_value = "redis")]
    backend: Backend,
    /// Serve over stateless Streamable HTTP at <ADDR:PORT> (endpoint /mcp) with only ks_search and ks_get, for callers with a key
    #[arg(long, value_name = "ADDR:PORT")]
    http: Option<String>,
    /// Also accept this Host header (repeat, or comma-separate; empty values are ignored). localhost, 127.0.0.1 and ::1 are always accepted
    #[arg(long, value_name = "HOST", value_delimiter = ',', requires = "http")]
    allowed_host: Vec<String>,
    /// Accept requests with this Origin header (e.g. https://app.example:443); any other Origin is refused
    #[arg(long, value_name = "ORIGIN", requires = "http")]
    allowed_origin: Vec<String>,
    /// The lowest key role served (default reader). A reader-facing pool must hold only `scope: public` cards
    #[arg(long, value_enum, requires = "http")]
    min_role: Option<RoleArg>,
    /// No keys: every request is a reader. Only on a loopback address
    #[arg(long, requires = "http")]
    no_auth: bool,
    /// Read what a search uses (one embedding, the file check, the vocabulary and the index in Redis) at start and again MINUTES after each round. Keeps it in memory on a virtual server whose host takes idle memory back. Off by default
    #[arg(long, value_name = "MINUTES", requires = "http", value_parser = clap::value_parser!(u32).range(1..))]
    keep_warm: Option<u32>,
    /// How many days the cards of each topic stay current (JSON). With it, ks_search marks every candidate with its topic, publication date and period; the order stays. The server does not start when the file cannot be loaded
    #[arg(long, value_name = "FILE")]
    topic_policy: Option<PathBuf>,
}

#[derive(Clone, Copy, ValueEnum)]
enum Verdict {
    #[value(name = "A")]
    A,
    #[value(name = "B")]
    B,
    #[value(name = "C")]
    C,
    #[value(name = "excluded")]
    Excluded,
    #[value(name = "unknown")]
    Unknown,
}

#[derive(Clone, Copy, ValueEnum)]
enum Outcome {
    Success,
    Failed,
    Partial,
}

#[derive(Args)]
struct RecordCmd {
    #[command(subcommand)]
    sub: Option<RecordSub>,
    // Required unless `dump` is given; clap cannot express that on a struct that also holds the subcommand, so `record()` checks.
    #[arg(long)]
    task: Option<String>,
    #[arg(long)]
    card: Option<String>,
    #[arg(long, value_enum)]
    verdict: Option<Verdict>,
    #[arg(long)]
    reason: Option<String>,
    #[arg(long, value_enum)]
    outcome: Option<Outcome>,
}

#[derive(Subcommand)]
enum RecordSub {
    /// Append the records that are not yet in <out>/applications.jsonl (existing lines are never rewritten)
    Dump(DumpArgs),
}

#[derive(Args)]
struct DumpArgs {
    #[arg(long)]
    out: PathBuf,
}

#[derive(Subcommand)]
enum CardCmd {
    /// Convert kit topic .jsonl files (L1 cards only) into <out>/<topic>/<id>.md; cards that break a validation rule are reported and not written
    Import(ImportArgs),
    /// Validate every card under <data>/cards (a card is in Korean or English)
    Validate(ValidateArgs),
    /// Print the card_key and card id a source gets, as JSON {"card_key", "id"}
    Id(IdArgs),
}

#[derive(Clone, Copy, ValueEnum)]
enum ScopeArg {
    Private,
    Team,
    Public,
}

#[derive(Args)]
struct ImportArgs {
    #[arg(long)]
    jsonl_dir: PathBuf,
    /// Vocabulary file (.json, or .yaml/.yml)
    #[arg(long)]
    vocab: PathBuf,
    /// Cards directory, normally <data>/cards
    #[arg(long)]
    out: PathBuf,
    #[arg(long, value_enum, default_value = "private")]
    scope: ScopeArg,
    /// Exit 1 when any card is excluded by the validation gate; by default excluded cards are reported and skipped
    #[arg(long)]
    strict: bool,
}

#[derive(Args)]
struct ValidateArgs {
    #[arg(long)]
    data: PathBuf,
}

#[derive(Args)]
struct IdArgs {
    /// An http(s) URL (normalized: no query, fragment or trailing slash), or else a local path or name, used as `path:<source>`
    #[arg(long)]
    source: String,
}

#[derive(Args)]
struct SearchArgs {
    #[arg(long)]
    data: PathBuf,
    #[arg(long)]
    vocab: PathBuf,
    #[arg(long)]
    queries: PathBuf,
    #[arg(long)]
    out: PathBuf,
    #[arg(long, default_value_t = 40)]
    limit: u64,
    /// Where candidates are fetched from
    #[arg(long, value_enum, default_value = "redis")]
    backend: Backend,
}

fn main() -> ExitCode {
    // `ks` re-executes itself as the per-profile browser daemon (see ks_browser::client::Client::ensure)
    if ks_browser::daemon::is_daemon_invocation() {
        return ExitCode::from(ks_browser::daemon::run_from_env() as u8);
    }
    let cli = Cli::parse();
    let res = match cli.cmd {
        Cmd::Card(CardCmd::Import(a)) => import(a),
        Cmd::Card(CardCmd::Validate(a)) => validate(a),
        Cmd::Card(CardCmd::Id(a)) => card_id_of(a),
        Cmd::Search(a) => search(a),
        Cmd::Eval(a) => eval::run(a),
        Cmd::Index(IndexCmd::Rebuild(a)) => rebuild(a),
        Cmd::Fusion(c) => fusion::run(c),
        Cmd::Record(r) => record(r),
        Cmd::Mcp(McpCmd::Serve(a)) => mcp_serve(a),
        Cmd::Key(c) => key(c),
        Cmd::Browser(c) => browser::browser(c),
        Cmd::Auth(c) => browser::auth(c),
        Cmd::Handoff { event, p } => browser::handoff(event, p),
        Cmd::Resume { p } => browser::resume(p),
        Cmd::Status { p } => browser::status(p),
        Cmd::Research(c) => browser::research(c),
        Cmd::Discover(c) => discover::run(c),
        Cmd::Collect(c) => collect::run(c),
    };
    match res {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::from(2)
        }
    }
}

fn print_json(v: &Value) {
    println!("{}", serde_json::to_string_pretty(v).expect("json serializes"));
}

fn safe_topic(t: &str) -> bool {
    !t.is_empty() && t != "." && t != ".." && !t.contains(['/', '\\', '\0'])
}

fn import(a: ImportArgs) -> Result<ExitCode> {
    let vocab = Vocab::load(&a.vocab)?;
    let scope = match a.scope {
        ScopeArg::Private => Scope::Private,
        ScopeArg::Team => Scope::Team,
        ScopeArg::Public => Scope::Public,
    };
    let mut files: Vec<PathBuf> =
        fs::read_dir(&a.jsonl_dir).with_context(|| format!("{}: cannot read directory", a.jsonl_dir.display()))?.map(|e| e.map(|e| e.path())).collect::<std::io::Result<_>>()?;
    files.retain(|p| p.is_file() && p.extension().is_some_and(|x| x == "jsonl") && p.file_name().is_some_and(|n| n != "rejects.jsonl"));
    files.sort();

    // the topic of every card id already under <out>, so a source filed again under another topic is not written twice
    let mut topic_of: HashMap<String, String> = HashMap::new();
    if a.out.is_dir() {
        for p in md_paths(&a.out)? {
            let rel: Vec<_> = p.strip_prefix(&a.out).unwrap_or(&p).iter().collect();
            if let ([topic, _], Some(id)) = (rel.as_slice(), p.file_stem()) {
                topic_of.entry(id.to_string_lossy().into_owned()).or_insert_with(|| topic.to_string_lossy().into_owned());
            }
        }
    }

    let (mut imported, mut skipped_non_l1) = (0usize, 0usize);
    let (mut errors, mut invalid): (Vec<Value>, Vec<Value>) = (vec![], vec![]);
    for f in files {
        let src = fs::read_to_string(&f).with_context(|| format!("{}: cannot read", f.display()))?;
        for (i, line) in src.lines().enumerate() {
            if line.trim().is_empty() {
                continue;
            }
            let v = parse_kit_line(line).with_context(|| format!("{}:{}", f.display(), i + 1))?;
            if v.get("tier").and_then(Value::as_str) != Some("L1") {
                skipped_non_l1 += 1;
                continue;
            }
            let key = v.get("card_key").and_then(Value::as_str).unwrap_or("").to_string();
            let card = match Card::from_kit(&v, &vocab, scope) {
                Ok(c) => c,
                Err(e) => {
                    errors.push(json!({"file": f.display().to_string(), "line": i + 1, "error": e.to_string()}));
                    continue;
                }
            };
            let topic = card.topic.clone().unwrap_or_default();
            if !safe_topic(&topic) {
                errors.push(json!({"file": f.display().to_string(), "line": i + 1, "error": format!("{key}: unsafe or missing topic {topic:?}")}));
                continue;
            }
            // the validation gate: the `ks card validate` rules, and one topic per card id
            let mut rules = validate_card(&card);
            if let Some(other) = topic_of.get(&card.id).filter(|t| **t != topic) {
                rules.push(format!("id: {} is already the id of a card in topic {other}; the same source is not filed under two topics", card.id));
            }
            if !rules.is_empty() {
                invalid.push(json!({"file": f.display().to_string(), "line": i + 1, "card_key": key, "errors": rules}));
                continue;
            }
            match write_card(&a.out.join(&topic), &card).map_err(|e| format!("{key}: {e:#}")) {
                Ok(()) => {
                    topic_of.entry(card.id.clone()).or_insert(topic);
                    imported += 1;
                }
                Err(e) => errors.push(json!({"file": f.display().to_string(), "line": i + 1, "error": e})),
            }
        }
    }
    if !invalid.is_empty() {
        let n = invalid.len();
        let what = if a.strict { "failing because of --strict" } else { "pass --strict to fail instead" };
        eprintln!("ks card import: warning: {n} card{} excluded, listed under \"invalid\" (nothing was written for them); {what}", if n == 1 { "" } else { "s" });
    }
    let failed = !errors.is_empty() || (a.strict && !invalid.is_empty());
    print_json(&json!({"imported": imported, "skipped_non_l1": skipped_non_l1, "invalid": invalid, "errors": errors}));
    Ok(if failed { ExitCode::from(1) } else { ExitCode::SUCCESS })
}

/// Write `<dir>/<id>.md`, leaving an identical existing file untouched (idempotent re-import).
fn write_card(dir: &Path, card: &Card) -> Result<()> {
    fs::create_dir_all(dir).with_context(|| format!("{}: cannot create", dir.display()))?;
    let path = dir.join(format!("{}.md", card.id));
    let md = card.render();
    if fs::read_to_string(&path).is_ok_and(|old| old == md) {
        return Ok(());
    }
    fs::write(&path, md).with_context(|| format!("{}: cannot write", path.display()))
}

/// The excluded files of a pool as JSON: `{"path", "kind", "errors"}` each.
fn excluded_json(pool: &Pool) -> Vec<Value> {
    pool.excluded.iter().map(|e| json!({"path": e.path.display().to_string(), "kind": e.kind, "errors": e.errors})).collect()
}

/// One stderr line: how many card files were excluded, by kind.
fn excluded_summary(pool: &Pool) -> String {
    let kinds = [ExcludedKind::Unreadable, ExcludedKind::Unparsable, ExcludedKind::Invalid, ExcludedKind::Duplicate];
    let by_kind: Vec<String> = kinds
        .iter()
        .map(|k| (k, pool.excluded.iter().filter(|e| e.kind == *k).count()))
        .filter(|(_, n)| *n > 0)
        .map(|(k, n)| format!("{n} {}", serde_json::to_value(k).expect("kind serializes").as_str().unwrap_or_default()))
        .collect();
    let n = pool.excluded.len();
    format!("{n} card {} excluded ({})", if n == 1 { "file" } else { "files" }, by_kind.join(", "))
}

/// Every card file under `<data>/cards` through `pool::load_pool`, the rules `ks index rebuild` and `ks_get` apply: the
/// L1 rules, the id, the location `<topic>/<id>.md`, and one file per card id.
fn validate(a: ValidateArgs) -> Result<ExitCode> {
    let pool = load_pool(&a.data.join("cards"))?;
    let errors = excluded_json(&pool);
    let invalid = errors.len();
    print_json(&json!({"cards": pool.files(), "valid": pool.cards.len(), "invalid": invalid, "errors": errors}));
    Ok(if invalid > 0 { ExitCode::from(1) } else { ExitCode::SUCCESS })
}

/// The card_key `ks card import` gives a source (the kit's rule: the normalized URL, else `path:<source>`) and its id.
/// Surrounding whitespace is dropped first, with the same trim `normalize_url` applies to a URL.
fn card_id_of(a: IdArgs) -> Result<ExitCode> {
    let source = js_trim(&a.source);
    if source.is_empty() {
        bail!("--source must not be empty");
    }
    let card_key = card_key_of(source);
    print_json(&json!({"card_key": card_key, "id": card_id(&card_key)}));
    Ok(ExitCode::SUCCESS)
}

fn search(a: SearchArgs) -> Result<ExitCode> {
    if a.limit < 1 {
        bail!("--limit must be a positive integer");
    }
    let (vocab, vocab_fp) = Vocab::load_with_fingerprint(&a.vocab)?;
    let raw = fs::read_to_string(&a.queries).with_context(|| format!("{}: cannot read queries JSON", a.queries.display()))?;
    let doc: Value = serde_json::from_str(&raw).with_context(|| format!("{}: cannot read queries JSON", a.queries.display()))?;
    let queries = parse_queries(&doc)?;
    let result = match a.backend {
        Backend::File => {
            let mut r = collect(&load_pool(&a.data.join("cards"))?.cards, &vocab, &queries, a.limit as usize);
            r.iter_mut().for_each(|r| r.meaning_search = Some(Meaning::FILE_BACKEND));
            r
        }
        Backend::Redis => {
            let mut idx = Index::from_env()?;
            // fail closed: never search an index built from other vocabulary or card files than the ones in use now
            let now = Fingerprints::with_vocab(vocab_fp, &a.data)?;
            let checked = idx.check_fresh(&now, &rebuild_hint(&a.data, &a.vocab))?;
            let ps = PassageSearch::from_env(&a.data)?;
            idx.search_passages(&checked, &vocab, &queries, a.limit as usize, &ps)?.into_iter().map(|r| r.into_result()).collect()
        }
    };
    if let Some(parent) = a.out.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent).with_context(|| format!("{}: cannot create", parent.display()))?;
    }
    fs::write(&a.out, serde_json::to_string_pretty(&result)? + "\n").with_context(|| format!("{}: cannot write", a.out.display()))?;
    Ok(ExitCode::SUCCESS)
}

fn value_name<T: ValueEnum>(v: T) -> String {
    v.to_possible_value().expect("no skipped variants").get_name().to_string()
}

/// The command that rebuilds the index for these inputs, as shown in the errors of a refused search.
pub(crate) fn rebuild_hint(data: &Path, vocab: &Path) -> String {
    format!("ks index rebuild --data {} --vocab {}", data.display(), vocab.display())
}

/// Validate every card file (`pool::load_pool`) before anything reaches Redis, then build the valid ones into a new
/// index and switch to it (`Index::rebuild_with`). Excluded files are listed under `excluded` and summed up on stderr;
/// they never stop the rebuild unless `--strict` is given, which refuses it and leaves the serving index alone.
fn rebuild(a: RebuildArgs) -> Result<ExitCode> {
    if let Some(p) = a.vectors.as_ref().filter(|p| !p.exists()) {
        if env_embedder()?.is_none() {
            bail!("--vectors {}: no such file; set KS_EMBED_URL to a local embedding server to create it", p.display());
        }
    }
    let (vocab, vocab_fp) = Vocab::load_with_fingerprint(&mcp::vocab_path(&a.data, a.vocab)?)?;
    // fingerprint the files before reading them: a card that changes meanwhile then makes the index read as stale.
    // Excluded files count too, so the index is current for the directory as it is, bad files included.
    let cards_dir = a.data.join("cards");
    let fp = Fingerprints::with_vocab(vocab_fp, &a.data)?;
    let pool = load_pool(&cards_dir)?;
    if !pool.excluded.is_empty() {
        let what = if a.strict { "failing because of --strict" } else { "they are not indexed; pass --strict to fail instead" };
        eprintln!("ks index rebuild: warning: {}, listed under \"excluded\"; {what}", excluded_summary(&pool));
        if a.strict {
            print_json(&json!({"cards": pool.cards.len(), "excluded": excluded_json(&pool)}));
            eprintln!("ks index rebuild: nothing was written to Redis; the index that serves now keeps serving");
            return Ok(ExitCode::from(1));
        }
    }
    let passages = if a.data.join("long").is_dir() { Some(passages(&a.data, a.vectors, &pool)?) } else { None };
    let report = match &passages {
        Some((set, _)) => Index::from_env()?.rebuild_with_passages(&pool.cards, &vocab, Some(&a.data), &fp, set)?,
        None => Index::from_env()?.rebuild_with(&pool.cards, &vocab, Some(&a.data), &fp)?,
    };
    if let Some(e) = &report.cleanup_error {
        eprintln!("ks index rebuild: warning: {e}");
    }
    let mut v = serde_json::to_value(report)?;
    if let Some((set, embedded)) = &passages {
        v["passages"] = json!(set.len());
        v["with_vector"] = json!(set.with_vector());
        v["embedded"] = json!(embedded);
        if !set.is_empty() && !set.meaning() {
            let notice = format!(
                "meaning search is off: {} of {} passages have a vector and at least {:.0}% must; set KS_EMBED_URL to a local embedding server (or name a vector file with --vectors) and run `ks index rebuild` again",
                set.with_vector(),
                set.len(),
                MIN_VECTOR_SHARE * 100.0
            );
            eprintln!("ks index rebuild: {notice}");
            v["notice"] = json!(notice);
        }
    }
    v["excluded"] = json!(excluded_json(&pool));
    print_json(&v);
    Ok(ExitCode::SUCCESS)
}

/// The passages of the pool's long summaries with the vectors kept in the vector file, after embedding the missing ones
/// when `KS_EMBED_URL` is set; and how many were embedded. Embedding tens of thousands of passages takes longer than the
/// rebuild lock lives, so this runs before the rebuild takes it. A failure only leaves passages to be found by words.
fn passages(data: &Path, vectors: Option<PathBuf>, pool: &Pool) -> Result<(PassageSet, usize)> {
    let embedder = env_embedder()?;
    let cache = VectorCache::open(&vectors.unwrap_or_else(|| data.join(".cache/passages-bge-m3.vec")), embedder.is_some())?;
    let mut set = PassageSet::load(data, &pool.cards, cache, embedder.is_some())?;
    let Some(e) = embedder else { return Ok((set, 0)) };
    Index::from_env()?; // fail before the long part when Redis is not reachable
    let mut told = 0;
    let (embedded, failure) = set.embed_missing(&e, &mut |done, of| {
        if done / 1600 > told {
            told = done / 1600;
            eprintln!("ks index rebuild: embedded {done} of {of} passages");
        }
    });
    if let Some(m) = failure {
        eprintln!("ks index rebuild: warning: {} of {} passages have no vector and are found by words only ({m}); the next rebuild tries again", set.len() - set.with_vector(), set.len());
    }
    Ok((set, embedded))
}

fn record(r: RecordCmd) -> Result<ExitCode> {
    if let Some(RecordSub::Dump(d)) = r.sub {
        print_json(&serde_json::to_value(Index::from_env()?.dump_applications(&d.out)?)?);
        return Ok(ExitCode::SUCCESS);
    }
    let need = |v: Option<String>, flag: &str| {
        v.with_context(|| format!("missing required argument {flag}\nUsage: ks record --task <TASK> --card <CARD> --verdict <A|B|C|excluded|unknown> --reason <TEXT> [--outcome <success|failed|partial>]\n       ks record dump --out <DIR>"))
    };
    let app = Application {
        task: need(r.task, "--task")?,
        card: need(r.card, "--card")?,
        verdict: need(r.verdict.map(value_name), "--verdict")?,
        reason: need(r.reason, "--reason")?,
        outcome: r.outcome.map(value_name),
    };
    app.validate()?; // before connecting: a bad record never reaches Redis
    let id = Index::from_env()?.record(&app)?;
    print_json(&json!({"id": id}));
    Ok(ExitCode::SUCCESS)
}

fn mcp_serve(a: ServeArgs) -> Result<ExitCode> {
    let policy = a.topic_policy.as_deref().map(Policy::load).transpose()?;
    match a.http {
        None => mcp::serve(a.data, a.vocab, a.backend, policy)?,
        Some(addr) => {
            let min_role = a.min_role.map_or(Role::Reader, RoleArg::role);
            let opts = http::HttpOpts { addr, allowed_hosts: a.allowed_host, allowed_origins: a.allowed_origin, min_role, no_auth: a.no_auth, keep_warm: a.keep_warm, policy };
            http::serve_http(a.data, a.vocab, a.backend, opts)?
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn key(c: KeyCmd) -> Result<ExitCode> {
    let mut store = KeyStore::from_env()?;
    match c {
        KeyCmd::Issue(a) => {
            // the file first: when it cannot be created, no key is stored
            let mut file = match &a.out {
                Some(p) => {
                    use std::os::unix::fs::OpenOptionsExt;
                    let f = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(p).map_err(|e| match e.kind() {
                        std::io::ErrorKind::AlreadyExists => anyhow::anyhow!("{}: the file already exists; refusing to overwrite it", p.display()),
                        _ => anyhow::anyhow!("{}: cannot create: {e}", p.display()),
                    })?;
                    Some((p.clone(), f))
                }
                None => None,
            };
            let (meta, key) = match store.issue(a.role.role(), &a.purpose, &a.user, &ks_browser::events::utc_now()) {
                Ok(x) => x,
                Err(e) => {
                    if let Some((p, _)) = &file {
                        let _ = fs::remove_file(p);
                    }
                    return Err(e.into());
                }
            };
            let mut v = meta.to_json();
            match file.as_mut() {
                Some((p, f)) => {
                    use std::io::Write;
                    if let Err(e) = f.write_all(format!("{key}\n").as_bytes()).and_then(|()| f.sync_all()) {
                        // never delivered: revoke it rather than leave a live key nobody has
                        let _ = store.revoke(&meta.id, &ks_browser::events::utc_now());
                        let _ = fs::remove_file(&*p);
                        bail!("{}: cannot write the key ({e}); key {} was revoked", p.display(), meta.id);
                    }
                    v["out"] = json!(p.display().to_string());
                }
                None => {
                    v["key"] = json!(key);
                    eprintln!("ks key: this key is shown only once and is not stored anywhere (Redis keeps its SHA-256); hand it to its user now");
                }
            }
            print_json(&v);
        }
        KeyCmd::List => print_json(&Value::Array(store.list()?.iter().map(|m| m.to_json()).collect())),
        KeyCmd::Revoke { id } => {
            if !store.revoke(&id, &ks_browser::events::utc_now())? {
                bail!("no key with id {id}");
            }
            print_json(&json!({"id": id, "revoked": true}));
        }
    }
    Ok(ExitCode::SUCCESS)
}
