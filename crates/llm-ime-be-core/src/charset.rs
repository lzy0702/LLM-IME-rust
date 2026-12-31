use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;

use llm_ime_proto::CharsetMode;

use crate::BeError;

/// OpenCC-equivalent phrase-first Simplified <-> Traditional converter.
/// Phrase entries (e.g., `怎么`, `这么`, `什么`) take precedence over single-character mappings.
#[derive(Debug, Clone)]
pub struct CharsetConverter {
    t2s: HashMap<String, String>,
    s2t: HashMap<String, String>,
    t2s_max_chars: usize,
    s2t_max_chars: usize,
}

impl CharsetConverter {
    pub fn empty() -> Self {
        Self {
            t2s: HashMap::new(),
            s2t: HashMap::new(),
            t2s_max_chars: 0,
            s2t_max_chars: 0,
        }
    }

    pub fn load(assets_dir: &Path) -> Result<Self, BeError> {
        let dir = assets_dir.join("charset");
        let (t2s, t2s_max_chars) = load_table(&dir.join("t2s.tsv"))?;
        let (s2t, s2t_max_chars) = load_table(&dir.join("s2t.tsv"))?;
        Ok(Self {
            t2s,
            s2t,
            t2s_max_chars,
            s2t_max_chars,
        })
    }

    pub fn convert_text(&self, mode: CharsetMode, text: &str) -> String {
        if text.is_empty() {
            return String::new();
        }
        let (table, max_chars) = match mode {
            CharsetMode::Off => return text.to_string(),
            CharsetMode::Simplified => (&self.t2s, self.t2s_max_chars),
            CharsetMode::Traditional => (&self.s2t, self.s2t_max_chars),
        };
        if let Some(exact) = table.get(text) {
            return exact.clone();
        }
        if max_chars <= 1 {
            let mut out = String::with_capacity(text.len());
            for ch in text.chars() {
                let mut buf = [0u8; 4];
                let s = ch.encode_utf8(&mut buf);
                if let Some(mapped) = table.get(s) {
                    out.push_str(mapped);
                } else {
                    out.push_str(s);
                }
            }
            return out;
        }

        // Greedy longest-match phrase conversion so identity phrases like 怎么/这么/什么
        // are protected even when embedded inside longer sentences.
        let boundaries: Vec<usize> = text
            .char_indices()
            .map(|(idx, _)| idx)
            .chain(std::iter::once(text.len()))
            .collect();
        let n_chars = boundaries.len() - 1;
        let mut out = String::with_capacity(text.len());
        let mut i = 0;
        while i < n_chars {
            let max_len = max_chars.min(n_chars - i);
            let mut matched = false;
            for len in (1..=max_len).rev() {
                let slice = &text[boundaries[i]..boundaries[i + len]];
                if let Some(mapped) = table.get(slice) {
                    out.push_str(mapped);
                    i += len;
                    matched = true;
                    break;
                }
            }
            if !matched {
                out.push_str(&text[boundaries[i]..boundaries[i + 1]]);
                i += 1;
            }
        }
        out
    }

    /// Converts a list of strings and deduplicates them while preserving first occurrence order.
    pub fn convert_and_dedup(&self, mode: CharsetMode, items: &[String]) -> Vec<String> {
        if mode == CharsetMode::Off {
            return items.to_vec();
        }
        let mut seen = HashSet::with_capacity(items.len());
        let mut out = Vec::with_capacity(items.len());
        for item in items {
            let converted = self.convert_text(mode, item);
            if seen.insert(converted.clone()) {
                out.push(converted);
            }
        }
        out
    }

    /// Converts items in place with a mutable extractor/setter, preserving first occurrence order.
    pub fn convert_candidates_dedup<T>(
        &self,
        mode: CharsetMode,
        items: &mut Vec<T>,
        get: impl Fn(&T) -> &str,
        set: impl Fn(&mut T, String),
    ) {
        if mode == CharsetMode::Off {
            return;
        }
        let mut seen = HashSet::with_capacity(items.len());
        let mut out = Vec::with_capacity(items.len());
        for mut item in items.drain(..) {
            let converted = self.convert_text(mode, get(&item));
            if seen.insert(converted.clone()) {
                if converted != get(&item) {
                    set(&mut item, converted);
                }
                out.push(item);
            }
        }
        *items = out;
    }
}

fn load_table(path: &Path) -> Result<(HashMap<String, String>, usize), BeError> {
    let content = fs::read_to_string(path)
        .map_err(|e| BeError::MissingAsset(format!("{}: {e}", path.display())))?;
    let mut map = HashMap::new();
    let mut max_chars = 1usize;
    for raw in content.lines() {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((src, dst)) = line.split_once('\t') else {
            continue;
        };
        if src.is_empty() {
            continue;
        }
        let char_len = src.chars().count();
        if char_len > max_chars {
            max_chars = char_len;
        }
        map.insert(src.to_string(), dst.to_string());
    }
    Ok((map, max_chars))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::ensure_linux_test_assets;

    #[test]
    fn charset_phrase_priority_protects_identity_phrases_and_dedups() {
        let assets = ensure_linux_test_assets();
        let converter = CharsetConverter::load(&assets).expect("load charset tables");

        assert_eq!(converter.convert_text(CharsetMode::Simplified, "怎么"), "怎么");
        assert_eq!(converter.convert_text(CharsetMode::Simplified, "这么"), "这么");
        assert_eq!(converter.convert_text(CharsetMode::Simplified, "什么"), "什么");
        assert_eq!(
            converter.convert_text(CharsetMode::Simplified, "你想要什么呢"),
            "你想要什么呢"
        );
        assert_eq!(
            converter.convert_text(CharsetMode::Simplified, "怎麼"),
            "怎么"
        );
        assert_eq!(
            converter.convert_text(CharsetMode::Traditional, "怎么"),
            "怎麼"
        );
        assert_eq!(
            converter.convert_text(CharsetMode::Off, "怎麼"),
            "怎麼"
        );

        let inputs = vec![
            "怎麼".to_string(),
            "怎么".to_string(),
            "什麼".to_string(),
            "什么".to_string(),
        ];
        assert_eq!(
            converter.convert_and_dedup(CharsetMode::Simplified, &inputs),
            vec!["怎么".to_string(), "什么".to_string()]
        );
    }
}
