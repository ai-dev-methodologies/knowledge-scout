//! `ks discover`: init, plan, poll with an external provider, review, decide, queue and stats.
//!
//! The external provider is this test binary itself. `ks` runs it as `[<this test executable>]` from discovery.yaml
//! with `KS_TEST_FAKE_PROVIDER` set; a function in the binary's init section sees the variable before libtest starts
//! and answers the discovery protocol instead (libtest would otherwise print to stdout, which the protocol owns). So
//! no script or stub file is created, and nothing is run through a shebang.
use serde_json::{json, Value};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

const FAKE: &str = "KS_TEST_FAKE_PROVIDER";
const FAKE_LOG: &str = "KS_TEST_FAKE_PROVIDER_LOG";
const NOW: &str = "2026-12-02T12:00:00Z";

#[used]
#[cfg_attr(any(target_os = "linux", target_os = "android"), link_section = ".init_array")]
#[cfg_attr(target_os = "macos", link_section = "__DATA,__mod_init_func")]
static FAKE_PROVIDER_ENTRY: extern "C" fn() = fake_provider_entry;

extern "C" fn fake_provider_entry() {
    if std::env::var_os(FAKE).is_some() {
        std::process::exit(fake_provider());
    }
}

fn line(v: Value) -> String {
    format!("{v}\n")
}

fn item(url: &str, title: &str) -> Value {
    json!({"type": "item", "url": url, "title": title, "subtitle": null, "author": "Ann", "publication": null, "published_at": "2026-12-01T08:00:00Z", "tags": ["ai"], "member_only": false, "snippet": "", "reading_time_min": 5})
}

/// The provider: lists by channel arg, stopping at the marker like a real incremental provider.
fn fake_provider() -> i32 {
    let mut req = String::new();
    std::io::stdin().read_to_string(&mut req).unwrap();
    if let Some(p) = std::env::var_os(FAKE_LOG) {
        fs::OpenOptions::new().create(true).append(true).open(p).unwrap().write_all(req.as_bytes()).unwrap();
    }
    // the names of any Redis variables the provider was handed (it must get none: they carry the password)
    let redis: Vec<String> = std::env::vars_os().map(|(k, _)| k.to_string_lossy().into_owned()).filter(|k| k.to_ascii_uppercase().contains("REDIS")).collect();
    if let (Some(p), false) = (std::env::var_os(FAKE_LOG), redis.is_empty()) {
        fs::write(format!("{}.redis-env", p.to_string_lossy()), redis.join("\n")).unwrap();
    }
    let req: Value = serde_json::from_str(req.trim()).unwrap();
    let arg = req["channel"]["arg"].as_str().unwrap().to_string();
    let marker = req["marker"]["url"].as_str().map(String::from);
    let end = |status: &str, marker: Value, reached: bool| line(json!({"type": "poll_end", "pages_used": 1, "marker": marker, "reached_marker": reached, "status": status, "detail": ""}));
    let mut out = std::io::stdout();
    let (text, code) = match arg.as_str() {
        "a-rate" => (line(item("https://blog.example.com/rate-1", "Agent memory under rate limits")) + &end("rate_limited", Value::Null, false), 3),
        "a-blocked" => (end("login_required", Value::Null, false), 4),
        "sleep" => {
            std::thread::sleep(std::time::Duration::from_secs(30));
            (String::new(), 0)
        }
        "crash" => ("not json\n".to_string(), 1),
        // a helper the provider leaves behind (a binary, not a script), holding stdout and stderr open; never waited
        // for on purpose: it outlives the provider
        #[allow(clippy::zombie_processes)]
        "orphan" | "orphan-hang" => {
            let helper = std::process::Command::new("/bin/sleep").arg("30").spawn().unwrap();
            if let Some(p) = std::env::var_os(FAKE_LOG) {
                fs::write(format!("{}.helper-pid", p.to_string_lossy()), helper.id().to_string()).unwrap();
            }
            if arg == "orphan-hang" {
                std::thread::sleep(std::time::Duration::from_secs(30));
            }
            (line(item("https://blog.example.com/orphan-1", "Agent memory with a helper left behind")) + &end("ok", Value::Null, false), 0)
        }
        // 400 KB of logging on stderr, as a verbose provider writes
        "chatty" | "chatty-crash" => {
            let mut e = std::io::stderr();
            for _ in 0..400 {
                e.write_all(&[b'x'; 999]).unwrap();
                e.write_all(b"\n").unwrap();
            }
            if arg == "chatty-crash" {
                e.write_all(b"the last words\n").unwrap();
                (String::new(), 1)
            } else {
                (line(item("https://blog.example.com/chatty-1", "Agent memory from a verbose provider")) + &end("ok", Value::Null, false), 0)
            }
        }
        _ => {
            let all = [
                ("https://blog.example.com/new-memory-2", "Long-term memory notes for agents"),
                ("https://blog.example.com/agent-memory-1", "Agent memory and long-term memory for agents"),
                ("https://blog.example.com/vector-db", "A vector database primer"),
                ("https://blog.example.com/bread", "Baking bread at home"),
            ];
            // the first poll (no marker) sees the three older ones; later polls see the new one on top
            let list: Vec<_> = if marker.is_none() { all[1..].to_vec() } else { all.to_vec() };
            let mut text = String::new();
            let mut reached = false;
            for (u, t) in &list {
                if marker.as_deref() == Some(*u) {
                    reached = true;
                    break;
                }
                text += &line(item(u, t));
            }
            (text + &end("ok", json!({"url": list[0].0, "published_at": null}), reached), 0)
        }
    };
    out.write_all(text.as_bytes()).unwrap();
    out.flush().unwrap();
    code
}

static N: AtomicUsize = AtomicUsize::new(0);

