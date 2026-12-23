//! Discovery layer: candidate store, hard filters, the score S = R·F·N·P, the three bands, the review digest,
//! τ calibration, the channel scheduler and the poll cycle. Everything runs on a fake clock and fake providers.
use ks_core::discovery::calibrate;
use ks_core::discovery::canonical::{candidate_id, canonical_url};
use ks_core::discovery::clock::{format_ts, parse_ts, Ts, DAY, HOUR};
use ks_core::discovery::config::{DiscoveryConfig, Topics};
use ks_core::discovery::cycle::{self, ProviderSet};
use ks_core::discovery::digest::{self, Answer, ItemKind};
use ks_core::discovery::filter::{self, Known, Verdict};
use ks_core::discovery::novelty::{similarity, Novelty, Unavailable};
use ks_core::discovery::provider::{parse_output, PollEnd, PollItem, PollRequest, PollResult, Provider, Stop};
use ks_core::discovery::schedule;
use ks_core::discovery::score;
use ks_core::discovery::select::{self, band, Incoming};
use ks_core::discovery::store::*;
use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

static N: AtomicUsize = AtomicUsize::new(0);

struct Tmp(PathBuf);
impl Tmp {
    fn new() -> Tmp {
        let p = std::env::temp_dir().join(format!("ks-discovery-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Tmp(p)
    }
}
impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const TOPICS: &str = r#"
topics:
  - id: agent-memory
    title: Agent memory
    purpose: How LLM agents keep and recall memory
    weight: 1.0
    half_life_days: 90
    max_age_days: 365
    languages: [en, ko]
    keywords:
      core: [agent memory, long-term memory]
      adjacent: [rag, vector database]
      exclude: [crypto]
    subtopics:
      - {id: episodic, keywords: [episodic]}
      - {id: semantic, keywords: [semantic memory]}
    channels:
      - {kind: medium.tag, arg: ai-agents}
      - {kind: medium.tag, arg: llm}
"#;

fn now() -> Ts {
    parse_ts("2026-12-02T12:00:00Z").unwrap()
}

fn config(extra: &str) -> DiscoveryConfig {
    DiscoveryConfig::parse(&format!("providers:\n  fake:\n    exec: [fake-bin]\n    kinds: [medium.tag]\n{extra}")).unwrap()
}

fn state() -> State {
    State::new(config(""), Topics::parse(TOPICS).unwrap())
}

fn item(url: &str, title: &str) -> PollItem {
    PollItem { url: url.into(), title: title.into(), published_at: Some("2026-12-01T00:00:00Z".into()), ..PollItem::default() }
}

fn incoming(channel: &str, it: PollItem) -> Incoming {
    Incoming { channel: channel.into(), topic: "agent-memory".into(), item: it }
}

fn chan_id() -> String {
    schedule::channel_id("agent-memory", "medium.tag", "ai-agents")
}

/// A candidate row as `select` would have written it, for the tests that start from stored state.
fn stored(st: &mut State, url: &str, title: &str, s: f64, band: Band) -> String {
    let c = canonical_url(url).unwrap();
    let id = candidate_id(&c);
    st.candidates.insert(
        id.clone(),
        CandidateRow {
            id: id.clone(),
            url: url.into(),
            canonical_url: c,
            title: title.into(),
            topic: "agent-memory".into(),
            channels: vec![chan_id()],
            first_seen_at: format_ts(now() - HOUR),
            score: Some(Score { r: s, f: 1.0, n: 1.0, p: 1.0, s }),
            band,
            reason: "test".into(),
            ..CandidateRow::default()
        },
    );
    id
}

fn decision(id: &str, v: Decision, by: By, s: f64, at: Ts) -> DecisionRow {
    DecisionRow { id: id.into(), decision: v, by, reason: "test".into(), score: Some(s), digest_id: None, at: format_ts(at) }
}

// ---------------------------------------------------------------- canonical URL, clock, store

#[test]
fn canonical_url_lowercases_host_and_drops_query_fragment_and_trailing_slash() {
    assert_eq!(canonical_url("https://Medium.COM/@a/Post-Title-1a2b3c/?source=rss#x").as_deref(), Some("https://medium.com/@a/Post-Title-1a2b3c"));
    // a Medium custom domain stays as it is
    assert_eq!(canonical_url("https://Blog.Example.org/p/x/").as_deref(), Some("https://blog.example.org/p/x"));
    assert_eq!(canonical_url("ftp://x.org/a"), None);
    assert_eq!(canonical_url("not a url"), None);
}

#[test]
fn candidate_id_is_the_card_id_of_the_canonical_url() {
    let c = canonical_url("https://medium.com/@a/p-1?x=1").unwrap();
    let id = candidate_id(&c);
    assert_eq!(id.len(), 16);
    assert_eq!(id, ks_core::card::card_id(&ks_core::card::card_key_of(&c)), "a candidate and the card it becomes share one id");
}

#[test]
fn clock_parses_rfc3339_with_offsets_and_dates() {
    let t = parse_ts("2026-12-02T12:00:00Z").unwrap();
    assert_eq!(format_ts(t), "2026-12-02T12:00:00Z");
    assert_eq!(parse_ts("2026-12-02T21:00:00+09:00"), Some(t));
    assert_eq!(parse_ts("2026-12-02T12:00:00.250Z"), Some(t));
    assert_eq!(parse_ts("2026-12-02"), Some(t - 12 * HOUR));
    assert_eq!(parse_ts("Dec 2, 2026"), Some(t - 12 * HOUR));
    assert_eq!(parse_ts("2026-13-02T00:00:00Z"), None);
    assert_eq!(parse_ts(""), None);
}

#[test]
fn jsonl_store_keeps_every_row_and_the_latest_row_per_id_wins() {
    let t = Tmp::new();
    let p = t.0.join("queue.jsonl");
    let row = |state| QueueRow { id: "a".into(), url: "https://x.org/a".into(), topic: "t".into(), priority: 0.5, enqueued_at: format_ts(now()), state };
    append_jsonl(&p, &[row(QueueState::Pending)]).unwrap();
    append_jsonl(&p, &[row(QueueState::Fetched)]).unwrap();
    let rows: Vec<QueueRow> = read_jsonl(&p, &mut vec![]).unwrap();
    assert_eq!(rows.len(), 2, "append-only: the old row stays");
    let latest = latest_by_id(rows, |r| r.id.clone());
    assert_eq!(latest["a"].state, QueueState::Fetched);
    // a damaged line is an error, never skipped
    std::fs::write(&p, "{\"id\":\"a\"\n").unwrap();
    let e = read_jsonl::<QueueRow>(&p, &mut vec![]).unwrap_err().to_string();
    assert!(e.contains("line 1"), "{e}");
    // a missing file is an empty table
    assert!(read_jsonl::<QueueRow>(&t.0.join("none.jsonl"), &mut vec![]).unwrap().is_empty());
}

fn qrow(id: &str) -> QueueRow {
    QueueRow { id: id.into(), url: format!("https://x.org/{id}"), topic: "t".into(), priority: 0.5, enqueued_at: format_ts(now()), state: QueueState::Pending }
}

fn line_of(r: &QueueRow) -> String {
    serde_json::to_string(r).unwrap()
}

/// A writer killed mid-line leaves a last line without its newline. Reading skips it with a warning (the row was
/// never written), and the next append removes it, so it never becomes a damaged line in the middle of the file.
#[test]
fn a_torn_last_line_is_skipped_with_a_warning_and_removed_by_the_next_append() {
    let t = Tmp::new();
    let p = t.0.join("queue.jsonl");
    for torn in [&b"{\"id\":\"b\",\"url\":\"htt"[..], &b"{\"id\":\"b\",\"title\":\"caf\xc3"[..]] {
        let mut bytes = format!("{}\n", line_of(&qrow("a"))).into_bytes();
        bytes.extend_from_slice(torn);
        std::fs::write(&p, &bytes).unwrap();
        let mut warnings = vec![];
        let rows: Vec<QueueRow> = read_jsonl(&p, &mut warnings).unwrap();
        assert_eq!(rows.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), ["a"]);
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains("queue.jsonl") && warnings[0].contains("line 2"), "{warnings:?}");

        append_jsonl(&p, &[qrow("c")]).unwrap();
        let mut warnings = vec![];
        let rows: Vec<QueueRow> = read_jsonl(&p, &mut warnings).unwrap();
        assert_eq!(rows.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), ["a", "c"]);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(std::fs::read(&p).unwrap(), format!("{}\n{}\n", line_of(&qrow("a")), line_of(&qrow("c"))).into_bytes());
    }
}

/// A whole row that lost only its newline is kept, and the next append finishes the line instead of merging rows.
#[test]
fn a_last_row_missing_only_its_newline_is_kept_and_finished_by_the_next_append() {
    let t = Tmp::new();
    let p = t.0.join("queue.jsonl");
    std::fs::write(&p, line_of(&qrow("a"))).unwrap();
    let mut warnings = vec![];
    assert_eq!(read_jsonl::<QueueRow>(&p, &mut warnings).unwrap().len(), 1);
    assert!(warnings.is_empty(), "{warnings:?}");
    append_jsonl(&p, &[qrow("b")]).unwrap();
    let rows: Vec<QueueRow> = read_jsonl(&p, &mut warnings).unwrap();
    assert_eq!(rows.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), ["a", "b"]);
}

/// A damaged line with rows after it is not a cut-short write: the read fails and names the file and line.
#[test]
fn a_damaged_line_inside_a_ks_file_is_an_error_naming_the_file_and_line() {
    let t = Tmp::new();
    let p = t.0.join("queue.jsonl");
    std::fs::write(&p, format!("{}\n{{\"id\":\"b\",\"url\n{}\n", line_of(&qrow("a")), line_of(&qrow("c")))).unwrap();
    let e = read_jsonl::<QueueRow>(&p, &mut vec![]).unwrap_err().to_string();
    assert!(e.contains("queue.jsonl") && e.contains("line 2"), "{e}");
}

