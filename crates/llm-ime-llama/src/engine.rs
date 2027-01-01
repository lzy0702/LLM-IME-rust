//! `LlamaEngine` implementing `llm_ime_be_core::InferenceEngine`, plus the
//! testable chunked batch decode helper [`eval_next_chunked`] and unified
//! multi-slot / tree-attention helpers.
//!
//! Invariants:
//! - Never calls `llama_log_set`.
//! - Uses two-pass dynamic buffer probing for `llama_model_meta_val_str` so
//!   large chat templates (e.g. MiniCPM5-1B's 9,062-byte `tokenizer.chat_template`)
//!   are never silently truncated.
//! - Keeps the pinned `[ggml_backend_dev_t; 2]` sentinel list owned inside
//!   `LlamaEngine` so `params.devices` stays valid for the model lifetime.
//! - `load_seq_state_slot` clears ONLY the target resident slot (`seq_rm(slot, -1, -1)`)
//!   and resets its `slot_n_past` on entry and on failure, never wiping sibling slots.
//! - `clear_branch_seqs` removes only transient branch sequences `s >= context_slots`
//!   via `llama_memory_seq_rm(mem, s, -1, -1)` (never `llama_memory_seq_keep(mem, 0)`).

use std::path::PathBuf;

use llm_ime_be_core::engine::TrieBatchSpec;
use llm_ime_be_core::{CancelToken, KvPos, TokenId};

use crate::device::ResolvedDevice;

pub const INTERNAL_TOTAL_SEQ_SLOTS: u32 = 32;
const _: () = assert!(INTERNAL_TOTAL_SEQ_SLOTS <= 64);
pub const MAX_UNIFIED_KV_CELLS: u64 = 32_768;
pub const TRANSIENT_BRANCH_KV_HEADROOM: u64 = 256;

/// Options passed to [`LlamaEngine::load`].
#[derive(Debug, Clone)]
pub struct LlamaEngineOptions {
    pub model_path: PathBuf,
    pub resolved_device: ResolvedDevice,
    pub context_size: u32,
    pub context_slots: u8,
    pub threads: i32,
}

/// Computes `(effective_per_slot_ctx, clamped_context_slots, unified_n_ctx)` for the unified KV pool.
///
/// Sizes `unified_n_ctx = min(32768, requested_ctx * s + 256)` and clamps `effective_per_slot_ctx`
/// so `per_slot_ctx * s + 256 <= unified_n_ctx` holds across all `1..=8` resident slots
/// (e.g. `4096 x 4 -> (4096, 4, 16640)`, `8192 x 8 -> (4064, 8, 32768)`), preventing physical
/// unified KV cell exhaustion before per-slot 90% trim runs.
pub fn compute_unified_kv_cells(context_size: u32, context_slots: u8) -> (u32, u32, u32) {
    let s = context_slots.clamp(1, 8) as u32;
    let requested_ctx = context_size.max(256);
    let unified_n_ctx = ((requested_ctx as u64)
        .saturating_mul(s as u64)
        .saturating_add(TRANSIENT_BRANCH_KV_HEADROOM))
    .min(MAX_UNIFIED_KV_CELLS) as u32;
    let max_per_slot = unified_n_ctx.saturating_sub(TRANSIENT_BRANCH_KV_HEADROOM as u32) / s;
    let per_slot_ctx = requested_ctx
        .min(max_per_slot)
        .max(512.min(requested_ctx));
    (per_slot_ctx, s, unified_n_ctx)
}

/// Validates a [`TrieBatchSpec`] against per-slot context, batch limit, vocabulary size,
/// and the `[context_slots, total_seq_slots)` transient branch partition before mutating KV.
pub fn validate_trie_batch_spec(
    spec: &TrieBatchSpec,
    per_slot_ctx: u32,
    n_batch: u32,
    n_vocab: usize,
    context_slots: u32,
    total_seq_slots: u32,
) -> bool {
    if total_seq_slots <= context_slots || n_vocab == 0 {
        return false;
    }
    let s_min = context_slots as i32;
    let s_max = total_seq_slots as i32;

    for &(src_seq, dst_seq, copy_end_pos) in &spec.branch_copies {
        if !(0..s_max).contains(&src_seq)
            || !(s_min..s_max).contains(&dst_seq)
            || copy_end_pos < 0
            || (copy_end_pos as u32) > per_slot_ctx
        {
            return false;
        }
    }
    if spec.nodes.len() > n_batch.max(1) as usize {
        return false;
    }
    for node in &spec.nodes {
        if node.token < 0
            || (node.token as usize) >= n_vocab
            || node.pos < 0
            || (node.pos as u32) >= per_slot_ctx
            || node.seq_ids.is_empty()
        {
            return false;
        }
        for &sid in &node.seq_ids {
            if !(s_min..s_max).contains(&sid) {
                return false;
            }
        }
    }
    true
}

