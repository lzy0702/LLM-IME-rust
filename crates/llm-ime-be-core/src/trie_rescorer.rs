//! Mode D: Tier-0 Instant Smart-Skip + Tier-1 Incremental Speculative Prefix-Trie
//! Batched Candidate Rescorer (`SpeculativeTrieCache` + Tree-Attention).
//!
//! Invariants:
//! - Resident focus slots `0..context_slots` are strictly read-only (`src_seq` in `branch_copies`
//!   only); transient tree branches exclusively allocate `seq_id` in `context_slots..total_seq_slots`.
//! - Every transient branch `dst_seq` in a `TrieBatchSpec` is freshly copied to the exact fork
//!   position (`seq_rm(dst, -1, -1)` + `seq_cp(src, dst, 0, copy_end_pos)` inside `eval_trie_batch`),
//!   guaranteeing `llama-batch` coupled-sequence `seq_pos_max` equality and topological preorder.
//! - Scores candidates by exact chain-rule joint log-likelihood normalized by a shared reference
//!   syllable count (`S_ref`) — NEVER divided by BPE token count.
//! - Clears transient branch sequences via `engine.clear_branch_seqs(...)` (per-branch `seq_rm`,
//!   NEVER `seq_keep(0)`, preserving resident focus slots `0..S-1`).

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use indexmap::IndexSet;

use crate::candidates::{RankedCandidate, sort_tiered};
use crate::dict::{Dict, SyllableLattice};
use crate::engine::{
    CancelToken, DeviceBackend, InferenceEngine, KvPos, TokenId, TrieBatchSpec, TrieEvalNode,
};
use crate::mixed_input::MixedSplit;
use crate::pinyin::{PinyinOptions, PinyinSegmentation, ScoreCallbacks, SegmentationKind, pinyin_segmentations_with_scores};
use crate::user_lexicon::{NGRAM_B_NG, UserLexicon};

pub const CPU_MAX_TRIE_NODES: usize = 16;
pub const GPU_MAX_TRIE_NODES: usize = 24;
pub const CPU_MIXED_MAX_TRIE_NODES: usize = 32;
pub const GPU_MIXED_MAX_TRIE_NODES: usize = 44;
pub const CPU_MAX_CANDIDATES: usize = 8;
pub const GPU_MAX_CANDIDATES: usize = 12;
pub const MAX_CACHED_INTERNAL_NODES: usize = 64;

const MIN_PROB_FLOOR: f64 = 1e-30;
/// Weight on `dict_cost` (log10 units) when fusing with natural-log `ell_llm` (nats).
const DICT_COST_WEIGHT_NATS: f64 = 1.15;
/// Piecewise-linear knee and positive tail slope on static `dict_cost` gap (log10 units) inside
/// `fused_score` for legitimate static-dictionary candidates within `REDLINE_MAX_DICT_COST_GAP`.
/// Preserves 1:1 relative dictionary priors below 10x (`设计` > `涉及`) and keeps a strictly
/// positive slope (`0.08 > 0`) in the tail so residual unigram counts (`不在` freq=52 vs `不再`
/// freq=147k) require ~4x LLM odds rather than 53x without erasing tie-break ordering.
const FUSED_STATIC_COST_KNEE: f64 = 1.0;
const FUSED_STATIC_COST_TAIL_SLOPE: f64 = 0.08;
/// Maximum dictionary cost deficit (log10 units) allowed to override the top static DP sentence.
/// Blocks single-char fragmented corruptions (e.g. `第一性元理`, `梁三个小时`, `中国人工只能`, where
/// an extra `WORD_PENALTY = 9.3` yields `gap >= 4.0..9.3`) while permitting genuine homophones
/// (`不再` 147k vs `不在` 52 -> `gap ~ 3.44`) and cross-segmentation phrases.
const REDLINE_MAX_DICT_COST_GAP: f64 = 3.8;
/// Stricter guard when prior context is empty and there is no intra-input mixed English literal.
const ZERO_CTX_MAX_DICT_COST_GAP: f64 = 0.45;
const ZERO_CTX_MIN_LLM_MARGIN_NATS: f64 = 1.386_294_361; // ln(4.0)
const CONTEXTUAL_MIN_LLM_MARGIN_NATS: f64 = 0.25;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrieCancelledError;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RescoreOutcome {
    pub tier0_smart_skip: bool,
    pub tier1_batches: usize,
    pub evaluated_nodes: usize,
    pub cache_hits: usize,
    pub candidates_scored: usize,
}

#[derive(Debug, Clone)]
pub struct RescoreProposal {
    pub word: String,
    pub syllables: Vec<String>,
    pub preedit: String,
    pub consumed_keys: usize,
    pub dict_cost: f64,
    pub from_static_dict: bool,
}

#[derive(Debug, Clone)]
struct CachedInternalNode {
    log_z: f32,
    logits_f16: Vec<u16>,
    anchor_seq: Option<i32>,
    last_touch: u64,
}

/// Per-composition transient prefix-trie cache storing half-precision (`f16`) internal node
/// logit rows and live unified-KV branch sequence anchors across consecutive keystrokes.
#[derive(Debug, Default)]
pub struct SpeculativeTrieCache {
    nodes: HashMap<Vec<TokenId>, CachedInternalNode>,
    dirty_branch_seqs: HashSet<i32>,
    touch_clock: u64,
}

