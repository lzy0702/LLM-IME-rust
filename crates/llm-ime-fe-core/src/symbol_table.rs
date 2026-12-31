use crate::input_state::{Candidate, SpecialInputMode};

#[derive(Debug, Clone, Copy)]
struct SymbolNameEntry {
    name: &'static str,
    aliases: &'static str,
    word: &'static str,
}

const NAME_TABLE: &[SymbolNameEntry] = &[
    SymbolNameEntry { name: "alpha", aliases: "aerfa", word: "α" },
    SymbolNameEntry { name: "alpha", aliases: "aerfa", word: "Α" },
    SymbolNameEntry { name: "beta", aliases: "beita", word: "β" },
    SymbolNameEntry { name: "beta", aliases: "beita", word: "Β" },
    SymbolNameEntry { name: "gamma", aliases: "gama", word: "γ" },
    SymbolNameEntry { name: "gamma", aliases: "gama", word: "Γ" },
    SymbolNameEntry { name: "delta", aliases: "deerta", word: "δ" },
    SymbolNameEntry { name: "delta", aliases: "deerta", word: "Δ" },
    SymbolNameEntry { name: "epsilon", aliases: "epsilon", word: "ε" },
    SymbolNameEntry { name: "epsilon", aliases: "epsilon", word: "Ε" },
    SymbolNameEntry { name: "zeta", aliases: "zeta", word: "ζ" },
    SymbolNameEntry { name: "zeta", aliases: "zeta", word: "Ζ" },
    SymbolNameEntry { name: "eta", aliases: "eta", word: "η" },
    SymbolNameEntry { name: "eta", aliases: "eta", word: "Η" },
    SymbolNameEntry { name: "theta", aliases: "xita", word: "θ" },
    SymbolNameEntry { name: "theta", aliases: "xita", word: "Θ" },
    SymbolNameEntry { name: "iota", aliases: "iota", word: "ι" },
    SymbolNameEntry { name: "iota", aliases: "iota", word: "Ι" },
    SymbolNameEntry { name: "kappa", aliases: "kappa", word: "κ" },
    SymbolNameEntry { name: "kappa", aliases: "kappa", word: "Κ" },
    SymbolNameEntry { name: "lambda", aliases: "lamuda", word: "λ" },
    SymbolNameEntry { name: "lambda", aliases: "lamuda", word: "Λ" },
    SymbolNameEntry { name: "mu", aliases: "miu", word: "μ" },
    SymbolNameEntry { name: "mu", aliases: "miu", word: "Μ" },
    SymbolNameEntry { name: "nu", aliases: "nu", word: "ν" },
    SymbolNameEntry { name: "nu", aliases: "nu", word: "Ν" },
    SymbolNameEntry { name: "xi", aliases: "xi", word: "ξ" },
    SymbolNameEntry { name: "xi", aliases: "xi", word: "Ξ" },
    SymbolNameEntry { name: "omicron", aliases: "omicron", word: "ο" },
    SymbolNameEntry { name: "omicron", aliases: "omicron", word: "Ο" },
    SymbolNameEntry { name: "pi", aliases: "pai", word: "π" },
    SymbolNameEntry { name: "pi", aliases: "pai", word: "Π" },
    SymbolNameEntry { name: "rho", aliases: "rho", word: "ρ" },
    SymbolNameEntry { name: "rho", aliases: "rho", word: "Ρ" },
    SymbolNameEntry { name: "sigma", aliases: "xigema", word: "σ" },
    SymbolNameEntry { name: "sigma", aliases: "xigema", word: "Σ" },
    SymbolNameEntry { name: "sigmaf", aliases: "finalsigma", word: "ς" },
    SymbolNameEntry { name: "tau", aliases: "tau", word: "τ" },
    SymbolNameEntry { name: "tau", aliases: "tau", word: "Τ" },
    SymbolNameEntry { name: "upsilon", aliases: "upsilon", word: "υ" },
    SymbolNameEntry { name: "upsilon", aliases: "upsilon", word: "Υ" },
    SymbolNameEntry { name: "phi", aliases: "phi", word: "φ" },
    SymbolNameEntry { name: "phi", aliases: "phi", word: "Φ" },
    SymbolNameEntry { name: "chi", aliases: "chi", word: "χ" },
    SymbolNameEntry { name: "chi", aliases: "chi", word: "Χ" },
    SymbolNameEntry { name: "psi", aliases: "psi", word: "ψ" },
    SymbolNameEntry { name: "psi", aliases: "psi", word: "Ψ" },
    SymbolNameEntry { name: "omega", aliases: "oumijia", word: "ω" },
    SymbolNameEntry { name: "omega", aliases: "oumijia", word: "Ω" },
    SymbolNameEntry { name: "cheng", aliases: "times multiply", word: "×" },
    SymbolNameEntry { name: "chu", aliases: "divide", word: "÷" },
    SymbolNameEntry { name: "jia", aliases: "plus add", word: "＋" },
    SymbolNameEntry { name: "jian", aliases: "minus subtract", word: "－" },
    SymbolNameEntry { name: "dengyu", aliases: "equal", word: "＝" },
    SymbolNameEntry { name: "budengyu", aliases: "notequal", word: "≠" },
    SymbolNameEntry { name: "dayu", aliases: "greater", word: "＞" },
    SymbolNameEntry { name: "xiaoyu", aliases: "less", word: "＜" },
    SymbolNameEntry { name: "yuedengyu", aliases: "approximately", word: "≈" },
    SymbolNameEntry { name: "zhengfu", aliases: "plusminus", word: "±" },
    SymbolNameEntry { name: "wuqiong", aliases: "infinity", word: "∞" },
    SymbolNameEntry { name: "du", aliases: "degree", word: "°" },
    SymbolNameEntry { name: "pingfang", aliases: "square", word: "²" },
    SymbolNameEntry { name: "lifang", aliases: "cube", word: "³" },
    SymbolNameEntry { name: "kaifang", aliases: "sqrt radical", word: "√" },
    SymbolNameEntry { name: "sheshi", aliases: "celsius", word: "℃" },
    SymbolNameEntry { name: "huashi", aliases: "fahrenheit", word: "℉" },
    SymbolNameEntry { name: "baifen", aliases: "percent", word: "%" },
    SymbolNameEntry { name: "qianfen", aliases: "permille", word: "‰" },
    SymbolNameEntry { name: "aite", aliases: "at", word: "@" },
    SymbolNameEntry { name: "jing", aliases: "hash", word: "#" },
    SymbolNameEntry { name: "meiyuan", aliases: "dollar", word: "$" },
    SymbolNameEntry { name: "ouyuan", aliases: "euro", word: "€" },
    SymbolNameEntry { name: "renminbi", aliases: "rmb yuan", word: "¥" },
    SymbolNameEntry { name: "bang", aliases: "pound", word: "£" },
    SymbolNameEntry { name: "and", aliases: "ampersand", word: "&" },
    SymbolNameEntry { name: "xiegang", aliases: "slash", word: "/" },
    SymbolNameEntry { name: "fanxiegang", aliases: "backslash", word: "\\" },
    SymbolNameEntry { name: "shuxian", aliases: "bar pipe", word: "|" },
    SymbolNameEntry { name: "zuojian", aliases: "leftarrow", word: "←" },
    SymbolNameEntry { name: "youjian", aliases: "rightarrow", word: "→" },
    SymbolNameEntry { name: "shuangxiang", aliases: "leftrightarrow", word: "↔" },
    SymbolNameEntry { name: "yi", aliases: "one", word: "一" },
    SymbolNameEntry { name: "er", aliases: "two", word: "二" },
    SymbolNameEntry { name: "san", aliases: "three", word: "三" },
    SymbolNameEntry { name: "si", aliases: "four", word: "四" },
    SymbolNameEntry { name: "wu", aliases: "five", word: "五" },
    SymbolNameEntry { name: "liu", aliases: "six", word: "六" },
    SymbolNameEntry { name: "qi", aliases: "seven", word: "七" },
    SymbolNameEntry { name: "ba", aliases: "eight", word: "八" },
    SymbolNameEntry { name: "jiu", aliases: "nine", word: "九" },
    SymbolNameEntry { name: "shi", aliases: "ten", word: "十" },
    SymbolNameEntry { name: "bai", aliases: "hundred", word: "百" },
    SymbolNameEntry { name: "qian", aliases: "thousand", word: "千" },
    SymbolNameEntry { name: "wan", aliases: "tenthousand", word: "万" },
    SymbolNameEntry { name: "mi", aliases: "meter", word: "m" },
    SymbolNameEntry { name: "gongjin", aliases: "kilogram", word: "kg" },
    SymbolNameEntry { name: "gongli", aliases: "kilometer", word: "km" },
    SymbolNameEntry { name: "miao", aliases: "second", word: "s" },
    SymbolNameEntry { name: "fen", aliases: "minute", word: "min" },
    SymbolNameEntry { name: "xiaoshi", aliases: "hour", word: "h" },
    SymbolNameEntry { name: "jiao", aliases: "angle", word: "∠" },
    SymbolNameEntry { name: "pingxing", aliases: "parallel", word: "∥" },
    SymbolNameEntry { name: "chuizhi", aliases: "perpendicular", word: "⊥" },
    SymbolNameEntry { name: "sanjiao", aliases: "triangle", word: "△" },
    SymbolNameEntry { name: "yuan", aliases: "circle", word: "○" },
    SymbolNameEntry { name: "zhengfang", aliases: "square", word: "□" },
    SymbolNameEntry { name: "lingxing", aliases: "diamond", word: "◇" },
    SymbolNameEntry { name: "dunhao", aliases: "enumeration", word: "、" },
    SymbolNameEntry { name: "juhao", aliases: "period", word: "。" },
    SymbolNameEntry { name: "douhao", aliases: "comma", word: "，" },
    SymbolNameEntry { name: "wenhao", aliases: "question", word: "？" },
    SymbolNameEntry { name: "gantan", aliases: "exclamation", word: "！" },
    SymbolNameEntry { name: "maohao", aliases: "colon", word: "：" },
    SymbolNameEntry { name: "fenhao", aliases: "semicolon", word: "；" },
    SymbolNameEntry { name: "shuangyin", aliases: "leftdoublequote", word: "“" },
    SymbolNameEntry { name: "shuangyin", aliases: "rightdoublequote", word: "”" },
    SymbolNameEntry { name: "danyin", aliases: "leftsinglequote", word: "‘" },
    SymbolNameEntry { name: "danyin", aliases: "rightsinglequote", word: "’" },
    SymbolNameEntry { name: "shu", aliases: "leftbooktitle", word: "《" },
    SymbolNameEntry { name: "shu", aliases: "rightbooktitle", word: "》" },
    SymbolNameEntry { name: "kuohao", aliases: "leftparen", word: "（" },
    SymbolNameEntry { name: "kuohao", aliases: "rightparen", word: "）" },
    SymbolNameEntry { name: "fangkuo", aliases: "leftbracket", word: "【" },
    SymbolNameEntry { name: "fangkuo", aliases: "rightbracket", word: "】" },
    SymbolNameEntry { name: "shenglue", aliases: "ellipsis", word: "……" },
    SymbolNameEntry { name: "pozhe", aliases: "emdash", word: "——" },
];

