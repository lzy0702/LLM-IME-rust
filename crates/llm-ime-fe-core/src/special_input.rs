use crate::input_state::{Candidate, SpecialInputMode};
use crate::symbol_table::{chinese_number, parse_ascii_unsigned, query_symbol_candidates};

#[derive(Debug, Clone, Copy)]
struct TextEntry {
    pattern: &'static str,
    word: &'static str,
}

const STROKE_TABLE: &[TextEntry] = &[
    TextEntry { pattern: "h", word: "一" },
    TextEntry { pattern: "s", word: "丨" },
    TextEntry { pattern: "p", word: "丿" },
    TextEntry { pattern: "n", word: "丶" },
    TextEntry { pattern: "z", word: "乙" },
    TextEntry { pattern: "d", word: "丶" },
    TextEntry { pattern: "hh", word: "二" },
    TextEntry { pattern: "hhh", word: "三" },
    TextEntry { pattern: "hs", word: "十" },
    TextEntry { pattern: "hsh", word: "扌" },
    TextEntry { pattern: "hhs", word: "王" },
    TextEntry { pattern: "hshs", word: "土" },
    TextEntry { pattern: "hss", word: "干" },
    TextEntry { pattern: "hsp", word: "小" },
    TextEntry { pattern: "hspn", word: "木" },
    TextEntry { pattern: "spnp", word: "少" },
    TextEntry { pattern: "pn", word: "人" },
    TextEntry { pattern: "pz", word: "刀" },
    TextEntry { pattern: "ph", word: "卜" },
    TextEntry { pattern: "hhhp", word: "川" },
    TextEntry { pattern: "hspnp", word: "米" },
    TextEntry { pattern: "hshpn", word: "未" },
    TextEntry { pattern: "hshps", word: "本" },
];

const SPLIT_TABLE: &[TextEntry] = &[
    TextEntry { pattern: "yuxia", word: "雫" },
    TextEntry { pattern: "youyouyouyou", word: "叕" },
    TextEntry { pattern: "sen", word: "森" },
    TextEntry { pattern: "mumu", word: "林" },
    TextEntry { pattern: "mumumu", word: "森" },
    TextEntry { pattern: "riyue", word: "明" },
    TextEntry { pattern: "koukou", word: "吕" },
    TextEntry { pattern: "koukoukou", word: "品" },
    TextEntry { pattern: "huohuo", word: "炎" },
    TextEntry { pattern: "huohuohuo", word: "焱" },
    TextEntry { pattern: "renren", word: "从" },
    TextEntry { pattern: "renrenren", word: "众" },
    TextEntry { pattern: "riri", word: "昌" },
    TextEntry { pattern: "ririri", word: "晶" },
    TextEntry { pattern: "yueyue", word: "朋" },
    TextEntry { pattern: "tutu", word: "圭" },
    TextEntry { pattern: "tututu", word: "垚" },
    TextEntry { pattern: "mu", word: "木" },
    TextEntry { pattern: "huo", word: "火" },
    TextEntry { pattern: "shui", word: "水" },
    TextEntry { pattern: "ren", word: "人" },
    TextEntry { pattern: "kou", word: "口" },
    TextEntry { pattern: "ri", word: "日" },
    TextEntry { pattern: "yue", word: "月" },
    TextEntry { pattern: "tian", word: "田" },
    TextEntry { pattern: "tu", word: "土" },
    TextEntry { pattern: "jin", word: "金" },
    TextEntry { pattern: "shuishui", word: "沝" },
    TextEntry { pattern: "shuishuishui", word: "淼" },
];

const MIXED_TABLE: &[TextEntry] = &[
    TextEntry { pattern: "louphpn", word: "数" },
    TextEntry { pattern: "pnyun", word: "会" },
    TextEntry { pattern: "pntian", word: "合" },
    TextEntry { pattern: "pnren", word: "以" },
    TextEntry { pattern: "hshyun", word: "运" },
    TextEntry { pattern: "pnyue", word: "脍" },
];

