use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use indexmap::IndexSet;

use crate::char_index::{CharIndex, char_score_with_fuzzy};
use crate::dict::{Dict, FUZZY_SYLLABLE_COST_PENALTY, LatticePenalties, SyllableLattice};
use crate::model_index::{ModelIndex, ModelMatch};
use crate::pinyin::{
    PinyinOptions, PinyinSegmentation, ScoreCallbacks, SegmentationKind, ZiIndAndKey, ZiIndL,
    pinyin_segmentations_with_scores,
};
use crate::user_lexicon::{BoostableCandidate, NGRAM_B_NG, UserLexicon};

#[derive(Debug, Clone, PartialEq)]
pub struct RankedCandidate {
    pub word: String,
    pub score: f64,
    pub pinyin: Vec<String>,
    pub remain_keys: Vec<String>,
    pub preedit: String,
    pub consumed_keys: usize,
    pub model_prob: Option<f64>,
    pub model_sentence: bool,
}

impl BoostableCandidate for RankedCandidate {
    fn candidate_word(&self) -> &str {
        &self.word
    }

    fn candidate_score_mut(&mut self) -> &mut f64 {
        &mut self.score
    }
}

/// Long-sentence completion result returned by the backend completer callback.
#[derive(Debug, Clone, PartialEq)]
pub struct SentenceCompletion {
    pub word: String,
    pub pinyin: Vec<String>,
    pub prob: f64,
}

/// Callback that decodes the remaining syllables after `seed` and returns one completed sentence.
pub type SentenceCompleter<'a> =
    dyn Fn(&ModelMatch, &ZiIndL) -> Option<SentenceCompletion> + 'a;

fn join_preedit(groups: &[ZiIndAndKey]) -> String {
    let mut s = String::new();
    for (i, g) in groups.iter().enumerate() {
        if i > 0 {
            s.push(' ');
        }
        s.push_str(&g.key);
    }
    s
}

fn consumed_keys(groups: &[ZiIndAndKey]) -> usize {
    groups.iter().map(|g| g.key.len()).sum()
}

fn primary_inds(groups: &ZiIndL, from: usize) -> Vec<String> {
    groups[from..].iter().map(|g| g[0].ind.clone()).collect()
}

fn join_str(items: &[String], sep: &str) -> String {
    items.join(sep)
}

fn build_lattice_with_penalties(
    groups: &ZiIndL,
) -> (Option<SyllableLattice>, Option<LatticePenalties>) {
    let mut alt_sets: SyllableLattice = Vec::with_capacity(groups.len());
    let mut penalty_maps: LatticePenalties = Vec::with_capacity(groups.len());
    let mut has_alt = false;
    let mut has_penalty = false;
    for group in groups {
        let mut set = IndexSet::new();
        let mut exact_inds: HashSet<&str> = HashSet::new();
        for v in group {
            if !v.ind.is_empty() && !v.fuzzy {
                exact_inds.insert(v.ind.as_str());
            }
        }
        let mut pmap: HashMap<String, f64> = HashMap::new();
        for v in group {
            if !v.ind.is_empty() {
                set.insert(v.ind.clone());
                if v.fuzzy && !exact_inds.contains(v.ind.as_str()) {
                    pmap.insert(v.ind.clone(), FUZZY_SYLLABLE_COST_PENALTY);
                    has_penalty = true;
                }
            }
        }
        if set.len() > 1 {
            has_alt = true;
        }
        alt_sets.push(set);
        penalty_maps.push(pmap);
    }
    let lattice = if has_alt { Some(alt_sets) } else { None };
    let penalties = if has_penalty {
        Some(penalty_maps)
    } else {
        None
    };
    (lattice, penalties)
}

fn count_fuzzy_syllables(groups: &ZiIndL, syllables: &[String]) -> usize {
    let len = groups.len().min(syllables.len());
    let mut fuzzy = 0usize;
    for i in 0..len {
        let target = &syllables[i];
        if target == "*" {
            continue;
        }
        let exact_match = groups[i]
            .iter()
            .any(|v| !v.fuzzy && (v.ind == *target || v.ind == "*"));
        if !exact_match {
            fuzzy += 1;
        }
    }
    fuzzy
}

