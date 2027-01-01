use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

pub type TokenId = i32;
pub type KvPos = i32;

/// Compute device class matching `DeviceKindName` in the C++ backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum DeviceKind {
    #[default]
    Cpu,
    IGpu,
    Npu,
    DGpu,
}

impl DeviceKind {
    pub fn as_str(self) -> &'static str {
        match self {
            DeviceKind::Cpu => "cpu",
            DeviceKind::IGpu => "igpu",
            DeviceKind::Npu => "npu",
            DeviceKind::DGpu => "dgpu",
        }
    }
}

/// Option A backend selector: CPU, Vulkan, CUDA, or Metal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum DeviceBackend {
    #[default]
    Cpu,
    Vulkan,
    Cuda,
    Metal,
}

impl DeviceBackend {
    pub fn as_str(self) -> &'static str {
        match self {
            DeviceBackend::Cpu => "cpu",
            DeviceBackend::Vulkan => "vulkan",
            DeviceBackend::Cuda => "cuda",
            DeviceBackend::Metal => "metal",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceInfo {
    pub kind: DeviceKind,
    pub backend: DeviceBackend,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub openvino_device: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub available: bool,
}

impl Default for DeviceInfo {
    fn default() -> Self {
        Self::mock_cpu()
    }
}

impl DeviceInfo {
    pub fn mock_cpu() -> Self {
        Self {
            kind: DeviceKind::Cpu,
            backend: DeviceBackend::Cpu,
            name: "mock-cpu".to_string(),
            openvino_device: None,
            note: None,
            available: true,
        }
    }
}

/// Cooperative cancellation token bound to a single `QueryCandidates` request.
/// Triggered when `disconnected` is set or `watermark >= generation`.
#[derive(Debug, Clone)]
pub struct CancelToken {
    watermark: Arc<AtomicU64>,
    generation: u64,
    disconnected: Arc<AtomicBool>,
}

impl CancelToken {
    pub fn new(watermark: Arc<AtomicU64>, generation: u64, disconnected: Arc<AtomicBool>) -> Self {
        Self {
            watermark,
            generation,
            disconnected,
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.disconnected.load(Ordering::Acquire)
            || self.watermark.load(Ordering::Acquire) >= self.generation
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }
}

/// Node descriptor within a topological preorder [`TrieBatchSpec`] tree-attention batch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrieEvalNode {
    pub token: TokenId,
    pub pos: KvPos,
    pub seq_ids: Vec<i32>,
    pub want_logits: bool,
}

/// Tree-attention shared-prefix candidate batch evaluated on transient branch sequences.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrieBatchSpec {
    /// `(src_seq, dst_seq, copy_end_pos)` applied in order before decoding.
    /// Each `dst_seq` (>= context_slots) is cleared via `seq_rm(dst_seq, -1, -1)` first,
    /// then `seq_cp(src_seq, dst_seq, 0, copy_end_pos)`.
    pub branch_copies: Vec<(i32, i32, KvPos)>,
    /// Topological preorder nodes; all `seq_ids` must be transient branch seqs (>= context_slots).
    pub nodes: Vec<TrieEvalNode>,
}

/// Raw logits and numerically stable partition function `log_z = logsumexp(logits)` for one
/// requested output node (`want_logits == true`) of [`TrieBatchSpec`].
#[derive(Debug, Clone, PartialEq)]
pub struct TrieNodeLogits {
    pub node_index: usize,
    pub log_z: f32,
    pub logits: Vec<f32>,
}

/// Numerically stable `logsumexp(logits)` accumulated in `f64` with zero heap allocation
/// and `-20.0` tail pruning (`exp(-20) ≈ 2.06e-9`, `< 2e-4` nats over 100k+ vocab).
pub fn logsumexp_f32(logits: &[f32]) -> f32 {
    if logits.is_empty() {
        return f32::NEG_INFINITY;
    }
    let mut max_logit = f32::NEG_INFINITY;
    for &v in logits {
        if v.is_nan() {
            return f32::NAN;
        }
        if v > max_logit {
            max_logit = v;
        }
    }
    if !max_logit.is_finite() {
        return max_logit;
    }
    let mut sum = 0.0_f64;
    for &v in logits {
        let d = v - max_logit;
        if d > -20.0_f32 {
            sum += (d as f64).exp();
        }
    }
    if sum > 0.0 {
        (max_logit as f64 + sum.ln()) as f32
    } else {
        max_logit
    }
}

/// Abstract inference engine interface decoupling linguistic/session logic from C FFI.
pub trait InferenceEngine: Send {
    fn n_vocab(&self) -> usize;
    fn n_ctx(&self) -> u32;
    fn n_batch(&self) -> u32;
    fn n_seq_max(&self) -> u32;
    fn device_info(&self) -> &DeviceInfo;
    fn tokens_evaluated(&self) -> u64;

    fn tokenize(&self, text: &str, add_special: bool, parse_special: bool) -> Vec<TokenId>;
    fn detokenize(&self, tokens: &[TokenId]) -> String;
    /// Returns raw token bytes without UTF-8 lossy replacement for continuation-byte alignment.
    fn token_piece_bytes(&self, token: TokenId) -> Vec<u8>;
    fn build_prompt(&self, system_prompt: &str) -> Vec<TokenId>;