/// Numerically stable softmax converting raw logits to probabilities.
///
/// Returns an all-zero vector if any logit is `NaN` or `max_logit` is non-finite.
/// Prunes subnormal/underflow tails below `-70.0` (`exp(-70) ≈ 3.98e-31 < MIN_PROB_FLOOR = 1e-30`)
/// so normal `f32` probabilities down to `1e-30` stay continuous in `root_log_prob` (avoiding a
/// artificial step cliff at `-20.0` on cross-lingual contexts) while skipping subnormal `expf`
/// and pruning `< exp(-20)` terms from the `f64` normalization denominator when negligible.
fn softmax_probs(logits: &[f32]) -> Vec<f32> {
    if logits.is_empty() {
        return Vec::new();
    }
    let mut max_logit = f32::NEG_INFINITY;
    for &v in logits {
        if v.is_nan() {
            return vec![0.0_f32; logits.len()];
        }
        if v > max_logit {
            max_logit = v;
        }
    }
    let mut probs = vec![0.0_f32; logits.len()];
    if !max_logit.is_finite() {
        return probs;
    }
    let mut sum = 0.0_f64;
    for (dst, &v) in probs.iter_mut().zip(logits.iter()) {
        let d = v - max_logit;
        if d > -70.0_f32 {
            let e = d.exp();
            *dst = e;
            sum += e as f64;
        }
    }
    if sum > 0.0 {
        let inv = (1.0_f64 / sum) as f32;
        for p in &mut probs {
            if *p != 0.0 {
                *p *= inv;
            }
        }
    }
    probs
}

/// Atomic chunked decode helper testable on Linux without linked `llama.cpp`.
///
/// Validates context capacity up front, splits `tokens` into chunks of at most
/// `batch_limit` (clamped to `>= 1`), checks `cancel` before each chunk, and on
/// cancellation, `process_chunk` error (`Err(rc)`), or missing logits invokes
/// `rollback(base_pos)` and restores `*n_past = base_pos` before returning `None`.
#[allow(clippy::too_many_arguments)]
pub fn eval_next_chunked<P, R, L>(
    tokens: &[TokenId],
    n_past: &mut KvPos,
    n_ctx: u32,
    batch_limit: usize,
    cancel: Option<&CancelToken>,
    mut process_chunk: P,
    mut rollback: R,
    mut read_logits: L,
) -> Option<Vec<f32>>
where
    P: FnMut(KvPos, &[TokenId], bool) -> Result<(), i32>,
    R: FnMut(KvPos),
    L: FnMut() -> Option<Vec<f32>>,
{
    if tokens.is_empty() {
        return None;
    }
    let base = *n_past;
    let ctx_size = n_ctx as usize;
    if base < 0 || (base as usize) > ctx_size || tokens.len() > ctx_size - (base as usize) {
        return None;
    }

    let limit = batch_limit.max(1);
    let total = tokens.len();
    let mut start = 0usize;
    while start < total {
        if cancel.is_some_and(CancelToken::is_cancelled) {
            rollback(base);
            *n_past = base;
            return None;
        }
        let end = (start + limit).min(total);
        let is_last = end == total;
        let chunk_base = base + start as KvPos;
        if process_chunk(chunk_base, &tokens[start..end], is_last).is_err() {
            rollback(base);
            *n_past = base;
            return None;
        }
        *n_past = base + end as KvPos;
        start = end;
    }

    let logits = match read_logits() {
        Some(l) => l,
        None => {
            rollback(base);
            *n_past = base;
            return None;
        }
    };

    *n_past = base + total as KvPos;
    Some(softmax_probs(&logits))
}

#[cfg(feature = "link-llama")]
mod linked {
    use std::ffi::{CStr, CString, c_char};
    use std::ptr;
    use std::slice;

    use llm_ime_be_core::engine::{TrieBatchSpec, TrieNodeLogits, logsumexp_f32};
    use llm_ime_be_core::{CancelToken, DeviceInfo, InferenceEngine, KvPos, TokenId};

    use crate::device::ResolvedDevice;
    use crate::ffi;

    use super::{
        INTERNAL_TOTAL_SEQ_SLOTS, LlamaEngineOptions, compute_unified_kv_cells, eval_next_chunked,
        validate_trie_batch_spec,
    };

    /// Real `llama.cpp`-backed inference engine supporting `1..=8` resident focus slots
    /// plus transient tree-attention candidate rescoring branches in unified KV memory.
    pub struct LlamaEngine {
        model: *mut ffi::llama_model,
        ctx: *mut ffi::llama_context,
        vocab: *const ffi::llama_vocab,
        batch: *mut ffi::llama_batch_ext,
        mem: ffi::llama_memory_t,
        n_vocab: i32,
        per_slot_ctx: u32,
        context_slots: u32,
        total_seq_slots: u32,
        is_hybrid_or_recurrent: bool,
        slot_n_past: [KvPos; 8],
        active_slot: i32,
        tokens_evaluated: u64,
        device: DeviceInfo,
        // Heap-allocated so `params.devices` stays at a stable address for the
        // lifetime of `model`.
        pinned_devices: Box<[ffi::ggml_backend_dev_t; 2]>,
    }

