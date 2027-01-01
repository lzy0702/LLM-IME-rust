use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;

use indexmap::IndexMap;

use crate::BeError;

#[derive(Debug, Clone, PartialEq)]
pub struct CharEntry {
    pub ch: String,
    pub freq: f64,
    /// 0 = common (`8105.dict.yaml`), 1 = large-table-only (`41448.dict.yaml`).
    pub group: u8,
    pub order: usize,
}

#[inline]
pub fn char_score_with_fuzzy(freq: f64, group: u8, fuzzy: bool) -> f64 {
    let base = match (group == 0, fuzzy) {
        (true, false) => 0.00012,
        (true, true) => 0.000085,
        (false, false) => 0.00005,
        (false, true) => 0.000015,
    };
    let safe_freq = if freq.is_finite() && freq > 0.0 {
        freq
    } else {
        0.0
    };
    base + 0.00003 * (1.0_f64.min((1.0 + safe_freq).log10() / 7.0))
}

#[inline]
pub fn char_score(freq: f64, group: u8) -> f64 {
    char_score_with_fuzzy(freq, group, false)
}

fn scale_freq_with_tables(
    ch: &str,
    py: &str,
    base_freq: f64,
    core: &HashSet<String>,
    weights: &HashMap<String, HashMap<String, f64>>,
    maxes: &HashMap<String, f64>,
) -> f64 {
    if !base_freq.is_finite() || base_freq <= 0.0 {
        return 0.0;
    }
    if !core.contains(ch) {
        return base_freq;
    }
    let Some(reading_map) = weights.get(ch) else {
        return base_freq;
    };
    let Some(&w) = reading_map.get(py) else {
        // Character is in 8105, but this reading is only in 41448 (archaic/unlisted).
        return 1.0;
    };
    let max_w = maxes.get(ch).copied().unwrap_or(0.0);
    if max_w <= 0.0 || w >= max_w {
        return base_freq;
    }
    (base_freq * (w / max_w)).round().max(1.0)
}

/// Reading -> character inverted index and per-character common readings map.
/// Uses `IndexMap` so zero-frequency tie-breaking strictly follows YAML load order.
#[derive(Debug, Clone)]
pub struct CharIndex {
    by_syllable: HashMap<String, Vec<CharEntry>>,
    readings: IndexMap<String, Vec<String>>,
    common: IndexMap<String, Vec<String>>,
    core: HashSet<String>,
    core_readings: HashSet<(String, String)>,
    yaml8105_weights: HashMap<String, HashMap<String, f64>>,
    yaml8105_max: HashMap<String, f64>,
    char_freqs: HashMap<String, f64>,
    reading_meta: HashMap<String, HashMap<String, (f64, u8)>>,
}

impl CharIndex {
    pub fn load(pinyin_dir: &Path) -> Result<Self, BeError> {
        Self::load_from_paths(
            &pinyin_dir.join("8105.dict.yaml"),
            &pinyin_dir.join("41448.dict.yaml"),
            |_| 0.0,
        )
    }

    pub fn load_with_freq_fn(
        pinyin_dir: &Path,
        char_freq: impl Fn(&str) -> f64,
    ) -> Result<Self, BeError> {
        Self::load_from_paths(
            &pinyin_dir.join("8105.dict.yaml"),
            &pinyin_dir.join("41448.dict.yaml"),
            char_freq,
        )
    }

    pub fn load_with_dict(pinyin_dir: &Path, dict: &crate::dict::Dict) -> Result<Self, BeError> {
        Self::load_from_paths_with_dict(
            &pinyin_dir.join("8105.dict.yaml"),
            &pinyin_dir.join("41448.dict.yaml"),
            dict,
        )
    }

    pub fn load_from_paths_with_dict(
        yaml8105: &Path,
        yaml41448: &Path,
        dict: &crate::dict::Dict,
    ) -> Result<Self, BeError> {
        Self::load_inner(
            yaml8105,
            yaml41448,
            |ch| dict.char_frequency(ch),
            |ch, py| dict.char_reading_frequency(ch, py),
        )
    }

    pub fn load_from_paths(
        yaml8105: &Path,
        yaml41448: &Path,
        char_freq: impl Fn(&str) -> f64,
    ) -> Result<Self, BeError> {
        Self::load_inner(yaml8105, yaml41448, char_freq, |_, _| None)
    }

