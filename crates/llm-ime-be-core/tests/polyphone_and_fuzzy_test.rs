use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use llm_ime_be_core::{
    CandidateEngine, CharIndex, Dict, PinyinOptions, char_score_with_fuzzy,
};

fn write_temp_file(tag: &str, contents: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!(
        "llm-ime-poly-fuzzy-{tag}-{}-{nanos}.tmp",
        std::process::id()
    ));
    fs::write(&path, contents).unwrap();
    path
}

#[test]
fn polyphone_reading_weights_and_41448_demotion() {
    let y8105 = write_temp_file(
        "8105",
        concat!(
            "# test 8105\n",
            "住\tzhu\t2114870\n",
            "主\tzhu\t1156315\n",
            "注\tzhu\t583182\n",
            "助\tzhu\t401900\n",
            "著\tzhu\t329248\n",
            "朱\tzhu\t302713\n",
            "珠\tzhu\t271642\n",
            "诸\tzhu\t214093\n",
            "逐\tzhu\t190582\n",
            "竹\tzhu\t168423\n",
            "猪\tzhu\t155635\n",
            "属\tshu\t394530\n",
            "术\tshu\t579874\n",
            "术\tzhu\t1\n",
            "宁\tning\t316587\n",
        ),
    );
    let y41448 = write_temp_file(
        "41448",
        concat!(
            "# test 41448\n",
            "属\tzhu\n",
            "宁\tzhu\n",
            "䇠\tzhu\n",
        ),
    );

    // 1. Pre-scaled TSV
    let scaled_tsv = concat!(
        "住\tzhu\t150000\n",
        "主\tzhu\t119256\n",
        "注\tzhu\t58815\n",
        "助\tzhu\t35294\n",
        "著\tzhu\t51440\n",
        "朱\tzhu\t167576\n",
        "珠\tzhu\t25360\n",
        "诸\tzhu\t63500\n",
        "逐\tzhu\t13066\n",
        "竹\tzhu\t23340\n",
        "猪\tzhu\t86906\n",
        "属\tshu\t121431\n",
        "属\tzhu\t1\n",
        "术\tshu\t21354\n",
        "术\tzhu\t1\n",
        "宁\tning\t149784\n",
        "宁\tzhu\t1\n",
    );
    let dict_scaled = Dict::from_tsv(scaled_tsv);
    let ci_scaled = CharIndex::load_from_paths_with_dict(&y8105, &y41448, &dict_scaled).unwrap();

    // 2. Legacy equal-weight TSV healed via reweight_polyphones_from_char_index
    let legacy_tsv = concat!(
        "住\tzhu\t150000\n",
        "主\tzhu\t119256\n",
        "注\tzhu\t58815\n",
        "助\tzhu\t35294\n",
        "著\tzhu\t51440\n",
        "朱\tzhu\t167576\n",
        "珠\tzhu\t25360\n",
        "诸\tzhu\t63500\n",
        "逐\tzhu\t13066\n",
        "竹\tzhu\t23340\n",
        "猪\tzhu\t86906\n",
        "属\tshu\t121431\n",
        "属\tzhu\t121431\n",
        "术\tshu\t21354\n",
        "术\tzhu\t21354\n",
        "宁\tning\t149784\n",
        "宁\tzhu\t149784\n",
    );
    let mut dict_legacy = Dict::from_tsv(legacy_tsv);
    let ci_legacy = CharIndex::load_from_paths_with_dict(&y8105, &y41448, &dict_legacy).unwrap();
    dict_legacy.reweight_polyphones_from_char_index(&ci_legacy);

    assert_eq!(dict_legacy.char_reading_frequency("属", "zhu"), Some(1.0));
    assert_eq!(dict_legacy.char_reading_frequency("属", "shu"), Some(121431.0));
    assert_eq!(dict_legacy.char_reading_frequency("术", "zhu"), Some(1.0));
    assert_eq!(dict_legacy.char_reading_frequency("宁", "zhu"), Some(1.0));

    for (label, ci) in [("scaled", &ci_scaled), ("legacy-healed", &ci_legacy)] {
        let zhu = ci.lookup("zhu");
        let pos = |ch: &str| zhu.iter().position(|e| e.ch == ch).unwrap();
        let shu = ci.lookup("shu");
        let ning = ci.lookup("ning");

        // 41448-only readings of common chars are demoted to group 1 under zhu
        // while staying group 0 under their primary readings.
        assert_eq!(zhu[pos("属")].group, 1, "{label}: 属 zhu must be group 1");
        assert_eq!(zhu[pos("宁")].group, 1, "{label}: 宁 zhu must be group 1");
        assert_eq!(shu.iter().find(|e| e.ch == "属").unwrap().group, 0);
        assert_eq!(ning.iter().find(|e| e.ch == "宁").unwrap().group, 0);
        // 术 zhu is in 8105 with weight 1 -> freq scaled to 1, well behind common zhu chars.
        assert!((zhu[pos("术")].freq - 1.0).abs() < 1e-9, "{label}: 术 zhu freq");

        for bad in ["属", "术", "宁"] {
            for good in ["住", "主", "注", "助", "著", "朱", "珠", "诸", "逐", "竹", "猪"] {
                assert!(
                    pos(good) < pos(bad),
                    "{label}: expected {good} before {bad} in zhu"
                );
            }
        }
    }

    let _ = fs::remove_file(y8105);
    let _ = fs::remove_file(y41448);
}