const FINANCIAL_DIGITS: [char; 10] = ['零', '壹', '贰', '叁', '肆', '伍', '陆', '柒', '捌', '玖'];
const COMMON_DIGITS: [char; 10] = ['零', '一', '二', '三', '四', '五', '六', '七', '八', '九'];
const COLLOQUIAL_DIGITS: [char; 10] = ['〇', '一', '二', '三', '四', '五', '六', '七', '八', '九'];

const SYMBOL_CATEGORIES: &[&str] = &["dw", "xh", "ts", "bd", "sx", "jh", "zm"];
const MAX_GBK_UTF16_UNITS: usize = 16;

fn local_candidate(word: impl Into<String>, consumed: usize, informational: bool) -> Candidate {
    Candidate {
        word: word.into(),
        consumed_keys: consumed,
        local: true,
        informational,
    }
}

fn hints(mode: SpecialInputMode, consumed: usize) -> Vec<Candidate> {
    if mode == SpecialInputMode::Symbols {
        vec![local_candidate(
            "U模式输入。支持笔画（h/横，s/竖，p/撇，n/捺，z/折）、拆分（水+水+水=>淼）、笔画拆分混合输入，以及符号（uudw：单位，uuxh：序号，uuts：特殊，uubd：标点，uusx：数学，uujh：几何，uuzm：字母）输入。",
            consumed,
            true,
        )]
    } else {
        vec![local_candidate(
            "V模式输入。支持多种格式的数字（v123：一百二十三）、日期（v2016.8.8：2016年8月8日）、时间（v12:34：十二时三十四分）以及公式（v1+2：3）等的输入。",
            consumed,
            true,
        )]
    }
}

fn symbol_category_hint(consumed: usize) -> Vec<Candidate> {
    vec![local_candidate(
        "U模式输入。支持符号（uudw：单位，uuxh：序号，uuts：特殊，uubd：标点，uusx：数学，uujh：几何，uuzm：字母）输入。",
        consumed,
        true,
    )]
}

fn normalize_query(query: &str) -> String {
    query.chars().filter(|&ch| ch != '\'').collect()
}

fn lookup(table: &[TextEntry], query: &str, consumed: usize) -> Vec<Candidate> {
    table
        .iter()
        .filter(|entry| entry.pattern == query)
        .map(|entry| local_candidate(entry.word, consumed, false))
        .collect()
}

fn is_stroke(ch: u8) -> bool {
    matches!(ch, b'h' | b's' | b'p' | b'n' | b'z' | b'd')
}

fn is_stroke_sequence(query: &str) -> bool {
    !query.is_empty() && query.bytes().all(is_stroke)
}

fn has_mixed_segments(query: &str) -> bool {
    let mut strokes = false;
    let mut pinyin = false;
    for b in query.bytes() {
        if is_stroke(b) {
            strokes = true;
        } else {
            pinyin = true;
        }
    }
    strokes && pinyin
}

fn query_u(query: &str, consumed: usize) -> Vec<Candidate> {
    if query.is_empty() {
        return hints(SpecialInputMode::Symbols, consumed);
    }
    if query == "u" {
        return symbol_category_hint(consumed);
    }
    if let Some(category) = query.strip_prefix('u')
        && SYMBOL_CATEGORIES.contains(&category)
    {
        return crate::symbol_table::query_symbol_category_candidates(category, consumed)
            .into_iter()
            .map(|mut c| {
                c.local = true;
                c
            })
            .collect();
    }
    let normalized = normalize_query(query);
    if is_stroke_sequence(&normalized) {
        let strokes = lookup(STROKE_TABLE, &normalized, consumed);
        if !strokes.is_empty() {
            return strokes;
        }
    } else if has_mixed_segments(&normalized) {
        let mixed = lookup(MIXED_TABLE, &normalized, consumed);
        if !mixed.is_empty() {
            return mixed;
        }
    }
    let splits = lookup(SPLIT_TABLE, &normalized, consumed);
    if !splits.is_empty() {
        return splits;
    }
    // UX fix #2: fall back to NAME_TABLE lookup via query_symbol_candidates.
    query_symbol_candidates(SpecialInputMode::Symbols, &normalized, consumed)
        .into_iter()
        .map(|mut c| {
            c.local = true;
            c
        })
        .collect()
}