    /// Atomic chunked decode returning full-vocabulary next-token probabilities.
    /// Rolls KV back to `base` and returns `None` on cancellation, overflow, or failure.
    fn eval_next(&mut self, tokens: &[TokenId], cancel: Option<&CancelToken>) -> Option<Vec<f32>>;

    fn n_past(&self) -> KvPos;
    fn set_n_past(&mut self, pos: KvPos);
    fn memory_clear(&mut self);
    /// Removes KV entries in `[p0, p1)`; `p1 < 0` means through the end, setting `n_past = p0`.
    fn seq_rm(&mut self, p0: KvPos, p1: KvPos);
    fn save_seq_state(&mut self) -> Vec<u8>;
    /// Clears target slot memory and sets its `n_past = 0` on entry and on failure.
    fn load_seq_state(&mut self, data: &[u8]) -> bool;

    /// Configured resident focus slots `S` (`1..=8`).
    fn context_slots(&self) -> u32 {
        1
    }

    /// Total sequence IDs supported in unified KV (`0..S` resident + `S..total_seq_slots` transient).
    fn total_seq_slots(&self) -> u32 {
        self.n_seq_max()
    }

    /// True for recurrent or hybrid models (e.g. GDN/Mamba/RWKV) where partial KV branching is unsupported.
    fn is_hybrid_or_recurrent(&self) -> bool {
        false
    }

    /// Currently active resident slot in `0..context_slots()`.
    fn active_slot(&self) -> i32 {
        0
    }

    /// Switches the active resident `seq_id` in `0..context_slots()`.
    fn set_active_slot(&mut self, _slot: i32) {}

    fn slot_n_past(&self, slot: i32) -> KvPos {
        if slot == self.active_slot() {
            self.n_past()
        } else {
            0
        }
    }

    fn set_slot_n_past(&mut self, slot: i32, pos: KvPos) {
        if slot == self.active_slot() {
            self.set_n_past(pos);
        }
    }

    fn seq_cp_slot(&mut self, _src_slot: i32, _dst_slot: i32, _p0: KvPos, _p1: KvPos) -> bool {
        false
    }

    fn seq_rm_slot(&mut self, slot: i32, p0: KvPos, p1: KvPos) {
        if slot == self.active_slot() {
            self.seq_rm(p0, p1);
        }
    }

    /// Removes transient branch sequences (`s >= context_slots()`), leaving resident slots `0..S` intact.
    fn clear_branch_seqs(&mut self, _branch_seqs: &[i32]) {}

    fn save_seq_state_slot(&mut self, slot: i32) -> Vec<u8> {
        let prev = self.active_slot();
        if slot == prev {
            return self.save_seq_state();
        }
        self.set_active_slot(slot);
        let data = self.save_seq_state();
        self.set_active_slot(prev);
        data
    }

    fn load_seq_state_slot(&mut self, slot: i32, data: &[u8]) -> bool {
        let prev = self.active_slot();
        if slot == prev {
            return self.load_seq_state(data);
        }
        self.set_active_slot(slot);
        let ok = self.load_seq_state(data);
        self.set_active_slot(prev);
        ok
    }

    fn build_ime_prompt(&self, system_prompt: &str, user_prompt: &str) -> Vec<TokenId> {
        let _ = user_prompt;
        self.build_prompt(system_prompt)
    }

    fn eval_trie_batch(
        &mut self,
        _spec: &TrieBatchSpec,
        _cancel: Option<&CancelToken>,
    ) -> Option<Vec<TrieNodeLogits>> {
        None
    }
}

const MOCK_KV_MAGIC: &[u8; 8] = b"MOCKKV01";
const DEFAULT_MOCK_TOTAL_SEQ_SLOTS: u32 = 32;

type ChunkHook = Box<dyn FnMut(usize, &[TokenId]) + Send>;
type TrieLogitsHook = Box<dyn Fn(&[TokenId], TokenId, KvPos) -> Vec<f32> + Send>;

/// Deterministic in-memory `InferenceEngine` for unit and integration tests.
pub struct MockInferenceEngine {
    pieces: Vec<Vec<u8>>,
    piece_to_id: HashMap<Vec<u8>, TokenId>,
    n_ctx: u32,
    n_batch: u32,
    context_slots: u32,
    total_seq_slots: u32,
    active_slot: i32,
    hybrid_or_recurrent: bool,
    device: DeviceInfo,
    seq_kv: Vec<Vec<TokenId>>,
    seq_n_past: Vec<KvPos>,
    tokens_evaluated: u64,
    next_probs: Option<Vec<f32>>,
    fail_on_eval: bool,
    fail_on_chunk: Option<usize>,
    on_chunk: Option<ChunkHook>,
    trie_logits_hook: Option<TrieLogitsHook>,
}

impl MockInferenceEngine {
    pub fn new(n_ctx: u32, n_batch: u32) -> Self {
        let total_seq_slots = DEFAULT_MOCK_TOTAL_SEQ_SLOTS;
        Self {
            pieces: Vec::new(),
            piece_to_id: HashMap::new(),
            n_ctx,
            n_batch: n_batch.max(1),
            context_slots: 1,
            total_seq_slots,
            active_slot: 0,
            hybrid_or_recurrent: false,
            device: DeviceInfo::mock_cpu(),
            seq_kv: vec![Vec::new(); total_seq_slots as usize],
            seq_n_past: vec![0; total_seq_slots as usize],
            tokens_evaluated: 0,
            next_probs: None,
            fail_on_eval: false,
            fail_on_chunk: None,
            on_chunk: None,
            trie_logits_hook: None,
        }
    }