    fn load_inner(
        yaml8105: &Path,
        yaml41448: &Path,
        char_freq: impl Fn(&str) -> f64,
        reading_freq: impl Fn(&str, &str) -> Option<f64>,
    ) -> Result<Self, BeError> {
        let a = parse_dict_py_with_weights(yaml8105)?;
        let b = parse_dict_py(yaml41448)?;
        if a.is_empty() {
            return Err(BeError::Parse(format!(
                "8105 dictionary yielded no entries: {}",
                yaml8105.display()
            )));
        }

        let mut common: IndexMap<String, Vec<String>> = IndexMap::new();
        let mut core: HashSet<String> = HashSet::new();
        let mut core_readings: HashSet<(String, String)> = HashSet::new();
        let mut yaml8105_weights: HashMap<String, HashMap<String, f64>> = HashMap::new();
        let mut yaml8105_max: HashMap<String, f64> = HashMap::new();
        let mut readings: IndexMap<String, Vec<String>> = IndexMap::new();

        for (ch, entries) in a {
            let mut pys = Vec::with_capacity(entries.len());
            let mut wmap = HashMap::with_capacity(entries.len());
            let mut max_w = 0.0_f64;
            for (py, weight) in entries {
                core_readings.insert((ch.clone(), py.clone()));
                wmap.insert(py.clone(), weight);
                if weight > max_w {
                    max_w = weight;
                }
                pys.push(py);
            }
            core.insert(ch.clone());
            common.insert(ch.clone(), pys.clone());
            readings.insert(ch.clone(), pys);
            yaml8105_weights.insert(ch.clone(), wmap);
            yaml8105_max.insert(ch, max_w);
        }

        for (ch, pys) in b {
            if !common.contains_key(&ch) {
                common.insert(ch.clone(), pys.clone());
            }
            match readings.get_mut(&ch) {
                Some(existing) => {
                    for py in pys {
                        if !existing.contains(&py) {
                            existing.push(py);
                        }
                    }
                }
                None => {
                    readings.insert(ch, pys);
                }
            }
        }

        let mut by_syllable: HashMap<String, Vec<CharEntry>> = HashMap::new();
        let mut char_freqs: HashMap<String, f64> = HashMap::new();
        let mut reading_meta: HashMap<String, HashMap<String, (f64, u8)>> = HashMap::new();
        for (order, (ch, pys)) in readings.iter().enumerate() {
            let base_freq = char_freq(ch);
            if base_freq > 0.0 {
                char_freqs.insert(ch.clone(), base_freq);
            }
            let in_core = core.contains(ch);
            for py in pys {
                let group = if core_readings.contains(&(ch.clone(), py.clone())) {
                    0
                } else {
                    1
                };
                let scaled = scale_freq_with_tables(
                    ch,
                    py,
                    base_freq,
                    &core,
                    &yaml8105_weights,
                    &yaml8105_max,
                );
                let freq = match reading_freq(ch, py) {
                    Some(rf) if rf.is_finite() && rf > 0.0 => {
                        if in_core && scaled > 0.0 {
                            rf.min(scaled)
                        } else {
                            rf
                        }
                    }
                    _ => scaled,
                };
                reading_meta
                    .entry(ch.clone())
                    .or_default()
                    .insert(py.clone(), (freq, group));
                by_syllable.entry(py.clone()).or_default().push(CharEntry {
                    ch: ch.clone(),
                    freq,
                    group,
                    order,
                });
            }
        }

        for list in by_syllable.values_mut() {
            list.sort_by(|x, y| {
                x.group
                    .cmp(&y.group)
                    .then_with(|| y.freq.total_cmp(&x.freq))
                    .then_with(|| x.order.cmp(&y.order))
            });
        }

        Ok(Self {
            by_syllable,
            readings,
            common,
            core,
            core_readings,
            yaml8105_weights,
            yaml8105_max,
            char_freqs,
            reading_meta,
        })
    }

    /// Scales a character's base corpus frequency to a specific reading using `8105.dict.yaml`.
    /// Returns `None` if `base_freq <= 0` or the character is absent from `8105.dict.yaml`.
    pub fn scale_reading_freq(&self, ch: &str, py: &str, base_freq: f64) -> Option<f64> {
        if !base_freq.is_finite() || base_freq <= 0.0 || !self.core.contains(ch) {
            return None;
        }
        Some(scale_freq_with_tables(
            ch,
            py,
            base_freq,
            &self.core,
            &self.yaml8105_weights,
            &self.yaml8105_max,
        ))
    }