    // Access to `LlamaEngine` is serialized through `&mut self` (behind a `Mutex`
    // in `BackendCore`), matching llama.cpp's single-context threading contract.
    unsafe impl Send for LlamaEngine {}

    impl LlamaEngine {
        pub fn load(options: LlamaEngineOptions) -> Result<Self, String> {
            let model_path_str = options
                .model_path
                .to_str()
                .ok_or_else(|| "model path is not valid UTF-8".to_string())?;
            let model_path_c = CString::new(model_path_str)
                .map_err(|_| "model path contains interior NUL".to_string())?;

            let mut pinned_devices = Box::new([ptr::null_mut(), ptr::null_mut()]);
            let mut mparams = unsafe { ffi::llama_model_default_params() };
            apply_resolved_device(&mut mparams, &options.resolved_device, &mut pinned_devices);

            let model = unsafe { ffi::llama_model_load_from_file(model_path_c.as_ptr(), mparams) };
            if model.is_null() {
                return Err(format!("failed to load model: {model_path_str}"));
            }

            let vocab = unsafe { ffi::llama_model_get_vocab(model) };
            let n_vocab = unsafe { ffi::llama_vocab_n_tokens(vocab) };
            let is_hybrid_or_recurrent = unsafe {
                ffi::llama_model_is_recurrent(model) || ffi::llama_model_is_hybrid(model)
            };

            let (per_slot_ctx, s, unified_n_ctx) =
                compute_unified_kv_cells(options.context_size, options.context_slots);
            let total_seq_slots = if is_hybrid_or_recurrent {
                s
            } else {
                INTERNAL_TOTAL_SEQ_SLOTS
            };

            let mut cparams = unsafe { ffi::llama_context_default_params() };
            cparams.n_ctx = unified_n_ctx;
            cparams.n_batch = per_slot_ctx.min(512);
            cparams.n_seq_max = total_seq_slots;
            cparams.kv_unified = true;
            if options.threads > 0 {
                cparams.n_threads = options.threads;
                cparams.n_threads_batch = options.threads;
            }

            let ctx = unsafe { ffi::llama_init_from_model(model, cparams) };
            if ctx.is_null() {
                unsafe { ffi::llama_model_free(model) };
                return Err("failed to create llama context".to_string());
            }

            let mem = unsafe { ffi::llama_get_memory(ctx) };
            let batch = unsafe { ffi::llama_batch_ext_init(ctx) };
            if batch.is_null() {
                unsafe {
                    ffi::llama_free(ctx);
                    ffi::llama_model_free(model);
                }
                return Err("failed to initialize llama_batch_ext".to_string());
            }

            Ok(Self {
                model,
                ctx,
                vocab,
                batch,
                mem,
                n_vocab,
                per_slot_ctx,
                context_slots: s,
                total_seq_slots,
                is_hybrid_or_recurrent,
                slot_n_past: [0; 8],
                active_slot: 0,
                tokens_evaluated: 0,
                device: options.resolved_device.info,
                pinned_devices,
            })
        }

        fn apply_chat_messages(&self, messages: &[(&CStr, &str)]) -> Option<Vec<TokenId>> {
            if self.model.is_null() || messages.is_empty() {
                return None;
            }
            // Two-pass dynamic buffer for `tokenizer.chat_template` so templates
            // larger than 8 KiB (e.g. MiniCPM5-1B's 9,062-byte template) work.
            let key = c"tokenizer.chat_template";
            let mut probe: c_char = 0;
            let tn =
                unsafe { ffi::llama_model_meta_val_str(self.model, key.as_ptr(), &mut probe, 1) };
            if tn <= 0 {
                return None;
            }
            let tmpl_len = usize::try_from(tn).ok()?.checked_add(1)?;
            let mut tmpl = vec![0_u8; tmpl_len];
            let tn2 = unsafe {
                ffi::llama_model_meta_val_str(
                    self.model,
                    key.as_ptr(),
                    tmpl.as_mut_ptr() as *mut c_char,
                    tmpl.len(),
                )
            };
            if tn2 <= 0 {
                return None;
            }

            let mut c_contents: Vec<CString> = Vec::with_capacity(messages.len());
            let mut total_bytes = 0usize;
            for &(_role, content) in messages {
                total_bytes = total_bytes.saturating_add(content.len());
                c_contents.push(CString::new(content).ok()?);
            }
            let raw_msgs: Vec<ffi::llama_chat_message> = messages
                .iter()
                .zip(c_contents.iter())
                .map(|(&(role, _), content_c)| ffi::llama_chat_message {
                    role: role.as_ptr(),
                    content: content_c.as_ptr(),
                })
                .collect();

            let mut out = vec![0_u8; total_bytes.saturating_mul(2).saturating_add(512)];
            let out_cap = i32::try_from(out.len()).ok()?;
            let mut n = unsafe {
                ffi::llama_chat_apply_template(
                    tmpl.as_ptr() as *const c_char,
                    raw_msgs.as_ptr(),
                    raw_msgs.len(),
                    true,
                    out.as_mut_ptr() as *mut c_char,
                    out_cap,
                )
            };
            if n >= out_cap {
                let needed = usize::try_from(n).ok()?.checked_add(1)?;
                out.resize(needed, 0);
                let out_cap2 = i32::try_from(out.len()).ok()?;
                n = unsafe {
                    ffi::llama_chat_apply_template(
                        tmpl.as_ptr() as *const c_char,
                        raw_msgs.as_ptr(),
                        raw_msgs.len(),
                        true,
                        out.as_mut_ptr() as *mut c_char,
                        out_cap2,
                    )
                };
            }
            if n <= 0 {
                return None;
            }
            out.truncate(n as usize);
            let rendered = String::from_utf8_lossy(&out);
            Some(self.tokenize(&rendered, true, true))
        }
    }

