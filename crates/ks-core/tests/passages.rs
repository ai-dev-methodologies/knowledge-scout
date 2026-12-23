//! Passage search: slicing, tokens, hashes and the vector cache (pure), and the merged search on the test Redis (only
//! when KS_TEST_REDIS_URL is set, each test under its own key prefix). Expected tokens and hashes were computed with the
//! Python reference this was specified against.
use ks_core::card::Card;
use ks_core::collect::{Found, Query, Ranking};
use ks_core::fusion::embed::Embedder;
use ks_core::fusion::payload::to_f16_bytes;
use ks_core::index::{Fingerprints, Index, Warmed};
use ks_core::passages::{passage_hash, passage_text, rrf, slices, tokens, PassageSearch, PassageSet, VectorCache, DIM};
use ks_core::vocab::Vocab;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

static N: AtomicUsize = AtomicUsize::new(0);
const HINT: &str = "ks index rebuild --data D";
const VOCAB: &str = r#"{"version":1,"terms":[{"term":"redis","facet":"entity","aliases":[]}]}"#;

// ---------- slicing, text, tokens, merge ----------

#[test]
fn passages_start_every_1000_code_points_and_are_1200_long() {
    let starts = |n: usize| slices(&"가".repeat(n)).iter().map(|(s, _)| *s).collect::<Vec<_>>();
    assert_eq!(starts(1), [0]);
    assert_eq!(starts(200), [0]);
    assert_eq!(starts(1200), [0]);
    assert_eq!(starts(1201), [0, 1000]);
    assert_eq!(starts(2200), [0, 1000]);
    assert_eq!(starts(2201), [0, 1000, 2000]);
    assert_eq!(starts(3500), [0, 1000, 2000, 3000]);
    let body: String = (0..2500u32).map(|i| char::from_u32(0xac00 + i).unwrap()).collect();
    let got = slices(&body);
    assert_eq!(got.iter().map(|(_, t)| t.chars().count()).collect::<Vec<_>>(), [1200, 1200, 500]);
    assert_eq!(got[1].1.chars().next(), body.chars().nth(1000));
}

#[test]
fn the_passage_text_is_the_title_as_the_card_file_spells_it_and_the_slice() {
    let hash = |t: Option<&str>| {
        let mut c = Card::new("k");
        c.title = t.map(str::to_string);
        hex::encode(passage_hash(&passage_text(&c, "본문 body")))
    };
    // YAML quotes this title and doubles the apostrophe; the reference strips the outer quotes only
    assert_eq!(hash(Some("It's \"here\": now")), "b65ecdebd7254c766c18284f4496ed410587b4569a0c75d53eba4bf04663bf8a");
    assert_eq!(hash(Some("Plain title")), "38aacadf91cbb3905e117605d92eb23c28fb23e9896a6a33aa80a1bf4b8be755");
    assert_eq!(hash(None), "66cfbe2099502d7a0842845be2d7ae96a842f5ab1811a3f35dd5e4d9d4443590");
}

#[test]
fn tokens_are_latin_words_their_hyphen_parts_and_hangul_pairs() {
    assert_eq!(
        tokens("Claude-Code v5.6 uses C++, node.js and snake_case_x. 에이전트의 값 a--b x- #1 C#"),
        ["claude-code", "v5.6", "uses", "c", "node.js", "and", "snake_case_x", "a--b", "x", "1", "c", "claude", "code", "a", "b", "에이", "이전", "전트", "트의", "값"]
    );
    assert_eq!(tokens("Redis로 TTL을 30초로"), ["redis", "ttl", "30", "로", "을", "초로"]);
    assert_eq!(tokens("É 한a글"), ["a", "한", "글"]);
}

#[test]
fn reciprocal_rank_fusion_sums_the_lists_and_breaks_ties_by_id() {
    let l = |ids: &[&str]| ids.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    // a: 1/61 + 1/62; b: 1/61 + 1/62 -> tie by id; c: 1/63 twice; d: 1/63
    assert_eq!(rrf(&[&l(&["b", "a", "c"]), &l(&["a", "b", "c"]), &l(&["x", "y", "d"])]), ["a", "b", "c", "x", "y", "d"]);
    assert_eq!(rrf(&[&l(&["b", "a"]), &[], &[]]), ["b", "a"]);
}

// ---------- fixture ----------

