use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::sync::{Mutex, OnceLock};

use indexmap::IndexSet;

use crate::BeError;
use crate::user_lexicon::UserLexicon;

const WORD_PENALTY: f64 = 9.3;
const UNKNOWN_FREQ: f64 = 100.0;
pub const FUZZY_SYLLABLE_COST_PENALTY: f64 = 3.0;

pub type SyllableLattice = Vec<IndexSet<String>>;
pub type LatticePenalties = Vec<HashMap<String, f64>>;

#[derive(Debug, Clone, PartialEq)]
pub struct DictEntry {
    pub word: String,
    pub syllables: Vec<String>,
    pub freq: f64,
    pub cost: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SentencePath {
    pub words: Vec<String>,
    pub cost: f64,
    pub syllables: Vec<String>,
}

#[inline]
pub fn word_cost(freq: f64) -> f64 {
    let f = if freq > 0.0 { freq } else { UNKNOWN_FREQ };
    WORD_PENALTY - (1.0 + f).log10()
}

fn is_han(ch: char) -> bool {
    let cp = ch as u32;
    (0x4E00..=0x9FFF).contains(&cp)
        || (0x3400..=0x4DBF).contains(&cp)
        || (0x20000..=0x2A6DF).contains(&cp)
        || (0x2A700..=0x2EBEF).contains(&cp)
        || (0xF900..=0xFAFF).contains(&cp)
        || (0x2F800..=0x2FA1F).contains(&cp)
        || cp == 0x3007
}

fn all_han(word: &str) -> bool {
    let mut chars = word.chars();
    match chars.next() {
        Some(first) if is_han(first) => chars.all(is_han),
        _ => false,
    }
}

fn matches_at(
    entry: &DictEntry,
    syll: &[String],
    pos: usize,
    lattice: Option<&SyllableLattice>,
) -> bool {
    let len = entry.syllables.len();
    if pos + len > syll.len() {
        return false;
    }
    for k in 0..len {
        let target = &entry.syllables[k];
        if let Some(lat) = lattice {
            if !lat[pos + k].contains(target) {
                return false;
            }
        } else if target != &syll[pos + k] {
            return false;
        }
    }
    true
}

fn syllables_at<'a>(
    syll: &'a [String],
    pos: usize,
    lattice: Option<&'a SyllableLattice>,
) -> Vec<&'a str> {
    if let Some(lat) = lattice {
        lat[pos].iter().map(String::as_str).collect()
    } else {
        vec![syll[pos].as_str()]
    }
}

fn entry_lattice_penalty(
    entry: &DictEntry,
    pos: usize,
    penalties: Option<&[HashMap<String, f64>]>,
) -> f64 {
    let Some(pen) = penalties else {
        return 0.0;
    };
    let mut sum = 0.0;
    for k in 0..entry.syllables.len() {
        if let Some(p) = pen.get(pos + k).and_then(|m| m.get(&entry.syllables[k])) {
            sum += *p;
        }
    }
    sum
}

/// Static phrase/character dictionary loaded from `ms_dict.tsv`.
pub struct Dict {
    by_first: HashMap<String, Vec<DictEntry>>,
    char_freq: HashMap<String, f64>,
    char_reading_freq: HashMap<String, HashMap<String, f64>>,
    pair_cache: Mutex<HashMap<String, HashMap<String, f64>>>,
    syllable_cache: Mutex<HashMap<String, f64>>,
    word_set: OnceLock<HashSet<String>>,
}

impl std::fmt::Debug for Dict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Dict")
            .field("size", &self.size())
            .field("char_freq_len", &self.char_freq.len())
            .field("char_reading_freq_len", &self.char_reading_freq.len())
            .field("word_set_built", &self.word_set.get().is_some())
            .finish()
    }
}

impl Dict {
    pub fn empty() -> Self {
        Self {
            by_first: HashMap::new(),
            char_freq: HashMap::new(),
            char_reading_freq: HashMap::new(),
            pair_cache: Mutex::new(HashMap::new()),
            syllable_cache: Mutex::new(HashMap::new()),
            word_set: OnceLock::new(),
        }
    }

    pub fn load(ms_dict_path: &Path) -> Result<Self, BeError> {
        let content = fs::read_to_string(ms_dict_path)
            .map_err(|e| BeError::MissingAsset(format!("{}: {e}", ms_dict_path.display())))?;
        Ok(Self::from_tsv(&content))
    }