/// `fetch-events.jsonl` belongs to the collector, which appends without the directory lock: no line of it ever stops
/// ks. A damaged line, in the middle or cut short at the end, is skipped with a warning naming the file and line.
#[test]
fn damaged_fetch_events_never_stop_ks() {
    let t = Tmp::new();
    let d = write_dir(&t, "");
    let ev = |id: &str| format!("{{\"id\":\"{id}\",\"url\":\"https://x.org/{id}\",\"event\":\"fetched\",\"at\":\"2026-12-02T00:00:00Z\"}}");
    std::fs::write(d.fetch_events(), format!("{}\n{{\"id\":\"b\",\"ur{}\n{}\n{{\"id\":\"d\"", ev("a"), ev("c"), ev("e"))).unwrap();
    let st = State::load(&d).unwrap();
    assert_eq!(st.events.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(), ["a", "e"]);
    assert_eq!(st.warnings.len(), 2, "{:?}", st.warnings);
    assert!(st.warnings[0].contains("fetch-events.jsonl") && st.warnings[0].contains("line 2"), "{:?}", st.warnings);
    assert!(st.warnings[1].contains("line 4"), "{:?}", st.warnings);
    // a cut-short last line of a ks file is a warning too; one inside it is an error
    std::fs::write(d.candidates(), "{\"id\":\"x\",\"ur").unwrap();
    assert_eq!(State::load(&d).unwrap().warnings.len(), 3);
    std::fs::write(d.candidates(), "{\"id\":\"x\",\"ur\n\n").unwrap();
    let e = State::load(&d).unwrap_err().to_string();
    assert!(e.contains("candidates.jsonl") && e.contains("line 1"), "{e}");
}

#[test]
fn config_defaults_and_validation() {
    let c = config("");
    assert_eq!(c.selection.review_cap_per_day, 10);
    assert_eq!(c.budget.pages_per_day, 600);
    assert!(c.selection.tau_hi > c.selection.tau_lo);
    // a script as exec[0] would be run through its shebang: refused
    let e = DiscoveryConfig::parse("providers:\n  m:\n    exec: [./provider.py]\n    kinds: [medium.tag]\n").unwrap_err().to_string();
    assert!(e.contains("interpreter"), "{e}");
    let e = DiscoveryConfig::parse("selection:\n  tau_hi: 0.1\n  tau_lo: 0.2\n").unwrap_err().to_string();
    assert!(e.contains("tau_hi"), "{e}");
    let e = DiscoveryConfig::parse("bogus: 1\n").unwrap_err().to_string();
    assert!(e.contains("bogus"), "{e}");
    let e = Topics::parse("topics:\n  - {id: a, title: A, purpose: p}\n  - {id: a, title: B, purpose: p}\n").unwrap_err().to_string();
    assert!(e.contains("duplicate"), "{e}");
}

// ---------------------------------------------------------------- hard filters

#[test]
fn non_article_urls_are_recognized() {
    for u in [
        "https://medium.com",
        "https://medium.com/tag/llm",
        "https://medium.com/@someone",
        "https://medium.com/@someone/lists",
        "https://medium.com/search",
        "https://medium.com/m/signin",
        "https://example.com/logo.png",
        "https://www.google.com/search",
    ] {
        assert!(!filter::is_article_url(u), "{u}");
    }
    for u in ["https://medium.com/@someone/agent-memory-1a2b3c4d5e6f", "https://pub.example.com/how-agents-remember-123", "https://example.com/blog/post"] {
        assert!(filter::is_article_url(u), "{u}");
    }
}

#[test]
fn language_is_decided_by_script() {
    assert_eq!(filter::script_language("How agents remember things"), Some("en"));
    assert_eq!(filter::script_language("에이전트 메모리 설계 agent"), Some("ko"));
    assert_eq!(filter::script_language("Как агенты запоминают"), Some("other"));
    assert_eq!(filter::script_language("2026 — 42"), None);
}

#[test]
fn hard_filter_drops_known_and_rejects_by_rule() {
    let st = state();
    let topic = st.topics.get("agent-memory").unwrap().clone();
    let mut known = Known::default();
    known.insert("known-id", "A long known title here");
    let check = |it: &PollItem, id: &str, known: &Known| filter::hard_filter(it, &canonical_url(&it.url).unwrap(), id, &topic, known, now());

    assert_eq!(check(&item("https://x.org/a", "Agent memory"), "known-id", &known), Verdict::Drop("duplicate: url".into()));
    assert_eq!(check(&item("https://x.org/b", "a long KNOWN title, here!"), "new", &known), Verdict::Drop("duplicate: title".into()));
    assert_eq!(check(&item("https://medium.com/tag/llm", "Agent memory"), "new", &known), Verdict::Drop("not an article".into()));
    assert!(matches!(check(&item("https://x.org/c", "Agent memory for crypto bots"), "new", &known), Verdict::Reject(r) if r.contains("crypto")));
    assert!(matches!(check(&item("https://x.org/d", "Память агентов и всё такое"), "new", &known), Verdict::Reject(r) if r.contains("language")));
    let mut old = item("https://x.org/e", "Agent memory");
    old.published_at = Some("2024-01-01".into());
    assert!(matches!(check(&old, "new", &known), Verdict::Reject(r) if r.contains("365")));
    let mut undated = item("https://x.org/f", "Agent memory");
    undated.published_at = None;
    assert_eq!(check(&undated, "new", &known), Verdict::Pass, "an unknown date is not a reason to drop");
}

#[test]
fn known_ids_come_from_candidates_cards_fetch_events_and_queue() {
    let mut st = state();
    let a = stored(&mut st, "https://x.org/a", "Some title one", 0.3, Band::Review);
    st.known_cards.insert("card-id".into());
    st.events.push(FetchEvent { id: "fetched-id".into(), url: "https://x.org/f".into(), event: FetchKind::Fetched, path: None, sha256: None, title: None, reason: None, at: format_ts(now()) });
    let k = Known::from_state(&st);
    assert!(k.has_id(&a) && k.has_id("card-id") && k.has_id("fetched-id"));
    assert!(!k.has_id("other"));
}

// ---------------------------------------------------------------- score S = R·F·N·P

#[test]
fn freshness_halves_every_half_life_and_an_unknown_date_is_neutral() {
    assert!((score::freshness(Some(0.0), 90.0, 30.0) - 1.0).abs() < 1e-12);
    assert!((score::freshness(Some(90.0), 90.0, 30.0) - 0.5).abs() < 1e-12);
    assert!((score::freshness(Some(180.0), 90.0, 30.0) - 0.25).abs() < 1e-12);
    assert!((score::freshness(None, 90.0, 30.0) - 2f64.powf(-30.0 / 90.0)).abs() < 1e-12);
    // a date in the future counts as today
    assert!((score::freshness(Some(-5.0), 90.0, 30.0) - 1.0).abs() < 1e-12);
}

fn relevance_of(titles: &[&str], which: usize, exemplars: &[String]) -> f64 {
    let st = state();
    let topic = st.topics.get("agent-memory").unwrap();
    let profile = score::Profile::new(topic, exemplars, 0.3);
    let docs: Vec<score::Doc> = titles.iter().map(|t| score::Doc::of(t, "", &[], "")).collect();
    let refs: Vec<&score::Doc> = docs.iter().collect();
    let corpus = score::Corpus::build(&profile, &refs, 50);
    score::relevance(score::bm25(&profile, &docs[which], &corpus, 1.2, 0.75), 2.0)
}

#[test]
fn relevance_ranks_core_over_adjacent_over_nothing_and_stays_below_one() {
    let titles = ["Agent memory and long-term memory in practice", "Agent memory explained", "A RAG primer", "Baking bread at home"];
    let r: Vec<f64> = (0..4).map(|i| relevance_of(&titles, i, &[])).collect();
    assert!(r[0] > r[1] && r[1] > r[2] && r[2] > r[3], "{r:?}");
    assert_eq!(r[3], 0.0);
    assert!(r.iter().all(|x| (0.0..1.0).contains(x)), "{r:?}");
    // a phrase keyword matches only as a phrase
    assert_eq!(relevance_of(&["memory of an agent"], 0, &[]), 0.0);
}

#[test]
fn a_rare_profile_term_weighs_more_than_one_every_document_has() {
    // "rag" is in every document of the corpus, "vector database" in one: same keyword weight, lower idf
    let titles = ["RAG tips", "RAG tricks", "RAG notes", "Vector database tips"];
    assert!(relevance_of(&titles, 3, &[]) > relevance_of(&titles, 0, &[]));
}

#[test]
fn accepted_exemplar_terms_add_relevance() {
    let titles = ["Reflection loops for planners"];
    assert_eq!(relevance_of(&titles, 0, &[]), 0.0);
    assert!(relevance_of(&titles, 0, &["reflection".into()]) > 0.0);
}

#[test]
fn source_prior_maps_the_beta_mean_into_half_to_one() {
    assert!((score::source_prior(None, None) - 0.75).abs() < 1e-12, "cold start: 0.5 + 0.5 * Beta(1,1) mean");
    assert!((score::source_prior(Some((8, 0)), None) - (0.5 + 0.5 * 9.0 / 10.0)).abs() < 1e-12);
    assert!((score::source_prior(Some((0, 8)), None) - (0.5 + 0.5 * 1.0 / 10.0)).abs() < 1e-12);
    // author and publication: the mean of the two posterior means
    assert!((score::source_prior(Some((8, 0)), Some((0, 8))) - 0.75).abs() < 1e-12);
}

