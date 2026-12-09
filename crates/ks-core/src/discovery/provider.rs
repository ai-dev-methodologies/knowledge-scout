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

/// The `poll_end` status of a poll that sent nothing (`PollResult::not_sent`). Only built-in providers produce it: from
/// an external provider it is an unknown status, a protocol error.
pub const NOT_SENT: &str = "not_sent";

/// Why a provider cannot poll now. Reads as its note.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skip {
    pub note: String,
    /// A person has to act (a refused key, a state file that cannot be read or written): the cycle reports the
    /// provider as `blocked`, so `ks discover poll` exits 3. Otherwise the skip is quiet (no key yet, a cap, a pause).
    pub needs_person: bool,
}

impl Skip {
    pub fn quiet(note: impl Into<String>) -> Skip {
        Skip { note: note.into(), needs_person: false }
    }
    pub fn person(note: impl Into<String>) -> Skip {
        Skip { note: note.into(), needs_person: true }
    }
}

impl std::ops::Deref for Skip {
    type Target = str;
    fn deref(&self) -> &str {
        &self.note
    }
}

impl std::fmt::Display for Skip {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.note)
    }
}

impl PollResult {
    /// A poll that sent nothing and loaded no page. The cycle treats it as a skip: no poll row, the channel's
    /// statistics untouched, the reserved pages handed on. It stops the provider for the cycle, and with
    /// `needs_person` reports it `blocked`.
    pub fn not_sent(skip: Skip) -> PollResult {
        let stop = if skip.needs_person { Stop::Blocked } else { Stop::RateLimited };
        PollResult { items: vec![], end: Some(PollEnd { pages_used: 0, marker: None, reached_marker: false, status: NOT_SENT.into(), detail: None }), stop: Some((stop, skip.note)) }
    }

    pub fn is_not_sent(&self) -> bool {
        self.items.is_empty() && self.end.as_ref().is_some_and(|e| e.status == NOT_SENT)
    }
}

pub trait Provider {
    /// Why this provider cannot be polled right now (no key, a query cap reached, a pause after a rate limit): the
    /// cycle skips its channels with this note; it takes no budget and penalises no channel. A quiet skip stops
    /// nothing; one that `needs_person` is reported as a `blocked` stop. `None`: go ahead.
    fn unavailable(&mut self) -> Option<Skip> {
        None
    }
    fn poll(&mut self, req: &PollRequest) -> PollResult;
    /// Whether lists come newest first, so the newest item of one poll (the marker) ends the next poll's list. A provider
    /// that ranks otherwise (a search engine ranks by relevance) returns false: its lists are never cut at a marker and
    /// it keeps none; the items seen before are dropped as duplicates.
    fn lists_newest_first(&self) -> bool {
        true
    }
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

/// The stderr a poll keeps: its last 64 KiB (a failed poll reports the last line).
const STDERR_TAIL: usize = 64 << 10;

/// An external provider: `argv` run with the request on stdin. It inherits the environment except variables naming
/// Redis.
///
/// `timeout` bounds the whole poll, reading the output included. The provider runs in its own process group. Once
/// it has exited, whatever of that group is still running (a helper holding its stdout or stderr) is killed; at the
/// timeout the whole group is, and output still open then is dropped. So a poll, and the directory lock it holds,
/// never outlasts the timeout by more than killing and reaping the provider takes.
pub struct ExecProvider {
    pub argv: Vec<String>,
    pub cwd: Option<std::path::PathBuf>,
    pub timeout: std::time::Duration,
}

/// How reading a provider's output ended.
enum Ended {
    /// The provider exited and stdout reached EOF.
    Done,
    /// The timeout passed first.
    Timeout,
    /// More than `MAX_STDOUT` bytes on stdout.
    TooMuch,
}

/// What an external program printed and how it ended.
pub(crate) struct ExecRun {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    /// `None`: killed by a signal.
    pub code: Option<i32>,
}

/// Run `argv` with `input` on stdin, in its own process group, under the timeout and the stdout cap described at
/// [`ExecProvider`]. Shared by the discovery providers and the `ks collect` exec fetchers. `Err` carries the
/// failure detail (cannot start, timeout, too much output, an I/O error).
pub(crate) fn run_exec(argv: &[String], cwd: Option<&std::path::Path>, timeout: std::time::Duration, input: &[u8]) -> Result<ExecRun, String> {
    use std::io::Write;
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};
    let Some((prog, args)) = argv.split_first() else { return Err("empty exec".into()) };
    let mut cmd = Command::new(prog);
    cmd.args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).process_group(0);
    // a provider needs no Redis access, and KS_REDIS_URL carries the password: anything naming Redis stays here
    for (k, _) in std::env::vars_os() {
        if k.to_string_lossy().to_ascii_uppercase().contains("REDIS") {
            cmd.env_remove(k);
        }
    }
    if let Some(d) = cwd {
        cmd.current_dir(d);
    }
    let deadline = std::time::Instant::now() + timeout;
    let mut child = cmd.spawn().map_err(|e| format!("cannot start {prog}: {e}"))?;
    // the request is a few hundred bytes: it fits the pipe buffer, so writing before reading cannot block. A
    // provider that exits without reading it closes the pipe (EPIPE), which is not an error here.
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(input);
    }
    let (mut stdout, mut stderr) = (vec![], vec![]);
    let out = child.stdout.take().expect("piped");
    let err = child.stderr.take().expect("piped");
    let ended = read_output(child.id() as i32, out, err, deadline, &mut stdout, &mut stderr);
    // the pipes are closed by now. The provider is not reaped yet, so its process group id still names its group:
    // kill what is left of the group, then reap the provider
    unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
    if !matches!(ended, Ok(Ended::Done)) {
        let _ = child.kill();
    }
    let status = child.wait();
    let status = match (ended, status) {
        (Ok(Ended::Done), Ok(s)) => s,
        (Ok(Ended::Timeout), _) => return Err(format!("timeout after {} s", timeout.as_secs())),
        (Ok(Ended::TooMuch), _) => return Err(format!("protocol: more than {MAX_STDOUT} bytes on stdout")),
        (Err(e), _) | (_, Err(e)) => return Err(format!("running {prog}: {e}")),
    };
    Ok(ExecRun { stdout, stderr, code: status.code() })
}

