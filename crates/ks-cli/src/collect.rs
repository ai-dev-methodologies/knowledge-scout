//! `ks collect`: fetch the articles `ks discover` queued (design §12). Output is JSON. Exit codes: 0 ok, 2 error,
//! 3 some rows were left for a later run (a host deferred, backed off or capped, a signed-out plugin; see `stopped`).
use anyhow::{Context, Result};
use clap::{Args, Subcommand};
use ks_core::discovery::clock::format_ts;
use ks_core::discovery::config::DiscoveryConfig;
use ks_core::discovery::store::{latest_by_id, read_jsonl, Dir, QueueRow};
use ks_core::fetch::engine::{self, adhoc_row, CollectLock, Collector};
use ks_core::fetch::{Clock, SystemClock};
use std::path::PathBuf;
use std::process::ExitCode;
use std::rc::Rc;

#[derive(Args)]
pub struct DirArg {
    /// The discovery directory (discovery.yaml with an optional collect: section, queue.jsonl, fetch-events.jsonl)
    #[arg(long)]
    dir: PathBuf,
}

#[derive(Subcommand)]
pub enum CollectCmd {
    /// Fetch pending queue rows, highest priority first, through the host rules and the rate limiter
    Run {
        #[command(flatten)]
        d: DirArg,
        /// Fetch at most this many rows
        #[arg(long)]
        max: Option<usize>,
        /// Only list what would be fetched and by which fetcher; no request, no file, no event
        #[arg(long)]
        dry_run: bool,
    },
    /// Fetch one URL now (through the limiter, robots.txt and the host rules); records its event like a run
    Fetch {
        url: String,
        #[command(flatten)]
        d: DirArg,
    },
    /// Pending count, queue and event counts, and each host's limiter state
    Status(DirArg),
}

fn print_json<T: serde::Serialize>(v: &T) {
    println!("{}", serde_json::to_string_pretty(v).expect("json serializes"));
}

pub fn run(cmd: CollectCmd) -> Result<ExitCode> {
    match cmd {
        CollectCmd::Run { d, max, dry_run } => collect_run(&d, max, dry_run),
        CollectCmd::Fetch { url, d } => collect_fetch(&d, &url),
        CollectCmd::Status(d) => {
            print_json(&engine::status(&Dir::new(&d.dir), SystemClock.now_ms())?);
            Ok(ExitCode::SUCCESS)
        }
    }
}

fn collect_run(d: &DirArg, max: Option<usize>, dry_run: bool) -> Result<ExitCode> {
    let dir = Dir::new(&d.dir);
    // a dry run changes nothing, so it needs no lock; a real run is the only one in this directory
    let _lock = if dry_run { None } else { Some(CollectLock::acquire(&dir)?) };
    let (cfg, rows, warnings) = engine::load(&dir)?;
    for w in warnings {
        eprintln!("warning: {w}");
    }
    let mut col = Collector::new(&dir, &cfg.collect, Rc::new(SystemClock))?;
    let rep = col.run(&rows, max, dry_run)?;
    print_json(&serde_json::json!({"pending": rows.len(), "dry_run": dry_run, "report": rep}));
    Ok(if rep.stopped.is_some() { ExitCode::from(3) } else { ExitCode::SUCCESS })
}

fn collect_fetch(d: &DirArg, url: &str) -> Result<ExitCode> {
    let dir = Dir::new(&d.dir);
    let _lock = CollectLock::acquire(&dir)?;
    let cfg = DiscoveryConfig::load(&dir.config())?;
    let mut warnings = vec![];
    let queue = latest_by_id(read_jsonl(&dir.queue(), &mut warnings)?, |r: &QueueRow| r.id.clone());
    let clock = Rc::new(SystemClock);
    let row = adhoc_row(&queue, url, &format_ts(clock.now_ms() / 1000))?;
    let mut col = Collector::new(&dir, &cfg.collect, clock)?;
    let (item, stop) = col.collect_one(&row).with_context(|| format!("{url}: recording the result"))?;
    print_json(&item);
    Ok(if stop.is_some() { ExitCode::from(3) } else { ExitCode::SUCCESS })
}