impl SpeculativeTrieCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cached_node_count(&self) -> usize {
        self.nodes.len()
    }

    pub fn dirty_branch_count(&self) -> usize {
        self.dirty_branch_seqs.len()
    }

    pub fn clear_with_engine<E: InferenceEngine>(&mut self, engine: &mut E) {
        if !self.dirty_branch_seqs.is_empty() {
            let mut seqs: Vec<i32> = self.dirty_branch_seqs.drain().collect();
            seqs.sort_unstable();
            engine.clear_branch_seqs(&seqs);
        }
        self.nodes.clear();
        self.touch_clock = 0;
    }

    fn invalidate_anchors(&mut self, seqs: &[i32]) {
        if seqs.is_empty() {
            return;
        }
        for node in self.nodes.values_mut() {
            if let Some(a) = node.anchor_seq
                && seqs.contains(&a)
            {
                node.anchor_seq = None;
            }
        }
    }

    fn live_anchor_seqs(&self) -> HashSet<i32> {
        self.nodes
            .values()
            .filter_map(|n| n.anchor_seq)
            .collect()
    }

    /// Frees oldest anchor seqs (retaining their `logits_f16` in RAM!) until `needed` branch
    /// sequence IDs in `seq_start..seq_end` are available for a fresh batch.
    /// Never wipes anchors when `needed > capacity`, and evicts non-`protected_anchors` first.
    fn allocate_batch_seqs(
        &mut self,
        seq_start: i32,
        seq_end: i32,
        needed: usize,
        protected_anchors: &HashSet<i32>,
    ) -> Vec<i32> {
        if needed == 0 || seq_start >= seq_end {
            return Vec::new();
        }
        let capacity = (seq_end - seq_start) as usize;
        if needed > capacity {
            return Vec::new();
        }
        let mut live_anchors = self.live_anchor_seqs();

        while (capacity.saturating_sub(live_anchors.len())) < needed && !live_anchors.is_empty() {
            // Detach the oldest-touched non-protected anchor sequence first while keeping its
            // cached f16 logits; only touch a protected parent anchor if non-protected slots
            // are exhausted.
            let victim_seq = self
                .nodes
                .values()
                .filter_map(|n| {
                    n.anchor_seq
                        .map(|s| (protected_anchors.contains(&s), n.last_touch, s))
                })
                .min_by_key(|&(is_protected, touch, seq)| (is_protected, touch, seq))
                .map(|(_, _, s)| s);
            let Some(v_seq) = victim_seq else {
                break;
            };
            live_anchors.remove(&v_seq);
            self.invalidate_anchors(&[v_seq]);
        }

        let mut out = Vec::with_capacity(needed);
        for seq in seq_start..seq_end {
            if !live_anchors.contains(&seq) {
                out.push(seq);
                if out.len() >= needed {
                    break;
                }
            }
        }
        out
    }

    fn insert_node<E: InferenceEngine>(
        &mut self,
        engine: &mut E,
        prefix: Vec<TokenId>,
        log_z: f32,
        logits: &[f32],
        anchor_seq: Option<i32>,
    ) {
        self.touch_clock = self.touch_clock.saturating_add(1);
        let touch = self.touch_clock;
        let logits_f16: Vec<u16> = logits.iter().copied().map(f32_to_f16).collect();
        let replaced = self.nodes.insert(
            prefix,
            CachedInternalNode {
                log_z,
                logits_f16,
                anchor_seq,
                last_touch: touch,
            },
        );
        if let Some(old) = replaced
            && let Some(old_seq) = old.anchor_seq
            && Some(old_seq) != anchor_seq
            && !self.nodes.values().any(|n| n.anchor_seq == Some(old_seq))
        {
            engine.clear_branch_seqs(&[old_seq]);
            self.dirty_branch_seqs.remove(&old_seq);
        }

        while self.nodes.len() > MAX_CACHED_INTERNAL_NODES {
            let victim_key = self
                .nodes
                .iter()
                .min_by(|(ka, na), (kb, nb)| {
                    na.last_touch
                        .cmp(&nb.last_touch)
                        .then_with(|| ka.cmp(kb))
                })
                .map(|(k, _)| k.clone());
            let Some(k) = victim_key else {
                break;
            };
            if let Some(removed) = self.nodes.remove(&k)
                && let Some(seq) = removed.anchor_seq
                && !self.nodes.values().any(|n| n.anchor_seq == Some(seq))
            {
                engine.clear_branch_seqs(&[seq]);
                self.dirty_branch_seqs.remove(&seq);
            }
        }
    }

    fn peek_child_score(&self, prefix: &[TokenId], child_tok: TokenId) -> Option<f64> {
        let node = self.nodes.get(prefix)?;
        if child_tok < 0 {
            return None;
        }
        let &bits = node.logits_f16.get(child_tok as usize)?;
        let logit = f16_to_f32(bits) as f64;
        let step_lp = logit - node.log_z as f64;
        if !step_lp.is_finite() {
            return None;
        }
        Some(step_lp.min(0.0))
    }

    fn touch_and_score_child(&mut self, prefix: &[TokenId], child_tok: TokenId) -> Option<f64> {
        let node = self.nodes.get_mut(prefix)?;
        if child_tok < 0 {
            return None;
        }
        let idx = child_tok as usize;
        let &bits = node.logits_f16.get(idx)?;
        let logit = f16_to_f32(bits) as f64;
        let step_lp = logit - node.log_z as f64;
        if !step_lp.is_finite() {
            return None;
        }
        self.touch_clock = self.touch_clock.saturating_add(1);
        node.last_touch = self.touch_clock;
        Some(step_lp.min(0.0))
    }
}

/// Pure safe Rust IEEE-754 `f32 -> f16` round-to-nearest-even conversion.
#[inline]
pub fn f32_to_f16(val: f32) -> u16 {
    let bits = val.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xFF) as i32;
    let mant = bits & 0x007F_FFFF;

    if exp == 255 {
        if mant != 0 {
            return sign | 0x7E00; // canonical quiet NaN
        }
        return sign | 0x7C00; // +/- Inf
    }

    let new_exp = exp - 127 + 15;
    if new_exp >= 31 {
        return sign | 0x7C00; // overflow -> Inf
    }
    if new_exp <= 0 {
        if new_exp < -10 {
            return sign; // underflow -> signed zero
        }
        let full_mant = mant | 0x0080_0000;
        let shift = (14 - new_exp) as u32;
        let half_bit = 1u32 << (shift - 1);
        let mask = (1u32 << shift) - 1;
        let mut sub = full_mant >> shift;
        let rem = full_mant & mask;
        if rem > half_bit || (rem == half_bit && (sub & 1) != 0) {
            sub += 1;
        }
        return sign | (sub as u16);
    }

    let mut half_mant = (mant >> 13) as u16;
    let rem = mant & 0x1FFF;
    if rem > 0x1000 || (rem == 0x1000 && (half_mant & 1) != 0) {
        half_mant += 1;
        if half_mant == 0x0400 {
            let bumped_exp = (new_exp + 1) as u16;
            if bumped_exp >= 31 {
                return sign | 0x7C00;
            }
            return sign | (bumped_exp << 10);
        }
    }
    sign | ((new_exp as u16) << 10) | half_mant
}

/// Pure safe Rust IEEE-754 `f16 -> f32` exact conversion.
#[inline]
pub fn f16_to_f32(half: u16) -> f32 {
    let sign = ((half & 0x8000) as u32) << 16;
    let exp = ((half >> 10) & 0x1F) as u32;
    let mant = (half & 0x03FF) as u32;

    if exp == 0 {
        if mant == 0 {
            return f32::from_bits(sign);
        }
        let mut m = mant;
        let mut e: i32 = -14 + 127;
        while (m & 0x0400) == 0 {
            m <<= 1;
            e -= 1;
        }
        m &= 0x03FF;
        return f32::from_bits(sign | ((e as u32) << 23) | (m << 13));
    }
    if exp == 31 {
        return f32::from_bits(sign | 0x7F80_0000 | (mant << 13));
    }
    let new_exp = exp + (127 - 15);
    f32::from_bits(sign | (new_exp << 23) | (mant << 13))
}

#[inline]
pub fn max_candidates_for_backend(backend: DeviceBackend) -> usize {
    match backend {
        DeviceBackend::Cpu => CPU_MAX_CANDIDATES,
        DeviceBackend::Vulkan | DeviceBackend::Cuda | DeviceBackend::Metal => GPU_MAX_CANDIDATES,
    }
}

#[inline]
pub fn max_trie_nodes_for_backend(backend: DeviceBackend) -> usize {
    match backend {
        DeviceBackend::Cpu => CPU_MAX_TRIE_NODES,
        DeviceBackend::Vulkan | DeviceBackend::Cuda | DeviceBackend::Metal => GPU_MAX_TRIE_NODES,
    }
}

#[inline]
pub fn max_trie_nodes_for_query(backend: DeviceBackend, is_mixed: bool) -> usize {
    match (backend, is_mixed) {
        (DeviceBackend::Cpu, false) => CPU_MAX_TRIE_NODES,
        (DeviceBackend::Cpu, true) => CPU_MIXED_MAX_TRIE_NODES,
        (DeviceBackend::Vulkan | DeviceBackend::Cuda | DeviceBackend::Metal, false) => {
            GPU_MAX_TRIE_NODES
        }
        (DeviceBackend::Vulkan | DeviceBackend::Cuda | DeviceBackend::Metal, true) => {
            GPU_MIXED_MAX_TRIE_NODES
        }
    }
}