    fn apply_resolved_device(
        mparams: &mut ffi::llama_model_params,
        resolved: &ResolvedDevice,
        pinned: &mut [ffi::ggml_backend_dev_t; 2],
    ) {
        mparams.n_gpu_layers = resolved.n_gpu_layers;
        if let Some(idx) = resolved.device_index {
            let dev = unsafe { ffi::ggml_backend_dev_get(idx) };
            if !dev.is_null() {
                pinned[0] = dev;
                pinned[1] = ptr::null_mut();
                mparams.devices = pinned.as_mut_ptr();
            }
        }
    }

    impl Drop for LlamaEngine {
        fn drop(&mut self) {
            unsafe {
                if !self.batch.is_null() {
                    ffi::llama_batch_ext_free(self.batch);
                    self.batch = ptr::null_mut();
                }
                if !self.ctx.is_null() {
                    ffi::llama_free(self.ctx);
                    self.ctx = ptr::null_mut();
                }
                if !self.model.is_null() {
                    ffi::llama_model_free(self.model);
                    self.model = ptr::null_mut();
                }
            }
            let _ = &self.pinned_devices;
        }
    }

    impl InferenceEngine for LlamaEngine {
        fn n_vocab(&self) -> usize {
            self.n_vocab.max(0) as usize
        }

        fn n_ctx(&self) -> u32 {
            if self.ctx.is_null() {
                0
            } else {
                self.per_slot_ctx
            }
        }

        fn n_batch(&self) -> u32 {
            if self.ctx.is_null() {
                0
            } else {
                unsafe { ffi::llama_n_batch(self.ctx) }
            }
        }

        fn n_seq_max(&self) -> u32 {
            if self.ctx.is_null() {
                0
            } else {
                self.context_slots
            }
        }

        fn device_info(&self) -> &DeviceInfo {
            &self.device
        }

        fn tokens_evaluated(&self) -> u64 {
            self.tokens_evaluated
        }

        fn tokenize(&self, text: &str, add_special: bool, parse_special: bool) -> Vec<TokenId> {
            if self.vocab.is_null() {
                return Vec::new();
            }
            let Ok(text_len) = i32::try_from(text.len()) else {
                return Vec::new();
            };
            let init_cap = text.len().saturating_add(8).min(i32::MAX as usize);
            let mut tokens = vec![0_i32; init_cap];
            let mut n = unsafe {
                ffi::llama_tokenize(
                    self.vocab,
                    text.as_ptr() as *const c_char,
                    text_len,
                    tokens.as_mut_ptr(),
                    tokens.len() as i32,
                    add_special,
                    parse_special,
                )
            };
            if n < 0 {
                let Some(needed) = n.checked_neg().and_then(|v| usize::try_from(v).ok()) else {
                    return Vec::new();
                };
                let Ok(needed_i32) = i32::try_from(needed) else {
                    return Vec::new();
                };
                tokens.resize(needed, 0);
                n = unsafe {
                    ffi::llama_tokenize(
                        self.vocab,
                        text.as_ptr() as *const c_char,
                        text_len,
                        tokens.as_mut_ptr(),
                        needed_i32,
                        add_special,
                        parse_special,
                    )
                };
            }
            if n < 0 {
                return Vec::new();
            }
            tokens.truncate(n as usize);
            tokens
        }

