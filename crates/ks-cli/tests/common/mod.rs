//! What the stdio and HTTP MCP tests share for `ks mcp serve --topic-policy`.
use ks_core::card::{card_id, Card};
use ks_core::discovery::clock::{day, parse_ts, system_now, DAY};
use serde_json::{json, Value};
use std::fs;
use std::path::Path;

pub const POLICY: &str = r#"{"version":1,"default_current_days":365,"topics":{"fast-topic":{"current_days":90},"slow-topic":{"current_days":730}}}"#;

/// Policy files `ks mcp serve` must not start with; `None`: the file does not exist.
pub const BAD_POLICIES: [(&str, Option<&str>); 6] = [
    ("missing", None),
    ("parse", Some("{")),
    ("version", Some(r#"{"version":2,"default_current_days":365,"topics":{}}"#)),
    ("zero-default", Some(r#"{"version":1,"default_current_days":0,"topics":{}}"#)),
    ("zero-topic", Some(r#"{"version":1,"default_current_days":365,"topics":{"fast-topic":{"current_days":0}}}"#)),
    ("negative-topic", Some(r#"{"version":1,"default_current_days":365,"topics":{"fast-topic":{"current_days":-90}}}"#)),
];

pub fn days_ago(n: i64) -> String {
    day(system_now() - n * DAY)
}

/// A card and what `ks_search` must say about it under `POLICY`: (card, status, current_days).
pub type Dated = (Card, &'static str, u64);

/// One card per verdict and window: `base`'s text with its own id, topic and publication date.
pub fn dated(base: &Card) -> Vec<Dated> {
    [
        ("fresh", "fast-topic", Some(10), "within", 90),
        ("old", "fast-topic", Some(100), "beyond", 90),
        ("same-age-slower-topic", "slow-topic", Some(100), "within", 730),
        ("undated", "fast-topic", None, "unknown", 90),
        ("unlisted-topic", "other-topic", Some(100), "within", 365),
        ("unlisted-topic-old", "other-topic", Some(400), "beyond", 365),
        ("future", "fast-topic", Some(-30), "within", 90),
    ]
    .into_iter()
    .map(|(name, topic, age, status, current)| {
        let mut c = base.clone();
        c.card_key = format!("https://dated.example/{name}");
        c.id = card_id(&c.card_key);
        c.source_url = c.source_url.is_some().then(|| c.card_key.clone());
        c.topic = Some(topic.into());
        c.published_at = age.map(days_ago);
        // collected long ago: a verdict must not read it
        c.collected_at = Some("2000-01-01".into());
        (c, status, current)
    })
    .collect()
}

pub fn write_card(data: &Path, c: &Card) {
    let dir = data.join("cards").join(c.topic.as_deref().unwrap());
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join(format!("{}.md", c.id)), c.render()).unwrap();
}

/// `with` (a server with `POLICY`) is `without` (a server without one) plus `topic`, `published_at` and `period` on every
/// candidate and `period_policy` at the top: the same candidates in the same order with the same ranks.
pub fn assert_periods(with: &Value, without: &Value, expect: &[Dated]) {
    let as_of = with["period_policy"]["as_of"].as_str().unwrap_or_else(|| panic!("no period_policy: {with}"));
    // (the day may turn over between the answer and this check)
    assert!(as_of == days_ago(0) || as_of == days_ago(1), "{as_of}");
    assert_eq!(with["period_policy"], json!({"version": 1, "as_of": as_of}));
    let mut rest = with.clone();
    rest.as_object_mut().unwrap().remove("period_policy");
    for c in rest["candidates"].as_array_mut().unwrap() {
        let id = c["id"].as_str().unwrap().to_string();
        let (card, status, current) = expect.iter().find(|x| x.0.id == id).unwrap_or_else(|| panic!("unexpected candidate {id}"));
        let age = card.published_at.as_deref().map(|d| ((parse_ts(as_of).unwrap() - parse_ts(d).unwrap()) / DAY).max(0));
        let o = c.as_object_mut().unwrap();
        assert_eq!(o.remove("topic"), Some(json!(card.topic)), "{id}");
        assert_eq!(o.remove("published_at"), Some(json!(card.published_at)), "{id}");
        assert_eq!(o.remove("period"), Some(json!({"status": status, "age_days": age, "current_days": current})), "{id}");
    }
    assert_eq!(&rest, without);
}
