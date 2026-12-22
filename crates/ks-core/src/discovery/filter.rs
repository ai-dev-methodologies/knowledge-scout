//! Hard filters: deterministic rules applied before scoring. A *drop* (already known, not an article) is not a
//! candidate at all and leaves no row; a *reject* (language, exclude keyword, too old) is recorded as an auto-reject
//! with its reason, so the rule that removed an article can be read back.
use super::clock::{Ts, DAY};
use super::config::Topic;
use super::provider::PollItem;
use super::score::{tokenize, Doc};
use super::store::State;
use std::collections::HashSet;
use url::Url;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Pass,
    /// Not recorded.
    Drop(String),
    /// Recorded as an auto-reject with this reason.
    Reject(String),
}

/// The ids and normalized titles discovery already knows.
#[derive(Debug, Clone, Default)]
pub struct Known {
    ids: HashSet<String>,
    titles: HashSet<String>,
}

impl Known {
    /// Candidates, the cards we have, fetch events and the queue.
    pub fn from_state(st: &State) -> Known {
        let mut k = Known::default();
        for c in st.candidates.values() {
            k.insert(&c.id, &c.title);
        }
        k.ids.extend(st.known_cards.iter().cloned());
        k.ids.extend(st.events.iter().map(|e| e.id.clone()));
        k.ids.extend(st.queue.keys().cloned());
        k
    }

    pub fn insert(&mut self, id: &str, title: &str) {
        self.ids.insert(id.to_string());
        if let Some(t) = normalized_title(title) {
            self.titles.insert(t);
        }
    }

    pub fn has_id(&self, id: &str) -> bool {
        self.ids.contains(id)
    }
}

/// First path segments of list, search, account and navigation pages.
const NON_ARTICLE_ROOTS: &[&str] = &[
    "tag",
    "tags",
    "topic",
    "topics",
    "search",
    "m",
    "me",
    "about",
    "membership",
    "plans",
    "signin",
    "login",
    "signup",
    "followers",
    "following",
    "lists",
    "list",
    "archive",
    "settings",
    "notifications",
    "explore",
    "hashtag",
    "category",
    "categories",
];
/// Second segments under a Medium `@author` that are not a post.
const PROFILE_PAGES: &[&str] = &["lists", "list", "about", "followers", "following", "has-recommended"];
const ASSET_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "gif", "svg", "webp", "ico", "css", "js", "json", "xml", "rss", "zip", "mp3", "mp4"];

/// False for list, profile, search, sign-in and asset URLs: pages that are not one article.
pub fn is_article_url(canonical: &str) -> bool {
    let Ok(u) = Url::parse(canonical) else { return false };
    let host = u.host_str().unwrap_or("");
    if host == "google.com" || host.ends_with(".google.com") {
        return false;
    }
    let segs: Vec<String> = u.path_segments().into_iter().flatten().filter(|s| !s.is_empty()).map(str::to_lowercase).collect();
    let (Some(first), Some(last)) = (segs.first(), segs.last()) else { return false };
    if last.rsplit_once('.').is_some_and(|(_, ext)| ASSET_EXTENSIONS.contains(&ext)) {
        return false;
    }
    if NON_ARTICLE_ROOTS.contains(&first.as_str()) {
        return false;
    }
    if first.starts_with('@') {
        return segs.len() >= 2 && !PROFILE_PAGES.contains(&segs[1].as_str());
    }
    true
}

/// `ko` when Hangul makes up at least a fifth of the letters, `en` when Latin letters make up at least 80 %, `other`
/// otherwise, `None` without letters. A script test: it cannot tell English from another Latin-script language.
pub fn script_language(text: &str) -> Option<&'static str> {
    let (mut hangul, mut latin, mut total) = (0usize, 0usize, 0usize);
    for c in text.chars().filter(|c| c.is_alphabetic()) {
        total += 1;
        if matches!(c, '\u{ac00}'..='\u{d7a3}' | '\u{1100}'..='\u{11ff}' | '\u{3130}'..='\u{318f}') {
            hangul += 1;
        } else if c.is_ascii_alphabetic() || matches!(c, '\u{c0}'..='\u{24f}') {
            latin += 1;
        }
    }
    match total {
        0 => None,
        _ if hangul * 5 >= total => Some("ko"),
        _ if latin * 5 >= total * 4 => Some("en"),
        _ => Some("other"),
    }
}

/// Lowercased title words joined by one space; `None` under three words (single digits do not count as words), where
/// equal titles are too likely to be different articles.
pub fn normalized_title(title: &str) -> Option<String> {
    let t = tokenize(title);
    (t.iter().filter(|w| w.len() >= 2).count() >= 3).then(|| t.join(" "))
}

/// Apply the hard filters to one listed item.
pub fn hard_filter(item: &PollItem, canonical: &str, id: &str, topic: &Topic, known: &Known, now: Ts) -> Verdict {
    if known.has_id(id) {
        return Verdict::Drop("duplicate: url".into());
    }
    if normalized_title(&item.title).is_some_and(|t| known.titles.contains(&t)) {
        return Verdict::Drop("duplicate: title".into());
    }
    if !is_article_url(canonical) {
        return Verdict::Drop("not an article".into());
    }
    let text = [Some(item.title.as_str()), item.subtitle.as_deref(), item.snippet.as_deref()].into_iter().flatten().collect::<Vec<_>>().join(" ");
    if let Some(lang) = script_language(&text) {
        if !topic.languages.is_empty() && !topic.languages.iter().any(|l| l == lang) {
            return Verdict::Reject(format!("language: {lang} (the topic takes {})", topic.languages.join(", ")));
        }
    }
    let doc = Doc::of(&item.title, item.subtitle.as_deref().unwrap_or(""), &item.tags, item.snippet.as_deref().unwrap_or(""));
    for kw in &topic.keywords.exclude {
        let phrase = tokenize(kw);
        if !phrase.is_empty() && doc.tf(&phrase) > 0.0 {
            return Verdict::Reject(format!("exclude keyword: {kw}"));
        }
    }
    if let (Some(max), Some(t)) = (topic.max_age_days, item.published_at.as_deref().and_then(State::ts)) {
        let age = (now - t) as f64 / DAY as f64;
        if age > max {
            return Verdict::Reject(format!("older than {max} days ({age:.0} days)"));
        }
    }
    Verdict::Pass
}