#[test]
fn fuzzy_pinyin_single_char_exact_strictly_outranks_fuzzy() {
    let y8105 = write_temp_file(
        "fuzzy-8105",
        concat!(
            "住\tzhu\t2114870\n",
            "主\tzhu\t1156315\n",
            "注\tzhu\t583182\n",
            "助\tzhu\t401900\n",
            "著\tzhu\t329248\n",
            "朱\tzhu\t302713\n",
            "珠\tzhu\t271642\n",
            "诸\tzhu\t214093\n",
            "逐\tzhu\t190582\n",
            "竹\tzhu\t168423\n",
            "猪\tzhu\t155635\n",
            "组\tzu\t1000000\n",
            "族\tzu\t500000\n",
            "卒\tzu\t200000\n",
        ),
    );
    let y41448 = write_temp_file("fuzzy-41448", "䇠\tzhu\n");
    let tsv = concat!(
        "住\tzhu\t150000\n",
        "主\tzhu\t119256\n",
        "注\tzhu\t58815\n",
        "助\tzhu\t35294\n",
        "著\tzhu\t51440\n",
        "朱\tzhu\t167576\n",
        "珠\tzhu\t25360\n",
        "诸\tzhu\t63500\n",
        "逐\tzhu\t13066\n",
        "竹\tzhu\t23340\n",
        "猪\tzhu\t86906\n",
        "组\tzu\t246845\n",
        "族\tzu\t36624\n",
        "卒\tzu\t3727\n",
    );
    let dict = Dict::from_tsv(tsv);
    let ci = CharIndex::load_from_paths_with_dict(&y8105, &y41448, &dict).unwrap();
    let ce = CandidateEngine::new(&dict, &ci, None);

    let op = PinyinOptions {
        fuzzy: true,
        jianpin: true,
        auto_correct: false,
        shuangpin: false,
    };
    let cands = ce.generate("zhu", &op, None, None, None, None);
    let pos = |w: &str| cands.iter().position(|c| c.word == w).unwrap();

    // All 11 exact common zhu chars (including > 8 to verify whole_syllable wasn't truncated)
    // must strictly outrank high-freq fuzzy zu chars.
    for exact in ["住", "主", "注", "助", "著", "朱", "珠", "诸", "逐", "竹", "猪"] {
        for fuzzy in ["组", "族", "卒"] {
            assert!(
                pos(exact) < pos(fuzzy),
                "expected exact {exact} (pos {}) before fuzzy {fuzzy} (pos {})",
                pos(exact),
                pos(fuzzy)
            );
        }
    }
    // Fuzzy common chars remain reachable above 41448 rare glyphs.
    assert!(pos("组") < pos("䇠"));
    assert!(char_score_with_fuzzy(1.0, 0, false) > char_score_with_fuzzy(1e7, 0, true));
    assert!(char_score_with_fuzzy(1.0, 0, true) > char_score_with_fuzzy(1e7, 1, false));

    let _ = fs::remove_file(y8105);
    let _ = fs::remove_file(y41448);
}

#[test]
fn fuzzy_pinyin_multi_char_penalized_but_fuzzy_only_still_works() {
    let y8105 = write_temp_file(
        "fuzzy-word-8105",
        concat!(
            "竹\tzhu\t1000\n",
            "柱\tzhu\t900\n",
            "子\tzi\t5000\n",
            "组\tzu\t8000\n",
            "织\tzhi\t5000\n",
            "知\tzhi\t10000\n",
            "道\tdao\t10000\n",
            "自\tzi\t1000\n",
            "到\tdao\t1000\n",
        ),
    );
    let y41448 = write_temp_file("fuzzy-word-41448", "");
    let tsv = concat!(
        "竹子\tzhu zi\t500\n",
        "柱子\tzhu zi\t300\n",
        "组织\tzu zhi\t500000\n",
        "知道\tzhi dao\t800000\n",
        "竹\tzhu\t1000\n",
        "柱\tzhu\t900\n",
        "子\tzi\t5000\n",
        "组\tzu\t8000\n",
        "织\tzhi\t5000\n",
        "知\tzhi\t10000\n",
        "道\tdao\t10000\n",
        "自\tzi\t1000\n",
        "到\tdao\t1000\n",
    );
    let dict = Dict::from_tsv(tsv);
    let ci = CharIndex::load_from_paths_with_dict(&y8105, &y41448, &dict).unwrap();
    let ce = CandidateEngine::new(&dict, &ci, None);

    let op = PinyinOptions {
        fuzzy: true,
        jianpin: true,
        auto_correct: false,
        shuangpin: false,
    };

    // Exact "zhuzi" words must outrank much higher-freq fuzzy "组织" (zu zhi).
    let zhuzi = ce.generate("zhuzi", &op, None, None, None, None);
    let pos_z = |w: &str| zhuzi.iter().position(|c| c.word == w).unwrap();
    assert!(pos_z("竹子") < pos_z("组织"));
    assert!(pos_z("柱子") < pos_z("组织"));

    // Fuzzy-only high-freq word "知道" (zhi dao) still surfaces at top-1 for "zidao"
    // when exact input only yields fragmented single chars "自到".
    let zidao = ce.generate("zidao", &op, None, None, None, None);
    assert_eq!(zidao[0].word, "知道");

    let _ = fs::remove_file(y8105);
    let _ = fs::remove_file(y41448);
}
