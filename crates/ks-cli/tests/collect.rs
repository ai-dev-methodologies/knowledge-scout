//! `ks collect run | fetch | status` against an in-process server on 127.0.0.1 (std TcpListener). No other network.
use serde_json::{json, Value};
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

const PARA: &str = "Agent memory systems store what an agent learned so that later runs can reuse it without repeating the work, and they decide what to forget.";

/// Serves /robots.txt (404), /good (an article), /limited (429) and /thin; returns the base URL and the request log.
fn server() -> (String, Arc<Mutex<Vec<String>>>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    let log = Arc::new(Mutex::new(vec![]));
    let log2 = log.clone();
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
            let path = String::from_utf8_lossy(&buf).split_whitespace().nth(1).unwrap_or("").to_string();
            log2.lock().unwrap().push(path.clone());
            let (status, body) = match path.as_str() {
                "/robots.txt" => (404, String::new()),
                "/limited" => (429, "slow down".into()),
                "/thin" => (200, "<html><title>t</title><body><p>hi</p></body></html>".into()),
                _ => (200, format!("<html><head><title>Good {path}</title></head><body><article><h1>Good</h1><p>{PARA}</p><p>{PARA} Again.</p></article></body></html>")),
            };
            let _ = write!(c, "HTTP/1.1 {status} X\r\nConnection: close\r\nContent-Type: text/html\r\nContent-Length: {}\r\n\r\n{body}", body.len());
        }
    });
    (base, log)
}

static N: AtomicUsize = AtomicUsize::new(0);
fn setup(rows: &[(&str, &str, f64)]) -> PathBuf {
    let d = std::env::temp_dir().join(format!("ks-collect-cli-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    fs::write(
        d.join("discovery.yaml"),
        "collect:\n  allow_http: true\n  rate: {min_interval_secs: 0, jitter_secs: 0, backoff_base_secs: 0.05, backoff_max_secs: 0.1, max_throttles: 2, max_wait_secs: 5}\n",
    )
    .unwrap();
    let q: String = rows.iter().map(|(id, url, p)| format!("{}\n", json!({"id": id, "url": url, "topic": "mem", "priority": p, "enqueued_at": "2026-12-07T00:00:00Z", "state": "pending"}))).collect();
    fs::write(d.join("queue.jsonl"), q).unwrap();
    d
}
fn ks(d: &Path, args: &[&str]) -> Output {
    let mut c = std::process::Command::new(env!("CARGO_BIN_EXE_ks"));
    c.arg("collect").args(args).arg("--dir").arg(d);
    c.output().unwrap()
}
fn json_out(o: &Output) -> Value {
    serde_json::from_slice(&o.stdout).unwrap_or_else(|e| panic!("{e}: {} / {}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)))
}
fn events(d: &Path) -> Vec<Value> {
    fs::read_to_string(d.join("fetch-events.jsonl")).unwrap_or_default().lines().map(|l| serde_json::from_str(l).unwrap()).collect()
}

#[test]
fn run_fetches_highest_priority_first_respects_max_and_status_reports() {
    let (base, log) = server();
    let d = setup(&[("low", &format!("{base}/low"), 0.2), ("high", &format!("{base}/high"), 0.9), ("mid", &format!("{base}/mid"), 0.5)]);

    let dry = json_out(&ks(&d, &["run", "--dry-run"]));
    let ids: Vec<&str> = dry["report"]["items"].as_array().unwrap().iter().map(|i| i["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["high", "mid", "low"]);
    assert!(log.lock().unwrap().is_empty() && events(&d).is_empty(), "a dry run does nothing");

    let o = ks(&d, &["run", "--max", "2"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert_eq!(json_out(&o)["report"]["fetched"], 2);
    let ev = events(&d);
    assert_eq!(ev.iter().map(|e| e["id"].as_str().unwrap()).collect::<Vec<_>>(), ["high", "mid"]);
    assert!(d.join("articles/mem/high.md").exists() && !d.join("articles/mem/low.md").exists());

    // the second run takes only what is left: events settle ids even before `ks discover` folds them into the queue
    let again = json_out(&ks(&d, &["run"]));
    assert_eq!((again["pending"].as_i64(), again["report"]["fetched"].as_i64()), (Some(1), Some(1)));

    let st = json_out(&ks(&d, &["status"]));
    assert_eq!((st["pending"].as_i64(), st["events"]["fetched"].as_i64()), (Some(0), Some(3)));
    assert_eq!(st["hosts"].as_object().unwrap().len(), 1);
}

#[test]
fn a_throttled_run_exits_3_and_reports_why() {
    let (base, _) = server();
    let d = setup(&[("a", &format!("{base}/limited"), 0.9), ("b", &format!("{base}/b"), 0.5)]);
    let o = ks(&d, &["run"]);
    assert_eq!(o.status.code(), Some(3), "{}", String::from_utf8_lossy(&o.stderr));
    let v = json_out(&o);
    assert_eq!(v["report"]["blocked"], 1);
    assert!(v["report"]["stopped"].as_str().unwrap().contains("429"));
    assert_eq!(events(&d)[0]["event"], "blocked");
    let st = json_out(&ks(&d, &["status"]));
    assert_eq!(st["pending"], 2, "a blocked article stays pending");
    assert_eq!(st["hosts"].as_object().unwrap().values().next().unwrap()["throttles_in_a_row"], 2);
}

#[test]
fn fetch_takes_one_url_outside_the_queue_and_refuses_what_is_not_http() {
    let (base, _) = server();
    let url = format!("{base}/one");
    let d = setup(&[]);
    let v = json_out(&ks(&d, &["fetch", &url]));
    assert_eq!(v["result"], "fetched");
    assert_eq!(v["fetcher"], "http");
    let id = v["id"].as_str().unwrap().to_string();
    assert_eq!(id.len(), 16);
    assert!(d.join(format!("articles/adhoc/{id}.md")).exists(), "an URL outside the queue goes to the adhoc topic");
    let thin = json_out(&ks(&d, &["fetch", &format!("{base}/thin")]));
    assert_eq!(thin["result"], "noise");
    let bad = ks(&d, &["fetch", "ftp://x/y"]);
    assert_eq!(bad.status.code(), Some(2));
}

#[test]
fn a_second_run_in_the_same_directory_is_refused_while_one_holds_the_lock() {
    let d = setup(&[]);
    let hold = ks_core::fetch::engine::CollectLock::acquire(&ks_core::discovery::store::Dir::new(&d)).unwrap();
    let o = ks(&d, &["run"]);
    assert_eq!(o.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&o.stderr).contains("another ks collect is running"));
    drop(hold);
    assert!(ks(&d, &["run"]).status.success());
}