const DEFAULT_SYMBOLS: &[&str] = &[
    "alpha", "beta", "gamma", "delta", "pi", "cheng", "chu", "zhengfu", "wuqiong",
];

const CHINESE_DIGITS: [char; 10] = ['零', '一', '二', '三', '四', '五', '六', '七', '八', '九'];

const CIRCLED_NUMBERS: [&str; 21] = [
    "⓪", "①", "②", "③", "④", "⑤", "⑥", "⑦", "⑧", "⑨", "⑩",
    "⑪", "⑫", "⑬", "⑭", "⑮", "⑯", "⑰", "⑱", "⑲", "⑳",
];

const PRECOMPOSED_ROMAN: [&str; 12] = [
    "Ⅰ", "Ⅱ", "Ⅲ", "Ⅳ", "Ⅴ", "Ⅵ", "Ⅶ", "Ⅷ", "Ⅸ", "Ⅹ", "Ⅺ", "Ⅻ",
];

const ROMAN_VALUES: &[(u32, &str)] = &[
    (1000, "Ⅿ"),
    (900, "ⅭⅯ"),
    (500, "Ⅾ"),
    (400, "ⅭⅮ"),
    (100, "Ⅽ"),
    (90, "ⅩⅭ"),
    (50, "Ⅼ"),
    (40, "ⅩⅬ"),
    (10, "Ⅹ"),
    (9, "ⅠⅩ"),
    (5, "Ⅴ"),
    (4, "ⅠⅤ"),
    (1, "Ⅰ"),
];

