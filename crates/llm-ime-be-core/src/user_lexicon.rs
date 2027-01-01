use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::path::Path;
use std::sync::OnceLock;

use indexmap::IndexSet;
use serde_json::Value;

use crate::char_index::CharIndex;
use crate::dict::{Dict, SyllableLattice};
use crate::pinyin::{PinyinOptions, pinyin_segmentations};

pub const STACK_B_MAX: f64 = 0.5;
pub const STACK_C_MAX: u32 = 100;
pub const NGRAM_B_NG: f64 = 0.05;
pub const NGRAM_MAX_CTX_CHARS: usize = 3;
pub const NGRAM_MAX_PER_CTX: usize = 8;
pub const NGRAM_MAX_PAIRS: usize = 4096;
pub const MAX_WORD_COUNT: usize = 16_384;
pub const PROMPT_MIN_COUNT: u32 = 3;
pub const PROMPT_HIGH_FREQ_HOMOPHONE_THRESHOLD: f64 = 500_000.0;
pub const PROMPT_HIGH_FREQ_MIN_COUNT: u32 = 8;

/// Trait implemented by candidate types that support `UserLexicon::apply_ngram_boost`.
pub trait BoostableCandidate {
    fn candidate_word(&self) -> &str;
    fn candidate_score_mut(&mut self) -> &mut f64;
}

/// 2..=8 characters (ASCII alphanumeric or non-ASCII), trimmed of ASCII whitespace.
pub fn normalize_learned_word(text: &str) -> Option<String> {
    let word = text.trim_matches(|c| matches!(c, ' ' | '\t' | '\r' | '\n'));
    let mut len = 0usize;
    for ch in word.chars() {
        let ascii_alnum = ch.is_ascii_alphanumeric();
        let non_ascii = (ch as u32) >= 0x80;
        if !ascii_alnum && !non_ascii {
            return None;
        }
        len += 1;
    }
    if (2..=8).contains(&len) {
        Some(word.to_string())
    } else {
        None
    }
}

fn valid_learned_next(s: &str) -> bool {
    let mut len = 0usize;
    for ch in s.chars() {
        if ch.is_ascii() && !ch.is_ascii_alphanumeric() {
            return false;
        }
        len += 1;
    }
    (2..=8).contains(&len)
}

fn utf8_suffix(s: &str, n: usize) -> Option<String> {
    if n == 0 {
        return None;
    }
    let total = s.chars().count();
    if total < n {
        return None;
    }
    let start_byte = s
        .char_indices()
        .nth(total - n)
        .map(|(i, _)| i)
        .unwrap_or(0);
    Some(s[start_byte..].to_string())
}

fn evicts_before(
    a_count: u32,
    a_use: u64,
    a_word: &str,
    b_count: u32,
    b_use: u64,
    b_word: &str,
) -> Ordering {
    a_count
        .cmp(&b_count)
        .then_with(|| a_use.cmp(&b_use))
        .then_with(|| a_word.as_bytes().cmp(b_word.as_bytes()))
}

/// Lexicographic comparison of the virtual keys `a_ctx + '\x01' + a_next` and
/// `b_ctx + '\x01' + b_next` without allocating either string.
fn compare_joined_key(a_ctx: &str, a_next: &str, b_ctx: &str, b_next: &str) -> Ordering {
    let a_iter = a_ctx
        .bytes()
        .chain(std::iter::once(0x01))
        .chain(a_next.bytes());
    let b_iter = b_ctx
        .bytes()
        .chain(std::iter::once(0x01))
        .chain(b_next.bytes());
    a_iter.cmp(b_iter)
}

fn ngram_pair_count(ngrams: &HashMap<String, HashMap<String, u32>>) -> usize {
    ngrams.values().map(HashMap::len).sum()
}

