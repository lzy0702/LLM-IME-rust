use std::collections::{HashMap, HashSet};

use crate::char_index::CharIndex;
use crate::dict::Dict;
use crate::engine::{InferenceEngine, TokenId};
use crate::pinyin::ZiIndL;

#[derive(Debug, Clone, PartialEq)]
pub struct ModelMatch {
    pub token: TokenId,
    pub text: String,
    pub prob: f64,
    pub pinyin: Vec<String>,
}

/// Inverted index over the model vocabulary: token -> per-character readings,
/// and first-syllable -> tokens.
#[derive(Debug, Default)]
pub struct ModelIndex {
    token_pinyin: HashMap<TokenId, Vec<Vec<String>>>,
    first_pinyin_token: HashMap<String, Vec<TokenId>>,
    token_text: HashMap<TokenId, String>,
    token_prior: HashMap<TokenId, f64>,
}

fn ziid_in_ziid(input: &ZiIndL, token_py: &[Vec<String>]) -> Option<(Vec<String>, usize)> {
    if input.len() < token_py.len() {
        return None;
    }
    let mut matched = Vec::with_capacity(token_py.len());
    let mut fuzzy_count = 0usize;
    for (i, readings) in token_py.iter().enumerate() {
        let input_group = &input[i];
        let mut found: Option<(String, bool)> = None;
        'exact: for reading in readings {
            for x in input_group {
                if !x.fuzzy && (x.ind == *reading || x.ind == "*") {
                    found = Some((x.ind.clone(), false));
                    break 'exact;
                }
            }
        }
        if found.is_none() {
            'fuzzy: for reading in readings {
                for x in input_group {
                    if x.fuzzy && x.ind == *reading {
                        found = Some((x.ind.clone(), true));
                        break 'fuzzy;
                    }
                }
            }
        }
        let (ind, is_fuzzy) = found?;
        if is_fuzzy {
            fuzzy_count += 1;
        }
        matched.push(ind);
    }
    Some((matched, fuzzy_count))
}

impl ModelIndex {
    pub fn build<E: InferenceEngine>(engine: &E, ci: &CharIndex) -> Self {
        Self::build_inner(engine, ci, None)
    }

    pub fn build_with_dict<E: InferenceEngine>(engine: &E, ci: &CharIndex, dict: &Dict) -> Self {
        Self::build_inner(engine, ci, Some(dict))
    }

    fn build_inner<E: InferenceEngine>(
        engine: &E,
        ci: &CharIndex,
        dict: Option<&Dict>,
    ) -> Self {
        let mut token_pinyin: HashMap<TokenId, Vec<Vec<String>>> = HashMap::new();
        let mut first_pinyin_token: HashMap<String, Vec<TokenId>> = HashMap::new();
        let mut token_text: HashMap<TokenId, String> = HashMap::new();
        let mut token_prior: HashMap<TokenId, f64> = HashMap::new();

        let n = engine.n_vocab();
        for raw_id in 0..n {
            let token = raw_id as TokenId;
            let raw_bytes = engine.token_piece_bytes(token);
            if raw_bytes.is_empty() {
                continue;
            }
            let piece = String::from_utf8_lossy(&raw_bytes).into_owned();
            if piece.is_empty() {
                continue;
            }
            let prior = if let Some(d) = dict {
                if let Some(first_ch) = piece.chars().next() {
                    let mut buf = [0u8; 4];
                    d.char_frequency(first_ch.encode_utf8(&mut buf))
                } else {
                    0.0
                }
            } else {
                0.0
            };
            token_prior.insert(token, prior);
            let pinyins = ci.trans(&piece);
            token_text.insert(token, piece);
            if pinyins.is_empty() {
                continue;
            }
            for fp in &pinyins[0] {
                first_pinyin_token.entry(fp.clone()).or_default().push(token);
            }
            token_pinyin.insert(token, pinyins);
        }

        Self {
            token_pinyin,
            first_pinyin_token,
            token_text,
            token_prior,
        }
    }

    pub fn token_text(&self, token: TokenId) -> &str {
        self.token_text.get(&token).map(String::as_str).unwrap_or("")
    }

    pub fn indexed_tokens(&self) -> usize {
        self.token_pinyin.len()
    }

