//! The topic policy: how long a topic's cards stay current, and the verdict on one card.
use ks_core::discovery::clock::{parse_ts, Ts, HOUR};
use ks_core::period::{verdict, Period, Policy, Status};
use serde_json::json;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

const POLICY: &str = r#"{"version":1,"default_current_days":365,"topics":{"fast-topic":{"current_days":90},"slow-topic":{"current_days":730}}}"#;

/// 2026-06-30, in the afternoon: the time of day must not change an age.
fn today() -> Ts {
    parse_ts("2026-06-30").unwrap() + 13 * HOUR
}

/// A new file per call: the tests of one process run side by side.
fn file(tag: &str, text: &str) -> PathBuf {
    static N: AtomicUsize = AtomicUsize::new(0);
    let p = std::env::temp_dir().join(format!("ks-period-{}-{tag}-{}.json", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
    fs::write(&p, text).unwrap();
    p
}

fn policy() -> Policy {
    let p = file("good", POLICY);
    let got = Policy::load(&p).unwrap();
    fs::remove_file(p).unwrap();
    got
}

fn judge(topic: Option<&str>, published_at: Option<&str>) -> Period {
    verdict(topic, published_at, &policy(), today())
}

fn period(status: Status, age_days: Option<i64>, current_days: u32) -> Period {
    Period { status, age_days, current_days }
}

#[test]
fn the_window_itself_is_within_and_one_day_more_is_beyond() {
    assert_eq!(judge(Some("fast-topic"), Some("2026-04-01")), period(Status::Within, Some(90), 90));
    assert_eq!(judge(Some("fast-topic"), Some("2026-03-31")), period(Status::Beyond, Some(91), 90));
}

#[test]
fn each_topic_has_its_own_window() {
    assert_eq!(judge(Some("fast-topic"), Some("2026-01-01")), period(Status::Beyond, Some(180), 90));
    assert_eq!(judge(Some("slow-topic"), Some("2026-01-01")), period(Status::Within, Some(180), 730));
}

#[test]
fn a_topic_the_policy_does_not_name_gets_the_default() {
    for topic in [Some("other-topic"), None] {
        assert_eq!(judge(topic, Some("2025-06-30")), period(Status::Within, Some(365), 365), "{topic:?}");
        assert_eq!(judge(topic, Some("2025-06-29")), period(Status::Beyond, Some(366), 365), "{topic:?}");
    }
}

#[test]
fn no_date_or_an_unreadable_date_is_unknown() {
    for date in [None, Some(""), Some("null"), Some("soon"), Some("2026"), Some("2026-13-01"), Some("2026-02-30"), Some("2026-06-01T25:00:00Z")] {
        assert_eq!(judge(Some("fast-topic"), date), period(Status::Unknown, None, 90), "{date:?}");
    }
}

#[test]
fn a_future_date_counts_as_age_zero() {
    assert_eq!(judge(Some("fast-topic"), Some("2027-01-01")), period(Status::Within, Some(0), 90));
}

#[test]
fn a_timestamp_counts_whole_days() {
    // one hour before midnight of the day before: one day old, although less than 24 hours have passed at 13:00
    assert_eq!(judge(Some("fast-topic"), Some("2026-06-29T23:00:00Z")), period(Status::Within, Some(1), 90));
    assert_eq!(judge(Some("fast-topic"), Some("2026-06-30T23:00:00Z")), period(Status::Within, Some(0), 90));
}

#[test]
fn a_period_is_written_as_status_age_and_window() {
    assert_eq!(json!(judge(Some("fast-topic"), Some("2026-06-27"))), json!({"status": "within", "age_days": 3, "current_days": 90}));
    assert_eq!(json!(judge(Some("fast-topic"), Some("2000-01-01")))["status"], json!("beyond"));
    assert_eq!(json!(judge(Some("fast-topic"), None)), json!({"status": "unknown", "age_days": null, "current_days": 90}));
}

#[test]
fn load_reads_the_version() {
    assert_eq!(policy().version, 1);
}

#[test]
fn load_refuses_what_it_cannot_use() {
    let missing = std::env::temp_dir().join(format!("ks-period-{}-none.json", std::process::id()));
    let e = Policy::load(&missing).unwrap_err().to_string();
    assert!(e.contains("topic policy") && e.contains(&missing.display().to_string()), "{e}");

    let cases = [
        ("not-json", "version: 1"),
        ("empty", ""),
        ("version-2", r#"{"version":2,"default_current_days":365,"topics":{}}"#),
        ("no-version", r#"{"default_current_days":365,"topics":{}}"#),
        ("no-default", r#"{"version":1,"topics":{}}"#),
        ("no-topics", r#"{"version":1,"default_current_days":365}"#),
        ("default-zero", r#"{"version":1,"default_current_days":0,"topics":{}}"#),
        ("default-negative", r#"{"version":1,"default_current_days":-1,"topics":{}}"#),
        ("topic-zero", r#"{"version":1,"default_current_days":365,"topics":{"a":{"current_days":0}}}"#),
        ("topic-negative", r#"{"version":1,"default_current_days":365,"topics":{"a":{"current_days":-5}}}"#),
        ("topic-fraction", r#"{"version":1,"default_current_days":365,"topics":{"a":{"current_days":1.5}}}"#),
        ("topic-empty", r#"{"version":1,"default_current_days":365,"topics":{"a":{}}}"#),
        // one of the two would be dropped in silence
        ("topic-twice", r#"{"version":1,"default_current_days":365,"topics":{"a":{"current_days":90},"b":{"current_days":90},"a":{"current_days":180}}}"#),
        ("topics-twice", r#"{"version":1,"default_current_days":365,"topics":{},"topics":{"a":{"current_days":90}}}"#),
        // values without their names
        ("array", r#"[1,365,{"a":{"current_days":90}}]"#),
        ("topic-array", r#"{"version":1,"default_current_days":365,"topics":{"a":[90]}}"#),
        ("topics-array", r#"{"version":1,"default_current_days":365,"topics":[]}"#),
        // a misspelled key must not be dropped in silence
        ("unknown-key", r#"{"version":1,"default_current_days":365,"topics":{},"default_days":30}"#),
        ("unknown-topic-key", r#"{"version":1,"default_current_days":365,"topics":{"a":{"current_days":30,"days":1}}}"#),
    ];
    for (tag, text) in cases {
        let p = file(tag, text);
        let got = Policy::load(&p);
        fs::remove_file(&p).unwrap();
        let e = got.expect_err(tag).to_string();
        assert!(e.contains("topic policy") && e.contains(&p.display().to_string()), "{tag}: {e}");
    }
}
