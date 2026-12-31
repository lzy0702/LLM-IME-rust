use std::collections::HashSet;
use std::fs;
use std::path::Path;

use crate::BeError;

/// English word list used to decide whether an ASCII letter run is an English literal
/// (`apps/server/assets/dict/en_words.txt`, lowercase `a-z`, 2+ letters).
#[derive(Debug, Clone, Default)]
pub struct EnglishLexicon {
    words: HashSet<String>,
    sorted: Vec<String>,
    loaded: bool,
}

impl EnglishLexicon {
    pub fn empty() -> Self {
        Self::default()
    }

    pub fn load(en_words_path: &Path) -> Result<Self, BeError> {
        let content = fs::read_to_string(en_words_path).map_err(|e| {
            BeError::Io(format!(
                "failed to read English lexicon {}: {e}",
                en_words_path.display()
            ))
        })?;
        let lex = Self::from_str_list(&content);
        if !lex.loaded {
            return Err(BeError::Parse(format!(
                "English lexicon yielded no valid entries: {}",
                en_words_path.display()
            )));
        }
        Ok(lex)
    }

    pub fn from_str_list(content: &str) -> Self {
        let mut words = HashSet::new();
        for raw_line in content.lines() {
            let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let mut word = String::with_capacity(line.len());
            let mut valid = true;
            for b in line.bytes() {
                if b == b' ' || b == b'\t' {
                    continue;
                }
                if !b.is_ascii_lowercase() {
                    valid = false;
                    break;
                }
                word.push(b as char);
            }
            if !valid || word.len() < 2 {
                continue;
            }
            words.insert(word);
        }
        let mut sorted: Vec<String> = words.iter().cloned().collect();
        sorted.sort();
        let loaded = !sorted.is_empty();
        Self {
            words,
            sorted,
            loaded,
        }
    }

    pub fn contains(&self, word: &str) -> bool {
        self.words.contains(word)
    }

    /// True when some word in the sorted lexicon starts with `prefix`.
    pub fn has_prefix(&self, prefix: &str) -> bool {
        if prefix.is_empty() || self.sorted.is_empty() {
            return false;
        }
        let idx = self.sorted.partition_point(|w| w.as_str() < prefix);
        self.sorted
            .get(idx)
            .is_some_and(|w| w.starts_with(prefix))
    }

    /// Returns up to `limit` lexicon words starting with `prefix`, in sorted order.
    pub fn prefix_matches(&self, prefix: &str, limit: usize) -> Vec<String> {
        if prefix.is_empty() || limit == 0 || self.sorted.is_empty() {
            return Vec::new();
        }
        let idx = self.sorted.partition_point(|w| w.as_str() < prefix);
        let mut out = Vec::new();
        for word in &self.sorted[idx..] {
            if !word.starts_with(prefix) {
                break;
            }
            out.push(word.clone());
            if out.len() >= limit {
                break;
            }
        }
        out
    }

    pub fn is_loaded(&self) -> bool {
        self.loaded
    }

    pub fn len(&self) -> usize {
        self.words.len()
    }

    pub fn is_empty(&self) -> bool {
        self.words.is_empty()
    }
}