        fn detokenize(&self, tokens: &[TokenId]) -> String {
            if self.vocab.is_null() || tokens.is_empty() || self.n_vocab <= 0 {
                return String::new();
            }
            let n_vocab = self.n_vocab;
            // Guard every token against `0..self.n_vocab` before crossing `extern "C"`:
            // `llama_detokenize` calls `id_to_token.at(tok)` without C++ `try/catch`.
            let filtered_storage: Vec<TokenId>;
            let valid_tokens: &[TokenId] = if tokens.iter().all(|&t| t >= 0 && t < n_vocab) {
                tokens
            } else {
                filtered_storage = tokens
                    .iter()
                    .copied()
                    .filter(|&t| t >= 0 && t < n_vocab)
                    .collect();
                if filtered_storage.is_empty() {
                    return String::new();
                }
                &filtered_storage
            };
            let Ok(n_tokens_i32) = i32::try_from(valid_tokens.len()) else {
                return String::new();
            };
            let init_cap = valid_tokens
                .len()
                .saturating_mul(8)
                .saturating_add(16)
                .min(i32::MAX as usize);
            let mut buf = vec![0_u8; init_cap];
            let mut n = unsafe {
                ffi::llama_detokenize(
                    self.vocab,
                    valid_tokens.as_ptr(),
                    n_tokens_i32,
                    buf.as_mut_ptr() as *mut c_char,
                    buf.len() as i32,
                    false,
                    false,
                )
            };
            if n < 0 {
                let Some(needed) = n.checked_neg().and_then(|v| usize::try_from(v).ok()) else {
                    return String::new();
                };
                let Ok(needed_i32) = i32::try_from(needed) else {
                    return String::new();
                };
                buf.resize(needed, 0);
                n = unsafe {
                    ffi::llama_detokenize(
                        self.vocab,
                        valid_tokens.as_ptr(),
                        n_tokens_i32,
                        buf.as_mut_ptr() as *mut c_char,
                        needed_i32,
                        false,
                        false,
                    )
                };
            }
            if n < 0 {
                return String::new();
            }
            buf.truncate(n as usize);
            String::from_utf8_lossy(&buf).into_owned()
        }

        fn token_piece_bytes(&self, token: TokenId) -> Vec<u8> {
            if self.vocab.is_null() || token < 0 || token >= self.n_vocab {
                return Vec::new();
            }
            let mut buf = [0_u8; 256];
            let n = unsafe {
                ffi::llama_token_to_piece(
                    self.vocab,
                    token,
                    buf.as_mut_ptr() as *mut c_char,
                    buf.len() as i32,
                    0,
                    false,
                )
            };
            if n < 0 {
                let Some(needed) = n.checked_neg().and_then(|v| usize::try_from(v).ok()) else {
                    return Vec::new();
                };
                let Ok(needed_i32) = i32::try_from(needed) else {
                    return Vec::new();
                };
                let mut large = vec![0_u8; needed];
                let n2 = unsafe {
                    ffi::llama_token_to_piece(
                        self.vocab,
                        token,
                        large.as_mut_ptr() as *mut c_char,
                        needed_i32,
                        0,
                        false,
                    )
                };
                if n2 < 0 {
                    return Vec::new();
                }
                large.truncate(n2 as usize);
                return large;
            }
            buf[..n as usize].to_vec()
        }

        fn build_prompt(&self, system_prompt: &str) -> Vec<TokenId> {
            if self.model.is_null() {
                return Vec::new();
            }
            if let Some(tokens) = self.apply_chat_messages(&[(c"system", system_prompt)]) {
                return tokens;
            }
            self.tokenize(system_prompt, true, false)
        }

        fn eval_next(
            &mut self,
            tokens: &[TokenId],
            cancel: Option<&CancelToken>,
        ) -> Option<Vec<f32>> {
            if self.ctx.is_null() {
                return None;
            }
            let active_seq = self.active_slot;
            if active_seq < 0 || (active_seq as u32) >= self.context_slots {
                return None;
            }
            let ctx = self.ctx;
            let batch = self.batch;
            let mem = self.mem;
            let n_vocab_i32 = self.n_vocab;
            let n_vocab = n_vocab_i32.max(0) as usize;
            let n_ctx = self.n_ctx();
            let batch_limit = self.n_batch().max(1) as usize;

            let probs = eval_next_chunked(
                tokens,
                &mut self.slot_n_past[active_seq as usize],
                n_ctx,
                batch_limit,
                cancel,
                |chunk_base, chunk, is_last_chunk| {
                    unsafe { ffi::llama_batch_ext_clear(batch) };
                    let chunk_len = chunk.len();
                    for (offset, &tok) in chunk.iter().enumerate() {
                        if tok < 0 || tok >= n_vocab_i32 {
                            return Err(-1);
                        }
                        let idx = unsafe { ffi::llama_batch_ext_add_token(batch, active_seq, tok) };
                        if idx < 0 {
                            return Err(idx);
                        }
                        let pos = chunk_base + offset as i32;
                        unsafe {
                            ffi::llama_batch_ext_set_pos(batch, idx, &pos);
                            ffi::llama_batch_ext_set_output_logits(
                                batch,
                                idx,
                                is_last_chunk && offset + 1 == chunk_len,
                            );
                        }
                    }
                    let rc =
                        unsafe { ffi::llama_process(ctx, ffi::LLAMA_PROCESS_TYPE_DECODE, batch) };
                    if rc != 0 {
                        return Err(rc);
                    }
                    Ok(())
                },
                |base| {
                    if !mem.is_null() {
                        unsafe { ffi::llama_memory_seq_rm(mem, active_seq, base, -1) };
                    }
                },
                || {
                    let logits_ptr = unsafe { ffi::llama_get_logits_ith(ctx, -1) };
                    if logits_ptr.is_null() || n_vocab == 0 {
                        return None;
                    }
                    Some(unsafe { slice::from_raw_parts(logits_ptr, n_vocab) }.to_vec())
                },
            )?;

            self.tokens_evaluated = self.tokens_evaluated.saturating_add(tokens.len() as u64);
            Some(probs)
        }

