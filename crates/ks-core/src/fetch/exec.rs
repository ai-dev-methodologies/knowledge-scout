//! The `exec` fetcher: an external program fetches one URL. It reuses the discovery providers' process runner (own
//! process group, timeout kill, stdout cap, no Redis variables).
//!
//! stdin: `{"version":1,"op":"fetch","id","url","topic","out_path"}` (one line). The program writes the article to
//! `out_path` (Markdown with the front matter of docs/collect.md) and prints one JSON line on stdout:
//! `{"type":"result","event":"fetched|failed|noise|login_required|blocked","path"?,"sha256"?,"title"?,"detail"?}`.
//! A `path` must be `out_path` itself (after resolving links and `..`), else the result is `failed`.
//! Exit codes: 0 done (the result says how), 3 resumable stop (rate limit): the run stops using this plugin, the
//! article stays pending; 4 blocked or signed out: the result's event is recorded and the run stops using this plugin. Anything else is a failure.
use super::{FetchRequest, Fetcher, Outcome};
use crate::discovery::provider::{run_exec, stderr_last};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::time::Duration;

pub struct ExecFetcher {
    pub argv: Vec<String>,
    pub cwd: Option<PathBuf>,
    pub timeout: Duration,
}

#[derive(Debug, Deserialize)]
struct ResultLine {
    #[serde(rename = "type")]
    kind: String,
    event: String,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    sha256: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    detail: Option<String>,
}

impl Fetcher for ExecFetcher {
    fn name(&self) -> &str {
        "exec"
    }

    fn fetch(&mut self, req: &FetchRequest) -> Outcome {
        let input = format!("{}\n", json!({"version": 1, "op": "fetch", "id": req.id, "url": req.url, "topic": req.topic, "out_path": req.out_path}));
        let run = match run_exec(&self.argv, self.cwd.as_deref(), self.timeout, input.as_bytes()) {
            Ok(r) => r,
            Err(d) => return Outcome::Failed(format!("exec: {d}")),
        };
        let stderr = stderr_last(&run.stderr).map(|l| format!("; stderr: {l}")).unwrap_or_default();
        let result =
            String::from_utf8(run.stdout).ok().and_then(|s| s.lines().rev().find(|l| !l.trim().is_empty()).and_then(|l| serde_json::from_str::<ResultLine>(l).ok())).filter(|r| r.kind == "result");
        match (run.code, result) {
            (Some(3), r) => Outcome::RateStop { host: None, detail: format!("exec: rate limited{}", r.and_then(|r| r.detail).map(|d| format!(" ({d})")).unwrap_or_default()) },
            (Some(4), r) => {
                let detail = r.as_ref().and_then(|r| r.detail.clone()).unwrap_or_else(|| "blocked or signed out".into());
                match r.map(|r| r.event).as_deref() {
                    Some("login_required") => Outcome::LoginRequired { detail, stop: true },
                    _ => Outcome::Blocked { host: None, detail: format!("exec: {detail}"), forbidden: false },
                }
            }
            (Some(0), Some(r)) => self.outcome(req, r),
            (Some(0), None) => Outcome::Failed(format!("exec: protocol: exit 0 without a result line{stderr}")),
            (Some(c), _) => Outcome::Failed(format!("exec: exit code {c}{stderr}")),
            (None, _) => Outcome::Failed(format!("exec: killed by a signal{stderr}")),
        }
    }
}

impl ExecFetcher {
    fn outcome(&self, req: &FetchRequest, r: ResultLine) -> Outcome {
        let detail = r.detail.clone().unwrap_or_default();
        match r.event.as_str() {
            "fetched" => {
                let path = r.path.as_deref().map(PathBuf::from).unwrap_or_else(|| req.out_path.clone());
                let path = if path.is_absolute() { path } else { self.cwd.clone().unwrap_or_default().join(path) };
                let Ok(bytes) = std::fs::read(&path) else { return Outcome::Failed(format!("exec: reported fetched but {} cannot be read", path.display())) };
                // the plugin may only report the file it was asked to write (no /etc/hosts, no `..` out of <out>)
                let same = matches!((std::fs::canonicalize(&path), std::fs::canonicalize(&req.out_path)), (Ok(a), Ok(b)) if a == b);
                if !same {
                    return Outcome::Failed(format!("exec: reported {} as fetched, which is not the requested out_path {}", path.display(), req.out_path.display()));
                }
                let sha256 = r.sha256.filter(|s| !s.is_empty()).unwrap_or_else(|| hex::encode(Sha256::digest(&bytes)));
                // one line of plain text: no line breaks or control characters reach consumers that build front matter
                let title = r.title.map(|t| t.split(|c: char| c.is_whitespace() || c.is_control()).filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ")).filter(|t| !t.is_empty());
                Outcome::Fetched { path: req.out_path.clone(), sha256, title }
            }
            "failed" => Outcome::Failed(format!("exec: {detail}")),
            "noise" => Outcome::Noise(format!("exec: {detail}")),
            "login_required" => Outcome::LoginRequired { detail, stop: false },
            "blocked" => Outcome::Blocked { host: None, detail: format!("exec: {detail}"), forbidden: false },
            other => Outcome::Failed(format!("exec: protocol: unknown event {other:?}")),
        }
    }
}