fn tier(cand: &RankedCandidate, input_len: usize) -> u8 {
    if input_len > 1 && cand.remain_keys.is_empty() && cand.pinyin.len() > 1 {
        0
    } else if cand.pinyin.len() > 1 {
        1
    } else {
        2
    }
}

/// Learned-user-word score floor curve.
/// Under V2, non-static words with `count >= 3` enter `[0.62, 0.78]` rising smoothly with
/// `log2(count / 3) / 4` (saturating at `count = 48`). Otherwise returns the legacy noise floor.
pub fn user_word_score(count: u32, static_word: bool, v2_enabled: bool) -> f64 {
    if v2_enabled && !static_word && count >= 3 {
        let t = ((count as f64 / 3.0).log2() / 4.0).min(1.0);
        0.62 + 0.16 * t
    } else {
        0.0001 * (1.0 + ((count as f64 + 1.0).log2()).min(3.0))
    }
}

/// Tiered candidate sort:
/// - Tier 0: full-coverage multi-syllable
/// - Tier 1: multi-syllable prefix
/// - Tier 2: single-syllable
///
/// Within each tier: `score desc -> pinyin.len() desc -> (V2=1: word UTF-8 byte asc)`.
pub fn sort_tiered(list: &mut [RankedCandidate], input_len: usize, v2_ties: bool) {
    list.sort_by(|a, b| {
        let ta = tier(a, input_len);
        let tb = tier(b, input_len);
        if ta != tb {
            return ta.cmp(&tb);
        }
        if a.score != b.score {
            return b.score.partial_cmp(&a.score).unwrap_or(Ordering::Equal);
        }
        if a.pinyin.len() != b.pinyin.len() {
            return b.pinyin.len().cmp(&a.pinyin.len());
        }
        if v2_ties {
            a.word.as_bytes().cmp(b.word.as_bytes())
        } else {
            Ordering::Equal
        }
    });
}

/// Candidate generation core (mirror of C++ `CandidateEngine`).
pub struct CandidateEngine<'a> {
    dict: &'a Dict,
    ci: &'a CharIndex,
    model: Option<&'a ModelIndex>,
}

impl<'a> CandidateEngine<'a> {
    pub fn new(dict: &'a Dict, ci: &'a CharIndex, model: Option<&'a ModelIndex>) -> Self {
        Self { dict, ci, model }
    }