    pub fn with_vocab(pieces: Vec<Vec<u8>>, n_ctx: u32, n_batch: u32) -> Self {
        let mut engine = Self::new(n_ctx, n_batch);
        for piece in pieces {
            engine.register_token_bytes(piece);
        }
        engine
    }

    pub fn with_slots(mut self, context_slots: u32, total_seq_slots: u32) -> Self {
        self.set_context_slots(context_slots);
        self.set_total_seq_slots(total_seq_slots);
        self
    }

    pub fn set_context_slots(&mut self, slots: u32) {
        let clamped = slots.clamp(1, 8);
        self.context_slots = clamped;
        if self.total_seq_slots < clamped {
            self.set_total_seq_slots(clamped);
        }
        if self.active_slot >= clamped as i32 {
            self.active_slot = 0;
        }
    }

    pub fn set_total_seq_slots(&mut self, total: u32) {
        let next_total = total.max(self.context_slots);
        self.total_seq_slots = next_total;
        self.seq_kv.resize_with(next_total as usize, Vec::new);
        self.seq_n_past.resize(next_total as usize, 0);
    }

    pub fn set_hybrid_or_recurrent(&mut self, val: bool) {
        self.hybrid_or_recurrent = val;
    }

    pub fn register_token_bytes(&mut self, bytes: Vec<u8>) -> TokenId {
        if let Some(&id) = self.piece_to_id.get(&bytes) {
            return id;
        }
        let id = self.pieces.len() as TokenId;
        self.piece_to_id.insert(bytes.clone(), id);
        self.pieces.push(bytes);
        id
    }

    pub fn register_token_str(&mut self, s: &str) -> TokenId {
        self.register_token_bytes(s.as_bytes().to_vec())
    }

    pub fn set_device_info(&mut self, info: DeviceInfo) {
        self.device = info;
    }

    pub fn set_next_probs(&mut self, probs: Vec<f32>) {
        self.next_probs = Some(probs);
    }

    pub fn set_fail_eval_next(&mut self, fail: bool) {
        self.fail_on_eval = fail;
    }

    pub fn set_fail_on_chunk(&mut self, chunk_index: Option<usize>) {
        self.fail_on_chunk = chunk_index;
    }

    pub fn set_on_chunk<F>(&mut self, hook: F)
    where
        F: FnMut(usize, &[TokenId]) + Send + 'static,
    {
        self.on_chunk = Some(Box::new(hook));
    }

    pub fn clear_on_chunk(&mut self) {
        self.on_chunk = None;
    }

    pub fn set_trie_logits_hook<F>(&mut self, hook: F)
    where
        F: Fn(&[TokenId], TokenId, KvPos) -> Vec<f32> + Send + 'static,
    {
        self.trie_logits_hook = Some(Box::new(hook));
    }

    pub fn clear_trie_logits_hook(&mut self) {
        self.trie_logits_hook = None;
    }

    pub fn kv_tokens(&self) -> &[TokenId] {
        self.slot_kv_tokens(self.active_slot)
    }

    pub fn slot_kv_tokens(&self, slot: i32) -> &[TokenId] {
        if slot < 0 || (slot as usize) >= self.seq_kv.len() {
            return &[];
        }
        &self.seq_kv[slot as usize]
    }

    fn default_probs(&self) -> Vec<f32> {
        let n = self.pieces.len();
        if n == 0 {
            return Vec::new();
        }
        vec![1.0_f32 / n as f32; n]
    }

    fn default_trie_logits(&self) -> Vec<f32> {
        let n = self.pieces.len();
        if n == 0 {
            return Vec::new();
        }
        if let Some(probs) = &self.next_probs
            && probs.len() == n
        {
            return probs.iter().map(|&p| p.max(1e-30_f32).ln()).collect();
        }
        vec![0.0_f32; n]
    }
}

impl Default for MockInferenceEngine {
    fn default() -> Self {
        Self::new(4096, 512)
    }
}

impl InferenceEngine for MockInferenceEngine {
    fn n_vocab(&self) -> usize {
        self.pieces.len()
    }

    fn n_ctx(&self) -> u32 {
        self.n_ctx
    }

    fn n_batch(&self) -> u32 {
        self.n_batch
    }

    fn n_seq_max(&self) -> u32 {
        self.context_slots
    }

    fn device_info(&self) -> &DeviceInfo {
        &self.device
    }

    fn tokens_evaluated(&self) -> u64 {
        self.tokens_evaluated
    }

