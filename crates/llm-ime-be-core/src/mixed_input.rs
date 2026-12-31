use indexmap::IndexSet;

use crate::dict::{Dict, SyllableLattice};
use crate::english::EnglishLexicon;
use crate::pinyin::{
    PinyinOptions, is_full_pinyin, is_pinyin_correctable, is_pinyin_prefix, is_pinyin_syllable,
    max_pinyin_syllable_len, pinyin_segmentations,
};

const PINYIN_LETTER: f64 = 1.0;
const PARTIAL_LETTER: f64 = 0.6;
const LITERAL_LETTER: f64 = 0.45;
const LITERAL_WORD_BONUS: f64 = 3.0;
const LITERAL_SHORT_WORD_BONUS: f64 = 1.0;
const LITERAL_SHORT_TERMINAL_WORD_BONUS: f64 = 2.5;
const LITERAL_PREFIX_BONUS: f64 = 0.3;
const LITERAL_UNKNOWN_PENALTY: f64 = 1.2;
const BOUNDARY_PENALTY: f64 = 1.5;
const STOLEN_LETTER_PENALTY: f64 = 2.0;
const MIN_KNOWN_NONTERMINAL_LEN: usize = 3;
const MIN_UNKNOWN_NONTERMINAL_LEN: usize = 4;
const MIN_TERMINAL_LEN: usize = 2;

/// Minimum Chinese phrase frequency required for a 2-letter jianpin to suppress
/// a short English word match (double gate).
pub const STRONG_CN_JIANPIN_FREQ: f64 = 200_000.0;