    /// Generates ranked candidates for `keys`.
    ///
    /// - `tail`: committed tail for the conditional n-gram boost. Pure-Chinese calls pass
    ///   `Some(tail)` as the sole boost owner; the mixed-input path passes `None` and boosts
    ///   once at `build_mixed_candidates`' exit.
    pub fn generate(
        &self,
        keys: &str,
        op: &PinyinOptions,
        last_result: Option<&[f32]>,
        completer: Option<&SentenceCompleter<'_>>,
        lexicon: Option<&UserLexicon>,
        tail: Option<&str>,
    ) -> Vec<RankedCandidate> {
        let pair_fn = |a: &str, b: &str| self.dict.syllable_pair_score(a, b);
        let syl_fn = |s: &str| self.dict.syllable_score(s);
        let scores = ScoreCallbacks {
            syllable_pair_score: Some(&pair_fn),
            syllable_score: Some(&syl_fn),
        };
        let segs = pinyin_segmentations_with_scores(keys, op, &scores, 3);
        if segs.is_empty() || segs[0].groups.is_empty() || segs[0].groups[0].is_empty() {
            return Vec::new();
        }
        let primary = &segs[0].groups;
        let input_len = primary.len();

        let mut c: Vec<RankedCandidate> = Vec::new();
        let base_syll = primary_inds(primary, 0);
        let first_group_items: Vec<ZiIndAndKey> =
            primary.iter().map(|g| g[0].clone()).collect();
        let full_preedit = join_preedit(&first_group_items);
        let full_keys: usize = primary.iter().map(|g| g[0].key.len()).sum();

        // Syllable lattice for jianpin / half-pinyin / fuzzy (one key span -> multiple syllables).
        let (lattice_owned, penalties_owned) = build_lattice_with_penalties(primary);
        let lattice = lattice_owned.as_ref();
        let penalties = penalties_owned.as_deref();
        let lattice_words = self.dict.lookup_words_weighted(
            &base_syll,
            if lattice.is_some() { 16 } else { 8 },
            lattice,
            penalties,
            lexicon,
        );

        struct SentenceCand {
            word: String,
            syllables: Vec<String>,
            cost: f64,
            fuzzy_count: usize,
        }
        let mut sentence_cands: Vec<SentenceCand> = Vec::new();
        let best_path = self.dict.segment_sentence_k(&base_syll, 1, None, lexicon);
        if let Some(p0) = best_path.first() {
            sentence_cands.push(SentenceCand {
                word: p0.words.concat(),
                syllables: p0.syllables.clone(),
                cost: p0.cost,
                fuzzy_count: 0,
            });
        }
        if lattice.is_some() {
            for entry in &lattice_words {
                if entry.syllables.len() == input_len {
                    let fc = count_fuzzy_syllables(primary, &entry.syllables);
                    sentence_cands.push(SentenceCand {
                        word: entry.word.clone(),
                        syllables: entry.syllables.clone(),
                        cost: entry.cost + fc as f64 * FUZZY_SYLLABLE_COST_PENALTY
                            - UserLexicon::overlay_delta(lexicon, &entry.word),
                        fuzzy_count: fc,
                    });
                    break;
                }
            }
        }

        // Alternative whole-sentence DP loop: strictly skip SegmentationKind::Corrected
        // for si >= 1 (aligning with C++ candidates.cpp:143).
        let mut seen_segs: HashSet<String> = HashSet::new();
        seen_segs.insert(join_str(&base_syll, "'"));
        struct AltSentence<'s> {
            seg: &'s PinyinSegmentation,
            syll: Vec<String>,
        }
        let mut alt_sentences: Vec<AltSentence<'_>> = Vec::new();
        for seg in segs.iter().skip(1) {
            if seg.kind == SegmentationKind::Corrected {
                continue;
            }
            let mut syll = Vec::with_capacity(seg.groups.len());
            let mut ok = true;
            for g in &seg.groups {
                if g.is_empty() || g[0].ind.is_empty() {
                    ok = false;
                    break;
                }
                syll.push(g[0].ind.clone());
            }
            if !ok || syll.len() != seg.groups.len() {
                continue;
            }
            let seg_key = join_str(&syll, "'");
            if !seen_segs.insert(seg_key) {
                continue;
            }
            alt_sentences.push(AltSentence {
                seg,
                syll: syll.clone(),
            });
            let path = self.dict.segment_sentence_k(&syll, 1, None, lexicon);
            if let Some(p0) = path.first() {
                sentence_cands.push(SentenceCand {
                    word: p0.words.concat(),
                    syllables: p0.syllables.clone(),
                    cost: p0.cost,
                    fuzzy_count: 0,
                });
            }
        }

        sentence_cands.sort_by(|a, b| a.cost.partial_cmp(&b.cost).unwrap_or(Ordering::Equal));
        let mut seen_words: HashSet<String> = HashSet::new();
        let mut ordered: Vec<SentenceCand> = Vec::new();
        for sc in sentence_cands {
            if seen_words.insert(sc.word.clone()) {
                ordered.push(sc);
            }
        }
        for (rank, sc) in ordered.iter().enumerate() {
            if rank > 0 && sc.fuzzy_count > 0 {
                continue;
            }
            c.push(RankedCandidate {
                word: sc.word.clone(),
                score: 0.99 - rank as f64 * 0.005,
                pinyin: sc.syllables.clone(),
                remain_keys: Vec::new(),
                preedit: full_preedit.clone(),
                consumed_keys: full_keys,
                model_prob: None,
                model_sentence: false,
            });
        }