    fn tokenize(&self, text: &str, _add_special: bool, _parse_special: bool) -> Vec<TokenId> {
        let bytes = text.as_bytes();
        let mut out = Vec::new();
        let mut i = 0;
        while i < bytes.len() {
            let mut matched: Option<(usize, TokenId)> = None;
            let max_len = (bytes.len() - i).min(64);
            for len in (1..=max_len).rev() {
                if let Some(&id) = self.piece_to_id.get(&bytes[i..i + len]) {
                    matched = Some((len, id));
                    break;
                }
            }
            if let Some((len, id)) = matched {
                out.push(id);
                i += len;
            } else {
                i += 1;
            }
        }
        out
    }

    fn detokenize(&self, tokens: &[TokenId]) -> String {
        let mut bytes = Vec::new();
        for &tok in tokens {
            bytes.extend_from_slice(&self.token_piece_bytes(tok));
        }
        String::from_utf8_lossy(&bytes).into_owned()
    }

    fn token_piece_bytes(&self, token: TokenId) -> Vec<u8> {
        if token < 0 {
            return Vec::new();
        }
        self.pieces
            .get(token as usize)
            .cloned()
            .unwrap_or_default()
    }

    fn build_prompt(&self, system_prompt: &str) -> Vec<TokenId> {
        self.tokenize(system_prompt, true, true)
    }

    fn eval_next(&mut self, tokens: &[TokenId], cancel: Option<&CancelToken>) -> Option<Vec<f32>> {
        if tokens.is_empty() {
            return None;
        }
        let slot = self.active_slot;
        if slot < 0 || (slot as u32) >= self.context_slots {
            return None;
        }
        let base = self.seq_n_past[slot as usize].max(0);
        if (base as usize).saturating_add(tokens.len()) > self.n_ctx as usize {
            return None;
        }
        if self.fail_on_eval {
            return None;
        }

        let batch = self.n_batch.max(1) as usize;
        for (chunk_idx, chunk) in tokens.chunks(batch).enumerate() {
            if let Some(hook) = self.on_chunk.as_mut() {
                hook(chunk_idx, chunk);
            }
            if cancel.is_some_and(CancelToken::is_cancelled) {
                self.seq_rm_slot(slot, base, -1);
                return None;
            }
            if self.fail_on_chunk == Some(chunk_idx) {
                self.seq_rm_slot(slot, base, -1);
                return None;
            }
            self.seq_kv[slot as usize].extend_from_slice(chunk);
            self.seq_n_past[slot as usize] =
                self.seq_n_past[slot as usize].saturating_add(chunk.len() as KvPos);
            self.tokens_evaluated = self.tokens_evaluated.saturating_add(chunk.len() as u64);
        }

        if let Some(probs) = &self.next_probs {
            Some(probs.clone())
        } else {
            Some(self.default_probs())
        }
    }

    fn n_past(&self) -> KvPos {
        self.slot_n_past(self.active_slot)
    }

    fn set_n_past(&mut self, pos: KvPos) {
        self.set_slot_n_past(self.active_slot, pos);
    }

    fn memory_clear(&mut self) {
        for kv in &mut self.seq_kv {
            kv.clear();
        }
        self.seq_n_past.fill(0);
    }

    fn seq_rm(&mut self, p0: KvPos, p1: KvPos) {
        self.seq_rm_slot(self.active_slot, p0, p1);
    }

    fn save_seq_state(&mut self) -> Vec<u8> {
        self.save_seq_state_slot(self.active_slot)
    }

    fn load_seq_state(&mut self, data: &[u8]) -> bool {
        self.load_seq_state_slot(self.active_slot, data)
    }

    fn context_slots(&self) -> u32 {
        self.context_slots
    }

    fn total_seq_slots(&self) -> u32 {
        self.total_seq_slots
    }

    fn is_hybrid_or_recurrent(&self) -> bool {
        self.hybrid_or_recurrent
    }

    fn active_slot(&self) -> i32 {
        self.active_slot
    }

    fn set_active_slot(&mut self, slot: i32) {
        if slot >= 0 && (slot as u32) < self.context_slots {
            self.active_slot = slot;
        }
    }

    fn slot_n_past(&self, slot: i32) -> KvPos {
        if slot >= 0 && (slot as usize) < self.seq_n_past.len() {
            self.seq_n_past[slot as usize]
        } else {
            0
        }
    }

    fn set_slot_n_past(&mut self, slot: i32, pos: KvPos) {
        if slot >= 0 && (slot as u32) < self.context_slots {
            self.seq_n_past[slot as usize] = pos.max(0);
        }
    }

