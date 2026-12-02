//! Providers read one channel's list. External providers speak the contract-v1 protocol: one JSON request on stdin,
//! JSONL items and a final `poll_end` on stdout, exit 0 (done), 3 (resumable stop: rate limit) or 4 (blocked or
//! signed out).
use super::store::Marker;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChannelRef {
    pub id: String,
    pub kind: String,
    pub arg: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PollRequest {
    pub version: u32,
    pub op: String,
    pub channel: ChannelRef,
    pub marker: Option<Marker>,
    pub max_pages: u32,
}

/// One listed article, as the list shows it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PollItem {
    pub url: String,
    pub title: String,
    #[serde(default)]
    pub subtitle: Option<String>,
    #[serde(default)]
    pub author: Option<String>,
    #[serde(default)]
    pub publication: Option<String>,
    #[serde(default)]
    pub published_at: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub member_only: Option<bool>,
    #[serde(default)]
    pub snippet: Option<String>,
    #[serde(default)]
    pub reading_time_min: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PollEnd {
    pub pages_used: u32,
    #[serde(default)]
    pub marker: Option<Marker>,
    #[serde(default)]
    pub reached_marker: bool,
    pub status: String,
    #[serde(default)]
    pub detail: Option<String>,
}

/// Why a provider stopped. Any stop ends that provider's polling for the rest of the cycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stop {
    /// Exit 3: resumable (rate limit).
    RateLimited,
    /// Exit 4: blocked or signed out; a person has to act.
    Blocked,
    /// Anything else: a crash, a timeout or a protocol violation.
    Failed,
}

impl Stop {
    pub fn as_str(self) -> &'static str {
        match self {
            Stop::RateLimited => "rate_limited",
            Stop::Blocked => "blocked",
            Stop::Failed => "failed",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct PollResult {
    pub items: Vec<PollItem>,
    pub end: Option<PollEnd>,
    /// `None` when the poll finished normally.
    pub stop: Option<(Stop, String)>,
}

pub trait Provider {
    fn poll(&mut self, req: &PollRequest) -> PollResult;
}

/// The most items one poll may list; a provider that prints more is treated as broken.
pub const MAX_ITEMS: usize = 5_000;
/// The most stdout one poll may print.
pub const MAX_STDOUT: u64 = 16 << 20;

fn failed(detail: String) -> PollResult {
    PollResult { items: vec![], end: None, stop: Some((Stop::Failed, detail)) }
}

/// The stop a `poll_end` status names; `Err` for an unknown status.
fn status_stop(status: &str) -> Result<Option<Stop>, String> {
    match status {
        "ok" => Ok(None),
        "rate_limited" => Ok(Some(Stop::RateLimited)),
        "blocked" | "login_required" => Ok(Some(Stop::Blocked)),
        s => Err(format!("protocol: unknown poll_end status {s:?}")),
    }
}

/// Read a provider's stdout and exit code (`None`: killed by a signal).
///
/// Exit 0 needs a final `poll_end`; exit 3 and 4 keep the items listed before the stop (they are real listings), and
/// when `poll_end` and the exit code disagree the stricter one wins. Anything else (another exit code, a signal, a
/// line that is not an `item` or the one final `poll_end`) is a failed poll that keeps nothing.
pub fn parse_output(stdout: &str, exit: Option<i32>) -> PollResult {
    let by_exit = match exit {
        Some(0) => None,
        Some(3) => Some(Stop::RateLimited),
        Some(4) => Some(Stop::Blocked),
        Some(c) => return failed(format!("exit code {c}")),
        None => return failed("killed by a signal".into()),
    };
    let mut items = vec![];
    let mut end: Option<PollEnd> = None;
    for (i, line) in stdout.split('\n').enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let at = |m: String| failed(format!("protocol: stdout line {}: {m}", i + 1));
        if end.is_some() {
            return at("output after poll_end".into());
        }
        let v: serde_json::Value = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(e) => return at(format!("not JSON ({e})")),
        };
        match v.get("type").and_then(|t| t.as_str()) {
            Some("item") => match serde_json::from_value::<PollItem>(v) {
                Ok(it) => items.push(it),
                Err(e) => return at(format!("bad item ({e})")),
            },
            Some("poll_end") => match serde_json::from_value::<PollEnd>(v) {
                Ok(e) => end = Some(e),
                Err(e) => return at(format!("bad poll_end ({e})")),
            },
            other => return at(format!("unknown type {other:?}")),
        }
        if items.len() > MAX_ITEMS {
            return at(format!("more than {MAX_ITEMS} items"));
        }
    }
    let by_status = match end.as_ref().map(|e| status_stop(&e.status)) {
        Some(Err(e)) => return failed(e),
        Some(Ok(s)) => s,
        None if by_exit.is_none() => return failed("protocol: exit 0 without a poll_end line".into()),
        None => None,
    };
    let rank = |s: Option<Stop>| match s {
        None => 0,
        Some(Stop::RateLimited) => 1,
        Some(_) => 2,
    };
    let stop = if rank(by_status) > rank(by_exit) { by_status } else { by_exit };
    let detail = end.as_ref().and_then(|e| e.detail.clone()).filter(|d| !d.is_empty()).unwrap_or_else(|| format!("exit code {}", exit.unwrap_or(-1)));
    PollResult { items, end, stop: stop.map(|s| (s, detail)) }
}