        // Dictionary prefix words (multi-character), ordered by frequency.
        for entry in &lattice_words {
            let l = entry.syllables.len();
            if l > input_len {
                continue;
            }
            let cover: Vec<ZiIndAndKey> = primary[..l].iter().map(|g| g[0].clone()).collect();
            let rmpy = primary_inds(primary, l);
            let preedit = if rmpy.is_empty() {
                join_preedit(&cover)
            } else {
                format!("{} ", join_preedit(&cover))
            };
            let delta = UserLexicon::overlay_delta(lexicon, &entry.word);
            let norm = ((1.0 + entry.freq).log10() + delta).div_euclid_or_clamp();
            let fc = count_fuzzy_syllables(primary, &entry.syllables);
            let score = if fc == 0 {
                0.6 + 0.35 * norm
            } else {
                (0.20 + 0.35 * norm - 0.05 * ((fc - 1).min(3) as f64)).max(0.05)
            };
            c.push(RankedCandidate {
                word: entry.word.clone(),
                score,
                pinyin: entry.syllables.clone(),
                remain_keys: rmpy,
                preedit,
                consumed_keys: consumed_keys(&cover),
                model_prob: None,
                model_sentence: false,
            });
        }

        // Alternative-segmentation prefix words (small penalty vs the primary reading).
        for (ai, alt) in alt_sentences.iter().enumerate() {
            let penalty = 0.005 + ai as f64 * 0.005;
            for entry in self.dict.lookup_words(&alt.syll, 4, None, lexicon) {
                let l = entry.syllables.len();
                if alt.seg.groups.len() < l {
                    continue;
                }
                let cover: Vec<ZiIndAndKey> =
                    alt.seg.groups[..l].iter().map(|g| g[0].clone()).collect();
                let rmpy: Vec<String> = alt.syll[l..].to_vec();
                let preedit = if rmpy.is_empty() {
                    join_preedit(&cover)
                } else {
                    format!("{} ", join_preedit(&cover))
                };
                let delta = UserLexicon::overlay_delta(lexicon, &entry.word);
                let score =
                    0.6 + 0.35 * ((1.0 + entry.freq).log10() + delta).div_euclid_or_clamp()
                        - penalty;
                c.push(RankedCandidate {
                    word: entry.word.clone(),
                    score,
                    pinyin: entry.syllables.clone(),
                    remain_keys: rmpy,
                    preedit,
                    consumed_keys: consumed_keys(&cover),
                    model_prob: None,
                    model_sentence: false,
                });
            }
        }

        // Model single-token candidates ranked by context probability.
        // Probe a wider window (64) to attach exact single-token `model_prob` to full-coverage
        // Tier-0 dictionary words (preventing 2-char single-BPE-token homophone dead-zones when
        // single-character tokens occupy the top-8 slots), while still emitting at most 8
        // standalone model candidates.
        if let (Some(model), Some(probs)) = (self.model, last_result.filter(|p| !p.is_empty())) {
            let all_matches = model.filter_by_pinyin(primary, probs, 64);
            for cand in &mut c {
                if cand.remain_keys.is_empty()
                    && cand.pinyin.len() == input_len
                    && cand.model_prob.is_none()
                    && let Some(m) = all_matches
                        .iter()
                        .find(|m| m.pinyin.len() == input_len && m.text == cand.word)
                {
                    cand.model_prob = Some(m.prob);
                }
            }
            let matches = &all_matches[..all_matches.len().min(8)];
            if let (Some(first_match), Some(comp_fn)) = (
                matches.first().filter(|m| m.pinyin.len() < primary.len()),
                completer,
            ) {
                let rest: ZiIndL = primary[first_match.pinyin.len()..].to_vec();
                if let Some(completion) = comp_fn(first_match, &rest) {
                            let matched_len = completion.pinyin.len();
                            if matched_len > 1 && matched_len <= primary.len() {
                                let cover: Vec<ZiIndAndKey> =
                                    primary[..matched_len].iter().map(|g| g[0].clone()).collect();
                                let rmpy = primary_inds(primary, matched_len);
                                let preedit = if rmpy.is_empty() {
                                    join_preedit(&cover)
                                } else {
                                    format!("{} ", join_preedit(&cover))
                                };
                                c.push(RankedCandidate {
                                    word: completion.word,
                                    score: 0.9,
                                    pinyin: completion.pinyin,
                                    remain_keys: rmpy,
                                    preedit,
                                    consumed_keys: consumed_keys(&cover),
                                    model_prob: Some(completion.prob),
                                    model_sentence: true,
                                });
                            }
                }
            }
            for m in matches {
                let cover_len = m.pinyin.len().min(primary.len());
                let cover: Vec<ZiIndAndKey> =
                    primary[..cover_len].iter().map(|g| g[0].clone()).collect();
                let rmpy = primary_inds(primary, cover_len);
                let preedit = if rmpy.is_empty() {
                    join_preedit(&cover)
                } else {
                    format!("{} ", join_preedit(&cover))
                };
                let fc = count_fuzzy_syllables(primary, &m.pinyin);
                let score = if m.pinyin.len() == 1 {
                    self.ci
                        .zi_score_for_reading_fuzzy(&m.text, &m.pinyin[0], fc > 0)
                } else if fc == 0 {
                    m.prob
                } else {
                    (m.prob * 0.5).min(0.55)
                };
                c.push(RankedCandidate {
                    word: m.text.clone(),
                    score,
                    pinyin: m.pinyin.clone(),
                    remain_keys: rmpy,
                    preedit,
                    consumed_keys: consumed_keys(&cover),
                    model_prob: Some(m.prob),
                    model_sentence: false,
                });
            }
        }