    fn seq_cp_slot(&mut self, src_slot: i32, dst_slot: i32, p0: KvPos, p1: KvPos) -> bool {
        let total = self.total_seq_slots as i32;
        if !(0..total).contains(&src_slot) || !(0..total).contains(&dst_slot) {
            return false;
        }
        let start = p0.max(0) as usize;
        let src_len = self.seq_kv[src_slot as usize].len();
        if p1 >= 0 && start > p1 as usize {
            return false;
        }
        let end = if p1 < 0 {
            src_len
        } else {
            (p1 as usize).min(src_len)
        };
        if start > end {
            return false;
        }
        if src_slot == dst_slot {
            return true;
        }
        let slice: Vec<TokenId> = self.seq_kv[src_slot as usize][start..end].to_vec();
        let dst_kv = &mut self.seq_kv[dst_slot as usize];
        if start == 0 && dst_kv.is_empty() {
            *dst_kv = slice;
        } else {
            if dst_kv.len() < start {
                return false;
            }
            if dst_kv.len() < end {
                dst_kv.resize(end, 0);
            }
            dst_kv[start..end].copy_from_slice(&slice);
        }
        let copied_end = end as KvPos;
        if copied_end > self.seq_n_past[dst_slot as usize] {
            self.seq_n_past[dst_slot as usize] = copied_end;
        }
        true
    }

    fn seq_rm_slot(&mut self, slot: i32, p0: KvPos, p1: KvPos) {
        if slot < 0 {
            for s in 0..self.total_seq_slots as i32 {
                self.seq_rm_slot(s, p0, p1);
            }
            return;
        }
        if (slot as usize) >= self.seq_kv.len() {
            return;
        }
        let idx = slot as usize;
        let start = p0.max(0) as usize;
        if p1 < 0 {
            if start < self.seq_kv[idx].len() {
                self.seq_kv[idx].truncate(start);
            }
            self.seq_n_past[idx] = start as KvPos;
        } else {
            let end = (p1 as usize).min(self.seq_kv[idx].len());
            if start < end {
                self.seq_kv[idx].drain(start..end);
            }
            if self.seq_n_past[idx] > start as KvPos {
                self.seq_n_past[idx] = start as KvPos;
            }
        }
    }

    fn clear_branch_seqs(&mut self, branch_seqs: &[i32]) {
        let s_min = self.context_slots as i32;
        let s_max = self.total_seq_slots as i32;
        for &sid in branch_seqs {
            if (s_min..s_max).contains(&sid) {
                self.seq_rm_slot(sid, -1, -1);
            }
        }
    }

    fn save_seq_state_slot(&mut self, slot: i32) -> Vec<u8> {
        if slot < 0 || (slot as u32) >= self.context_slots {
            return Vec::new();
        }
        let kv_tokens = &self.seq_kv[slot as usize];
        let mut out = Vec::with_capacity(16 + kv_tokens.len() * 4);
        out.extend_from_slice(MOCK_KV_MAGIC);
        let len = kv_tokens.len() as u32;
        out.extend_from_slice(&len.to_le_bytes());
        let mut checksum: u32 = 0;
        for &tok in kv_tokens {
            let bytes = tok.to_le_bytes();
            out.extend_from_slice(&bytes);
            checksum = checksum.wrapping_mul(31).wrapping_add(tok as u32);
        }
        out.extend_from_slice(&checksum.to_le_bytes());
        out
    }

    fn load_seq_state_slot(&mut self, slot: i32, data: &[u8]) -> bool {
        if slot < 0 || (slot as u32) >= self.context_slots {
            return false;
        }
        // Clear ONLY the destination slot so other resident slots remain untouched.
        let idx = slot as usize;
        self.seq_kv[idx].clear();
        self.seq_n_past[idx] = 0;

        if data.len() < 16 || &data[..8] != MOCK_KV_MAGIC {
            return false;
        }
        let len = u32::from_le_bytes([data[8], data[9], data[10], data[11]]) as usize;
        let expected_size = match len.checked_mul(4).and_then(|n| n.checked_add(16)) {
            Some(sz) => sz,
            None => return false,
        };
        if data.len() != expected_size {
            return false;
        }
        let mut tokens = Vec::with_capacity(len);
        let mut checksum: u32 = 0;
        let mut offset = 12;
        for _ in 0..len {
            let tok = i32::from_le_bytes([
                data[offset],
                data[offset + 1],
                data[offset + 2],
                data[offset + 3],
            ]);
            checksum = checksum.wrapping_mul(31).wrapping_add(tok as u32);
            tokens.push(tok);
            offset += 4;
        }
        let stored_checksum = u32::from_le_bytes([
            data[offset],
            data[offset + 1],
            data[offset + 2],
            data[offset + 3],
        ]);
        if stored_checksum != checksum {
            return false;
        }
        self.seq_kv[idx] = tokens;
        // Contract: caller must explicitly call set_n_past() / set_slot_n_past() after load.
        self.seq_n_past[idx] = 0;
        true
    }

    fn build_ime_prompt(&self, system_prompt: &str, user_prompt: &str) -> Vec<TokenId> {
        if user_prompt.is_empty() {
            return self.build_prompt(system_prompt);
        }
        let combined = format!("{system_prompt}\n{user_prompt}");
        self.tokenize(&combined, true, true)
    }

