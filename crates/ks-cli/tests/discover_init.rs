//! `ks discover init`: the questions about the time and intake policy, answered at a terminal or from a file.
//!
//! The questions are asked only of a person at a terminal. Most of these tests feed them on standard input with
//! `KS_TEST_INIT_ASK=1`, the one way to ask without a terminal; `ks` then also echoes each line it read, so the output
//! reads like the session a person sees. `cargo test -p ks-cli --test discover_init -- --nocapture` prints it.
use ks_core::card::Card;
use ks_core::discovery::clock::{day, format_ts, parse_ts, system_now, DAY};
use ks_core::discovery::config::{ApiSearchConfig, DiscoveryConfig, Topics, DISCOVERY_TEMPLATE, TOPICS_TEMPLATE};
use ks_core::discovery::score::{freshness, novelty, source_prior};
use ks_core::period::{verdict, Policy, Status};
use rmcp::model::CallToolRequestParams;
use rmcp::transport::{ConfigureCommandExt, TokioChildProcess};
use rmcp::ServiceExt;
use serde_json::{json, Value};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

const ASK: &str = "KS_TEST_INIT_ASK";
const NOW: &str = "2026-12-02T12:00:00Z";

static N: AtomicUsize = AtomicUsize::new(0);

struct Tmp(PathBuf);
impl Tmp {
    fn new() -> Tmp {
        let p = std::env::temp_dir().join(format!("ks-init-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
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

/// `ks discover <args> --dir <dir>`, without the variables of the machine that change what it does.
fn command(dir: &Path, args: &[&str]) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_ks"));
    c.arg("discover").args(args).arg("--dir").arg(dir).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    for k in ["KS_REDIS_URL", "KS_REDIS_PASSWORD", "KS_REDIS_HOST", "KS_REDIS_PORT", "KS_KEY_PREFIX", "KS_EMBED_URL", ASK, "CI"] {
        c.env_remove(k);
    }
    c
}

fn feed(mut c: Command, stdin: &str) -> Output {
    let mut child = c.spawn().unwrap();
    // a command that never reads stdin may be gone already
    let _ = child.stdin.take().unwrap().write_all(stdin.as_bytes());
    child.wait_with_output().unwrap()
}

/// `ks discover <args> --dir <dir>` with `stdin` fed to it; `ask`: ask the questions although stdin is not a terminal.
fn ks(dir: &Path, args: &[&str], stdin: &str, ask: bool) -> Output {
    let mut c = command(dir, args);
    if ask {
        c.env(ASK, "1");
    }
    feed(c, stdin)
}

/// `ks discover init --dir <dir> --answers <file with yaml>`.
fn init_from(t: &Tmp, dir: &Path, yaml: &str) -> Output {
    let f = t.join(&format!("answers-{}.yaml", N.fetch_add(1, Ordering::SeqCst)));
    fs::write(&f, yaml).unwrap();
    ks(dir, &["init", "--answers", f.to_str().unwrap()], "", false)
}

fn out(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}
fn err(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}
fn ok(o: &Output) -> String {
    assert!(o.status.success(), "{}\n{}", out(o), err(o));
    out(o)
}
/// Exit code 2 with every phrase on stderr.
fn refused(o: &Output, phrases: &[&str]) {
    assert_eq!(o.status.code(), Some(2), "{}\n{}", out(o), err(o));
    for p in phrases {
        assert!(err(o).contains(p), "{p:?} missing: {}", err(o));
    }
}

fn topics(d: &Path) -> Topics {
    Topics::load(&d.join("topics.yaml")).unwrap()
}
fn config(d: &Path) -> DiscoveryConfig {
    DiscoveryConfig::load(&d.join("discovery.yaml")).unwrap()
}
fn policy(d: &Path) -> Value {
    serde_json::from_str(&fs::read_to_string(d.join("topic-policy.json")).unwrap()).unwrap()
}
fn stats(d: &Path) -> Value {
    serde_json::from_str(&ok(&ks(d, &["stats"], "", false))).unwrap()
}
/// The names in `d`, sorted; empty when it does not exist.
fn names(d: &Path) -> Vec<String> {
    let mut v: Vec<String> = fs::read_dir(d).into_iter().flatten().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    v.sort();
    v
}

/// The numbers of a topic's row in the closing table: window, half-life, effective age limit, currency limit.
fn row(text: &str, id: &str) -> Vec<u64> {
    let line = text.lines().find(|l| l.split_whitespace().next() == Some(id) && l.contains(" days")).unwrap_or_else(|| panic!("no row for {id}:\n{text}"));
    line.split_whitespace().skip(1).filter_map(|w| w.parse().ok()).collect()
}

/// The engine's score at the window's edge for a source nobody has judged, without a card index, with relevance at its most.
fn best_score_at(window: f64, half_life: f64) -> f64 {
    source_prior(None, None) * novelty(None, 0.9, 0.0) * freshness(Some(window), half_life, 30.0)
}

const ANSWERS: &str = r#"
topics:
  - {id: warehouse-logistics, title: 'Logistics: "last mile" #1', pace: durable, history: new}
  - id: framework-releases
    title: Framework releases
    pace: fast
    history: continuous
    window_days: 30
    current_days: 90
"#;

fn init_json(dir: &Path, created: &[&str], kept: &[&str]) -> String {
    let list = |v: &[&str]| {
        if v.is_empty() {
            "[]".to_string()
        } else {
            format!("[\n{}\n  ]", v.iter().map(|x| format!("    \"{x}\"")).collect::<Vec<_>>().join(",\n"))
        }
    };
    format!("{{\n  \"created\": {},\n  \"dir\": {},\n  \"kept\": {}\n}}\n", list(created), json!(dir.display().to_string()), list(kept))
}

const TEMPLATES: [&str; 2] = ["discovery.yaml", "topics.yaml"];

#[test]
fn without_answers_or_a_terminal_init_is_byte_for_byte_what_it_was() {
    let t = Tmp::new();
    let d = t.join("disc");
    // lines on a piped stdin are not answers
    let o = ks(&d, &["init"], "warehouse-logistics\nWarehouse logistics\n\n", false);
    assert_eq!((ok(&o), err(&o)), (init_json(&d, &TEMPLATES, &[]), String::new()));
    assert_eq!(fs::read_to_string(d.join("discovery.yaml")).unwrap(), DISCOVERY_TEMPLATE);
    assert_eq!(fs::read_to_string(d.join("topics.yaml")).unwrap(), TOPICS_TEMPLATE);
    assert_eq!(names(&d), TEMPLATES, "no policy file without answers");
    let again = ks(&d, &["init"], "", false);
    assert_eq!((ok(&again), err(&again)), (init_json(&d, &[], &TEMPLATES), String::new()));
}

#[test]
fn no_ask_keeps_the_old_behaviour_even_where_it_would_ask() {
    let t = Tmp::new();
    let d = t.join("disc");
    let o = ks(&d, &["init", "--no-ask"], "warehouse-logistics\n", true);
    assert_eq!((ok(&o), err(&o)), (init_json(&d, &TEMPLATES, &[]), String::new()));
}

#[test]
fn ci_is_never_asked_and_the_test_switch_is_on_only_when_it_is_1() {
    let t = Tmp::new();
    for (what, env) in [("CI", &[(ASK, "1"), ("CI", "true")][..]), ("zero", &[(ASK, "0")]), ("empty", &[(ASK, "")])] {
        let d = t.join(what);
        let mut c = command(&d, &["init"]);
        c.envs(env.iter().copied());
        assert_eq!(ok(&feed(c, "")), init_json(&d, &TEMPLATES, &[]), "{what}");
    }
}

extern "C" {
    fn posix_openpt(flags: i32) -> i32;
    fn grantpt(fd: i32) -> i32;
    fn unlockpt(fd: i32) -> i32;
    fn ptsname(fd: i32) -> *const std::ffi::c_char;
}

/// A pseudo-terminal: the side the test holds and the side a program sees as its terminal.
fn terminal() -> (fs::File, fs::File) {
    use std::os::fd::FromRawFd;
    const O_RDWR: i32 = 2;
    // SAFETY: plain libc calls on a descriptor this function owns; `ptsname`'s buffer is copied at once, and only one
    // test calls it
    let (master, name) = unsafe {
        let fd = posix_openpt(O_RDWR);
        assert!(fd >= 0 && grantpt(fd) == 0 && unlockpt(fd) == 0, "{}", std::io::Error::last_os_error());
        (fs::File::from_raw_fd(fd), std::ffi::CStr::from_ptr(ptsname(fd)).to_str().unwrap().to_string())
    };
    (master, fs::OpenOptions::new().read(true).write(true).open(name).unwrap())
}

/// Plain `init` with a real terminal on the given sides, and a pipe or nothing on the other; the person types only
/// the end of the input. The exit code, and what went to stdout, wherever it goes.
fn init_at(dir: &Path, stdin: bool, stdout: bool) -> (Option<i32>, String) {
    let (mut master, slave) = terminal();
    let side = |tty: bool, other: Stdio| if tty { Stdio::from(slave.try_clone().unwrap()) } else { other };
    let mut c = command(dir, &["init"]);
    c.stdin(side(stdin, Stdio::null())).stdout(side(stdout, Stdio::piped()));
    let mut screen = master.try_clone().unwrap();
    let reader = std::thread::spawn(move || {
        let (mut seen, mut buf) = (vec![], [0u8; 4096]);
        // the end of a terminal nobody holds any more is an error on Linux
        while let Ok(n @ 1..) = screen.read(&mut buf) {
            seen.extend_from_slice(&buf[..n]);
        }
        String::from_utf8_lossy(&seen).into_owned()
    });
    master.write_all(b"\x04").unwrap();
    let o = c.output().unwrap();
    drop((c, slave));
    let screen = reader.join().unwrap();
    (o.status.code(), if stdout { screen } else { out(&o) })
}

#[test]
fn only_a_person_with_a_terminal_on_both_sides_is_asked() {
    let t = Tmp::new();
    let (both, input, output) = (t.join("both"), t.join("input"), t.join("output"));
    let (code, shown) = init_at(&both, true, true);
    assert!(code == Some(2) && shown.contains("Topic id [example-topic]"), "{code:?}: {shown}");
    assert!(names(&both).is_empty());
    for (d, stdin, stdout) in [(&input, true, false), (&output, false, true)] {
        let (code, shown) = init_at(d, stdin, stdout);
        assert!(code == Some(0) && shown.contains("\"created\"") && !shown.contains("Topic id"), "{code:?}: {shown}");
        assert_eq!(names(d), TEMPLATES);
    }
}

#[test]
fn answers_from_a_file_become_the_three_files() {
    let t = Tmp::new();
    let d = t.join("disc");
    let shown = ok(&init_from(&t, &d, ANSWERS));

    let ts = topics(&d);
    let ids: Vec<&str> = ts.topics.iter().map(|x| x.id.as_str()).collect();
    assert_eq!(ids, ["warehouse-logistics", "framework-releases"]);
    let (w, f) = (&ts.topics[0], &ts.topics[1]);
    assert_eq!(w.title, "Logistics: \"last mile\" #1", "a title with YAML punctuation survives");
    assert_eq!(w.keywords.core, [w.title.as_str()], "the title is the first keyword: without one nothing is relevant");
    // durable and new: 180 days of backfill; fast and continuous with its own numbers
    assert_eq!((w.max_age_days, w.half_life_days), (Some(180.0), 610.0));
    assert_eq!((f.max_age_days, f.half_life_days), (Some(30.0), 102.0));
    assert!(w.channels.is_empty() && f.channels.is_empty(), "nothing is polled until the person adds a channel");

    let c = config(&d);
    assert_eq!((c.selection.tau_hi, c.selection.tau_hi_min, c.selection.tau_hi_max), (0.55, 0.35, 0.9));
    assert_eq!(c.scheduler.expand_max_per_topic, 0, "the proposal is off");
    assert!(c.providers.is_empty(), "no provider is enabled");

    assert_eq!(policy(&d), json!({"version": 1, "default_current_days": 365, "topics": {"warehouse-logistics": {"current_days": 730}, "framework-releases": {"current_days": 90}}}));
    let p = Policy::load(&d.join("topic-policy.json")).unwrap();
    let then = day(system_now() - 100 * DAY);
    for (topic, status, current) in [("warehouse-logistics", Status::Within, 730), ("framework-releases", Status::Beyond, 90), ("other", Status::Within, 365)] {
        let v = verdict(Some(topic), Some(&then), &p, system_now());
        assert_eq!((v.status, v.current_days), (status, current), "{topic}");
    }
    assert_eq!(names(&d), ["discovery.yaml", "topic-policy.json", "topics.yaml"], "nothing else is left behind");

    assert_eq!(row(&shown, "warehouse-logistics"), [180, 610, 180, 730], "{shown}");
    assert_eq!(row(&shown, "framework-releases"), [30, 102, 30, 90], "{shown}");
    let flag = format!("--topic-policy {}", d.join("topic-policy.json").display());
    for want in [
        flag.as_str(),
        "daily cap",
        "after the fetch",
        "docs/collection-policy.md",
        "starting values to revise, not correct answers",
        "ks discover stats",
        "a dated article",
        "scored as 30 days old, whatever its real age",
        "title as the only keyword",
        "exact phrase",
        "remembers",
        "languages: [en, ko]",
    ] {
        assert!(shown.contains(want), "{want:?} missing:\n{shown}");
    }
    assert!(!shown.contains("one deployment"), "typed and derived values have no such history:\n{shown}");
    assert!(!shown.contains("[fast, durable or between]"), "answers from a file ask nothing:\n{shown}");

    // the other commands read what was written
    let plan = ks(&d, &["plan"], "", false);
    assert!(plan.status.success(), "{}", err(&plan));
}

#[test]
fn a_written_discovery_yaml_does_not_claim_to_hold_only_defaults() {
    let t = Tmp::new();
    let d = t.join("disc");
    ok(&init_from(&t, &d, ANSWERS));
    let text = fs::read_to_string(d.join("discovery.yaml")).unwrap();
    assert!(!text.contains("Every value is the default"), "{text}");
    assert!(text.lines().take(2).collect::<Vec<_>>().join(" ").contains("Deleting a line restores the engine's default"), "{text}");
}

/// Replaces the one `from` in a file of `d`.
fn edit(d: &Path, file: &str, from: &str, to: &str) {
    let text = fs::read_to_string(d.join(file)).unwrap();
    assert_eq!(text.matches(from).count(), 1, "{from:?} in {file}:\n{text}");
    fs::write(d.join(file), text.replace(from, to)).unwrap();
}

const NO_CARDS: &str = "unavailable: no cards directory in discovery.yaml";

/// Makes the files `init` wrote poll `items` through a provider that prints them, with `core` for keywords (none: the
/// title stays the only one), and returns the last path segment of what the poll accepted.
fn accepted(d: &Path, items: &[Value], core: &[&str], novelty: &str) -> Vec<String> {
    edit(d, "discovery.yaml", "providers: {}", "providers:\n  listing: {exec: [/bin/cat, listing.jsonl], kinds: [test.list]}");
    edit(d, "topics.yaml", "channels: []", "channels: [{kind: test.list, arg: all}]");
    if !core.is_empty() {
        let title = topics(d).topics[0].title.clone();
        edit(d, "topics.yaml", &format!("core: [\"{title}\"]"), &format!("core: [{}]", core.join(", ")));
    }
    poll(d, items, novelty)
}

/// One poll that lists `items`: the last path segment of everything accepted so far, sorted. `novelty`: how the poll's
/// own account of the card index starts.
fn poll(d: &Path, items: &[Value], novelty: &str) -> Vec<String> {
    let end = json!({"type": "poll_end", "pages_used": 1, "marker": null, "reached_marker": false, "status": "ok", "detail": ""});
    fs::write(d.join("listing.jsonl"), items.iter().chain([&end]).map(|v| format!("{v}\n")).collect::<String>()).unwrap();
    let v: Value = serde_json::from_str(&ok(&ks(d, &["poll", "--now", NOW], "", false))).unwrap();
    assert!(v["novelty"].as_str().unwrap().starts_with(novelty), "{novelty:?}: {v}");
    let judged = candidates(d);
    assert!(items.iter().all(|i| judged.iter().any(|c| c["url"] == i["url"])), "every listed article was judged: {v}");
    let queue = fs::read_to_string(d.join("queue.jsonl")).unwrap_or_default();
    let mut names: Vec<String> = queue.lines().map(|l| serde_json::from_str::<Value>(l).unwrap()["url"].as_str().unwrap().rsplit('/').next().unwrap().to_string()).collect();
    names.sort();
    names
}

fn candidates(d: &Path) -> Vec<Value> {
    fs::read_to_string(d.join("candidates.jsonl")).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect()
}

/// Twelve keywords: a title with all of them is as good as fully relevant.
const WORDS: [&str; 12] = ["alpha", "bravo", "charlie", "delta", "echo", "foxtrot", "golf", "hotel", "india", "juliett", "kilo", "lima"];

/// An article with every keyword in its title.
fn relevant(name: &str, age_days: Option<u64>) -> Value {
    listed(name, &format!("{} {name}", WORDS.join(" ")), age_days)
}

/// A card pool at `<d>/<name>`, without cards; `vocab`: with the vocabulary without which no index over it opens.
fn pool(d: &Path, name: &str, vocab: bool) {
    fs::create_dir_all(d.join(name).join("cards")).unwrap();
    if vocab {
        fs::create_dir_all(d.join(name).join("vocab")).unwrap();
        fs::write(d.join(name).join("vocab/terms.json"), r#"{"version":1,"terms":[]}"#).unwrap();
    }
}

fn listed(name: &str, title: &str, age_days: Option<u64>) -> Value {
    let at = age_days.map(|n| format_ts(parse_ts(NOW).unwrap() - n as i64 * DAY));
    json!({"type": "item", "url": format!("https://blog.example.com/{name}"), "title": title, "subtitle": null, "author": "Ann", "publication": null, "published_at": at, "tags": [], "member_only": false, "snippet": "", "reading_time_min": 5})
}

/// The printed limit is the selector's: with relevance as good as full, an article that old is accepted unasked and one
/// a day older is not. An undated article counts as 30 days old.
#[test]
fn a_poll_accepts_a_relevant_article_at_the_printed_limit_and_not_past_it() {
    for (topic, threshold, limit) in [
        ("", 0.55, 180),
        // one day less of half-life than derived
        (", half_life_days: 609", 0.55, 179),
        (", half_life_days: 90", 0.55, 26),
        (", window_days: 1460", 0.45, 1460),
        (", window_days: 30", 0.65, 30),
        (", window_days: 7", 0.55, 7),
    ] {
        let t = Tmp::new();
        let d = t.join("disc");
        let shown = ok(&init_from(&t, &d, &format!("topics: [{{id: a-topic, title: A topic{topic}}}]\nthreshold: {threshold}\n")));
        let r = row(&shown, "a-topic");
        assert_eq!(r[2], limit, "{shown}");
        let items = [relevant("undated", None), relevant("at-limit", Some(limit)), relevant("past-limit", Some(limit + 1))];
        let mut want = vec!["at-limit"];
        let undated = best_score_at(30.0, r[1] as f64) >= threshold;
        if undated {
            want.push("undated");
        }
        assert_eq!(accepted(&d, &items, &WORDS, NO_CARDS), want, "topic{topic} at {threshold}: {:?}", candidates(&d));
        // the closing text says so when no undated article can be accepted, and where it goes
        assert_eq!(shown.contains("a-topic: an article without a date from such a source is not accepted without you"), !undated, "{shown}");
        if !undated {
            let c = candidates(&d);
            assert_eq!(c.iter().find(|c| c["url"].as_str().unwrap().ends_with("/undated")).unwrap()["band"], "review");
            assert!(shown.contains("goes to review"), "{shown}");
        }
    }
}

/// A kept discovery.yaml that names a card index: init counts on it only when a poll can open it, and says which it did.
/// A dated article is accepted at the printed limit and not a day later, either way.
#[test]
fn a_poll_accepts_up_to_the_printed_limit_whether_or_not_the_card_index_opens() {
    const OPENS: &str = "cards (file)";
    const NO_VOCAB: &str = "unavailable: no vocabulary";
    for (vocab, topic, half_life, limit, novelty) in [
        (true, "", 403, 180, OPENS),
        (true, ", half_life_days: 402", 402, 179, OPENS),
        (true, ", half_life_days: 90", 90, 40, OPENS),
        (false, "", 610, 180, NO_VOCAB),
        (false, ", half_life_days: 403", 403, 119, NO_VOCAB),
    ] {
        let t = Tmp::new();
        let d = t.join("disc");
        pool(&d, "pool", vocab);
        fs::write(d.join("discovery.yaml"), "providers: {}\ncards: {data: pool, novelty: file}\n").unwrap();
        let shown = ok(&init_from(&t, &d, &format!("topics: [{{id: a-topic, title: A topic, window_days: 180{topic}}}]\n")));
        assert_eq!(row(&shown, "a-topic")[1..3], [half_life, limit], "{shown}");
        assert_eq!(shown.contains("no card resembles"), vocab, "{shown}");
        assert_eq!(shown.contains(NO_VOCAB), !vocab, "the reason is given: {shown}");
        let items = [relevant("at-limit", Some(limit)), relevant("past-limit", Some(limit + 1))];
        assert_eq!(accepted(&d, &items, &WORDS, novelty), ["at-limit"], "vocab {vocab}{topic}: {:?}", candidates(&d));
        // stats says the same of the written files
        let note = stats(&d).get("window_notes").map(|n| n[0].as_str().unwrap().to_string());
        assert_eq!(note.is_some(), limit < 180, "{note:?}");
        if let Some(note) = note {
            assert!(note.contains(&format!("only up to {limit} days old")), "{note}");
            assert_eq!((note.contains("no card resembles"), note.contains(NO_VOCAB)), (vocab, !vocab), "{note}");
        }
    }
}

/// The Redis index, the default backend: usable while it matches the cards, and not after a card changed.
#[test]
fn the_redis_index_counts_only_while_it_is_usable() {
    let Some(url) = ks_core::testkit::test_redis_url() else { return };
    let prefix = format!("kstest-init-{}:", std::process::id());
    struct Purge(String, String);
    impl Drop for Purge {
        fn drop(&mut self) {
            if let Ok(mut i) = ks_core::index::Index::connect(&self.0, &self.1) {
                let _ = i.purge();
            }
        }
    }
    let _purge = Purge(url.clone(), prefix.clone());
    let t = Tmp::new();
    let d = t.join("disc");
    pool(&d, "pool", true);
    fs::write(d.join("discovery.yaml"), "cards: {data: pool}\n").unwrap();
    let c = served_card("a-topic");
    let file = d.join("pool/cards/a-topic").join(format!("{}.md", c.id));
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, c.render()).unwrap();
    let mut rebuild = Command::new(env!("CARGO_BIN_EXE_ks"));
    rebuild.args(["index", "rebuild", "--data"]).arg(d.join("pool")).env_remove("KS_EMBED_URL").env("KS_REDIS_URL", &url).env("KS_KEY_PREFIX", &prefix);
    ok(&rebuild.output().unwrap());
    let answers = t.join("answers.yaml");
    fs::write(&answers, "topics: [{id: a-topic, title: A topic, window_days: 180}]\n").unwrap();
    let half_life = |url: &str| {
        for f in ["topics.yaml", "topic-policy.json"] {
            let _ = fs::remove_file(d.join(f));
        }
        let mut c = command(&d, &["init", "--answers", answers.to_str().unwrap()]);
        c.env("KS_REDIS_URL", url).env("KS_KEY_PREFIX", &prefix);
        row(&ok(&feed(c, "")), "a-topic")[1]
    };
    assert_eq!(half_life(&url), 403, "the index is there and fresh");
    assert_eq!(half_life("redis://127.0.0.1:1"), 610, "Redis does not answer");
    fs::write(&file, c.render() + "\n").unwrap();
    assert_eq!(half_life(&url), 610, "the index is older than the cards");
}

/// A subtopic lifts N only for the articles that match it, and only until enough of them were accepted: the limit in
/// `window_notes` leaves it out, and so still holds once a person accepted one.
#[test]
fn the_noted_limit_of_a_topic_with_subtopics_holds_after_the_first_accept() {
    for (half_life, limit) in [(1236, 365), (1235, 364), (816, 241)] {
        let t = Tmp::new();
        let d = t.join("disc");
        ok(&init_from(&t, &d, &format!("topics: [{{id: a-topic, title: A topic, window_days: 365, half_life_days: {half_life}}}]\n")));
        edit(&d, "topics.yaml", "subtopics: []", "subtopics: [{id: s, keywords: [alpha]}]");
        assert_eq!(accepted(&d, &[relevant("first", Some(1))], &WORDS, NO_CARDS), ["first"]);
        let id = candidates(&d)[0]["id"].as_str().unwrap().to_string();
        ok(&ks(&d, &["decide", "--id", &id, "--accept", "--now", NOW], "", false));

        let note = stats(&d).get("window_notes").map(|n| n[0].as_str().unwrap().to_string());
        assert_eq!(note.is_some(), limit < 365, "{note:?}");
        if let Some(note) = note {
            for want in [&format!("only up to {limit} days old"), "half_life_days of 1236 or more", "gap_bonus"] {
                assert!(note.contains(want), "{want:?} missing: {note}");
            }
        }
        // another author: Ann has a history now
        let by_bob = |name, age| {
            let mut v = relevant(name, Some(age));
            v["author"] = json!("Bob");
            v
        };
        assert_eq!(poll(&d, &[by_bob("at-limit", limit), by_bob("past-limit", limit + 1)], NO_CARDS), ["at-limit", "first"], "{:?}", candidates(&d));
    }
}

/// What the closing text says about the title as the only keyword, on one page of listings that all carry it.
#[test]
fn the_title_as_the_only_keyword_can_hold_every_score_under_the_threshold() {
    let items: Vec<Value> = (0..20).map(|n| listed(&format!("a{n}"), &format!("Warehouse logistics: slotting cuts picking errors in week {n}{n}"), Some(0))).collect();
    let t = Tmp::new();
    for (name, core, want) in [("title", &[][..], 0), ("more", &["warehouse logistics", "slotting", "picking errors"], 20)] {
        let d = t.join(name);
        ok(&init_from(&t, &d, "topics: [{id: a-topic, title: Warehouse logistics}]\n"));
        assert_eq!(accepted(&d, &items, core, NO_CARDS).len(), want, "{name}: {:?}", candidates(&d));
    }
}

#[test]
fn the_derived_half_life_is_the_least_that_reaches_the_window() {
    for (window, tau, least) in [(30, 0.55, 102), (90, 0.45, 154), (365, 0.55, 1236), (1460, 0.45, 2496), (180, 0.3, 154), (90, 0.375, 107), (7, 0.65, 129)] {
        let t = Tmp::new();
        let d = t.join("disc");
        ok(&init_from(&t, &d, &format!("topics: [{{id: a-topic, title: A topic, window_days: {window}}}]\nthreshold: {tau}\n")));
        let c = config(&d);
        assert_eq!(c.selection.tau_hi, tau);
        assert!(c.selection.tau_hi_min <= tau, "calibration bounds hold the chosen value");
        let h = topics(&d).topics[0].half_life_days;
        assert_eq!(h, f64::from(least), "window {window} at {tau}");
        assert!(best_score_at(f64::from(window), h) >= tau, "window {window} at {tau}: half-life {h} does not reach it");
        assert!(best_score_at(f64::from(window), h - 1.0) < tau, "window {window} at {tau}: {h} is more than needed");
    }
}

#[test]
fn a_half_life_that_makes_the_window_unreachable_is_reported() {
    let t = Tmp::new();
    let d = t.join("disc");
    let shown = ok(&init_from(&t, &d, "topics: [{id: a-topic, title: A topic, window_days: 180, half_life_days: 90}]\n"));
    assert_eq!(topics(&d).topics[0].half_life_days, 90.0, "what the person wrote is kept");
    assert!(best_score_at(180.0, 90.0) < 0.55);
    assert!(best_score_at(26.0, 90.0) >= 0.55 && best_score_at(27.0, 90.0) < 0.55, "26 is the engine's limit");
    assert_eq!(row(&shown, "a-topic")[..3], [180, 90, 26], "{shown}");
    assert!(shown.contains("a-topic: a half-life of 90 days") && shown.contains("26 days, not 180"), "{shown}");
}

const SESSION: &str = "warehouse-logistics\nWarehouse logistics\nframework-releases\n\n\n\
durable\n\n\n\n\
fast\n90\ncontinuous\n30\n\
\n\
\n\
30\ny\n\
\n";

/// Every phrase is in `text`, each after the one before it.
fn in_order(text: &str, phrases: &[&str]) {
    let mut at = 0;
    for q in phrases {
        at += text[at..].find(q).unwrap_or_else(|| panic!("{q:?} missing after byte {at}:\n{text}"));
    }
}

#[test]
fn asking_reads_the_answers_from_standard_input() {
    let t = Tmp::new();
    let d = t.join("disc");
    let shown = ok(&ks(&d, &["init"], SESSION, true));
    println!("{shown}");
    in_order(
        &shown,
        &[
            "exact phrase",
            "remembers",
            "Topic id [example-topic]",
            "Another topic id",
            "how fast does its advice go stale",
            // each proposal says where it comes from
            "one deployment's starting value [730]",
            "already hold its past articles",
            "scored as 30 days old",
            "one deployment's starting value [180]",
            "one deployment's starting value [180]",
            "one deployment's starting value [90]",
            "Acceptance threshold",
            "engine's default",
            "0.675 / 0.55",
            "needs a half-life of at least 610 days",
            "Automatic tag expansion",
        ],
    );
    let ts = topics(&d);
    let (w, f) = (&ts.topics[0], &ts.topics[1]);
    assert_eq!((w.id.as_str(), w.title.as_str(), w.max_age_days, w.half_life_days), ("warehouse-logistics", "Warehouse logistics", Some(180.0), 610.0));
    // the title proposed from the id, the window typed by hand, the half-life overridden and confirmed
    assert_eq!((f.title.as_str(), f.max_age_days, f.half_life_days), ("Framework releases", Some(30.0), 30.0));
    assert!(shown.contains("only up to 8 days old, not 30") && shown.contains("Keep 30 anyway?"), "{shown}");
    assert_eq!(row(&shown, "framework-releases"), [30, 30, 8, 90], "{shown}");
    assert_eq!(policy(&d)["topics"], json!({"warehouse-logistics": {"current_days": 730}, "framework-releases": {"current_days": 90}}));
    assert_eq!((config(&d).selection.tau_hi, config(&d).scheduler.expand_max_per_topic), (0.55, 0));
}

#[test]
fn only_the_deployments_own_values_are_called_that() {
    let t = Tmp::new();
    let shown = ok(&ks(&t.join("disc"), &["init"], "a-topic\n\n\nbetween\n\nnew\n\n\n\n\n", true));
    in_order(&shown, &["the example value on that page [365]", "for fast topics and 180 for durable ones [180]"]);
    assert!(!shown.contains("proposals are starting values that one deployment"), "{shown}");
}

#[test]
fn a_wrong_answer_is_asked_again_and_an_unconfirmed_override_is_dropped() {
    let t = Tmp::new();
    let d = t.join("disc");
    // bad id, default title, no more topics; bad pace, bad days; new, 180; bad threshold, 0.45; unreachable 20, not
    // confirmed; expansion 2
    let input = "../escape\nlogistics\n\n\nsoon\nfast\nmany\n0\n\n\n180\n0.7\n0.45\n20\n\ntwo\n2\n";
    let shown = ok(&ks(&d, &["init"], input, true));
    let ts = topics(&d);
    assert_eq!(ts.topics.len(), 1);
    assert_eq!((ts.topics[0].id.as_str(), ts.topics[0].title.as_str(), ts.topics[0].max_age_days), ("logistics", "Logistics", Some(180.0)));
    // ceil(180 / log2(0.75 · 0.9 / 0.45)) = 308
    assert_eq!(ts.topics[0].half_life_days, 308.0, "{shown}");
    assert_eq!((config(&d).selection.tau_hi, config(&d).scheduler.expand_max_per_topic), (0.45, 2));
    assert_eq!(policy(&d)["topics"]["logistics"]["current_days"], 180);
    for want in ["letters, digits", "fast, durable or between", "a whole number of days", "above 0.15 and below 0.675", "Keeping 308 days", "0 for off"] {
        assert!(shown.contains(want), "{want:?} missing:\n{shown}");
    }
}

#[test]
fn absurd_answers_are_asked_again() {
    let t = Tmp::new();
    let d = t.join("disc");
    let long = "a".repeat(300);
    // an id too long, one that differs only by case; 4294967295 days twice; a threshold that needs a half-life of
    // 16,782 days; a half-life typed too long; a flood of channels
    let input = format!("{long}\nLogistics\n\nlogistics\n\nfast\n4294967295\n\n\n4294967295\n180\n0.67\n0.55\n99999\n\n1000000\n0\n");
    let shown = ok(&ks(&d, &["init"], &input, true));
    let ts = topics(&d);
    assert_eq!((ts.topics.len(), ts.topics[0].max_age_days, ts.topics[0].half_life_days), (1, Some(180.0), 610.0), "{shown}");
    assert_eq!((config(&d).selection.tau_hi, config(&d).scheduler.expand_max_per_topic), (0.55, 0));
    for want in ["at most 100 characters", "is there already", "1 to 10000", "more than 10000 days", "0 to 100"] {
        assert!(shown.contains(want), "{want:?} missing:\n{shown}");
    }
    assert!(!shown.contains("Keep "), "nothing absurd is offered for confirmation:\n{shown}");
}

#[test]
fn input_that_ends_before_the_last_answer_writes_nothing() {
    let t = Tmp::new();
    let lines: Vec<&str> = SESSION.split_inclusive('\n').collect();
    for n in 0..lines.len() {
        let d = t.join(&format!("after-{n}"));
        let o = ks(&d, &["init"], &lines[..n].concat(), true);
        refused(&o, &["nothing was written"]);
        assert!(!d.exists(), "after {n} answers");
    }
}

#[test]
fn a_directory_that_has_its_topics_or_policy_is_refused_before_the_first_question() {
    for (name, text) in [("topics.yaml", "topics: []\n"), ("topic-policy.json", r#"{"version":1,"default_current_days":365,"topics":{}}"#)] {
        let t = Tmp::new();
        let d = t.join("disc");
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join(name), text).unwrap();
        for o in [ks(&d, &["init"], SESSION, true), init_from(&t, &d, ANSWERS)] {
            refused(&o, &[name, "othing was written", "--no-ask"]);
            assert!(!out(&o).contains("Topic id"), "{}", out(&o));
        }
        assert_eq!(names(&d), [name]);
        assert_eq!(fs::read_to_string(d.join(name)).unwrap(), text);
        // nobody asked: still the templates that are missing
        ok(&ks(&d, &["init", "--no-ask"], "", true));
        assert_eq!(fs::read_to_string(d.join(name)).unwrap(), text);
    }
}

/// One topic, fast, new, 180 days, the derived half-life; nothing after that.
const ONE_TOPIC: &str = "a-topic\n\n\nfast\n\nnew\n180\n\n";

#[test]
fn a_kept_discovery_yaml_sets_the_threshold_and_is_not_asked_about() {
    // ceil(180 / log2(0.75 · N / τ)): N is 0.9 without a card index and can reach 1 with one
    for (yaml, half_life, shows) in [
        ("selection: {tau_hi: 0.5}\nscheduler: {expand_max_per_topic: 2}\n", 416.0, "0.5"),
        ("cards: {data: pool, novelty: file}\n", 403.0, "0.55"),
        ("cards: {data: bare, novelty: file}\n", 610.0, "0.55"),
        ("cards: {data: pool, novelty: off}\n", 610.0, "0.55"),
        ("selection: {novelty_neutral: 1.0}\n", 403.0, "0.55"),
    ] {
        let t = Tmp::new();
        let d = t.join("disc");
        pool(&d, "pool", true);
        pool(&d, "bare", false);
        fs::write(d.join("discovery.yaml"), yaml).unwrap();
        let shown = ok(&ks(&d, &["init"], ONE_TOPIC, true));
        in_order(&shown, &["discovery.yaml is there already", &format!("threshold {shows} "), "Topic id"]);
        assert!(!shown.contains("Acceptance threshold:") && !shown.contains("Automatic tag expansion:"), "{shown}");
        assert_eq!(topics(&d).topics[0].half_life_days, half_life, "{yaml}{shown}");
        assert_eq!(fs::read_to_string(d.join("discovery.yaml")).unwrap(), yaml);
        assert_eq!(row(&shown, "a-topic"), [180, half_life as u64, 180, 180], "{shown}");
        assert!(stats(&d).get("window_notes").is_none(), "{yaml}: {}", stats(&d));

        // the same from a file; an answer that the kept file overrules is refused
        for f in ["topics.yaml", "topic-policy.json"] {
            fs::remove_file(d.join(f)).unwrap();
        }
        let one = "topics: [{id: a-topic, title: A topic, window_days: 180}]\n";
        refused(&init_from(&t, &d, &format!("{one}threshold: 0.45\n")), &["0.45", shows, "discovery.yaml"]);
        refused(&init_from(&t, &d, &format!("{one}expand_max_per_topic: 7\n")), &["expand_max_per_topic", "discovery.yaml"]);
        assert_eq!(names(&d), ["bare", "discovery.yaml", "pool"]);
        ok(&init_from(&t, &d, one));
        assert_eq!(topics(&d).topics[0].half_life_days, half_life);
    }
}

#[test]
fn a_window_out_of_reach_of_the_kept_threshold_is_asked_again_at_once() {
    let t = Tmp::new();
    let d = t.join("disc");
    fs::create_dir_all(&d).unwrap();
    fs::write(d.join("discovery.yaml"), "selection: {tau_hi: 0.65, unknown_age_days: 45}\n").unwrap();
    // 1460 days would need ceil(1460 / log2(0.675 / 0.65)) = 26,814 days of half-life
    let shown = ok(&ks(&d, &["init"], "a-topic\n\n\nfast\n\nnew\n1460\n180\n\n", true));
    in_order(&shown, &["collection window in days", "more than 10000 days", "collection window in days", "Half-life:"]);
    assert_eq!((topics(&d).topics[0].max_age_days, topics(&d).topics[0].half_life_days), (Some(180.0), 3306.0), "{shown}");
    // the age of an undated article is the kept file's, in the question and in the closing text
    assert_eq!((shown.matches("scored as 45 days old").count(), shown.contains("30 days old")), (2, false), "{shown}");
}

#[test]
fn a_calibrated_threshold_is_the_one_the_files_are_written_for() {
    let t = Tmp::new();
    for (name, kept) in [("alone", None), ("with-config", Some("selection: {tau_hi: 0.55}\n"))] {
        let d = t.join(name);
        fs::create_dir_all(&d).unwrap();
        let step = json!({"at": NOW, "tau_hi_old": 0.55, "tau_hi_new": 0.55 + 0.05, "precision": 0.5, "samples": 5, "near_band_accept_rate": null, "near_band_samples": 0, "reason": "r"});
        fs::write(d.join("calibration.jsonl"), format!("{step}\n")).unwrap();
        if let Some(yaml) = kept {
            fs::write(d.join("discovery.yaml"), yaml).unwrap();
        }
        // without a discovery.yaml the tag expansion is still asked
        let input = if kept.is_some() { ONE_TOPIC.to_string() } else { format!("{ONE_TOPIC}\n") };
        let shown = ok(&ks(&d, &["init"], &input, true));
        in_order(&shown, &["calibration.jsonl", "0.6 ", "Topic id"]);
        assert!(!shown.contains("Acceptance threshold:") && !shown.contains("0.60000"), "{shown}");
        // ceil(180 / log2(0.675 / 0.6))
        assert_eq!(topics(&d).topics[0].half_life_days, 1060.0);
        assert!((config(&d).selection.tau_hi - if kept.is_some() { 0.55 } else { 0.6 }).abs() < 1e-9);
        assert!(stats(&d).get("window_notes").is_none(), "{}", stats(&d));
        // stats goes by it too: a half-life that is enough at 0.55 is not at 0.6
        edit(&d, "topics.yaml", "half_life_days: 1060", "half_life_days: 610 ");
        let notes = stats(&d)["window_notes"].to_string();
        assert!(["τ_hi 0.6,", "103 days", "1060"].iter().all(|w| notes.contains(w)), "{notes}");
    }
}

#[test]
fn a_kept_threshold_that_no_unjudged_source_reaches_is_refused() {
    let t = Tmp::new();
    for (name, cards, why) in [("none", "", "0.675"), ("unusable", "cards: {data: bare, novelty: file}\n", "no vocabulary")] {
        let d = t.join(name);
        pool(&d, "bare", false);
        fs::write(d.join("discovery.yaml"), format!("selection: {{tau_hi: 0.7}}\n{cards}")).unwrap();
        for o in [ks(&d, &["init"], ONE_TOPIC, true), init_from(&t, &d, ANSWERS)] {
            refused(&o, &["0.7", "0.675", "at any age", why]);
            assert!(!out(&o).contains("Topic id"), "{}", out(&o));
        }
        assert_eq!(names(&d), ["bare", "discovery.yaml"]);
    }
    // an index that opens lifts N to 1, and so the most such a source scores to 0.75
    let d = t.join("usable");
    pool(&d, "pool", true);
    fs::write(d.join("discovery.yaml"), "selection: {tau_hi: 0.7}\ncards: {data: pool, novelty: file}\n").unwrap();
    ok(&init_from(&t, &d, ANSWERS));
}

/// `max_age_days` does not widen what a search provider asks for: the closing text names the settings that do.
#[test]
fn the_closing_text_names_the_date_limits_of_the_search_providers() {
    let t = Tmp::new();
    let shown = ok(&init_from(&t, &t.join("disc"), "topics: [{id: a-topic, title: A topic, history: new}]\n"));
    let engine = DiscoveryConfig::parse("providers:\n  google: {builtin: google, kinds: [google.search]}\n").unwrap();
    let google = format!("window_days: {}", engine.providers["google"].window_days);
    let brave = format!("api.freshness: {}", ApiSearchConfig::default().freshness);
    in_order(&shown, &["Before you enable a provider", &brave, &google, "ks does not enforce"]);
}

#[test]
fn the_printed_policy_path_survives_a_shell() {
    let t = Tmp::new();
    for name in ["plain", "it's a $HOME; dir"] {
        let d = t.join(name);
        let shown = ok(&init_from(&t, &d, ANSWERS));
        let word = shown.lines().find_map(|l| l.split_once("--topic-policy ")).unwrap().1;
        let o = Command::new("/bin/sh").args(["-c", &format!("printf '%s|' {word}")]).output().unwrap();
        assert_eq!(ok(&o), format!("{}|", d.join("topic-policy.json").display()), "{word}");
    }
}

/// The last file cannot be made (a link to nowhere has its name): the two before it do not stay.
#[test]
fn a_write_that_fails_half_way_leaves_nothing_behind() {
    let t = Tmp::new();
    let d = t.join("disc");
    fs::create_dir_all(&d).unwrap();
    std::os::unix::fs::symlink("nowhere", d.join("topic-policy.json")).unwrap();
    refused(&init_from(&t, &d, ANSWERS), &["topic-policy.json"]);
    assert_eq!(names(&d), ["topic-policy.json"]);
}

#[test]
fn a_bad_answers_file_is_refused_and_nothing_is_written() {
    const ONE: &str = "topics: [{id: a, title: A topic}]\n";
    let cases: [(&str, String, &str); 19] = [
        ("yaml", "topics: [".into(), "answers"),
        ("no topics", "topics: []\n".into(), "at least one topic"),
        ("unknown key", format!("{ONE}treshold: 0.5\n"), "treshold"),
        ("unknown pace", "topics: [{id: a, title: A topic, pace: slow}]\n".into(), "slow"),
        ("path in id", "topics: [{id: ../a, title: A topic}]\n".into(), "letters, digits"),
        ("long id", format!("topics: [{{id: {}, title: A topic}}]\n", "a".repeat(101)), "at most 100 characters"),
        ("twice", "topics: [{id: a, title: A topic}, {id: a, title: B topic}]\n".into(), "twice"),
        ("twice but for case", "topics: [{id: foo, title: A topic}, {id: Foo, title: B topic}]\n".into(), "twice"),
        ("no word in title", "topics: [{id: a, title: '--'}]\n".into(), "title"),
        // no card index: 0.75 · 0.9 is the most an unjudged source scores
        ("threshold high", format!("{ONE}threshold: 0.7\n"), "below 0.675"),
        ("threshold a hair under", format!("{ONE}threshold: 0.6749999999\n"), "more than 10000 days"),
        ("threshold low", format!("{ONE}threshold: 0.1\n"), "above 0.15"),
        ("threshold nan", format!("{ONE}threshold: .nan\n"), "above 0.15"),
        ("window zero", "topics: [{id: a, title: A topic, window_days: 0}]\n".into(), "window_days"),
        ("half-life zero", "topics: [{id: a, title: A topic, half_life_days: 0}]\n".into(), "half_life_days"),
        ("window huge", "topics: [{id: a, title: A topic, window_days: 10001}]\n".into(), "window_days"),
        ("currency huge", "topics: [{id: a, title: A topic, current_days: 10001}]\n".into(), "current_days"),
        ("half-life huge", "topics: [{id: a, title: A topic, half_life_days: 10001}]\n".into(), "half_life_days"),
        ("expansion huge", format!("{ONE}expand_max_per_topic: 101\n"), "0 to 100"),
    ];
    for (what, yaml, phrase) in cases {
        let t = Tmp::new();
        let d = t.join("disc");
        let o = init_from(&t, &d, &yaml);
        assert_eq!(o.status.code(), Some(2), "{what}: {}", out(&o));
        assert!(err(&o).contains("answers") && err(&o).contains(phrase), "{what}: {}", err(&o));
        assert!(!d.exists(), "{what}: nothing may be written");
    }
    let t = Tmp::new();
    let o = ks(&t.join("disc"), &["init", "--answers", t.join("none.yaml").to_str().unwrap()], "", false);
    assert_eq!(o.status.code(), Some(2));
    assert!(err(&o).contains("none.yaml"), "{}", err(&o));
}

#[test]
fn stats_says_when_a_window_cannot_be_reached() {
    let t = Tmp::new();
    let d = t.join("disc");
    // the example topic of a plain init: a 365-day window with a 90-day half-life. The bonus of its subtopic is left out
    ok(&ks(&d, &["init"], "", false));
    let notes = stats(&d)["window_notes"].clone();
    let note = notes[0].as_str().unwrap_or_else(|| panic!("no note: {notes}"));
    for want in ["example-topic", "max_age_days 365", "half_life_days 90", "τ_hi 0.55", "a dated article", "26 days", "1236", "gap_bonus"] {
        assert!(note.contains(want), "{want:?} missing: {note}");
    }
    let topic = |half_life: u32, window: &str| format!("topics:\n  - {{id: a, title: A topic, half_life_days: {half_life}, max_age_days: {window}}}\n");
    let note_for = |discovery: &str, topics: &str| {
        fs::write(d.join("discovery.yaml"), discovery).unwrap();
        fs::write(d.join("topics.yaml"), topics).unwrap();
        stats(&d).get("window_notes").map(|n| n[0].as_str().unwrap().to_string())
    };
    pool(&d, "pool", true);
    const INDEX: &str = "cards: {data: pool, novelty: file}\n";
    // consistent: silent
    for (discovery, topics) in [("", topic(1236, "365")), ("", topic(90, "26")), ("", topic(90, "null")), ("", "topics: []\n".to_string()), (INDEX, topic(816, "365")), (INDEX, topic(90, "40"))] {
        assert_eq!(note_for(discovery, &topics), None, "{discovery}{topics}");
    }
    // the same topics one step past it
    for (discovery, topics, want) in [
        ("", topic(1235, "365"), &["364 days", "1236"][..]),
        ("", topic(90, "27"), &["26 days", "92"]),
        ("", topic(816, "365"), &["241 days", "1236"]),
        (INDEX, topic(815, "365"), &["364 days", "816"]),
        (INDEX, topic(90, "41"), &["40 days", "92"]),
        ("selection: {tau_hi: 0.449}\n", topic(90, "365"), &["τ_hi 0.449,", "52 days"]),
        // no unjudged source reaches the threshold at any age
        ("selection: {tau_hi: 0.7}\n", topic(90, "40"), &["at no age", "0.675"]),
        ("selection: {tau_hi: 0.8}\ncards: {data: pool, novelty: file}\n", topic(90, "40"), &["at no age", "0.75"]),
        // only half-lives beyond anything sensible would do
        ("selection: {tau_hi: 0.674999}\n", topic(90, "40"), &["0 days"]),
    ] {
        let note = note_for(discovery, &topics).unwrap_or_else(|| panic!("no note: {discovery}{topics}"));
        assert!(want.iter().all(|w| note.contains(w)), "{want:?}: {note}");
        assert!(!discovery.contains("0.674999") || !note.contains("or more"), "{note}");
    }
    // the files that init writes from answers are consistent
    let d2 = t.join("answered");
    ok(&init_from(&t, &d2, ANSWERS));
    assert!(stats(&d2).get("window_notes").is_none(), "{}", stats(&d2));
}

/// A card of `topic`, 100 days old, that passes the card gate.
fn served_card(topic: &str) -> Card {
    let mut c = Card::new(&format!("https://cards.example/{topic}"));
    c.title = Some(format!("Redis notes for {topic}"));
    c.topic = Some(topic.into());
    c.published_at = Some(day(system_now() - 100 * DAY));
    c.evidence_type = Some("tutorial".into());
    c.tech_keywords = vec!["redis".into(), "ttl".into(), "kafka".into()];
    (c.entities, c.new_terms) = (vec!["redis".into()], vec!["ttl".into(), "kafka".into()]);
    // problem keywords need Hangul to pass the card gate
    c.problems = vec!["가나다".into(), "라마바".into()];
    c.summary = vec!["the first line of the summary".into(), "the second line of the summary".into(), "the third line of the summary".into()];
    c.limits = "one line about the limits".into();
    c
}

/// The policy file `init` writes, loaded by `ks mcp serve --topic-policy` and used on two cards of the same age.
#[tokio::test(flavor = "multi_thread")]
async fn mcp_serve_takes_the_generated_policy() {
    let t = Tmp::new();
    let d = t.join("disc");
    ok(&init_from(&t, &d, ANSWERS));
    let data = t.join("data");
    fs::create_dir_all(data.join("vocab")).unwrap();
    fs::write(data.join("vocab/terms.json"), r#"{"version":1,"terms":[{"term":"redis","facet":"entity","aliases":[]}]}"#).unwrap();
    for topic in ["warehouse-logistics", "framework-releases"] {
        let c = served_card(topic);
        fs::create_dir_all(data.join("cards").join(topic)).unwrap();
        fs::write(data.join("cards").join(topic).join(format!("{}.md", c.id)), c.render()).unwrap();
    }
    let transport = TokioChildProcess::new(tokio::process::Command::new(env!("CARGO_BIN_EXE_ks")).configure(|c| {
        c.args(["mcp", "serve", "--backend", "file", "--data"]).arg(&data).arg("--topic-policy").arg(d.join("topic-policy.json"));
        c.env_remove("KS_EMBED_URL").env("KS_REDIS_URL", "redis://127.0.0.1:1");
    }))
    .unwrap();
    let client = tokio::time::timeout(Duration::from_secs(30), ().serve(transport)).await.expect("initialize timed out").expect("initialize");
    let params = CallToolRequestParams::new("ks_search").with_arguments(json!({"terms": ["redis"], "query": "redis"}).as_object().unwrap().clone());
    let r = tokio::time::timeout(Duration::from_secs(30), client.call_tool(params)).await.expect("call timed out").expect("call");
    let text: String = r.content.iter().filter_map(|b| b.as_text().map(|t| t.text.clone())).collect();
    let v: Value = serde_json::from_str(&text).unwrap_or_else(|e| panic!("{e}: {text}"));
    let mut got: Vec<(String, String, u64)> = v["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| (c["topic"].as_str().unwrap().into(), c["period"]["status"].as_str().unwrap().into(), c["period"]["current_days"].as_u64().unwrap()))
        .collect();
    got.sort();
    assert_eq!(got, [("framework-releases".to_string(), "beyond".to_string(), 90), ("warehouse-logistics".to_string(), "within".to_string(), 730)], "{v}");
    client.cancel().await.unwrap();
}