/// Returns true when `engine` supports Mode D multi-sequence Tree-Attention rescoring.
#[inline]
pub fn mode_d_supported<E: InferenceEngine>(engine: &E) -> bool {
    !engine.is_hybrid_or_recurrent() && engine.total_seq_slots() > engine.context_slots()
}

/// Collects Top-M full-span proposals across ALL segmentations (`segs[0..3]`), jianpin/fuzzy
/// syllable lattices (Top-16), and full-coverage `UserLexicon` candidates.
pub fn gather_pure_proposals(
    keys: &str,
    op: &PinyinOptions,
    dict: &Dict,
    lexicon: Option<&UserLexicon>,
    existing_cands: &[RankedCandidate],
    max_proposals: usize,
) -> (Vec<RescoreProposal>, usize) {
    if max_proposals == 0 {
        return (Vec::new(), 1);
    }
    let pair_fn = |a: &str, b: &str| dict.syllable_pair_score(a, b);
    let syl_fn = |s: &str| dict.syllable_score(s);
    let scores = ScoreCallbacks {
        syllable_pair_score: Some(&pair_fn),
        syllable_score: Some(&syl_fn),
    };
    let segs = pinyin_segmentations_with_scores(keys, op, &scores, 3);
    if segs.is_empty() || segs[0].groups.is_empty() || segs[0].groups[0].is_empty() {
        return (Vec::new(), 1);
    }
    let ref_syllables = segs[0].groups.len().max(1);
    let full_keys: usize = segs[0].groups.iter().map(|g| g[0].key.len()).sum();

    let mut by_word: HashMap<String, RescoreProposal> = HashMap::new();

    for (si, seg) in segs.iter().enumerate() {
        if si > 0 && seg.kind == SegmentationKind::Corrected {
            continue;
        }
        if seg.groups.is_empty() || seg.groups.iter().any(|g| g.is_empty() || g[0].ind.is_empty()) {
            continue;
        }
        let base_syll: Vec<String> = seg.groups.iter().map(|g| g[0].ind.clone()).collect();
        let mut preedit = String::new();
        for (i, g) in seg.groups.iter().enumerate() {
            if i > 0 {
                preedit.push(' ');
            }
            preedit.push_str(&g[0].key);
        }
        let consumed: usize = seg.groups.iter().map(|g| g[0].key.len()).sum();

        let mut lattice_sets: SyllableLattice = Vec::with_capacity(seg.groups.len());
        let mut penalty_maps: Vec<HashMap<String, f64>> = Vec::with_capacity(seg.groups.len());
        let mut has_alt = false;
        let mut has_penalty = false;
        for group in &seg.groups {
            let mut set = IndexSet::new();
            let mut exact_inds: HashSet<&str> = HashSet::new();
            for item in group {
                if !item.ind.is_empty() && !item.fuzzy {
                    exact_inds.insert(item.ind.as_str());
                }
            }
            let mut pmap = HashMap::new();
            for item in group {
                if !item.ind.is_empty() {
                    set.insert(item.ind.clone());
                    if item.fuzzy && !exact_inds.contains(item.ind.as_str()) {
                        pmap.insert(item.ind.clone(), crate::dict::FUZZY_SYLLABLE_COST_PENALTY);
                        has_penalty = true;
                    }
                }
            }
            if set.len() > 1 {
                has_alt = true;
            }
            lattice_sets.push(set);
            penalty_maps.push(pmap);
        }
        let lattice = if has_alt { Some(&lattice_sets) } else { None };
        let penalties = if has_penalty {
            Some(penalty_maps.as_slice())
        } else {
            None
        };

        // 1. K-best whole-sentence paths across this segmentation (and lattice when jianpin/fuzzy).
        for path in dict.segment_sentence_k_weighted(&base_syll, 4, lattice, penalties, lexicon) {
            record_proposal(
                &mut by_word,
                RescoreProposal {
                    word: path.words.concat(),
                    syllables: path.syllables,
                    preedit: preedit.clone(),
                    consumed_keys: consumed,
                    dict_cost: path.cost,
                    from_static_dict: true,
                },
            );
        }

        // 2. Top-16 full-coverage lattice / homophone words.
        for entry in dict.lookup_words_weighted(&base_syll, 16, lattice, penalties, lexicon) {
            if entry.syllables.len() == seg.groups.len() {
                let fuzzy_penalty: f64 = penalties
                    .map(|p| {
                        entry
                            .syllables
                            .iter()
                            .enumerate()
                            .map(|(idx, syl)| p.get(idx).and_then(|m| m.get(syl)).copied().unwrap_or(0.0))
                            .sum()
                    })
                    .unwrap_or(0.0);
                record_proposal(
                    &mut by_word,
                    RescoreProposal {
                        word: entry.word.clone(),
                        syllables: entry.syllables,
                        preedit: preedit.clone(),
                        consumed_keys: consumed,
                        dict_cost: entry.cost + fuzzy_penalty
                            - UserLexicon::overlay_delta(lexicon, &entry.word),
                        from_static_dict: true,
                    },
                );
            }
        }
    }

    // 3. Include full-coverage candidates already produced (e.g. learned OOV user words with count >= 3).
    let best_static_cost = by_word
        .values()
        .filter(|p| p.from_static_dict)
        .map(|p| p.dict_cost)
        .reduce(f64::min)
        .unwrap_or(5.0);

    for cand in existing_cands {
        if cand.remain_keys.is_empty()
            && cand.consumed_keys == full_keys
            && cand.pinyin.len() > 1
            && !by_word.contains_key(&cand.word)
        {
            let in_static = dict.contains_word(&cand.word);
            // Only include high-confidence OOV words (`score >= 0.60`, i.e. V2 count >= 3)
            // and mark `from_static_dict = in_static` so typo redlines stay strictly protected.
            if in_static || cand.score >= 0.60 {
                record_proposal(
                    &mut by_word,
                    RescoreProposal {
                        word: cand.word.clone(),
                        syllables: cand.pinyin.clone(),
                        preedit: cand.preedit.clone(),
                        consumed_keys: cand.consumed_keys,
                        dict_cost: best_static_cost + 2.0,
                        from_static_dict: in_static,
                    },
                );
            }
        }
    }

    let mut proposals: Vec<RescoreProposal> = by_word.into_values().collect();
    proposals.sort_by(|a, b| {
        b.from_static_dict
            .cmp(&a.from_static_dict)
            .then_with(|| a.dict_cost.total_cmp(&b.dict_cost))
            .then_with(|| a.word.as_bytes().cmp(b.word.as_bytes()))
    });
    proposals.truncate(max_proposals);
    (proposals, ref_syllables)
}