fn shadows_high_freq_static_word(word: &str, dict: &Dict, ci: &CharIndex) -> bool {
    if dict.is_empty() {
        return false;
    }
    let readings = ci.trans(word);
    if readings.len() < 2 || readings.iter().any(Vec::is_empty) {
        return false;
    }
    let fuzzy_op = PinyinOptions {
        fuzzy: true,
        jianpin: false,
        auto_correct: false,
        shuangpin: false,
    };
    let primary: Vec<String> = readings.iter().map(|g| g[0].clone()).collect();
    let mut lattice: SyllableLattice = Vec::with_capacity(readings.len());
    let mut has_alt = false;
    for group in &readings {
        let mut set = IndexSet::new();
        for py in group {
            set.insert(py.clone());
            for seg in pinyin_segmentations(py, &fuzzy_op) {
                if seg.groups.len() == 1 {
                    for alt in &seg.groups[0] {
                        if !alt.ind.is_empty() {
                            set.insert(alt.ind.clone());
                        }
                    }
                }
            }
        }
        if set.len() > 1 {
            has_alt = true;
        }
        lattice.push(set);
    }
    let lattice_opt = if has_alt { Some(&lattice) } else { None };
    let hits = dict.lookup_words(&primary, usize::MAX, lattice_opt, None);
    hits.iter().any(|entry| {
        entry.syllables.len() == readings.len()
            && entry.freq >= PROMPT_HIGH_FREQ_HOMOPHONE_THRESHOLD
    })
}

fn write_json_string(out: &mut String, s: &str) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\x08' => out.push_str("\\b"),
            '\x0C' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                use std::fmt::Write;
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserWordHit<'a> {
    pub word: &'a str,
    pub count: u32,
    pub readings: &'a [Vec<String>],
}

#[derive(Debug, Clone, Default)]
pub struct PersistSnapshot {
    pub v2_enabled: bool,
    pub counts: HashMap<String, u32>,
    pub ngrams: HashMap<String, HashMap<String, u32>>,
    pub static_words: HashSet<String>,
}

#[derive(Debug)]
struct IndexCache {
    word_meta: HashMap<String, Vec<Vec<String>>>,
    by_first_syllable: HashMap<String, Vec<String>>,
}

/// Learned user-word store (`user-words.json`) plus v2 conditional n-gram table.
#[derive(Debug)]
pub struct UserLexicon {
    v2_enabled: bool,
    counts: HashMap<String, u32>,
    ngrams: HashMap<String, HashMap<String, u32>>,
    last_use: HashMap<String, u64>,
    use_clock: u64,
    index: OnceLock<IndexCache>,
}

impl UserLexicon {
    pub fn new(v2_enabled: bool) -> Self {
        Self {
            v2_enabled,
            counts: HashMap::new(),
            ngrams: HashMap::new(),
            last_use: HashMap::new(),
            use_clock: 0,
            index: OnceLock::new(),
        }
    }

    pub fn v2_enabled(&self) -> bool {
        self.v2_enabled
    }

    pub fn counts(&self) -> &HashMap<String, u32> {
        &self.counts
    }

    pub fn counts_mut(&mut self) -> &mut HashMap<String, u32> {
        self.index = OnceLock::new();
        &mut self.counts
    }

    pub fn ngrams(&self) -> &HashMap<String, HashMap<String, u32>> {
        &self.ngrams
    }

    pub fn ngrams_mut(&mut self) -> &mut HashMap<String, HashMap<String, u32>> {
        &mut self.ngrams
    }

    pub fn last_use(&self) -> &HashMap<String, u64> {
        &self.last_use
    }

    pub fn last_use_mut(&mut self) -> &mut HashMap<String, u64> {
        &mut self.last_use
    }

    #[inline]
    pub fn stack_delta(count: u32) -> f64 {
        if count == 0 {
            return 0.0;
        }
        let ratio = (1.0 + count as f64).log10() / (1.0 + STACK_C_MAX as f64).log10();
        STACK_B_MAX * 1.0_f64.min(ratio)
    }

    #[inline]
    pub fn ngram_confidence(count: u32) -> f64 {
        1.0_f64.min((1.0 + count as f64).log10() / 2.0)
    }

