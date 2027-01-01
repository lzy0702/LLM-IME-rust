use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use crate::candidates::{RankedCandidate, dict_path_margin, promote_homophone};
use crate::dict::Dict;
use crate::english::EnglishLexicon;
use crate::mixed_input::{MixedSegment, MixedSplit, MixedSplitKind};
use crate::pinyin::{PinyinSegmentation, SegmentationKind};
use crate::user_lexicon::UserLexicon;

const MAX_MIXED_CANDIDATES: usize = 60;
const RAW_LITERAL_SCORE: f64 = 0.00002;
const PURE_CHINESE_SCORE: f64 = 0.00001;
const MULTI_RUN_PER_RUN: usize = 3;
const MULTI_RUN_COMBOS: usize = 12;
const ENGLISH_PREFIX_SCORE: f64 = 0.5;

pub struct MixedEnv<'a> {
    pub dict: &'a Dict,
    pub english: &'a EnglishLexicon,
    /// Raw candidates for one pinyin run (sorted tiered, no charset conversion).
    pub segment_candidates: &'a dyn Fn(&str, bool) -> Vec<RankedCandidate>,
    /// Segmentations for a run; `no_correct = true` disables autocorrect (pure-Chinese fallback).
    pub segmentations: &'a dyn Fn(&str, bool) -> Vec<PinyinSegmentation>,
    /// Frequency overlay for dict sentences / homophone gate / path margin; the n-gram boost
    /// happens at most once at `build_mixed_candidates`' exit (`tail`), never inside `generate`.
    pub lexicon: Option<&'a UserLexicon>,
    pub tail: Option<&'a str>,
}

struct RunPlan {
    seg_index: usize,
    syllables: Vec<String>,
    dict_word: String,
    covering: Vec<RankedCandidate>,
    partial: Vec<RankedCandidate>,
}

fn join_preedit(left: &str, right: &str) -> String {
    if left.is_empty() {
        right.to_string()
    } else if right.is_empty() {
        left.to_string()
    } else {
        format!("{left} {right}")
    }
}

fn dedupe_and_sort(
    mut candidates: Vec<RankedCandidate>,
    lexicon: Option<&UserLexicon>,
) -> Vec<RankedCandidate> {
    let v2_ties = lexicon.is_some_and(UserLexicon::v2_enabled);
    candidates.sort_by(|a, b| {
        if a.score != b.score {
            return b.score.partial_cmp(&a.score).unwrap_or(Ordering::Equal);
        }
        if v2_ties {
            a.word.as_bytes().cmp(b.word.as_bytes())
        } else {
            Ordering::Equal
        }
    });
    let mut by_word: HashMap<String, usize> = HashMap::new();
    let mut out: Vec<RankedCandidate> =
        Vec::with_capacity(candidates.len().min(MAX_MIXED_CANDIDATES));
    for cand in candidates {
        if cand.word.is_empty() {
            continue;
        }
        if let Some(&idx) = by_word.get(&cand.word) {
            let kept = &mut out[idx];
            if kept.model_prob.is_none() && cand.model_prob.is_some() {
                kept.model_prob = cand.model_prob;
            }
            if !kept.model_sentence && cand.model_sentence {
                kept.model_sentence = true;
            }
            continue;
        }
        by_word.insert(cand.word.clone(), out.len());
        out.push(cand);
        if out.len() >= MAX_MIXED_CANDIDATES {
            break;
        }
    }
    out
}

fn primary_syllables(segs: &[PinyinSegmentation]) -> Option<Vec<String>> {
    let primary = segs.first()?;
    let mut syllables = Vec::with_capacity(primary.groups.len());
    for group in &primary.groups {
        let first = group.first()?;
        if first.ind.is_empty() {
            return None;
        }
        syllables.push(first.ind.clone());
    }
    Some(syllables)
}

fn dict_sentence(dict: &Dict, syllables: &[String], overlay: Option<&UserLexicon>) -> String {
    let paths = dict.segment_sentence_k(syllables, 1, None, overlay);
    paths.first().map(|p| p.words.concat()).unwrap_or_default()
}

fn dict_candidate(
    keys: &str,
    syllables: &[String],
    word: &str,
    preedit: &str,
) -> RankedCandidate {
    RankedCandidate {
        word: word.to_string(),
        score: 0.99,
        pinyin: syllables.to_vec(),
        remain_keys: Vec::new(),
        preedit: preedit.to_string(),
        consumed_keys: keys.len(),
        model_prob: None,
        model_sentence: false,
    }
}

