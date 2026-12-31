use llm_ime_fe_core::{
    Candidate, SpecialInputMode, merge_inline_symbol_candidates,
    query_advanced_special_candidates, query_symbol_candidates, query_symbol_category_candidates,
};

fn has_candidate(candidates: &[Candidate], word: &str, consumed: usize) -> bool {
    candidates
        .iter()
        .any(|c| c.word == word && c.consumed_keys == consumed)
}

#[test]
fn inline_merge_yi_interleaves_at_fixed_slots_2_4_5_7_9() {
    let backend: Vec<Candidate> = ["以", "已", "乙", "易", "亿", "仪", "意", "亦", "义", "议"]
        .into_iter()
        .map(|w| Candidate::new(w, 2))
        .collect();
    let merged = merge_inline_symbol_candidates("yi", backend);

    let expected_slots = [(2, "一"), (4, "①"), (5, "Ⅰ"), (7, "1"), (9, "１")];
    assert_eq!(merged.len(), 15);
    for (slot, word) in expected_slots {
        assert_eq!(merged[slot].word, word, "slot {slot} mismatch");
        assert_eq!(merged[slot].consumed_keys, 2);
        assert!(merged[slot].local, "slot {slot} ({word}) must be local");
    }
    assert!(!merged[0].local);
    assert_eq!(merged[0].word, "以");
    assert_eq!(merged[1].word, "已");
    assert_eq!(merged[3].word, "乙");
    assert_eq!(merged[6].word, "易");
    assert_eq!(merged[8].word, "亿");
}

#[test]
fn inline_merge_deduplicates_and_handles_symbol_names() {
    let math_backend = vec![
        Candidate::new("乘", 5),
        Candidate::new("×", 5),
        Candidate::new("成", 5),
    ];
    let math = merge_inline_symbol_candidates("cheng", math_backend);
    assert_eq!(math.len(), 3);
    assert_eq!(math.iter().filter(|c| c.word == "×").count(), 1);

    let alpha_backend = vec![
        Candidate::new("a", 5),
        Candidate::new("b", 5),
        Candidate::new("c", 5),
    ];
    let alpha = merge_inline_symbol_candidates("alpha", alpha_backend);
    assert_eq!(alpha[2].word, "α");
    assert!(alpha[2].local);
    assert_eq!(alpha[3].word, "Α");
    assert!(alpha[3].local);

    let empty = merge_inline_symbol_candidates("", vec![Candidate::new("a", 1)]);
    assert_eq!(empty.len(), 1);
}

#[test]
fn symbol_table_lookup_and_categories() {
    let alpha = query_symbol_candidates(SpecialInputMode::Symbols, "alpha", 6);
    assert!(has_candidate(&alpha, "α", 6));
    assert!(has_candidate(&alpha, "Α", 6));

    let prefix = query_symbol_candidates(SpecialInputMode::Symbols, "alp", 4);
    assert!(has_candidate(&prefix, "α", 4));

    let math = query_symbol_candidates(SpecialInputMode::Symbols, "cheng", 6);
    assert!(has_candidate(&math, "×", 6));

    let yi = query_symbol_candidates(SpecialInputMode::Symbols, "yi", 2);
    assert!(has_candidate(&yi, "一", 2));

    let defaults = query_symbol_candidates(SpecialInputMode::Symbols, "", 1);
    assert!(has_candidate(&defaults, "α", 1));
    assert!(has_candidate(&defaults, "∞", 1));

    let num_defaults = query_symbol_candidates(SpecialInputMode::Numbers, "", 1);
    assert!(!num_defaults.is_empty());

    let twelve = query_symbol_candidates(SpecialInputMode::Numbers, "12", 3);
    for w in ["12", "⑫", "Ⅻ", "十二", "１２"] {
        assert!(has_candidate(&twelve, w, 3), "missing {w}");
    }
    let zero = query_symbol_candidates(SpecialInputMode::Numbers, "0", 2);
    for w in ["0", "⓪", "零", "０"] {
        assert!(has_candidate(&zero, w, 2), "missing {w}");
    }
    assert!(query_symbol_candidates(SpecialInputMode::Numbers, "10001", 6).is_empty());
    assert!(query_symbol_candidates(SpecialInputMode::None, "alpha", 5).is_empty());

    let xh = query_symbol_category_candidates("xh", 4);
    assert!(has_candidate(&xh, "①", 4));
    assert!(has_candidate(&xh, "⑩", 4));
    let zm = query_symbol_category_candidates("zm", 4);
    let bopomofo_tail = "ㄅㄆㄇㄈㄉㄊㄋㄌㄍㄎㄏㄐㄑㄒㄓㄔㄕㄖㄗㄘㄙㄚㄛㄜㄝㄞㄟㄠㄡㄢㄣㄤㄥㄦㄧㄨㄩ";
    assert_eq!(bopomofo_tail.chars().count(), 37);
    for ch in bopomofo_tail.chars() {
        assert!(has_candidate(&zm, &ch.to_string(), 4), "missing {ch}");
    }
}