fn financial_two_digits(value: u32) -> String {
    if value < 10 {
        return FINANCIAL_DIGITS[value as usize].to_string();
    }
    let mut result = String::new();
    if value >= 20 {
        result.push(FINANCIAL_DIGITS[(value / 10) as usize]);
    }
    result.push('拾');
    if !value.is_multiple_of(10) {
        result.push(FINANCIAL_DIGITS[(value % 10) as usize]);
    }
    result
}

fn financial_three_digits(value: u32) -> String {
    let mut result = String::new();
    result.push(FINANCIAL_DIGITS[(value / 100) as usize]);
    result.push('佰');
    let remainder = value % 100;
    if remainder == 0 {
        return result;
    }
    if remainder < 10 {
        result.push('零');
    }
    result.push_str(&financial_two_digits(remainder));
    result
}

fn financial_number(value: u32) -> String {
    if value == 0 {
        return "零".to_string();
    }
    if value == 10000 {
        return "壹万".to_string();
    }
    if value < 100 {
        return financial_two_digits(value);
    }
    if value < 1000 {
        return financial_three_digits(value);
    }
    let mut result = String::new();
    result.push(FINANCIAL_DIGITS[(value / 1000) as usize]);
    result.push('仟');
    let remainder = value % 1000;
    if remainder == 0 {
        return result;
    }
    if remainder < 100 {
        result.push('零');
        result.push_str(&financial_two_digits(remainder));
    } else {
        result.push_str(&financial_three_digits(remainder));
    }
    result
}

fn colloquial_number(value: u32) -> String {
    value
        .to_string()
        .bytes()
        .map(|b| COLLOQUIAL_DIGITS[(b - b'0') as usize])
        .collect()
}

fn number_variants(value: u32, consumed: usize) -> Vec<Candidate> {
    let base = query_symbol_candidates(SpecialInputMode::Numbers, &value.to_string(), consumed);
    let mut result = Vec::with_capacity(9);
    result.push(local_candidate(colloquial_number(value), consumed, false));
    result.push(local_candidate(financial_number(value), consumed, false));
    let mut roman_index = 1;
    if value <= 20 {
        roman_index += 1;
    }
    if value > 0
        && let Some(roman) = base.get(roman_index)
    {
        result.push(local_candidate(roman.word.clone(), consumed, false));
    }
    let chinese_index = roman_index + usize::from(value > 0);
    let formal = base
        .get(chinese_index)
        .map(|c| c.word.clone())
        .unwrap_or_else(|| colloquial_number(value));
    result.push(local_candidate(format!("{formal}元"), consumed, false));
    result.push(local_candidate(
        format!("{}元", financial_number(value)),
        consumed,
        false,
    ));
    result.push(local_candidate(formal, consumed, false));
    if let Some(first) = base.first() {
        result.push(local_candidate(first.word.clone(), consumed, false));
    }
    if value <= 20
        && let Some(circled) = base.get(1)
    {
        result.push(local_candidate(circled.word.clone(), consumed, false));
    }
    if let Some(last) = base.last() {
        result.push(local_candidate(last.word.clone(), consumed, false));
    }
    result
}