#[test]
fn novelty_is_one_minus_similarity_plus_a_gap_bonus_and_neutral_without_an_index() {
    assert!((score::novelty(Some(0.25), 0.9, 0.0) - 0.75).abs() < 1e-12);
    assert!((score::novelty(None, 0.9, 0.0) - 0.9).abs() < 1e-12);
    assert!((score::novelty(Some(0.0), 0.9, 0.1) - 1.0).abs() < 1e-12, "clamped to 1");
    assert!((similarity(3, 4) - 0.75).abs() < 1e-12);
    assert_eq!(similarity(0, 0), 0.0);
    let mut u = Unavailable("no index".into());
    assert_eq!(u.max_similarity("t", ""), None);
}

#[test]
fn gap_bonus_goes_to_the_least_covered_subtopic() {
    let st = state();
    let topic = st.topics.get("agent-memory").unwrap();
    let covered: BTreeMap<String, u32> = [("episodic".to_string(), 4), ("semantic".to_string(), 0)].into();
    let sem = score::Doc::of("Semantic memory for agents", "", &[], "");
    let epi = score::Doc::of("Episodic recall", "", &[], "");
    let none = score::Doc::of("Bread", "", &[], "");
    assert!((score::gap_bonus(topic, &sem, &covered, 0.1) - 0.1).abs() < 1e-12);
    assert_eq!(score::gap_bonus(topic, &epi, &covered, 0.1), 0.0);
    assert_eq!(score::gap_bonus(topic, &none, &covered, 0.1), 0.0);
}

#[test]
fn bands_are_inclusive_at_both_thresholds() {
    assert_eq!(band(0.55, 0.55, 0.15), Band::Accept);
    assert_eq!(band(0.549, 0.55, 0.15), Band::Review);
    assert_eq!(band(0.15, 0.55, 0.15), Band::Reject);
    assert_eq!(band(0.0, 0.55, 0.15), Band::Reject);
}

// ---------------------------------------------------------------- selection

#[test]
fn selection_writes_candidates_bands_auto_decisions_and_the_priority_queue() {
    let mut st = state();
    let dup = stored(&mut st, "https://x.org/old", "Already seen once before", 0.3, Band::Review);
    let strong = item("https://x.org/strong", "Agent memory and long-term memory for agents");
    let weak = item("https://x.org/weak", "A vector database primer");
    let off = item("https://x.org/off", "Baking bread at home");
    let crypto = item("https://x.org/c", "Agent memory for crypto bots");
    let again = item("https://X.org/old/", "Already seen once before");
    let batch: Vec<Incoming> = [strong, weak, off, crypto, again].into_iter().map(|i| incoming(&chan_id(), i)).collect();
    let out = select::select(&st, &batch, &mut Unavailable("no index".into()), now());

    let by_title: BTreeMap<&str, &CandidateRow> = out.candidates.iter().map(|c| (c.title.as_str(), c)).collect();
    assert_eq!(out.candidates.len(), 4, "the duplicate is dropped, not recorded");
    assert!(!out.candidates.iter().any(|c| c.id == dup));
    let s = &by_title["Agent memory and long-term memory for agents"];
    assert_eq!(s.band, Band::Accept, "{}", s.reason);
    assert!(s.reason.contains("novelty unavailable"), "{}", s.reason);
    assert_eq!(by_title["A vector database primer"].band, Band::Review);
    assert_eq!(by_title["Baking bread at home"].band, Band::Reject);
    let c = &by_title["Agent memory for crypto bots"];
    assert_eq!((c.band, c.score.is_none()), (Band::Reject, true), "a hard-filter reject has no score");

    // auto decisions for accept and reject, none for review
    let decided: HashSet<&str> = out.decisions.iter().map(|d| d.id.as_str()).collect();
    assert!(decided.contains(s.id.as_str()) && !decided.contains(by_title["A vector database primer"].id.as_str()));
    assert!(out.decisions.iter().all(|d| d.by == By::Auto));
    // only the accepted one is queued, with priority w_t · S
    assert_eq!(out.queue.len(), 1);
    assert_eq!(out.queue[0].id, s.id);
    assert!((out.queue[0].priority - 1.0 * s.score.unwrap().s).abs() < 1e-12);
    assert_eq!(out.queue[0].state, QueueState::Pending);
    assert_eq!(out.new_per_channel[&chan_id()], 4);
    assert_eq!(out.dropped["duplicate: url"], 1);
}

#[test]
fn the_same_url_from_two_channels_is_one_candidate_with_both_channels() {
    let st = state();
    let other = schedule::channel_id("agent-memory", "medium.tag", "llm");
    let batch = vec![incoming(&chan_id(), item("https://x.org/a", "Agent memory")), incoming(&other, item("https://x.org/a?ref=2", "Agent memory"))];
    let out = select::select(&st, &batch, &mut Unavailable("x".into()), now());
    assert_eq!(out.candidates.len(), 1);
    assert_eq!(out.candidates[0].channels, vec![chan_id(), other]);
}

const TWO_TOPICS: &str = r#"
topics:
  - id: agent-memory
    title: Agent memory
    keywords: {core: [agent memory], exclude: [claude code]}
    channels: [{kind: medium.tag, arg: ai-agents}]
  - id: claude-code
    title: Claude Code in practice
    keywords: {core: [claude code, claude.md]}
    channels: [{kind: medium.tag, arg: claude-code}]
"#;

#[test]
fn an_article_belongs_to_the_topic_it_matches_best_not_to_the_channel_that_listed_it() {
    let batch = || {
        ["Claude Code hooks and CLAUDE.md in practice", "Agent memory in practice", "Baking bread at home"]
            .iter()
            .enumerate()
            .map(|(i, t)| incoming(&chan_id(), item(&format!("https://x.org/{i}"), t)))
            .collect::<Vec<_>>()
    };
    let run = |extra: &str| {
        let st = State::new(config(extra), Topics::parse(TWO_TOPICS).unwrap());
        select::select(&st, &batch(), &mut Unavailable("x".into()), now()).candidates
    };
    let c = run("");
    // listed by an agent-memory channel, and even excluded by that topic's keywords
    assert_eq!((c[0].topic.as_str(), c[0].band != Band::Reject), ("claude-code", true), "{}", c[0].reason);
    assert!(c[0].reason.contains("best of 2 topics (listed under agent-memory)"), "{}", c[0].reason);
    assert_eq!(c[0].channels, vec![chan_id()], "the channel that listed it keeps the credit");
    assert_eq!(c[1].topic, "agent-memory");
    assert!(!c[1].reason.contains("best of"), "{}", c[1].reason);
    // nothing matches: it stays where it was listed, rejected
    assert_eq!((c[2].topic.as_str(), c[2].band), ("agent-memory", Band::Reject));

    let off = run("selection:\n  best_topic: false\n");
    assert_eq!((off[0].topic.as_str(), off[0].band), ("agent-memory", Band::Reject), "off: only the channel's topic counts");
}

#[test]
fn an_article_is_not_moved_to_a_topic_where_its_age_rejects_it() {
    // both topics match, the other one a little better, but its articles go stale in a month
    let topics = "topics:\n  - id: agent-memory\n    title: A\n    half_life_days: 365\n    keywords: {core: [ui design]}\n    channels: [{kind: medium.tag, arg: ai-agents}]\n  - id: fast\n    title: B\n    half_life_days: 30\n    keywords: {core: [claude code, code workflow]}\n    channels: [{kind: medium.tag, arg: claude-code}]\n";
    let run = |published: &str| {
        let mut it = item("https://x.org/a", "UI design with Claude Code workflow");
        it.published_at = Some(published.into());
        select::select(&State::new(config(""), Topics::parse(topics).unwrap()), &[incoming(&chan_id(), it)], &mut Unavailable("x".into()), now()).candidates.remove(0)
    };
    let fresh = run(&format_ts(now()));
    assert_eq!(fresh.topic, "fast", "{}", fresh.reason);
    let old = run(&format_ts(now() - 200 * 86_400));
    assert_eq!((old.topic.as_str(), old.band != Band::Reject), ("agent-memory", true), "{}", old.reason);
}

#[test]
fn digits_do_not_make_a_short_title_long_enough_for_the_duplicate_check() {
    use ks_core::discovery::filter::normalized_title;
    assert_eq!(normalized_title("Claude Opus 5.6"), None, "two words: two authors may both use it");
    assert_eq!(normalized_title("Claude Opus 5.6 review").as_deref(), Some("claude opus 5 6 review"));
}

#[test]
fn an_unknown_date_alone_never_rejects_an_article() {
    // a search listing shows no date: half a year of assumed age would put every match under τ_lo
    let st = |half_life: u32| {
        State::new(
            config("selection:\n  unknown_age_days: 180\n"),
            Topics::parse(&TWO_TOPICS.replace("    keywords: {core: [claude code", &format!("    half_life_days: {half_life}\n    keywords: {{core: [claude code"))).unwrap(),
        )
    };
    let run = |title: &str, published: Option<&str>| {
        let mut it = item("https://x.org/undated", title);
        it.published_at = published.map(str::to_string);
        select::select(&st(30), &[incoming(&chan_id(), it)], &mut FixedNovelty(0.5), now()).candidates.remove(0)
    };
    let c = run("Claude Code hooks and CLAUDE.md in practice", None);
    assert_eq!(c.band, Band::Review, "{}", c.reason);
    assert!(c.reason.contains("no date") && c.reason.contains("review"), "{}", c.reason);
    assert_eq!(run("Baking bread at home", None).band, Band::Reject, "an undated article must still match");
    assert_eq!(run("Claude Code hooks and CLAUDE.md in practice", Some("2026-01-01T00:00:00Z")).band, Band::Reject, "a known old one is still rejected");
}