/// Collects Top-M full-span mixed EN/CN candidates (including trailing English literals such as
/// `人类gpu设计的极限不在nvidia` vs `人类gpu设计的极限不再nvidia`) by expanding K-best (`k=4`)
/// per-run dictionary paths exclusively inside the rescorer proposal pool (so losing K-best
/// combinations never pollute `cands` unless promoted to Top-1).
pub fn gather_mixed_proposals(
    split: &MixedSplit,
    dict: &Dict,
    lexicon: Option<&UserLexicon>,
    segmentations_fn: &dyn Fn(&str, bool) -> Vec<PinyinSegmentation>,
    existing_cands: &[RankedCandidate],
    max_proposals: usize,
) -> (Vec<RescoreProposal>, usize) {
    if max_proposals == 0 {
        return (Vec::new(), 1);
    }
    let full_keys = split.keys.len();

    #[derive(Clone)]
    struct SegChoice {
        word: String,
        syllables: Vec<String>,
        preedit: String,
        cost: f64,
    }

    let mut per_seg_choices: Vec<Vec<SegChoice>> = Vec::with_capacity(split.segments.len());
    let mut total_ref_units = 0usize;
    let mut all_segments_complete = true;

    for seg in &split.segments {
        if seg.kind.is_literal_like() {
            total_ref_units += 1;
            per_seg_choices.push(vec![SegChoice {
                word: seg.text.clone(),
                syllables: vec![seg.text.clone()],
                preedit: seg.text.clone(),
                cost: 0.0,
            }]);
            continue;
        }
        if seg.partial {
            all_segments_complete = false;
            break;
        }
        let segs = segmentations_fn(&seg.text, false);
        if let Some(primary) = segs.first() {
            total_ref_units += primary.groups.len();
        }
        let mut raw_choices: Vec<SegChoice> = Vec::new();
        let mut primary_top_word = String::new();
        for (si, pseg) in segs.iter().enumerate() {
            if si > 0 && pseg.kind == SegmentationKind::Corrected {
                continue;
            }
            let mut syll = Vec::with_capacity(pseg.groups.len());
            let mut preedit = String::new();
            let mut ok = true;
            for (gi, g) in pseg.groups.iter().enumerate() {
                let Some(first) = g.first() else {
                    ok = false;
                    break;
                };
                if first.ind.is_empty() {
                    ok = false;
                    break;
                }
                if gi > 0 {
                    preedit.push(' ');
                }
                preedit.push_str(&first.key);
                syll.push(first.ind.clone());
            }
            if !ok || syll.is_empty() {
                continue;
            }
            let k = if si == 0 { 4 } else { 2 };
            for (pi, path) in dict.segment_sentence_k(&syll, k, None, lexicon).into_iter().enumerate() {
                let w = path.words.concat();
                if si == 0 && pi == 0 {
                    primary_top_word = w.clone();
                }
                raw_choices.push(SegChoice {
                    word: w,
                    syllables: path.syllables,
                    preedit: preedit.clone(),
                    cost: path.cost,
                });
            }
        }
        raw_choices.sort_by(|a, b| {
            let a_top = a.word == primary_top_word;
            let b_top = b.word == primary_top_word;
            b_top
                .cmp(&a_top)
                .then_with(|| a.cost.total_cmp(&b.cost))
                .then_with(|| a.word.as_bytes().cmp(b.word.as_bytes()))
        });
        let mut dedup_choices: Vec<SegChoice> = Vec::new();
        let mut seen_w: HashSet<String> = HashSet::new();
        for ch in raw_choices {
            if !ch.word.is_empty() && seen_w.insert(ch.word.clone()) {
                dedup_choices.push(ch);
                if dedup_choices.len() >= 4 {
                    break;
                }
            }
        }
        if dedup_choices.is_empty() {
            all_segments_complete = false;
            break;
        }
        per_seg_choices.push(dedup_choices);
    }

    let mut by_word: HashMap<String, RescoreProposal> = HashMap::new();

    if all_segments_complete && !per_seg_choices.is_empty() {
        let max_combos = (max_proposals * 2).max(16);
        let mut current: Vec<usize> = Vec::with_capacity(per_seg_choices.len());

        #[allow(clippy::too_many_arguments)]
        fn expand_combos(
            depth: usize,
            choices: &[Vec<SegChoice>],
            picks: &mut Vec<usize>,
            full_keys: usize,
            max_combos: usize,
            emitted: &mut usize,
            by_word: &mut HashMap<String, RescoreProposal>,
        ) {
            if *emitted >= max_combos {
                return;
            }
            if depth == choices.len() {
                let mut word = String::new();
                let mut syllables = Vec::new();
                let mut preedits = Vec::new();
                let mut total_cost = 0.0_f64;
                for (seg_i, &pick_i) in picks.iter().enumerate() {
                    let c = &choices[seg_i][pick_i];
                    word.push_str(&c.word);
                    syllables.extend(c.syllables.iter().cloned());
                    preedits.push(c.preedit.as_str());
                    total_cost += c.cost;
                }
                if !word.is_empty() {
                    *emitted += 1;
                    record_proposal(
                        by_word,
                        RescoreProposal {
                            word,
                            syllables,
                            preedit: preedits.join(" "),
                            consumed_keys: full_keys,
                            dict_cost: total_cost,
                            from_static_dict: true,
                        },
                    );
                }
                return;
            }
            for i in 0..choices[depth].len() {
                picks.push(i);
                expand_combos(
                    depth + 1,
                    choices,
                    picks,
                    full_keys,
                    max_combos,
                    emitted,
                    by_word,
                );
                picks.pop();
                if *emitted >= max_combos {
                    return;
                }
            }
        }

        let mut emitted = 0usize;
        expand_combos(
            0,
            &per_seg_choices,
            &mut current,
            full_keys,
            max_combos,
            &mut emitted,
            &mut by_word,
        );
    }

    let anchor_word = existing_cands
        .iter()
        .find(|c| c.remain_keys.is_empty() && c.consumed_keys == full_keys && c.score >= 0.55 && !c.word.is_empty())
        .map(|c| c.word.clone());

    let fallback_cost = by_word
        .values()
        .map(|p| p.dict_cost)
        .reduce(f64::min)
        .unwrap_or(4.5);

    for cand in existing_cands {
        if !cand.remain_keys.is_empty()
            || cand.consumed_keys != full_keys
            || cand.score < 0.55
            || cand.word.is_empty()
        {
            continue;
        }
        if !by_word.contains_key(&cand.word) {
            let in_static = mixed_candidate_is_static(&cand.word, split, dict);
            if in_static || cand.score >= 0.60 {
                record_proposal(
                    &mut by_word,
                    RescoreProposal {
                        word: cand.word.clone(),
                        syllables: cand.pinyin.clone(),
                        preedit: cand.preedit.clone(),
                        consumed_keys: cand.consumed_keys,
                        dict_cost: if in_static {
                            fallback_cost + 0.5
                        } else {
                            fallback_cost + 2.0
                        },
                        from_static_dict: in_static,
                    },
                );
            }
        }
    }

    let mut proposals: Vec<RescoreProposal> = by_word.into_values().collect();
    proposals.sort_by(|a, b| {
        let a_anchor = a.from_static_dict && anchor_word.as_deref() == Some(a.word.as_str());
        let b_anchor = b.from_static_dict && anchor_word.as_deref() == Some(b.word.as_str());
        b_anchor
            .cmp(&a_anchor)
            .then_with(|| b.from_static_dict.cmp(&a.from_static_dict))
            .then_with(|| a.dict_cost.total_cmp(&b.dict_cost))
            .then_with(|| a.word.as_bytes().cmp(b.word.as_bytes()))
    });
    proposals.truncate(max_proposals);
    (proposals, total_ref_units.max(1))
}

#[derive(Debug)]
struct ArenaNode {
    token: TokenId,
    depth: usize, // 1-indexed prefix length (`pos = commit_offset + depth - 1`)
    prefix: Vec<TokenId>,
    parent: Option<usize>,
    children: Vec<usize>,
    want_logits: bool,
}

