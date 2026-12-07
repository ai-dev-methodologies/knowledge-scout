//! The exec fetcher plugin protocol. The plugin is this test binary itself: the engine runs `[<this executable>]`
//! with `KS_TEST_FAKE_FETCHER` set, and a function in the binary's init section answers the protocol before libtest
//! starts (libtest would print to stdout, which the protocol owns). No script or stub file exists.
use ks_core::discovery::config::{CollectConfig, CollectRule};
use ks_core::discovery::store::{Dir, QueueRow, QueueState};
use ks_core::fetch::engine::Collector;
use ks_core::fetch::SystemClock;
use serde_json::{json, Value};
use std::io::Read;
use std::rc::Rc;

const FAKE: &str = "KS_TEST_FAKE_FETCHER";

#[used]
#[cfg_attr(any(target_os = "linux", target_os = "android"), link_section = ".init_array")]
#[cfg_attr(target_os = "macos", link_section = "__DATA,__mod_init_func")]
static ENTRY: extern "C" fn() = entry;
extern "C" fn entry() {
    if std::env::var_os(FAKE).is_some() {
        std::process::exit(fake_fetcher());
    }
}

/// The plugin: behaves by the last path segment of the URL.
fn fake_fetcher() -> i32 {
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input).unwrap();
    let req: Value = serde_json::from_str(input.trim()).unwrap();
    assert_eq!((req["version"].as_i64(), req["op"].as_str()), (Some(1), Some("fetch")));
    let url = req["url"].as_str().unwrap();
    let out = req["out_path"].as_str().unwrap();
    let say = |v: Value| println!("{v}");
    match url.rsplit('/').next().unwrap() {
        "ok" => {
            std::fs::create_dir_all(std::path::Path::new(out).parent().unwrap()).unwrap();
            std::fs::write(out, format!("---\nurl: {url:?}\nfetcher: \"medium\"\n---\nbody of {}\n", req["id"].as_str().unwrap())).unwrap();
            say(json!({"type": "result", "event": "fetched", "sha256": "feedface", "title": "From the plugin"}));
            0
        }
        "noise" => {
            say(json!({"type": "result", "event": "noise", "detail": "a listing page"}));
            0
        }
        "signed-out" => {
            say(json!({"type": "result", "event": "login_required", "detail": "signed out"}));
            4
        }
        "limit" => {
            say(json!({"type": "result", "event": "blocked", "detail": "too many pages today"}));
            3
        }
        "nofile" => {
            say(json!({"type": "result", "event": "fetched"}));
            0
        }
        "crash" => {
            eprintln!("boom: the plugin crashed");
            1
        }
        "silent" => 0,
        "wrongtype" => {
            std::fs::create_dir_all(std::path::Path::new(out).parent().unwrap()).unwrap();
            std::fs::write(out, "x").unwrap();
            say(json!({"type": "item", "event": "fetched"}));
            0
        }
        "daemon" => {
            // a helper in its own process group (the group kill does not reach it) inherits stdout and keeps it open
            use std::os::unix::process::CommandExt;
            // never waited for on purpose: the plugin exits and leaves the helper behind, which is the case under test
            #[allow(clippy::zombie_processes)]
            std::process::Command::new("/bin/sleep").arg("8").process_group(0).spawn().unwrap();
            std::fs::create_dir_all(std::path::Path::new(out).parent().unwrap()).unwrap();
            std::fs::write(out, "body").unwrap();
            say(json!({"type": "result", "event": "fetched"}));
            0
        }
        "escape" => {
            say(json!({"type": "result", "event": "fetched", "path": "/etc/hosts"}));
            0
        }
        "dotdot" => {
            std::fs::create_dir_all(std::path::Path::new(out).parent().unwrap()).unwrap();
            std::fs::write(out, "x").unwrap();
            // <D>/articles/mem/../../collect-log.jsonl: exists and is readable, but is not out_path
            let sneaky = format!("{}/../../collect-log.jsonl", std::path::Path::new(out).parent().unwrap().display());
            say(json!({"type": "result", "event": "fetched", "path": sneaky}));
            0
        }
        "title" => {
            std::fs::create_dir_all(std::path::Path::new(out).parent().unwrap()).unwrap();
            std::fs::write(out, "body").unwrap();
            say(json!({"type": "result", "event": "fetched", "title": "t\n---\nevil: 1\u{0}\r"}));
            0
        }
        "sleep" => {
            std::thread::sleep(std::time::Duration::from_secs(30));
            0
        }
        _ => 0,
    }
}