    fn eval_trie_batch(
        &mut self,
        spec: &TrieBatchSpec,
        cancel: Option<&CancelToken>,
    ) -> Option<Vec<TrieNodeLogits>> {
        if self.fail_on_eval || self.hybrid_or_recurrent {
            return None;
        }
        if cancel.is_some_and(CancelToken::is_cancelled) {
            return None;
        }

        let s_min = self.context_slots as i32;
        let s_max = self.total_seq_slots as i32;
        let n_vocab = self.pieces.len();

        for &(src_seq, dst_seq, copy_end_pos) in &spec.branch_copies {
            if !(0..s_max).contains(&src_seq)
                || !(s_min..s_max).contains(&dst_seq)
                || copy_end_pos < 0
                || (copy_end_pos as u32) > self.n_ctx
            {
                return None;
            }
        }
        if spec.nodes.len() > self.n_batch.max(1) as usize {
            return None;
        }
        for node in &spec.nodes {
            if node.pos < 0 || (node.pos as u32) >= self.n_ctx || node.seq_ids.is_empty() {
                return None;
            }
            if n_vocab > 0 && (node.token < 0 || (node.token as usize) >= n_vocab) {
                return None;
            }
            for &sid in &node.seq_ids {
                if !(s_min..s_max).contains(&sid) {
                    return None;
                }
            }
        }

        let mut touched: Vec<i32> = Vec::new();
        let mut mark_touched = |sid: i32| {
            if !touched.contains(&sid) {
                touched.push(sid);
            }
        };

        for &(src_seq, dst_seq, copy_end_pos) in &spec.branch_copies {
            mark_touched(dst_seq);
            self.seq_rm_slot(dst_seq, -1, -1);
            if copy_end_pos > 0 && !self.seq_cp_slot(src_seq, dst_seq, 0, copy_end_pos) {
                self.clear_branch_seqs(&touched);
                return None;
            }
            if (self.seq_kv[dst_seq as usize].len() as KvPos) != copy_end_pos {
                self.clear_branch_seqs(&touched);
                return None;
            }
        }

        if spec.nodes.is_empty() {
            return Some(Vec::new());
        }

        let mut out = Vec::new();
        for (node_index, node) in spec.nodes.iter().enumerate() {
            let mut unique_sids: Vec<i32> = Vec::with_capacity(node.seq_ids.len());
            for &sid in &node.seq_ids {
                if !unique_sids.contains(&sid) {
                    unique_sids.push(sid);
                    mark_touched(sid);
                }
            }
            // Enforce coupled-sequence position alignment (`llama_batch_allocr` invariant):
            // every sequence sharing `node` must currently end right at `node.pos`.
            for &sid in &unique_sids {
                if (self.seq_kv[sid as usize].len() as KvPos) != node.pos {
                    self.clear_branch_seqs(&touched);
                    return None;
                }
            }
            for &sid in &unique_sids {
                self.seq_kv[sid as usize].push(node.token);
                self.seq_n_past[sid as usize] = node.pos + 1;
            }
            if node.want_logits {
                let first_sid = unique_sids[0] as usize;
                let logits = if let Some(hook) = &self.trie_logits_hook {
                    hook(&self.seq_kv[first_sid], node.token, node.pos)
                } else {
                    self.default_trie_logits()
                };
                let log_z = logsumexp_f32(&logits);
                out.push(TrieNodeLogits {
                    node_index,
                    log_z,
                    logits,
                });
            }
        }

        self.tokens_evaluated = self
            .tokens_evaluated
            .saturating_add(spec.nodes.len() as u64);
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_backend_serializes_option_a_lowercase() {
        assert_eq!(serde_json::to_string(&DeviceBackend::Cpu).unwrap(), "\"cpu\"");
        assert_eq!(
            serde_json::to_string(&DeviceBackend::Vulkan).unwrap(),
            "\"vulkan\""
        );
        assert_eq!(
            serde_json::to_string(&DeviceBackend::Cuda).unwrap(),
            "\"cuda\""
        );
        assert_eq!(
            serde_json::to_string(&DeviceBackend::Metal).unwrap(),
            "\"metal\""
        );
        assert_eq!(DeviceBackend::Metal.as_str(), "metal");
        assert_eq!(serde_json::to_string(&DeviceKind::IGpu).unwrap(), "\"igpu\"");
        assert_eq!(serde_json::to_string(&DeviceKind::DGpu).unwrap(), "\"dgpu\"");

        let info = DeviceInfo {
            kind: DeviceKind::IGpu,
            backend: DeviceBackend::Vulkan,
            name: "Intel Iris Xe".to_string(),
            openvino_device: None,
            note: None,
            available: true,
        };
        let json = serde_json::to_string(&info).unwrap();
        assert!(!json.contains("openvino_device"));
        assert!(!json.contains("note"));
        assert!(json.contains("\"backend\":\"vulkan\""));
    }

    #[test]
    fn cancel_token_triggers_on_watermark_or_disconnect() {
        let watermark = Arc::new(AtomicU64::new(0));
        let disconnected = Arc::new(AtomicBool::new(false));
        let token = CancelToken::new(Arc::clone(&watermark), 5, Arc::clone(&disconnected));
        assert!(!token.is_cancelled());

        watermark.store(4, Ordering::Release);
        assert!(!token.is_cancelled());

        watermark.store(5, Ordering::Release);
        assert!(token.is_cancelled());

        watermark.store(0, Ordering::Release);
        assert!(!token.is_cancelled());

        disconnected.store(true, Ordering::Release);
        assert!(token.is_cancelled());
    }

    #[test]
    fn mock_engine_chunked_cancel_and_failure_roll_back_kv() {
        let mut engine = MockInferenceEngine::with_vocab(
            vec![b"a".to_vec(), b"b".to_vec(), b"c".to_vec(), b"d".to_vec()],
            32,
            2,
        );
        assert!(engine.eval_next(&[0], None).is_some());
        assert_eq!(engine.n_past(), 1);

        let watermark = Arc::new(AtomicU64::new(0));
        let wm_hook = Arc::clone(&watermark);
        let disconnected = Arc::new(AtomicBool::new(false));
        let cancel = CancelToken::new(watermark, 1, disconnected);
        engine.set_on_chunk(move |chunk_idx, _| {
            if chunk_idx == 1 {
                wm_hook.store(1, Ordering::Release);
            }
        });

        let res = engine.eval_next(&[0, 1, 2, 3], Some(&cancel));
        assert!(res.is_none());
        assert_eq!(engine.n_past(), 1);
        assert_eq!(engine.kv_tokens(), &[0]);

        engine.clear_on_chunk();
        engine.set_fail_eval_next(true);
        assert!(engine.eval_next(&[1, 2], None).is_none());
        assert_eq!(engine.n_past(), 1);
        assert_eq!(engine.kv_tokens(), &[0]);

        engine.set_fail_eval_next(false);
        engine.set_fail_on_chunk(Some(1));
        assert!(engine.eval_next(&[1, 2, 3], None).is_none());
        assert_eq!(engine.n_past(), 1);
        assert_eq!(engine.kv_tokens(), &[0]);
    }

    #[test]
    fn mock_engine_kv_snapshot_roundtrip_and_corruption() {
        let mut engine = MockInferenceEngine::with_vocab(vec![b"x".to_vec(), b"y".to_vec()], 16, 4);
        assert!(engine.eval_next(&[0, 1, 0], None).is_some());
        let snap = engine.save_seq_state();
        engine.memory_clear();
        assert_eq!(engine.n_past(), 0);
        assert!(engine.kv_tokens().is_empty());

        assert!(engine.load_seq_state(&snap));
        assert_eq!(engine.n_past(), 0);
        assert_eq!(engine.kv_tokens(), &[0, 1, 0]);
        engine.set_n_past(3);
        assert_eq!(engine.n_past(), 3);

        let mut corrupt = snap.clone();
        if let Some(last) = corrupt.last_mut() {
            *last ^= 0xFF;
        }
        assert!(!engine.load_seq_state(&corrupt));
        assert_eq!(engine.n_past(), 0);
        assert!(engine.kv_tokens().is_empty());

        assert!(!engine.load_seq_state(&snap[..8]));
        assert_eq!(engine.n_past(), 0);
        assert!(engine.kv_tokens().is_empty());
    }

    #[test]
    fn multi_slot_isolation_snapshot_restore_and_trie_batch() {
        let mut engine = MockInferenceEngine::with_vocab(
            vec![
                b"sys".to_vec(),
                b"usr".to_vec(),
                b"a".to_vec(),
                b"b".to_vec(),
                b"c".to_vec(),
                b"d".to_vec(),
            ],
            64,
            16,
        )
        .with_slots(4, 32);

        assert_eq!(engine.context_slots(), 4);
        assert_eq!(engine.n_seq_max(), 4);
        assert_eq!(engine.total_seq_slots(), 32);
        assert_eq!(engine.active_slot(), 0);

        // Slot 0 prefill + commit
        assert!(engine.eval_next(&[0, 1, 2], None).is_some());
        assert_eq!(engine.n_past(), 3);
        assert_eq!(engine.slot_kv_tokens(0), &[0, 1, 2]);

        // Share prompt prefix [0..2) into resident slot 1 without touching slot 0's commit token
        assert!(engine.seq_cp_slot(0, 1, 0, 2));
        engine.set_active_slot(1);
        assert_eq!(engine.active_slot(), 1);
        assert_eq!(engine.n_past(), 2);
        assert!(engine.eval_next(&[3], None).is_some());
        assert_eq!(engine.slot_kv_tokens(1), &[0, 1, 3]);
        assert_eq!(engine.slot_kv_tokens(0), &[0, 1, 2]);

        // Save slot 1, corrupt-load into slot 2, verify slots 0 and 1 stay completely intact
        let snap1 = engine.save_seq_state_slot(1);
        assert!(!engine.load_seq_state_slot(2, b"bad"));
        assert_eq!(engine.slot_kv_tokens(0), &[0, 1, 2]);
        assert_eq!(engine.slot_kv_tokens(1), &[0, 1, 3]);

        assert!(engine.load_seq_state_slot(2, &snap1));
        engine.set_slot_n_past(2, 3);
        assert_eq!(engine.slot_kv_tokens(2), &[0, 1, 3]);
        assert_eq!(engine.slot_n_past(2), 3);

        // Tree-attention batch on transient branch seqs 4 and 5 copied from resident slot 0 (len=3):
        // Shared parent token `4` at pos=3 on seqs [4, 5], then leaf children `2` (seq 4) and `5` (seq 5) at pos=4.
        engine.set_trie_logits_hook(|history, tok, _pos| {
            let mut logits = vec![-2.0_f32; 6];
            if tok == 4 && history.len() == 4 {
                logits[2] = 3.0;
                logits[5] = 1.0;
            }
            logits
        });
        let spec = TrieBatchSpec {
            branch_copies: vec![(0, 4, 3), (0, 5, 3)],
            nodes: vec![
                TrieEvalNode {
                    token: 4,
                    pos: 3,
                    seq_ids: vec![4, 5],
                    want_logits: true,
                },
                TrieEvalNode {
                    token: 2,
                    pos: 4,
                    seq_ids: vec![4],
                    want_logits: false,
                },
                TrieEvalNode {
                    token: 5,
                    pos: 4,
                    seq_ids: vec![5],
                    want_logits: true,
                },
            ],
        };
        let out = engine.eval_trie_batch(&spec, None).expect("trie batch ok");
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].node_index, 0);
        assert_eq!(out[1].node_index, 2);
        let expected_lse = logsumexp_f32(&out[0].logits);
        assert!((out[0].log_z - expected_lse).abs() < 1e-6);
        assert!(out[0].logits[2] - out[0].log_z > out[0].logits[5] - out[0].log_z);