fn decimal_amount(whole: u32, fraction: &str, financial: bool) -> String {
    let digits = if financial {
        &FINANCIAL_DIGITS
    } else {
        &COMMON_DIGITS
    };
    let mut result = if financial {
        financial_number(whole)
    } else {
        chinese_number(whole)
    };
    result.push('元');
    let bytes = fraction.as_bytes();
    if let Some(&b) = bytes.first() {
        result.push(digits[(b - b'0') as usize]);
        result.push('角');
    }
    if let Some(&b) = bytes.get(1) {
        result.push(digits[(b - b'0') as usize]);
        result.push('分');
    }
    if let Some(&b) = bytes.get(2) {
        result.push(digits[(b - b'0') as usize]);
        result.push('厘');
    }
    result
}

fn all_digits(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit())
}

fn date_candidates(query: &str, consumed: usize) -> Vec<Candidate> {
    let Some(first) = query.find('.') else {
        return Vec::new();
    };
    let left = &query[..first];
    let rest = &query[first + 1..];
    let (middle, right, two_parts) = match rest.find('.') {
        Some(second) => (&rest[..second], &rest[second + 1..], false),
        None => (rest, "", true),
    };
    if !all_digits(left) || !all_digits(middle) || (!two_parts && !all_digits(right)) || left.len() >= 5 {
        return Vec::new();
    }
    let (Some(first_num), Some(second_num)) = (parse_ascii_unsigned(left), parse_ascii_unsigned(middle))
    else {
        return Vec::new();
    };
    if two_parts {
        let mut result = vec![
            local_candidate(decimal_amount(first_num, middle, false), consumed, false),
            local_candidate(decimal_amount(first_num, middle, true), consumed, false),
        ];
        if left.len() == 4 {
            result.push(local_candidate(format!("{left}年{second_num}月"), consumed, false));
        } else {
            result.push(local_candidate(format!("{first_num}月{second_num}日"), consumed, false));
            result.push(local_candidate(format!("{first_num}月{second_num}号"), consumed, false));
        }
        return result;
    }
    if left.len() != 2 && left.len() != 4 {
        return Vec::new();
    }
    let Some(day) = parse_ascii_unsigned(right) else {
        return Vec::new();
    };
    let year = if left.len() == 2 {
        format!("20{left}")
    } else {
        left.to_string()
    };
    vec![
        local_candidate(format!("{year}年{second_num}月{day}日"), consumed, false),
        local_candidate(format!("{year}/{middle}/{right}"), consumed, false),
    ]
}

fn time_candidates(query: &str, consumed: usize) -> Vec<Candidate> {
    let Some(first) = query.find(':') else {
        return Vec::new();
    };
    let hour = &query[..first];
    let rest = &query[first + 1..];
    let (minute, seconds_opt) = match rest.find(':') {
        Some(second) => (&rest[..second], Some(&rest[second + 1..])),
        None => (rest, None),
    };
    let (Some(hour_val), Some(minute_val)) = (parse_ascii_unsigned(hour), parse_ascii_unsigned(minute))
    else {
        return Vec::new();
    };
    let mut text = format!("{}时{}分", chinese_number(hour_val), chinese_number(minute_val));
    if let Some(seconds) = seconds_opt {
        let Some(second_val) = parse_ascii_unsigned(seconds) else {
            return Vec::new();
        };
        text.push_str(&format!("{}秒", chinese_number(second_val)));
    }
    vec![local_candidate(text, consumed, false)]
}

struct ExpressionParser<'a> {
    input: &'a [u8],
    pos: usize,
    valid: bool,
}

impl<'a> ExpressionParser<'a> {
    fn new(input: &'a str) -> Self {
        Self {
            input: input.as_bytes(),
            pos: 0,
            valid: true,
        }
    }

    fn parse(mut self) -> Option<f64> {
        let value = self.expression();
        self.skip();
        if !self.valid || self.pos != self.input.len() || !value.is_finite() {
            return None;
        }
        Some(value)
    }

    fn skip(&mut self) {
        while self.pos < self.input.len() && self.input[self.pos] == b' ' {
            self.pos += 1;
        }
    }

