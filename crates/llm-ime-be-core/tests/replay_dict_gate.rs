use std::path::PathBuf;

use llm_ime_be_core::{
    CandidateEngine, CharIndex, Dict, EnglishLexicon, MixedEnv, PinyinOptions, RankedCandidate,
    UserLexicon, build_mixed_candidates, pinyin_segmentations, split_mixed_input,
};

struct ReplayCase {
    id: String,
    keys: String,
    context: String,
    must_contain: Vec<String>,
    must_not_contain: Vec<String>,
    category: String,
    profile: String,
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("workspace root")
        .to_path_buf()
}

fn parse_set(raw: &str) -> Vec<String> {
    if raw == "-" || raw.is_empty() {
        return Vec::new();
    }
    raw.split(';')
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

fn load_cases() -> Vec<ReplayCase> {
    let path = repo_root().join("apps/backend-cpp/test/replay/cases.tsv");
    let content = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
    let mut cases = Vec::new();
    for line in content.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let cols: Vec<&str> = line.split('\t').collect();
        assert_eq!(cols.len(), 8, "bad replay row: {line}");
        cases.push(ReplayCase {
            id: cols[0].to_string(),
            keys: cols[1].to_string(),
            context: if cols[2] == "-" {
                String::new()
            } else {
                cols[2].to_string()
            },
            must_contain: parse_set(cols[3]),
            must_not_contain: parse_set(cols[4]),
            category: cols[5].to_string(),
            profile: cols[7].to_string(),
        });
    }
    cases
}

fn profile_options(profile: &str) -> PinyinOptions {
    let mut op = PinyinOptions {
        jianpin: true,
        auto_correct: true,
        ..PinyinOptions::default()
    };
    match profile {
        "fuzzy" => op.fuzzy = true,
        "shuangpin" => op.shuangpin = true,
        _ => {}
    }
    op
}

fn run_case(
    case: &ReplayCase,
    dict: &Dict,
    ci: &CharIndex,
    english: &EnglishLexicon,
    lexicon: &UserLexicon,
) -> Vec<RankedCandidate> {
    let op = profile_options(&case.profile);
    let engine = CandidateEngine::new(dict, ci, None);
    let tail = if case.context.is_empty() {
        None
    } else {
        Some(case.context.as_str())
    };
    if let Some(split) = split_mixed_input(&case.keys, &op, false, dict, english, &case.context, |_| false) {
        let seg_cands = |k: &str, _use_model: bool| {
            engine.generate(k, &op, None, None, Some(lexicon), None)
        };
        let segs_fn = |k: &str, no_correct: bool| {
            let mut local = op.clone();
            if no_correct {
                local.auto_correct = false;
            }
            pinyin_segmentations(k, &local)
        };
        let env = MixedEnv {
            dict,
            english,
            segment_candidates: &seg_cands,
            segmentations: &segs_fn,
            lexicon: Some(lexicon),
            tail,
        };
        build_mixed_candidates(&case.keys, &split, &env)
    } else {
        engine.generate(&case.keys, &op, None, None, Some(lexicon), tail)
    }
}

fn synthetic_char_index() -> CharIndex {
    let dir = std::env::temp_dir().join(format!(
        "llm_ime_replay_synth_{}",
        std::process::id()
    ));
    let _ = std::fs::create_dir_all(&dir);
    let y8105 = dir.join("8105.dict.yaml");
    let y41448 = dir.join("41448.dict.yaml");
    let content = "\
---\nname: synth\n...\n\
经\tjing\t1000\n\
京\tjing\t900\n\
精\tjing\t800\n\
双\tshuang\t1000\n\
霜\tshuang\t500\n\
公\tgong\t1000\n\
式\tshi\t1000\n\
政\tzheng\t1000\n\
治\tzhi\t1000\n\
应\tying\t1000\n\
该\tgai\t1000\n\
银\tyin\t1000\n\
行\thang\t1000\n\
因\tyin\t1000\n\
为\twei\t1000\n\
安\tan\t1000\n\
全\tquan\t1000\n\
命\tming\t1000\n\
令\tling\t1000\n\
中\tzhong\t1000\n\
国\tguo\t1000\n\
人\tren\t1000\n\
工\tgong\t1000\n\
智\tzhi\t1000\n\
能\tneng\t1000\n\
";
    std::fs::write(&y8105, content).unwrap();
    std::fs::write(&y41448, "---\nname: empty\n...\n").unwrap();
    let ci = CharIndex::load(&dir).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    ci
}