fn pure_chinese_candidate(
    keys: &str,
    dict: &Dict,
    segs: &[PinyinSegmentation],
    overlay: Option<&UserLexicon>,
) -> Option<RankedCandidate> {
    let syllables = primary_syllables(segs)?;
    let word = dict_sentence(dict, &syllables, overlay);
    if word.is_empty() {
        return None;
    }
    let mut preedit = String::new();
    for (i, group) in segs[0].groups.iter().enumerate() {
        if i > 0 {
            preedit.push(' ');
        }
        preedit.push_str(&group[0].key);
    }
    Some(RankedCandidate {
        word,
        score: PURE_CHINESE_SCORE,
        pinyin: syllables,
        remain_keys: Vec::new(),
        preedit,
        consumed_keys: keys.len(),
        model_prob: None,
        model_sentence: false,
    })
}

fn literal_candidate(keys: &str, text: &str) -> RankedCandidate {
    RankedCandidate {
        word: text.to_string(),
        score: 0.99,
        pinyin: vec![text.to_string()],
        remain_keys: Vec::new(),
        preedit: text.to_string(),
        consumed_keys: keys.len(),
        model_prob: None,
        model_sentence: false,
    }
}

fn raw_literal_candidate(keys: &str, text: &str) -> RankedCandidate {
    RankedCandidate {
        word: text.to_string(),
        score: RAW_LITERAL_SCORE,
        pinyin: vec![text.to_string()],
        remain_keys: Vec::new(),
        preedit: text.to_string(),
        consumed_keys: keys.len(),
        model_prob: None,
        model_sentence: false,
    }
}

fn is_covering(cand: &RankedCandidate, syllable_count: usize) -> bool {
    cand.remain_keys.is_empty() && cand.pinyin.len() == syllable_count
}

fn plan_run(
    seg: &MixedSegment,
    seg_index: usize,
    env: &MixedEnv<'_>,
    call_segment_cands: bool,
    use_commit_offset_model: bool,
    promote_run_homophones: bool,
) -> RunPlan {
    let mut plan = RunPlan {
        seg_index,
        syllables: Vec::new(),
        dict_word: String::new(),
        covering: Vec::new(),
        partial: Vec::new(),
    };
    if seg.partial {
        return plan;
    }
    let segs = (env.segmentations)(&seg.text, false);
    let Some(syllables) = primary_syllables(&segs) else {
        return plan;
    };
    plan.syllables = syllables;

    // Collect K-best whole-segment dictionary paths across primary and non-corrected
    // alternative segmentations so full-span mixed combinations (e.g. `...极限不再nvidia`
    // AND `...极限不在nvidia`) are available for Mode D whole-string batched rescoring.
    let mut preedit_primary = String::new();
    for (i, group) in segs[0].groups.iter().enumerate() {
        if i > 0 {
            preedit_primary.push(' ');
        }
        preedit_primary.push_str(&group[0].key);
    }

    let primary_paths = env.dict.segment_sentence_k(&plan.syllables, 1, None, env.lexicon);
    if let Some(first_path) = primary_paths.first() {
        plan.dict_word = first_path.words.concat();
    }

    let mut ranked_paths: Vec<(String, Vec<String>, String, f64)> = Vec::new();
    for path in primary_paths {
        ranked_paths.push((
            path.words.concat(),
            path.syllables,
            preedit_primary.clone(),
            path.cost,
        ));
    }
    for alt_seg in segs.iter().skip(1) {
        if alt_seg.kind == SegmentationKind::Corrected {
            continue;
        }
        let mut alt_syll = Vec::with_capacity(alt_seg.groups.len());
        let mut alt_preedit = String::new();
        let mut ok = true;
        for (i, g) in alt_seg.groups.iter().enumerate() {
            let Some(first) = g.first() else {
                ok = false;
                break;
            };
            if first.ind.is_empty() {
                ok = false;
                break;
            }
            if i > 0 {
                alt_preedit.push(' ');
            }
            alt_preedit.push_str(&first.key);
            alt_syll.push(first.ind.clone());
        }
        if !ok || alt_syll.is_empty() {
            continue;
        }
        for path in env.dict.segment_sentence_k(&alt_syll, 1, None, env.lexicon) {
            ranked_paths.push((
                path.words.concat(),
                path.syllables,
                alt_preedit.clone(),
                path.cost,
            ));
        }
    }

    // Keep `plan.dict_word` pinned at rank 0 (score 0.99) for strict dict-only parity,
    // followed by deduplicated alternative K-best paths ordered by dictionary cost.
    ranked_paths.sort_by(|a, b| {
        let a_is_primary = a.0 == plan.dict_word;
        let b_is_primary = b.0 == plan.dict_word;
        b_is_primary
            .cmp(&a_is_primary)
            .then_with(|| a.3.total_cmp(&b.3))
    });
    let mut seen_covering: HashSet<String> = HashSet::new();
    for (word, sylls, preedit, _cost) in ranked_paths {
        if word.is_empty() || !seen_covering.insert(word.clone()) {
            continue;
        }
        let rank = plan.covering.len();
        let mut cand = dict_candidate(&seg.text, &sylls, &word, &preedit);
        cand.score = (0.99 - rank as f64 * 0.005).max(0.95);
        plan.covering.push(cand);
        if plan.covering.len() >= 4 {
            break;
        }
    }

    if !call_segment_cands {
        return plan;
    }

    for cand in (env.segment_candidates)(&seg.text, use_commit_offset_model) {
        if cand.word.is_empty() {
            continue;
        }
        if is_covering(&cand, plan.syllables.len()) {
            if let Some(existing) = plan.covering.iter_mut().find(|c| c.word == cand.word) {
                if existing.model_prob.is_none() && cand.model_prob.is_some() {
                    existing.model_prob = cand.model_prob;
                }
                if !existing.model_sentence && cand.model_sentence {
                    existing.model_sentence = true;
                }
            } else {
                plan.covering.push(cand);
            }
            continue;
        }
        plan.partial.push(cand);
    }

    if use_commit_offset_model && promote_run_homophones && !plan.dict_word.is_empty() {
        promote_homophone(
            env.dict,
            &plan.syllables,
            &plan.dict_word,
            &mut plan.covering,
            true,
            env.lexicon,
        );
    }
    plan.covering
        .sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(Ordering::Equal));
    plan
}