/// Executes Mode D (Tier-0 Smart-Skip + Tier-1 Incremental Tree-Attention Batch) over `proposals`
/// and fuses exact joint log-probabilities back into `cands`.
#[allow(clippy::too_many_arguments)]
pub fn rescore_and_fuse<E: InferenceEngine>(
    engine: &mut E,
    cache: &mut SpeculativeTrieCache,
    commit_offset: KvPos,
    last_result: &[f32],
    proposals: &[RescoreProposal],
    ref_syllables: usize,
    is_mixed: bool,
    committed_tail: &str,
    lexicon: Option<&UserLexicon>,
    cands: &mut Vec<RankedCandidate>,
    cancel: Option<&CancelToken>,
) -> Result<RescoreOutcome, TrieCancelledError> {
    let mut outcome = RescoreOutcome::default();
    if cancel.is_some_and(CancelToken::is_cancelled) {
        return Err(TrieCancelledError);
    }
    if proposals.is_empty() || last_result.is_empty() || !mode_d_supported(engine) {
        outcome.tier0_smart_skip = true;
        return Ok(outcome);
    }
    if proposals.len() == 1 {
        // Attach exact model_prob in 0 forward passes if 1-token or already cached.
        let toks = engine.tokenize(&proposals[0].word, false, false);
        if !toks.is_empty()
            && let Some(mut lp) = root_log_prob(last_result, toks[0])
        {
            let mut ok = true;
            for d in 1..toks.len() {
                match cache.touch_and_score_child(&toks[..d], toks[d]) {
                    Some(step_lp) => lp += step_lp,
                    None => {
                        ok = false;
                        break;
                    }
                }
            }
            if ok {
                let geomean = (lp / ref_syllables.max(1) as f64).exp().clamp(0.0, 1.0);
                attach_model_prob(cands, &proposals[0].word, geomean, toks.len() > 1);
                outcome.candidates_scored = 1;
            }
        }
        outcome.tier0_smart_skip = true;
        return Ok(outcome);
    }

    let has_context = !committed_tail.trim().is_empty() || is_mixed;
    let anchor_base_cost = proposals[0].dict_cost;
    let base_is_static = proposals[0].from_static_dict;
    let effective_max_gap = if has_context {
        REDLINE_MAX_DICT_COST_GAP
    } else {
        ZERO_CTX_MAX_DICT_COST_GAP
    };
    let min_llm_margin = if has_context {
        CONTEXTUAL_MIN_LLM_MARGIN_NATS
    } else {
        ZERO_CTX_MIN_LLM_MARGIN_NATS
    };

    let passes_static_override_guard = |p: &RescoreProposal| -> bool {
        if base_is_static && !p.from_static_dict {
            return false;
        }
        let cost_gap = (p.dict_cost - anchor_base_cost).max(0.0);
        if cost_gap > effective_max_gap {
            return false;
        }
        if !has_context
            && proposals[0].syllables.len() <= 2
            && p.syllables != proposals[0].syllables
        {
            return false;
        }
        true
    };

    let base_toks = engine.tokenize(&proposals[0].word, false, false);
    if base_toks.is_empty() {
        outcome.tier0_smart_skip = true;
        return Ok(outcome);
    }

    // Pass 1 (0ms, zero forward passes):
    // Compute exact `(base_ell, base_fused)` if `proposals[0]` is 1-token or all of its internal
    // prefixes are already cached, and scan rivals `proposals[1..]` to tighten `best_exact_fused`
    // across any 1-token or fully-cached rival that already satisfies `can_override_top1`.
    let base_exact: Option<(f64, f64)> =
        root_log_prob(last_result, base_toks[0]).and_then(|mut ell| {
            for d in 1..base_toks.len() {
                ell += cache.peek_child_score(&base_toks[..d], base_toks[d])?;
            }
            let fused =
                ell - DICT_COST_WEIGHT_NATS * effective_dict_cost(&proposals[0], anchor_base_cost);
            Some((ell, fused))
        });

    struct RivalPrep {
        toks: Vec<TokenId>,
        static_ok: bool,
        all_cached: bool,
        ell_upper: Option<f64>,
    }

    let mut best_exact_fused = base_exact.map(|(_, bf)| bf).unwrap_or(f64::NEG_INFINITY);
    let mut rival_preps: Vec<RivalPrep> = Vec::with_capacity(proposals.len().saturating_sub(1));

    for prop in proposals.iter().skip(1) {
        let static_ok = passes_static_override_guard(prop);
        let toks = engine.tokenize(&prop.word, false, false);
        if toks.is_empty() {
            rival_preps.push(RivalPrep {
                toks,
                static_ok: false,
                all_cached: true,
                ell_upper: None,
            });
            continue;
        }
        let mut all_cached = true;
        let ell_upper = root_log_prob(last_result, toks[0]).map(|mut ell| {
            for d in 1..toks.len() {
                if let Some(step_lp) = cache.peek_child_score(&toks[..d], toks[d]) {
                    ell += step_lp;
                } else {
                    all_cached = false;
                }
            }
            ell
        });
        if static_ok
            && all_cached
            && (has_context || toks.len() > 1)
            && let (Some((base_ell, base_fused)), Some(ell_i)) = (base_exact, ell_upper)
        {
            let fused_i =
                ell_i - DICT_COST_WEIGHT_NATS * effective_dict_cost(prop, anchor_base_cost);
            if fused_i > base_fused
                && (ell_i - base_ell) >= min_llm_margin
                && fused_i > best_exact_fused
            {
                best_exact_fused = fused_i;
            }
        }
        rival_preps.push(RivalPrep {
            toks,
            static_ok,
            all_cached,
            ell_upper,
        });
    }

    // Pass 2: Build internal-prefix arena (leaves never enter the arena!), applying pre-LLM
    // static rival filtering + exact lossless Branch-and-Bound while preserving `proposals[0]`'s
    // prefix chain for incremental warmup & `modelProb`.
    let mut prop_tokens: Vec<Vec<TokenId>> = Vec::with_capacity(proposals.len());
    let mut arena: Vec<ArenaNode> = Vec::new();
    let mut prefix_to_arena: HashMap<Vec<TokenId>, usize> = HashMap::new();

    let device_node_cap = max_trie_nodes_for_query(engine.device_info().backend, is_mixed);
    let kv_room = (engine.n_ctx() as usize).saturating_sub(commit_offset.max(0) as usize + 2);
    let node_budget = device_node_cap.min(kv_room);
    let mut uncached_logits_needed = 0usize;

    let mut try_admit_to_arena = |toks: Vec<TokenId>| -> Vec<TokenId> {
        if toks.len() <= 1 {
            return toks;
        }
        if (commit_offset.max(0) as usize).saturating_add(toks.len()) > engine.n_ctx() as usize {
            return Vec::new();
        }
        let mut new_uncached_for_prop = 0usize;
        for d in 1..toks.len() {
            let p = &toks[..d];
            if !prefix_to_arena.contains_key(p) && !cache.nodes.contains_key(p) {
                new_uncached_for_prop += 1;
            }
        }
        if uncached_logits_needed + new_uncached_for_prop > node_budget {
            return Vec::new();
        }
        uncached_logits_needed += new_uncached_for_prop;

        let mut parent_idx: Option<usize> = None;
        for d in 1..toks.len() {
            let prefix = toks[..d].to_vec();
            let idx = if let Some(&existing) = prefix_to_arena.get(&prefix) {
                arena[existing].want_logits = true;
                existing
            } else {
                let new_idx = arena.len();
                arena.push(ArenaNode {
                    token: toks[d - 1],
                    depth: d,
                    prefix: prefix.clone(),
                    parent: parent_idx,
                    children: Vec::new(),
                    want_logits: true,
                });
                if let Some(p) = parent_idx {
                    arena[p].children.push(new_idx);
                }
                prefix_to_arena.insert(prefix, new_idx);
                new_idx
            };
            parent_idx = Some(idx);
        }
        toks
    };

    prop_tokens.push(try_admit_to_arena(base_toks));

    for (prop, prep) in proposals.iter().skip(1).zip(rival_preps) {
        if prep.toks.is_empty() {
            prop_tokens.push(Vec::new());
            continue;
        }
        if prep.toks.len() == 1 {
            prop_tokens.push(prep.toks);
            continue;
        }
        if !prep.static_ok {
            prop_tokens.push(Vec::new());
            continue;
        }
        let Some(ell_upper) = prep.ell_upper else {
            prop_tokens.push(Vec::new());
            continue;
        };
        if !prep.all_cached
            && let Some((base_ell, base_fused)) = base_exact
        {
            let fused_upper =
                ell_upper - DICT_COST_WEIGHT_NATS * effective_dict_cost(prop, anchor_base_cost);
            if fused_upper <= base_fused
                || fused_upper < best_exact_fused
                || (ell_upper - base_ell) < min_llm_margin
            {
                prop_tokens.push(Vec::new());
                continue;
            }
        }
        prop_tokens.push(try_admit_to_arena(prep.toks));
    }

    // Count cache hits vs misses among internal arena nodes.
    let mut miss_mask = vec![false; arena.len()];
    for (i, node) in arena.iter().enumerate() {
        if cache.nodes.contains_key(&node.prefix) {
            outcome.cache_hits += 1;
        } else {
            miss_mask[i] = true;
        }
    }

    if !miss_mask.iter().any(|&m| m) {
        // TIER-0 SMART SKIP: 0 uncached internal nodes (all hit `last_result` or `SpeculativeTrieCache`)!
        outcome.tier0_smart_skip = true;
    } else {
        // TIER-1 INCREMENTAL DELTA TREE-ATTENTION BATCH:
        // Include any cached ancestor that lacks a live KV `anchor_seq` along a path to a miss node
        // (with `want_logits = false` so it reconstructs KV without running `lm_head`).
        let mut in_batch = miss_mask.clone();
        for i in (0..arena.len()).rev() {
            if !in_batch[i] {
                continue;
            }
            if let Some(p) = arena[i].parent {
                let parent_has_live_anchor = cache
                    .nodes
                    .get(&arena[p].prefix)
                    .and_then(|cn| cn.anchor_seq)
                    .is_some();
                if !parent_has_live_anchor {
                    in_batch[p] = true;
                }
            }
        }

        // Identify roots of connected components in `in_batch`.
        let mut batch_roots: Vec<usize> = Vec::new();
        for (i, node) in arena.iter().enumerate() {
            if in_batch[i] && !node.parent.is_some_and(|p| in_batch[p]) {
                batch_roots.push(i);
            }
        }

        let total_leaves: usize = batch_roots
            .iter()
            .copied()
            .map(|r| count_subtree_leaves(r, &arena, &in_batch))
            .sum();
        let protected_parent_anchors: HashSet<i32> = batch_roots
            .iter()
            .filter_map(|&r| {
                arena[r].parent.and_then(|p| {
                    cache
                        .nodes
                        .get(&arena[p].prefix)
                        .and_then(|cn| cn.anchor_seq)
                })
            })
            .collect();
        let seq_start = engine.context_slots().clamp(1, 8) as i32;
        let seq_end = engine.total_seq_slots() as i32;
        let mut free_seqs = cache.allocate_batch_seqs(
            seq_start,
            seq_end,
            total_leaves,
            &protected_parent_anchors,
        );

        // Note: `allocate_batch_seqs` only touches a protected parent anchor if non-protected
        // slots were completely exhausted; re-verify that every `batch_root` whose parent is
        // outside `in_batch` still has a live anchor!
        let mut anchor_detached = false;
        for &r in &batch_roots {
            if let Some(p) = arena[r].parent
                && cache
                    .nodes
                    .get(&arena[p].prefix)
                    .and_then(|cn| cn.anchor_seq)
                    .is_none()
            {
                anchor_detached = true;
                break;
            }
        }
        if anchor_detached {
            // Fallback to rooting from `active_slot` at depth 0 for any chain whose anchor was evicted.
            for i in (0..arena.len()).rev() {
                if in_batch[i]
                    && let Some(p) = arena[i].parent
                    && cache
                        .nodes
                        .get(&arena[p].prefix)
                        .and_then(|cn| cn.anchor_seq)
                        .is_none()
                {
                    in_batch[p] = true;
                }
            }
            batch_roots.clear();
            for (i, node) in arena.iter().enumerate() {
                if in_batch[i] && !node.parent.is_some_and(|p| in_batch[p]) {
                    batch_roots.push(i);
                }
            }
            let retry_protected: HashSet<i32> = batch_roots
                .iter()
                .filter_map(|&r| {
                    arena[r].parent.and_then(|p| {
                        cache
                            .nodes
                            .get(&arena[p].prefix)
                            .and_then(|cn| cn.anchor_seq)
                    })
                })
                .collect();
            let leaves_retry: usize = batch_roots
                .iter()
                .copied()
                .map(|r| count_subtree_leaves(r, &arena, &in_batch))
                .sum();
            free_seqs =
                cache.allocate_batch_seqs(seq_start, seq_end, leaves_retry, &retry_protected);
        }

        if free_seqs.len()
            >= batch_roots
                .iter()
                .copied()
                .map(|r| count_subtree_leaves(r, &arena, &in_batch))
                .sum()
        {
            let active_slot = engine.active_slot();
            let mut spec = TrieBatchSpec {
                branch_copies: Vec::new(),
                nodes: Vec::new(),
            };
            let mut batch_node_to_arena: Vec<usize> = Vec::new();
            let mut seq_cursor = 0usize;

            for &root in &batch_roots {
                let (src_seq, copy_end_pos) = match arena[root].parent {
                    None => (active_slot, commit_offset),
                    Some(p) => {
                        let Some(a_seq) = cache
                            .nodes
                            .get(&arena[p].prefix)
                            .and_then(|cn| cn.anchor_seq)
                        else {
                            return Ok(outcome);
                        };
                        (a_seq, commit_offset + arena[p].depth as KvPos)
                    }
                };

                // Assign leaf `b_seq`s and emit preorder `TrieEvalNode`s for this subtree.
                let mut node_seqs: HashMap<usize, Vec<i32>> = HashMap::new();
                assign_subtree_seqs(
                    root,
                    &arena,
                    &in_batch,
                    &free_seqs,
                    &mut seq_cursor,
                    &mut node_seqs,
                );

                if let Some(root_seqs) = node_seqs.get(&root) {
                    for &dst_seq in root_seqs {
                        spec.branch_copies.push((src_seq, dst_seq, copy_end_pos));
                        cache.dirty_branch_seqs.insert(dst_seq);
                    }
                }

                emit_preorder_nodes(
                    root,
                    commit_offset,
                    &arena,
                    &in_batch,
                    &miss_mask,
                    &node_seqs,
                    &mut spec.nodes,
                    &mut batch_node_to_arena,
                );
            }

            if !spec.nodes.is_empty() {
                if cancel.is_some_and(CancelToken::is_cancelled) {
                    return Err(TrieCancelledError);
                }
                match engine.eval_trie_batch(&spec, cancel) {
                    Some(logits_out) => {
                        outcome.tier1_batches = 1;
                        outcome.evaluated_nodes = spec.nodes.len();
                        for item in logits_out {
                            if let Some(&arena_idx) = batch_node_to_arena.get(item.node_index) {
                                let anchor = spec
                                    .nodes
                                    .get(item.node_index)
                                    .and_then(|n| n.seq_ids.first().copied());
                                let prefix = arena[arena_idx].prefix.clone();
                                cache.insert_node(
                                    engine,
                                    prefix,
                                    item.log_z,
                                    &item.logits,
                                    anchor,
                                );
                            }
                        }
                    }
                    None => {
                        cache.invalidate_anchors(&free_seqs[..seq_cursor]);
                        if cancel.is_some_and(CancelToken::is_cancelled) {
                            return Err(TrieCancelledError);
                        }
                        // Graceful engine fallback: leave static ranking intact.
                        return Ok(outcome);
                    }
                }
            }
        }
    }

    // Step 4: Score every proposal with complete cached chain-rule joint log-likelihood!
    struct ScoredProposal {
        prop_idx: usize,
        ell_llm: f64,
        geomean_prob: f64,
        fused_score: f64,
        multi_token: bool,
    }

    let anchor_base_cost = proposals[0].dict_cost;
    let s_ref = ref_syllables.max(1) as f64;
    let mut scored: Vec<ScoredProposal> = Vec::new();

    for (pi, prop) in proposals.iter().enumerate() {
        let toks = &prop_tokens[pi];
        if toks.is_empty() {
            continue;
        }
        let Some(mut ell) = root_log_prob(last_result, toks[0]) else {
            continue;
        };
        let mut ok = true;
        for d in 1..toks.len() {
            match cache.touch_and_score_child(&toks[..d], toks[d]) {
                Some(step_lp) => ell += step_lp,
                None => {
                    ok = false;
                    break;
                }
            }
        }
        if !ok {
            continue;
        }
        let geomean = (ell / s_ref).exp().clamp(0.0, 1.0);
        let eff_cost = effective_dict_cost(prop, anchor_base_cost);
        let fused = ell - DICT_COST_WEIGHT_NATS * eff_cost;
        scored.push(ScoredProposal {
            prop_idx: pi,
            ell_llm: ell,
            geomean_prob: geomean,
            fused_score: fused,
            multi_token: toks.len() > 1,
        });
    }

    outcome.candidates_scored = scored.len();
    if scored.is_empty() {
        return Ok(outcome);
    }

    // Baseline static top-1 anchor (`prop_idx == 0` when static dict had a sentence).
    let Some(base_sp_pos) = scored.iter().position(|s| s.prop_idx == 0) else {
        for sp in &scored {
            let prop = &proposals[sp.prop_idx];
            attach_model_prob(cands, &prop.word, sp.geomean_prob, sp.multi_token);
        }
        return Ok(outcome);
    };
    let base_ell = scored[base_sp_pos].ell_llm;
    let base_fused = scored[base_sp_pos].fused_score;
    let base_cost = proposals[0].dict_cost;
    let base_is_static = proposals[0].from_static_dict;

    // Determine whether any candidate legitimately overrides the static DP top-1 under redline
    // and zero-context guards BEFORE mutating `cands`.
    let can_override_top1 = |sp: &ScoredProposal| -> bool {
        if sp.prop_idx == 0 {
            return false;
        }
        let p = &proposals[sp.prop_idx];
        // Redline rule 1: OOV non-static words NEVER override a valid static dictionary sentence.
        if base_is_static && !p.from_static_dict {
            return false;
        }
        let cost_gap = (p.dict_cost - base_cost).max(0.0);
        // Redline rule 2: Lock out fragmented/high-cost corruptions.
        if cost_gap > REDLINE_MAX_DICT_COST_GAP {
            return false;
        }
        let llm_margin = sp.ell_llm - base_ell;
        if has_context {
            sp.fused_score > base_fused && llm_margin >= CONTEXTUAL_MIN_LLM_MARGIN_NATS
        } else {
            // Zero-context overrides require genuine intra-candidate token-to-token conditioning
            // (`sp.multi_token`) and never switch 2-syllable jianpin syllable readings (`bj`
            // `北京` vs `比较`) or 1-token BOS priors (`buzai` `不再` vs `不在`).
            sp.multi_token
                && !(proposals[0].syllables.len() <= 2 && p.syllables != proposals[0].syllables)
                && cost_gap <= ZERO_CTX_MAX_DICT_COST_GAP
                && sp.fused_score > base_fused
                && llm_margin >= ZERO_CTX_MIN_LLM_MARGIN_NATS
        }
    };

    let winner_prop_idx = scored
        .iter()
        .filter(|sp| can_override_top1(sp))
        .max_by(|a, b| a.fused_score.total_cmp(&b.fused_score))
        .map(|sp| sp.prop_idx)
        .unwrap_or(0);

    // Always attach `model_prob` to candidates already present in `cands`, but ONLY push a
    // missing synthetic K-best proposal when it actually won `winner_prop_idx` (`!= 0`),
    // preventing losing `k=2..4` multi-word concatenations (`中国人工只能`, `powershell名令`)
    // from polluting `top5`.
    for sp in &scored {
        let prop = &proposals[sp.prop_idx];
        let attached = attach_model_prob(cands, &prop.word, sp.geomean_prob, sp.multi_token);
        if !attached && sp.prop_idx == winner_prop_idx && winner_prop_idx != 0 {
            cands.push(RankedCandidate {
                word: prop.word.clone(),
                score: 0.99,
                pinyin: prop.syllables.clone(),
                remain_keys: Vec::new(),
                preedit: prop.preedit.clone(),
                consumed_keys: prop.consumed_keys,
                model_prob: Some(sp.geomean_prob),
                model_sentence: sp.multi_token,
            });
        }
    }

    let mut ordered_scored: Vec<&ScoredProposal> = scored.iter().collect();
    ordered_scored.sort_by(|a, b| {
        let a_win = a.prop_idx == winner_prop_idx;
        let b_win = b.prop_idx == winner_prop_idx;
        if a_win != b_win {
            return b_win.cmp(&a_win);
        }
        let pa = &proposals[a.prop_idx];
        let pb = &proposals[b.prop_idx];
        pb.from_static_dict
            .cmp(&pa.from_static_dict)
            .then_with(|| b.fused_score.total_cmp(&a.fused_score))
            .then_with(|| pa.word.as_bytes().cmp(pb.word.as_bytes()))
    });

    let v2_enabled = lexicon.is_some_and(UserLexicon::v2_enabled);
    let promoted_top_score = if v2_enabled { 1.0 + NGRAM_B_NG } else { 1.0 };

    let mut assigned_prop = vec![false; proposals.len()];
    let mut present_rank = 0usize;
    for sp in &ordered_scored {
        let prop = &proposals[sp.prop_idx];
        if !prop.from_static_dict && sp.prop_idx != winner_prop_idx {
            // Leave OOV user words at their V2 floor + n-gram score band unless promoted.
            continue;
        }
        assigned_prop[sp.prop_idx] = true;
        if let Some(cand) = cands
            .iter_mut()
            .find(|c| c.word == prop.word && c.remain_keys.is_empty())
        {
            let target_score = if present_rank == 0 && winner_prop_idx != 0 {
                promoted_top_score
            } else {
                (0.99 - present_rank as f64 * 0.005).max(0.90)
            };
            if present_rank == 0 && winner_prop_idx != 0 {
                cand.score = cand.score.max(target_score);
            } else if winner_prop_idx != 0 || cand.score <= 0.99 {
                cand.score = target_score;
            }
            present_rank += 1;
        }
    }

    // Preserve the full-coverage static dictionary tier band (`0.90..0.99`) in `dict_cost` order
    // for already-present static candidates pruned by 0ms Branch-and-Bound (e.g. `poly-02`
    // `yinyue`: 2-token `银月`/`阴月`/`殷悦` stay above poisoned OOV `音月` without LLM decode
    // and without ever pushing synthetic K-best concatenations).
    for (pi, prop) in proposals.iter().enumerate() {
        if assigned_prop[pi] || !prop.from_static_dict {
            continue;
        }
        if let Some(cand) = cands
            .iter_mut()
            .find(|c| c.word == prop.word && c.remain_keys.is_empty())
        {
            if cand.score <= 0.99 {
                cand.score = cand.score.max((0.99 - present_rank as f64 * 0.005).max(0.90));
            }
            present_rank += 1;
        }
    }

    if is_mixed {
        cands.sort_by(|a, b| {
            if a.score != b.score {
                return b.score.partial_cmp(&a.score).unwrap_or(Ordering::Equal);
            }
            if v2_enabled {
                a.word.as_bytes().cmp(b.word.as_bytes())
            } else {
                Ordering::Equal
            }
        });
    } else {
        sort_tiered(cands, ref_syllables, v2_enabled);
    }

    Ok(outcome)
}

