use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use llm_ime_be_core::dict::{Dict, word_cost};
use llm_ime_be_core::user_lexicon::{
    MAX_WORD_COUNT, NGRAM_B_NG, NGRAM_MAX_PAIRS, NGRAM_MAX_PER_CTX, STACK_B_MAX,
};
use llm_ime_be_core::{
    BoostableCandidate, CharIndex, InferenceEngine, MockInferenceEngine, ModelIndex, UserLexicon,
    ZiIndAndKey, ZiIndL, normalize_learned_word,
};

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "llm-ime-be-core-t4-{tag}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&path).unwrap();
        Self { path }
    }

    fn join(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

struct TestCand {
    word: String,
    score: f64,
}

impl BoostableCandidate for TestCand {
    fn candidate_word(&self) -> &str {
        &self.word
    }

    fn candidate_score_mut(&mut self) -> &mut f64 {
        &mut self.score
    }
}

fn make_char_index(tmp: &TempDir) -> CharIndex {
    let y8105 = tmp.join("8105.dict.yaml");
    let y41448 = tmp.join("41448.dict.yaml");
    let entries = [
        ("你", "ni"),
        ("好", "hao"),
        ("中", "zhong"),
        ("国", "guo"),
        ("人", "ren"),
        ("天", "tian"),
        ("气", "qi"),
        ("工", "gong"),
        ("作", "zuo"),
        ("学", "xue"),
        ("习", "xi"),
        ("电", "dian"),
        ("脑", "nao"),
        ("程", "cheng"),
        ("序", "xu"),
        ("测", "ce"),
        ("试", "shi"),
        ("新", "xin"),
        ("词", "ci"),
        ("甲", "jia"),
        ("乙", "yi"),
        ("丙", "bing"),
        ("丁", "ding"),
        ("一", "yi"),
        ("二", "er"),
        ("三", "san"),
    ];
    let mut body = String::from("# fixture\n");
    for (ch, py) in entries {
        body.push_str(&format!("{ch}\t{py}\n"));
    }
    fs::write(&y8105, &body).unwrap();
    fs::write(&y41448, "").unwrap();
    CharIndex::load_from_paths(&y8105, &y41448, |_| 0.0).unwrap()
}

#[test]
fn dict_han_filter_word_cost_overlay_before_truncate_and_contains_word() {
    let tsv = "\
# comment line
你好\tni hao\t500
你号\tni hao\t1000
你好呀\tni hao ya\t50
bad:word\tni hao\t99999
abc\tni hao\t99999
中a\tni hao\t99999
〇\tling\t10
\u{3400}\texta\t5
\u{20000}\textb\t6
\u{2CEB0}\textf\t7
\u{F900}\tcomp\t8
\u{2F800}\tcsup\t9
你\tni\t1234
你\tni\t2500
好\thao\t600
中\tzhong\t800
国\tguo\t900
中国\tzhong guo\t1200
";
    let dict = Dict::from_tsv(tsv);

    // Non-Han and colon words filtered; all supported Han ranges + 〇 kept.
    assert!(dict.contains_word("你好"));
    assert!(dict.contains_word("〇"));
    assert!(dict.contains_word("\u{3400}"));
    assert!(dict.contains_word("\u{20000}"));
    assert!(dict.contains_word("\u{2CEB0}"));
    assert!(dict.contains_word("\u{F900}"));
    assert!(dict.contains_word("\u{2F800}"));
    assert!(!dict.contains_word("bad:word"));
    assert!(!dict.contains_word("abc"));
    assert!(!dict.contains_word("中a"));

    // Concurrent read-only probes over OnceLock word set.
    let shared = Arc::new(dict);
    let handles: Vec<_> = (0..4)
        .map(|_| {
            let d = Arc::clone(&shared);
            std::thread::spawn(move || d.contains_word("中国") && !d.contains_word("不存在"))
        })
        .collect();
    for h in handles {
        assert!(h.join().unwrap());
    }

    // word_cost formula: 9.3 - log10(1 + (freq > 0 ? freq : 100))
    let c0 = word_cost(0.0);
    let expected0 = 9.3 - (1.0_f64 + 100.0).log10();
    assert!((c0 - expected0).abs() < 1e-12);
    let c_neg = word_cost(-5.0);
    assert!((c_neg - expected0).abs() < 1e-12);
    let c1000 = word_cost(1000.0);
    let expected1000 = 9.3 - (1.0_f64 + 1000.0).log10();
    assert!((c1000 - expected1000).abs() < 1e-12);

    // char_frequency takes max freq for 1-char entries.
    assert!((shared.char_frequency("你") - 2500.0).abs() < 1e-12);
    assert!((shared.char_frequency("无") - 0.0).abs() < 1e-12);

    // lookup_words sorts by (entry.cost - overlay_delta) BEFORE truncating to max_results.
    let syll = vec!["ni".to_string(), "hao".to_string()];
    let without_overlay = shared.lookup_words(&syll, 1, None, None);
    assert_eq!(without_overlay.len(), 1);
    assert_eq!(without_overlay[0].word, "你号");

    let mut lex = UserLexicon::new(true);
    lex.counts_mut().insert("你好".to_string(), 100);
    // stack_delta(100) = 0.5, while cost("你好") - cost("你号") ~= 0.3006 < 0.5
    let with_overlay = shared.lookup_words(&syll, 1, None, Some(&lex));
    assert_eq!(with_overlay.len(), 1);
    assert_eq!(with_overlay[0].word, "你好");

    // segment_sentence_k uses overlay delta too.
    let paths = shared.segment_sentence_k(&syll, 2, None, Some(&lex));
    assert_eq!(paths.len(), 2);
    assert_eq!(paths[0].words, vec!["你好"]);
    assert_eq!(paths[1].words, vec!["你号"]);
}

#[test]
fn model_index_filters_orders_promotes_and_computes_unnormalized_mass() {
    let tmp = TempDir::new("model-idx");
    let ci = make_char_index(&tmp);

    let mut engine = MockInferenceEngine::new(128, 32);
    let t_space = engine.register_token_str(" 你");
    let t_tab = engine.register_token_str("\t你");
    let t_nl = engine.register_token_str("\n你");
    let t_ni_a = engine.register_token_str("你");
    let t_ni_b = engine.register_token_str("你"); // deduped by MockInferenceEngine
    assert_eq!(t_ni_a, t_ni_b);
    let t_nihao = engine.register_token_str("你好");
    let t_ni_extra = engine.register_token_str("你天"); // 2-syllable, won't match ["ni","hao"]
    let t_zhong = engine.register_token_str("中");
    let t_guo = engine.register_token_str("国");
    let t_en = engine.register_token_str("ni"); // English fragment matching ind == "ni"

    let index = ModelIndex::build(&engine, &ci);
    assert!(index.indexed_tokens() >= 5);

    // Build probs summing to anything (unnormalized) to test pinyin_mass.
    let mut probs = vec![0.0_f32; engine.n_vocab()];
    probs[t_space as usize] = 0.05;
    probs[t_tab as usize] = 0.03;
    probs[t_nl as usize] = 0.02;
    probs[t_ni_a as usize] = 0.40;
    probs[t_nihao as usize] = 0.10;
    probs[t_ni_extra as usize] = 0.04;
    probs[t_zhong as usize] = 0.25;
    probs[t_guo as usize] = 0.11;
    probs[t_en as usize] = 0.07;

    // pinyin_mass is the unnormalized sum of all tokens whose first syllable is "ni".
    // That includes t_ni_a (0.40), t_nihao (0.10), t_ni_extra (0.04) — NOT whitespace/en
    // because CharIndex only maps Han characters.
    let mass = index.pinyin_mass("ni", &probs);
    assert!((mass - (0.40 + 0.10 + 0.04)).abs() < 1e-6, "got {mass}");

    // Input groups for ["ni", "hao"].
    let groups: ZiIndL = vec![
        vec![ZiIndAndKey {
            ind: "ni".to_string(),
            key: "ni".to_string(),
            jianpin: false,
            fuzzy: false,
            corrected: false,
        }],
        vec![ZiIndAndKey {
            ind: "hao".to_string(),
            key: "hao".to_string(),
            jianpin: false,
            fuzzy: false,
            corrected: false,
        }],
    ];

    // Normalized probs: t_ni_a = 0.40 / 0.50 = 0.80 (< 0.9), t_nihao = 0.10 / 0.50 = 0.20.
    // Because top.prob < 0.9, multi-syllable longest match "你好" is promoted to front!
    let hits = index.filter_by_pinyin(&groups, &probs, 10);
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].text, "你好");
    assert_eq!(hits[0].pinyin, vec!["ni", "hao"]);
    assert!((hits[0].prob - 0.20).abs() < 1e-6);
    assert_eq!(hits[1].text, "你");
    assert!((hits[1].prob - 0.80).abs() < 1e-6);

    // When top.prob >= 0.9, NO promotion happens.
    let mut dominant = probs.clone();
    dominant[t_ni_a as usize] = 0.95;
    dominant[t_nihao as usize] = 0.05;
    let hits_dom = index.filter_by_pinyin(&groups, &dominant, 10);
    assert_eq!(hits_dom.len(), 2);
    assert_eq!(hits_dom[0].text, "你");
    assert!((hits_dom[0].prob - 0.95).abs() < 1e-6);
    assert_eq!(hits_dom[1].text, "你好");

    // Verify tie-break order: (prob desc, token_id asc).
    let mut engine2 = MockInferenceEngine::new(64, 16);
    let id_first = engine2.register_token_str("一");
    let id_second = engine2.register_token_str("乙");
    assert!(id_first < id_second);
    let idx2 = ModelIndex::build(&engine2, &ci);
    let probs2 = vec![0.5_f32, 0.5_f32];
    let g_yi: ZiIndL = vec![vec![ZiIndAndKey {
        ind: "yi".to_string(),
        key: "yi".to_string(),
        jianpin: false,
        fuzzy: false,
        corrected: false,
    }]];
    let tied = idx2.filter_by_pinyin(&g_yi, &probs2, 10);
    assert_eq!(tied.len(), 2);
    assert_eq!(tied[0].token, id_first);
    assert_eq!(tied[1].token, id_second);
}

