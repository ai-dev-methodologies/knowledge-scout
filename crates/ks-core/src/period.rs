//! How long a topic's cards stay current: the policy file of `ks mcp serve --topic-policy` and the verdict on one card.
//! The file is the operator's: `{"version": 1, "default_current_days": 365, "topics": {"<id>": {"current_days": 90}}}`.
use crate::discovery::clock::{parse_ts, Ts, DAY};
use crate::{Error, Result};
use serde::de::{Error as _, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;

/// The policy format this `ks` reads.
const POLICY_VERSION: u32 = 1;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    pub version: u32,
    default_current_days: u32,
    #[serde(deserialize_with = "topics_once")]
    topics: BTreeMap<String, TopicPeriod>,
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
struct TopicPeriod {
    current_days: u32,
}

/// The topics, each named once: a map read the usual way keeps the last of two entries and says nothing.
fn topics_once<'de, D: Deserializer<'de>>(d: D) -> std::result::Result<BTreeMap<String, TopicPeriod>, D::Error> {
    struct Once;
    impl<'de> Visitor<'de> for Once {
        type Value = BTreeMap<String, TopicPeriod>;
        fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
            f.write_str("a map of topics")
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> std::result::Result<Self::Value, A::Error> {
            let mut topics = BTreeMap::new();
            while let Some((id, period)) = map.next_entry::<String, TopicPeriod>()? {
                if topics.contains_key(&id) {
                    return Err(A::Error::custom(format!("topic `{id}` is there twice")));
                }
                topics.insert(id, period);
            }
            Ok(topics)
        }
    }
    d.deserialize_map(Once)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    /// Published no longer ago than the topic's cards stay current.
    Within,
    Beyond,
    /// No publication date, or one that cannot be read.
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Period {
    pub status: Status,
    pub age_days: Option<i64>,
    pub current_days: u32,
}

impl Policy {
    /// The policy in `path`. A file that cannot be read or parsed, another version, a topic written twice, or a number
    /// of days that is not positive is an error, never a policy that does less.
    pub fn load(path: &Path) -> Result<Policy> {
        let refuse = |why: String| Error::msg(format!("topic policy {}: {why}", path.display()));
        let text = std::fs::read_to_string(path).map_err(|e| refuse(e.to_string()))?;
        let policy: Policy = serde_json::from_str(&text).map_err(|e| refuse(e.to_string()))?;
        // serde also fills a struct from an array, in the order of its fields: values without names are not a policy
        let raw: Value = serde_json::from_str(&text).map_err(|e| refuse(e.to_string()))?;
        if !raw["topics"].as_object().is_some_and(|topics| topics.values().all(Value::is_object)) {
            return Err(refuse("the policy and each topic must be an object with named keys".into()));
        }
        if policy.version != POLICY_VERSION {
            return Err(refuse(format!("version {} is not {POLICY_VERSION}", policy.version)));
        }
        if policy.default_current_days == 0 || policy.topics.values().any(|t| t.current_days == 0) {
            return Err(refuse("default_current_days and current_days must be positive".into()));
        }
        Ok(policy)
    }
}

/// Whether a card of `topic` published at `published_at` is still current on the UTC day of `today`. The age is counted
/// in whole days, and a date after `today` is age 0. The day the card was collected says nothing about its publication,
/// so it is not read.
pub fn verdict(topic: Option<&str>, published_at: Option<&str>, policy: &Policy, today: Ts) -> Period {
    let current_days = topic.and_then(|t| policy.topics.get(t)).map_or(policy.default_current_days, |t| t.current_days);
    let age_days = published_at.and_then(parse_ts).map(|p| (today.div_euclid(DAY) - p.div_euclid(DAY)).max(0));
    let status = match age_days {
        None => Status::Unknown,
        Some(age) if age > i64::from(current_days) => Status::Beyond,
        Some(_) => Status::Within,
    };
    Period { status, age_days, current_days }
}