#[test]
fn a_version_number_is_part_of_a_keyword() {
    let topics = "topics:\n  - id: agent-memory\n    title: Release\n    keywords: {core: [opus 5.6]}\n    channels: [{kind: medium.tag, arg: ai-agents}]\n";
    let st = State::new(config(""), Topics::parse(topics).unwrap());
    let batch: Vec<_> =
        ["Opus 5.6 in daily use", "Opus 5.5 in daily use", "The Opus audio codec"].iter().enumerate().map(|(i, t)| incoming(&chan_id(), item(&format!("https://x.org/{i}"), t))).collect();
    let c = select::select(&st, &batch, &mut Unavailable("x".into()), now()).candidates;
    let r: Vec<bool> = c.iter().map(|c| c.score.as_ref().unwrap().r > 0.0).collect();
    assert_eq!(r, [true, false, false]);
}

#[test]
fn relevance_does_not_fall_as_a_topic_fills_up_with_its_own_articles() {
    // 200 earlier Claude Code candidates among 400 others: the topic's own corpus would call "claude code" a common word
    let run = |own: usize| {
        let mut st = State::new(config(""), Topics::parse(TWO_TOPICS).unwrap());
        let earlier: Vec<_> =
            (0..600).map(|i| incoming(&chan_id(), item(&format!("https://x.org/e{i}"), &if i < own { format!("Claude Code note {i}") } else { format!("Garden diary {i}") }))).collect();
        for c in select::select(&st, &earlier, &mut Unavailable("x".into()), now()).candidates {
            st.candidates.insert(c.id.clone(), c);
        }
        select::select(&st, &[incoming(&chan_id(), item("https://x.org/new", "Claude Code hooks"))], &mut Unavailable("x".into()), now()).candidates[0].score.as_ref().unwrap().r
    };
    let r = run(200);
    assert!(r > 0.5, "R {r}");
}

struct FixedNovelty(f64);
impl Novelty for FixedNovelty {
    fn max_similarity(&mut self, _title: &str, _subtitle: &str) -> Option<f64> {
        Some(self.0)
    }
}

#[test]
fn a_card_we_already_have_lowers_novelty_and_the_score() {
    let st = state();
    let batch = vec![incoming(&chan_id(), item("https://x.org/a", "Agent memory and long-term memory for agents"))];
    let fresh = select::select(&st, &batch, &mut FixedNovelty(0.0), now()).candidates[0].score.unwrap();
    let dup = select::select(&st, &batch, &mut FixedNovelty(0.9), now()).candidates[0].score.unwrap();
    assert!(dup.n < fresh.n && dup.s < fresh.s);
    assert!((fresh.s - fresh.r * fresh.f * fresh.n * fresh.p).abs() < 1e-12);
}

// ---------------------------------------------------------------- digest and decisions

#[test]
fn review_is_capped_per_day_and_overflow_waits_without_an_auto_decision() {
    let mut st = state();
    for i in 0..13 {
        stored(&mut st, &format!("https://x.org/r{i}"), &format!("Review item number {i}"), 0.2 + i as f64 * 0.01, Band::Review);
    }
    let d = digest::build(&st, now());
    let reviews: Vec<_> = d.items.iter().filter(|i| i.kind == ItemKind::Review).collect();
    assert_eq!(reviews.len(), 10);
    // highest S first
    assert!(reviews[0].title.contains("12"), "{}", reviews[0].title);
    st.digests.push(d.clone());
    // the same day: the same ten again, never more
    let again = digest::build(&st, now() + HOUR);
    assert_eq!(again.items.iter().filter(|i| i.kind == ItemKind::Review).count(), 10);
    assert_eq!(again.digest_id, d.digest_id, "an unchanged digest keeps its id");
    assert!(st.decisions.is_empty(), "overflow is never decided by the policy");
    // a person answers the ten: the cap is spent for today, so nothing more is shown today
    for i in &d.items {
        st.decisions.push(decision(&i.id, Decision::Reject, By::Human, 0.2, now() + HOUR));
    }
    assert_eq!(digest::build(&st, now() + 2 * HOUR).items.iter().filter(|i| i.kind == ItemKind::Review).count(), 0);
    // the next day the three that waited are shown, still without a policy decision
    let next = digest::build(&st, now() + DAY);
    let waited: Vec<_> = next.items.iter().filter(|i| i.kind == ItemKind::Review).collect();
    assert_eq!(waited.len(), 3);
    assert!(waited.iter().all(|i| st.auto_decision(&i.id).is_none()));
}

#[test]
fn audit_samples_of_auto_decisions_join_the_digest() {
    let mut st = state();
    for i in 0..4 {
        let a = stored(&mut st, &format!("https://x.org/a{i}"), &format!("Accepted {i}"), 0.8, Band::Accept);
        st.decisions.push(decision(&a, Decision::Accept, By::Auto, 0.8, now() - HOUR));
        let r = stored(&mut st, &format!("https://x.org/j{i}"), &format!("Rejected {i}"), 0.05, Band::Reject);
        st.decisions.push(decision(&r, Decision::Reject, By::Auto, 0.05, now() - HOUR));
    }
    let d = digest::build(&st, now());
    let audits: Vec<_> = d.items.iter().filter(|i| i.kind == ItemKind::Audit).collect();
    assert_eq!(audits.len(), 3, "audit_per_day default");
    assert!(audits.iter().any(|a| a.auto == Some(Decision::Accept)) && audits.iter().any(|a| a.auto == Some(Decision::Reject)));
    // deterministic, and a digest rebuilt later the same day keeps its numbers and its id
    assert_eq!(digest::build(&st, now()).items, d.items);
    st.digests.push(d.clone());
    let again = digest::build(&st, now() + HOUR);
    assert_eq!((again.items, again.digest_id), (d.items.clone(), d.digest_id.clone()));
    // the next day: new samples, never one already audited
    let next = digest::build(&st, now() + DAY);
    assert!(next.items.iter().all(|i| !d.items.iter().any(|x| x.id == i.id)));
}

#[test]
fn a_rebuilt_digest_keeps_the_audit_order_even_when_ids_sort_the_other_way() {
    let mut st = state();
    let acc = stored(&mut st, "https://x.org/acc", "Accepted one", 0.8, Band::Accept);
    st.decisions.push(decision(&acc, Decision::Accept, By::Auto, 0.8, now() - HOUR));
    // a reject whose id sorts before the accept's: the digest lists accepts first, so id order differs from it
    let rej = (0..100).map(|i| format!("https://x.org/rej{i}")).find(|u| candidate_id(&canonical_url(u).unwrap()) < acc).unwrap();
    let rej = stored(&mut st, &rej, "Rejected one", 0.05, Band::Reject);
    st.decisions.push(decision(&rej, Decision::Reject, By::Auto, 0.05, now() - HOUR));
    let d = digest::build(&st, now());
    assert_eq!(d.items.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(), vec![acc.as_str(), rej.as_str()]);
    st.digests.push(d.clone());
    let again = digest::build(&st, now() + HOUR);
    assert_eq!((again.items, again.digest_id), (d.items, d.digest_id));
}

#[test]
fn a_reply_is_parsed_into_one_answer_per_item() {
    assert_eq!(digest::parse_reply("1,3 accept; rest reject", 4).unwrap(), vec![(1, Answer::Accept), (2, Answer::Reject), (3, Answer::Accept), (4, Answer::Reject)]);
    assert_eq!(digest::parse_reply("2-3 채택", 4).unwrap(), vec![(2, Answer::Accept), (3, Answer::Accept)]);
    assert_eq!(digest::parse_reply("all ok", 2).unwrap(), vec![(1, Answer::Ok), (2, Answer::Ok)]);
    for bad in ["5 accept", "1 accept; 1 reject", "1 maybe", "accept", "0 accept", ""] {
        assert!(digest::parse_reply(bad, 4).is_err(), "{bad}");
    }
}

#[test]
fn applying_a_reply_records_human_and_audit_decisions_and_updates_the_queue() {
    let mut st = state();
    let rev = stored(&mut st, "https://x.org/rev", "Review me", 0.4, Band::Review);
    let acc = stored(&mut st, "https://x.org/acc", "Auto accepted", 0.8, Band::Accept);
    st.decisions.push(decision(&acc, Decision::Accept, By::Auto, 0.8, now() - HOUR));
    st.queue.insert(acc.clone(), QueueRow { id: acc.clone(), url: "https://x.org/acc".into(), topic: "agent-memory".into(), priority: 0.8, enqueued_at: format_ts(now()), state: QueueState::Pending });
    let d = digest::build(&st, now());
    let n_of = |id: &str| d.items.iter().find(|i| i.id == id).unwrap().n;
    let reply = format!("{} accept; {} reject", n_of(&rev), n_of(&acc));
    let answers = digest::parse_reply(&reply, d.items.len()).unwrap();
    let applied = digest::apply(&st, &d, &answers, now()).unwrap();

    let by_id: BTreeMap<&str, &DecisionRow> = applied.decisions.iter().map(|x| (x.id.as_str(), x)).collect();
    assert_eq!((by_id[rev.as_str()].by, by_id[rev.as_str()].decision), (By::Human, Decision::Accept));
    assert_eq!((by_id[acc.as_str()].by, by_id[acc.as_str()].decision), (By::Audit, Decision::Reject));
    assert!(applied.decisions.iter().all(|x| x.digest_id.as_deref() == Some(d.digest_id.as_str())));
    let q: BTreeMap<&str, &QueueRow> = applied.queue.iter().map(|x| (x.id.as_str(), x)).collect();
    assert_eq!(q[rev.as_str()].state, QueueState::Pending, "a human accept is queued");
    assert_eq!(q[acc.as_str()].state, QueueState::Skipped, "an audit reject takes a pending item off the queue");

    // ok on a review item has no auto decision to agree with
    let e = digest::apply(&st, &d, &[(n_of(&rev), Answer::Ok)], now()).unwrap_err().to_string();
    assert!(e.contains("ok"), "{e}");
}