#[test]
fn user_lexicon_v2_evict_before_insert_empty_ctx_prune_and_partial_corrupt_freqs() {
    let tmp = TempDir::new("lex-v2");
    let ci = make_char_index(&tmp);

    // 1. Gate: 2..=8 chars and ci.trans(word).len() > 1; stack_delta formula.
    assert_eq!(normalize_learned_word("你"), None);
    assert_eq!(normalize_learned_word("你好"), Some("你好".to_string()));
    assert_eq!(normalize_learned_word("  你好  "), Some("你好".to_string()));
    assert_eq!(normalize_learned_word("一二三四五六七八九"), None);
    assert_eq!(normalize_learned_word("你好!"), None);

    let mut gate_lex = UserLexicon::new(true);
    assert!(!gate_lex.observe_commit("", "你", &ci)); // length < 2
    assert!(!gate_lex.observe_commit("", "ab", &ci)); // ci.trans("ab") is empty
    assert!(gate_lex.observe_commit("", "你好", &ci));
    assert_eq!(gate_lex.counts().get("你好").copied(), Some(1));

    let expected_sd_1 = STACK_B_MAX * ((2.0_f64).log10() / (101.0_f64).log10());
    assert!((UserLexicon::stack_delta(1) - expected_sd_1).abs() < 1e-12);
    assert!((UserLexicon::stack_delta(100) - STACK_B_MAX).abs() < 1e-12);
    assert!((UserLexicon::stack_delta(500) - STACK_B_MAX).abs() < 1e-12);

    // 2. Evict-before-insert at MAX_WORD_COUNT = 16,384.
    let mut cap_lex = UserLexicon::new(true);
    {
        let counts = cap_lex.counts_mut();
        let mut inserted = 0usize;
        for i in 0..MAX_WORD_COUNT {
            let w = format!("w{i:05}");
            counts.insert(w, 2); // all existing words have count >= 2
            inserted += 1;
        }
        assert_eq!(inserted, MAX_WORD_COUNT);
    }
    // Make w00001 the unique lowest-count victim via session_lru tie-break:
    // set w00000..w00009 to use=100 except w00005 at use=1 -> wait, default use=0!
    // Give w00000 use=50 so w00001 (use=0, smallest UTF-8 among remaining) is evicted.
    cap_lex.last_use_mut().insert("w00000".to_string(), 50);
    assert!(cap_lex.observe_commit("", "你好", &ci));
    assert_eq!(cap_lex.counts().len(), MAX_WORD_COUNT);
    assert_eq!(
        cap_lex.counts().get("你好").copied(),
        Some(1),
        "newly learned count-1 word must survive evict-before-insert"
    );
    assert!(
        cap_lex.counts().contains_key("w00000"),
        "higher LRU word must survive"
    );
    assert!(
        !cap_lex.counts().contains_key("w00001"),
        "lowest (count, lru, utf8) word must be evicted first"
    );

    // 3. N-gram per-ctx cap (8) & global cap (4,096) with empty ctx removal.
    let mut ng_lex = UserLexicon::new(true);
    for i in 0..10 {
        ng_lex.add_ngram("你好", &format!("n{i:02}"));
    }
    assert_eq!(ng_lex.ngrams().get("你好").unwrap().len(), NGRAM_MAX_PER_CTX);

    // Fill global table to 4,096 entries with count=2 so a new count=1 entry would
    // normally be evicted — instead put a single count=1 entry under 3-char ctx "甲乙丙"
    // and a count=3 entry under 2-char ctx "乙丙" -> "你好".
    let mut fill_lex = UserLexicon::new(true);
    // Insert 4,095 entries with count=5 (512 ctxs * 8 = 4,096; we stop at 4,095).
    let mut added = 0usize;
    'fill: for c in 0..600 {
        let ctx = format!("c{c:03}");
        for j in 0..NGRAM_MAX_PER_CTX {
            if added >= NGRAM_MAX_PAIRS - 1 {
                break 'fill;
            }
            let next = format!("x{j}");
            fill_lex
                .ngrams_mut()
                .entry(ctx.clone())
                .or_default()
                .insert(next, 5);
            added += 1;
        }
    }
    // Add the sole entry under 3-char ctx "甲乙丙" with count=1.
    fill_lex
        .ngrams_mut()
        .entry("甲乙丙".to_string())
        .or_default()
        .insert("测试".to_string(), 1);
    // Add a fallback entry under 2-char ctx "乙丙" with count=10.
    // Overwrite one existing entry count? Better: bump via add_ngram directly after removing one c000 entry.
    fill_lex.ngrams_mut().get_mut("c000").unwrap().remove("x0");
    fill_lex
        .ngrams_mut()
        .entry("乙丙".to_string())
        .or_default()
        .insert("你好".to_string(), 10);

    // 乙 (U+4E59) > 丙 (U+4E19) in UTF-8, so "甲乙丙\x01测试" < "甲乙乙\x01测试".
    // Global eviction must remove "甲乙丙\x01测试" AND prune the now-empty "甲乙丙" ctx key!
    fill_lex.add_ngram("甲乙乙", "测试");
    assert!(
        !fill_lex.ngrams().contains_key("甲乙丙"),
        "empty outer ctx key must be removed after global eviction"
    );

    // Now query with tail "甲乙丙" -> must fall back to 2-char suffix "乙丙" and boost "你好".
    let mut cands = vec![TestCand {
        word: "你好".to_string(),
        score: 1.0,
    }];
    fill_lex.apply_ngram_boost(&mut cands, "甲乙丙");
    let expected_boost = 1.0 + NGRAM_B_NG * (1.0_f64.min((1.0 + 10.0_f64).log10() / 2.0));
    assert!(
        (cands[0].score - expected_boost).abs() < 1e-12,
        "expected {expected_boost}, got {}",
        cands[0].score
    );

    // 4. M32 freqs split, overlap preference, partial corrupt freqs tolerance, and no-rewrite.
    let dict = Dict::from_tsv("你好\tni hao\t500\n中国\tzhong guo\t1000\n");

    let mut m32_lex = UserLexicon::new(true);
    m32_lex.counts_mut().insert("你好".to_string(), 7);
    m32_lex.counts_mut().insert("中国".to_string(), 3);
    m32_lex.counts_mut().insert("自定义词".to_string(), 5);
    m32_lex.add_ngram("你好", "中国");

    let json_with_freqs = m32_lex.serialize(Some(&dict));
    assert!(json_with_freqs.contains("\"freqs\":{\"中国\":3,\"你好\":7}"));
    assert!(json_with_freqs.contains("{\"word\":\"自定义词\",\"count\":5}"));
    assert!(!json_with_freqs.contains("{\"word\":\"你好\""));

    // Empty freqs omitted completely when no word is in static dict.
    let json_no_freqs = m32_lex.serialize(None);
    assert!(!json_no_freqs.contains("\"freqs\""));

    // serialize_snapshot -> load roundtrip is byte-deterministic.
    let rt_path = tmp.join("roundtrip.json");
    UserLexicon::write_atomic(&rt_path, &json_with_freqs).unwrap();
    let mut reloaded = UserLexicon::new(true);
    assert!(reloaded.load(&rt_path, Some(&ci)));
    let json_roundtrip = reloaded.serialize(Some(&dict));
    assert_eq!(json_with_freqs, json_roundtrip);

    // Overlap: word in both "words" and "freqs" prefers "freqs".
    let overlap_path = tmp.join("overlap.json");
    let overlap_json = r#"{"version":2,"words":[{"word":"你好","count":1},{"word":"新词","count":4}],"freqs":{"你好":9},"ngrams":[]}"#;
    fs::write(&overlap_path, overlap_json).unwrap();
    let mut ov_lex = UserLexicon::new(true);
    assert!(ov_lex.load(&overlap_path, None));
    assert_eq!(ov_lex.counts().get("你好").copied(), Some(9));
    assert_eq!(ov_lex.counts().get("新词").copied(), Some(4));

    // Partial corrupt freqs: negative or string value drops ONLY freqs, keeps words, NEVER rewrites file.
    for bad_freqs in [
        r#"{"version":2,"words":[{"word":"新词","count":4}],"freqs":{"你好":-1},"ngrams":[]}"#,
        r#"{"version":2,"words":[{"word":"新词","count":4}],"freqs":{"你好":"bad"},"ngrams":[]}"#,
        r#"{"version":2,"words":[{"word":"新词","count":4}],"freqs":["bad"],"ngrams":[]}"#,
    ] {
        let p = tmp.join("corrupt_freqs.json");
        fs::write(&p, bad_freqs).unwrap();
        let mut lex = UserLexicon::new(true);
        assert!(lex.load(&p, None));
        assert_eq!(lex.counts().get("新词").copied(), Some(4));
        assert!(!lex.counts().contains_key("你好"));
        let after = fs::read_to_string(&p).unwrap();
        assert_eq!(after, bad_freqs, "load must never rewrite the file on disk");
    }
}
