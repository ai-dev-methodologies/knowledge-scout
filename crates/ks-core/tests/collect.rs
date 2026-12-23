use ks_core::card::Card;
use ks_core::collect::*;
use ks_core::vocab::Vocab;
use serde_json::{json, Value};

fn base(id: &str) -> Card {
    let mut c = Card::new(&format!("k-{id}"));
    c.title = Some(format!("T {id}"));
    c.source_path = Some(format!("p/{id}.md"));
    c.tech_keywords = vec!["kafka".into(), "flink".into(), "spark".into()];
    c.problems = vec!["가나다".into(), "라마바".into()];
    c.summary = vec!["첫째 줄 요약입니다 열 자 이상.".into(), "둘째 줄 요약입니다 열 자 이상.".into(), "셋째 줄 요약입니다 열 자 이상.".into()];
    c.limits = "한계 설명 한 줄입니다 열 자 이상.".into();
    c
}
fn kw(mut c: Card, t: &[&str]) -> Card {
    c.tech_keywords = t.iter().map(|s| s.to_string()).collect();
    c
}
fn title(mut c: Card, t: &str) -> Card {
    c.title = Some(t.into());
    c
}

fn cards() -> Vec<Card> {
    let mut d = title(base("d"), "Expiry notes");
    d.reusable_elements =
        vec![ks_core::card::Element { term: "TTL".into(), kind: "method".into(), desc: "만료 시간을 갱신한다 열 자 이상".into(), anchor: "anchor text".into(), requires: None }];
    let mut e = title(base("e"), "Streaming notes");
    e.limits = "Needs a short TTL to be useful.".into();
    vec![
        kw(title(base("a"), "Session store notes"), &["redis", "ttl", "langchain"]),
        kw(title(base("b"), "Agent notes"), &["redis-stack", "agent-memory", "kafka"]),
        kw(title(base("c"), "Grading notes"), &["llm-judge", "ttl", "kafka"]),
        d,
        e,
        title(base("f"), "Redis Stack in practice"),
        kw(title(base("g"), "TTL tips"), &["llm-judge", "ttl", "langchain"]),
    ]
}
fn vocab() -> Vocab {
    Vocab::from_json(
        r#"{"version":1,"terms":[
      {"term":"redis","facet":"entity","aliases":["redis-stack"]},
      {"term":"ttl","facet":"technique","aliases":[]},
      {"term":"agent-memory","facet":"domain","aliases":[]},
      {"term":"llm-as-judge","facet":"technique","aliases":["llm-judge"]},
      {"term":"langchain","facet":"entity","aliases":["langchainjs"]},
      {"term":"kafka","facet":"entity","aliases":[]},{"term":"flink","facet":"entity","aliases":[]},{"term":"spark","facet":"entity","aliases":[]}]}"#,
        "t",
    )
    .unwrap()
}
fn queries() -> Vec<Query> {
    vec![
        Query { qid: "Q1".into(), query: "how to expire redis sessions".into(), terms: Some(vec!["Redis Stack".into(), "ttl".into()]) },
        Query { qid: "Q2".into(), query: "a LangChainJS tips x".into(), terms: None },
    ]
}
fn run(limit: usize) -> Vec<QueryResult> {
    collect(&cards(), &vocab(), &queries(), limit)
}
fn keys(q: &QueryResult) -> Vec<&str> {
    q.candidates.iter().map(|c| c.card_key.as_str()).collect()
}