    pub fn lookup(&self, syllable: &str) -> &[CharEntry] {
        self.by_syllable
            .get(syllable)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// Returns per-character common readings (8105 wins; 41448 fallback only).
    /// Returns an empty `Vec` if any character in `text` is unknown.
    pub fn trans(&self, text: &str) -> Vec<Vec<String>> {
        let mut out = Vec::new();
        let mut buf = [0u8; 4];
        for ch in text.chars() {
            let s = ch.encode_utf8(&mut buf);
            let Some(pys) = self.common.get(s) else {
                return Vec::new();
            };
            out.push(pys.clone());
        }
        out
    }

    pub fn zi_score(&self, zi: &str) -> f64 {
        let group = if self.core.contains(zi) { 0 } else { 1 };
        let freq = self.char_freqs.get(zi).copied().unwrap_or(0.0);
        char_score(freq, group)
    }

    pub fn zi_score_for_reading(&self, zi: &str, py: &str) -> f64 {
        self.zi_score_for_reading_fuzzy(zi, py, false)
    }

    pub fn zi_score_for_reading_fuzzy(&self, zi: &str, py: &str, fuzzy: bool) -> f64 {
        if let Some(&(freq, group)) = self.reading_meta.get(zi).and_then(|m| m.get(py)) {
            return char_score_with_fuzzy(freq, group, fuzzy);
        }
        let group = if self.core_readings.contains(&(zi.to_string(), py.to_string())) {
            0
        } else if self.core.contains(zi) {
            1
        } else {
            1
        };
        let freq = self.char_freqs.get(zi).copied().unwrap_or(0.0);
        char_score_with_fuzzy(freq, group, fuzzy)
    }

    pub fn symbol_count(&self) -> usize {
        self.readings.len()
    }
}

fn parse_dict_py_with_weights(path: &Path) -> Result<IndexMap<String, Vec<(String, f64)>>, BeError> {
    let content = fs::read_to_string(path)
        .map_err(|e| BeError::MissingAsset(format!("{}: {e}", path.display())))?;
    let mut map: IndexMap<String, Vec<(String, f64)>> = IndexMap::new();
    for raw in content.lines() {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((zi, rest)) = line.split_once('\t') else {
            continue;
        };
        let (py_raw, w_raw) = rest
            .split_once('\t')
            .map(|(head, tail)| (head, tail))
            .unwrap_or((rest, ""));
        let py = py_raw.trim();
        if zi.is_empty() || py.is_empty() || zi.chars().count() != 1 {
            continue;
        }
        let weight = w_raw
            .split_once('\t')
            .map(|(h, _)| h)
            .unwrap_or(w_raw)
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(0.0);
        let list = map.entry(zi.to_string()).or_default();
        if let Some(existing) = list.iter_mut().find(|(p, _)| p == py) {
            if weight > existing.1 {
                existing.1 = weight;
            }
        } else {
            list.push((py.to_string(), weight));
        }
    }
    Ok(map)
}

fn parse_dict_py(path: &Path) -> Result<IndexMap<String, Vec<String>>, BeError> {
    let content = fs::read_to_string(path)
        .map_err(|e| BeError::MissingAsset(format!("{}: {e}", path.display())))?;
    let mut map: IndexMap<String, Vec<String>> = IndexMap::new();
    for raw in content.lines() {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((zi, rest)) = line.split_once('\t') else {
            continue;
        };
        let py = rest
            .split_once('\t')
            .map(|(head, _)| head)
            .unwrap_or(rest)
            .trim();
        if zi.is_empty() || py.is_empty() {
            continue;
        }
        if zi.chars().count() != 1 {
            continue;
        }
        let list = map.entry(zi.to_string()).or_default();
        if !list.iter().any(|existing| existing == py) {
            list.push(py.to_string());
        }
    }
    Ok(map)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn write_temp_yaml(tag: &str, contents: &str) -> std::path::PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "llm-ime-be-core-{tag}-{}-{nanos}.yaml",
            std::process::id()
        ));
        fs::write(&path, contents).unwrap();
        path
    }

    #[test]
    fn char_index_8105_precedence_and_indexmap_deterministic_order() {
        let y8105 = write_temp_yaml(
            "8105",
            "# header\n丙\tbing\t10\n甲\tbing\t10\n乙\tbing\t10\n中\tzhong\t100\n",
        );
        let y41448 = write_temp_yaml(
            "41448",
            "# header\n中\tzhong\n中\tzhu\n罕\than\n",
        );

        let ci1 = CharIndex::load_from_paths(&y8105, &y41448, |_| 0.0).unwrap();
        let ci2 = CharIndex::load_from_paths(&y8105, &y41448, |_| 0.0).unwrap();

        // 8105 readings win without archaic 41448 "zhu" leaking into trans().
        assert_eq!(ci1.trans("中"), vec![vec!["zhong".to_string()]]);
        // 41448 fallback works for chars absent from 8105.
        assert_eq!(ci1.trans("罕"), vec![vec!["han".to_string()]]);
        assert!(ci1.trans("中?").is_empty());

        // Exact CharScore formula.
        assert!((char_score(0.0, 0) - 0.00012).abs() < 1e-12);
        assert!((char_score(0.0, 1) - 0.00005).abs() < 1e-12);
        let expected_g0 = 0.00012 + 0.00003 * (1.0_f64.min((1.0_f64 + 1000.0).log10() / 7.0));
        assert!((char_score(1000.0, 0) - expected_g0).abs() < 1e-12);
        assert!((char_score(1e12, 1) - 0.00008).abs() < 1e-12);

        // Zero-frequency tie-breaking strictly preserves YAML load order across instances.
        let order1: Vec<&str> = ci1.lookup("bing").iter().map(|e| e.ch.as_str()).collect();
        let order2: Vec<&str> = ci2.lookup("bing").iter().map(|e| e.ch.as_str()).collect();
        assert_eq!(order1, vec!["丙", "甲", "乙"]);
        assert_eq!(order1, order2);

        let _ = fs::remove_file(y8105);
        let _ = fs::remove_file(y41448);
    }
}