#[test]
fn u_mode_hints_categories_strokes_splits_and_mixed() {
    let u = |query: &str| {
        query_advanced_special_candidates(SpecialInputMode::Symbols, query, query.len() + 1)
    };

    let u_hint = u("");
    assert_eq!(u_hint.len(), 1);
    assert!(u_hint[0].informational && u_hint[0].local);
    assert_eq!(
        u_hint[0].word,
        "U模式输入。支持笔画（h/横，s/竖，p/撇，n/捺，z/折）、拆分（水+水+水=>淼）、笔画拆分混合输入，以及符号（uudw：单位，uuxh：序号，uuts：特殊，uubd：标点，uusx：数学，uujh：几何，uuzm：字母）输入。"
    );

    let uu_hint = u("u");
    assert_eq!(uu_hint.len(), 1);
    assert!(uu_hint[0].informational && uu_hint[0].local);
    assert_eq!(
        uu_hint[0].word,
        "U模式输入。支持符号（uudw：单位，uuxh：序号，uuts：特殊，uubd：标点，uusx：数学，uujh：几何，uuzm：字母）输入。"
    );

    // All 7 uu<cat> categories
    assert!(has_candidate(&u("udw"), "℃", 4));
    assert!(has_candidate(&u("uxh"), "①", 4));
    assert!(!u("uts").is_empty());
    assert!(has_candidate(&u("ubd"), "《", 4));
    assert!(has_candidate(&u("usx"), "×", 4));
    assert!(has_candidate(&u("ujh"), "∠", 4));
    assert!(has_candidate(&u("uzm"), "α", 4));
    assert!(has_candidate(&u("uzm"), "ㄅ", 4));
    assert!(has_candidate(&u("uzm"), "ㄩ", 4));

    // Strokes, splits, mixed
    assert!(has_candidate(&u("hspn"), "木", 5));
    assert!(has_candidate(&u("hsh"), "扌", 4));
    assert!(has_candidate(&u("spnp"), "少", 5));
    assert!(has_candidate(&u("shuishuishui"), "淼", 13));
    assert!(has_candidate(&u("shui'shui'shui"), "淼", 15));
    assert!(has_candidate(&u("yuxia"), "雫", 6));
    assert!(has_candidate(&u("youyouyouyou"), "叕", 13));
    assert!(has_candidate(&u("louphpn"), "数", 8));
    assert!(has_candidate(&u("pnyun"), "会", 6));
}

#[test]
fn u_mode_nametable_fallback_and_scientific_notation_format() {
    let alpha = query_advanced_special_candidates(SpecialInputMode::Symbols, "alpha", 6);
    assert!(has_candidate(&alpha, "α", 6));
    assert!(has_candidate(&alpha, "Α", 6));
    assert!(alpha.iter().all(|c| c.local));

    let pi = query_advanced_special_candidates(SpecialInputMode::Symbols, "pi", 3);
    assert!(has_candidate(&pi, "π", 3));
    assert!(has_candidate(&pi, "Π", 3));

    let degree = query_advanced_special_candidates(SpecialInputMode::Symbols, "du", 3);
    assert!(has_candidate(&degree, "°", 3));

    // Scientific notation trailing zero regression: 1e20 + 5e19 = 1.5e+20, never 1.5e+2
    let sci = query_advanced_special_candidates(SpecialInputMode::Numbers, "100000000000000000000+50000000000000000000", 42);
    assert_eq!(sci.len(), 1);
    assert_eq!(sci[0].word, "1.5e+20");
    assert!(sci[0].local);

    let small = query_advanced_special_candidates(SpecialInputMode::Numbers, "1/100000", 9);
    assert_eq!(small.len(), 1);
    assert_eq!(small[0].word, "1e-05");
}