#[test]
fn output_shape_and_scope_count() {
    let res = run(40);
    assert_eq!(res.iter().map(|r| r.qid.as_str()).collect::<Vec<_>>(), ["Q1", "Q2"]);
    assert_eq!(res[0].scope.l1_cards, 7);
    // Field order is part of the output contract (same as the node collector).
    let s = serde_json::to_string(&res[0]).unwrap();
    assert!(
        s.starts_with(r#"{"qid":"Q1","scope":{"l1_cards":7},"candidates":[{"card_key":"k-a","path":"p/a.md","title":"Session store notes","matched_terms":["redis","ttl"],"text_hits":[],"rank":1},"#),
        "{s}"
    );
}

#[test]
fn scope_counts_only_cards_without_skip_reason() {
    let mut cs = cards();
    cs[0].skip_reason = Some("not_technical".into());
    let res = collect(&cs, &vocab(), &queries(), 40);
    assert_eq!(res[0].scope.l1_cards, 6);
    assert!(!keys(&res[0]).contains(&"k-a"));
}

#[test]
fn q1_ranking_by_score_then_matched_then_hits_then_key() {
    // n = 7. idf: term redis (df 2) 1.163, term ttl (df 4) 0.575; text "redis stack" (df 1) 1.674, text "ttl" (df 2) 1.163.
    // A hit's tf saturates as tf * 2.2 / (tf + 1.2); a title occurrence adds 0.5 to tf.
    // Sums: f: "redis stack" in the title (tf 1.5) 2.046 | g: ttl term + "ttl" in the title 1.996 | a: both terms 1.738 |
    // b: redis term 1.163 | e: "ttl" in the limits 1.163 | c,d: ttl term 0.575.
    // Q1 gives terms, so each sum is multiplied by the share of its 2 concepts ("Redis Stack" is redis) the card matched:
    // a 1.738 (both) > f 1.023 > g 0.998 > b 0.582 = e 0.582 (tie -> more matched terms) > c,d 0.288 (tie -> key)
    let q = &run(40)[0];
    assert_eq!(keys(q), ["k-a", "k-f", "k-g", "k-b", "k-e", "k-c", "k-d"]);
    assert_eq!(q.candidates.iter().map(|c| c.rank).collect::<Vec<_>>(), [1, 2, 3, 4, 5, 6, 7]);
}

#[test]
fn alias_resolution_on_query_and_card_side() {
    let res = run(40);
    let by = |k: &str| res[0].candidates.iter().find(|c| c.card_key == k).unwrap().clone();
    assert_eq!(by("k-a").matched_terms, ["redis", "ttl"]);
    assert_eq!(by("k-b").matched_terms, ["redis"]);
    assert_eq!(by("k-c").matched_terms, ["ttl"]);
    assert!(by("k-c").text_hits.is_empty());
}

#[test]
fn reusable_element_terms_join_term_set() {
    let res = run(40);
    let d = res[0].candidates.iter().find(|c| c.card_key == "k-d").unwrap();
    assert_eq!(d.matched_terms, ["ttl"]);
}

#[test]
fn text_hits_are_case_insensitive_distinct_and_in_query_order() {
    let res = run(40);
    let by = |k: &str| res[0].candidates.iter().find(|c| c.card_key == k).unwrap().clone();
    assert_eq!(by("k-e").text_hits, ["ttl"]);
    assert_eq!(by("k-f").text_hits, ["redis stack"]);
    assert_eq!(by("k-g").text_hits, ["ttl"]);
    assert!(by("k-e").matched_terms.is_empty());
}

#[test]
fn element_desc_is_searched() {
    let mut cs = cards();
    cs[3].reusable_elements[0].desc = "갱신하는 방법 zebra-marker 포함".into();
    let q = vec![Query { qid: "Z".into(), query: "x".into(), terms: Some(vec!["zebra-marker".into()]) }];
    let res = collect(&cs, &vocab(), &q, 40);
    assert_eq!(keys(&res[0]), ["k-d"]);
}

#[test]
fn query_without_terms_is_tokenized_and_short_tokens_dropped() {
    let q = &run(40)[1];
    assert_eq!(keys(q), ["k-g", "k-a"]);
    assert_eq!(q.candidates[0].matched_terms, ["langchain"]);
    assert_eq!(q.candidates[0].text_hits, ["tips"]);
    assert!(q.candidates[1].text_hits.is_empty());
}

#[test]
fn tokenizer_splits_on_non_letter_non_digit_unicode_and_counts_utf16_length() {
    let mut cs = cards();
    cs[4].title = Some("Zeta 한글검색 notes".into());
    cs[5].title = Some("𝒜 astral letter".into()); // one letter but 2 UTF-16 units: JS keeps it as a token
    let q = vec![Query { qid: "T".into(), query: "한글검색, ok! 𝒜 😀".into(), terms: None }]; // the emoji is not a letter: a separator
    let res = collect(&cs, &vocab(), &q, 40);
    let mut got = keys(&res[0]);
    got.sort();
    assert_eq!(got, ["k-e", "k-f"]);
    assert_eq!(res[0].candidates.iter().find(|c| c.card_key == "k-e").unwrap().text_hits, ["한글검색"]);
}

#[test]
fn limit_truncates_after_ranking() {
    let q = &run(2)[0];
    assert_eq!(keys(q), ["k-a", "k-f"]);
    assert_eq!(q.scope.l1_cards, 7);
    assert_eq!(run(40)[0].candidates.len(), 7);
}

#[test]
fn empty_result_when_nothing_matches() {
    let q = vec![Query { qid: "Z".into(), query: "zzz".into(), terms: Some(vec!["nothing-here".into()]) }];
    let res = collect(&cards(), &vocab(), &q, 40);
    assert_eq!(res, vec![QueryResult { qid: "Z".into(), scope: ScopeCount { l1_cards: 7 }, candidates: vec![], unknown_terms: vec!["nothing-here".into()], meaning_search: None }]);
}

#[test]
fn deterministic() {
    assert_eq!(run(40), run(40));
}

#[test]
fn ties_use_utf16_code_unit_order_for_card_key() {
    // U+FF5E (BMP) sorts AFTER U+1F600 in UTF-16 order but BEFORE it in UTF-8 byte order.
    let mut x = base("x");
    x.card_key = "k-\u{ff5e}".into();
    x.title = Some("zzmark".into());
    let mut y = base("y");
    y.card_key = "k-\u{1f600}".into();
    y.title = Some("zzmark".into());
    let q = vec![Query { qid: "U".into(), query: "x".into(), terms: Some(vec!["zzmark".into()]) }];
    let res = collect(&[x, y], &vocab(), &q, 40);
    assert_eq!(keys(&res[0]), ["k-\u{1f600}", "k-\u{ff5e}"]);
}

#[test]
fn parse_queries_validates_like_the_node_collector() {
    let ok = parse_queries(&json!([{"qid": "A", "query": "q"}, {"qid": "B", "query": "q", "terms": ["x"]}])).unwrap();
    assert_eq!(ok[0].terms, None);
    assert_eq!(ok[1].terms, Some(vec!["x".to_string()]));
    let msg = |v: Value| parse_queries(&v).unwrap_err().to_string();
    assert!(msg(json!({"qid": "A"})).contains("array"));
    assert!(msg(json!([{"query": "no qid"}])).contains("qid"));
    assert!(msg(json!([{"qid": "", "query": "q"}])).contains("qid"));
    assert!(msg(json!([{"qid": "A", "query": 5}])).contains("query"));
    assert!(msg(json!([{"qid": "A", "query": "q", "terms": "x"}])).contains("terms"));
    assert!(msg(json!([{"qid": "A", "query": "q", "terms": [1]}])).contains("terms"));
}

#[test]
fn query_terms_are_trimmed_lowercased_and_deduped() {
    let q = vec![Query { qid: "D".into(), query: "x".into(), terms: Some(vec!["  TTL ".into(), "ttl".into(), " ".into()]) }];
    let res = collect(&cards(), &vocab(), &q, 40);
    let c = res[0].candidates.iter().find(|c| c.card_key == "k-g").unwrap();
    assert_eq!((c.matched_terms.clone(), c.text_hits.clone()), (vec!["ttl".to_string()], vec!["ttl".to_string()]));
}

#[test]
fn load_cards_reads_md_recursively_in_sorted_order_and_ignores_other_files() {
    let dir = std::env::temp_dir().join(format!("ks-load-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("t2")).unwrap();
    std::fs::create_dir_all(dir.join("t1")).unwrap();
    for c in cards().iter().take(3) {
        let sub = if c.card_key == "k-b" { "t2" } else { "t1" };
        std::fs::write(dir.join(sub).join(format!("{}.md", c.id)), c.render()).unwrap();
    }
    std::fs::write(dir.join("t1").join("notes.txt"), "ignored").unwrap();
    let loaded = load_cards(&dir).unwrap();
    assert_eq!(loaded.len(), 3);
    let mut want: Vec<String> = loaded.iter().map(|c| c.card_key.clone()).collect();
    want.sort();
    assert_eq!(want, ["k-a", "k-b", "k-c"]);
    std::fs::write(dir.join("t1").join("broken.md"), "not a card").unwrap();
    assert!(load_cards(&dir).unwrap_err().to_string().contains("broken.md"));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn card_walk_never_follows_symlinks() {
    let root = std::env::temp_dir().join(format!("ks-links-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (dir, outside) = (root.join("cards"), root.join("outside"));
    std::fs::create_dir_all(dir.join("t1")).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    let cs = cards();
    std::fs::write(dir.join("t1").join(format!("{}.md", cs[0].id)), cs[0].render()).unwrap();
    // a card file outside the card directory, reachable only through links
    std::fs::write(outside.join(format!("{}.md", cs[1].id)), cs[1].render()).unwrap();
    std::os::unix::fs::symlink(outside.join(format!("{}.md", cs[1].id)), dir.join("t1").join(format!("{}.md", cs[1].id))).unwrap();
    std::os::unix::fs::symlink(&outside, dir.join("linked-topic")).unwrap();
    // a loop: t1/loop -> cards
    std::os::unix::fs::symlink(&dir, dir.join("t1").join("loop")).unwrap();

    let paths = md_paths(&dir).unwrap();
    assert_eq!(paths, vec![dir.join("t1").join(format!("{}.md", cs[0].id))], "{paths:?}");
    let loaded = load_cards(&dir).unwrap();
    assert_eq!(loaded.iter().map(|c| c.card_key.as_str()).collect::<Vec<_>>(), ["k-a"]);
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn query_input_is_capped() {
    let terms = |n: usize, len: usize| json!((0..n).map(|i| format!("{i:0>len$}")).collect::<Vec<_>>());
    let ok = |v: Value| parse_queries(&json!([v])).is_ok();
    assert!(ok(json!({"qid": "A", "query": "q", "terms": terms(32, 64)})));
    assert!(!ok(json!({"qid": "A", "query": "q", "terms": terms(33, 2)})), "more than 32 terms");
    assert!(!ok(json!({"qid": "A", "query": "q", "terms": terms(1, 65)})), "a term longer than 64 characters");
    assert!(ok(json!({"qid": "A", "query": "가".repeat(512)})), "512 characters (not bytes)");
    assert!(!ok(json!({"qid": "A", "query": "a".repeat(513)})), "a query longer than 512 characters");
    assert!(check_query_limits(&Query { qid: "A".into(), query: "x".into(), terms: Some(vec!["t".repeat(65)]) }).is_err());
}

#[test]
fn unknown_terms_lists_the_query_terms_the_vocabulary_does_not_resolve() {
    let unknown = |terms: Option<&[&str]>, query: &str| {
        let q = vec![Query { qid: "U".into(), query: query.into(), terms: terms.map(|t| t.iter().map(|s| s.to_string()).collect()) }];
        collect(&cards(), &vocab(), &q, 40).remove(0).unknown_terms
    };
    // alias ("redis stack" -> redis-stack), plural fold ("ttls"), alias of another term and case/space trimming resolve; the rest stay
    assert_eq!(unknown(Some(&["Redis Stack", "ttls", " LangChainJS ", "Zzz Term", "nothing-here", "zzz term"]), "x"), ["zzz term", "nothing-here"]);
    // no terms: the words of the query text are the terms
    assert_eq!(unknown(None, "a LangChainJS tips x"), ["tips"]);
    assert!(unknown(Some(&["redis", "ttl"]), "x").is_empty());
    // the field is the last one of a result, so the earlier fields keep their order
    let q = vec![Query { qid: "U".into(), query: "x".into(), terms: Some(vec!["zzz".into()]) }];
    let s = serde_json::to_string(&collect(&cards(), &vocab(), &q, 40)[0]).unwrap();
    assert!(s.ends_with(r#""candidates":[],"unknown_terms":["zzz"]}"#), "{s}");
}

// ---------- known-item ranking: multi-word terms, Korean particles, title over term-only ----------

fn agent_vocab() -> Vocab {
    Vocab::from_json(
        r#"{"version":1,"terms":[
      {"term":"claude","facet":"entity","aliases":[]},
      {"term":"claude-code","facet":"entity","aliases":[]},
      {"term":"agent-memory","facet":"domain","aliases":[]},
      {"term":"model-context-protocol","facet":"technique","aliases":["mcp"]},
      {"term":"redis","facet":"entity","aliases":[]}]}"#,
        "t",
    )
    .unwrap()
}
fn plain(q: &str) -> Query {
    Query { qid: "K".into(), query: q.into(), terms: None }
}

#[test]
fn a_multi_word_phrase_in_the_query_resolves_to_the_longest_vocabulary_term() {
    let v = agent_vocab();
    // "claude code" is one term; the bare "claude" is not added for the words it consumed
    assert_eq!(query_terms(&plain("Shipping a Claude Code plugin in a weekend"), &v).canon, ["claude-code"]);
    // a three-word phrase, and a word that is a term on its own when no longer phrase covers it
    assert_eq!(query_terms(&plain("Model Context Protocol with Claude and Redis Agent Memory"), &v).canon, ["model-context-protocol", "claude", "redis", "agent-memory"]);
    // the text words are unchanged: every word still matches as text
    assert_eq!(query_terms(&plain("Claude Code agents"), &v).text_terms, ["claude", "code", "agents"]);
    // explicit terms are resolved whole, as before
    let t = query_terms(&Query { qid: "K".into(), query: "x".into(), terms: Some(vec!["claude".into(), "code".into()]) }, &v);
    assert_eq!(t.canon, ["claude"]);
}

#[test]
fn korean_particles_are_stripped_from_query_words() {
    let v = agent_vocab();
    let t = query_terms(&plain("Redis로 캐시들이 메모리를 비워 세션을 유지하는 방법"), &v);
    assert_eq!(t.canon, ["redis"]);
    assert_eq!(t.text_terms, ["redis", "캐시", "메모리", "비워", "세션", "유지하는", "방법"]);
    // a stem shorter than two characters keeps its last syllable ("평가" is a word, not 평 + 가), a 하/되 verb keeps its
    // ending ("유지하는" above); two particles at most
    assert_eq!(query_terms(&plain("평가 정의 에이전트에서는 Claude Code로"), &v).text_terms, ["평가", "정의", "에이전트", "claude", "code"]);
    assert_eq!(query_terms(&plain("Claude Code로"), &v).canon, ["claude-code"]);
    // explicit terms are taken as given
    let t = query_terms(&Query { qid: "K".into(), query: "x".into(), terms: Some(vec!["메모리를".into()]) }, &v);
    assert_eq!(t.text_terms, ["메모리를"]);
}

#[test]
fn a_card_whose_title_matches_the_query_outranks_cards_that_only_share_a_term() {
    let v = agent_vocab();
    // the known item does not carry the `claude` term the query resolves to; ten other cards do
    let mut cs: Vec<Card> = (0..10).map(|i| kw(title(base(&format!("t{i}")), &format!("Notes on Claude number {i}")), &["claude"])).collect();
    cs.push(kw(title(base("known"), "Why Claude Agents Lose the Shared Plan Between Sessions"), &["redis"]));
    let res = collect(&cs, &v, &[plain("Why Claude Agents Lose the Shared Plan Between Sessions")], 40);
    assert_eq!(res[0].candidates[0].card_key, "k-known", "{:?}", keys(&res[0]));
    // the evidence is still reported: the known item matched words, the others the term
    assert!(res[0].candidates[0].matched_terms.is_empty());
    assert_eq!(res[0].candidates[1].matched_terms, ["claude"]);
}

#[test]
fn a_korean_query_with_particles_finds_the_card_by_its_stems() {
    let v = agent_vocab();
    let mut target = kw(title(base("r"), "Redis Session Store Basics"), &["redis", "agent-memory"]);
    target.summary = vec!["메모리 상태 저장 방법을 다룬다.".into()];
    let other = kw(title(base("o"), "Other notes"), &["claude"]);
    let res = collect(&[other, target], &v, &[plain("Redis로 메모리를 만드는 방법")], 40);
    assert_eq!(keys(&res[0])[0], "k-r");
    assert_eq!(res[0].candidates[0].matched_terms, ["redis"]);
    assert_eq!(res[0].candidates[0].text_hits, ["redis", "메모리", "방법"]);
}

// ---------- explicit terms: a term the card also spells counts once per concept, not twice ----------

fn beam_vocab() -> Vocab {
    Vocab::from_json(
        r#"{"version":1,"terms":[
      {"term":"alpha-beam","facet":"technique","aliases":[]},
      {"term":"gamma-ray","facet":"technique","aliases":[]},
      {"term":"delta-wing","facet":"technique","aliases":[]},
      {"term":"kafka","facet":"entity","aliases":[]}]}"#,
        "t",
    )
    .unwrap()
}

/// n = 10. x carries all three terms and spells none; y carries alpha-beam only but spells it in its title and summary;
/// f0..f4 carry gamma-ray and delta-wing; k0..k2 match nothing.
fn beam_cards() -> Vec<Card> {
    let mut cs = vec![kw(title(base("x"), "Notes x"), &["alpha-beam", "gamma-ray", "delta-wing"])];
    let mut y = kw(title(base("y"), "alpha-beam notes"), &["alpha-beam"]);
    y.summary = vec!["alpha-beam 요약입니다 열 자 이상.".into()];
    cs.push(y);
    cs.extend((0..5).map(|i| kw(base(&format!("f{i}")), &["gamma-ray", "delta-wing"])));
    cs.extend((0..3).map(|i| kw(base(&format!("k{i}")), &["kafka"])));
    cs
}

#[test]
fn explicit_terms_reward_cards_that_match_more_of_the_asked_concepts() {
    // idf: alpha-beam (df 2) 1.482, gamma-ray and delta-wing (df 6) 0.526 each; text "alpha-beam" (df 1) 1.992 with
    // tf 2 + 0.5 (title) = 2.5 -> 1.992 * 2.5 * 2.2 / 3.7 = 2.962.
    // Sums: x 2.534, y 1.482 + 2.962 = 4.443 (the term counted as a term and again as text), f 1.052.
    // Coordination over the 3 asked concepts: x 2.534 * 3/3 = 2.534 > y 4.443 * 1/3 = 1.481 > f 1.052 * 2/3 = 0.701.
    let q = Query { qid: "C".into(), query: "x".into(), terms: Some(vec!["alpha-beam".into(), "gamma-ray".into(), "delta-wing".into()]) };
    let res = collect(&beam_cards(), &beam_vocab(), &[q], 40);
    assert_eq!(keys(&res[0]), ["k-x", "k-y", "k-f0", "k-f1", "k-f2", "k-f3", "k-f4"]);
}

#[test]
fn a_query_text_is_not_coordinated() {
    // The words alpha, beam, gamma, ray, delta, wing resolve as the three phrases; only y spells any of them: "alpha" and
    // "beam" (df 1, 1.992 * 2.5 * 2.2 / 3.7 = 2.962 each). The plain sum: y 1.482 + 2 * 2.962 = 7.406 > x 2.534 > f 1.052.
    // Coordinated over the 3 phrases, y would drop to 7.406 / 3 = 2.469 < x.
    let res = collect(&beam_cards(), &beam_vocab(), &[plain("alpha beam gamma ray delta wing")], 40);
    assert_eq!(keys(&res[0]), ["k-y", "k-x", "k-f0", "k-f1", "k-f2", "k-f3", "k-f4"]);
}

// ---------- Korean particles: the vocabulary is checked after every strip, and a second particle only follows one
// that another particle can follow ----------

fn sample_vocab() -> Vocab {
    Vocab::load(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/sample-data/vocab/terms.json")).unwrap()
}

#[test]
fn a_particle_stripped_word_the_vocabulary_knows_is_not_stripped_further() {
    let v = sample_vocab();
    // 재시도 and 리트라이 are aliases of retry: 재시도를 -> 재시도 (known, stop), not on to 재시 (도 stripped too)
    assert_eq!(query_terms(&plain("재시도를 설계하는 법"), &v).canon, ["retry"]);
    assert_eq!(query_terms(&plain("재시도의 한계"), &v).canon, ["retry"]);
    assert_eq!(query_terms(&plain("리트라이가 많을 때"), &v).canon, ["retry"]);
    assert_eq!(query_terms(&plain("재시도 설계"), &v).canon, ["retry"]);
    assert_eq!(query_terms(&plain("재시도를 설계하는 법"), &v).text_terms[0], "재시도");
}

#[test]
fn a_second_particle_is_stripped_only_after_one_another_particle_can_follow() {
    let v = agent_vocab();
    // 를/의/가 end a word: 재시도를 keeps 재시도 (not 재시, a prefix of 재시작), 게이트웨이가 keeps 게이트웨이, 정확도를 keeps 정확도
    assert_eq!(query_terms(&plain("재시도를 게이트웨이가 정확도를"), &v).text_terms, ["재시도", "게이트웨이", "정확도"]);
    // 에서/으로/로/에/와/과/들/만 can be followed by another particle, so both go
    assert_eq!(query_terms(&plain("에이전트에서는 서버로는 모델과는 캐시들이 메모리만을"), &v).text_terms, ["에이전트", "서버", "모델", "캐시", "메모리"]);
}

#[test]
fn a_multi_word_term_is_found_when_its_last_word_carries_a_particle() {
    let v = Vocab::from_json(r#"{"version":1,"terms":[{"term":"api-게이트웨이","facet":"technique","aliases":[]}]}"#, "t").unwrap();
    assert_eq!(query_terms(&plain("API 게이트웨이를 설계하는 법"), &v).canon, ["api-게이트웨이"]);
}

// ---------- common query words: scored, but they do not make a card a candidate ----------

/// `n` cards, the first `with` of them spelling "zzfill" in their limits; "k-target" (one of the `with`) also spells "qqrare".
fn fill_pool(n: usize, with: usize) -> Vec<Card> {
    (0..n)
        .map(|i| {
            let mut c = kw(base(&format!("p{i:05}")), &["kafka"]);
            if i < with {
                c.limits = "zzfill 한계 설명 한 줄입니다.".into();
            }
            if i == 0 {
                c.card_key = "k-target".into();
                c.summary = vec!["qqrare 요약입니다 열 자 이상.".into()];
            }
            c
        })
        .collect()
}

#[test]
fn a_common_query_word_scores_but_does_not_make_a_card_a_candidate() {
    // 1150 of 1200 cards spell zzfill: more than a tenth of the pool and more than 1000 cards, so it is common
    let cs = fill_pool(1200, 1150);
    let res = collect(&cs, &vocab(), &[plain("qqrare zzfill")], 40);
    assert_eq!(keys(&res[0]), ["k-target"]);
    assert_eq!(res[0].candidates[0].text_hits, ["qqrare", "zzfill"], "the common word is still evidence");
    // the same with explicit terms
    let q = Query { qid: "E".into(), query: "x".into(), terms: Some(vec!["qqrare".into(), "zzfill".into()]) };
    assert_eq!(keys(&collect(&cs, &vocab(), &[q], 40)[0]), ["k-target"]);
    // a vocabulary term is evidence of its own: the cards carrying it stay candidates
    let res = collect(&cs, &vocab(), &[plain("kafka zzfill")], 2000);
    assert_eq!(res[0].candidates.len(), 1200);
}

#[test]
fn a_query_of_only_common_words_still_finds_their_cards() {
    let res = collect(&fill_pool(1200, 1150), &vocab(), &[plain("zzfill")], 2000);
    assert_eq!(res[0].candidates.len(), 1150);
}

#[test]
fn a_word_is_common_above_a_tenth_of_the_pool_and_above_1000_cards() {
    let n = |pool: usize, with: usize| collect(&fill_pool(pool, with), &vocab(), &[plain("qqrare zzfill")], 20000)[0].candidates.len();
    assert_eq!(n(20, 20), 20, "a small pool: every card spells it, but 20 cards are not worth leaving out");
    assert_eq!(n(1001, 1000), 1000, "1000 cards: not common");
    assert_eq!(n(1002, 1001), 1, "1001 of 1002 cards: common");
    assert_eq!(n(12000, 1100), 1100, "1100 of 12000 cards (9.2%): not common");
    assert_eq!(n(12000, 1300), 1, "1300 of 12000 cards (10.8%): common");
}

#[test]
fn a_query_word_that_is_only_particles_is_not_a_term() {
    // 에서는 -> 에서, itself a particle (in more than half of real cards); 으로는 -> 으로 likewise
    assert_eq!(query_terms(&plain("에서는 으로는 메모리에서는"), &agent_vocab()).text_terms, ["메모리"]);
    assert!(query_terms(&plain("에서는"), &agent_vocab()).text_terms.is_empty());
}

// ---------- the score's constants, pinned by orders that flip when one changes ----------

#[test]
fn a_title_occurrence_counts_one_and_a_half_times() {
    // tf saturates as tf * 2.2 / (tf + 1.2); the three cards share one word (same idf), so the order is by that alone.
    // s: twice in the summary, tf 2 -> 1.375 | a: once, in the title, tf 1 + 0.5 = 1.5 -> 1.222 | 0: once in the limits -> 1.0
    // A title weight of 1 ties a with s (tf 2; key a < b puts a first); 0 ties a with 0 (key 0 < a): both orders change.
    let mut s = base("b");
    s.summary = vec!["zzword zzword 요약입니다.".into()];
    let mut u = base("0");
    u.limits = "zzword 한계입니다.".into();
    let cs = vec![title(base("a"), "zzword notes"), s, u];
    assert_eq!(keys(&collect(&cs, &vocab(), &[plain("zzword")], 40)[0]), ["k-b", "k-a", "k-0"]);
}

#[test]
fn saturation_k1_and_the_idf_shape_are_pinned() {
    // n = 200. idf = ln(1 + (n - df + 0.5) / (df + 0.5)): qqprime (df 5) 3.599, qqrare (df 10) 2.952, qqcommon (df 40) 1.602.
    // g: qqprime once 3.599 | c: qqcommon ten times 1.602 * 10 * 2.2 / 11.2 = 3.147 | r: qqrare once 2.952.
    // k1 2.0 lifts c to 4.005 (above g), k1 0.6 drops it to 2.418 (below r); idf without the 1 + (ln((n - df + 0.5) /
    // (df + 0.5))) gives g 3.571, c 2.705, r 2.898 (c below r).
    let mut cs = vec![];
    let mut g = base("g");
    g.summary = vec!["qqprime 요약입니다.".into()];
    let mut c = base("c");
    c.summary = vec![["qqcommon"; 10].join(" ")];
    let mut r = base("r");
    r.summary = vec!["qqrare 요약입니다.".into()];
    cs.extend([g, c, r]);
    for (word, extra) in [("qqprime", 4), ("qqcommon", 39), ("qqrare", 9)] {
        cs.extend((0..extra).map(|i| {
            let mut f = base(&format!("x-{word}-{i}"));
            f.limits = format!("{word} 한계입니다.");
            f
        }));
    }
    cs.extend((0..145).map(|i| base(&format!("y{i}"))));
    assert_eq!(cs.len(), 200);
    let res = collect(&cs, &vocab(), &[plain("qqprime qqcommon qqrare")], 200);
    let pos = |k: &str| keys(&res[0]).iter().position(|x| *x == k).unwrap();
    assert!(pos("k-g") < pos("k-c") && pos("k-c") < pos("k-r"), "{:?}", &keys(&res[0])[..6]);
}

#[test]
fn the_vocabulary_is_checked_after_the_first_particle_too() {
    // 워크플로 ends in 로, a particle another can follow: 워크플로를 -> 워크플로 (known: stop), not on to 워크플
    let v = Vocab::from_json(r#"{"version":1,"terms":[{"term":"workflow","facet":"technique","aliases":["워크플로"]}]}"#, "t").unwrap();
    let t = query_terms(&plain("워크플로를 설계하는 법"), &v);
    assert_eq!((t.canon, t.text_terms[0].as_str()), (vec!["workflow".to_string()], "워크플로"));
}

#[test]
fn longer_particle_endings_are_tried_first_and_two_at_most_are_stripped() {
    // 으로 before 로 (방법으로 -> 방법, not 방법으); 캐시들에서는 loses 는 and 에서, and keeps 들 (two at most)
    assert_eq!(query_terms(&plain("방법으로 캐시들에서는"), &agent_vocab()).text_terms, ["방법", "캐시들"]);
}

#[test]
fn vocabulary_phrases_of_four_and_five_words_resolve() {
    let v = Vocab::from_json(
        r#"{"version":1,"terms":[
      {"term":"model-context-protocol","facet":"technique","aliases":[]},
      {"term":"model-context-protocol-server","facet":"technique","aliases":[]},
      {"term":"large-language-model","facet":"technique","aliases":[]},
      {"term":"large-language-model-evaluation-harness","facet":"technique","aliases":[]}]}"#,
        "t",
    )
    .unwrap();
    let t = query_terms(&plain("a model context protocol server and large language model evaluation harness"), &v);
    assert_eq!(t.canon, ["model-context-protocol-server", "large-language-model-evaluation-harness"]);
}