#[test]
fn a_human_decision_overrides_the_auto_one() {
    let mut st = state();
    let a = stored(&mut st, "https://x.org/a", "Title a", 0.8, Band::Accept);
    st.decisions.push(decision(&a, Decision::Accept, By::Auto, 0.8, now()));
    st.decisions.push(decision(&a, Decision::Reject, By::Human, 0.8, now() - DAY));
    assert_eq!(st.final_decision(&a).unwrap().decision, Decision::Reject, "human beats auto whatever the order");
    let applied = digest::decide_one(&st, &a, Decision::Accept, "changed my mind", now()).unwrap();
    assert_eq!(applied.decisions[0].by, By::Human);
    assert!(digest::decide_one(&st, "nope", Decision::Accept, "", now()).is_err());
}

// ---------------------------------------------------------------- calibration

fn audited(st: &mut State, i: usize, s: f64, human: Decision) {
    let id = stored(st, &format!("https://x.org/cal{i}-{s}"), &format!("Cal {i}"), s, Band::Accept);
    st.decisions.push(decision(&id, Decision::Accept, By::Auto, s, now() - DAY));
    st.decisions.push(decision(&id, human, By::Audit, s, now() - HOUR));
}

#[test]
fn low_auto_accept_precision_raises_tau_hi_one_step_and_logs_it() {
    let mut st = state();
    for i in 0..6 {
        audited(&mut st, i, 0.7, if i < 3 { Decision::Accept } else { Decision::Reject });
    }
    let r = calibrate::report(&st);
    assert_eq!(r.audited_accepts, 6);
    assert!((r.auto_accept_precision.unwrap() - 0.5).abs() < 1e-12);
    assert!((r.agreement.unwrap() - 0.5).abs() < 1e-12);
    let row = calibrate::adjust(&st, now()).expect("a change");
    assert!((row.tau_hi_old - 0.55).abs() < 1e-12 && (row.tau_hi_new - 0.60).abs() < 1e-9);
    assert!(row.reason.contains("precision"), "{}", row.reason);
    st.calibration.push(row);
    assert!((st.tau_hi() - 0.60).abs() < 1e-9);
}

#[test]
fn tau_hi_never_leaves_its_bounds_and_needs_enough_samples() {
    let mut st = state();
    for i in 0..4 {
        audited(&mut st, i, 0.95, Decision::Reject);
    }
    assert!(calibrate::adjust(&st, now()).is_none(), "4 < calibration_min_samples");
    audited(&mut st, 9, 0.95, Decision::Reject);
    st.calibration.push(CalibrationRow {
        at: format_ts(now()),
        tau_hi_old: 0.85,
        tau_hi_new: 0.9,
        precision: Some(0.0),
        samples: 5,
        near_band_accept_rate: None,
        near_band_samples: 0,
        reason: "t".into(),
    });
    assert!(calibrate::adjust(&st, now()).is_none(), "already at tau_hi_max");
}

#[test]
fn tau_hi_comes_down_only_when_humans_accept_what_sits_just_below_it() {
    let mut st = state();
    for i in 0..5 {
        audited(&mut st, i, 0.7, Decision::Accept);
    }
    assert!(calibrate::adjust(&st, now()).is_none(), "precise, but no evidence below τ_hi");
    for i in 0..5 {
        let id = stored(&mut st, &format!("https://x.org/near{i}"), &format!("Near {i}"), 0.52, Band::Review);
        st.decisions.push(decision(&id, Decision::Accept, By::Human, 0.52, now()));
    }
    let row = calibrate::adjust(&st, now()).expect("lowered");
    assert!((row.tau_hi_new - 0.50).abs() < 1e-9);
}

// ---------------------------------------------------------------- scheduler

fn channel(polls: u64, accepted: u64, rejected: u64, lambda: f64, last: Option<Ts>) -> ChannelRow {
    ChannelRow {
        id: chan_id(),
        topic: "agent-memory".into(),
        kind: "medium.tag".into(),
        arg: "ai-agents".into(),
        origin: Origin::Seed,
        status: ChannelStatus::Active,
        polls,
        accepted,
        rejected,
        lambda_per_hour: lambda,
        last_polled_at: last.map(format_ts),
        pages_per_poll: 1.0,
        ..ChannelRow::default()
    }
}

#[test]
fn lambda_is_an_ewma_of_new_items_per_hour() {
    let cfg = config("").scheduler;
    let ch = channel(1, 0, 0, 2.0, Some(now() - 10 * HOUR));
    let next = schedule::after_poll(&ch, &schedule::PollOutcome { items: 30, new_items: 30, pages_used: 2, marker: None, ok: true }, now(), &cfg);
    assert!((next.lambda_per_hour - (0.3 * 3.0 + 0.7 * 2.0)).abs() < 1e-12);
    assert_eq!((next.polls, next.items_seen, next.new_items), (2, 30, 30));
    assert_eq!(next.last_polled_at.as_deref(), Some(format_ts(now()).as_str()));
    // the first poll has no previous one: its rate is over the initial window
    let first = schedule::after_poll(&channel(0, 0, 0, 0.0, None), &schedule::PollOutcome { items: 0, new_items: 168, pages_used: 1, marker: None, ok: true }, now(), &cfg);
    assert!((first.lambda_per_hour - 1.0).abs() < 1e-12);
}

#[test]
fn a_failed_poll_keeps_the_old_marker() {
    let cfg = config("").scheduler;
    let mut ch = channel(3, 0, 0, 1.0, Some(now() - HOUR));
    ch.marker = Some(Marker { url: "https://x.org/old".into(), published_at: None });
    let newer = Some(Marker { url: "https://x.org/new".into(), published_at: None });
    let failed = schedule::after_poll(&ch, &schedule::PollOutcome { items: 2, new_items: 2, pages_used: 1, marker: newer.clone(), ok: false }, now(), &cfg);
    assert_eq!(failed.marker.unwrap().url, "https://x.org/old", "a stopped list may not have reached the old marker: moving it would skip articles");
    let ok = schedule::after_poll(&ch, &schedule::PollOutcome { items: 2, new_items: 2, pages_used: 1, marker: newer, ok: true }, now(), &cfg);
    assert_eq!(ok.marker.unwrap().url, "https://x.org/new");
}

#[test]
fn value_follows_the_formula_with_urgency_and_ucb() {
    let cfg = config("").scheduler;
    // a = (1+3)/(2+3+1) = 2/3; λΔt = 0.5 * 10 = 5 < 0.8 L; exploit = 1.0 * 2/3 * 5 / 1; bonus = 0.5 * sqrt(ln(10+1) / (4+1))
    let ch = channel(4, 3, 1, 0.5, Some(now() - 10 * HOUR));
    let v = schedule::value(&ch, 1.0, 10, now(), &cfg, 10);
    assert!((v.acceptance - 2.0 / 3.0).abs() < 1e-12);
    assert!((v.exploit - 2.0 / 3.0 * 5.0).abs() < 1e-9, "{v:?}");
    assert!((v.bonus - 0.5 * ((11f64).ln() / 5.0).sqrt()).abs() < 1e-12);
    assert!(!v.urgent);
    // λΔt near L: urgency boost, and the expected count is capped at L
    let busy = channel(4, 3, 1, 5.0, Some(now() - 10 * HOUR));
    let u = schedule::value(&busy, 1.0, 10, now(), &cfg, 10);
    assert!(u.urgent);
    assert!((u.expected_new - 10.0).abs() < 1e-12);
    assert!((u.exploit - 2.0 / 3.0 * 10.0 * 1.5).abs() < 1e-9);
    // a channel never polled gets the largest exploration bonus
    let fresh = schedule::value(&channel(0, 0, 0, 0.0, None), 1.0, 10, now(), &cfg, 10);
    assert!(fresh.bonus > v.bonus);
}

#[test]
fn discovery_share_is_clamped() {
    assert!((schedule::discovery_share(0, 200, 0.2, 0.6) - 0.6).abs() < 1e-12);
    assert!((schedule::discovery_share(100, 200, 0.2, 0.6) - 0.5).abs() < 1e-12);
    assert!((schedule::discovery_share(1000, 200, 0.2, 0.6) - 0.2).abs() < 1e-12);
}

#[test]
fn the_plan_picks_channels_by_value_within_the_discovery_budget() {
    let mut st = State::new(config("budget:\n  pages_per_day: 10\n  queue_target: 100\n  discovery_share_min: 0.2\n  discovery_share_max: 0.6\n"), Topics::parse(TOPICS).unwrap());
    let kinds: HashSet<String> = ["medium.tag".to_string()].into();
    for (arg, lambda, pages) in [("hot", 5.0, 2.0), ("warm", 1.0, 2.0), ("cold", 0.01, 2.0), ("big", 5.0, 9.0)] {
        let mut ch = channel(5, 2, 2, lambda, Some(now() - 2 * HOUR));
        ch.id = schedule::channel_id("agent-memory", "medium.tag", arg);
        ch.arg = arg.into();
        ch.pages_per_poll = pages;
        st.channels.insert(ch.id.clone(), ch);
    }
    // the seed channels of topics.yaml join as never-polled channels
    let p = schedule::plan(&st, now(), &kinds);
    // queue empty: share 0.6 of 10 pages = 6
    assert_eq!(p.budget.discovery_pages, 6);
    let chosen: Vec<&str> = p.entries.iter().filter(|e| e.chosen).map(|e| e.arg.as_str()).collect();
    assert!(chosen.contains(&"hot"), "{chosen:?}");
    assert!(!chosen.contains(&"big"), "9 pages never fit in 6");
    assert!(!chosen.contains(&"cold") || chosen.len() <= 3);
    let pages: f64 = p.entries.iter().filter(|e| e.chosen).map(|e| e.pages).sum();
    assert!(pages <= 6.0);
    // sorted by V, descending
    assert!(p.entries.windows(2).all(|w| w[0].value >= w[1].value));
    // pages already spent today come off the budget
    st.polls.push(PollRow {
        poll_id: "p".into(),
        at: format_ts(now() - HOUR),
        channel: "x".into(),
        provider: "fake".into(),
        status: "ok".into(),
        pages_used: 6,
        items: 0,
        new_items: 0,
        reached_marker: true,
        detail: None,
    });
    let p2 = schedule::plan(&st, now(), &kinds);
    assert_eq!(p2.budget.remaining, 0);
    assert!(p2.entries.iter().all(|e| !e.chosen));
    // a kind no provider handles is never chosen
    assert!(schedule::plan(&st, now(), &HashSet::new()).entries.iter().all(|e| !e.chosen));
}