const BOPOMOFO: [&str; 37] = [
    "ㄅ", "ㄆ", "ㄇ", "ㄈ", "ㄉ", "ㄊ", "ㄋ", "ㄌ", "ㄍ", "ㄎ",
    "ㄏ", "ㄐ", "ㄑ", "ㄒ", "ㄓ", "ㄔ", "ㄕ", "ㄖ", "ㄗ", "ㄘ",
    "ㄙ", "ㄚ", "ㄛ", "ㄜ", "ㄝ", "ㄞ", "ㄟ", "ㄠ", "ㄡ", "ㄢ",
    "ㄣ", "ㄤ", "ㄥ", "ㄦ", "ㄧ", "ㄨ", "ㄩ",
];

const INLINE_NUMBER_POSITIONS: [usize; 5] = [2, 4, 5, 7, 9];

fn matches_prefix(entry: &SymbolNameEntry, query: &str) -> bool {
    if entry.name.starts_with(query) {
        return true;
    }
    entry.aliases.split(' ').any(|alias| alias.starts_with(query))
}

fn exact_matches(entry: &SymbolNameEntry, query: &str) -> bool {
    if entry.name == query {
        return true;
    }
    entry.aliases.split(' ').any(|alias| alias == query)
}

fn chinese_two_digits(value: u32) -> String {
    if value < 10 {
        return CHINESE_DIGITS[value as usize].to_string();
    }
    let mut result = String::new();
    if value >= 20 {
        result.push(CHINESE_DIGITS[(value / 10) as usize]);
    }
    result.push('十');
    if !value.is_multiple_of(10) {
        result.push(CHINESE_DIGITS[(value % 10) as usize]);
    }
    result
}