        fn n_past(&self) -> KvPos {
            self.slot_n_past(self.active_slot)
        }

        fn set_n_past(&mut self, pos: KvPos) {
            self.set_slot_n_past(self.active_slot, pos);
        }

        fn memory_clear(&mut self) {
            if !self.mem.is_null() {
                unsafe { ffi::llama_memory_clear(self.mem, true) };
            }
            self.slot_n_past = [0; 8];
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
            if self.ctx.is_null() {
                0
            } else {
                self.context_slots
            }
        }

        fn total_seq_slots(&self) -> u32 {
            if self.ctx.is_null() {
                0
            } else {
                self.total_seq_slots
            }
        }

        fn is_hybrid_or_recurrent(&self) -> bool {
            self.is_hybrid_or_recurrent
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
            if slot >= 0 && (slot as u32) < self.context_slots {
                self.slot_n_past[slot as usize]
            } else {
                0
            }
        }

        fn set_slot_n_past(&mut self, slot: i32, pos: KvPos) {
            if slot >= 0 && (slot as u32) < self.context_slots {
                self.slot_n_past[slot as usize] = pos.max(0);
            }
        }

        fn seq_cp_slot(&mut self, src_slot: i32, dst_slot: i32, p0: KvPos, p1: KvPos) -> bool {
            if self.mem.is_null()
                || src_slot < 0
                || dst_slot < 0
                || (src_slot as u32) >= self.total_seq_slots
                || (dst_slot as u32) >= self.total_seq_slots
            {
                return false;
            }
            if p0 >= 0 && p1 >= 0 && p0 > p1 {
                return false;
            }
            if src_slot != dst_slot {
                unsafe { ffi::llama_memory_seq_cp(self.mem, src_slot, dst_slot, p0, p1) };
            }
            if (dst_slot as u32) < self.context_slots {
                let end_pos = if p1 < 0 {
                    if (src_slot as u32) < self.context_slots {
                        self.slot_n_past[src_slot as usize]
                    } else {
                        self.slot_n_past[dst_slot as usize]
                    }
                } else {
                    p1
                };
                if end_pos > self.slot_n_past[dst_slot as usize] {
                    self.slot_n_past[dst_slot as usize] = end_pos;
                }
            }
            true
        }

        fn seq_rm_slot(&mut self, slot: i32, p0: KvPos, p1: KvPos) {
            if slot < 0 || (slot as u32) >= self.total_seq_slots {
                return;
            }
            if !self.mem.is_null() {
                unsafe { ffi::llama_memory_seq_rm(self.mem, slot, p0, p1) };
            }
            if (slot as u32) < self.context_slots {
                let clamped = p0.max(0);
                if p0 <= 0 && p1 < 0 {
                    self.slot_n_past[slot as usize] = 0;
                } else if p1 < 0 || self.slot_n_past[slot as usize] > clamped {
                    self.slot_n_past[slot as usize] = clamped;
                }
            }
        }

        fn clear_branch_seqs(&mut self, branch_seqs: &[i32]) {
            if self.mem.is_null() {
                return;
            }
            let s_min = self.context_slots as i32;
            let s_max = self.total_seq_slots as i32;
            for &seq_id in branch_seqs {
                if (s_min..s_max).contains(&seq_id) {
                    unsafe { ffi::llama_memory_seq_rm(self.mem, seq_id, -1, -1) };
                }
            }
        }

        fn save_seq_state_slot(&mut self, slot: i32) -> Vec<u8> {
            if self.ctx.is_null() || slot < 0 || (slot as u32) >= self.context_slots {
                return Vec::new();
            }
            let size = unsafe { ffi::llama_state_seq_get_size(self.ctx, slot) };
            if size == 0 {
                return Vec::new();
            }
            let mut data = vec![0_u8; size];
            let written = unsafe {
                ffi::llama_state_seq_get_data(self.ctx, data.as_mut_ptr(), data.len(), slot)
            };
            if written == 0 {
                return Vec::new();
            }
            data.truncate(written);
            data
        }

        fn load_seq_state_slot(&mut self, slot: i32, data: &[u8]) -> bool {
            if slot < 0 || (slot as u32) >= self.context_slots {
                return false;
            }
            // Clear ONLY the target slot (`seq_rm(slot, -1, -1)`), never `memory_clear`,
            // so sibling resident slots `0..context_slots` remain intact.
            if !self.mem.is_null() {
                unsafe { ffi::llama_memory_seq_rm(self.mem, slot, -1, -1) };
            }
            self.slot_n_past[slot as usize] = 0;
            if self.ctx.is_null() || data.is_empty() {
                return false;
            }
            let read = unsafe {
                ffi::llama_state_seq_set_data(self.ctx, data.as_ptr(), data.len(), slot)
            };
            if read == 0 {
                if !self.mem.is_null() {
                    unsafe { ffi::llama_memory_seq_rm(self.mem, slot, -1, -1) };
                }
                self.slot_n_past[slot as usize] = 0;
                return false;
            }
            true
        }