    fn consume(&mut self, expected: u8) -> bool {
        self.skip();
        if self.pos >= self.input.len() || self.input[self.pos] != expected {
            return false;
        }
        self.pos += 1;
        true
    }

    fn expression(&mut self) -> f64 {
        let mut value = self.term();
        loop {
            if self.consume(b'+') {
                value += self.term();
            } else if self.consume(b'-') {
                value -= self.term();
            } else {
                return value;
            }
        }
    }

    fn term(&mut self) -> f64 {
        let mut value = self.power();
        loop {
            if self.consume(b'*') {
                value *= self.power();
            } else if self.consume(b'/') {
                let divisor = self.power();
                if divisor == 0.0 {
                    self.valid = false;
                    return 0.0;
                }
                value /= divisor;
            } else {
                return value;
            }
        }
    }

    fn power(&mut self) -> f64 {
        let value = self.unary();
        if self.consume(b'^') {
            value.powf(self.power())
        } else {
            value
        }
    }

    fn unary(&mut self) -> f64 {
        if self.consume(b'+') {
            self.unary()
        } else if self.consume(b'-') {
            -self.unary()
        } else {
            self.postfix()
        }
    }

    fn postfix(&mut self) -> f64 {
        let mut value = self.primary();
        while self.consume(b'!') {
            if !(0.0..=20.0).contains(&value) || value.floor() != value {
                self.valid = false;
                return 0.0;
            }
            let n = value as u32;
            let mut factorial = 1.0_f64;
            for k in 2..=n {
                factorial *= f64::from(k);
            }
            value = factorial;
        }
        value
    }

    fn primary(&mut self) -> f64 {
        self.skip();
        if self.consume(b'(') {
            let value = self.expression();
            if !self.consume(b')') {
                self.valid = false;
            }
            return value;
        }
        if self.pos < self.input.len() && self.input[self.pos].is_ascii_lowercase() {
            let start = self.pos;
            while self.pos < self.input.len() && self.input[self.pos].is_ascii_lowercase() {
                self.pos += 1;
            }
            let function = &self.input[start..self.pos];
            if !self.consume(b'(') {
                self.valid = false;
                return 0.0;
            }
            let value = self.expression();
            if !self.consume(b')') {
                self.valid = false;
                return 0.0;
            }
            return match function {
                b"sin" => value.sin(),
                b"cos" => value.cos(),
                b"tan" => value.tan(),
                b"sqrt" => {
                    if value < 0.0 {
                        self.valid = false;
                        0.0
                    } else {
                        value.sqrt()
                    }
                }
                b"abs" => value.abs(),
                b"exp" => value.exp(),
                b"log" => {
                    if value <= 0.0 {
                        self.valid = false;
                        0.0
                    } else {
                        value.ln()
                    }
                }
                _ => {
                    self.valid = false;
                    0.0
                }
            };
        }
        let start = self.pos;
        let mut dot = false;
        while self.pos < self.input.len()
            && (self.input[self.pos].is_ascii_digit() || self.input[self.pos] == b'.')
        {
            if self.input[self.pos] == b'.' {
                if dot {
                    self.valid = false;
                    return 0.0;
                }
                dot = true;
            }
            self.pos += 1;
        }
        if start == self.pos {
            self.valid = false;
            return 0.0;
        }
        let Ok(number) = std::str::from_utf8(&self.input[start..self.pos]) else {
            self.valid = false;
            return 0.0;
        };
        match number.parse::<f64>() {
            Ok(value) => value,
            Err(_) => {
                self.valid = false;
                0.0
            }
        }
    }
}