fn literal_text(segments: &[MixedSegment]) -> String {
    let mut text = String::new();
    for seg in segments {
        if seg.kind.is_literal_like() {
            text.push_str(&seg.text);
        }
    }
    text
}

fn single_run_candidates(
    plan: &RunPlan,
    segments: &[MixedSegment],
    seg_index: usize,
) -> Vec<RankedCandidate> {
    let mut prefix_text = String::new();
    let mut prefix_keys = 0usize;
    for seg in &segments[..seg_index] {
        if seg.kind.is_literal_like() {
            prefix_text.push_str(&seg.text);
        }
        prefix_keys += seg.end - seg.start;
    }
    let mut suffix_text = String::new();
    let mut suffix_keys = 0usize;
    for seg in &segments[seg_index + 1..] {
        if seg.kind.is_literal_like() {
            suffix_text.push_str(&seg.text);
        }
        suffix_keys += seg.end - seg.start;
    }
    let mut out = Vec::new();
    for cand in &plan.covering {
        let mut pinyin = Vec::new();
        if !prefix_text.is_empty() {
            pinyin.push(prefix_text.clone());
        }
        pinyin.extend(cand.pinyin.iter().cloned());
        if !suffix_text.is_empty() {
            pinyin.push(suffix_text.clone());
        }
        let preedit = join_preedit(&join_preedit(&prefix_text, &cand.preedit), &suffix_text);
        out.push(RankedCandidate {
            word: format!("{prefix_text}{}{suffix_text}", cand.word),
            score: cand.score,
            pinyin,
            remain_keys: Vec::new(),
            preedit,
            consumed_keys: prefix_keys + cand.consumed_keys + suffix_keys,
            model_prob: cand.model_prob,
            model_sentence: cand.model_sentence,
        });
    }
    if !suffix_text.is_empty() {
        return out;
    }
    for cand in &plan.partial {
        let mut pinyin = Vec::new();
        if !prefix_text.is_empty() {
            pinyin.push(prefix_text.clone());
        }
        pinyin.extend(cand.pinyin.iter().cloned());
        out.push(RankedCandidate {
            word: format!("{prefix_text}{}", cand.word),
            score: cand.score,
            pinyin,
            remain_keys: cand.remain_keys.clone(),
            preedit: join_preedit(&prefix_text, &cand.preedit),
            consumed_keys: prefix_keys + cand.consumed_keys,
            model_prob: cand.model_prob,
            model_sentence: cand.model_sentence,
        });
    }
    out
}