    pub fn from_tsv(content: &str) -> Self {
        let mut by_first: HashMap<String, Vec<DictEntry>> = HashMap::new();
        let mut char_freq: HashMap<String, f64> = HashMap::new();
        let mut char_reading_freq: HashMap<String, HashMap<String, f64>> = HashMap::new();

        for raw in content.lines() {
            let line = raw.strip_suffix('\r').unwrap_or(raw);
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let mut parts = line.split('\t');
            let Some(word_raw) = parts.next() else {
                continue;
            };
            let Some(py_raw) = parts.next() else {
                continue;
            };
            let word = word_raw.trim();
            let py = py_raw.trim();
            if word.is_empty() || py.is_empty() || word.contains(':') {
                continue;
            }
            if !all_han(word) {
                continue;
            }
            let syllables: Vec<String> = py.split_whitespace().map(str::to_string).collect();
            if syllables.is_empty() {
                continue;
            }
            let freq: f64 = parts
                .next()
                .map(str::trim)
                .and_then(|s| s.parse::<f64>().ok())
                .filter(|v| v.is_finite())
                .unwrap_or(0.0);
            if word.chars().count() == 1 {
                let slot = char_freq.entry(word.to_string()).or_insert(0.0);
                if freq > *slot {
                    *slot = freq;
                }
                if syllables.len() == 1 {
                    let rslot = char_reading_freq
                        .entry(word.to_string())
                        .or_default()
                        .entry(syllables[0].clone())
                        .or_insert(0.0);
                    if freq > *rslot {
                        *rslot = freq;
                    }
                }
            }
            let first = syllables[0].clone();
            let entry = DictEntry {
                word: word.to_string(),
                syllables,
                freq,
                cost: word_cost(freq),
            };
            by_first.entry(first).or_default().push(entry);
        }

        Self {
            by_first,
            char_freq,
            char_reading_freq,
            pair_cache: Mutex::new(HashMap::new()),
            syllable_cache: Mutex::new(HashMap::new()),
            word_set: OnceLock::new(),
        }
    }

    pub fn size(&self) -> usize {
        self.by_first.values().map(Vec::len).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.by_first.values().all(Vec::is_empty)
    }

    pub fn char_frequency(&self, ch: &str) -> f64 {
        self.char_freq.get(ch).copied().unwrap_or(0.0)
    }

    pub fn char_reading_frequency(&self, ch: &str, py: &str) -> Option<f64> {
        self.char_reading_freq
            .get(ch)
            .and_then(|m| m.get(py))
            .copied()
    }

    /// Defense-in-depth runtime scaling for legacy unscaled `ms_dict.tsv` files:
    /// clamps single-character `(ch, py)` frequencies down to the `8105.dict.yaml`
    /// reading ratio when a polyphone reading was emitted with the full character frequency.
    pub fn reweight_polyphones_from_char_index(&mut self, ci: &crate::char_index::CharIndex) {
        let mut changed = false;
        for entries in self.by_first.values_mut() {
            for entry in entries.iter_mut() {
                if entry.syllables.len() != 1 || entry.word.chars().count() != 1 || entry.freq <= 0.0
                {
                    continue;
                }
                let base = self
                    .char_freq
                    .get(&entry.word)
                    .copied()
                    .unwrap_or(entry.freq);
                let py = &entry.syllables[0];
                if let Some(scaled) = ci.scale_reading_freq(&entry.word, py, base)
                    && scaled < entry.freq
                {
                    entry.freq = scaled;
                    entry.cost = word_cost(scaled);
                    self.char_reading_freq
                        .entry(entry.word.clone())
                        .or_default()
                        .insert(py.clone(), scaled);
                    changed = true;
                }
            }
        }
        if changed {
            let mut cache = self.syllable_cache.lock().unwrap_or_else(|e| e.into_inner());
            cache.clear();
        }
    }

    /// Lock-free thread-safe lazy check for whether `word` exists in the static dictionary.
    pub fn contains_word(&self, word: &str) -> bool {
        let set = self.word_set.get_or_init(|| {
            let mut out = HashSet::new();
            for entries in self.by_first.values() {
                for entry in entries {
                    out.insert(entry.word.clone());
                }
            }
            out
        });
        set.contains(word)
    }

    pub fn lookup_words(
        &self,
        syll: &[String],
        max_results: usize,
        lattice: Option<&SyllableLattice>,
        overlay: Option<&UserLexicon>,
    ) -> Vec<DictEntry> {
        self.lookup_words_weighted(syll, max_results, lattice, None, overlay)
    }

    pub fn lookup_words_weighted(
        &self,
        syll: &[String],
        max_results: usize,
        lattice: Option<&SyllableLattice>,
        penalties: Option<&[HashMap<String, f64>]>,
        overlay: Option<&UserLexicon>,
    ) -> Vec<DictEntry> {
        if syll.is_empty() || max_results == 0 {
            return Vec::new();
        }
        let mut hits: Vec<DictEntry> = Vec::new();
        for head in syllables_at(syll, 0, lattice) {
            let Some(entries) = self.by_first.get(head) else {
                continue;
            };
            for entry in entries {
                if entry.syllables.len() < 2 {
                    continue;
                }
                if !matches_at(entry, syll, 0, lattice) {
                    continue;
                }
                hits.push(entry.clone());
            }
        }
        let effective_cost = |entry: &DictEntry| {
            entry.cost + entry_lattice_penalty(entry, 0, penalties)
                - UserLexicon::overlay_delta(overlay, &entry.word)
        };
        hits.sort_by(|a, b| {
            effective_cost(a)
                .total_cmp(&effective_cost(b))
                .then_with(|| b.syllables.len().cmp(&a.syllables.len()))
        });
        hits.truncate(max_results);
        hits
    }

