use std::cell::RefCell;

use llm_ime_be_core::{
    CandidateEngine, CharIndex, Dict, EnglishLexicon, MixedEnv, MixedSegment, MixedSegmentKind,
    MixedSplit, MixedSplitKind, PinyinOptions, RankedCandidate, SegmentationKind, UserLexicon,
    build_mixed_candidates, dict_path_margin, ends_with_english_text, is_short_english_word,
    pinyin_segmentations, promote_homophone, sort_tiered, split_mixed_input, user_word_score,
};

fn is_whole_literal(split: &MixedSplit, want: &str) -> bool {
    split.kind == MixedSplitKind::Literal
        && split.keys == want
        && split.segments.len() == 1
        && split.segments[0].kind == MixedSegmentKind::Literal
        && split.segments[0].text == want
        && split.segments[0].start == 0
        && split.segments[0].end == want.len()
}

fn mini_char_index() -> CharIndex {
    let dir = std::env::temp_dir().join(format!(
        "llm_ime_mixed_test_{}_{}",
        std::process::id(),
        "ci"
    ));
    let _ = std::fs::create_dir_all(&dir);
    let y8105 = dir.join("8105.dict.yaml");
    let y41448 = dir.join("41448.dict.yaml");
    let content = "\
---\nname: mini\n...\n\
经\tjing\t1000\n\
京\tjing\t900\n\
精\tjing\t800\n\
双\tshuang\t1000\n\
霜\tshuang\t500\n\
公\tgong\t1000\n\
共\tgong\t900\n\
式\tshi\t1000\n\
识\tshi\t900\n\
命\tming\t1000\n\
令\tling\t1000\n\
中\tzhong\t1000\n\
国\tguo\t1000\n\
人\tren\t1000\n\
民\tmin\t1000\n\
";
    std::fs::write(&y8105, content).unwrap();
    std::fs::write(&y41448, "---\nname: empty\n...\n").unwrap();
    let ci = CharIndex::load(&dir).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    ci
}

fn mini_dict() -> Dict {
    Dict::from_tsv(
        "\
公式\tgong shi\t50000\n\
共识\tgong shi\t49000\n\
命令\tming ling\t80000\n\
中国\tzhong guo\t500000\n\
人民\tren min\t400000\n\
没有\tmei you\t600000\n\
不要\tbu yao\t500000\n\
已经\tyi jing\t300000\n\
",
    )
}

#[test]
fn english_lexicon_load_contains_and_prefix_matches() {
    let lex = EnglishLexicon::from_str_list(
        "# comment\n\
         powershell\n\
         power\r\n\
         powers\n\
         python\n\
         BadCase\n\
         a\n\
         \n\
         macos\n",
    );
    assert!(lex.is_loaded());
    assert_eq!(lex.len(), 5);
    assert!(lex.contains("powershell"));
    assert!(lex.contains("macos"));
    assert!(!lex.contains("BadCase"));
    assert!(!lex.contains("a"));
    assert!(lex.has_prefix("powershel"));
    assert!(!lex.has_prefix("zzz"));
    assert_eq!(
        lex.prefix_matches("power", 2),
        vec!["power".to_string(), "powers".to_string()]
    );
    assert_eq!(
        lex.prefix_matches("power", 10),
        vec![
            "power".to_string(),
            "powers".to_string(),
            "powershell".to_string()
        ]
    );
}

#[test]
fn camel_case_on_and_off_parity() {
    let op = PinyinOptions::default();
    let dict = Dict::empty();
    let lex = EnglishLexicon::empty();

    for keys in ["getUserName", "GetUserName", "XMLHttpRequest", "myVar2", "aB1"] {
        let split = split_mixed_input(keys, &op, true, &dict, &lex, "", |_| false)
            .unwrap_or_else(|| panic!("expected literal split for {keys}"));
        assert!(is_whole_literal(&split, keys), "failed for {keys}: {split:?}");
        assert_eq!(split.segments[0].text, keys);
    }

    // All-upper runs, upper+digits, apostrophe, and lowercase full pinyin fall through.
    for keys in ["XML", "XML2", "get'User", "nihao"] {
        assert!(
            split_mixed_input(keys, &op, true, &dict, &lex, "", |_| false).is_none(),
            "expected None for {keys}"
        );
    }

    // Explicit OFF rejects uppercase keys.
    for keys in ["getUserName", "GetUserName", "XMLHttpRequest", "myVar2"] {
        assert!(
            split_mixed_input(keys, &op, false, &dict, &lex, "", |_| false).is_none(),
            "expected None with camel=false for {keys}"
        );
    }

    // Lowercase equivalence between ON and OFF.
    for keys in ["hello", "nihao", "powershel", "my", "get", "username", "ni"] {
        assert_eq!(
            split_mixed_input(keys, &op, false, &dict, &lex, "", |_| false),
            split_mixed_input(keys, &op, true, &dict, &lex, "", |_| false),
            "mismatch on {keys}"
        );
    }
}