#[inline]
fn effective_dict_cost(prop: &RescoreProposal, anchor_base_cost: f64) -> f64 {
    let raw_gap = prop.dict_cost - anchor_base_cost;
    if prop.from_static_dict && raw_gap <= REDLINE_MAX_DICT_COST_GAP {
        anchor_base_cost + compress_static_cost_gap(raw_gap)
    } else {
        prop.dict_cost
    }
}

#[inline]
fn compress_static_cost_gap(raw_gap: f64) -> f64 {
    if raw_gap > FUSED_STATIC_COST_KNEE {
        FUSED_STATIC_COST_KNEE + FUSED_STATIC_COST_TAIL_SLOPE * (raw_gap - FUSED_STATIC_COST_KNEE)
    } else if raw_gap < -FUSED_STATIC_COST_KNEE {
        -FUSED_STATIC_COST_KNEE + FUSED_STATIC_COST_TAIL_SLOPE * (raw_gap + FUSED_STATIC_COST_KNEE)
    } else {
        raw_gap
    }
}

fn record_proposal(by_word: &mut HashMap<String, RescoreProposal>, prop: RescoreProposal) {
    match by_word.get_mut(&prop.word) {
        Some(existing) => {
            if (prop.from_static_dict && !existing.from_static_dict)
                || (prop.from_static_dict == existing.from_static_dict
                    && prop.dict_cost < existing.dict_cost)
            {
                *existing = prop;
            }
        }
        None => {
            by_word.insert(prop.word.clone(), prop);
        }
    }
}