        // Resident slots 0..4 are untouched, and clear_branch_seqs wipes only transient seqs >= 4.
        assert_eq!(engine.slot_kv_tokens(0), &[0, 1, 2]);
        assert_eq!(engine.slot_kv_tokens(4), &[0, 1, 2, 4, 2]);
        assert_eq!(engine.slot_kv_tokens(5), &[0, 1, 2, 4, 5]);
        engine.clear_branch_seqs(&[0, 1, 4, 5]);
        assert_eq!(engine.slot_kv_tokens(0), &[0, 1, 2]);
        assert_eq!(engine.slot_kv_tokens(1), &[0, 1, 3]);
        assert!(engine.slot_kv_tokens(4).is_empty());
        assert!(engine.slot_kv_tokens(5).is_empty());

        // Reject writing to resident slot (< context_slots) or divergent coupled sequences.
        let bad_resident = TrieBatchSpec {
            branch_copies: vec![(0, 1, 3)],
            nodes: vec![],
        };
        assert!(engine.eval_trie_batch(&bad_resident, None).is_none());

        let divergent = TrieBatchSpec {
            branch_copies: vec![(0, 4, 3), (0, 5, 2)],
            nodes: vec![TrieEvalNode {
                token: 4,
                pos: 3,
                seq_ids: vec![4, 5],
                want_logits: true,
            }],
        };
        assert!(engine.eval_trie_batch(&divergent, None).is_none());
        assert!(engine.slot_kv_tokens(4).is_empty());
        assert!(engine.slot_kv_tokens(5).is_empty());
    }