#[test]
fn long_english_prefix_shortcut_and_mixed_dp_split() {
    let op = PinyinOptions::default();
    let dict = mini_dict();
    let lex = EnglishLexicon::from_str_list("powershell\nmacos\nhello\nmy\nby\n");

    let shortcut = split_mixed_input("powershel", &op, false, &dict, &lex, "", |_| false)
        .expect("powershel should trigger >=6-char English prefix shortcut");
    assert!(is_whole_literal(&shortcut, "powershel"));

    let mixed = split_mixed_input("powershellmingling", &op, false, &dict, &lex, "在", |_| false)
        .expect("powershellmingling should split into mixed segments");
    assert_eq!(mixed.kind, MixedSplitKind::Mixed);
    assert_eq!(mixed.segments.len(), 2);
    assert_eq!(mixed.segments[0].kind, MixedSegmentKind::Literal);
    assert_eq!(mixed.segments[0].text, "powershell");
    assert_eq!(mixed.segments[1].kind, MixedSegmentKind::Pinyin);
    assert_eq!(mixed.segments[1].text, "mingling");

    // Disabled when shuangpin is enabled.
    let sp_op = PinyinOptions {
        shuangpin: true,
        ..PinyinOptions::default()
    };
    assert!(split_mixed_input("powershellmingling", &sp_op, true, &dict, &lex, "在", |_| false).is_none());
    assert!(split_mixed_input("getUserName", &sp_op, true, &dict, &lex, "在", |_| false).is_none());
}

#[test]
fn short_english_word_double_gate_and_context() {
    let op = PinyinOptions::default();
    let dict = mini_dict();
    let lex = EnglishLexicon::from_str_list(
        "am\nan\nas\nat\nbe\nby\ndo\ngo\nhe\nhi\nid\nif\nin\nis\nit\n\
         me\nmy\nno\nof\nok\non\nor\npc\nso\nto\ntv\nui\nup\nus\nwe\nab\n",
    );
    assert!(is_short_english_word("my"));
    assert!(is_short_english_word("by"));
    assert!(!is_short_english_word("ab"));

    assert!(ends_with_english_text("支持 macos"));
    assert!(ends_with_english_text("use git，"));
    assert!(!ends_with_english_text("你好"));

    // Without English tail, short words stay pinyin.
    assert!(split_mixed_input("my", &op, false, &dict, &lex, "你好", |_| false).is_none());
    assert!(split_mixed_input("by", &op, false, &dict, &lex, "", |_| false).is_none());

    // With English tail, strong Chinese jianpin probe still keeps pinyin.
    assert!(split_mixed_input("my", &op, false, &dict, &lex, "use ", |_| true).is_none());
    assert!(split_mixed_input("by", &op, false, &dict, &lex, "use ", |_| true).is_none());

    // With English tail and no strong Chinese jianpin, short word becomes Literal.
    let my_lit = split_mixed_input("my", &op, false, &dict, &lex, "use ", |_| false)
        .expect("my with English tail and probe=false should be Literal");
    assert!(is_whole_literal(&my_lit, "my"));
}