fn count_subtree_leaves(idx: usize, arena: &[ArenaNode], in_batch: &[bool]) -> usize {
    let active_children: Vec<usize> = arena[idx]
        .children
        .iter()
        .copied()
        .filter(|&c| in_batch[c])
        .collect();
    if active_children.is_empty() {
        1
    } else {
        active_children
            .into_iter()
            .map(|c| count_subtree_leaves(c, arena, in_batch))
            .sum()
    }
}

fn mixed_candidate_is_static(word: &str, split: &MixedSplit, dict: &Dict) -> bool {
    let mut rem = word;
    let mut idx = 0usize;
    let end = split.segments.len();

    while idx < end && split.segments[idx].kind.is_literal_like() {
        let Some(rest) = rem.strip_prefix(&split.segments[idx].text) else {
            return false;
        };
        rem = rest;
        idx += 1;
    }
    let mut tail_end = end;
    while tail_end > idx && split.segments[tail_end - 1].kind.is_literal_like() {
        let lit = &split.segments[tail_end - 1].text;
        let Some(rest) = rem.strip_suffix(lit) else {
            return false;
        };
        rem = rest;
        tail_end -= 1;
    }
    if idx == tail_end {
        return rem.is_empty();
    }

    let mut seg_i = idx;
    while seg_i < tail_end {
        while seg_i < tail_end && !split.segments[seg_i].kind.is_literal_like() {
            seg_i += 1;
        }
        if seg_i == tail_end {
            return !rem.is_empty() && dict.contains_word(rem);
        }
        let mut interior_lit = String::new();
        while seg_i < tail_end && split.segments[seg_i].kind.is_literal_like() {
            interior_lit.push_str(&split.segments[seg_i].text);
            seg_i += 1;
        }
        let Some((cn_piece, after_lit)) = rem.split_once(&interior_lit) else {
            return false;
        };
        if cn_piece.is_empty() || !dict.contains_word(cn_piece) {
            return false;
        }
        rem = after_lit;
    }
    rem.is_empty()
}