/// The last non-empty stderr line, cut to 300 characters.
pub(crate) fn stderr_last(stderr: &[u8]) -> Option<String> {
    String::from_utf8_lossy(stderr).lines().rev().find(|l| !l.trim().is_empty()).map(|l| l.chars().take(300).collect())
}

impl Provider for ExecProvider {
    fn poll(&mut self, req: &PollRequest) -> PollResult {
        let input = format!("{}\n", serde_json::to_string(req).expect("request serializes"));
        let run = match run_exec(&self.argv, self.cwd.as_deref(), self.timeout, input.as_bytes()) {
            Ok(r) => r,
            Err(d) => return failed(d),
        };
        let Ok(text) = String::from_utf8(run.stdout) else { return failed("protocol: stdout is not UTF-8".into()) };
        let mut r = parse_output(&text, run.code);
        if let Some((Stop::Failed, detail)) = &mut r.stop {
            if let Some(last) = stderr_last(&run.stderr) {
                detail.push_str(&format!("; stderr: {last}"));
            }
        }
        r
    }
}

/// Whether process `pid` (a child) has exited, without reaping it: until it is reaped its pid, and so its process
/// group id, cannot name another process.
fn exited(pid: i32) -> std::io::Result<bool> {
    loop {
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        let r = unsafe { libc::waitid(libc::P_PID, pid as libc::id_t, &mut info, libc::WEXITED | libc::WNOHANG | libc::WNOWAIT) };
        if r == 0 {
            #[cfg(any(target_os = "linux", target_os = "android"))]
            let who = unsafe { info.si_pid() };
            #[cfg(not(any(target_os = "linux", target_os = "android")))]
            let who = info.si_pid;
            return Ok(who != 0);
        }
        let e = std::io::Error::last_os_error();
        if e.kind() != std::io::ErrorKind::Interrupted {
            return Err(e);
        }
    }
}

/// Read stdout (all of it) and stderr (its last `STDERR_TAIL` bytes) until the provider `pid` has exited and stdout
/// is at EOF or drained (nothing more to read once it exited), or until `deadline`. Both pipes are drained the whole time, so a provider never blocks on a full pipe
/// or writes into a closed one. When the provider exits, its process group is killed: a helper it left behind cannot
/// keep the pipes open.
fn read_output(pid: i32, out: std::process::ChildStdout, err: std::process::ChildStderr, deadline: std::time::Instant, stdout: &mut Vec<u8>, stderr: &mut Vec<u8>) -> std::io::Result<Ended> {
    use std::io::Read;
    use std::os::unix::io::AsRawFd;
    let (out_fd, err_fd) = (out.as_raw_fd(), err.as_raw_fd());
    let (mut out, mut err) = (Some(out), Some(err));
    let mut gone = false;
    let mut buf = vec![0u8; 64 << 10];
    loop {
        if !gone && exited(pid)? {
            gone = true;
            unsafe { libc::kill(-pid, libc::SIGKILL) };
        }
        if gone && out.is_none() && err.is_none() {
            return Ok(Ended::Done);
        }
        let now = std::time::Instant::now();
        if now >= deadline {
            // the output is complete once the provider exited and stdout reached EOF; a stderr still held open (by a
            // process that left the group) does not change that
            return Ok(if gone && out.is_none() { Ended::Done } else { Ended::Timeout });
        }
        let wait_ms = (deadline - now).as_millis().clamp(1, 20) as libc::c_int;
        let mut fds: Vec<libc::pollfd> = [(out.is_some(), out_fd), (err.is_some(), err_fd)].iter().filter(|p| p.0).map(|p| libc::pollfd { fd: p.1, events: libc::POLLIN, revents: 0 }).collect();
        if fds.is_empty() {
            // both pipes closed and the provider still running: wait for it to exit
            std::thread::sleep(std::time::Duration::from_millis(wait_ms as u64));
            continue;
        }
        let ready = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, wait_ms) };
        if ready < 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(e);
        }
        if ready == 0 && gone {
            // the provider has exited, so everything it wrote is already in the pipes, and they are drained: a helper
            // that left the process group and still holds a pipe open cannot hold the result back until the timeout
            return Ok(Ended::Done);
        }
        for f in fds.iter().filter(|f| f.revents != 0) {
            // poll said readable or hung up: one read returns what is there without blocking, 0 at EOF
            let got = if f.fd == out_fd { out.as_mut().map(|p| p.read(&mut buf)) } else { err.as_mut().map(|p| p.read(&mut buf)) };
            let n = match got {
                Some(Ok(n)) => n,
                Some(Err(e)) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Some(Err(e)) => return Err(e),
                None => continue,
            };
            if f.fd == out_fd {
                if n == 0 {
                    out = None;
                } else {
                    stdout.extend_from_slice(&buf[..n]);
                    if stdout.len() as u64 > MAX_STDOUT {
                        return Ok(Ended::TooMuch);
                    }
                }
            } else if n == 0 {
                err = None;
            } else {
                stderr.extend_from_slice(&buf[..n]);
                if stderr.len() > 2 * STDERR_TAIL {
                    stderr.drain(..stderr.len() - STDERR_TAIL);
                }
            }
        }
    }
}