        // Single-character candidates from the full reading index.
        let first_group = &primary[0];
        let whole_syllable = input_len == 1
            && first_group.iter().any(|v| !v.fuzzy)
            && first_group
                .iter()
                .filter(|v| !v.fuzzy)
                .all(|v| v.ind == v.key);
        let per_syllable = if whole_syllable {
            usize::MAX
        } else if first_group.len() == 1 {
            24
        } else {
            8
        };
        let char_total = if whole_syllable {
            usize::MAX
        } else if first_group.len() == 1 {
            24
        } else {
            96
        };
        let mut char_count = 0usize;
        let rest_inds = primary_inds(primary, 1);
        for py in first_group {
            let chars = self.ci.lookup(&py.ind);
            for (i, entry) in chars.iter().enumerate() {
                if i >= per_syllable || char_count >= char_total {
                    break;
                }
                let preedit = if input_len > 1 {
                    format!("{} ", py.key)
                } else {
                    py.key.clone()
                };
                c.push(RankedCandidate {
                    word: entry.ch.clone(),
                    score: char_score_with_fuzzy(entry.freq, entry.group, py.fuzzy),
                    pinyin: vec![py.ind.clone()],
                    remain_keys: rest_inds.clone(),
                    preedit,
                    consumed_keys: py.key.len(),
                    model_prob: None,
                    model_sentence: false,
                });
                char_count += 1;
            }
        }

