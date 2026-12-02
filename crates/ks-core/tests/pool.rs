//! The served card pool: validation gate, quarantine of unreadable/unparsable files, duplicate ids.
use ks_core::card::Card;
use ks_core::pool::{find_card, load_pool, ExcludedKind};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

static N: AtomicUsize = AtomicUsize::new(0);

struct Tmp(PathBuf);
impl Tmp {
    fn new() -> Tmp {
        let p = std::env::temp_dir().join(format!("ks-pool-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        Tmp(p)
    }
}
impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// A card that passes every `ks card validate` rule.
fn valid(key: &str, topic: &str, title: &str) -> Card {
    let mut c = Card::new(key);
    c.title = Some(title.into());
    c.topic = Some(topic.into());
    c.evidence_type = Some("tutorial".into());
    c.tech_keywords = vec!["redis".into(), "ttl".into(), "kafka".into()];
    c.problems = vec!["가나다".into(), "라마바".into()];
    c.summary = vec!["첫째 줄 요약입니다 열 자 이상.".into(), "둘째 줄 요약입니다 열 자 이상.".into(), "셋째 줄 요약입니다 열 자 이상.".into()];
    c.limits = "한계 설명 한 줄입니다 열 자 이상.".into();
    c
}

/// Write `c` where `ks card import` puts it: `<cards>/<topic>/<id>.md`.
fn put(cards: &Path, c: &Card) -> PathBuf {
    let dir = cards.join(c.topic.as_deref().unwrap());
    fs::create_dir_all(&dir).unwrap();
    let p = dir.join(format!("{}.md", c.id));
    fs::write(&p, c.render()).unwrap();
    p
}

fn kinds(pool: &ks_core::pool::Pool) -> Vec<(String, ExcludedKind)> {
    pool.excluded.iter().map(|e| (e.path.file_name().unwrap().to_string_lossy().into_owned(), e.kind)).collect()
}

#[test]
fn a_clean_directory_serves_every_card_in_sorted_path_order() {
    let t = Tmp::new();
    let (a, b) = (valid("https://m.com/a", "t2", "A"), valid("https://m.com/b", "t1", "B"));
    let (pa, pb) = (put(&t.0, &a), put(&t.0, &b));
    let pool = load_pool(&t.0).unwrap();
    assert_eq!(pool.cards, vec![b, a]);
    assert_eq!(pool.paths, vec![pb, pa]);
    assert!(pool.excluded.is_empty());
    assert_eq!(pool.files(), 2);
}

#[test]
fn invalid_unparsable_and_unreadable_files_are_excluded_with_their_rule_and_the_rest_still_loads() {
    let t = Tmp::new();
    let good = valid("https://m.com/good", "t", "Good");
    put(&t.0, &good);
    // an L1 rule: limits too short
    let mut short = valid("https://m.com/short", "t", "Short");
    short.limits = "짧음".into();
    put(&t.0, &short);
    // the location rule: right card, wrong file name
    let misplaced = valid("https://m.com/misplaced", "t", "Misplaced");
    fs::write(t.0.join("t").join("misplaced.md"), misplaced.render()).unwrap();
    // not a card at all
    fs::write(t.0.join("t").join("junk.md"), "not a card").unwrap();
    // not UTF-8
    fs::write(t.0.join("t").join("binary.md"), [0xff, 0xfe, 0x00]).unwrap();

    let pool = load_pool(&t.0).unwrap();
    assert_eq!(pool.cards, vec![good]);
    assert_eq!(pool.files(), 5);
    let mut got = kinds(&pool);
    got.sort_by(|x, y| x.0.cmp(&y.0));
    let mut want = vec![
        ("binary.md".to_string(), ExcludedKind::Unreadable),
        ("junk.md".to_string(), ExcludedKind::Unparsable),
        ("misplaced.md".to_string(), ExcludedKind::Invalid),
        (format!("{}.md", short.id), ExcludedKind::Invalid),
    ];
    want.sort_by(|x, y| x.0.cmp(&y.0));
    assert_eq!(got, want);
    let rule = |name: &str| pool.excluded.iter().find(|e| e.path.ends_with(name)).unwrap().errors.join(" | ");
    assert!(rule(&format!("{}.md", short.id)).starts_with("limits:"), "{}", rule(&format!("{}.md", short.id)));
    assert!(rule("misplaced.md").contains("path:") && rule("misplaced.md").contains(&misplaced.id), "{}", rule("misplaced.md"));
    assert!(!rule("junk.md").is_empty() && !rule("binary.md").is_empty());
}

#[test]
fn a_duplicate_id_across_topics_keeps_the_first_file_in_sorted_order_and_reports_the_other() {
    let t = Tmp::new();
    let first = valid("https://m.com/same", "a-topic", "First copy");
    let second = valid("https://m.com/same", "b-topic", "Second copy");
    assert_eq!(first.id, second.id);
    let (p1, p2) = (put(&t.0, &first), put(&t.0, &second));
    let pool = load_pool(&t.0).unwrap();
    assert_eq!(pool.cards, vec![first.clone()]);
    assert_eq!(pool.paths, vec![p1.clone()]);
    assert_eq!(pool.excluded.len(), 1);
    let d = &pool.excluded[0];
    assert_eq!((d.path.clone(), d.kind), (p2, ExcludedKind::Duplicate));
    let msg = d.errors.join(" ");
    assert!(msg.contains(&first.id) && msg.contains(&p1.display().to_string()), "{msg}");
}

#[test]
fn find_card_returns_the_same_winner_as_the_pool() {
    let t = Tmp::new();
    let first = valid("https://m.com/same", "a-topic", "First copy");
    let second = valid("https://m.com/same", "b-topic", "Second copy");
    let (p1, _) = (put(&t.0, &first), put(&t.0, &second));
    let (path, md, card) = find_card(&t.0, &first.id).unwrap().unwrap();
    assert_eq!((path, card.title.as_deref()), (p1, Some("First copy")));
    assert_eq!(md, first.render(), "the file's text, unchanged");

    // the first file breaks a rule: it is not served, so the next valid one is (by search and by get alike)
    let mut broken = first.clone();
    broken.limits = "짧음".into();
    put(&t.0, &broken);
    let pool = load_pool(&t.0).unwrap();
    assert_eq!(pool.cards.iter().map(|c| c.title.as_deref()).collect::<Vec<_>>(), [Some("Second copy")]);
    let (_, _, card) = find_card(&t.0, &first.id).unwrap().unwrap();
    assert_eq!(card.title.as_deref(), Some("Second copy"));

    // no valid file: no card
    fs::remove_file(t.0.join("b-topic").join(format!("{}.md", first.id))).unwrap();
    assert!(find_card(&t.0, &first.id).unwrap().is_none());
    assert!(find_card(&t.0, "0123456789abcdef").unwrap().is_none());
}