/// An external provider: `argv` run with the request on stdin, killed (with its process group) after `timeout`. It
/// inherits the environment except variables naming Redis.
pub struct ExecProvider {
    pub argv: Vec<String>,
    pub cwd: Option<std::path::PathBuf>,
    pub timeout: std::time::Duration,
}

impl Provider for ExecProvider {
    fn poll(&mut self, req: &PollRequest) -> PollResult {
        use std::io::{Read, Write};
        use std::os::unix::process::CommandExt;
        use std::process::{Command, Stdio};
        let Some((prog, args)) = self.argv.split_first() else { return failed("empty exec".into()) };
        let mut cmd = Command::new(prog);
        cmd.args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).process_group(0);
        // a provider needs no Redis access, and KS_REDIS_URL carries the password: anything naming Redis stays here
        for (k, _) in std::env::vars_os() {
            if k.to_string_lossy().to_ascii_uppercase().contains("REDIS") {
                cmd.env_remove(k);
            }
        }
        if let Some(d) = &self.cwd {
            cmd.current_dir(d);
        }
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => return failed(format!("cannot start {prog}: {e}")),
        };
        // the request is a few hundred bytes: it fits the pipe buffer, so writing before reading cannot block. A
        // provider that exits without reading it closes the pipe (EPIPE), which is not an error here.
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(format!("{}\n", serde_json::to_string(req).expect("request serializes")).as_bytes());
        }
        let mut out = child.stdout.take().expect("piped");
        let mut err = child.stderr.take().expect("piped");
        let out_t = std::thread::spawn(move || {
            let mut buf = vec![];
            let _ = (&mut out).take(MAX_STDOUT + 1).read_to_end(&mut buf);
            buf
        });
        let err_t = std::thread::spawn(move || {
            let mut buf = vec![];
            let _ = (&mut err).take(64 << 10).read_to_end(&mut buf);
            buf
        });
        let deadline = std::time::Instant::now() + self.timeout;
        let status = loop {
            match child.try_wait() {
                Ok(Some(s)) => break Some(s),
                Ok(None) if std::time::Instant::now() >= deadline => break None,
                Ok(None) => std::thread::sleep(std::time::Duration::from_millis(20)),
                Err(e) => return failed(format!("waiting for {prog}: {e}")),
            }
        };
        let Some(status) = status else {
            // the whole group, so a grandchild cannot keep stdout open and hang the reader
            unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
            let _ = child.wait();
            let _ = (out_t.join(), err_t.join());
            return failed(format!("timeout after {} s", self.timeout.as_secs()));
        };
        let stdout = out_t.join().unwrap_or_default();
        let stderr = err_t.join().unwrap_or_default();
        if stdout.len() as u64 > MAX_STDOUT {
            return failed(format!("protocol: more than {MAX_STDOUT} bytes on stdout"));
        }
        let Ok(text) = String::from_utf8(stdout) else { return failed("protocol: stdout is not UTF-8".into()) };
        let mut r = parse_output(&text, status.code());
        if let Some((Stop::Failed, detail)) = &mut r.stop {
            if let Some(last) = String::from_utf8_lossy(&stderr).lines().rev().find(|l| !l.trim().is_empty()) {
                detail.push_str(&format!("; stderr: {}", last.chars().take(300).collect::<String>()));
            }
        }
        r
    }
}