struct Tmp(PathBuf);
impl Tmp {
    fn new() -> Tmp {
        let p = std::env::temp_dir().join(format!("ks-discover-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        Tmp(p)
    }
    fn join(&self, s: &str) -> PathBuf {
        self.0.join(s)
    }
}
impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn ks(dir: &Path, args: &[&str], now: &str) -> Output {
    ks_env(dir, args, now, &[])
}
fn ks_env(dir: &Path, args: &[&str], now: &str, env: &[(&str, &str)]) -> Output {
    let mut c = Command::new(env!("CARGO_BIN_EXE_ks"));
    c.arg("discover").args(args).arg("--dir").arg(dir).arg("--now").arg(now);
    for k in ["KS_REDIS_URL", "KS_REDIS_PASSWORD", "KS_REDIS_HOST", "KS_REDIS_PORT", "KS_KEY_PREFIX", "KS_EMBED_URL"] {
        c.env_remove(k);
    }
    c.env(FAKE, "1").env(FAKE_LOG, dir.join("provider-requests.log"));
    // a fake Brave API: the test-only variable is the one way to point brave at it (see test_endpoint)
    match fs::read_to_string(test_endpoint(dir)) {
        Ok(ep) => c.env("KS_TEST_BRAVE_ENDPOINT", ep),
        Err(_) => c.env_remove("KS_TEST_BRAVE_ENDPOINT"),
    };
    c.envs(env.iter().copied());
    c.output().unwrap()
}
/// Where a test writes the fake API's endpoint for `ks` to pass on (next to D, not in it).
fn test_endpoint(dir: &Path) -> PathBuf {
    dir.parent().unwrap().join("test-endpoint")
}
fn out(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}
fn err(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}
fn json_out(o: &Output) -> Value {
    serde_json::from_slice(&o.stdout).unwrap_or_else(|e| panic!("{e}: {} / {}", out(o), err(o)))
}
fn rows(p: &Path) -> Vec<Value> {
    fs::read_to_string(p).unwrap_or_default().lines().filter(|l| !l.trim().is_empty()).map(|l| serde_json::from_str(l).unwrap()).collect()
}

/// A discovery directory whose provider `fake` is this test binary, serving `medium.tag`, and one topic with the
/// given seed channel args.
fn setup(t: &Tmp, args: &[&str], timeout: u64) -> PathBuf {
    let d = t.join("disc");
    fs::create_dir_all(&d).unwrap();
    let exe = std::env::current_exe().unwrap();
    fs::write(d.join("discovery.yaml"), format!("providers:\n  fake:\n    exec: [{:?}]\n    kinds: [medium.tag]\n    timeout_secs: {timeout}\n", exe.display().to_string())).unwrap();
    let channels: String = args.iter().map(|a| format!("      - {{kind: medium.tag, arg: {a}}}\n")).collect();
    fs::write(
        d.join("topics.yaml"),
        format!("topics:\n  - id: mem\n    title: Agent memory\n    keywords:\n      core: [agent memory, long-term memory]\n      adjacent: [vector database]\n    channels:\n{channels}"),
    )
    .unwrap();
    d
}

#[test]
fn init_writes_commented_templates_once_and_plan_reads_them() {
    let t = Tmp::new();
    let d = t.join("new");
    let o = ks(&d, &["init"], NOW);
    assert!(o.status.success(), "{}", err(&o));
    let v = json_out(&o);
    assert_eq!(v["created"], json!(["discovery.yaml", "topics.yaml"]));
    fs::write(d.join("topics.yaml"), "topics: []\n").unwrap();
    let again = json_out(&ks(&d, &["init"], NOW));
    assert_eq!(again["kept"], json!(["discovery.yaml", "topics.yaml"]));
    assert_eq!(fs::read_to_string(d.join("topics.yaml")).unwrap(), "topics: []\n", "init never overwrites");

    let d2 = t.join("planned");
    ks(&d2, &["init"], NOW);
    let o = ks(&d2, &["plan"], NOW);
    assert!(o.status.success(), "{}", err(&o));
    let p = json_out(&o);
    assert_eq!(p["budget"]["discovery_pages"], 360);
    assert!(p["entries"].as_array().unwrap().is_empty(), "a fresh config plans no channel: {p}");
    assert!(!d2.join("channels.jsonl").exists(), "plan is a dry run");
}

#[test]
fn a_fresh_init_polls_nothing_until_the_user_opts_in() {
    let t = Tmp::new();
    let d = t.join("fresh");
    assert!(ks(&d, &["init"], NOW).status.success());
    for f in ["discovery.yaml", "topics.yaml"] {
        let text = fs::read_to_string(d.join(f)).unwrap();
        assert!(!text.lines().any(|l| l.contains("google") && !l.trim_start().starts_with('#')), "{f} enables google");
    }
    let o = ks(&d, &["poll"], NOW);
    assert!(o.status.success(), "{}", err(&o));
    let v = json_out(&o);
    assert!(v.to_string().contains("no provider enabled"), "the report says why nothing ran: {v}");
    assert!(!d.join("provider-requests.log").exists(), "no provider was started");
    assert_eq!(v["pages_used"].as_u64().unwrap_or(0), 0, "{v}");
}

#[test]
fn poll_writes_candidates_and_queue_then_passes_the_marker() {
    let t = Tmp::new();
    let d = setup(&t, &["memory"], 60);
    let o = ks(&d, &["poll"], NOW);
    assert!(o.status.success(), "{}\n{}", out(&o), err(&o));
    let v = json_out(&o);
    assert_eq!((v["accepted"].as_u64(), v["review"].as_u64(), v["rejected"].as_u64()), (Some(1), Some(1), Some(1)), "{v}");
    assert_eq!(rows(&d.join("candidates.jsonl")).len(), 3);
    let q = rows(&d.join("queue.jsonl"));
    assert_eq!(q.len(), 1);
    assert_eq!((q[0]["state"].as_str(), q[0]["url"].as_str()), (Some("pending"), Some("https://blog.example.com/agent-memory-1")));
    assert!(!d.join("ready.jsonl").exists());

    let o = ks(&d, &["poll"], "2026-12-02T18:00:00Z");
    assert!(o.status.success(), "{}", err(&o));
    let reqs: Vec<Value> = fs::read_to_string(d.join("provider-requests.log")).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(reqs.len(), 2);
    assert_eq!(reqs[0]["marker"], Value::Null);
    assert_eq!(reqs[1]["marker"]["url"], "https://blog.example.com/agent-memory-1");
    assert_eq!((reqs[1]["version"].as_u64(), reqs[1]["op"].as_str(), reqs[1]["channel"]["kind"].as_str()), (Some(1), Some("poll"), Some("medium.tag")));
    let cands = rows(&d.join("candidates.jsonl"));
    assert_eq!(cands.len(), 4, "only the article above the marker is new");
    let ch = rows(&d.join("channels.jsonl"));
    let last = ch.last().unwrap();
    assert_eq!((last["polls"].as_u64(), last["new_items"].as_u64()), (Some(2), Some(4)), "{last}");
}

#[test]
fn review_decide_queue_and_stats() {
    let t = Tmp::new();
    let d = setup(&t, &["memory"], 60);
    assert!(ks(&d, &["poll"], NOW).status.success());

    let text = ks(&d, &["review"], NOW);
    assert!(text.status.success(), "{}", err(&text));
    let shown = out(&text);
    assert!(shown.contains("[review]") && shown.contains("A vector database primer"), "{shown}");
    let v = json_out(&ks(&d, &["review", "--format", "json"], NOW));
    let id = v["digest_id"].as_str().unwrap().to_string();
    assert!(shown.contains(&id));
    assert_eq!(rows(&d.join("digests.jsonl")).len(), 1, "the same digest is not stored twice");
    let n = v["items"].as_array().unwrap().iter().find(|i| i["kind"] == "review").unwrap()["n"].as_u64().unwrap();

    let o = ks(&d, &["decide", "--digest", &id, &format!("{n} accept")], NOW);
    assert!(o.status.success(), "{}", err(&o));
    let dec = rows(&d.join("decisions.jsonl"));
    let human = dec.iter().find(|r| r["by"] == "human").unwrap();
    assert_eq!((human["decision"].as_str(), human["digest_id"].as_str()), (Some("accept"), Some(id.as_str())));

    // a bad reply records nothing
    let before = rows(&d.join("decisions.jsonl")).len();
    let bad = ks(&d, &["decide", "--digest", &id, "99 accept"], NOW);
    assert_eq!(bad.status.code(), Some(2), "{}", out(&bad));
    assert!(err(&bad).contains("99"));
    assert_eq!(rows(&d.join("decisions.jsonl")).len(), before);
    assert_eq!(ks(&d, &["decide", "--digest", "d-nope", "1 accept"], NOW).status.code(), Some(2));

    // by id
    let bread = rows(&d.join("candidates.jsonl")).into_iter().find(|c| c["title"] == "Baking bread at home").unwrap();
    let o = ks(&d, &["decide", "--id", bread["id"].as_str().unwrap(), "--accept", "--reason", "actually useful"], NOW);
    assert!(o.status.success(), "{}", err(&o));

    let q = json_out(&ks(&d, &["queue"], NOW));
    let q = q["items"].as_array().unwrap();
    assert_eq!(q.len(), 3);
    assert!(q.windows(2).all(|w| w[0]["priority"].as_f64() >= w[1]["priority"].as_f64()));
    assert_eq!(q[0]["title"], "Agent memory and long-term memory for agents");

    let s = json_out(&ks(&d, &["stats"], NOW));
    assert_eq!(s["discovery_pages"], 1);
    assert_eq!(s["accepted"], 3);
    assert_eq!(s["yield_per_100_pages"], 300.0);
    assert!(s["review_share"].as_f64().unwrap() > 0.0);
    assert!(s["precision"]["tau_hi"].as_f64().is_some());
}

/// A poll killed right after it appended its candidates leaves an accept-band candidate with no decision and no queue
/// row (here the later files are removed to get that state). The next command does not lose it: `queue` lists it,
/// and `review` (which holds the lock) writes the missing rows and shows the review candidate.
#[test]
fn a_poll_killed_after_its_candidates_loses_no_article() {
    let t = Tmp::new();
    let d = setup(&t, &["memory"], 60);
    assert!(ks(&d, &["poll"], NOW).status.success());
    for f in ["decisions.jsonl", "queue.jsonl", "polls.jsonl", "channels.jsonl"] {
        fs::remove_file(d.join(f)).unwrap();
    }
    let q = json_out(&ks(&d, &["queue"], NOW));
    assert_eq!(q["count"], 1, "{q}");
    assert_eq!(q["items"][0]["url"], "https://blog.example.com/agent-memory-1");
    assert!(!d.join("queue.jsonl").exists(), "queue only reads");

    let o = ks(&d, &["review", "--format", "json"], NOW);
    assert!(o.status.success(), "{}", err(&o));
    let v = json_out(&o);
    assert!(v["items"].as_array().unwrap().iter().any(|i| i["kind"] == "review" && i["title"] == "A vector database primer"), "{v}");
    let q = rows(&d.join("queue.jsonl"));
    assert_eq!((q.len(), q[0]["state"].as_str()), (1, Some("pending")), "{q:?}");
    assert_eq!(rows(&d.join("decisions.jsonl")).len(), 2, "the accept and the reject, once each");
    assert_eq!(rows(&d.join("queue.jsonl")).len(), 1, "written once");
    assert!(ks(&d, &["review"], NOW).status.success());
    assert_eq!(rows(&d.join("decisions.jsonl")).len(), 2, "a second command recovers nothing more");
}

#[test]
fn exit_3_stops_that_provider_for_the_cycle_and_keeps_the_marker() {
    let t = Tmp::new();
    let d = setup(&t, &["a-rate", "b-memory"], 60);
    let o = ks(&d, &["poll"], NOW);
    assert!(o.status.success(), "a rate limit is not an error: {}", err(&o));
    let v = json_out(&o);
    assert_eq!(v["stopped"][0]["status"], "rate_limited", "{v}");
    assert_eq!(v["polled"].as_array().unwrap().len(), 1);
    assert!(v["not_polled"].to_string().contains("b-memory"));
    let polls = rows(&d.join("polls.jsonl"));
    assert_eq!((polls.len(), polls[0]["status"].as_str()), (1, Some("rate_limited")));
    // the item listed before the stop is kept; the channel's marker does not move
    assert_eq!(rows(&d.join("candidates.jsonl")).len(), 1);
    assert!(rows(&d.join("channels.jsonl")).iter().all(|c| c["marker"].is_null()));
}

#[test]
fn exit_4_needs_a_person() {
    let t = Tmp::new();
    let d = setup(&t, &["a-blocked", "b-memory"], 60);
    let o = ks(&d, &["poll"], NOW);
    assert_eq!(o.status.code(), Some(3), "{}", err(&o));
    let v = json_out(&o);
    assert_eq!(v["stopped"][0]["status"], "blocked");
    assert_eq!(v["polled"].as_array().unwrap().len(), 1);
    assert!(!d.join("candidates.jsonl").exists() || rows(&d.join("candidates.jsonl")).is_empty());
}

#[test]
fn a_slow_or_broken_provider_fails_its_poll() {
    let t = Tmp::new();
    let d = setup(&t, &["sleep"], 1);
    let start = std::time::Instant::now();
    let v = json_out(&ks(&d, &["poll"], NOW));
    assert!(start.elapsed() < std::time::Duration::from_secs(20), "the timeout killed it");
    assert_eq!(v["stopped"][0]["status"], "failed");
    assert!(v["stopped"][0]["detail"].as_str().unwrap().contains("timeout"), "{v}");

    let t = Tmp::new();
    let d = setup(&t, &["crash"], 60);
    let v = json_out(&ks(&d, &["poll"], NOW));
    assert_eq!(v["stopped"][0]["status"], "failed");
    assert!(v["stopped"][0]["detail"].as_str().unwrap().contains("exit code 1"), "{v}");
}

/// Whether the helper the fake provider left behind is gone (exited, or a zombie waiting to be reaped).
fn helper_gone(d: &Path) -> bool {
    let pid = fs::read_to_string(d.join("provider-requests.log.helper-pid")).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    loop {
        let o = Command::new("ps").args(["-o", "stat=", "-p", pid.trim()]).output().unwrap();
        let stat = String::from_utf8_lossy(&o.stdout).trim().to_string();
        if stat.is_empty() || stat.starts_with('Z') {
            return true;
        }
        if std::time::Instant::now() > deadline {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// The provider exits normally but a helper it started keeps stdout open: the poll does not wait for the helper (it
/// holds the directory lock meanwhile), the helper is killed with the provider's process group, and the items count.
#[test]
fn a_helper_left_holding_the_providers_output_does_not_hold_the_poll() {
    let t = Tmp::new();
    let d = setup(&t, &["orphan"], 5);
    let start = std::time::Instant::now();
    let o = ks(&d, &["poll"], NOW);
    let took = start.elapsed();
    let v = json_out(&o);
    assert!(took < std::time::Duration::from_secs(8), "the poll waited {took:?} for the helper");
    assert_eq!(v["polled"][0]["status"], "ok", "{v}");
    assert_eq!(v["polled"][0]["items"], 1, "{v}");
    assert!(helper_gone(&d), "the helper outlived the poll");
}

/// A provider that times out is killed with its whole process group, so a helper holding its output dies too and
/// the poll ends at the timeout.
#[test]
fn a_provider_timeout_kills_its_whole_process_group() {
    let t = Tmp::new();
    let d = setup(&t, &["orphan-hang"], 1);
    let start = std::time::Instant::now();
    let v = json_out(&ks(&d, &["poll"], NOW));
    let took = start.elapsed();
    assert!(took < std::time::Duration::from_secs(5), "the poll took {took:?} with a 1 s timeout");
    assert_eq!(v["stopped"][0]["status"], "failed", "{v}");
    assert!(v["stopped"][0]["detail"].as_str().unwrap().contains("timeout"), "{v}");
    assert!(helper_gone(&d), "the helper outlived the timeout");
}

/// A provider may log as much as it likes on stderr; a failed poll reports the last stderr line.
#[test]
fn a_chatty_provider_keeps_working_and_its_last_stderr_line_is_reported() {
    let t = Tmp::new();
    let d = setup(&t, &["chatty"], 30);
    let v = json_out(&ks(&d, &["poll"], NOW));
    assert_eq!(v["polled"][0]["status"], "ok", "{v}");
    assert_eq!(v["polled"][0]["items"], 1, "{v}");

    let t = Tmp::new();
    let d = setup(&t, &["chatty-crash"], 30);
    let v = json_out(&ks(&d, &["poll"], NOW));
    let detail = v["stopped"][0]["detail"].as_str().unwrap();
    assert!(detail.contains("exit code 1") && detail.contains("stderr: the last words"), "{v}");
}

/// A collector caught mid-append (or killed) and a ks run killed mid-write leave a last line cut short. Every command
/// keeps working and warns; the next ks write removes the cut-short line from the file ks owns.
#[test]
fn a_line_cut_short_warns_and_stops_no_command() {
    let t = Tmp::new();
    let d = setup(&t, &["memory"], 60);
    assert!(ks(&d, &["poll"], NOW).status.success());
    let mut f = fs::OpenOptions::new().append(true).create(true).open(d.join("fetch-events.jsonl")).unwrap();
    f.write_all(b"{\"id\":\"x\",\"url\":\"https://blog.example").unwrap();
    let mut f = fs::OpenOptions::new().append(true).open(d.join("candidates.jsonl")).unwrap();
    f.write_all(b"{\"id\":\"y\",\"ti").unwrap();
    for cmd in [&["queue"][..], &["stats"], &["plan"], &["review"], &["poll"]] {
        let o = ks(&d, cmd, "2026-12-02T18:00:00Z");
        assert!(o.status.success(), "{cmd:?}: {}", err(&o));
        assert!(err(&o).contains("fetch-events.jsonl: line 1: skipped"), "{cmd:?}: {}", err(&o));
    }
    // the poll wrote candidates: the cut-short line is gone from that file, and every line parses
    let text = fs::read_to_string(d.join("candidates.jsonl")).unwrap();
    assert!(!text.contains("\"ti{"), "{text}");
    assert!(text.ends_with('\n') && rows(&d.join("candidates.jsonl")).len() == 4, "{text}");
}

#[test]
fn a_script_as_provider_exec_is_refused() {
    let t = Tmp::new();
    let d = setup(&t, &["memory"], 60);
    fs::write(d.join("discovery.yaml"), "providers:\n  m:\n    exec: [./medium.py]\n    kinds: [medium.tag]\n").unwrap();
    let o = ks(&d, &["poll"], NOW);
    assert_eq!(o.status.code(), Some(2));
    assert!(err(&o).contains("interpreter"), "{}", err(&o));
}

#[test]
fn a_provider_never_sees_the_redis_secret() {
    let t = Tmp::new();
    let d = setup(&t, &["memory"], 60);
    let o = Command::new(env!("CARGO_BIN_EXE_ks"))
        .args(["discover", "poll", "--now", NOW, "--dir"])
        .arg(&d)
        .env(FAKE, "1")
        .env(FAKE_LOG, d.join("provider-requests.log"))
        .env("KS_REDIS_URL", "redis://:secret@127.0.0.1:1")
        .env("KS_REDIS_PASSWORD", "secret")
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", err(&o));
    assert!(d.join("provider-requests.log").exists(), "the provider ran");
    let leaked = fs::read_to_string(d.join("provider-requests.log.redis-env")).unwrap_or_default();
    assert!(leaked.is_empty(), "the provider saw {leaked}");
}

/// A card that passes `ks card validate` (all L1 fields, at `<data>/cards/mem/<id>.md`), so `ks search` serves it.
fn served_card(url: &str, title: &str) -> ks_core::card::Card {
    let mut c = ks_core::card::Card::new(url);
    c.title = Some(title.into());
    c.topic = Some("mem".into());
    c.evidence_type = Some("tutorial".into());
    c.tech_keywords = vec!["vector-db".into(), "embedding".into(), "retrieval".into()];
    c.problems = vec!["벡터 검색".into(), "기억 저장".into()];
    c.summary = vec!["첫째 줄 요약입니다 열 자 이상.".into(), "둘째 줄 요약입니다 열 자 이상.".into(), "셋째 줄 요약입니다 열 자 이상.".into()];
    c.limits = "한계 설명 한 줄입니다 열 자 이상.".into();
    c.new_terms = c.tech_keywords.clone();
    c
}

#[test]
fn cards_we_have_are_dropped_as_duplicates_and_feed_novelty() {
    let t = Tmp::new();
    let d = setup(&t, &["memory"], 60);
    let data = t.join("data");
    fs::create_dir_all(data.join("cards/mem")).unwrap();
    fs::create_dir_all(data.join("vocab")).unwrap();
    fs::write(data.join("vocab/terms.json"), r#"{"version":1,"terms":[]}"#).unwrap();
    // we already have the bread article as a card (any card file counts as collected), and a served card close to the
    // vector database one
    let mut bread = ks_core::card::Card::new("https://blog.example.com/bread");
    bread.title = Some("Baking bread at home".into());
    let vdb = served_card("https://other.example.com/vdb", "A vector database primer, revisited");
    for c in [bread, vdb] {
        fs::write(data.join(format!("cards/mem/{}.md", c.id)), c.render()).unwrap();
    }
    let cfg = fs::read_to_string(d.join("discovery.yaml")).unwrap();
    fs::write(d.join("discovery.yaml"), format!("{cfg}cards:\n  data: ../data\n  novelty: file\n")).unwrap();

    let v = json_out(&ks(&d, &["poll"], NOW));
    assert_eq!(v["novelty"], "cards (file)", "{v}");
    assert_eq!(v["dropped"]["duplicate: url"], 1, "{v}");
    let cands = rows(&d.join("candidates.jsonl"));
    assert_eq!(cands.len(), 2);
    let vdb = cands.iter().find(|c| c["title"] == "A vector database primer").unwrap();
    assert!(vdb["score"]["N"].as_f64().unwrap() < 0.5, "{vdb}");
    assert!(!vdb["reason"].as_str().unwrap().contains("novelty unavailable"));

    // without cards configured the output says novelty is unavailable
    let t2 = Tmp::new();
    let d2 = setup(&t2, &["memory"], 60);
    let v = json_out(&ks(&d2, &["poll"], NOW));
    assert!(v["novelty"].as_str().unwrap().starts_with("unavailable"), "{v}");
}

/// Novelty compares cards, so a new long summary does not turn it off; a changed card still does.
#[test]
fn novelty_over_the_index_ignores_the_long_summaries() {
    let Some(url) = ks_core::testkit::test_redis_url() else { return };
    let prefix = format!("kstest-disc-long-{}:", std::process::id());
    struct Purge(String, String);
    impl Drop for Purge {
        fn drop(&mut self) {
            if let Ok(mut i) = ks_core::index::Index::connect(&self.0, &self.1) {
                let _ = i.purge();
            }
        }
    }
    let _purge = Purge(url.clone(), prefix.clone());
    let env = [("KS_REDIS_URL", url.as_str()), ("KS_KEY_PREFIX", prefix.as_str())];
    let t = Tmp::new();
    let d = setup(&t, &["memory"], 60);
    let data = t.join("data");
    fs::create_dir_all(data.join("cards/mem")).unwrap();
    fs::create_dir_all(data.join("vocab")).unwrap();
    fs::write(data.join("vocab/terms.json"), r#"{"version":1,"terms":[]}"#).unwrap();
    let card = served_card("https://other.example.com/vdb", "A vector database primer, revisited");
    let file = data.join(format!("cards/mem/{}.md", card.id));
    fs::write(&file, card.render()).unwrap();
    let cfg = fs::read_to_string(d.join("discovery.yaml")).unwrap();
    fs::write(d.join("discovery.yaml"), format!("{cfg}cards:\n  data: ../data\n  novelty: redis\n")).unwrap();
    let o = Command::new(env!("CARGO_BIN_EXE_ks")).args(["index", "rebuild", "--data"]).arg(&data).env_remove("KS_EMBED_URL").envs(env).output().unwrap();
    assert!(o.status.success(), "{}", err(&o));

    fs::create_dir_all(data.join("long").join(&card.id[..2])).unwrap();
    fs::write(data.join("long").join(&card.id[..2]).join(format!("{}.md", card.id)), "---\nschema: long-v1\n---\n\nnew\n").unwrap();
    let v = json_out(&ks_env(&d, &["poll"], NOW, &env));
    assert_eq!(v["novelty"], "index (redis)", "{v}");
    fs::write(&file, card.render() + "\n").unwrap();
    let v = json_out(&ks_env(&d, &["poll"], NOW, &env));
    assert!(v["novelty"].as_str().unwrap().starts_with("unavailable"), "{v}");
}

/// One file under `cards.data` that is not a card is left out with a warning, as the validation gate does; every
/// other card still counts as collected.
#[test]
fn a_file_that_is_not_a_card_is_left_out_with_a_warning() {
    let t = Tmp::new();
    let d = setup(&t, &["memory"], 60);
    let data = t.join("data");
    fs::create_dir_all(data.join("cards/mem")).unwrap();
    fs::write(data.join("cards/mem/junk.md"), "not a card").unwrap();
    let mut bread = ks_core::card::Card::new("https://blog.example.com/bread");
    bread.title = Some("Baking bread at home".into());
    fs::write(data.join(format!("cards/mem/{}.md", bread.id)), bread.render()).unwrap();
    let cfg = fs::read_to_string(d.join("discovery.yaml")).unwrap();
    fs::write(d.join("discovery.yaml"), format!("{cfg}cards:\n  data: ../data\n  novelty: off\n")).unwrap();

    for cmd in [&["stats"][..], &["queue"], &["plan"], &["review"]] {
        let o = ks(&d, cmd, NOW);
        assert!(o.status.success(), "{cmd:?}: {}", err(&o));
        assert!(err(&o).contains("warning") && err(&o).contains("junk.md"), "{cmd:?}: {}", err(&o));
    }
    let o = ks(&d, &["poll"], NOW);
    assert!(o.status.success(), "{}", err(&o));
    assert_eq!(json_out(&o)["dropped"]["duplicate: url"], 1, "the bread card still counts as collected");
}

/// File novelty ranks the cards `ks search --backend file` serves: a card file the validation gate excludes (here it
/// has no topic, so it sits in no topic directory) does not make a new article look already covered.
#[test]
fn novelty_counts_only_the_cards_ks_search_serves() {
    let t = Tmp::new();
    let d = setup(&t, &["memory"], 60);
    let data = t.join("data");
    fs::create_dir_all(data.join("cards/mem")).unwrap();
    fs::create_dir_all(data.join("vocab")).unwrap();
    fs::write(data.join("vocab/terms.json"), r#"{"version":1,"terms":[]}"#).unwrap();
    let mut excluded = ks_core::card::Card::new("https://other.example.com/vdb");
    excluded.title = Some("A vector database primer, revisited".into());
    fs::write(data.join(format!("cards/mem/{}.md", excluded.id)), excluded.render()).unwrap();
    let cfg = fs::read_to_string(d.join("discovery.yaml")).unwrap();
    fs::write(d.join("discovery.yaml"), format!("{cfg}cards:\n  data: ../data\n  novelty: file\n")).unwrap();

    let v = json_out(&ks(&d, &["poll"], NOW));
    assert_eq!(v["novelty"], "cards (file)", "{v}");
    let cands = rows(&d.join("candidates.jsonl"));
    let vdb = cands.iter().find(|c| c["title"] == "A vector database primer").unwrap();
    assert!(vdb["score"]["N"].as_f64().unwrap() >= 0.5, "an excluded card lowered novelty: {vdb}");
}

// ---- API search provider (brave.search) against a fake API on 127.0.0.1 ----

const API_KEY: &str = "BSA-cli-secret-key-777";

/// A fake Brave API: `/res/v1/web/search` answers with `status` and `body` for every request; returns the base URL and
/// the number of requests it saw.
fn fake_api(status: u16, body: String) -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    let hits = std::sync::Arc::new(AtomicUsize::new(0));
    let h2 = hits.clone();
    std::thread::spawn(move || {
        for c in l.incoming() {
            let Ok(mut c) = c else { continue };
            let mut buf = vec![];
            let mut b = [0u8; 1024];
            while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                match c.read(&mut b) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => buf.extend_from_slice(&b[..n]),
                }
            }
            h2.fetch_add(1, Ordering::SeqCst);
            let _ = write!(c, "HTTP/1.1 {status} X\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", body.len());
        }
    });
    (base, hits)
}

fn api_results() -> String {
    json!({"web": {"results": [
        {"title": "Agent memory in practice", "url": "https://blog.example.com/agent-memory-1", "description": "Long-term memory for agents.", "page_age": "2026-12-01T08:00:00", "profile": {"name": "Example Blog"}},
        {"title": "A vector database primer", "url": "https://blog.example.com/vector-db", "description": "Vector database basics."},
        {"title": "Baking bread at home", "url": "https://blog.example.com/bread", "description": "Flour and water."}
    ]}})
    .to_string()
}

/// A D with one `brave.search` channel whose API is `base`; the key file is written with `key_mode` (None: no file).
fn api_setup(t: &Tmp, base: &str, key_mode: Option<u32>) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let d = t.join("disc");
    fs::create_dir_all(&d).unwrap();
    let key = t.join("brave.key");
    if let Some(m) = key_mode {
        fs::write(&key, format!("{API_KEY}\n")).unwrap();
        fs::set_permissions(&key, fs::Permissions::from_mode(m)).unwrap();
    }
    fs::write(
        d.join("discovery.yaml"),
        format!("providers:\n  brave:\n    builtin: brave\n    kinds: [brave.search]\n    api:\n      key_file: {}\n      per_day: 5\n      per_hour: 5\n", key.display()),
    )
    .unwrap();
    fs::write(test_endpoint(&d), format!("{base}/res/v1/web/search")).unwrap();
    fs::write(
        d.join("topics.yaml"),
        "topics:\n  - id: mem\n    title: Agent memory\n    keywords:\n      core: [agent memory, long-term memory]\n      adjacent: [vector database]\n    channels:\n      - {kind: brave.search, arg: \"agent memory\"}\n",
    )
    .unwrap();
    d
}

fn no_key_anywhere(d: &Path, outputs: &[&Output]) {
    for o in outputs {
        assert!(!out(o).contains(API_KEY) && !err(o).contains(API_KEY), "the key is in a command's output");
    }
    for e in fs::read_dir(d).unwrap() {
        let p = e.unwrap().path();
        if p.is_file() {
            assert!(!fs::read_to_string(&p).unwrap_or_default().contains(API_KEY), "{} holds the key", p.display());
        }
    }
}

#[test]
fn a_brave_search_channel_is_polled_through_ks_discover_poll_and_providers_shows_the_state() {
    let t = Tmp::new();
    let (base, hits) = fake_api(200, api_results());
    let d = api_setup(&t, &base, Some(0o600));
    let o = ks(&d, &["poll"], NOW);
    assert!(o.status.success(), "{}\n{}", out(&o), err(&o));
    let v = json_out(&o);
    assert_eq!(v["polled"][0]["provider"], "brave", "{v}");
    assert_eq!((v["polled"][0]["items"].as_u64(), v["polled"][0]["status"].as_str()), (Some(3), Some("ok")));
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    let cands = rows(&d.join("candidates.jsonl"));
    assert_eq!(cands.len(), 3);
    let first = cands.iter().find(|c| c["url"] == "https://blog.example.com/agent-memory-1").unwrap();
    assert_eq!((first["publication"].as_str(), first["published_at"].as_str(), first["author"].as_str()), (Some("Example Blog"), Some("2026-12-01T08:00:00Z"), None), "{first}");
    assert!(rows(&d.join("channels.jsonl")).iter().all(|c| c["marker"].is_null()), "no position marker");

    // the second poll lists the same URLs: all are duplicates
    let o2 = ks(&d, &["poll"], "2026-12-02T18:00:00Z");
    assert!(o2.status.success(), "{}", err(&o2));
    assert_eq!(rows(&d.join("candidates.jsonl")).len(), 3);

    let p = ks(&d, &["providers"], "2026-12-02T18:00:00Z");
    assert!(p.status.success(), "{}", err(&p));
    let pv = json_out(&p);
    let row = &pv["providers"][0];
    assert_eq!((row["provider"].as_str(), row["key_present"].as_bool(), row["used_today"].as_u64(), row["per_day"].as_u64()), (Some("brave"), Some(true), Some(2), Some(5)), "{pv}");
    assert!(row["last_status"].as_str().unwrap().starts_with("ok"));
    assert_eq!(row["endpoint"].as_str(), Some(format!("{base}/res/v1/web/search").as_str()), "the effective endpoint is shown");
    no_key_anywhere(&d, &[&o, &o2, &p]);
}

#[test]
fn without_a_key_the_poll_is_skipped_with_a_note_and_nothing_is_sent() {
    let t = Tmp::new();
    let (base, hits) = fake_api(200, api_results());
    let d = api_setup(&t, &base, None);
    let o = ks(&d, &["poll"], NOW);
    assert!(o.status.success(), "a missing key is not an error: {}", err(&o));
    let v = json_out(&o);
    assert!(v["polled"].as_array().unwrap().is_empty() && v["stopped"].as_array().unwrap().is_empty(), "{v}");
    let note = v["not_polled"].to_string();
    assert!(note.contains("skipped") && note.contains("no key"), "{note}");
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    assert!(rows(&d.join("polls.jsonl")).is_empty(), "a skip is no poll: the channel is not penalised");
    let pv = json_out(&ks(&d, &["providers"], NOW));
    assert_eq!((pv["providers"][0]["key_present"].as_bool(), pv["providers"][0]["key"].as_str()), (Some(false), Some("missing")));
}

#[test]
fn a_key_file_others_can_read_is_skipped_and_never_used() {
    let t = Tmp::new();
    let (base, hits) = fake_api(200, api_results());
    let d = api_setup(&t, &base, Some(0o644));
    let o = ks(&d, &["poll"], NOW);
    assert_eq!(o.status.code(), Some(3), "a refused key needs a person: {}", err(&o));
    let v = json_out(&o);
    assert_eq!(v["stopped"][0]["status"], "blocked", "{v}");
    assert!(out(&o).contains("must be 0600"), "{}", out(&o));
    assert!(rows(&d.join("polls.jsonl")).is_empty(), "nothing was sent: no poll");
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    let p = ks(&d, &["providers"], NOW);
    assert!(out(&p).contains("refused"));
    no_key_anywhere(&d, &[&o, &p]);
}

#[test]
fn a_401_needs_a_person_and_a_429_is_retry_later_without_echoing_the_key() {
    let t = Tmp::new();
    let (base, _) = fake_api(401, json!({"error": {"code": "SUBSCRIPTION_TOKEN_INVALID", "detail": format!("rejected {API_KEY}")}}).to_string());
    let d = api_setup(&t, &base, Some(0o600));
    let o = ks(&d, &["poll"], NOW);
    assert_eq!(o.status.code(), Some(3), "{}", err(&o));
    let v = json_out(&o);
    assert_eq!(v["stopped"][0]["status"], "blocked");
    assert!(v["stopped"][0]["detail"].as_str().unwrap().contains("check the key"), "{v}");
    no_key_anywhere(&d, &[&o]);

    let t2 = Tmp::new();
    let (base2, hits2) = fake_api(429, json!({"error": {"code": "RATE_LIMITED", "status": 429}}).to_string());
    let d2 = api_setup(&t2, &base2, Some(0o600));
    let o = ks(&d2, &["poll"], NOW);
    assert!(o.status.success(), "a rate limit is not an error: {}", err(&o));
    let v = json_out(&o);
    assert_eq!(v["stopped"][0]["status"], "rate_limited");
    assert!(v["stopped"][0]["detail"].as_str().unwrap().contains("retry later"));
    // a poll a moment later is skipped by the pause, no request goes out
    let o2 = ks(&d2, &["poll"], "2026-12-02T12:00:00Z");
    assert!(json_out(&o2)["not_polled"].to_string().contains("retry later"));
    assert_eq!(hits2.load(Ordering::SeqCst), 1);
}

#[test]
fn the_daily_cap_holds_across_runs() {
    let t = Tmp::new();
    let (base, hits) = fake_api(200, api_results());
    let d = api_setup(&t, &base, Some(0o600));
    let y = fs::read_to_string(d.join("discovery.yaml")).unwrap().replace("per_day: 5", "per_day: 1").replace("per_hour: 5", "per_hour: 1");
    fs::write(d.join("discovery.yaml"), y).unwrap();
    assert!(ks(&d, &["poll"], NOW).status.success());
    // a day-later channel is due again, but the hour and day caps decide: same day, 7 hours on
    let o = ks(&d, &["poll"], "2026-12-02T19:00:00Z");
    assert!(o.status.success(), "{}", err(&o));
    assert!(json_out(&o)["not_polled"].to_string().contains("per_day cap reached"), "{}", out(&o));
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}

/// F1: brave without a key next to a working medium provider, on a budget of 3 discovery pages; three brave channels
/// sort first (equal value, channel id order).
fn mixed_setup(t: &Tmp) -> PathBuf {
    let d = t.join("disc");
    fs::create_dir_all(&d).unwrap();
    let exe = std::env::current_exe().unwrap();
    fs::write(
        d.join("discovery.yaml"),
        format!(
            "budget:\n  pages_per_day: 3\n  queue_target: 100\n  discovery_share_min: 1.0\n  discovery_share_max: 1.0\nproviders:\n  fake:\n    exec: [{:?}]\n    kinds: [medium.tag]\n  brave:\n    builtin: brave\n    kinds: [brave.search]\n    api:\n      key_file: {}\n",
            exe.display().to_string(),
            t.join("absent.key").display()
        ),
    )
    .unwrap();
    fs::write(
        d.join("topics.yaml"),
        "topics:\n  - id: mem\n    title: Agent memory\n    keywords:\n      core: [agent memory, long-term memory]\n      adjacent: [vector database]\n    channels:\n      - {kind: brave.search, arg: \"agent memory 1\"}\n      - {kind: brave.search, arg: \"agent memory 2\"}\n      - {kind: brave.search, arg: \"agent memory 3\"}\n      - {kind: medium.tag, arg: agent-memory}\n",
    )
    .unwrap();
    d
}

#[test]
fn an_unavailable_provider_takes_no_budget_and_no_channel_slots() {
    let t = Tmp::new();
    let d = mixed_setup(&t);
    for (i, now) in ["2026-12-02T12:00:00Z", "2026-12-03T12:00:00Z", "2026-12-04T12:00:00Z"].iter().enumerate() {
        let o = ks(&d, &["poll"], now);
        assert!(o.status.success(), "{}", err(&o));
        let v = json_out(&o);
        let polled: Vec<&str> = v["polled"].as_array().unwrap().iter().map(|p| p["provider"].as_str().unwrap()).collect();
        assert_eq!(polled, ["fake"], "run {i}: the medium channel is polled while brave is skipped: {v}");
        assert!(v["not_polled"].to_string().contains("no key"), "run {i}: the skip is still noted: {v}");
    }
    assert_eq!(rows(&d.join("polls.jsonl")).iter().filter(|p| p["provider"] == "brave").count(), 0, "a skip is no poll");
    // --max-channels counts polled channels, not skipped ones
    let t2 = Tmp::new();
    let d2 = mixed_setup(&t2);
    let o = ks(&d2, &["poll", "--max-channels", "1"], NOW);
    assert!(o.status.success(), "{}", err(&o));
    let v = json_out(&o);
    assert_eq!(v["polled"].as_array().unwrap().len(), 1, "{v}");
    assert_eq!(v["polled"][0]["provider"], "fake", "{v}");
    // the dry run shows the same choice
    let p = json_out(&ks(&d2, &["plan"], "2026-12-03T12:00:00Z"));
    let chosen: Vec<&str> = p["entries"].as_array().unwrap().iter().filter(|e| e["chosen"] == true).map(|e| e["kind"].as_str().unwrap()).collect();
    assert_eq!(chosen, ["medium.tag"], "{p}");
}

#[test]
fn a_provider_capped_mid_run_hands_its_pages_to_the_next_channel() {
    use std::os::unix::fs::PermissionsExt;
    let t = Tmp::new();
    let (base, hits) = fake_api(200, api_results());
    let d = mixed_setup(&t);
    fs::write(t.join("absent.key"), format!("{API_KEY}\n")).unwrap();
    fs::set_permissions(t.join("absent.key"), fs::Permissions::from_mode(0o600)).unwrap();
    let y = fs::read_to_string(d.join("discovery.yaml")).unwrap();
    fs::write(d.join("discovery.yaml"), format!("{y}      per_hour: 1\n")).unwrap();
    fs::write(test_endpoint(&d), format!("{base}/res/v1/web/search")).unwrap();
    let o = ks(&d, &["poll"], NOW);
    assert!(o.status.success(), "{}", err(&o));
    let v = json_out(&o);
    let polled: Vec<&str> = v["polled"].as_array().unwrap().iter().map(|p| p["provider"].as_str().unwrap()).collect();
    assert_eq!(polled, ["brave", "fake"], "{v}");
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    assert!(v["not_polled"].to_string().contains("per_hour cap reached"), "{v}");
}

#[test]
fn a_production_config_cannot_send_the_key_to_a_local_port() {
    let t = Tmp::new();
    let (base, hits) = fake_api(200, api_results());
    let d = api_setup(&t, &base, Some(0o600));
    let y = fs::read_to_string(d.join("discovery.yaml")).unwrap();
    fs::write(d.join("discovery.yaml"), format!("collect:\n  allow_http: true\n{y}      endpoint: {base}/res/v1/web/search\n")).unwrap();
    let mut c = Command::new(env!("CARGO_BIN_EXE_ks"));
    c.args(["discover", "poll", "--now", NOW, "--dir"]).arg(&d).env_remove("KS_TEST_BRAVE_ENDPOINT");
    let o = c.output().unwrap();
    assert!(!o.status.success(), "{}", out(&o));
    assert!(err(&o).contains("endpoint"), "{}", err(&o));
    assert_eq!(hits.load(Ordering::SeqCst), 0, "no request");
}

#[test]
fn a_state_that_cannot_be_read_or_written_stops_brave_for_a_person_and_penalises_no_channel() {
    // damaged
    let t = Tmp::new();
    let (base, hits) = fake_api(200, api_results());
    let d = api_setup(&t, &base, Some(0o600));
    fs::write(d.join("api-search-state.json"), "{not json").unwrap();
    let o = ks(&d, &["poll"], NOW);
    assert_eq!(o.status.code(), Some(3), "{}", err(&o));
    let v = json_out(&o);
    assert_eq!(v["stopped"][0]["status"], "blocked", "{v}");
    assert!(v["stopped"][0]["detail"].as_str().unwrap().contains("damaged"), "{v}");
    assert!(rows(&d.join("polls.jsonl")).is_empty());
    let pv = json_out(&ks(&d, &["providers"], NOW));
    assert!(pv["providers"][0]["unavailable"].as_str().is_some_and(|u| u.contains("damaged")), "{pv}");
    // cannot be written: the booking fails
    let t2 = Tmp::new();
    let d2 = api_setup(&t2, &base, Some(0o600));
    fs::create_dir(d2.join("api-search-state.json.tmp")).unwrap();
    let o = ks(&d2, &["poll"], NOW);
    assert_eq!(o.status.code(), Some(3), "{}", err(&o));
    let v = json_out(&o);
    assert!(v["stopped"][0]["detail"].as_str().unwrap().contains("no request sent"), "{v}");
    assert!(v["polled"].as_array().unwrap().is_empty(), "{v}");
    assert!(rows(&d2.join("polls.jsonl")).is_empty(), "nothing was sent: the channel is not penalised");
    assert!(rows(&d2.join("channels.jsonl")).iter().all(|c| c["polls"] == 0));
    assert_eq!(hits.load(Ordering::SeqCst), 0);
}