fn setup(timeout: u64) -> (Dir, CollectConfig) {
    let p = std::env::temp_dir().join(format!("ks-collect-exec-{}-{timeout}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).unwrap();
    let mut c = CollectConfig::default();
    c.rules.push(CollectRule {
        hosts: vec!["plugin.example".into()],
        fetcher: "exec".into(),
        exec: Some(vec![std::env::current_exe().unwrap().display().to_string()]),
        cwd: None,
        timeout_secs: timeout,
    });
    (Dir::new(&p), c)
}
fn row(id: &str, last: &str) -> QueueRow {
    QueueRow { id: id.into(), url: format!("https://plugin.example/p/{last}"), topic: "mem".into(), priority: 0.5, enqueued_at: "2026-12-07T00:00:00Z".into(), state: QueueState::Pending }
}

/// One test, one set of outcomes: the variable is set for this process's children only after libtest has started.
#[test]
fn the_exec_plugin_protocol_maps_to_events_and_stops() {
    std::env::set_var(FAKE, "1");
    let (d, c) = setup(3);
    let mut col = Collector::new(&d, &c, Rc::new(SystemClock)).unwrap();
    let mut run = |r: QueueRow| {
        let (it, stop) = col.collect_one(&r).unwrap();
        (it, stop.is_some())
    };

    let (it, stop) = run(row("e1", "ok"));
    assert_eq!((it.result.as_str(), it.fetcher.as_str(), stop), ("fetched", "exec", false), "{it:?}");
    assert!(std::fs::read_to_string(d.path().join("articles/mem/e1.md")).unwrap().contains("body of e1"));

    assert_eq!(run(row("e2", "noise")).0.result, "noise");
    let (it, stop) = run(row("e3", "signed-out"));
    assert_eq!((it.result.as_str(), stop), ("login_required", true), "exit 4 stops the run");
    let (it, stop) = run(row("e4", "limit"));
    assert_eq!((it.result.as_str(), stop), ("rate_stop", true), "exit 3 is a resumable stop");
    assert!(it.detail.unwrap().contains("rate limited"));
    let (it, stop) = run(row("e5", "nofile"));
    assert_eq!((it.result.as_str(), stop), ("failed", false));
    assert!(it.detail.unwrap().contains("cannot be read"));
    let (it, _) = run(row("e6", "crash"));
    assert!(it.detail.unwrap().contains("exit code 1; stderr: boom: the plugin crashed"));
    let (it, _) = run(row("e7", "silent"));
    assert!(it.detail.unwrap().contains("without a result line"));
    let (it, _) = run(row("e7b", "wrongtype"));
    assert!(it.detail.as_deref().unwrap_or("").contains("without a result line"), "a line whose type is not `result` is not a result: {it:?}");

    let ev: Vec<Value> = std::fs::read_to_string(d.fetch_events()).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    let kinds: Vec<&str> = ev.iter().map(|e| e["event"].as_str().unwrap()).collect();
    assert_eq!(kinds[..7], ["fetched", "noise", "login_required", "failed", "failed", "failed", "failed"], "the rate stop (e4) wrote no event");
    assert_eq!((ev[0]["path"].as_str(), ev[0]["sha256"].as_str(), ev[0]["title"].as_str()), (Some("articles/mem/e1.md"), Some("feedface"), Some("From the plugin")));

    // the plugin may only report the file it was asked to write
    for (id, case) in [("x1", "escape"), ("x2", "dotdot")] {
        let (it, _) = run(row(id, case));
        assert_eq!(it.result, "failed", "{case}: {it:?}");
        assert!(it.detail.as_deref().unwrap().contains("not the requested out_path"), "{it:?}");
    }
    let (it, _) = run(row("x3", "title"));
    assert_eq!(it.result, "fetched", "{it:?}");
    let last: Value = serde_json::from_str(std::fs::read_to_string(d.fetch_events()).unwrap().lines().last().unwrap()).unwrap();
    assert_eq!(last["title"], "t --- evil: 1", "control characters and line breaks in a plugin title are flattened");

    // in a run, a signed-out plugin stops only itself: its other rows are deferred, an http row still goes on
    let mut col = Collector::new(&d, &c, Rc::new(SystemClock)).unwrap();
    let mut http_row = row("h9", "x");
    http_row.url = "ftp://elsewhere.example/x".into();
    let rep = col.run(&[row("e8", "signed-out"), row("e9", "ok"), http_row], None, false).unwrap();
    assert_eq!((rep.login_required, rep.deferred, rep.failed), (1, 1, 1), "{rep:?}");
    assert!(rep.hosts_stopped.contains_key("exec#0"), "{rep:?}");
}

#[test]
fn a_plugin_that_hangs_is_killed_at_the_timeout() {
    std::env::set_var(FAKE, "1");
    let (d, c) = setup(1);
    let mut col = Collector::new(&d, &c, Rc::new(SystemClock)).unwrap();
    let t = std::time::Instant::now();
    let (it, stop) = col.collect_one(&row("h1", "sleep")).unwrap();
    assert!(t.elapsed().as_secs() < 10, "killed at the 1 s timeout, not after the plugin's 30 s");
    assert_eq!((it.result.as_str(), stop), ("failed", None));
    assert!(it.detail.unwrap().contains("timeout after 1 s"));
}

#[test]
fn a_script_as_the_plugin_is_refused_by_the_config() {
    let e = CollectConfig {
        rules: vec![CollectRule { hosts: vec!["a.com".into()], fetcher: "exec".into(), exec: Some(vec!["./fetch.py".into()]), cwd: None, timeout_secs: 5 }],
        ..CollectConfig::default()
    }
    .validate()
    .unwrap_err();
    assert!(e.to_string().contains("shebang"), "{e}");
    let e = ks_core::discovery::config::DiscoveryConfig::parse("collect:\n  rate: {min_interval: 3}\n").unwrap_err();
    assert!(e.to_string().contains("min_interval"), "unknown fields stay errors: {e}");
}

/// One-connection-at-a-time server on 127.0.0.1: robots.txt is 404, `/go` redirects to `to`. Returns base and log.
fn redirect_server(to: String) -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
    use std::io::Write;
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    let log = std::sync::Arc::new(std::sync::Mutex::new(vec![]));
    let log2 = log.clone();
    std::thread::spawn(move || {
        for mut c in l.incoming().flatten() {
            let mut buf = vec![0u8; 4096];
            let n = c.read(&mut buf).unwrap_or(0);
            let path = String::from_utf8_lossy(&buf[..n]).split_whitespace().nth(1).unwrap_or("").to_string();
            log2.lock().unwrap().push(path.clone());
            let head = if path == "/go" {
                format!("HTTP/1.1 302 X\r\nLocation: {to}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            } else {
                "HTTP/1.1 404 X\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string()
            };
            let _ = c.write_all(head.as_bytes());
        }
    });
    (base, log)
}

#[test]
fn a_redirect_into_a_host_an_exec_rule_owns_is_handed_to_that_plugin() {
    std::env::set_var(FAKE, "1");
    let (d, mut c) = setup(5);
    c.allow_http = true;
    (c.rate.min_interval_secs, c.rate.jitter_secs) = (0.0, 0.0);
    c.rules[0].hosts = vec!["localhost".into()];
    let (base, log) = redirect_server("http://localhost:1/p/ok".into());
    let mut col = Collector::new(&d, &c, Rc::new(SystemClock)).unwrap();
    let mut r = row("m6", "ok");
    r.url = format!("{base}/go");
    let (it, stop) = col.collect_one(&r).unwrap();
    assert_eq!((it.result.as_str(), it.fetcher.as_str(), stop), ("fetched", "exec", None), "{it:?}");
    assert!(std::fs::read_to_string(d.path().join("articles/mem/m6.md")).unwrap().contains("body of m6"));
    assert_eq!(*log.lock().unwrap(), ["/robots.txt", "/go"]);
    let st: Value = serde_json::from_str(&std::fs::read_to_string(d.collect_state()).unwrap()).unwrap();
    assert!(st["hosts"].as_object().unwrap().keys().all(|k| !k.starts_with("localhost")), "the http limiter never booked the plugin's host: {st}");
}

#[test]
fn a_finished_plugin_whose_helper_still_holds_stdout_is_not_a_timeout() {
    std::env::set_var(FAKE, "1");
    let (d, c) = setup(6);
    let mut col = Collector::new(&d, &c, Rc::new(SystemClock)).unwrap();
    let t = std::time::Instant::now();
    let (it, _) = col.collect_one(&row("dm", "daemon")).unwrap();
    assert_eq!(it.result, "fetched", "{it:?}");
    assert!(t.elapsed().as_secs_f64() < 3.0, "done when the plugin exited, not at the 6 s timeout: {:?}", t.elapsed());
}