#[test]
fn a_list_is_read_down_to_the_marker_and_no_further() {
    let items = vec![item("https://x.org/3", "c"), item("https://x.org/2", "b"), item("https://x.org/1", "a")];
    let marker = Marker { url: "https://X.org/2/".into(), published_at: None };
    let (kept, reached) = schedule::truncate_at_marker(items.clone(), Some(&marker));
    assert_eq!((kept.len(), reached), (1, true));
    let (kept, reached) = schedule::truncate_at_marker(items.clone(), None);
    assert_eq!((kept.len(), reached), (3, false));
    // an item older than the marker's date also ends the list
    let dated = Marker { url: "https://x.org/gone".into(), published_at: Some("2026-12-01T00:00:00Z".into()) };
    let mut older = items.clone();
    older[1].published_at = Some("2026-11-20T00:00:00Z".into());
    let (kept, reached) = schedule::truncate_at_marker(older, Some(&dated));
    assert_eq!((kept.len(), reached), (1, true));
}

#[test]
fn a_tag_common_among_accepted_articles_becomes_an_exploring_channel_up_to_a_cap() {
    let mut st = state();
    for i in 0..3 {
        let id = stored(&mut st, &format!("https://x.org/t{i}"), &format!("Tagged {i}"), 0.8, Band::Accept);
        st.candidates.get_mut(&id).unwrap().tags = vec!["Memory Systems".into(), "agents".into(), format!("only-{i}")];
        st.decisions.push(decision(&id, Decision::Accept, By::Auto, 0.8, now()));
    }
    let new = schedule::expansions(&st, true);
    let args: Vec<&str> = new.iter().map(|c| c.arg.as_str()).collect();
    assert_eq!(args, vec!["agents", "memory-systems"]);
    assert!(new.iter().all(|c| c.status == ChannelStatus::Exploring && c.origin == Origin::Auto && c.kind == "medium.tag"));
    // without a provider for the kind nothing is added
    assert!(schedule::expansions(&st, false).is_empty());
    // the cap counts the auto channels the topic already has
    for c in &new {
        st.channels.insert(c.id.clone(), c.clone());
    }
    assert!(schedule::expansions(&st, true).is_empty(), "already channels");
    let mut capped = State::new(config("scheduler:\n  expand_max_per_topic: 1\n"), Topics::parse(TOPICS).unwrap());
    capped.candidates = st.candidates.clone();
    capped.decisions = st.decisions.clone();
    assert_eq!(schedule::expansions(&capped, true).len(), 1);
}

#[test]
fn a_low_yield_channel_becomes_a_retirement_proposal_not_a_removal() {
    let mut st = state();
    let ch = channel(12, 0, 30, 1.0, Some(now()));
    st.channels.insert(ch.id.clone(), ch.clone());
    let props = schedule::retirement_proposals(&st);
    assert_eq!(props.len(), 1);
    assert_eq!(props[0].channel, ch.id);
    assert_eq!(st.channels[&ch.id].status, ChannelStatus::Active, "nothing changed by proposing");
    // reviewed and kept: not proposed again until another retire_min_polls polls
    let mut kept = ch.clone();
    kept.retire_reviewed_at_polls = Some(12);
    st.channels.insert(kept.id.clone(), kept);
    assert!(schedule::retirement_proposals(&st).is_empty());
    // too few polls: no proposal
    let mut young = state();
    young.channels.insert(ch.id.clone(), channel(3, 0, 30, 1.0, Some(now())));
    assert!(schedule::retirement_proposals(&young).is_empty());
}

#[test]
fn frequent_tags_no_topic_covers_are_a_new_topic_signal() {
    let mut st = state();
    for i in 0..6 {
        let id = stored(&mut st, &format!("https://x.org/s{i}"), &format!("Signal {i}"), 0.1, Band::Reject);
        st.candidates.get_mut(&id).unwrap().tags = vec!["Quantum Computing".into(), "rag".into()];
    }
    let s = schedule::new_topic_signals(&st, now());
    assert_eq!(s.len(), 1);
    assert_eq!((s[0].tag.as_str(), s[0].count), ("quantum-computing", 6));
}

#[test]
fn seed_channels_are_materialized_once() {
    let st = state();
    let seeds = schedule::missing_seed_channels(&st);
    assert_eq!(seeds.len(), 2);
    assert!(seeds.iter().all(|c| c.origin == Origin::Seed && c.status == ChannelStatus::Active && c.polls == 0));
    let mut st2 = state();
    for c in seeds {
        st2.channels.insert(c.id.clone(), c);
    }
    assert!(schedule::missing_seed_channels(&st2).is_empty());
}

// ---------------------------------------------------------------- fetch events

#[test]
fn fetch_events_move_queue_state_once_and_noise_counts_against_the_channel() {
    let mut st = state();
    st.channels.insert(chan_id(), channel(2, 0, 0, 1.0, Some(now())));
    let mut ids = vec![];
    for (i, kind) in [FetchKind::Fetched, FetchKind::Noise, FetchKind::Failed, FetchKind::LoginRequired].into_iter().enumerate() {
        let url = format!("https://x.org/q{i}");
        let id = stored(&mut st, &url, &format!("Q {i}"), 0.8, Band::Accept);
        st.decisions.push(decision(&id, Decision::Accept, By::Auto, 0.8, now()));
        st.queue.insert(id.clone(), QueueRow { id: id.clone(), url: url.clone(), topic: "agent-memory".into(), priority: 0.8, enqueued_at: format_ts(now()), state: QueueState::Pending });
        st.events.push(FetchEvent { id: id.clone(), url, event: kind, path: None, sha256: None, title: None, reason: None, at: format_ts(now()) });
        ids.push(id);
    }
    st.events.push(FetchEvent { id: "unknown".into(), url: "https://x.org/u".into(), event: FetchKind::Fetched, path: None, sha256: None, title: None, reason: None, at: format_ts(now()) });
    let ing = cycle::ingest_fetch_events(&st);
    let q: BTreeMap<&str, QueueState> = ing.queue.iter().map(|r| (r.id.as_str(), r.state)).collect();
    assert_eq!(q.get(ids[0].as_str()), Some(&QueueState::Fetched));
    assert_eq!(q.get(ids[1].as_str()), Some(&QueueState::Noise));
    assert_eq!(q.get(ids[2].as_str()), Some(&QueueState::Failed));
    assert_eq!(q.get(ids[3].as_str()), None, "login_required: the collector stopped; the item stays pending");
    assert_eq!((ing.unknown, ing.collector_stops), (1, 1));
    // applied once, nothing more to do
    for r in &ing.queue {
        st.queue.insert(r.id.clone(), r.clone());
    }
    assert!(cycle::ingest_fetch_events(&st).queue.is_empty());
    // the noise article counts as a reject for the channel that found it
    let counted = schedule::recount(&st);
    let c = counted.iter().find(|c| c.id == chan_id()).unwrap();
    assert_eq!((c.accepted, c.rejected), (3, 1));
}