fn root_log_prob(last_result: &[f32], tok: TokenId) -> Option<f64> {
    if tok < 0 {
        return None;
    }
    let p = *last_result.get(tok as usize)? as f64;
    if !p.is_finite() {
        return None;
    }
    Some(p.max(MIN_PROB_FLOOR).ln().min(0.0))
}

fn attach_model_prob(
    cands: &mut [RankedCandidate],
    word: &str,
    prob: f64,
    multi_token: bool,
) -> bool {
    let mut found = false;
    for cand in cands.iter_mut() {
        if cand.word == word && cand.remain_keys.is_empty() {
            cand.model_prob = Some(prob);
            if multi_token {
                cand.model_sentence = true;
            }
            found = true;
        }
    }
    found
}

fn assign_subtree_seqs(
    idx: usize,
    arena: &[ArenaNode],
    in_batch: &[bool],
    free_seqs: &[i32],
    seq_cursor: &mut usize,
    out: &mut HashMap<usize, Vec<i32>>,
) -> Vec<i32> {
    let active_children: Vec<usize> = arena[idx]
        .children
        .iter()
        .copied()
        .filter(|&c| in_batch[c])
        .collect();
    let seqs = if active_children.is_empty() {
        let s = free_seqs[*seq_cursor];
        *seq_cursor += 1;
        vec![s]
    } else {
        let mut merged = Vec::new();
        for child in active_children {
            merged.extend(assign_subtree_seqs(
                child,
                arena,
                in_batch,
                free_seqs,
                seq_cursor,
                out,
            ));
        }
        merged
    };
    out.insert(idx, seqs.clone());
    seqs
}

#[allow(clippy::too_many_arguments)]
fn emit_preorder_nodes(
    idx: usize,
    commit_offset: KvPos,
    arena: &[ArenaNode],
    in_batch: &[bool],
    miss_mask: &[bool],
    node_seqs: &HashMap<usize, Vec<i32>>,
    out_nodes: &mut Vec<TrieEvalNode>,
    batch_node_to_arena: &mut Vec<usize>,
) {
    let seq_ids = node_seqs.get(&idx).cloned().unwrap_or_default();
    if seq_ids.is_empty() {
        return;
    }
    let pos = commit_offset + (arena[idx].depth as KvPos - 1);
    let want_logits = arena[idx].want_logits && miss_mask[idx];
    out_nodes.push(TrieEvalNode {
        token: arena[idx].token,
        pos,
        seq_ids,
        want_logits,
    });
    batch_node_to_arena.push(idx);

    for &child in &arena[idx].children {
        if in_batch[child] {
            emit_preorder_nodes(
                child,
                commit_offset,
                arena,
                in_batch,
                miss_mask,
                node_seqs,
                out_nodes,
                batch_node_to_arena,
            );
        }
    }
}