        // User words: emit matching learned words and raise matching candidate score floors.
        if let Some(lex) = lexicon.filter(|l| !l.counts().is_empty()) {
            let first_syllables: Vec<String> =
                first_group.iter().map(|v| v.ind.clone()).collect();
            let v2 = lex.v2_enabled();
            for hit in lex.lookup_by_first_syllable(self.ci, &first_syllables) {
                if hit.readings.is_empty() || hit.readings.len() > primary.len() {
                    continue;
                }
                let mut matched: Vec<ZiIndAndKey> = Vec::with_capacity(hit.readings.len());
                let mut ok = true;
                let mut fuzzy_hits = 0usize;
                for (i, readings_at_i) in hit.readings.iter().enumerate() {
                    let mut found: Option<ZiIndAndKey> = None;
                    'exact: for reading in readings_at_i {
                        for x in &primary[i] {
                            if !x.fuzzy && x.ind == *reading {
                                found = Some(x.clone());
                                break 'exact;
                            }
                        }
                    }
                    if found.is_none() {
                        'fuzzy: for reading in readings_at_i {
                            for x in &primary[i] {
                                if x.fuzzy && x.ind == *reading {
                                    found = Some(x.clone());
                                    break 'fuzzy;
                                }
                            }
                        }
                    }
                    if let Some(m) = found {
                        if m.fuzzy {
                            fuzzy_hits += 1;
                        }
                        matched.push(m);
                    } else {
                        ok = false;
                        break;
                    }
                }
                if !ok || matched.is_empty() {
                    continue;
                }
                let static_word = v2 && hit.count >= 3 && self.dict.contains_word(hit.word);
                let rmpy = primary_inds(primary, matched.len());
                let preedit = if rmpy.is_empty() {
                    join_preedit(&matched)
                } else {
                    format!("{} ", join_preedit(&matched))
                };
                let raw_score = user_word_score(hit.count, static_word, v2);
                let score = if fuzzy_hits > 0 {
                    if matched.len() == 1 {
                        self.ci
                            .zi_score_for_reading_fuzzy(hit.word, &matched[0].ind, true)
                    } else {
                        raw_score.min(0.55)
                    }
                } else {
                    raw_score
                };
                c.push(RankedCandidate {
                    word: hit.word.to_string(),
                    score,
                    pinyin: matched.iter().map(|g| g.ind.clone()).collect(),
                    remain_keys: rmpy,
                    preedit,
                    consumed_keys: consumed_keys(&matched),
                    model_prob: Some(0.0),
                    model_sentence: false,
                });
            }
            for cand in &mut c {
                if let Some(&count) = lex.counts().get(&cand.word) {
                    let static_word = if v2 && count >= 3 {
                        self.dict.contains_word(&cand.word)
                    } else {
                        true
                    };
                    let fc = count_fuzzy_syllables(primary, &cand.pinyin);
                    let floor = user_word_score(count, static_word, v2);
                    if fc > 0 {
                        if cand.pinyin.len() > 1 {
                            cand.score = cand.score.max(floor.min(0.55));
                        }
                    } else {
                        cand.score = cand.score.max(floor);
                    }
                }
            }
        }

        // External conditional n-gram boost (pure-Chinese sole owner; no-op when V2=0).
        if let (Some(lex), Some(t)) = (lexicon, tail) {
            lex.apply_ngram_boost(&mut c, t);
        }

        let v2_ties = lexicon.is_some_and(UserLexicon::v2_enabled);
        sort_tiered(&mut c, input_len, v2_ties);

        // Deduplicate by word, keeping the highest score and preserving model metadata.
        let mut kept: HashMap<String, usize> = HashMap::new();
        let mut deduped: Vec<RankedCandidate> = Vec::new();
        for cand in c {
            if let Some(&idx) = kept.get(&cand.word) {
                let k = &mut deduped[idx];
                if k.model_prob.is_none() && cand.model_prob.is_some() {
                    k.model_prob = cand.model_prob;
                }
                continue;
            }
            kept.insert(cand.word.clone(), deduped.len());
            deduped.push(cand);
        }

        // Homophone override gate.
        // When a non-empty prior context (`tail`) is active, full-coverage multi-syllable single
        // BPE tokens (e.g. 2-char `公式` vs `共识`, `不在` vs `不再`) also participate strictly via
        // relative probability ratio (`prob / dict_prob >= 4.0` and `cost_diff <= 0.5`).
        let has_context = tail.is_some_and(|t| !t.trim().is_empty());
        if input_len > 1
            && !ordered.is_empty()
            && !deduped.is_empty()
            && promote_homophone_with_options(
                self.dict,
                &ordered[0].syllables,
                &ordered[0].word,
                &mut deduped,
                false,
                has_context,
                lexicon,
            )
        {
            sort_tiered(&mut deduped, input_len, v2_ties);
        }

        deduped
    }
}

trait DictScoreNorm {
    fn div_euclid_or_clamp(self) -> f64;
}

impl DictScoreNorm for f64 {
    #[inline]
    fn div_euclid_or_clamp(self) -> f64 {
        (self / 6.0).min(1.0)
    }
}