#[test]
fn a_skipped_fetch_event_is_terminal_and_is_not_a_failure_or_a_reject() {
    let mut st = state();
    st.channels.insert(chan_id(), channel(1, 0, 0, 1.0, Some(now())));
    let url = "https://x.org/robots-no".to_string();
    let id = stored(&mut st, &url, "Skip me", 0.8, Band::Accept);
    st.decisions.push(decision(&id, Decision::Accept, By::Auto, 0.8, now()));
    st.queue.insert(id.clone(), QueueRow { id: id.clone(), url: url.clone(), topic: "agent-memory".into(), priority: 0.8, enqueued_at: format_ts(now()), state: QueueState::Pending });
    st.events.push(FetchEvent { id: id.clone(), url, event: FetchKind::Skipped, path: None, sha256: None, title: None, reason: Some("robots.txt disallows /robots-no".into()), at: format_ts(now()) });
    let ing = cycle::ingest_fetch_events(&st);
    assert_eq!(ing.queue.len(), 1);
    assert_eq!(ing.queue[0].state, QueueState::Skipped);
    assert_eq!(ing.collector_stops, 0, "skipped is terminal, not a collector stop");
    for r in &ing.queue {
        st.queue.insert(r.id.clone(), r.clone());
    }
    assert!(cycle::ingest_fetch_events(&st).queue.is_empty(), "applied once");
    let c = schedule::recount(&st).into_iter().find(|c| c.id == chan_id()).map(|c| (c.accepted, c.rejected));
    assert_eq!(c.unwrap_or((1, 0)), (1, 0), "no reject for the channel");
    assert_eq!(ks_core::discovery::stats::stats(&st)["queue"]["skipped"], 1);
    let line = serde_json::to_string(&st.events[0]).unwrap();
    assert!(line.contains(r#""event":"skipped""#) && line.contains(r#""reason":"robots.txt disallows"#), "{line}");
}

// ---------------------------------------------------------------- provider output

#[test]
fn provider_output_is_parsed_strictly() {
    let ok = "{\"type\":\"item\",\"url\":\"https://x.org/a\",\"title\":\"A\",\"tags\":[\"t\"]}\n{\"type\":\"poll_end\",\"pages_used\":1,\"marker\":{\"url\":\"https://x.org/a\",\"published_at\":null},\"reached_marker\":true,\"status\":\"ok\",\"detail\":\"\"}\n";
    let r = parse_output(ok, Some(0));
    assert_eq!((r.items.len(), r.stop.is_none()), (1, true), "{:?}", r.stop);
    assert_eq!(r.end.as_ref().unwrap().pages_used, 1);
    let rate = "{\"type\":\"item\",\"url\":\"https://x.org/a\",\"title\":\"A\"}\n{\"type\":\"poll_end\",\"pages_used\":1,\"marker\":null,\"reached_marker\":false,\"status\":\"rate_limited\",\"detail\":\"429\"}\n";
    assert_eq!(parse_output(rate, Some(3)).stop.unwrap().0, Stop::RateLimited);
    assert_eq!(parse_output("", Some(4)).stop.unwrap().0, Stop::Blocked);
    // exit 0 but the status says blocked: the stricter one wins
    assert_eq!(parse_output(&ok.replace("\"ok\"", "\"login_required\""), Some(0)).stop.unwrap().0, Stop::Blocked);
    for (bad, code) in [("not json\n", Some(0)), ("{\"type\":\"item\",\"url\":\"https://x.org/a\",\"title\":\"A\"}\n", Some(0)), (ok, Some(1)), (ok, None), ("{\"type\":\"other\"}\n", Some(0))] {
        let r = parse_output(bad, code);
        assert_eq!(r.stop.as_ref().map(|s| s.0), Some(Stop::Failed), "{bad:?} {code:?}");
        assert!(r.items.is_empty(), "a broken poll keeps nothing");
    }
}

// ---------------------------------------------------------------- the poll cycle

struct FakeProvider {
    /// arg -> (items, status, pages)
    lists: BTreeMap<String, (Vec<PollItem>, Option<Stop>)>,
    seen: Vec<PollRequest>,
}
impl Provider for FakeProvider {
    fn poll(&mut self, req: &PollRequest) -> PollResult {
        self.seen.push(req.clone());
        let (items, stop) = self.lists.get(&req.channel.arg).cloned().unwrap_or_default();
        let marker = items.first().map(|i| Marker { url: i.url.clone(), published_at: i.published_at.clone() });
        let status = match stop {
            None => "ok",
            Some(Stop::RateLimited) => "rate_limited",
            Some(_) => "blocked",
        };
        PollResult { end: Some(PollEnd { pages_used: 1, marker, reached_marker: false, status: status.into(), detail: None }), stop: stop.map(|s| (s, status.to_string())), items }
    }
}

fn write_dir(t: &Tmp, extra: &str) -> Dir {
    let d = Dir::new(&t.0);
    std::fs::write(d.config(), format!("providers:\n  fake:\n    exec: [fake-bin]\n    kinds: [medium.tag]\n{extra}")).unwrap();
    std::fs::write(d.topics(), TOPICS).unwrap();
    d
}

#[test]
fn a_poll_cycle_plans_polls_selects_and_writes_every_file() {
    let t = Tmp::new();
    let d = write_dir(&t, "");
    let mut fake = FakeProvider { lists: BTreeMap::new(), seen: vec![] };
    fake.lists.insert("ai-agents".into(), (vec![item("https://x.org/a1", "Agent memory and long-term memory for agents"), item("https://x.org/a2", "A vector database primer")], None));
    fake.lists.insert("llm".into(), (vec![item("https://x.org/b1", "Baking bread at home")], None));
    let mut providers = ProviderSet::default();
    providers.add("fake", &["medium.tag"], Box::new(fake));
    let report = cycle::poll(&d, &mut providers, &mut Unavailable("none".into()), now(), None).unwrap();
    assert_eq!(report.polled.len(), 2, "{report:?}");
    assert_eq!((report.accepted, report.review, report.rejected), (1, 1, 1));

    let st = State::load(&d).unwrap();
    assert_eq!(st.candidates.len(), 3);
    assert_eq!(st.queue.len(), 1);
    assert_eq!(st.channels.len(), 2);
    assert!(st.channels.values().all(|c| c.polls == 1 && c.marker.is_some()));
    assert_eq!(st.polls.len(), 2);

    // second cycle: the marker goes to the provider and nothing old is selected again
    let mut fake = FakeProvider { lists: BTreeMap::new(), seen: vec![] };
    fake.lists.insert("ai-agents".into(), (vec![item("https://x.org/a3", "Long-term memory notes"), item("https://x.org/a1", "Agent memory and long-term memory for agents")], None));
    let mut providers = ProviderSet::default();
    providers.add("fake", &["medium.tag"], Box::new(fake));
    let r2 = cycle::poll(&d, &mut providers, &mut Unavailable("none".into()), now() + 6 * HOUR, None).unwrap();
    let st2 = State::load(&d).unwrap();
    assert_eq!(st2.candidates.len(), 4, "{r2:?}");
    let ch = &st2.channels[&chan_id()];
    assert_eq!((ch.polls, ch.new_items), (2, 3));
}

fn three_bands() -> ProviderSet {
    let mut fake = FakeProvider { lists: BTreeMap::new(), seen: vec![] };
    fake.lists.insert("ai-agents".into(), (vec![item("https://x.org/a1", "Agent memory and long-term memory for agents"), item("https://x.org/a2", "A vector database primer")], None));
    fake.lists.insert("llm".into(), (vec![item("https://x.org/b1", "Baking bread at home")], None));
    let mut providers = ProviderSet::default();
    providers.add("fake", &["medium.tag"], Box::new(fake));
    providers
}

/// A cycle killed after its candidates append (and, second case, after its decisions append) leaves exactly what it
/// wrote so far: the seed channel rows, the candidates, maybe the decisions. Here the cycle runs whole and the files
/// are cut back to that point. The next command must not lose the accepted article: it is queued, and the review
/// article is in the digest.
#[test]
fn a_cycle_killed_between_its_appends_strands_no_candidate() {
    for keep_decisions in [false, true] {
        let t = Tmp::new();
        let d = write_dir(&t, "");
        let r = cycle::poll(&d, &mut three_bands(), &mut Unavailable("none".into()), now(), None).unwrap();
        assert_eq!((r.accepted, r.review, r.rejected), (1, 1, 1));
        let seeds: Vec<ChannelRow> = read_jsonl::<ChannelRow>(&d.channels(), &mut vec![]).unwrap().into_iter().filter(|c| c.polls == 0).collect();
        std::fs::remove_file(d.channels()).unwrap();
        append_jsonl(&d.channels(), &seeds).unwrap();
        for p in [d.queue(), d.polls()] {
            std::fs::remove_file(p).unwrap();
        }
        if !keep_decisions {
            std::fs::remove_file(d.decisions()).unwrap();
        }

        cycle::poll(&d, &mut three_bands(), &mut Unavailable("none".into()), now() + HOUR, None).unwrap();
        let st = State::load(&d).unwrap();
        let a1 = candidate_id(&canonical_url("https://x.org/a1").unwrap());
        let b1 = candidate_id(&canonical_url("https://x.org/b1").unwrap());
        assert_eq!(st.queue.get(&a1).map(|q| q.state), Some(QueueState::Pending), "keep_decisions {keep_decisions}: the accepted article is queued");
        assert_eq!(st.queue.len(), 1);
        assert_eq!(st.final_decision(&a1).map(|x| x.decision), Some(Decision::Accept));
        assert_eq!(st.final_decision(&b1).map(|x| x.decision), Some(Decision::Reject));
        assert_eq!(st.decisions.len(), 2, "one decision each, none twice: {:?}", st.decisions);
        let dg = digest::build(&st, now() + HOUR);
        assert!(dg.items.iter().any(|i| i.kind == ItemKind::Review && i.title == "A vector database primer"), "{dg:?}");
    }
}

/// The same recovery for a command that only reads (`ks discover queue`): it sees the article queued, and writes
/// nothing.
#[test]
fn recovery_in_memory_shows_what_a_killed_cycle_left_out() {
    let mut st = state();
    let acc = stored(&mut st, "https://x.org/acc", "Accepted then killed", 0.8, Band::Accept);
    let rev = stored(&mut st, "https://x.org/rev", "In review", 0.4, Band::Review);
    let rec = cycle::recover(&mut st, now());
    assert_eq!(rec.decisions.len(), 1);
    assert_eq!((rec.decisions[0].id.as_str(), rec.decisions[0].decision, rec.decisions[0].by), (acc.as_str(), Decision::Accept, By::Auto));
    assert_eq!(rec.queue.len(), 1);
    assert_eq!((rec.queue[0].id.as_str(), rec.queue[0].state), (acc.as_str(), QueueState::Pending));
    assert!((rec.queue[0].priority - 0.8).abs() < 1e-12);
    assert!(st.queue.contains_key(&acc) && !st.queue.contains_key(&rev));
    // a consistent state recovers nothing
    let again = cycle::recover(&mut st, now());
    assert!(again.decisions.is_empty() && again.queue.is_empty());
}

/// A provider that lists by relevance (a search engine), not newest first.
struct RelevanceProvider(Vec<PollItem>);
impl Provider for RelevanceProvider {
    fn poll(&mut self, req: &PollRequest) -> PollResult {
        let items = if req.channel.arg == "ai-agents" { self.0.clone() } else { vec![] };
        PollResult { end: Some(PollEnd { pages_used: 1, marker: None, reached_marker: true, status: "ok".into(), detail: None }), stop: None, items }
    }
    fn lists_newest_first(&self) -> bool {
        false
    }
}

/// Search results come by relevance, so last time's top result says nothing about what is new: a new result ranked
/// below it is kept, and only results seen before are dropped (as duplicates).
#[test]
fn a_relevance_ordered_list_is_not_cut_at_a_marker() {
    let t = Tmp::new();
    let d = write_dir(&t, "");
    let mut st = State::load(&d).unwrap();
    let old = stored(&mut st, "https://x.org/old-top", "Old top result about agent memory", 0.8, Band::Review);
    append_jsonl(&d.candidates(), &[st.candidates[&old].clone()]).unwrap();
    // the channel as a poll with a URL marker left it
    let mut ch = channel(1, 0, 0, 0.5, Some(now() - DAY));
    ch.marker = Some(Marker { url: "https://x.org/old-top".into(), published_at: None });
    append_jsonl(&d.channels(), &[ch]).unwrap();
    let list = vec![
        item("https://x.org/new-1", "Agent memory for planning agents"),
        item("https://x.org/old-top", "Old top result about agent memory"),
        item("https://x.org/new-2", "Long-term memory stores compared"),
        item("https://x.org/new-3", "Episodic agent memory in practice"),
    ];
    let mut providers = ProviderSet::default();
    providers.add("search", &["medium.tag"], Box::new(RelevanceProvider(list)));
    let r = cycle::poll(&d, &mut providers, &mut Unavailable("none".into()), now(), None).unwrap();
    assert!(r.polled.iter().any(|p| p.channel == chan_id()), "{r:?}");
    assert_eq!(r.dropped.get("duplicate: url"), Some(&1), "{r:?}");
    let st = State::load(&d).unwrap();
    for u in ["https://x.org/new-1", "https://x.org/new-2", "https://x.org/new-3"] {
        assert!(st.candidates.contains_key(&candidate_id(&canonical_url(u).unwrap())), "{u} was cut off: {r:?}");
    }
}

#[test]
fn a_rate_limited_provider_is_not_polled_again_in_the_same_cycle() {
    let t = Tmp::new();
    let d = write_dir(&t, "");
    let mut fake = FakeProvider { lists: BTreeMap::new(), seen: vec![] };
    fake.lists.insert("ai-agents".into(), (vec![item("https://x.org/a1", "Agent memory")], Some(Stop::RateLimited)));
    fake.lists.insert("llm".into(), (vec![item("https://x.org/a1", "Agent memory")], Some(Stop::RateLimited)));
    let mut providers = ProviderSet::default();
    providers.add("fake", &["medium.tag"], Box::new(fake));
    let report = cycle::poll(&d, &mut providers, &mut Unavailable("none".into()), now(), None).unwrap();
    assert_eq!(report.polled.len(), 1, "{report:?}");
    assert_eq!(report.stopped.len(), 1);
    assert_eq!(report.stopped[0].provider, "fake");
    let st = State::load(&d).unwrap();
    // the polled channel keeps no marker (the stopped list may have a gap) but its items are kept
    assert!(st.channels.values().all(|c| c.marker.is_none()));
    assert_eq!(st.candidates.len(), 1);
    assert_eq!(st.polls.len(), 1);
    assert_eq!(st.polls[0].status, "rate_limited");
}

// ---------------------------------------------------------------- novelty through ks search

fn have_card() -> ks_core::card::Card {
    let mut c = ks_core::card::Card::new("https://x.org/have");
    c.title = Some("Agent memory with long-term recall".into());
    c.summary = vec!["How agents store episodic memory".into()];
    c
}

fn empty_vocab() -> ks_core::vocab::Vocab {
    ks_core::vocab::Vocab::from_json(r#"{"version":1,"terms":[]}"#, "t").unwrap()
}

const PROBES: [&str; 3] = ["Agent memory with long-term recall", "Agent memory for robots and drones", "Baking bread"];

#[test]
fn novelty_over_the_card_files_is_the_share_of_title_words_the_best_card_has() {
    let mut n = ks_core::discovery::novelty::CardsNovelty { cards: vec![have_card()], vocab: empty_vocab() };
    // stopwords (with, for, and) are not query terms
    assert_eq!(n.max_similarity(PROBES[0], ""), Some(1.0));
    assert_eq!(n.max_similarity(PROBES[1], ""), Some(0.5));
    assert_eq!(n.max_similarity(PROBES[2], ""), Some(0.0));
}

#[test]
fn novelty_over_the_redis_index_agrees_with_the_card_files() {
    let Some(url) = ks_core::testkit::test_redis_url() else { return };
    let prefix = format!("kstest-discovery-{}:", std::process::id());
    let fp = ks_core::index::Fingerprints { vocab_fp: "v".into(), cards_fp: "c".into(), long_fp: "l".into() };
    let mut index = ks_core::index::Index::connect(&url, &prefix).unwrap();
    index.rebuild_with(&[have_card()], &empty_vocab(), None, &fp).unwrap();
    let checked = index.check_fresh(&fp, "rebuild").unwrap();
    let mut redis = ks_core::discovery::novelty::IndexNovelty { index, checked, vocab: empty_vocab(), failed: None };
    let mut files = ks_core::discovery::novelty::CardsNovelty { cards: vec![have_card()], vocab: empty_vocab() };
    let got: Vec<_> = PROBES.iter().map(|p| redis.max_similarity(p, "")).collect();
    ks_core::index::Index::connect(&url, &prefix).unwrap().purge().unwrap();
    assert_eq!(got, PROBES.iter().map(|p| files.max_similarity(p, "")).collect::<Vec<_>>());
    assert!(redis.failed.is_none());
}

/// Card A matches one vocabulary term of the title, card B holds every word of it. Search ranks A first (vocabulary
/// matches before text hits), but B is the near-duplicate: N measures the most similar of the top cards, not the
/// top-ranked one.
fn near_duplicate_pool() -> (Vec<ks_core::card::Card>, ks_core::vocab::Vocab) {
    let vocab = ks_core::vocab::Vocab::from_json(r#"{"version":1,"terms":[{"term":"kubernetes","facet":"entity","aliases":[]}]}"#, "t").unwrap();
    let mut a = ks_core::card::Card::new("https://x.org/a");
    a.title = Some("Cluster notes".into());
    a.tech_keywords = vec!["kubernetes".into()];
    let mut b = ks_core::card::Card::new("https://x.org/b");
    b.title = Some("Release notes".into());
    b.summary = vec!["How kubernetes rollback works, deployment strategies explained step by step".into()];
    (vec![a, b], vocab)
}

const NEAR_DUPLICATE: &str = "Kubernetes rollback deployment strategies explained";

#[test]
fn novelty_takes_the_most_similar_of_the_top_cards_not_the_top_ranked_one() {
    let (cards, vocab) = near_duplicate_pool();
    let mut n = ks_core::discovery::novelty::CardsNovelty { cards, vocab };
    assert_eq!(n.max_similarity(NEAR_DUPLICATE, ""), Some(1.0));
}

#[test]
fn novelty_over_the_redis_index_takes_the_most_similar_of_the_top_cards() {
    let Some(url) = ks_core::testkit::test_redis_url() else { return };
    let prefix = format!("kstest-discovery-near-{}:", std::process::id());
    let fp = ks_core::index::Fingerprints { vocab_fp: "v".into(), cards_fp: "c".into(), long_fp: "l".into() };
    let (cards, vocab) = near_duplicate_pool();
    let mut index = ks_core::index::Index::connect(&url, &prefix).unwrap();
    index.rebuild_with(&cards, &vocab, None, &fp).unwrap();
    let checked = index.check_fresh(&fp, "rebuild").unwrap();
    let mut redis = ks_core::discovery::novelty::IndexNovelty { index, checked, vocab, failed: None };
    let got = redis.max_similarity(NEAR_DUPLICATE, "");
    ks_core::index::Index::connect(&url, &prefix).unwrap().purge().unwrap();
    assert_eq!(got, Some(1.0), "{:?}", redis.failed);
}

/// A state where the evidence asks to lower τ_hi: audited auto-accepts all right, and people accepting what sits just
/// below τ_hi.
fn asks_to_lower(selection: &str, tau: f64, step: f64) -> State {
    let mut st = State::new(config(&format!("selection:\n{selection}")), Topics::parse(TOPICS).unwrap());
    for i in 0..5 {
        audited(&mut st, i, 0.95, Decision::Accept);
    }
    let near = tau - step / 2.0;
    for i in 0..5 {
        let id = stored(&mut st, &format!("https://x.org/near{i}"), &format!("Near {i}"), near, Band::Review);
        st.decisions.push(decision(&id, Decision::Accept, By::Human, near, now()));
    }
    st
}

#[test]
fn lowering_tau_hi_stops_at_tau_hi_min() {
    let st = asks_to_lower("  tau_hi: 0.37\n  tau_lo: 0.15\n  tau_hi_min: 0.35\n  tau_step: 0.05\n", 0.37, 0.05);
    let row = calibrate::adjust(&st, now()).expect("lowered");
    assert!((row.tau_hi_new - 0.35).abs() < 1e-9, "{row:?}");
}

#[test]
fn lowering_tau_hi_stays_a_step_above_tau_lo() {
    let st = asks_to_lower("  tau_hi: 0.37\n  tau_lo: 0.3\n  tau_hi_min: 0.2\n  tau_step: 0.05\n", 0.37, 0.05);
    let row = calibrate::adjust(&st, now()).expect("lowered");
    assert!((row.tau_hi_new - 0.35).abs() < 1e-9, "{row:?}");
}

/// When τ_lo + step is already above τ_hi there is no room to lower it: τ_hi stays, it is never raised by a step that
/// says "lower" (and never above tau_hi_max).
#[test]
fn a_lowering_step_never_raises_tau_hi() {
    let st = asks_to_lower("  tau_hi: 0.2\n  tau_lo: 0.18\n  tau_hi_min: 0.1\n  tau_hi_max: 0.2\n  tau_step: 0.05\n", 0.2, 0.05);
    assert_eq!(calibrate::adjust(&st, now()), None);
}