fn chinese_three_digits(value: u32) -> String {
    let mut result = String::new();
    result.push(CHINESE_DIGITS[(value / 100) as usize]);
    result.push('百');
    let remainder = value % 100;
    if remainder == 0 {
        return result;
    }
    if remainder < 10 {
        result.push('零');
    }
    result.push_str(&chinese_two_digits(remainder));
    result
}

pub(crate) fn chinese_number(value: u32) -> String {
    if value == 0 {
        return "零".to_string();
    }
    if value == 10000 {
        return "一万".to_string();
    }
    if value < 100 {
        return chinese_two_digits(value);
    }
    if value < 1000 {
        return chinese_three_digits(value);
    }
    let mut result = String::new();
    result.push(CHINESE_DIGITS[(value / 1000) as usize]);
    result.push('千');
    let remainder = value % 1000;
    if remainder == 0 {
        return result;
    }
    if remainder < 100 {
        result.push('零');
        result.push_str(&chinese_two_digits(remainder));
    } else {
        result.push_str(&chinese_three_digits(remainder));
    }
    result
}

fn full_width_number(value: u32) -> String {
    value
        .to_string()
        .bytes()
        .map(|b| char::from_u32(u32::from(b - b'0') + 0xff10).unwrap_or('０'))
        .collect()
}

fn roman_number(mut value: u32) -> String {
    if (1..=12).contains(&value) {
        return PRECOMPOSED_ROMAN[(value - 1) as usize].to_string();
    }
    let mut result = String::new();
    for &(step, text) in ROMAN_VALUES {
        while value >= step {
            result.push_str(text);
            value -= step;
        }
    }
    result
}

fn number_candidates(value: u32, consumed: usize) -> Vec<Candidate> {
    let mut candidates = Vec::with_capacity(5);
    candidates.push(Candidate::new(value.to_string(), consumed));
    if value <= 20 {
        candidates.push(Candidate::new(CIRCLED_NUMBERS[value as usize], consumed));
    }
    if value > 0 {
        candidates.push(Candidate::new(roman_number(value), consumed));
    }
    candidates.push(Candidate::new(chinese_number(value), consumed));
    candidates.push(Candidate::new(full_width_number(value), consumed));
    candidates
}

fn category_for_entry(entry: &SymbolNameEntry) -> &'static str {
    match entry.name {
        "alpha" | "beta" | "gamma" | "delta" | "epsilon" | "zeta" | "eta" | "theta" | "iota"
        | "kappa" | "lambda" | "mu" | "nu" | "xi" | "omicron" | "pi" | "rho" | "sigma"
        | "sigmaf" | "tau" | "upsilon" | "phi" | "chi" | "psi" | "omega" => "zm",
        "jiao" | "pingxing" | "chuizhi" | "sanjiao" | "yuan" | "zhengfang" | "lingxing"
        | "du" => "jh",
        "cheng" | "chu" | "jia" | "jian" | "dengyu" | "budengyu" | "dayu" | "xiaoyu"
        | "yuedengyu" | "zhengfu" | "wuqiong" | "pingfang" | "lifang" | "kaifang" => "sx",
        "sheshi" | "huashi" | "baifen" | "qianfen" | "mi" | "gongjin" | "gongli" | "miao"
        | "fen" | "xiaoshi" => "dw",
        "yi" | "er" | "san" | "si" | "wu" | "liu" | "qi" | "ba" | "jiu" | "shi" | "bai"
        | "qian" | "wan" => "xh",
        "dunhao" | "juhao" | "douhao" | "wenhao" | "gantan" | "maohao" | "fenhao"
        | "shuangyin" | "danyin" | "shu" | "kuohao" | "fangkuo" | "shenglue" | "pozhe" => "bd",
        _ => "ts",
    }
}