    #[test]
    fn logsumexp_f32_tail_cutoff_matches_exact_within_2e4_nats() {
        assert_eq!(logsumexp_f32(&[]), f32::NEG_INFINITY);
        assert_eq!(
            logsumexp_f32(&[f32::NEG_INFINITY, f32::NEG_INFINITY]),
            f32::NEG_INFINITY
        );
        assert!(logsumexp_f32(&[f32::NAN]).is_nan());
        assert!(logsumexp_f32(&[1.0, f32::NAN, 5.0]).is_nan());
        assert_eq!(logsumexp_f32(&[1.0, f32::INFINITY]), f32::INFINITY);

        // Realistic 130,560-vocab distribution (matching MiniCPM5 post-prompt shape):
        // 1 peak at 22.0, 64 hot candidates in [8.0..18.0], and ~130,495 cold bulk tokens
        // distributed across [-14.0..1.99] (i.e. d in [-36.0..-20.01]).
        let n_vocab = 130_560usize;
        let mut logits = Vec::with_capacity(n_vocab);
        logits.push(22.0_f32);
        for i in 1..65 {
            logits.push(8.0 + (i as f32) * 0.15);
        }
        for i in 65..n_vocab {
            logits.push(1.99 - ((i % 16) as f32));
        }

        let max_val = 22.0_f64;
        let exact_sum: f64 = logits.iter().map(|&x| ((x as f64) - max_val).exp()).sum();
        let exact_lse = (max_val + exact_sum.ln()) as f32;
        let fast_lse = logsumexp_f32(&logits);
        let diff = (fast_lse - exact_lse).abs();
        assert!(
            diff < 2e-4,
            "expected < 2e-4 nats error across 130,560 vocab, got diff={diff} (fast={fast_lse}, exact={exact_lse})"
        );

        // Adversarial worst-case: all 130,559 non-max tokens pinned right below cutoff (d = -20.01)
        // is still bounded by 130,559 * exp(-20.01) < 3e-4 nats.
        let mut worst = vec![1.99_f32; n_vocab];
        worst[0] = 22.0;
        let worst_exact_sum: f64 = worst.iter().map(|&x| ((x as f64) - max_val).exp()).sum();
        let worst_exact = (max_val + worst_exact_sum.ln()) as f32;
        let worst_fast = logsumexp_f32(&worst);
        assert!((worst_fast - worst_exact).abs() < 3e-4);
    }
}
