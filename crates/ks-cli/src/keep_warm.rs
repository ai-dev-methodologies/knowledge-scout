//! `ks mcp serve --http … --keep-warm <minutes>`: a thread that reads what a search uses, so that a host that takes idle
//! memory back from a virtual server does not make the next search wait for it.
//!
//! It shares nothing with the searches: a Redis connection of its own for each round, and an embedding client of its own
//! that knows no circuit breaker (`fusion::switch`), so a round can neither open the breaker nor be stopped by it. The
//! rounds run one after another on one thread, which ends with the process. Whatever fails is part of the one line a round
//! writes to stderr; the next round tries again.
//!
//! A round makes one embedding call, checks the files as every search does (`Fingerprints`), goes over the vocabulary in
//! memory, and reads the index in Redis (`Index::warm`). Not covered: the passage table the searches keep in this process.
//! It lives behind the mutex of their connection, and waiting for that would make a search wait for the round.
use anyhow::Result;
use ks_core::collect::md_paths;
use ks_core::fusion::embed::Embedder;
use ks_core::index::{env_url_and_prefix, Fingerprints, Index};
use ks_core::passages::env_embedder;
use ks_core::vocab::Vocab;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How long the embedding server may take. Ten times what a search gives it: waking it up is what a round is for.
const EMBED_LIMIT: Duration = Duration::from_secs(30);
/// About as long as a real question.
const QUESTION: &str = "How do I keep the first search after a long pause as fast as the ones that follow it?";

/// What a round reads.
struct Warm {
    embed: Option<Arc<dyn Embedder>>,
    url: String,
    prefix: String,
    data: PathBuf,
    vocab_file: PathBuf,
    vocab: Arc<Vocab>,
}

/// Start the thread: one round now, then one `minutes` after the end of each.
pub fn start(minutes: u32, data: PathBuf, vocab_file: PathBuf, vocab: Arc<Vocab>) -> Result<()> {
    let (url, prefix) = env_url_and_prefix()?;
    let warm = Warm { embed: env_embedder()?.map(|e| Arc::new(e) as Arc<dyn Embedder>), url, prefix, data, vocab_file, vocab };
    let pause = Duration::from_secs(u64::from(minutes) * 60);
    let run = move || warm.rounds(pause);
    if let Err(e) = std::thread::Builder::new().name("keep-warm".into()).spawn(run) {
        eprintln!("ks mcp keep-warm off: no thread ({e})");
    }
    Ok(())
}

impl Warm {
    fn rounds(&self, pause: Duration) {
        loop {
            eprintln!("ks mcp keep-warm {}", self.round());
            std::thread::sleep(pause);
        }
    }

    /// One round, and its log line: what was read, or why not, and how long it took.
    fn round(&self) -> String {
        let t = Instant::now();
        let embedding = match self.embed.as_ref().map(|e| e.embed(&[QUESTION.to_string()], EMBED_LIMIT)) {
            None => "off".to_string(),
            Some(Ok(_)) => "ok".to_string(),
            Some(Err(e)) => format!("failed ({})", short(&e)),
        };
        let files = match self.check_files() {
            Ok(n) => n.to_string(),
            Err(e) => format!("failed ({})", short(&e.to_string())),
        };
        std::hint::black_box(format!("{:?}", self.vocab)); // goes over all of it
        let terms = self.vocab.terms.len();
        let read = match Index::connect(&self.url, &self.prefix).and_then(|mut i| i.warm()) {
            Ok(w) => format!("cards={} pairs={} words={} passages={} vectors={}", w.cards, w.pairs, w.words, w.passages, w.vectors),
            Err(e) => format!("redis=failed ({})", short(&e.to_string())),
        };
        format!("embedding={embedding} files={files} terms={terms} {read} ms={}", t.elapsed().as_millis())
    }

    /// The check of the files that every search makes, and how many cards and long summaries there are.
    fn check_files(&self) -> ks_core::Result<usize> {
        Fingerprints::of_files(&self.vocab_file, &self.data)?;
        let long = self.data.join("long");
        Ok(md_paths(&self.data.join("cards"))?.len() + if long.is_dir() { md_paths(&long)?.len() } else { 0 })
    }
}

/// The first line of an error, at most 160 characters.
fn short(e: &str) -> String {
    e.lines().next().unwrap_or("").chars().take(160).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

    /// Slower than the pause between rounds; every second call fails. Counts the calls and the calls that ran at once.
    #[derive(Default)]
    struct Slow {
        calls: AtomicUsize,
        running: AtomicUsize,
        most: AtomicUsize,
    }
    impl Embedder for Slow {
        fn embed(&self, texts: &[String], limit: Duration) -> Result<Vec<Vec<f32>>, String> {
            assert_eq!((texts.len(), limit), (1, Duration::from_secs(30)));
            self.most.fetch_max(self.running.fetch_add(1, SeqCst) + 1, SeqCst);
            std::thread::sleep(Duration::from_millis(30));
            self.running.fetch_sub(1, SeqCst);
            if self.calls.fetch_add(1, SeqCst) % 2 == 1 {
                return Err(format!("no\nanswer {}", "x".repeat(500)));
            }
            Ok(vec![vec![1.0]])
        }
    }

    /// A round with no Redis and no files to read.
    fn nothing_there(embed: Option<Arc<dyn Embedder>>) -> Warm {
        let vocab = Arc::new(Vocab::from_json(r#"{"version":1,"terms":[]}"#, "t").unwrap());
        Warm { embed, url: "redis://:hunter2@127.0.0.1:1".into(), prefix: "kstest-none:".into(), data: "/nonexistent".into(), vocab_file: "/nonexistent/terms.json".into(), vocab }
    }

    #[test]
    fn rounds_follow_each_other_without_overlap_and_a_failed_one_is_not_the_last() {
        let e = Arc::new(Slow::default());
        let w = nothing_there(Some(e.clone()));
        std::thread::spawn(move || w.rounds(Duration::from_millis(1)));
        let t = Instant::now();
        while e.calls.load(SeqCst) < 5 {
            assert!(t.elapsed() < Duration::from_secs(10), "the rounds stopped after {}", e.calls.load(SeqCst));
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(e.most.load(SeqCst), 1);
    }

    #[test]
    fn a_failure_is_one_short_line_without_the_password() {
        let w = nothing_there(Some(Arc::new(Slow::default())));
        let first = w.round();
        assert!(first.starts_with("embedding=ok files=failed (/nonexistent/terms.json: ") && first.contains(") terms=0 redis=failed (redis: ") && first.contains(") ms="), "{first}");
        let second = w.round();
        assert!(second.starts_with("embedding=failed (no) files=failed ("), "{second}");
        for l in [first, second] {
            assert!(!l.contains('\n') && !l.contains("hunter2") && l.len() < 600, "{l}");
        }
        assert!(nothing_there(None).round().starts_with("embedding=off "));
        assert_eq!(short(&"x".repeat(500)).len(), 160);
    }
}
