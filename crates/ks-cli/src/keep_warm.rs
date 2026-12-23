//! `ks mcp serve --http … --keep-warm <minutes>`: a thread that reads what a search uses, so that a host that takes idle
//! memory back from a virtual server does not make the next search wait for it.
//!
//! It shares nothing with the searches: a Redis connection of its own for each round, and an embedding client of its own
//! that knows no circuit breaker (`fusion::switch`), so a round can neither open the breaker nor be stopped by it. The
//! rounds run one after another on one thread, which ends with the process. Whatever fails is part of the one line a round
//! writes to stderr; the next round tries again.
use anyhow::Result;
use ks_core::fusion::embed::Embedder;
use ks_core::index::{env_url_and_prefix, Index};
use ks_core::passages::env_embedder;
use std::time::{Duration, Instant};

/// How long the embedding server may take. Ten times what a search gives it: waking it up is what a round is for.
const EMBED_LIMIT: Duration = Duration::from_secs(30);
/// About as long as a real question.
const QUESTION: &str = "How do I keep the first search after a long pause as fast as the ones that follow it?";

/// Start the thread: one round now, then one `minutes` after the end of each.
pub fn start(minutes: u32) -> Result<()> {
    let (embed, (url, prefix)) = (env_embedder()?, env_url_and_prefix()?);
    let pause = Duration::from_secs(u64::from(minutes) * 60);
    let run = move || rounds(pause, embed.as_ref().map(|e| e as &dyn Embedder), &url, &prefix);
    if let Err(e) = std::thread::Builder::new().name("keep-warm".into()).spawn(run) {
        eprintln!("ks mcp keep-warm off: no thread ({e})");
    }
    Ok(())
}

fn rounds(pause: Duration, embed: Option<&dyn Embedder>, url: &str, prefix: &str) {
    loop {
        eprintln!("ks mcp keep-warm {}", round(embed, url, prefix));
        std::thread::sleep(pause);
    }
}

/// One round, and its log line: what was read, or why not, and how long it took.
fn round(embed: Option<&dyn Embedder>, url: &str, prefix: &str) -> String {
    let t = Instant::now();
    let embedding = match embed.map(|e| e.embed(&[QUESTION.to_string()], EMBED_LIMIT)) {
        None => "off".to_string(),
        Some(Ok(_)) => "ok".to_string(),
        Some(Err(e)) => format!("failed ({})", short(&e)),
    };
    let read = match Index::connect(url, prefix).and_then(|mut i| i.warm()) {
        Ok(w) => format!("cards={} words={} passages={} vectors={}", w.cards, w.words, w.passages, w.vectors),
        Err(e) => format!("redis=failed ({})", short(&e.to_string())),
    };
    format!("embedding={embedding} {read} ms={}", t.elapsed().as_millis())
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

    const DEAD: &str = "redis://:hunter2@127.0.0.1:1";

    #[test]
    fn rounds_follow_each_other_without_overlap_and_a_failed_one_is_not_the_last() {
        let e: &'static Slow = Box::leak(Box::default());
        std::thread::spawn(move || rounds(Duration::from_millis(1), Some(e), DEAD, "kstest-none:"));
        let t = Instant::now();
        while e.calls.load(SeqCst) < 5 {
            assert!(t.elapsed() < Duration::from_secs(10), "the rounds stopped after {}", e.calls.load(SeqCst));
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(e.most.load(SeqCst), 1);
    }

    #[test]
    fn a_failure_is_one_short_line_without_the_password() {
        let e = Slow::default();
        let first = round(Some(&e), DEAD, "kstest-none:");
        assert!(first.starts_with("embedding=ok redis=failed (redis: ") && first.contains(") ms="), "{first}");
        let second = round(Some(&e), DEAD, "kstest-none:");
        assert!(second.starts_with("embedding=failed (no) redis=failed ("), "{second}");
        for l in [first, second] {
            assert!(!l.contains('\n') && !l.contains("hunter2") && l.len() < 400, "{l}");
        }
        assert!(round(None, DEAD, "kstest-none:").starts_with("embedding=off "));
        assert_eq!(short(&"x".repeat(500)).len(), 160);
    }
}