fn leading_literal(segments: &[MixedSegment]) -> Option<(String, usize)> {
    let mut text = String::new();
    let mut keys = 0usize;
    for seg in segments {
        if !seg.kind.is_literal_like() {
            break;
        }
        text.push_str(&seg.text);
        keys += seg.end - seg.start;
    }
    if text.is_empty() {
        None
    } else {
        Some((text, keys))
    }
}

fn build_combo_picks(
    depth: usize,
    plans: &[RunPlan],
    picks: &mut Vec<usize>,
    picks_list: &mut Vec<Vec<usize>>,
) {
    if picks_list.len() >= MULTI_RUN_COMBOS {
        return;
    }
    if depth == plans.len() {
        picks_list.push(picks.clone());
        return;
    }
    let count = plans[depth].covering.len().min(MULTI_RUN_PER_RUN);
    for i in 0..count {
        picks.push(i);
        build_combo_picks(depth + 1, plans, picks, picks_list);
        picks.pop();
        if picks_list.len() >= MULTI_RUN_COMBOS {
            return;
        }
    }
}

fn multi_run_candidates(
    plans: &[RunPlan],
    segments: &[MixedSegment],
    keys: &str,
) -> Vec<RankedCandidate> {
    if plans
        .iter()
        .any(|p| p.syllables.is_empty() || p.dict_word.is_empty() || p.covering.is_empty())
    {
        return Vec::new();
    }
    let mut picks_list = Vec::new();
    let mut picks = Vec::new();
    build_combo_picks(0, plans, &mut picks, &mut picks_list);

    let mut plan_by_index: HashMap<usize, &RunPlan> = HashMap::new();
    for plan in plans {
        plan_by_index.insert(plan.seg_index, plan);
    }

    let mut out = Vec::new();
    for selection in &picks_list {
        let mut word = String::new();
        let mut score = 1.0_f64;
        let mut pinyin: Vec<String> = Vec::new();
        let mut preedit: Vec<String> = Vec::new();
        let mut pick = 0usize;
        let mut complete = true;
        for (idx, seg) in segments.iter().enumerate() {
            if seg.kind.is_literal_like() {
                word.push_str(&seg.text);
                pinyin.push(seg.text.clone());
                preedit.push(seg.text.clone());
                continue;
            }
            let Some(plan) = plan_by_index.get(&idx) else {
                complete = false;
                break;
            };
            if pick >= selection.len() {
                complete = false;
                break;
            }
            let cand = &plan.covering[selection[pick]];
            pick += 1;
            word.push_str(&cand.word);
            score *= cand.score;
            pinyin.extend(cand.pinyin.iter().cloned());
            preedit.extend(cand.pinyin.iter().cloned());
        }
        if !complete || word.is_empty() {
            continue;
        }
        out.push(RankedCandidate {
            word,
            score,
            pinyin,
            remain_keys: Vec::new(),
            preedit: preedit.join(" "),
            consumed_keys: keys.len(),
            model_prob: None,
            model_sentence: false,
        });
    }
    out
}

/// Joins English literal runs with per-run pinyin candidates and adds literal / pure-Chinese
/// fallbacks. Calls `env.segment_candidates` ONLY for the last pinyin run with
/// `dict_path_margin <= 0.5` (or the last run if none qualify), and applies `apply_ngram_boost`
/// AT MOST ONCE at the single exit before `dedupe_and_sort`.
pub fn build_mixed_candidates(
    keys: &str,
    split: &MixedSplit,
    env: &MixedEnv<'_>,
) -> Vec<RankedCandidate> {
    build_mixed_candidates_with_options(keys, split, env, false, true)
}