struct Dir(PathBuf);
impl Dir {
    fn new() -> Dir {
        let p = std::env::temp_dir().join(format!("ks-passages-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(p.join("cards")).unwrap();
        fs::write(p.join("terms.json"), VOCAB).unwrap();
        Dir(p)
    }
    fn vectors(&self) -> PathBuf {
        self.0.join(".cache/v.vec")
    }
    fn long(&self, c: &Card, body: &str) -> PathBuf {
        let p = self.0.join("long").join(&c.id[..2]).join(format!("{}.md", c.id));
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, format!("---\nschema: long-v1\nid: {}\nsource_sha256: {}\n---\n\n{body}\n", c.id, c.sha256.as_deref().unwrap_or(""))).unwrap();
        p
    }
    fn set(&self, cards: &[Card]) -> PassageSet {
        PassageSet::load(&self.0, cards, VectorCache::open(&self.vectors(), true).unwrap(), true).unwrap()
    }
}
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn card(key: &str, title: &str) -> Card {
    let mut c = Card::new(key);
    c.title = Some(title.into());
    c.topic = Some("t".into());
    c.sha256 = Some("5".repeat(64));
    c
}

/// Three cards; the detail words are only in the long summaries.
fn cards() -> Vec<Card> {
    vec![card("a", "Redis session notes"), card("b", "Queue notes"), card("c", "Grading notes")]
}
fn long_files(d: &Dir, cs: &[Card]) {
    d.long(&cs[0], &format!("{} 그리고 zebra 설정은 SET NX EX 30 이다.", "머리말 문장이다. ".repeat(140)));
    d.long(&cs[1], "큐의 길이를 zebra 두 번 zebra 로 제한한다.");
    d.long(&cs[2], "채점 기준을 적는다.");
}

/// A 1,024-dimension unit vector along `axis`.
fn axis(i: usize) -> Vec<f32> {
    let mut v = vec![0f32; DIM];
    v[i] = 1.0;
    v
}

/// Every text along the axis of the first of `keys` it contains (else the last axis); counts the texts it embedded.
struct Fake {
    keys: Vec<&'static str>,
    texts: Mutex<Vec<String>>,
    fail: Option<&'static str>,
    delay: Duration,
}
fn fake(keys: &[&'static str]) -> Fake {
    Fake { keys: keys.to_vec(), texts: Mutex::new(vec![]), fail: None, delay: Duration::ZERO }
}
impl Embedder for Fake {
    fn embed(&self, texts: &[String], _: Duration) -> Result<Vec<Vec<f32>>, String> {
        std::thread::sleep(self.delay);
        if let Some(bad) = self.fail.filter(|b| texts.iter().any(|t| t.contains(b))) {
            return Err(format!("refused {bad}"));
        }
        self.texts.lock().unwrap().extend(texts.iter().cloned());
        Ok(texts.iter().map(|t| axis(self.keys.iter().position(|k| t.contains(k)).unwrap_or(DIM - 1))).collect())
    }
}

/// The 64 bytes every vector file starts with.
fn header(model: &str) -> Vec<u8> {
    let mut h = b"KSVEC1\n\0".to_vec();
    h.extend(model.as_bytes());
    h.resize(64, 0);
    h
}

// ---------- the passage set and the vector cache ----------

#[test]
fn only_served_cards_and_summaries_of_their_article_version_give_passages() {
    let d = Dir::new();
    let mut cs = cards();
    long_files(&d, &cs);
    assert_eq!(d.set(&cs).len(), 4, "two passages of a, one each of b and c");
    cs[1].skip_reason = Some("paywalled".into());
    cs[2].sha256 = Some("6".repeat(64)); // the card was made from another version of the article
    d.long(&card("z", "not in the pool"), "zebra");
    assert_eq!(d.set(&cs).len(), 2, "a only");
}

#[test]
fn vectors_are_reused_and_only_missing_passages_are_embedded() {
    let d = Dir::new();
    let cs = cards();
    long_files(&d, &cs);
    let e = fake(&[]);
    let mut set = d.set(&cs);
    assert_eq!((set.len(), set.with_vector()), (4, 0));
    assert_eq!(set.embed_missing(&e, &mut |_, _| {}), (4, None));
    assert_eq!(set.with_vector(), 4);
    drop(set);
    assert_eq!(fs::metadata(d.vectors()).unwrap().len(), 64 + 4 * 2080);
    assert_eq!(fs::read(d.vectors()).unwrap()[..64], header("bge-m3"));

    let e = fake(&[]);
    let mut set = d.set(&cs);
    assert_eq!((set.with_vector(), set.embed_missing(&e, &mut |_, _| {})), (4, (0, None)));
    assert!(e.texts.lock().unwrap().is_empty(), "nothing is embedded twice");
    drop(set);

    d.long(&cs[2], "채점 기준을 새로 적는다.");
    let mut set = d.set(&cs);
    assert_eq!(set.with_vector(), 3);
    assert_eq!(set.embed_missing(&e, &mut |_, _| {}), (1, None));
    assert_eq!(*e.texts.lock().unwrap(), ["Grading notes\n채점 기준을 새로 적는다."]);
}

#[test]
fn a_damaged_tail_and_a_vector_that_is_not_finite_are_ignored_and_replaced() {
    let d = Dir::new();
    let cs = cards();
    long_files(&d, &cs);
    d.set(&cs).embed_missing(&fake(&[]), &mut |_, _| {});
    let whole = fs::read(d.vectors()).unwrap();
    // cut in the last record: three passages keep their vector, and what is appended next starts at a record boundary
    fs::write(d.vectors(), &whole[..whole.len() - 7]).unwrap();
    let c = VectorCache::open(&d.vectors(), false).unwrap();
    assert_eq!(c.len(), 3);
    drop(c);
    assert_eq!(fs::metadata(d.vectors()).unwrap().len() as usize, whole.len() - 7, "reading does not change the file");
    let mut set = d.set(&cs);
    assert_eq!((set.with_vector(), set.embed_missing(&fake(&[]), &mut |_, _| {})), (3, (1, None)));
    drop(set);
    assert_eq!(fs::read(d.vectors()).unwrap(), whole);
    // a NaN in the first record
    let mut bad = whole.clone();
    bad[64 + 32..64 + 34].copy_from_slice(&0x7e00u16.to_le_bytes());
    fs::write(d.vectors(), &bad).unwrap();
    let mut set = d.set(&cs);
    assert_eq!((set.with_vector(), set.embed_missing(&fake(&[]), &mut |_, _| {})), (3, (1, None)));
    drop(set);
    assert_eq!(d.set(&cs).with_vector(), 4, "the later record of a passage counts");
}

#[test]
fn a_vector_without_length_is_no_vector() {
    let d = Dir::new();
    let cs = cards();
    long_files(&d, &cs);
    d.set(&cs).embed_missing(&fake(&[]), &mut |_, _| {});
    // the first record all zeros, the second one tiny (the smallest FLOAT16 above zero)
    let mut b = fs::read(d.vectors()).unwrap();
    b[64 + 32..64 + 2080].fill(0);
    b[64 + 2080 + 32..64 + 2 * 2080].fill(0);
    b[64 + 2080 + 32] = 1;
    fs::write(d.vectors(), &b).unwrap();
    let mut set = d.set(&cs);
    assert_eq!(set.with_vector(), 2);
    struct Zero;
    impl Embedder for Zero {
        fn embed(&self, texts: &[String], _: Duration) -> Result<Vec<Vec<f32>>, String> {
            Ok(vec![vec![0.0; DIM]; texts.len()])
        }
    }
    let (n, e) = set.embed_missing(&Zero, &mut |_, _| {});
    assert!(n == 0 && e.is_some(), "a zero vector is a failed embedding");
    assert_eq!(set.with_vector(), 2);
}

#[test]
fn a_file_that_is_not_a_vector_file_of_this_model_is_refused_untouched() {
    let d = Dir::new();
    fs::create_dir_all(d.vectors().parent().unwrap()).unwrap();
    let mut other = header("other-model");
    other.extend([7u8; 2080 + 9]);
    let headerless = vec![7u8; 2080 * 2 + 9];
    for (bytes, says) in [(b"my notes\n".to_vec(), vec!["not a vector file"]), (headerless, vec!["not a vector file"]), (other, vec!["other-model", "bge-m3"])] {
        fs::write(d.vectors(), &bytes).unwrap();
        for append in [true, false] {
            let e = VectorCache::open(&d.vectors(), append).err().expect("refused").to_string();
            assert!(says.iter().all(|s| e.contains(s)), "{e}");
            assert_eq!(fs::read(d.vectors()).unwrap(), bytes, "the file was changed");
        }
    }
    fs::write(d.vectors(), b"").unwrap();
    assert!(VectorCache::open(&d.vectors(), false).unwrap().is_empty());
    assert!(VectorCache::open(&d.vectors(), true).unwrap().is_empty());
    assert_eq!(fs::read(d.vectors()).unwrap(), header("bge-m3"), "an empty file becomes one");
}

#[test]
fn two_writers_of_one_vector_file_are_refused_and_a_reader_is_not() {
    let d = Dir::new();
    let _held = VectorCache::open(&d.vectors(), true).unwrap();
    let e = VectorCache::open(&d.vectors(), true).err().expect("a second writer").to_string();
    assert!(e.contains("another"), "{e}");
    assert_eq!(VectorCache::open(&d.vectors(), false).unwrap().len(), 0);
}

#[test]
fn a_batch_the_server_refuses_does_not_stop_the_others() {
    let d = Dir::new();
    let cs: Vec<Card> = (0..40).map(|i| card(&format!("k{i}"), &format!("Card {i:02}"))).collect();
    for (i, c) in cs.iter().enumerate() {
        d.long(c, &"x".repeat(100 + i)); // batches go by length: 0-15, 16-31, 32-39
    }
    let e = Fake { fail: Some("Card 20\n"), ..fake(&[]) };
    let mut set = d.set(&cs);
    let (n, err) = set.embed_missing(&e, &mut |_, _| {});
    assert_eq!((n, set.with_vector()), (24, 24));
    assert!(err.unwrap().contains("refused"));
}

// ---------- the merged search, on Redis ----------

struct Env {
    d: Dir,
    url: String,
    prefix: String,
    cards: Vec<Card>,
}
impl Env {
    fn new() -> Option<Env> {
        let url = ks_core::testkit::test_redis_url()?;
        let d = Dir::new();
        let prefix = format!("kstest-psg-{}-{}:", std::process::id(), N.fetch_add(1, Ordering::SeqCst));
        Some(Env { d, url, prefix, cards: cards() })
    }
    fn index(&self) -> Index {
        Index::connect(&self.url, &self.prefix).unwrap()
    }
    fn raw(&self) -> redis::Connection {
        redis::Client::open(self.url.as_str()).unwrap().get_connection().unwrap()
    }
    fn fp(&self) -> Fingerprints {
        Fingerprints::of_files(&self.d.0.join("terms.json"), &self.d.0).unwrap()
    }
    /// What `ks index rebuild` does; `embed` stands in for the server at `KS_EMBED_URL`.
    fn rebuild(&self, embed: Option<&dyn Embedder>) {
        let mut set = self.d.set(&self.cards);
        if let Some(e) = embed {
            set.embed_missing(e, &mut |_, _| {});
        }
        self.index().rebuild_with_passages(&self.cards, &vocab(), None, &self.fp(), &set).unwrap();
    }
    fn search(&self, q: &Query, limit: usize, ps: &PassageSearch) -> Ranking {
        let mut i = self.index();
        let checked = i.check_fresh(&self.fp(), HINT).unwrap();
        i.search_passages(&checked, &vocab(), std::slice::from_ref(q), limit, ps).unwrap().remove(0)
    }
    fn words(&self) -> PassageSearch {
        PassageSearch::new(&self.d.0, None)
    }
    fn with(&self, e: Fake) -> PassageSearch {
        PassageSearch::new(&self.d.0, Some(Arc::new(e)))
    }
    fn keys(&self) -> Vec<String> {
        redis::cmd("KEYS").arg(format!("{}*", self.prefix)).query(&mut self.raw()).unwrap()
    }
    fn indexes(&self) -> usize {
        redis::cmd("FT._LIST").query::<Vec<String>>(&mut self.raw()).unwrap().iter().filter(|n| n.starts_with(&self.prefix)).count()
    }
}
impl Drop for Env {
    fn drop(&mut self) {
        if let Ok(mut i) = Index::connect(&self.url, &self.prefix) {
            let _ = i.purge();
        }
    }
}

fn vocab() -> Vocab {
    Vocab::from_json(VOCAB, "t").unwrap()
}
fn q(query: &str, terms: &[&str]) -> Query {
    Query { qid: "q".into(), query: query.into(), terms: (!terms.is_empty()).then(|| terms.iter().map(|s| s.to_string()).collect()) }
}
fn ids(r: &Ranking) -> Vec<&str> {
    r.found.iter().map(|f| f.card.id.as_str()).collect()
}
fn by(f: &Found) -> Option<&'static str> {
    f.passage.as_ref().map(|p| p.by)
}

#[test]
fn words_of_a_long_summary_find_its_card_and_return_the_passage() {
    let Some(env) = Env::new() else { return };
    long_files(&env.d, &env.cards);
    env.rebuild(None);
    let r = env.search(&q("zebra", &[]), 40, &env.words());
    // b spells it twice in a short passage; a has it in its second passage only
    assert_eq!(ids(&r), [env.cards[1].id.as_str(), env.cards[0].id.as_str()]);
    assert_eq!(r.found.iter().map(|f| f.rank).collect::<Vec<_>>(), [1, 2]);
    assert!(r.found.iter().all(|f| f.matched_terms.is_empty() && f.text_hits.is_empty() && by(f) == Some("words")));
    assert_eq!(r.found[0].passage.as_ref().unwrap().text, "큐의 길이를 zebra 두 번 zebra 로 제한한다.");
    let a = &r.found[1].passage.as_ref().unwrap().text;
    assert!(a.contains("SET NX EX 30") && !a.contains("Redis session notes"), "the part with the word, without the title: {a}");
    assert!(a.chars().count() <= 400);
    assert_eq!(r.l1_cards, 3);
    assert_eq!(r.unknown_terms, ["zebra"]);

    // the terms are searched too, and a long passage is cut to 400 characters
    let r = env.search(&q("x", &["머리말"]), 40, &env.words());
    assert_eq!(ids(&r), [env.cards[0].id.as_str()]);
    assert_eq!(r.found[0].passage.as_ref().unwrap().text.chars().count(), 400);
    // a card both rankings found keeps the evidence of the card ranking; the limit applies after the merge
    let r = env.search(&q("redis zebra", &[]), 1, &env.words());
    assert_eq!((ids(&r), r.found[0].text_hits.clone(), by(&r.found[0])), (vec![env.cards[0].id.as_str()], vec!["redis".to_string()], Some("words")));
}

#[test]
fn meaning_finds_what_no_word_does_and_every_failure_falls_back_to_words() {
    let Some(env) = Env::new() else { return };
    long_files(&env.d, &env.cards);
    let keys = ["채점", "SET NX", "큐의"];
    env.rebuild(Some(&fake(&keys)));
    // no word in common with any passage; the query vector is the one of c's passage ("채점" -> axis 0)
    let e = Fake { keys: vec!["how to grade"], ..fake(&[]) };
    let ps = env.with(e);
    let r = env.search(&q("how to grade", &[]), 40, &ps);
    assert_eq!((ids(&r)[0], by(&r.found[0])), (env.cards[2].id.as_str(), Some("meaning")));
    assert_eq!(ps.embedded(), 1);
    // found both ways
    let r = env.search(&q("채점", &[]), 40, &env.with(fake(&keys)));
    assert_eq!((ids(&r)[0], by(&r.found[0])), (env.cards[2].id.as_str(), Some("both")));

    let words = env.search(&q("zebra", &[]), 40, &env.words());
    let same = |ps: PassageSearch, what: &str| {
        let r = env.search(&q("zebra", &[]), 40, &ps);
        assert_eq!((ids(&r), by(&r.found[0]), ps.embedded()), (ids(&words), Some("words"), 0), "{what}");
    };
    same(env.with(Fake { fail: Some("zebra"), ..fake(&keys) }), "the server answers with an error");
    // a model that wakes up slowly still answers in time
    let r = env.search(&q("how to grade", &[]), 40, &env.with(Fake { keys: vec!["how to grade"], delay: Duration::from_millis(1500), ..fake(&[]) }));
    assert_eq!((ids(&r)[0], by(&r.found[0])), (env.cards[2].id.as_str(), Some("meaning")), "an answer after 1.5 s is used");
    let t = std::time::Instant::now();
    same(env.with(Fake { delay: Duration::from_millis(6000), ..fake(&keys) }), "no answer in 3 s");
    assert!((2900..5000).contains(&t.elapsed().as_millis()), "{:?}", t.elapsed());
}

#[test]
fn meaning_search_needs_a_vector_on_at_least_80_percent_of_the_passages() {
    let Some(mut env) = Env::new() else { return };
    env.cards = (0..5).map(|i| card(&format!("k{i}"), &format!("Card {i}"))).collect();
    for c in &env.cards {
        env.d.long(c, "본문");
    }
    // the cache holds the vectors of the first `n` passages
    let cache = |n: usize| {
        fs::create_dir_all(env.d.vectors().parent().unwrap()).unwrap();
        let mut f = fs::File::create(env.d.vectors()).unwrap();
        f.write_all(&header("bge-m3")).unwrap();
        for c in &env.cards[..n] {
            f.write_all(&passage_hash(&passage_text(c, "본문"))).unwrap();
            f.write_all(&to_f16_bytes(&axis(0))).unwrap();
        }
    };
    cache(3);
    env.rebuild(None);
    let e = Arc::new(fake(&[]));
    let ps = PassageSearch::new(&env.d.0, Some(e.clone()));
    assert!(env.search(&q("nothing", &[]), 40, &ps).found.is_empty());
    assert!(e.texts.lock().unwrap().is_empty(), "the server is not even asked");
    cache(4);
    env.rebuild(None);
    assert_eq!(env.search(&q("nothing", &[]), 40, &env.with(fake(&["nothing"]))).found.len(), 4, "the passage without a vector is found by words only");
}

#[test]
fn a_result_says_whether_the_question_was_searched_by_meaning_and_why_not() {
    let Some(mut env) = Env::new() else { return };
    long_files(&env.d, &env.cards);
    let said = |env: &Env, query: &str, ps: &PassageSearch| {
        let m = env.search(&q(query, &["zebra"]), 40, ps).meaning_search.expect("a passage search always says it");
        assert_eq!(m.used, m.reason.is_none(), "{m:?}");
        m.reason.unwrap_or("used")
    };
    env.rebuild(Some(&fake(&[])));
    assert_eq!(said(&env, "zebra", &env.with(fake(&[]))), "used");
    assert_eq!(said(&env, "zebra", &env.words()), "no-server");
    assert_eq!(said(&env, " ", &env.with(fake(&[]))), "no-question", "terms alone: there is no question to embed");
    // a server that fails, and the breaker that then leaves it alone for 5 s
    let failing = env.with(Fake { fail: Some("zebra"), ..fake(&[]) });
    assert_eq!(said(&env, "zebra", &failing), "embed-error");
    assert_eq!(said(&env, "zebra", &failing), "breaker-open");
    assert_eq!(said(&env, "zebra", &env.with(Fake { delay: Duration::from_millis(4000), ..fake(&[]) })), "embed-timeout");
    // the card ranking alone (what a reader gets) says nothing about it
    let mut i = env.index();
    let checked = i.check_fresh(&env.fp(), HINT).unwrap();
    let r = i.search_checked(&checked, &vocab(), &[q("zebra", &[])], 40).unwrap().remove(0);
    assert!(r.meaning_search.is_none() && !serde_json::to_string(&r.into_result()).unwrap().contains("meaning"));
    // too few vectors, then no long summary at all
    for n in 0..4 {
        env.cards.push(card(&format!("e{n}"), "More"));
        env.d.long(&env.cards[3 + n], &format!("본문 {n}"));
    }
    env.rebuild(None);
    assert_eq!(said(&env, "zebra", &env.with(fake(&[]))), "few-vectors");
    fs::remove_dir_all(env.d.0.join("long")).unwrap();
    env.rebuild(None);
    assert_eq!(said(&env, "zebra", &env.with(fake(&[]))), "no-passages");
}

#[test]
fn a_changed_long_summary_makes_the_index_stale() {
    let Some(env) = Env::new() else { return };
    long_files(&env.d, &env.cards);
    env.rebuild(None);
    let stale = |what: &str| {
        let e = env.index().check_fresh(&env.fp(), HINT).expect_err(what).to_string();
        assert!(e.contains("long summaries") && !e.contains("card files") && e.contains(HINT), "{what}: {e}");
    };
    assert!(env.index().check_fresh(&env.fp(), HINT).is_ok());
    let p = env.d.long(&env.cards[2], "채점 기준을 고쳐 적는다.");
    stale("changed");
    env.rebuild(None);
    assert!(env.index().check_fresh(&env.fp(), HINT).is_ok());
    fs::remove_file(p).unwrap();
    stale("removed");
}

#[test]
fn a_pool_without_long_summaries_is_indexed_and_searched_as_before() {
    let Some(env) = Env::new() else { return };
    let mut i = env.index();
    i.rebuild_with(&env.cards, &vocab(), None, &env.fp()).unwrap();
    assert_eq!(env.indexes(), 1);
    assert_eq!(env.keys().len(), 3 + 2, "the documents, meta and builds: {:?}", env.keys());
    assert!(!i.meta().unwrap().keys().any(|k| k.starts_with("passage")));
    let checked = i.check_fresh(&env.fp(), HINT).unwrap();
    let qs = [q("redis notes", &[]), q("x", &["redis", "queue"]), q("zebra", &[])];
    let json = |r: Vec<Ranking>| r.into_iter().map(|r| serde_json::to_string(&r.into_result()).unwrap()).collect::<Vec<_>>();
    let e = Arc::new(fake(&[]));
    let ps = PassageSearch::new(&env.d.0, Some(e.clone()));
    // the same cards in the same order; the only addition says why meaning search was off
    let off = r#","meaning_search":{"used":false,"reason":"no-passages"}}"#;
    let got: Vec<String> = json(i.search_passages(&checked, &vocab(), &qs, 40, &ps).unwrap()).iter().map(|s| s.replace(off, "}")).collect();
    assert_eq!(got, json(i.search_checked(&checked, &vocab(), &qs, 40).unwrap()));
    assert!(got.iter().all(|s| !s.contains("passage")), "{got:?}");
    assert!(e.texts.lock().unwrap().is_empty());
}

#[test]
fn a_limit_above_40_still_returns_every_card_the_card_ranking_found() {
    let Some(mut env) = Env::new() else { return };
    env.cards = (0..60).map(|i| card(&format!("k{i}"), &format!("Redis card {i}"))).collect();
    env.d.long(&env.cards[59], "redis zebra");
    env.rebuild(None);
    let r = env.search(&q("redis", &[]), 100, &env.words());
    assert_eq!(r.found.len(), 60);
    assert_eq!(r.found.iter().map(|f| f.rank).collect::<Vec<_>>(), (1..=60).collect::<Vec<_>>());
    assert_eq!(env.search(&q("redis", &[]), 40, &env.words()).found.len(), 40);
}

#[test]
fn a_rebuild_replaces_the_passages_and_keeps_only_the_vectors_in_use() {
    let Some(env) = Env::new() else { return };
    long_files(&env.d, &env.cards);
    env.rebuild(Some(&fake(&[])));
    assert_eq!(env.indexes(), 2, "the card index and the vector index");
    let vectors = || env.keys().into_iter().filter(|k| k.contains(":vec:")).collect::<std::collections::BTreeSet<_>>();
    // 3 card documents, the passage table and the word table, 4 vectors, meta and builds
    assert_eq!((env.keys().len(), vectors().len()), (3 + 2 + 4 + 2, 4), "{:?}", env.keys());
    let first = vectors();
    env.rebuild(None); // nothing changed: every vector is already there
    assert_eq!((env.keys().len(), vectors()), (11, first.clone()));
    // no text of a passage is stored in Redis
    let docs = env.index().meta().unwrap()["doc_prefix"].clone();
    let table: Vec<u8> = redis::cmd("GET").arg(format!("{docs}passages")).query(&mut env.raw()).unwrap();
    assert_eq!(table.len(), 4 * 32);
    assert_eq!(env.index().meta().unwrap()["passage_model"], "bge-m3");

    // one summary changes: its vector goes, the new one comes, the other three were never written again
    let kept: Vec<String> = vectors().into_iter().collect();
    for k in &kept {
        redis::cmd("HSET").arg(k).arg("mark").arg("1").query::<()>(&mut env.raw()).unwrap();
    }
    env.d.long(&env.cards[2], "채점 기준을 새로 적는다.");
    env.rebuild(Some(&fake(&[])));
    assert_eq!((env.indexes(), env.keys().len(), vectors().len()), (2, 11, 4), "one build only: {:?}", env.keys());
    assert_eq!(first.intersection(&vectors()).count(), 3);
    let marked = vectors().iter().filter(|k| redis::cmd("HEXISTS").arg(k).arg("mark").query::<bool>(&mut env.raw()).unwrap()).count();
    assert_eq!(marked, 3, "a vector in use is not written twice");
    assert_eq!(env.search(&q("x", &[]), 40, &env.with(fake(&[]))).found.len(), 3, "every card has a vector to be found by");

    // the long summaries go away: so do the passages, the vectors and their index
    fs::remove_dir_all(env.d.0.join("long")).unwrap();
    env.index().rebuild_with(&env.cards, &vocab(), None, &env.fp()).unwrap();
    assert_eq!((env.indexes(), env.keys().len()), (1, 5), "{:?}", env.keys());
    long_files(&env.d, &env.cards);
    env.rebuild(None);
    env.index().purge().unwrap();
    assert_eq!((env.indexes(), env.keys().len()), (0, 0));
}

#[test]
fn a_changed_vector_of_the_same_text_replaces_the_one_in_redis() {
    let Some(env) = Env::new() else { return };
    long_files(&env.d, &env.cards);
    env.rebuild(Some(&fake(&["채점", "큐의"])));
    let vectors = || env.keys().into_iter().filter(|k| k.contains(":vec:")).collect::<std::collections::BTreeSet<_>>();
    let before = vectors();
    let first = || {
        let r = env.search(&q("nothing", &[]), 40, &env.with(fake(&["nothing"]))); // the query vector is axis 0
        r.found[0].card.id.clone()
    };
    assert_eq!(first(), env.cards[2].id);
    // the same texts, embedded again by something else: axis 0 is now the queue card
    fs::remove_file(env.d.vectors()).unwrap();
    env.rebuild(Some(&fake(&["큐의", "채점"])));
    assert_eq!(first(), env.cards[1].id);
    assert_eq!((vectors().len(), vectors().intersection(&before).count()), (4, 2), "two vectors changed, two did not");
}

#[test]
fn a_failed_rebuild_leaves_the_serving_passages_and_none_of_its_own() {
    let Some(env) = Env::new() else { return };
    long_files(&env.d, &env.cards);
    env.rebuild(Some(&fake(&[])));
    let checked = env.index().check_fresh(&env.fp(), HINT).unwrap();
    let state = || {
        let r = env.index().search_passages(&checked, &vocab(), &[q("zebra", &[])], 40, &env.with(fake(&[]))).unwrap().remove(0);
        let mut keys = env.keys();
        keys.sort();
        (keys, r.found.iter().map(|f| (f.card.id.clone(), by(f))).collect::<Vec<_>>())
    };
    let before = state();
    env.d.long(&env.cards[2], "새 글이다.");
    let mut set = env.d.set(&env.cards);
    assert_eq!(set.embed_missing(&fake(&[]), &mut |_, _| {}), (1, None));
    // this user may write everything, but not switch the meta (RENAME), the last step
    let name = format!("{}user", env.prefix.trim_end_matches(':'));
    let acl = |args: &[&str]| redis::cmd("ACL").arg(args).query::<redis::Value>(&mut env.raw()).unwrap();
    acl(&["SETUSER", &name, "reset", "on", ">pw", &format!("~{}*", env.prefix), "+@all", "-@admin", "-rename"]);
    let mut u = url::Url::parse(&env.url).unwrap();
    u.set_username(&name).unwrap();
    u.set_password(Some("pw")).unwrap();
    let failed = Index::connect(u.as_str(), &env.prefix).unwrap().rebuild_with_passages(&env.cards, &vocab(), None, &env.fp(), &set);
    acl(&["DELUSER", &name]);
    let e = failed.unwrap_err().to_string().to_lowercase();
    assert!(e.contains("rename") || e.contains("permission"), "{e}");
    assert_eq!(state(), before);
}

#[test]
fn the_api_of_the_fingerprints_reads_the_data_directory() {
    let d = Dir::new();
    let of = |d: &Path| Fingerprints::of_files(&d.join("terms.json"), d).unwrap();
    let none = of(&d.0);
    fs::create_dir_all(d.0.join("long")).unwrap();
    assert_eq!(of(&d.0), none, "an empty long/ is no long/");
    d.long(&cards()[0], "본문");
    let some = of(&d.0);
    assert_ne!(some.long_fp, none.long_fp);
    assert_eq!((some.vocab_fp, some.cards_fp), (none.vocab_fp, none.cards_fp));
}

// ---------- keeping the index warm ----------

/// Every command one client sends while `f` runs, as MONITOR prints them: (client address, command, arguments).
fn monitored(env: &Env, f: impl FnOnce()) -> Vec<(String, String, Vec<String>)> {
    let mut m = env.raw();
    m.send_packed_command(&redis::cmd("MONITOR").get_packed_command()).unwrap();
    m.recv_response().unwrap();
    f();
    let end = format!("{}end", env.prefix);
    redis::cmd("ECHO").arg(&end).query::<String>(&mut env.raw()).unwrap();
    let mut out = vec![];
    loop {
        let redis::Value::SimpleString(line) = m.recv_response().unwrap() else { panic!("not a MONITOR line") };
        if line.contains(&end) {
            return out;
        }
        // 1766.12 [0 127.0.0.1:5000] "GET" "key"
        let (at, args) = line.split_once("] ").unwrap();
        let mut args = args.trim_matches('"').split("\" \"").map(str::to_string);
        out.push((at.rsplit(' ').next().unwrap().to_string(), args.next().unwrap(), args.collect()));
    }
}

#[test]
fn a_warm_round_reads_every_part_a_search_uses_in_small_batches_and_writes_nothing() {
    let Some(mut env) = Env::new() else { return };
    env.cards.extend((0..117).map(|i| card(&format!("k{i}"), &format!("Card {i}"))));
    long_files(&env.d, &env.cards);
    env.cards[119].skip_reason = Some("paywalled".into());
    env.cards[5].summary = vec!["Quartz JUMPS".into()];
    env.cards[6].limits = "\n검색".into();
    env.rebuild(Some(&fake(&[])));
    let meta = env.index().meta().unwrap();
    let docs = meta["doc_prefix"].clone();
    let words: usize = redis::cmd("HLEN").arg(format!("{docs}words")).query(&mut env.raw()).unwrap();

    let mut idx = env.index();
    let mut got = None;
    let log = monitored(&env, || got = Some(idx.warm().unwrap()));
    let got = got.unwrap();
    assert_eq!(got, Warmed { cards: 119, pairs: got.pairs, words, passages: 4, vectors: 4 });
    let me = &log.iter().find(|(_, c, a)| c == "JSON.MGET" && a[0].starts_with(&docs)).expect("the card documents are read").0;
    let mine: Vec<_> = log.iter().filter(|(who, _, _)| who == me).collect();
    let of = |cmd: &str| mine.iter().filter(|(_, c, _)| c == cmd).map(|(_, _, a)| a.clone()).collect::<Vec<_>>();

    // every card a search can return, by the command and the path a search uses, a few at a time
    let reads = of("JSON.MGET");
    assert!(reads.iter().all(|a| a.len() <= 50 + 1 && a.last().unwrap() == "$.card"), "{reads:?}");
    let mut read: Vec<String> = reads.iter().flat_map(|a| a[..a.len() - 1].to_vec()).collect();
    read.sort();
    let mut want: Vec<String> = env.cards[..119].iter().map(|c| format!("{docs}{}", c.id)).collect();
    want.sort();
    assert_eq!(read, want);
    // the word index: the clause a search sends, for every two neighbouring letters of a word of the cards, one a command
    let clauses: Vec<String> = of("FT.SEARCH").iter().filter(|a| a[0] == meta["index"] && a[1].starts_with("@title|")).map(|a| a[1].clone()).collect();
    assert_eq!(clauses.len(), got.pairs);
    for pair in ["re", "ed", "di", "is", "ca", "rd", "11", "qu", "tz", "ju", "ps", "\\xea\\xb2\\x80\\xec\\x83\\x89"] {
        assert_eq!(clauses.iter().filter(|c| **c == format!("@title|summary|problems|limits|elements:(*{pair}*)")).count(), 1, "{pair}: {clauses:?}");
    }
    assert!(of("FT.SEARCH").iter().all(|a| !a[1].starts_with("@title|") || a[2..6] == ["NOCONTENT", "LIMIT", "0", "0"]), "counted, not fetched");
    // the many pair queries come last, so one that fails costs the round nothing else
    let at = |what: &str| mine.iter().enumerate().filter(|(_, (_, c, a))| c == what || a.get(1).is_some_and(|q| q.starts_with(what))).map(|(i, _)| i).collect::<Vec<_>>();
    let first_pair = at("@title|")[0];
    assert!(["JSON.MGET", "*=>[KNN", "GET", "HSCAN"].iter().all(|c| *at(c).last().unwrap() < first_pair), "{mine:?}");
    // the vectors, the table and the words
    assert_eq!(of("FT.SEARCH").iter().filter(|a| a[0] == format!("{}idx:vec", env.prefix) && a[1].starts_with("*=>[KNN")).count(), 1);
    assert_eq!(of("GET"), [[format!("{docs}passages")]]);
    assert!(!of("HSCAN").is_empty() && of("HSCAN").iter().all(|a| a[0] == format!("{docs}words")));
    let other: Vec<_> = mine.iter().filter(|(_, c, _)| !["HGETALL", "FT.SEARCH", "JSON.MGET", "GET", "HSCAN"].contains(&c.as_str())).collect();
    assert!(other.is_empty(), "only reads: {other:?}");
}

#[test]
fn a_warm_round_needs_an_index_but_no_passages() {
    let Some(env) = Env::new() else { return };
    assert!(env.index().warm().unwrap_err().to_string().contains("does not exist"));
    env.index().rebuild_with(&env.cards, &vocab(), None, &env.fp()).unwrap();
    let w = env.index().warm().unwrap();
    assert_eq!(w, Warmed { cards: 3, pairs: w.pairs, words: 0, passages: 0, vectors: 0 });
}