        fn build_ime_prompt(&self, system_prompt: &str, user_prompt: &str) -> Vec<TokenId> {
            if self.model.is_null() {
                return Vec::new();
            }
            if let Some(tokens) =
                self.apply_chat_messages(&[(c"system", system_prompt), (c"user", user_prompt)])
            {
                return tokens;
            }
            if user_prompt.is_empty() {
                self.tokenize(system_prompt, true, false)
            } else {
                let combined = format!("{system_prompt}\n{user_prompt}");
                self.tokenize(&combined, true, false)
            }
        }

        fn eval_trie_batch(
            &mut self,
            spec: &TrieBatchSpec,
            cancel: Option<&CancelToken>,
        ) -> Option<Vec<TrieNodeLogits>> {
            if self.ctx.is_null()
                || self.batch.is_null()
                || self.mem.is_null()
                || self.is_hybrid_or_recurrent
            {
                return None;
            }
            if cancel.is_some_and(CancelToken::is_cancelled) {
                return None;
            }
            let n_vocab = self.n_vocab.max(0) as usize;
            let n_batch = self.n_batch();
            if !validate_trie_batch_spec(
                spec,
                self.per_slot_ctx,
                n_batch,
                n_vocab,
                self.context_slots,
                self.total_seq_slots,
            ) {
                return None;
            }

            let mut touched_mask = 0_u64;
            for &(_src_seq, dst_seq, _copy_end_pos) in &spec.branch_copies {
                touched_mask |= 1_u64 << (dst_seq as u32);
            }
            for node in &spec.nodes {
                for &sid in &node.seq_ids {
                    touched_mask |= 1_u64 << (sid as u32);
                }
            }

            let cleanup_touched = |mem: ffi::llama_memory_t, mask: u64, s_min: u32, s_max: u32| {
                if mem.is_null() {
                    return;
                }
                for sid in s_min..s_max {
                    if (mask & (1_u64 << sid)) != 0 {
                        unsafe { ffi::llama_memory_seq_rm(mem, sid as i32, -1, -1) };
                    }
                }
            };

            for &(src_seq, dst_seq, copy_end_pos) in &spec.branch_copies {
                unsafe {
                    ffi::llama_memory_seq_rm(self.mem, dst_seq, -1, -1);
                    if copy_end_pos > 0 {
                        ffi::llama_memory_seq_cp(self.mem, src_seq, dst_seq, 0, copy_end_pos);
                    }
                }
            }

            if spec.nodes.is_empty() {
                return Some(Vec::new());
            }

            unsafe { ffi::llama_batch_ext_clear(self.batch) };
            let mut wanted_outputs: Vec<(usize, i32)> = Vec::new();

            for (node_index, node) in spec.nodes.iter().enumerate() {
                let first_seq = node.seq_ids[0];
                let idx =
                    unsafe { ffi::llama_batch_ext_add_token(self.batch, first_seq, node.token) };
                if idx < 0 {
                    cleanup_touched(
                        self.mem,
                        touched_mask,
                        self.context_slots,
                        self.total_seq_slots,
                    );
                    return None;
                }
                // `llama.h`: `llama_batch_ext_add_seq` MUST be called before `_set_*` calls.
                let mut seen_seq_mask = 1_u64 << (first_seq as u32);
                for &extra_seq in &node.seq_ids[1..] {
                    let bit = 1_u64 << (extra_seq as u32);
                    if (seen_seq_mask & bit) != 0 {
                        continue;
                    }
                    seen_seq_mask |= bit;
                    let ok = unsafe { ffi::llama_batch_ext_add_seq(self.batch, idx, extra_seq) };
                    if !ok {
                        cleanup_touched(
                            self.mem,
                            touched_mask,
                            self.context_slots,
                            self.total_seq_slots,
                        );
                        return None;
                    }
                }
                let pos = node.pos;
                let pos_ok = unsafe { ffi::llama_batch_ext_set_pos(self.batch, idx, &pos) };
                let out_ok = unsafe {
                    ffi::llama_batch_ext_set_output_logits(self.batch, idx, node.want_logits)
                };
                if !pos_ok || !out_ok {
                    cleanup_touched(
                        self.mem,
                        touched_mask,
                        self.context_slots,
                        self.total_seq_slots,
                    );
                    return None;
                }
                if node.want_logits {
                    wanted_outputs.push((node_index, idx));
                }
            }

            if cancel.is_some_and(CancelToken::is_cancelled) {
                cleanup_touched(
                    self.mem,
                    touched_mask,
                    self.context_slots,
                    self.total_seq_slots,
                );
                return None;
            }

            let rc = unsafe {
                ffi::llama_process(self.ctx, ffi::LLAMA_PROCESS_TYPE_DECODE, self.batch)
            };
            if rc != 0 {
                cleanup_touched(
                    self.mem,
                    touched_mask,
                    self.context_slots,
                    self.total_seq_slots,
                );
                return None;
            }

            let mut results = Vec::with_capacity(wanted_outputs.len());
            for (node_index, batch_idx) in wanted_outputs {
                let logits_ptr = unsafe { ffi::llama_get_logits_ith(self.ctx, batch_idx) };
                if logits_ptr.is_null() {
                    cleanup_touched(
                        self.mem,
                        touched_mask,
                        self.context_slots,
                        self.total_seq_slots,
                    );
                    return None;
                }
                let raw_slice = unsafe { slice::from_raw_parts(logits_ptr, n_vocab) };
                let log_z = logsumexp_f32(raw_slice);
                results.push(TrieNodeLogits {
                    node_index,
                    log_z,
                    logits: raw_slice.to_vec(),
                });
            }

            self.tokens_evaluated = self
                .tokens_evaluated
                .saturating_add(spec.nodes.len() as u64);
            Some(results)
        }
    }
}