fn synthetic_dict() -> Dict {
    Dict::from_tsv(
        "\
公式\tgong shi\t50000\n\
共识\tgong shi\t40000\n\
政治\tzheng zhi\t90000\n\
陕西\tshan xi\t60000\n\
音乐\tyin yue\t90000\n\
线路\txian lu\t50000\n\
季节\tji jie\t50000\n\
知识\tzhi shi\t90000\n\
苹果\tping guo\t80000\n\
为什么\twei shen me\t200000\n\
北京\tbei jing\t200000\n\
命令\tming ling\t80000\n\
中国\tzhong guo\t500000\n\
人工\tren gong\t120000\n\
智能\tzhi neng\t180000\n\
应该\tying gai\t300000\n\
银行\tyin hang\t250000\n\
两三个小时\tliang san ge xiao shi\t80000\n\
第一性原理\tdi yi xing yuan li\t90000\n\
三言两语\tsan yan liang yu\t70000\n\
十分满意\tshi fen man yi\t70000\n\
因为\tyin wei\t400000\n\
安全\tan quan\t300000\n\
",
    )
}

#[test]
fn replay_dict_gate_synthetic_linux() {
    let cases = load_cases();
    assert_eq!(cases.len(), 28, "expected 17 positive + 11 redline cases");
    let dict = synthetic_dict();
    let ci = synthetic_char_index();
    let english = EnglishLexicon::from_str_list("powershell\nmacos\n");
    let mut lexicon = UserLexicon::new(true);
    let user_words_path = repo_root().join("apps/backend-cpp/test/replay/fixtures/user_words.json");
    assert!(lexicon.load(&user_words_path, Some(&ci)));

    let mut redline_total = 0usize;
    let mut redline_fires = 0usize;
    let mut pos_hit = 0usize;
    for case in &cases {
        let cands = run_case(case, &dict, &ci, &english, &lexicon);
        let top5: Vec<&str> = cands.iter().take(5).map(|c| c.word.as_str()).collect();
        if case.category == "redline" {
            redline_total += 1;
            let forbidden_hit = case
                .must_not_contain
                .iter()
                .any(|bad| top5.contains(&bad.as_str()));
            if forbidden_hit {
                redline_fires += 1;
                eprintln!("REDLINE FIRE {}: top5={top5:?}", case.id);
            }
        } else if case
            .must_contain
            .iter()
            .any(|want| top5.contains(&want.as_str()))
        {
            pos_hit += 1;
        }
    }
    assert_eq!(redline_total, 11);
    assert_eq!(redline_fires, 0, "redline_fires must be 0/11");
    assert!(pos_hit >= 14, "expected core positive hits >= 14, got {pos_hit}");
}

#[test]
fn replay_dict_gate_real_assets_if_present() {
    let root = repo_root();
    let ms_dict = root.join("target/test-assets/dict/ms_dict.tsv");
    let pinyin_dir = root.join("target/test-assets/pinyin");
    let en_words = root.join("apps/server/assets/dict/en_words.txt");
    if !ms_dict.exists() || !pinyin_dir.join("8105.dict.yaml").exists() || !en_words.exists() {
        return;
    }

    let cases = load_cases();
    let dict = Dict::load(&ms_dict).expect("load ms_dict.tsv");
    let ci = CharIndex::load_with_freq_fn(&pinyin_dir, |ch| dict.char_frequency(ch))
        .expect("load pinyin tables");
    let english = EnglishLexicon::load(&en_words).expect("load en_words.txt");
    let mut lexicon = UserLexicon::new(true);
    let user_words_path = root.join("apps/backend-cpp/test/replay/fixtures/user_words.json");
    assert!(lexicon.load(&user_words_path, Some(&ci)));

    let mut pos_total = 0usize;
    let mut acc1 = 0usize;
    let mut hit5 = 0usize;
    let mut redline_total = 0usize;
    let mut redline_fires = 0usize;

    for case in &cases {
        let cands = run_case(case, &dict, &ci, &english, &lexicon);
        let top1 = cands.first().map(|c| c.word.as_str()).unwrap_or("");
        let top5: Vec<&str> = cands.iter().take(5).map(|c| c.word.as_str()).collect();
        if case.category == "redline" {
            redline_total += 1;
            let fired = case
                .must_not_contain
                .iter()
                .any(|bad| top5.contains(&bad.as_str()));
            if fired {
                redline_fires += 1;
                eprintln!(
                    "REDLINE {}: top5={top5:?} must={:?} must_not={:?}",
                    case.id, case.must_contain, case.must_not_contain
                );
            }
        } else {
            pos_total += 1;
            if case.must_contain.iter().any(|want| top1 == want.as_str()) {
                acc1 += 1;
            }
            if case
                .must_contain
                .iter()
                .any(|want| top5.contains(&want.as_str()))
            {
                hit5 += 1;
            } else {
                eprintln!(
                    "MISS5 {}: top5={top5:?} must={:?}",
                    case.id, case.must_contain
                );
            }
        }
    }

    assert_eq!(redline_total, 11);
    assert_eq!(redline_fires, 0, "redline_fires must be 0/11");
    assert_eq!(pos_total, 17);
    assert_eq!(hit5, 17, "expected hit5 == 17/17 (acc1={acc1}/17)");
    assert_eq!(acc1, 17, "expected acc1 == 17/17");
}