fn number_name_value(name: &str) -> Option<u32> {
    match name {
        "yi" => Some(1),
        "er" => Some(2),
        "san" => Some(3),
        "si" => Some(4),
        "wu" => Some(5),
        "liu" => Some(6),
        "qi" => Some(7),
        "ba" => Some(8),
        "jiu" => Some(9),
        "shi" => Some(10),
        "shiyi" => Some(11),
        "shier" => Some(12),
        "ershi" => Some(20),
        "sanshi" => Some(30),
        "sishi" => Some(40),
        "wushi" => Some(50),
        "liushi" => Some(60),
        "qishi" => Some(70),
        "bashi" => Some(80),
        "jiushi" => Some(90),
        "bai" => Some(100),
        "qian" => Some(1000),
        "wan" => Some(10000),
        _ => None,
    }
}

pub(crate) fn parse_ascii_unsigned(text: &str) -> Option<u32> {
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse::<u32>().ok()
}

pub fn query_symbol_candidates(
    mode: SpecialInputMode,
    query: &str,
    consumed: usize,
) -> Vec<Candidate> {
    match mode {
        SpecialInputMode::Numbers => {
            if query.is_empty() {
                return number_candidates(1, consumed);
            }
            let Some(value) = parse_ascii_unsigned(query) else {
                return Vec::new();
            };
            if value > 10000 {
                return Vec::new();
            }
            number_candidates(value, consumed)
        }
        SpecialInputMode::Symbols => {
            if query.is_empty() {
                return NAME_TABLE
                    .iter()
                    .filter(|entry| DEFAULT_SYMBOLS.contains(&entry.name))
                    .map(|entry| Candidate::new(entry.word, consumed))
                    .collect();
            }
            NAME_TABLE
                .iter()
                .filter(|entry| matches_prefix(entry, query))
                .map(|entry| Candidate::new(entry.word, consumed))
                .collect()
        }
        SpecialInputMode::None => Vec::new(),
    }
}

pub fn query_symbol_category_candidates(category: &str, consumed: usize) -> Vec<Candidate> {
    let mut candidates = Vec::new();
    if category == "xh" {
        for value in 1..=10 {
            candidates.extend(number_candidates(value, consumed));
        }
    }
    for entry in NAME_TABLE {
        if category_for_entry(entry) == category {
            candidates.push(Candidate::new(entry.word, consumed));
        }
    }
    if category == "zm" {
        for symbol in BOPOMOFO {
            candidates.push(Candidate::new(symbol, consumed));
        }
    }
    candidates
}

pub fn merge_inline_symbol_candidates(
    raw_keys: &str,
    mut backend_candidates: Vec<Candidate>,
) -> Vec<Candidate> {
    if raw_keys.is_empty() {
        return backend_candidates;
    }
    let consumed = raw_keys.len();
    let number = number_name_value(raw_keys);
    let variants: Vec<Candidate> = if let Some(n) = number {
        let mut v = Vec::with_capacity(5);
        v.push(Candidate::new(chinese_number(n), consumed));
        if n <= 20 {
            v.push(Candidate::new(CIRCLED_NUMBERS[n as usize], consumed));
        }
        v.push(Candidate::new(roman_number(n), consumed));
        v.push(Candidate::new(n.to_string(), consumed));
        v.push(Candidate::new(full_width_number(n), consumed));
        v
    } else {
        NAME_TABLE
            .iter()
            .filter(|entry| exact_matches(entry, raw_keys))
            .map(|entry| Candidate::new(entry.word, consumed))
            .collect()
    };

    let mut insert = |position: usize, mut candidate: Candidate| {
        if backend_candidates.iter().any(|c| c.word == candidate.word) {
            return;
        }
        candidate.local = true;
        let idx = position.min(backend_candidates.len());
        backend_candidates.insert(idx, candidate);
    };

    if number.is_some() {
        for (idx, variant) in variants.into_iter().enumerate() {
            insert(INLINE_NUMBER_POSITIONS[idx], variant);
        }
    } else {
        for (idx, variant) in variants.into_iter().enumerate() {
            insert(2 + idx, variant);
        }
    }
    backend_candidates
}