    /// Returns the unnormalized sum of probabilities across the full vocabulary
    /// for all tokens whose first character can be read as `first_syllable`.
    pub fn pinyin_mass(&self, first_syllable: &str, probs: &[f32]) -> f64 {
        let Some(tokens) = self.first_pinyin_token.get(first_syllable) else {
            return 0.0;
        };
        let mut mass = 0.0_f64;
        for &token in tokens {
            if token >= 0 {
                let idx = token as usize;
                if idx < probs.len() {
                    mass += probs[idx] as f64;
                }
            }
        }
        mass
    }

    pub fn group_tokens_for(&self, inds: &[String], max_tokens: usize) -> Vec<TokenId> {
        let mut seen: HashSet<TokenId> = HashSet::new();
        let mut out: Vec<TokenId> = Vec::new();
        for ind in inds {
            let Some(tokens) = self.first_pinyin_token.get(ind) else {
                continue;
            };
            for &token in tokens {
                if seen.insert(token) {
                    out.push(token);
                }
            }
        }
        if out.len() <= max_tokens {
            return out;
        }
        out.sort_by(|&a, &b| {
            let va = self.token_prior.get(&a).copied().unwrap_or(0.0);
            let vb = self.token_prior.get(&b).copied().unwrap_or(0.0);
            vb.total_cmp(&va).then_with(|| a.cmp(&b))
        });
        out.truncate(max_tokens);
        out
    }

    /// Filters and normalizes matching tokens by pinyin, ordered by
    /// `(prob desc, token_id asc)`. When the top token's normalized probability
    /// is `< 0.9`, promotes the highest-prob multi-syllable longest-match word
    /// to index 0 before truncating to `max_results`.
    pub fn filter_by_pinyin(
        &self,
        groups: &ZiIndL,
        probs: &[f32],
        max_results: usize,
    ) -> Vec<ModelMatch> {
        if groups.is_empty() || probs.is_empty() || max_results == 0 {
            return Vec::new();
        }

        let mut candidate_tokens: HashSet<TokenId> = HashSet::new();
        for alt in &groups[0] {
            if let Some(tokens) = self.first_pinyin_token.get(&alt.ind) {
                candidate_tokens.extend(tokens.iter().copied());
            }
        }

        let mut result: Vec<(ModelMatch, usize)> = Vec::new();
        let mut score_sum = 0.0_f64;

        for token in candidate_tokens {
            if token < 0 {
                continue;
            }
            let idx = token as usize;
            if idx >= probs.len() {
                continue;
            }
            let Some(text) = self.token_text.get(&token) else {
                continue;
            };
            if text.is_empty() {
                continue;
            }
            let first = text.as_bytes()[0];
            if first == b'\t' || first == b'\n' || first == b' ' {
                continue;
            }
            let Some(token_py) = self.token_pinyin.get(&token) else {
                continue;
            };
            let Some((matched, fuzzy_count)) = ziid_in_ziid(groups, token_py) else {
                continue;
            };
            if matched.is_empty() {
                continue;
            }
            // Exclude incomplete English fragments (e.g. token "a" matching ind "a").
            if *text == matched[0] {
                continue;
            }
            let prob = probs[idx] as f64;
            score_sum += prob;
            result.push((
                ModelMatch {
                    token,
                    text: text.clone(),
                    prob,
                    pinyin: matched,
                },
                fuzzy_count,
            ));
        }

        if score_sum > 0.0 {
            for (m, _) in &mut result {
                m.prob /= score_sum;
            }
        }

        result.sort_by(|(a, fa), (b, fb)| {
            (*fa > 0)
                .cmp(&(*fb > 0))
                .then_with(|| fa.cmp(fb))
                .then_with(|| b.prob.total_cmp(&a.prob))
                .then_with(|| a.token.cmp(&b.token))
        });

        // Long-word-first promotion: since `result` is already sorted by
        // (exact-before-fuzzy, prob desc, token_id asc), strict `>` selects the highest-prob
        // (and lowest token_id on tie) among the longest matches.
        if !result.is_empty() && result[0].0.prob < 0.9 {
            let allow_fuzzy_promo = result[0].1 > 0;
            let mut max_len = 0usize;
            let mut long_idx = 0usize;
            for (i, (m, fc)) in result.iter().enumerate() {
                if !allow_fuzzy_promo && *fc > 0 {
                    continue;
                }
                if m.pinyin.len() > max_len {
                    max_len = m.pinyin.len();
                    long_idx = i;
                }
            }
            if max_len > 1 && long_idx != 0 {
                let longest = result.remove(long_idx);
                result.insert(0, longest);
            }
        }

        result.truncate(max_results);
        result.into_iter().map(|(m, _)| m).collect()
    }
}