/// Dictionary K-best margin for a syllable run (`second_best.cost - best.cost`; `f64::INFINITY`
/// when fewer than 2 paths or fewer than 2 syllables are available).
pub fn dict_path_margin(
    dict: &Dict,
    syllables: &[String],
    overlay: Option<&UserLexicon>,
) -> f64 {
    if syllables.len() < 2 {
        return f64::INFINITY;
    }
    let paths = dict.segment_sentence_k(syllables, 4, None, overlay);
    if paths.len() < 2 {
        return f64::INFINITY;
    }
    paths[1].cost - paths[0].cost
}

/// Homophone override gate. Mutates scores only; returns `true` when a candidate was promoted
/// (callers should re-sort).
///
/// When `overlay` has V2 enabled, promoted score is `1.0 + NGRAM_B_NG` (`1.05`).
/// Otherwise promoted score is `1.0`.
pub fn promote_homophone(
    dict: &Dict,
    syllables: &[String],
    dict_word: &str,
    candidates: &mut [RankedCandidate],
    allow_word_level: bool,
    overlay: Option<&UserLexicon>,
) -> bool {
    promote_homophone_with_options(
        dict,
        syllables,
        dict_word,
        candidates,
        allow_word_level,
        false,
        overlay,
    )
}

/// Extended homophone promotion gate supporting contextual single-BPE-token ratio comparisons
/// (`allow_ratio_single_token = true`) without affecting zero-context unconditioned priors.
pub fn promote_homophone_with_options(
    dict: &Dict,
    syllables: &[String],
    dict_word: &str,
    candidates: &mut [RankedCandidate],
    allow_word_level: bool,
    allow_ratio_single_token: bool,
    overlay: Option<&UserLexicon>,
) -> bool {
    let n = syllables.len();
    if dict_word.is_empty() || n < 2 {
        return false;
    }
    let covers = |cand: &RankedCandidate| cand.remain_keys.is_empty() && cand.pinyin == syllables;

    let mut considered: Vec<usize> = Vec::new();
    for (idx, cand) in candidates.iter().enumerate() {
        if cand.word != dict_word
            && cand.model_prob.is_some()
            && covers(cand)
            && (allow_word_level || cand.model_sentence || allow_ratio_single_token)
        {
            considered.push(idx);
        }
    }
    if considered.is_empty() {
        return false;
    }

    let paths = dict.segment_sentence_k(syllables, 4, None, overlay);
    if paths.is_empty() {
        return false;
    }
    let best_cost = paths[0].cost;
    let path_for = |word: &str| paths.iter().find(|p| p.words.concat() == word);
    if path_for(dict_word).is_none() {
        return false;
    }

    let dict_prob: Option<f64> = candidates
        .iter()
        .filter(|cand| cand.word == dict_word && covers(cand))
        .filter_map(|cand| cand.model_prob)
        .reduce(f64::max);

    let mut best_idx: Option<usize> = None;
    let mut best_confidence = -1.0_f64;
    for idx in considered {
        let cand = &candidates[idx];
        let Some(path) = path_for(&cand.word) else {
            continue;
        };
        if path.cost - best_cost > 0.5 {
            continue;
        }
        let prob = cand.model_prob.unwrap_or(0.0);
        let geomean = prob.powf(1.0 / n as f64);
        let (has_ratio, ratio) = match dict_prob {
            Some(dp) if dp > 0.0 => (true, prob / dp),
            _ => (false, 0.0),
        };
        let only_ratio_eligible = !allow_word_level && !cand.model_sentence;
        let confident = if has_ratio {
            ratio >= 4.0
        } else {
            !only_ratio_eligible && geomean >= 0.3
        };
        if !confident {
            continue;
        }
        let confidence = if has_ratio { ratio } else { geomean };
        if confidence > best_confidence {
            best_confidence = confidence;
            best_idx = Some(idx);
        }
    }

    let Some(idx) = best_idx else {
        return false;
    };
    candidates[idx].score = if overlay.is_some_and(UserLexicon::v2_enabled) {
        1.0 + NGRAM_B_NG
    } else {
        1.0
    };
    true
}