#[cfg(not(feature = "link-llama"))]
mod linked {
    use llm_ime_be_core::engine::{TrieBatchSpec, TrieNodeLogits};
    use llm_ime_be_core::{CancelToken, DeviceInfo, InferenceEngine, KvPos, TokenId};

    use super::LlamaEngineOptions;

    /// Stub engine compiled when `link-llama` is disabled (e.g. Linux CI).
    pub struct LlamaEngine {
        device: DeviceInfo,
        slot_n_past: [KvPos; 8],
        active_slot: i32,
        context_slots: u32,
        total_seq_slots: u32,
    }

    impl LlamaEngine {
        pub fn load(options: LlamaEngineOptions) -> Result<Self, String> {
            let _ = (
                &options.model_path,
                &options.resolved_device,
                options.context_size,
                options.context_slots,
                options.threads,
            );
            Err("llm-ime-llama built without `link-llama` feature".to_string())
        }
    }

    impl InferenceEngine for LlamaEngine {
        fn n_vocab(&self) -> usize {
            0
        }

        fn n_ctx(&self) -> u32 {
            0
        }

        fn n_batch(&self) -> u32 {
            0
        }

        fn n_seq_max(&self) -> u32 {
            self.context_slots
        }

        fn device_info(&self) -> &DeviceInfo {
            &self.device
        }

        fn tokens_evaluated(&self) -> u64 {
            0
        }

        fn tokenize(&self, _text: &str, _add_special: bool, _parse_special: bool) -> Vec<TokenId> {
            Vec::new()
        }

        fn detokenize(&self, _tokens: &[TokenId]) -> String {
            String::new()
        }

        fn token_piece_bytes(&self, _token: TokenId) -> Vec<u8> {
            Vec::new()
        }

        fn build_prompt(&self, _system_prompt: &str) -> Vec<TokenId> {
            Vec::new()
        }

        fn eval_next(
            &mut self,
            _tokens: &[TokenId],
            _cancel: Option<&CancelToken>,
        ) -> Option<Vec<f32>> {
            None
        }

        fn n_past(&self) -> KvPos {
            self.slot_n_past(self.active_slot)
        }

        fn set_n_past(&mut self, pos: KvPos) {
            self.set_slot_n_past(self.active_slot, pos);
        }

        fn memory_clear(&mut self) {
            self.slot_n_past = [0; 8];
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
            false
        }

        fn active_slot(&self) -> i32 {
            self.active_slot
        }

        fn set_active_slot(&mut self, slot: i32) {
            let cap = self.context_slots.clamp(1, 8) as i32;
            if (0..cap).contains(&slot) {
                self.active_slot = slot;
            }
        }

        fn slot_n_past(&self, slot: i32) -> KvPos {
            if (0..8).contains(&slot) {
                self.slot_n_past[slot as usize]
            } else {
                0
            }
        }

        fn set_slot_n_past(&mut self, slot: i32, pos: KvPos) {
            if (0..8).contains(&slot) {
                self.slot_n_past[slot as usize] = pos.max(0);
            }
        }

        fn seq_cp_slot(&mut self, _src_slot: i32, _dst_slot: i32, _p0: KvPos, _p1: KvPos) -> bool {
            false
        }

        fn seq_rm_slot(&mut self, slot: i32, p0: KvPos, _p1: KvPos) {
            if (0..8).contains(&slot) {
                self.slot_n_past[slot as usize] = p0.max(0);
            }
        }

        fn clear_branch_seqs(&mut self, _branch_seqs: &[i32]) {}

        fn save_seq_state_slot(&mut self, _slot: i32) -> Vec<u8> {
            Vec::new()
        }

        fn load_seq_state_slot(&mut self, slot: i32, _data: &[u8]) -> bool {
            if (0..8).contains(&slot) {
                self.slot_n_past[slot as usize] = 0;
            }
            false
        }

        fn build_ime_prompt(&self, _system_prompt: &str, _user_prompt: &str) -> Vec<TokenId> {
            Vec::new()
        }

        fn eval_trie_batch(
            &mut self,
            _spec: &TrieBatchSpec,
            _cancel: Option<&CancelToken>,
        ) -> Option<Vec<TrieNodeLogits>> {
            None
        }
    }
}

pub use linked::LlamaEngine;