const SHORT_ENGLISH_WORDS: [&str; 30] = [
    "am", "an", "as", "at", "be", "by", "do", "go", "he", "hi", "id", "if", "in", "is", "it", "me",
    "my", "no", "of", "ok", "on", "or", "pc", "so", "to", "tv", "ui", "up", "us", "we",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MixedSegmentKind {
    Pinyin,
    English,
    Literal,
}

impl MixedSegmentKind {
    pub fn is_literal_like(self) -> bool {
        matches!(self, Self::English | Self::Literal)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MixedSegment {
    pub kind: MixedSegmentKind,
    pub text: String,
    pub start: usize,
    pub end: usize,
    pub syllables: Vec<String>,
    pub partial: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MixedSplitKind {
    Literal,
    Mixed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MixedSplit {
    pub kind: MixedSplitKind,
    pub keys: String,
    pub segments: Vec<MixedSegment>,
}

/// Returns true for the 30 high-frequency 2-letter English words eligible for whole-key
/// literal matching when gated by English context and the strong-Chinese-jianpin probe.
pub fn is_short_english_word(word: &str) -> bool {
    SHORT_ENGLISH_WORDS.binary_search(&word).is_ok()
}

/// True when the trailing text (after stripping trailing whitespace and ASCII/CJK punctuation)
/// ends with an ASCII letter.
pub fn ends_with_english_text(text: &str) -> bool {
    let mut chars: Vec<char> = text.chars().collect();
    while let Some(&ch) = chars.last() {
        let is_ws = ch.is_ascii_whitespace();
        let is_ascii_punct = matches!(
            ch,
            '.' | ',' | ';' | ':' | '!' | '?' | '"' | '\'' | ')' | ']' | '}'
        );
        let is_cjk_punct = matches!(
            ch,
            '…' | '·'
                | '“'
                | '”'
                | '‘'
                | '’'
                | '，'
                | '。'
                | '、'
                | '；'
                | '：'
                | '！'
                | '？'
                | '）'
                | '】'
                | '》'
                | '」'
                | '』'
        );
        if !is_ws && !is_ascii_punct && !is_cjk_punct {
            break;
        }
        chars.pop();
    }
    chars.last().is_some_and(char::is_ascii_alphabetic)
}

/// Default strong-Chinese-jianpin probe: returns true when `keys` maps via `pinyin_segmentations`
/// to a dictionary word of matching syllable count with frequency `>= STRONG_CN_JIANPIN_FREQ`.
pub fn has_strong_cn_jianpin(dict: &Dict, keys: &str, op: &PinyinOptions) -> bool {
    if dict.is_empty() || keys.is_empty() {
        return false;
    }
    let segs = pinyin_segmentations(keys, op);
    let Some(primary) = segs.first() else {
        return false;
    };
    if primary.groups.is_empty() {
        return false;
    }
    let mut base_syll = Vec::with_capacity(primary.groups.len());
    let mut lattice: SyllableLattice = Vec::with_capacity(primary.groups.len());
    let mut has_alt = false;
    for group in &primary.groups {
        if group.is_empty() || group[0].ind.is_empty() {
            return false;
        }
        base_syll.push(group[0].ind.clone());
        let mut set = IndexSet::new();
        for v in group {
            if !v.ind.is_empty() {
                set.insert(v.ind.clone());
            }
        }
        if set.len() > 1 {
            has_alt = true;
        }
        lattice.push(set);
    }
    let lat_ref = if has_alt { Some(&lattice) } else { None };
    dict.lookup_words(&base_syll, 16, lat_ref, None)
        .into_iter()
        .any(|entry| {
            entry.syllables.len() == primary.groups.len() && entry.freq >= STRONG_CN_JIANPIN_FREQ
        })
}

#[derive(Debug, Clone)]
struct DpNode {
    score: f64,
    prev: Option<usize>,
    start: usize,
    end: usize,
    text: String,
    syllables: Vec<String>,
    partial: bool,
    seg_count: i32,
    pinyin_letters: i32,
    run_letters: i32,
    run_from_start: bool,
}

fn is_better(arena: &[DpNode], current: Option<usize>, candidate: usize) -> bool {
    let Some(cur_idx) = current else {
        return true;
    };
    let a = &arena[cur_idx];
    let b = &arena[candidate];
    const EPS: f64 = 1e-9;
    if b.score > a.score + EPS {
        return true;
    }
    if b.score < a.score - EPS {
        return false;
    }
    if b.pinyin_letters != a.pinyin_letters {
        return b.pinyin_letters > a.pinyin_letters;
    }
    if b.seg_count != a.seg_count {
        return b.seg_count < a.seg_count;
    }
    false
}

fn looks_english(word: &str) -> bool {
    if word.len() < 4 || word.len() > 32 {
        return false;
    }
    let mut vowel = false;
    let mut consonant_run = 0usize;
    for b in word.bytes() {
        let is_vowel = matches!(b, b'a' | b'e' | b'i' | b'o' | b'u' | b'y');
        if is_vowel {
            vowel = true;
            consonant_run = 0;
        } else {
            consonant_run += 1;
            if consonant_run >= 5 {
                return false;
            }
        }
    }
    if !vowel {
        return false;
    }
    !is_pinyin_correctable(word)
}

fn literal_score(
    word: &str,
    english: &EnglishLexicon,
    terminal: bool,
    whole_input: bool,
    english_context: bool,
    strong_cn_probe: &impl Fn(&str) -> bool,
) -> Option<f64> {
    if word.len() < 2 {
        return None;
    }
    if is_full_pinyin(word) {
        return None;
    }
    if english.contains(word) {
        if word.len() <= 2 && whole_input {
            if !is_short_english_word(word) {
                if !english_context {
                    return None;
                }
            } else if !english_context || strong_cn_probe(word) {
                return None;
            }
        }
        let bonus = if word.len() <= 2 {
            if terminal {
                LITERAL_SHORT_TERMINAL_WORD_BONUS
            } else {
                LITERAL_SHORT_WORD_BONUS
            }
        } else {
            LITERAL_WORD_BONUS
        };
        return Some(word.len() as f64 * LITERAL_LETTER + bonus);
    }
    if word.len() >= 3 && english.has_prefix(word) {
        return Some(word.len() as f64 * LITERAL_LETTER + LITERAL_PREFIX_BONUS);
    }
    if !looks_english(word) {
        return None;
    }
    Some(word.len() as f64 * LITERAL_LETTER - LITERAL_UNKNOWN_PENALTY)
}

fn pinyin_start_positions(keys: &str) -> Vec<bool> {
    let n = keys.len();
    let max_len = max_pinyin_syllable_len();
    let mut ok = vec![false; n + 1];
    ok[n] = true;
    for i in 0..n {
        let mut full = false;
        let max_step = max_len.min(n - i);
        for len in 1..=max_step {
            if is_pinyin_syllable(&keys[i..i + len]) {
                full = true;
                break;
            }
        }
        ok[i] = full || is_pinyin_prefix(&keys[i..]);
    }
    ok
}

fn nodes_to_segments(nodes: &[&DpNode], keys: &str) -> Vec<MixedSegment> {
    let mut segments: Vec<MixedSegment> = Vec::new();
    for node in nodes {
        if !node.syllables.is_empty() {
            if let Some(last) = segments
                .last_mut()
                .filter(|l| l.kind == MixedSegmentKind::Pinyin && l.end == node.start)
            {
                last.syllables.extend(node.syllables.iter().cloned());
                last.text.push_str(&node.text);
                last.end = node.end;
                last.partial = node.partial;
                continue;
            }
            segments.push(MixedSegment {
                kind: MixedSegmentKind::Pinyin,
                text: keys[node.start..node.end].to_string(),
                start: node.start,
                end: node.end,
                syllables: node.syllables.clone(),
                partial: node.partial,
            });
        } else {
            segments.push(MixedSegment {
                kind: MixedSegmentKind::Literal,
                text: keys[node.start..node.end].to_string(),
                start: node.start,
                end: node.end,
                syllables: Vec::new(),
                partial: false,
            });
        }
    }
    segments
}

/// Splits `keys` into English literals and pinyin runs. Returns `None` when the input belongs
/// to the normal pinyin pipeline (full pinyin / jianpin / half pinyin / shuangpin / typo).
///
/// M33 camelCase: when `camel_case_english` is `true`, a key run mixing upper and lower case
/// within `[A-Za-z0-9]` is returned as a single `Literal` split preserving exact case
/// (`getUserName`, `GetUserName`, `XMLHttpRequest`, `myVar2`). All-upper runs (`XML`) and
/// `camel_case_english = false` fall through to the lowercase-only gate.
pub fn split_mixed_input(
    keys: &str,
    op: &PinyinOptions,
    camel_case_english: bool,
    _dict: &Dict,
    english: &EnglishLexicon,
    committed_tail: &str,
    strong_cn_probe: impl Fn(&str) -> bool,
) -> Option<MixedSplit> {
    if op.shuangpin || keys.len() < 2 {
        return None;
    }

    let english_context = ends_with_english_text(committed_tail);

    if camel_case_english {
        let mut has_upper = false;
        let mut has_lower = false;
        for b in keys.bytes() {
            if b.is_ascii_uppercase() {
                has_upper = true;
            } else if b.is_ascii_lowercase() {
                has_lower = true;
            }
        }
        if has_upper && has_lower {
            if !keys.bytes().all(|b| b.is_ascii_alphanumeric()) {
                return None;
            }
            return Some(MixedSplit {
                kind: MixedSplitKind::Literal,
                keys: keys.to_string(),
                segments: vec![MixedSegment {
                    kind: MixedSegmentKind::Literal,
                    text: keys.to_string(),
                    start: 0,
                    end: keys.len(),
                    syllables: Vec::new(),
                    partial: false,
                }],
            });
        }
    }

    if !keys.bytes().all(|b| b.is_ascii_lowercase()) {
        return None;
    }

    let n = keys.len();
    if is_full_pinyin(keys) {
        return None;
    }

    // Long prefix of an English word (`powershel -> powershell`) is English outright.
    if n >= 6 && !english.contains(keys) && english.has_prefix(keys) {
        return Some(MixedSplit {
            kind: MixedSplitKind::Literal,
            keys: keys.to_string(),
            segments: vec![MixedSegment {
                kind: MixedSegmentKind::Literal,
                text: keys.to_string(),
                start: 0,
                end: n,
                syllables: Vec::new(),
                partial: false,
            }],
        });
    }

    let max_len = max_pinyin_syllable_len();
    let pinyin_start = pinyin_start_positions(keys);
    let mut best: Vec<[Option<usize>; 2]> = vec![[None, None]; n + 1];
    let mut arena: Vec<DpNode> = Vec::with_capacity(n * 16);

    fn push_node(
        arena: &mut Vec<DpNode>,
        best: &mut [[Option<usize>; 2]],
        at: usize,
        kind: usize,
        node: DpNode,
    ) {
        let idx = arena.len();
        arena.push(node);
        if is_better(arena, best[at][kind], idx) {
            best[at][kind] = Some(idx);
        }
    }

    for len in 1..=max_len.min(n) {
        let syl = &keys[..len];
        if !is_pinyin_syllable(syl) {
            continue;
        }
        push_node(
            &mut arena,
            &mut best,
            len,
            0,
            DpNode {
                score: len as f64 * PINYIN_LETTER,
                prev: None,
                start: 0,
                end: len,
                text: syl.to_string(),
                syllables: vec![syl.to_string()],
                partial: false,
                seg_count: 1,
                pinyin_letters: len as i32,
                run_letters: len as i32,
                run_from_start: true,
            },
        );
    }

    for len in 2..=n {
        if !pinyin_start[len] {
            continue;
        }
        let word = &keys[..len];
        let Some(score) = literal_score(
            word,
            english,
            len == n,
            len == n,
            english_context,
            &strong_cn_probe,
        ) else {
            continue;
        };
        push_node(
            &mut arena,
            &mut best,
            len,
            1,
            DpNode {
                score,
                prev: None,
                start: 0,
                end: len,
                text: word.to_string(),
                syllables: Vec::new(),
                partial: false,
                seg_count: 1,
                pinyin_letters: 0,
                run_letters: 0,
                run_from_start: false,
            },
        );
    }

    if n <= max_len && is_pinyin_prefix(keys) {
        push_node(
            &mut arena,
            &mut best,
            n,
            0,
            DpNode {
                score: n as f64 * PARTIAL_LETTER,
                prev: None,
                start: 0,
                end: n,
                text: keys.to_string(),
                syllables: vec![keys.to_string()],
                partial: true,
                seg_count: 1,
                pinyin_letters: 0,
                run_letters: 0,
                run_from_start: true,
            },
        );
    }

    for i in 1..n {
        for kind in 0..2 {
            let Some(cur_idx) = best[i][kind] else {
                continue;
            };
            let cur_score = arena[cur_idx].score;
            let cur_seg_count = arena[cur_idx].seg_count;
            let cur_pinyin_letters = arena[cur_idx].pinyin_letters;
            let cur_run_letters = arena[cur_idx].run_letters;
            let cur_run_from_start = arena[cur_idx].run_from_start;
            let boundary = if kind == 1 { BOUNDARY_PENALTY } else { 0.0 };

            let max_step = max_len.min(n - i);
            for len in 1..=max_step {
                let syl = &keys[i..i + len];
                if !is_pinyin_syllable(syl) {
                    continue;
                }
                push_node(
                    &mut arena,
                    &mut best,
                    i + len,
                    0,
                    DpNode {
                        score: cur_score + len as f64 * PINYIN_LETTER - boundary,
                        prev: Some(cur_idx),
                        start: i,
                        end: i + len,
                        text: syl.to_string(),
                        syllables: vec![syl.to_string()],
                        partial: false,
                        seg_count: cur_seg_count + if kind == 1 { 1 } else { 0 },
                        pinyin_letters: cur_pinyin_letters + len as i32,
                        run_letters: if kind == 0 {
                            cur_run_letters + len as i32
                        } else {
                            len as i32
                        },
                        run_from_start: if kind == 0 { cur_run_from_start } else { false },
                    },
                );
            }

            if kind == 0 && (cur_run_from_start || cur_run_letters >= 4) {
                for j in (i + 2)..=n {
                    if !pinyin_start[j] {
                        continue;
                    }
                    let word = &keys[i..j];
                    let Some(score) = literal_score(
                        word,
                        english,
                        j == n,
                        false,
                        english_context,
                        &strong_cn_probe,
                    ) else {
                        continue;
                    };
                    let min_len = if j == n {
                        MIN_TERMINAL_LEN
                    } else if english.contains(word) {
                        MIN_KNOWN_NONTERMINAL_LEN
                    } else {
                        MIN_UNKNOWN_NONTERMINAL_LEN
                    };
                    if j - i < min_len {
                        continue;
                    }
                    let mut stolen_try =
                        String::with_capacity(arena[cur_idx].text.len() + 1);
                    stolen_try.push_str(&arena[cur_idx].text);
                    if let Some(first_ch) = word.chars().next() {
                        stolen_try.push(first_ch);
                    }
                    let stolen = if is_pinyin_syllable(&stolen_try) {
                        STOLEN_LETTER_PENALTY
                    } else {
                        0.0
                    };
                    push_node(
                        &mut arena,
                        &mut best,
                        j,
                        1,
                        DpNode {
                            score: cur_score + score - BOUNDARY_PENALTY - stolen,
                            prev: Some(cur_idx),
                            start: i,
                            end: j,
                            text: word.to_string(),
                            syllables: Vec::new(),
                            partial: false,
                            seg_count: cur_seg_count + 1,
                            pinyin_letters: cur_pinyin_letters,
                            run_letters: 0,
                            run_from_start: false,
                        },
                    );
                }
            }

            let rest = &keys[i..];
            if rest.len() <= max_len && is_pinyin_prefix(rest) {
                push_node(
                    &mut arena,
                    &mut best,
                    n,
                    0,
                    DpNode {
                        score: cur_score + rest.len() as f64 * PARTIAL_LETTER - boundary,
                        prev: Some(cur_idx),
                        start: i,
                        end: n,
                        text: rest.to_string(),
                        syllables: vec![rest.to_string()],
                        partial: true,
                        seg_count: cur_seg_count + if kind == 1 { 1 } else { 0 },
                        pinyin_letters: cur_pinyin_letters,
                        run_letters: if kind == 0 { cur_run_letters } else { 0 } + rest.len() as i32,
                        run_from_start: if kind == 0 { cur_run_from_start } else { false },
                    },
                );
            }
        }
    }

    let end_idx = match (best[n][0], best[n][1]) {
        (Some(p), Some(l)) => {
            if is_better(&arena, Some(p), l) {
                l
            } else {
                p
            }
        }
        (Some(p), None) => p,
        (None, Some(l)) => l,
        (None, None) => return None,
    };

    let mut nodes: Vec<&DpNode> = Vec::new();
    let mut cursor = Some(end_idx);
    while let Some(idx) = cursor {
        let node = &arena[idx];
        nodes.push(node);
        cursor = node.prev;
    }
    if nodes.is_empty() || nodes.last().is_none_or(|n| n.start != 0) {
        return None;
    }
    nodes.reverse();

    if !nodes.iter().any(|node| node.syllables.is_empty()) {
        return None;
    }

    let segments = nodes_to_segments(&nodes, keys);
    let has_literal = segments.iter().any(|s| s.kind.is_literal_like());
    let has_pinyin = segments.iter().any(|s| s.kind == MixedSegmentKind::Pinyin);
    if !has_literal {
        return None;
    }

    Some(MixedSplit {
        kind: if has_pinyin {
            MixedSplitKind::Mixed
        } else {
            MixedSplitKind::Literal
        },
        keys: keys.to_string(),
        segments,
    })
}