#[test]
fn v_mode_encoding_dates_amounts_time_math_and_number_variants() {
    let v = |query: &str| {
        query_advanced_special_candidates(SpecialInputMode::Numbers, query, query.len() + 1)
    };

    let hint = v("");
    assert_eq!(hint.len(), 1);
    assert!(hint[0].informational && hint[0].local);
    assert_eq!(
        hint[0].word,
        "V模式输入。支持多种格式的数字（v123：一百二十三）、日期（v2016.8.8：2016年8月8日）、时间（v12:34：十二时三十四分）以及公式（v1+2：3）等的输入。"
    );

    // Unicode and GBK decoding
    assert!(has_candidate(&v("uc4e2d"), "中", 7));
    assert!(has_candidate(&v("uc6d3e"), "派", 7));
    assert!(v("ucd800").is_empty());
    assert!(v("ucdfff").is_empty());
    assert!(v("uc110000").is_empty());
    assert!(has_candidate(&v("gbced2"), "我", 7));
    assert!(has_candidate(&v("gbc5c9"), "派", 7));
    assert!(v("gb813f").is_empty());
    assert!(v("gbced").is_empty());

    // Dates and amounts
    let month_day = v("1.2");
    assert!(has_candidate(&month_day, "1月2日", 4));
    assert!(has_candidate(&month_day, "1月2号", 4));
    assert!(has_candidate(&month_day, "一元二角", 4));
    assert!(has_candidate(&month_day, "壹元贰角", 4));
    let decimal = v("12.345");
    assert!(has_candidate(&decimal, "十二元三角四分五厘", 7));
    assert!(has_candidate(&decimal, "拾贰元叁角肆分伍厘", 7));
    let short_year = v("26.1.2");
    assert!(has_candidate(&short_year, "2026年1月2日", 7));
    assert!(has_candidate(&short_year, "2026/1/2", 7));
    let full_year = v("2016.8.8");
    assert!(has_candidate(&full_year, "2016年8月8日", 9));
    assert!(v("12345.1.2").is_empty());

    // Time
    assert!(has_candidate(&v("12:34"), "十二时三十四分", 6));
    assert!(has_candidate(&v("12:30:05"), "十二时三十分五秒", 9));

    // Math expressions
    assert!(has_candidate(&v("1+2"), "3", 4));
    assert!(has_candidate(&v("1+2*3"), "7", 6));
    assert!(has_candidate(&v("2^3^2"), "512", 6)); // right-associative
    assert!(has_candidate(&v("5!"), "120", 3));
    assert!(has_candidate(&v("0!"), "1", 3));
    assert!(v("21!").is_empty());
    assert!(has_candidate(&v("sqrt(16)"), "4", 9));
    assert!(has_candidate(&v("abs(-9)"), "9", 8));
    assert!(has_candidate(&v("sin(0)"), "0", 7));
    assert!(has_candidate(&v("cos(0)"), "1", 7));
    assert!(has_candidate(&v("tan(0)"), "0", 7));
    assert!(has_candidate(&v("exp(0)"), "1", 7));
    assert!(has_candidate(&v("log(1)"), "0", 7));
    assert!(v("1/0").is_empty());
    assert!(v("sqrt(-1)").is_empty());
    assert!(v("log(0)").is_empty());

    // Number variants (9 variants for 1..=20)
    let twelve = v("12");
    assert_eq!(twelve.len(), 9);
    for w in ["一二", "拾贰", "Ⅻ", "十二元", "拾贰元", "十二", "12", "⑫", "１２"] {
        assert!(has_candidate(&twelve, w, 3), "missing {w}");
    }
    assert!(twelve.iter().all(|c| c.local));

    let n123 = v("123");
    for w in ["一二三", "壹佰贰拾叁", "一百二十三元", "壹佰贰拾叁元", "一百二十三"] {
        assert!(has_candidate(&n123, w, 4), "missing {w}");
    }
    let n0 = v("0");
    assert!(has_candidate(&n0, "〇", 2));
    assert!(has_candidate(&n0, "零", 2));
    assert!(has_candidate(&n0, "⓪", 2));
    assert!(has_candidate(&n0, "０", 2));
    let n10000 = v("10000");
    assert!(has_candidate(&n10000, "一万", 6));
    assert!(has_candidate(&n10000, "壹万", 6));
    assert!(v("10001").is_empty());
}