/// Option-controlled mixed-candidate builder:
/// - `leading_run_model_only = true`: restricts `commit_offset` model queries (`use_model = true`)
///   to `seg_index == 0`, preventing pre-prefix `last_result` probabilities from polluting
///   post-prefix runs (`seg_index > 0`, e.g. `powershellgongshi`), while still querying
///   non-model `segment_candidates(text, false)` on single-run mixed input for partials & user words.
/// - `promote_run_homophones = false`: skips legacy pre-Mode-D `1.05` homophone promotion so stale
///   run-level scores can never override Mode D whole-string `winner_prop_idx == 0`, while keeping
///   single-exit V2 `apply_ngram_boost` intact.
pub fn build_mixed_candidates_with_options(
    keys: &str,
    split: &MixedSplit,
    env: &MixedEnv<'_>,
    leading_run_model_only: bool,
    promote_run_homophones: bool,
) -> Vec<RankedCandidate> {
    let mut candidates: Vec<RankedCandidate> = Vec::new();
    let literals = literal_text(&split.segments);
    let pure = pure_chinese_candidate(
        keys,
        env.dict,
        &(env.segmentations)(keys, true),
        env.lexicon,
    );

    if split.kind == MixedSplitKind::Literal {
        candidates.push(literal_candidate(
            keys,
            if literals.is_empty() { keys } else { &literals },
        ));
        if let Some(p) = pure {
            candidates.push(p);
        }
    } else {
        let run_indices: Vec<usize> = split
            .segments
            .iter()
            .enumerate()
            .filter_map(|(i, s)| (!s.kind.is_literal_like()).then_some(i))
            .collect();
        let mut run_syllables: Vec<Vec<String>> = Vec::with_capacity(run_indices.len());
        for &index in &run_indices {
            let run = &split.segments[index];
            if run.partial {
                run_syllables.push(Vec::new());
                continue;
            }
            let segs = (env.segmentations)(&run.text, false);
            run_syllables.push(primary_syllables(&segs).unwrap_or_default());
        }
        let model_run = if run_indices.len() <= 1 {
            0
        } else {
            let mut ambiguous = None;
            for (i, sylls) in run_syllables.iter().enumerate() {
                if !sylls.is_empty() && dict_path_margin(env.dict, sylls, env.lexicon) <= 0.5 {
                    ambiguous = Some(i);
                }
            }
            ambiguous.unwrap_or(run_indices.len() - 1)
        };

        let mut plans: Vec<RunPlan> = Vec::with_capacity(run_indices.len());
        for (i, &seg_index) in run_indices.iter().enumerate() {
            let is_target_run = i == model_run && !run_syllables[i].is_empty();
            let use_commit_offset_model =
                is_target_run && (!leading_run_model_only || seg_index == 0);
            // Single-run mixed (`powershellgongshi`, `powershellyinggai`) still needs non-model
            // `segment_candidates(text, false)` when `seg_index > 0` for partial & user-lexicon words.
            let call_segment_cands =
                use_commit_offset_model || (is_target_run && run_indices.len() == 1);
            plans.push(plan_run(
                &split.segments[seg_index],
                seg_index,
                env,
                call_segment_cands,
                use_commit_offset_model,
                promote_run_homophones,
            ));
        }

        if plans.len() == 1 {
            candidates.extend(single_run_candidates(
                &plans[0],
                &split.segments,
                plans[0].seg_index,
            ));
        } else if plans.len() > 1 {
            candidates.extend(multi_run_candidates(&plans, &split.segments, keys));
        }

        if let Some((lead, lead_keys)) = leading_literal(&split.segments) {
            candidates.push(RankedCandidate {
                word: lead.clone(),
                score: ENGLISH_PREFIX_SCORE,
                pinyin: vec![lead.clone()],
                remain_keys: Vec::new(),
                preedit: lead,
                consumed_keys: lead_keys,
                model_prob: None,
                model_sentence: false,
            });
        }

        candidates.push(raw_literal_candidate(keys, keys));
        if let Some(p) = pure {
            candidates.push(p);
        }
    }

    if !promote_run_homophones {
        for cand in &mut candidates {
            if cand.remain_keys.is_empty() {
                cand.score = cand.score.min(0.99);
            }
        }
    }

    // Single exit n-gram boost: every candidate is multiplied at most once end-to-end.
    if let (Some(lex), Some(tail)) = (env.lexicon, env.tail) {
        lex.apply_ngram_boost(&mut candidates, tail);
    }
    dedupe_and_sort(candidates, env.lexicon)
}