    pub fn segment_sentence_k(
        &self,
        syll: &[String],
        k: usize,
        lattice: Option<&SyllableLattice>,
        overlay: Option<&UserLexicon>,
    ) -> Vec<SentencePath> {
        self.segment_sentence_k_weighted(syll, k, lattice, None, overlay)
    }

    pub fn segment_sentence_k_weighted(
        &self,
        syll: &[String],
        k: usize,
        lattice: Option<&SyllableLattice>,
        penalties: Option<&[HashMap<String, f64>]>,
        overlay: Option<&UserLexicon>,
    ) -> Vec<SentencePath> {
        let n = syll.len();
        if n == 0 || k == 0 {
            return Vec::new();
        }

        struct Node<'a> {
            cost: f64,
            prev: Option<usize>,
            entry: Option<&'a DictEntry>,
        }

        let mut pool: Vec<Node<'_>> = vec![Node {
            cost: 0.0,
            prev: None,
            entry: None,
        }];
        let mut best: Vec<Vec<usize>> = vec![Vec::new(); n + 1];
        best[0].push(0);

        for i in 0..n {
            if best[i].is_empty() {
                continue;
            }
            best[i].sort_by(|&a, &b| pool[a].cost.total_cmp(&pool[b].cost));
            best[i].truncate(k);
            let active = best[i].clone();
            for ni in active {
                let base_cost = pool[ni].cost;
                for first in syllables_at(syll, i, lattice) {
                    let Some(entries) = self.by_first.get(first) else {
                        continue;
                    };
                    for entry in entries {
                        if !matches_at(entry, syll, i, lattice) {
                            continue;
                        }
                        let to = i + entry.syllables.len();
                        let delta = UserLexicon::overlay_delta(overlay, &entry.word);
                        let lat_pen = entry_lattice_penalty(entry, i, penalties);
                        let idx = pool.len();
                        pool.push(Node {
                            cost: base_cost + entry.cost + lat_pen - delta,
                            prev: Some(ni),
                            entry: Some(entry),
                        });
                        best[to].push(idx);
                    }
                }
            }
        }

        let mut results: Vec<SentencePath> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        let mut end = std::mem::take(&mut best[n]);
        end.sort_by(|&a, &b| pool[a].cost.total_cmp(&pool[b].cost));

        for ni in end {
            if results.len() >= k {
                break;
            }
            let mut rev_words: Vec<String> = Vec::new();
            let mut rev_sylls: Vec<Vec<String>> = Vec::new();
            let mut cur = Some(ni);
            while let Some(idx) = cur {
                let node = &pool[idx];
                if let Some(entry) = node.entry {
                    rev_words.push(entry.word.clone());
                    rev_sylls.push(entry.syllables.clone());
                }
                cur = node.prev;
            }
            if rev_words.is_empty() {
                continue;
            }
            rev_words.reverse();
            rev_sylls.reverse();
            let joined = rev_words.concat();
            if !seen.insert(joined) {
                continue;
            }
            let syllables = rev_sylls.into_iter().flatten().collect();
            results.push(SentencePath {
                words: rev_words,
                cost: pool[ni].cost,
                syllables,
            });
        }
        results
    }

    pub fn syllable_pair_score(&self, first: &str, second: &str) -> f64 {
        let mut cache = self.pair_cache.lock().unwrap_or_else(|e| e.into_inner());
        let index = cache.entry(first.to_string()).or_insert_with(|| {
            let mut idx: HashMap<String, f64> = HashMap::new();
            if let Some(entries) = self.by_first.get(first) {
                for entry in entries {
                    if entry.syllables.len() != 2 {
                        continue;
                    }
                    let slot = idx.entry(entry.syllables[1].clone()).or_insert(0.0);
                    if entry.freq > *slot {
                        *slot = entry.freq;
                    }
                }
            }
            idx
        });
        let freq = index.get(second).copied().unwrap_or(0.0);
        if freq > 0.0 {
            (1.0 + freq).log10()
        } else {
            0.0
        }
    }

    pub fn syllable_score(&self, syl: &str) -> f64 {
        let mut cache = self.syllable_cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(&score) = cache.get(syl) {
            return score;
        }
        let mut best = 0.0_f64;
        if let Some(entries) = self.by_first.get(syl) {
            for entry in entries {
                if entry.syllables.len() == 1 && entry.freq > best {
                    best = entry.freq;
                }
            }
        }
        let score = if best > 0.0 {
            (1.0 + best).log10()
        } else {
            0.0
        };
        cache.insert(syl.to_string(), score);
        score
    }
}