    #[inline]
    pub fn overlay_delta(overlay: Option<&Self>, word: &str) -> f64 {
        let Some(ov) = overlay else {
            return 0.0;
        };
        if !ov.v2_enabled {
            return 0.0;
        }
        ov.counts
            .get(word)
            .copied()
            .map(Self::stack_delta)
            .unwrap_or(0.0)
    }

    pub fn build_prompt_words(&self, dict: &Dict, cap: usize) -> Vec<String> {
        let mut sorted: Vec<(&str, u32)> = self
            .counts
            .iter()
            .map(|(w, &c)| (w.as_str(), c))
            .collect();
        sorted.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.as_bytes().cmp(b.0.as_bytes())));
        let mut out = Vec::new();
        for (word, _) in sorted {
            if self.v2_enabled && dict.contains_word(word) {
                continue;
            }
            out.push(word.to_string());
            if out.len() >= cap {
                break;
            }
        }
        out
    }

    /// Clean system-prompt word projection (Phase B / Prompt P2-P3):
    /// - When `v2_enabled == false`, preserves legacy `build_prompt_words(dict, cap)` behavior.
    /// - When `v2_enabled == true`, excludes static dictionary words, requires `count >= 3`,
    ///   and raises the threshold to `count >= 8` when `word` is completely homophonous with a
    ///   very high-frequency static word (`freq >= 500_000`) so low-count typos do not pollute
    ///   the LLM's orthographic prior while genuine high-count user proper nouns survive.
    pub fn build_clean_prompt_words(
        &self,
        dict: &Dict,
        ci: &CharIndex,
        cap: usize,
    ) -> Vec<String> {
        if !self.v2_enabled {
            return self.build_prompt_words(dict, cap);
        }
        if cap == 0 {
            return Vec::new();
        }
        let mut sorted: Vec<(&str, u32)> = self
            .counts
            .iter()
            .map(|(w, &c)| (w.as_str(), c))
            .collect();
        sorted.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.as_bytes().cmp(b.0.as_bytes())));
        let mut out = Vec::new();
        for (word, count) in sorted {
            if count < PROMPT_MIN_COUNT {
                continue;
            }
            if dict.contains_word(word) {
                continue;
            }
            if count < PROMPT_HIGH_FREQ_MIN_COUNT && shadows_high_freq_static_word(word, dict, ci) {
                continue;
            }
            out.push(word.to_string());
            if out.len() >= cap {
                break;
            }
        }
        out
    }

    fn build_index(&self, ci: &CharIndex) -> IndexCache {
        let mut word_meta: HashMap<String, Vec<Vec<String>>> =
            HashMap::with_capacity(self.counts.len());
        let mut by_first_syllable: HashMap<String, Vec<String>> = HashMap::new();

        // Deterministic order for first-syllable buckets.
        let mut words: Vec<&String> = self.counts.keys().collect();
        words.sort_by(|a, b| a.as_bytes().cmp(b.as_bytes()));

        for word in words {
            let readings = ci.trans(word);
            if let Some(first_group) = readings.first() {
                for reading in first_group {
                    by_first_syllable
                        .entry(reading.clone())
                        .or_default()
                        .push(word.clone());
                }
            }
            word_meta.insert(word.clone(), readings);
        }

        IndexCache {
            word_meta,
            by_first_syllable,
        }
    }

    pub fn lookup_by_first_syllable(
        &self,
        ci: &CharIndex,
        first_syllables: &[String],
    ) -> Vec<UserWordHit<'_>> {
        if first_syllables.is_empty() {
            return Vec::new();
        }
        let cache = self.index.get_or_init(|| self.build_index(ci));
        let mut seen: HashSet<&str> = HashSet::new();
        let mut hits: Vec<UserWordHit<'_>> = Vec::new();
        for syllable in first_syllables {
            let Some(bucket) = cache.by_first_syllable.get(syllable) else {
                continue;
            };
            for word in bucket {
                if !seen.insert(word.as_str()) {
                    continue;
                }
                if let (Some((k, &count)), Some(readings)) = (
                    self.counts.get_key_value(word),
                    cache.word_meta.get(word),
                ) {
                    hits.push(UserWordHit {
                        word: k.as_str(),
                        count,
                        readings: readings.as_slice(),
                    });
                }
            }
        }
        hits.sort_by(|a, b| a.word.as_bytes().cmp(b.word.as_bytes()));
        hits
    }

    pub fn observe_commit(&mut self, tail_before: &str, text: &str, ci: &CharIndex) -> bool {
        let Some(word) = normalize_learned_word(text) else {
            return false;
        };
        let readings = ci.trans(&word);
        if readings.len() <= 1 {
            return false;
        }
        self.learn_word(word.clone(), readings);
        if self.v2_enabled {
            let tail_len = tail_before.chars().count();
            for s in 1..=NGRAM_MAX_CTX_CHARS {
                if s > tail_len {
                    break;
                }
                if let Some(ctx) = utf8_suffix(tail_before, s) {
                    self.add_ngram(&ctx, &word);
                }
            }
        }
        true
    }

    fn learn_word(&mut self, word: String, readings: Vec<Vec<String>>) {
        self.use_clock = self.use_clock.saturating_add(1);
        // Evict BEFORE inserting so a newly learned count-1 word always survives.
        if !self.counts.contains_key(&word) {
            while self.counts.len() >= MAX_WORD_COUNT {
                self.evict_one_word();
            }
        }
        let slot = self.counts.entry(word.clone()).or_insert(0);
        *slot = slot.saturating_add(1);
        self.last_use.insert(word.clone(), self.use_clock);

        if let Some(cache) = self.index.get_mut() {
            match cache.word_meta.entry(word) {
                std::collections::hash_map::Entry::Vacant(slot) => {
                    if let Some(first_group) = readings.first() {
                        for reading in first_group {
                            cache
                                .by_first_syllable
                                .entry(reading.clone())
                                .or_default()
                                .push(slot.key().clone());
                        }
                    }
                    slot.insert(readings);
                }
                std::collections::hash_map::Entry::Occupied(_) => {}
            }
        }
        while self.counts.len() > MAX_WORD_COUNT {
            self.evict_one_word();
        }
    }

    fn last_use_of(&self, word: &str) -> u64 {
        self.last_use.get(word).copied().unwrap_or(0)
    }

    fn evict_one_word(&mut self) {
        let victim = self
            .counts
            .iter()
            .min_by(|(wa, ca), (wb, cb)| {
                evicts_before(
                    **ca,
                    self.last_use_of(wa),
                    wa,
                    **cb,
                    self.last_use_of(wb),
                    wb,
                )
            })
            .map(|(w, _)| w.clone());
        let Some(word) = victim else {
            return;
        };
        self.counts.remove(&word);
        self.last_use.remove(&word);
        let Some(cache) = self.index.get_mut() else {
            return;
        };
        let Some(readings) = cache.word_meta.remove(&word) else {
            return;
        };
        let Some(first_group) = readings.first() else {
            return;
        };
        for reading in first_group {
            if let Some(bucket) = cache.by_first_syllable.get_mut(reading) {
                bucket.retain(|w| w != &word);
                if bucket.is_empty() {
                    cache.by_first_syllable.remove(reading);
                }
            }
        }
    }

    fn trim_word_counts_to_cap(&mut self) {
        if self.counts.len() <= MAX_WORD_COUNT {
            return;
        }
        let mut ranked: Vec<(u32, u64, String)> = self
            .counts
            .iter()
            .map(|(w, &c)| (c, self.last_use_of(w), w.clone()))
            .collect();
        let excess = self.counts.len() - MAX_WORD_COUNT;
        ranked.sort_by(|a, b| evicts_before(a.0, a.1, &a.2, b.0, b.1, &b.2));
        for (_, _, word) in ranked.into_iter().take(excess) {
            self.counts.remove(&word);
            self.last_use.remove(&word);
        }
        self.index = OnceLock::new();
    }

    pub fn add_ngram(&mut self, ctx: &str, next: &str) {
        let by_next = self.ngrams.entry(ctx.to_string()).or_default();
        let slot = by_next.entry(next.to_string()).or_insert(0);
        *slot = slot.saturating_add(1);

        // Per-ctx cap: evict smallest count, tie-break next UTF-8 byte order.
        while by_next.len() > NGRAM_MAX_PER_CTX {
            let victim = by_next
                .iter()
                .min_by(|(na, ca), (nb, cb)| {
                    ca.cmp(cb).then_with(|| na.as_bytes().cmp(nb.as_bytes()))
                })
                .map(|(n, _)| n.clone());
            if let Some(n) = victim {
                by_next.remove(&n);
            } else {
                break;
            }
        }

        // Global cap: evict smallest count, tie-break `ctx + '\x01' + next` byte order.
        // Always remove empty outer `ctx` keys so 3->2->1 suffix fallback works.
        let mut total = ngram_pair_count(&self.ngrams);
        while total > NGRAM_MAX_PAIRS {
            let victim = self
                .ngrams
                .iter()
                .flat_map(|(c, map)| map.iter().map(move |(n, &cnt)| (c, n, cnt)))
                .min_by(|(ca, na, cnt_a), (cb, nb, cnt_b)| {
                    cnt_a
                        .cmp(cnt_b)
                        .then_with(|| compare_joined_key(ca, na, cb, nb))
                })
                .map(|(c, n, _)| (c.clone(), n.clone()));
            let Some((c, n)) = victim else {
                break;
            };
            let remove_ctx = if let Some(map) = self.ngrams.get_mut(&c) {
                map.remove(&n);
                map.is_empty()
            } else {
                false
            };
            if remove_ctx {
                self.ngrams.remove(&c);
            }
            total -= 1;
        }
    }

    pub fn apply_ngram_boost<T: BoostableCandidate>(&self, cands: &mut [T], tail: &str) {
        self.apply_ngram_boost_with(
            cands,
            tail,
            |c| c.candidate_word(),
            |c| c.candidate_score_mut(),
        );
    }

    pub fn apply_ngram_boost_with<T>(
        &self,
        cands: &mut [T],
        tail: &str,
        word_fn: impl Fn(&T) -> &str,
        score_fn: impl Fn(&mut T) -> &mut f64,
    ) {
        if !self.v2_enabled || tail.is_empty() {
            return;
        }
        let tail_len = tail.chars().count();
        for s in (1..=NGRAM_MAX_CTX_CHARS).rev() {
            if tail_len < s {
                continue;
            }
            let Some(ctx) = utf8_suffix(tail, s) else {
                continue;
            };
            let Some(by_next) = self.ngrams.get(&ctx) else {
                continue;
            };
            if by_next.is_empty() {
                continue;
            }
            for cand in cands.iter_mut() {
                let word = word_fn(cand);
                if let Some(count) = by_next.get(word).copied().filter(|&c| c > 0) {
                    *score_fn(cand) *= 1.0 + NGRAM_B_NG * Self::ngram_confidence(count);
                }
            }
            return; // Longest hit wins: no cross-length summation.
        }
    }

    /// Loads v1/v2/v2+freqs JSON without ever rewriting the file on disk.
    pub fn load(&mut self, path: &Path, ci: Option<&CharIndex>) -> bool {
        self.counts.clear();
        self.ngrams.clear();
        self.last_use.clear();
        self.index = OnceLock::new();

        let Ok(buffer) = fs::read_to_string(path) else {
            return false;
        };
        if let Ok(root) = serde_json::from_str::<Value>(&buffer) {
            if let Some(words) = root.get("words").and_then(Value::as_array) {
                for item in words {
                    let Some(obj) = item.as_object() else {
                        continue;
                    };
                    let Some(word_str) = obj.get("word").and_then(Value::as_str) else {
                        continue;
                    };
                    let Some(normalized) = normalize_learned_word(word_str) else {
                        continue;
                    };
                    let value = match obj.get("count") {
                        None => 0u32,
                        Some(v) => {
                            let Some(u) = v.as_u64() else {
                                continue;
                            };
                            u.min(u32::MAX as u64) as u32
                        }
                    };
                    self.counts.insert(normalized, value);
                }
            }

            // M32: "freqs" holds count-only entries for words in the static dictionary.
            // Any type mismatch or invalid entry drops ONLY the freqs section while
            // preserving "words". On overlap, freqs wins.
            if let Some(freqs) = root.get("freqs") {
                let mut freq_counts: HashMap<String, u32> = HashMap::new();
                let mut section_ok = freqs.is_object();
                if let Some(obj) = freqs.as_object() {
                    for (k, v) in obj {
                        if !valid_learned_next(k) {
                            section_ok = false;
                            break;
                        }
                        let Some(u) = v.as_u64() else {
                            section_ok = false;
                            break;
                        };
                        if u > u32::MAX as u64 {
                            section_ok = false;
                            break;
                        }
                        freq_counts.insert(k.clone(), u as u32);
                    }
                }
                if section_ok {
                    for (k, v) in freq_counts {
                        self.counts.insert(k, v);
                    }
                }
            }

            if let Some(ngrams) = root.get("ngrams").and_then(Value::as_array) {
                let mut parsed: HashMap<String, HashMap<String, u32>> = HashMap::new();
                let mut section_ok = true;
                for item in ngrams {
                    let Some(obj) = item.as_object() else {
                        section_ok = false;
                        break;
                    };
                    let Some(ctx) = obj.get("ctx").and_then(Value::as_str) else {
                        section_ok = false;
                        break;
                    };
                    if ctx.is_empty() || ctx.chars().count() > NGRAM_MAX_CTX_CHARS {
                        section_ok = false;
                        break;
                    }
                    let Some(next) = obj.get("next").and_then(Value::as_str) else {
                        section_ok = false;
                        break;
                    };
                    if !valid_learned_next(next) {
                        section_ok = false;
                        break;
                    }
                    let value = match obj.get("count") {
                        None => 0u32,
                        Some(v) => {
                            let Some(u) = v.as_u64() else {
                                section_ok = false;
                                break;
                            };
                            u.min(u32::MAX as u64) as u32
                        }
                    };
                    parsed
                        .entry(ctx.to_string())
                        .or_default()
                        .insert(next.to_string(), value);
                }
                if section_ok {
                    // Per-ctx cap on load.
                    for by_next in parsed.values_mut() {
                        while by_next.len() > NGRAM_MAX_PER_CTX {
                            let victim = by_next
                                .iter()
                                .min_by(|(na, ca), (nb, cb)| {
                                    ca.cmp(cb).then_with(|| na.as_bytes().cmp(nb.as_bytes()))
                                })
                                .map(|(n, _)| n.clone());
                            if let Some(n) = victim {
                                by_next.remove(&n);
                            } else {
                                break;
                            }
                        }
                    }
                    parsed.retain(|_, m| !m.is_empty());
                    // Global cap on load: keep top NGRAM_MAX_PAIRS by (count desc, (ctx, next) asc).
                    if ngram_pair_count(&parsed) > NGRAM_MAX_PAIRS {
                        let mut pairs: Vec<(String, String, u32)> = parsed
                            .into_iter()
                            .flat_map(|(c, m)| {
                                m.into_iter().map(move |(n, cnt)| (c.clone(), n, cnt))
                            })
                            .collect();
                        pairs.sort_by(|a, b| {
                            b.2.cmp(&a.2)
                                .then_with(|| a.0.as_bytes().cmp(b.0.as_bytes()))
                                .then_with(|| a.1.as_bytes().cmp(b.1.as_bytes()))
                        });
                        pairs.truncate(NGRAM_MAX_PAIRS);
                        parsed = HashMap::new();
                        for (c, n, cnt) in pairs {
                            parsed.entry(c).or_default().insert(n, cnt);
                        }
                    }
                    self.ngrams = parsed;
                }
            }
        }

        self.trim_word_counts_to_cap();
        if let Some(ci) = ci {
            let _ = self.index.get_or_init(|| self.build_index(ci));
        }
        true
    }

    pub fn take_snapshot(&self) -> PersistSnapshot {
        PersistSnapshot {
            v2_enabled: self.v2_enabled,
            counts: self.counts.clone(),
            ngrams: self.ngrams.clone(),
            static_words: HashSet::new(),
        }
    }

    pub fn serialize(&self, static_dict: Option<&Dict>) -> String {
        let mut snap = self.take_snapshot();
        if let Some(dict) = static_dict.filter(|_| snap.v2_enabled) {
            for word in snap.counts.keys() {
                if dict.contains_word(word) {
                    snap.static_words.insert(word.clone());
                }
            }
        }
        Self::serialize_snapshot(&snap)
    }

    pub fn serialize_snapshot(snap: &PersistSnapshot) -> String {
        let mut sorted_words: Vec<(&str, u32)> = snap
            .counts
            .iter()
            .map(|(w, &c)| (w.as_str(), c))
            .collect();
        sorted_words.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));

        let dedupe = snap.v2_enabled && !sorted_words.is_empty() && !snap.static_words.is_empty();
        let mut words_out: Vec<(&str, u32)> = Vec::new();
        let mut freqs_out: Vec<(&str, u32)> = Vec::new();
        for (word, count) in sorted_words {
            if dedupe && snap.static_words.contains(word) {
                freqs_out.push((word, count));
            } else {
                words_out.push((word, count));
            }
        }

        let mut pairs: Vec<(&str, &str, u32)> = snap
            .ngrams
            .iter()
            .flat_map(|(ctx, map)| map.iter().map(move |(next, &cnt)| (ctx.as_str(), next.as_str(), cnt)))
            .collect();
        pairs.sort_by(|a, b| {
            a.0.as_bytes()
                .cmp(b.0.as_bytes())
                .then_with(|| a.1.as_bytes().cmp(b.1.as_bytes()))
        });

        let mut json = String::with_capacity(
            128 + words_out.len() * 64 + freqs_out.len() * 32 + pairs.len() * 80,
        );
        json.push_str("{\"version\":2,\"words\":[");
        for (i, (word, count)) in words_out.iter().enumerate() {
            if i > 0 {
                json.push(',');
            }
            json.push_str("{\"word\":");
            write_json_string(&mut json, word);
            json.push_str(",\"count\":");
            json.push_str(&count.to_string());
            json.push('}');
        }
        json.push(']');
        if !freqs_out.is_empty() {
            json.push_str(",\"freqs\":{");
            for (i, (word, count)) in freqs_out.iter().enumerate() {
                if i > 0 {
                    json.push(',');
                }
                write_json_string(&mut json, word);
                json.push(':');
                json.push_str(&count.to_string());
            }
            json.push('}');
        }
        json.push_str(",\"ngrams\":[");
        for (i, (ctx, next, count)) in pairs.iter().enumerate() {
            if i > 0 {
                json.push(',');
            }
            json.push_str("{\"ctx\":");
            write_json_string(&mut json, ctx);
            json.push_str(",\"next\":");
            write_json_string(&mut json, next);
            json.push_str(",\"count\":");
            json.push_str(&count.to_string());
            json.push('}');
        }
        json.push_str("]}\n");
        json
    }

    pub fn write_atomic(path: &Path, data: &str) -> io::Result<()> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent)?;
        }
        let mut tmp_name = path.file_name().unwrap_or_default().to_os_string();
        tmp_name.push(".tmp");
        let tmp_path = path.with_file_name(tmp_name);
        fs::write(&tmp_path, data)?;
        fs::rename(&tmp_path, path)?;
        Ok(())
    }

    pub fn persist(&self, path: &Path, static_dict: Option<&Dict>) -> io::Result<()> {
        Self::write_atomic(path, &self.serialize(static_dict))
    }
}