#[test]
fn candidates_skip_corrected_in_alt_dp_and_single_exit_ngram_boost() {
    let ci = mini_char_index();
    let dict = mini_dict();
    let engine = CandidateEngine::new(&dict, &ci, None);
    let op = PinyinOptions {
        jianpin: true,
        auto_correct: true,
        ..PinyinOptions::default()
    };

    // 1. Primary Corrected segmentations (`jign -> jing`, `shaung -> shuang`) still emit candidates.
    let jign_segs = pinyin_segmentations("jign", &op);
    assert!(!jign_segs.is_empty());
    assert_eq!(jign_segs[0].kind, SegmentationKind::Corrected);
    let jign_cands = engine.generate("jign", &op, None, None, None, None);
    assert!(jign_cands.iter().any(|c| c.word == "经"));

    let shaung_cands = engine.generate("shaung", &op, None, None, None, None);
    assert!(shaung_cands.iter().any(|c| c.word == "双"));

    // 2. Multi-run build_mixed_candidates: model callback called ONLY for the last target run
    // with dict_path_margin <= 0.5, and apply_ngram_boost applied AT MOST ONCE (1.05, never 1.05^2).
    let lex = EnglishLexicon::from_str_list("api\n");
    let mut user = UserLexicon::new(true);
    user.add_ngram("引用", "公式");
    user.add_ngram("引用", "公式");
    user.add_ngram("引用", "公式");
    assert!(dict_path_margin(&dict, &["gong".into(), "shi".into()], Some(&user)) <= 0.5);

    let split = MixedSplit {
        kind: MixedSplitKind::Mixed,
        keys: "apigongshi".to_string(),
        segments: vec![
            MixedSegment {
                kind: MixedSegmentKind::Literal,
                text: "api".to_string(),
                start: 0,
                end: 3,
                syllables: vec![],
                partial: false,
            },
            MixedSegment {
                kind: MixedSegmentKind::Pinyin,
                text: "gongshi".to_string(),
                start: 3,
                end: 10,
                syllables: vec!["gong".into(), "shi".into()],
                partial: false,
            },
        ],
    };
    let called_runs: RefCell<Vec<(String, bool)>> = RefCell::new(Vec::new());
    let seg_cands = |k: &str, use_model: bool| -> Vec<RankedCandidate> {
        called_runs.borrow_mut().push((k.to_string(), use_model));
        vec![RankedCandidate {
            word: "公式".to_string(),
            score: 0.99,
            pinyin: vec!["gong".into(), "shi".into()],
            remain_keys: vec![],
            preedit: "gong shi".to_string(),
            consumed_keys: k.len(),
            model_prob: Some(0.8),
            model_sentence: true,
        }]
    };
    let segs_fn = |k: &str, _no_correct: bool| pinyin_segmentations(k, &op);
    let env = MixedEnv {
        dict: &dict,
        english: &lex,
        segment_candidates: &seg_cands,
        segmentations: &segs_fn,
        lexicon: Some(&user),
        tail: Some("我引用"),
    };
    let mixed_out = build_mixed_candidates("apigongshi", &split, &env);
    assert_eq!(called_runs.borrow().len(), 1);
    assert_eq!(called_runs.borrow()[0], ("gongshi".to_string(), true));

    // Confirm pure-Chinese fallback "公式" was boosted exactly once (never 1.05^2).
    let single_boost_word = build_mixed_candidates(
        "gongshi",
        &MixedSplit {
            kind: MixedSplitKind::Literal,
            keys: "gongshi".to_string(),
            segments: vec![MixedSegment {
                kind: MixedSegmentKind::Literal,
                text: "gongshi".to_string(),
                start: 0,
                end: 7,
                syllables: vec![],
                partial: false,
            }],
        },
        &MixedEnv {
            dict: &dict,
            english: &lex,
            segment_candidates: &|_k, _u| Vec::new(),
            segmentations: &segs_fn,
            lexicon: Some(&user),
            tail: Some("我引用"),
        },
    );
    let gs = single_boost_word
        .iter()
        .find(|c| c.word == "公式")
        .expect("pure Chinese fallback 公式 expected");
    let expected_boost = 1.0 + 0.05 * UserLexicon::ngram_confidence(3);
    assert!(
        (gs.score - 0.00001 * expected_boost).abs() < 1e-12,
        "got {}, expected {}",
        gs.score,
        0.00001 * expected_boost
    );
    assert!(!mixed_out.is_empty());

    // 2b. Two-run mixed input: first run ambiguous (margin <= 0.5), second run unambiguous.
    // Model callback must fire ONLY for the ambiguous run ("gongshi").
    let split_two = MixedSplit {
        kind: MixedSplitKind::Mixed,
        keys: "gongshiapi".to_string() + "zhongguo",
        segments: vec![
            MixedSegment {
                kind: MixedSegmentKind::Pinyin,
                text: "gongshi".to_string(),
                start: 0,
                end: 7,
                syllables: vec!["gong".into(), "shi".into()],
                partial: false,
            },
            MixedSegment {
                kind: MixedSegmentKind::Literal,
                text: "api".to_string(),
                start: 7,
                end: 10,
                syllables: vec![],
                partial: false,
            },
            MixedSegment {
                kind: MixedSegmentKind::Pinyin,
                text: "zhongguo".to_string(),
                start: 10,
                end: 18,
                syllables: vec!["zhong".into(), "guo".into()],
                partial: false,
            },
        ],
    };
    called_runs.borrow_mut().clear();
    let env_two = MixedEnv {
        dict: &dict,
        english: &lex,
        segment_candidates: &seg_cands,
        segmentations: &segs_fn,
        lexicon: Some(&user),
        tail: None,
    };
    let _ = build_mixed_candidates("gongshiapizhongguo", &split_two, &env_two);
    assert_eq!(called_runs.borrow().len(), 1);
    assert_eq!(called_runs.borrow()[0].0, "gongshi");
    assert!(called_runs.borrow()[0].1);

    // 3. sort_tiered + V2 tie-break + promote_homophone (V2=1 -> 1.05, V2=0 -> 1.0).
    let mut tiered = vec![
        RankedCandidate {
            word: "公".into(),
            score: 0.99,
            pinyin: vec!["gong".into()],
            remain_keys: vec!["shi".into()],
            preedit: "gong ".into(),
            consumed_keys: 4,
            model_prob: None,
            model_sentence: false,
        },
        RankedCandidate {
            word: "共识".into(),
            score: 0.90,
            pinyin: vec!["gong".into(), "shi".into()],
            remain_keys: vec![],
            preedit: "gong shi".into(),
            consumed_keys: 7,
            model_prob: Some(0.9),
            model_sentence: true,
        },
        RankedCandidate {
            word: "公式".into(),
            score: 0.90,
            pinyin: vec!["gong".into(), "shi".into()],
            remain_keys: vec![],
            preedit: "gong shi".into(),
            consumed_keys: 7,
            model_prob: None,
            model_sentence: false,
        },
        RankedCandidate {
            word: "前缀".into(),
            score: 0.95,
            pinyin: vec!["gong".into(), "shi".into()],
            remain_keys: vec!["a".into()],
            preedit: "gong shi ".into(),
            consumed_keys: 7,
            model_prob: None,
            model_sentence: false,
        },
    ];
    sort_tiered(&mut tiered, 2, true);
    assert_eq!(tiered[0].word, "公式"); // "公式" < "共识" in UTF-8 bytes
    assert_eq!(tiered[1].word, "共识");
    assert_eq!(tiered[2].word, "前缀"); // Tier 1
    assert_eq!(tiered[3].word, "公"); // Tier 2

    let mut promo_v2 = tiered.clone();
    let v2 = UserLexicon::new(true);
    assert!(promote_homophone(
        &dict,
        &["gong".into(), "shi".into()],
        "公式",
        &mut promo_v2,
        false,
        Some(&v2),
    ));
    let promoted = promo_v2.iter().find(|c| c.word == "共识").unwrap();
    assert!((promoted.score - 1.05).abs() < 1e-12);

    let mut promo_v0 = tiered;
    let v0 = UserLexicon::new(false);
    assert!(promote_homophone(
        &dict,
        &["gong".into(), "shi".into()],
        "公式",
        &mut promo_v0,
        false,
        Some(&v0),
    ));
    let promoted_v0 = promo_v0.iter().find(|c| c.word == "共识").unwrap();
    assert!((promoted_v0.score - 1.0).abs() < 1e-12);

    // 4. V2 user_word_score floor curve.
    assert!((user_word_score(3, false, true) - 0.62).abs() < 1e-12);
    assert!((user_word_score(48, false, true) - 0.78).abs() < 1e-12);
    assert!((user_word_score(200, false, true) - 0.78).abs() < 1e-12);
    assert!(user_word_score(2, false, true) < 0.001);
    assert!(user_word_score(50, true, true) < 0.001);
    assert!(user_word_score(50, false, false) < 0.001);

    // 5. DedupeAndSort cap 60.
    let many_cands = |k: &str, _u: bool| -> Vec<RankedCandidate> {
        (0..80)
            .map(|i| RankedCandidate {
                word: format!("词{i}"),
                score: 0.9 - i as f64 * 0.001,
                pinyin: vec!["gong".into(), "shi".into()],
                remain_keys: vec![],
                preedit: "gong shi".into(),
                consumed_keys: k.len(),
                model_prob: None,
                model_sentence: false,
            })
            .collect()
    };
    let capped = build_mixed_candidates(
        "apigongshi",
        &split,
        &MixedEnv {
            dict: &dict,
            english: &lex,
            segment_candidates: &many_cands,
            segmentations: &segs_fn,
            lexicon: None,
            tail: None,
        },
    );
    assert_eq!(capped.len(), 60);
}