/// Formats a floating-point result with 12 significant digits, matching C++
/// `std::setprecision(12)` default floatfield while trimming trailing `'0'` and
/// `'.'` **only** on the mantissa before `'e'`/`'E'`.
fn format_result(value: f64) -> String {
    if value == 0.0 {
        return "0".to_string();
    }
    let sci = format!("{value:.11e}");
    let Some(exp_idx) = sci.find(['e', 'E']) else {
        return sci;
    };
    let Ok(exp) = sci[exp_idx + 1..].parse::<i32>() else {
        return sci;
    };
    let raw = if (-4..12).contains(&exp) {
        let frac_digits = (11 - exp).max(0) as usize;
        format!("{value:.frac_digits$}")
    } else {
        let mantissa = &sci[..exp_idx];
        format!("{mantissa}e{exp:+03}")
    };

    let (mantissa, exponent) = match raw.find(['e', 'E']) {
        Some(idx) => (&raw[..idx], &raw[idx..]),
        None => (raw.as_str(), ""),
    };
    let trimmed = if mantissa.contains('.') {
        mantissa.trim_end_matches('0').trim_end_matches('.')
    } else {
        mantissa
    };
    format!("{trimmed}{exponent}")
}

fn has_math_syntax(query: &str) -> bool {
    query.bytes().any(|b| {
        matches!(b, b'+' | b'-' | b'*' | b'/' | b'^' | b'!' | b'(' | b')') || b.is_ascii_lowercase()
    })
}

fn math_candidates(query: &str, consumed: usize) -> Vec<Candidate> {
    ExpressionParser::new(query)
        .parse()
        .map(|value| vec![local_candidate(format_result(value), consumed, false)])
        .unwrap_or_default()
}

fn parse_hex(text: &str) -> Option<u32> {
    if text.is_empty() || text.len() > 6 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u32::from_str_radix(text, 16).ok()
}

fn encoding_candidates(query: &str, consumed: usize) -> Vec<Candidate> {
    if query.len() <= 2 {
        return Vec::new();
    }
    let (kind, hex) = query.split_at(2);
    if kind == "uc" {
        let Some(codepoint) = parse_hex(hex) else {
            return Vec::new();
        };
        let Some(ch) = char::from_u32(codepoint) else {
            return Vec::new();
        };
        return vec![local_candidate(ch.to_string(), consumed, false)];
    }
    if kind == "gb" {
        if !hex.len().is_multiple_of(2) {
            return Vec::new();
        }
        let mut bytes = Vec::with_capacity(hex.len() / 2);
        for chunk in hex.as_bytes().as_chunks::<2>().0 {
            let Ok(slice) = std::str::from_utf8(chunk) else {
                return Vec::new();
            };
            let Some(byte) = parse_hex(slice) else {
                return Vec::new();
            };
            bytes.push(byte as u8);
        }
        let Some(decoded) =
            encoding_rs::GBK.decode_without_bom_handling_and_without_replacement(&bytes)
        else {
            return Vec::new();
        };
        let utf16_len = decoded.encode_utf16().count();
        if utf16_len == 0 || utf16_len > MAX_GBK_UTF16_UNITS {
            return Vec::new();
        }
        return vec![local_candidate(decoded.into_owned(), consumed, false)];
    }
    Vec::new()
}

pub fn query_advanced_special_candidates(
    mode: SpecialInputMode,
    query: &str,
    consumed_keys: usize,
) -> Vec<Candidate> {
    match mode {
        SpecialInputMode::Symbols => query_u(query, consumed_keys),
        SpecialInputMode::Numbers => {
            if query.is_empty() {
                return hints(mode, consumed_keys);
            }
            let encoded = encoding_candidates(query, consumed_keys);
            if !encoded.is_empty() {
                return encoded;
            }
            if query.contains('.') {
                return date_candidates(query, consumed_keys);
            }
            if query.contains(':') {
                return time_candidates(query, consumed_keys);
            }
            if has_math_syntax(query) {
                let calculated = math_candidates(query, consumed_keys);
                if !calculated.is_empty() {
                    return calculated;
                }
            }
            if let Some(value) = parse_ascii_unsigned(query)
                && value <= 10000
            {
                return number_variants(value, consumed_keys);
            }
            Vec::new()
        }
        SpecialInputMode::None => Vec::new(),
    }
}
