//! `LlamaEngine` implementing `llm_ime_be_core::InferenceEngine`, plus the
//! testable chunked batch decode helper [`eval_next_chunked`].
//!
//! Invariants:
//! - Never calls `llama_log_set`.
//! - Uses two-pass dynamic buffer probing for `llama_model_meta_val_str` so
//!   large chat templates (e.g. MiniCPM5-1B's 9,062-byte `tokenizer.chat_template`)
//!   are never silently truncated.
//! - Keeps the pinned `[ggml_backend_dev_t; 2]` sentinel list owned inside
//!   `LlamaEngine` so `params.devices` stays valid for the model lifetime.
//! - `load_seq_state` clears sequence memory and resets `n_past = 0` on entry
//!   and on failure.

use std::path::PathBuf;

use llm_ime_be_core::{CancelToken, KvPos, TokenId};

use crate::device::ResolvedDevice;

/// Options passed to [`LlamaEngine::load`].
#[derive(Debug, Clone)]
pub struct LlamaEngineOptions {
    pub model_path: PathBuf,
    pub resolved_device: ResolvedDevice,
    pub context_size: u32,
    pub threads: i32,
}

/// Numerically stable softmax converting raw logits to probabilities.
fn softmax_probs(logits: &[f32]) -> Vec<f32> {
    if logits.is_empty() {
        return Vec::new();
    }
    let mut max_logit = f32::NEG_INFINITY;
    for &v in logits {
        if v > max_logit {
            max_logit = v;
        }
    }
    let mut probs = vec![0.0_f32; logits.len()];
    let mut sum = 0.0_f64;
    for (dst, &v) in probs.iter_mut().zip(logits.iter()) {
        let e = (v - max_logit).exp();
        *dst = e;
        sum += e as f64;
    }
    if sum > 0.0 {
        let inv = (1.0_f64 / sum) as f32;
        for p in &mut probs {
            *p *= inv;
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
    use std::ffi::{CString, c_char};
    use std::ptr;
    use std::slice;

    use llm_ime_be_core::{CancelToken, DeviceInfo, InferenceEngine, KvPos, TokenId};

    use crate::device::ResolvedDevice;
    use crate::ffi;

    use super::{LlamaEngineOptions, eval_next_chunked};

    /// Real `llama.cpp`-backed inference engine.
    pub struct LlamaEngine {
        model: *mut ffi::llama_model,
        ctx: *mut ffi::llama_context,
        vocab: *const ffi::llama_vocab,
        batch: *mut ffi::llama_batch_ext,
        mem: ffi::llama_memory_t,
        n_vocab: i32,
        n_past: KvPos,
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

            let mut cparams = unsafe { ffi::llama_context_default_params() };
            cparams.n_ctx = options.context_size;
            cparams.n_batch = options.context_size.min(512);
            cparams.n_seq_max = 1;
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
                n_past: 0,
                tokens_evaluated: 0,
                device: options.resolved_device.info,
                pinned_devices,
            })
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
                unsafe { ffi::llama_n_ctx_seq(self.ctx) }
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
                unsafe { ffi::llama_n_seq_max(self.ctx) }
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
            let mut tokens = vec![0_i32; text.len() + 8];
            let mut n = unsafe {
                ffi::llama_tokenize(
                    self.vocab,
                    text.as_ptr() as *const c_char,
                    text.len() as i32,
                    tokens.as_mut_ptr(),
                    tokens.len() as i32,
                    add_special,
                    parse_special,
                )
            };
            if n < 0 {
                let needed = (-n) as usize;
                tokens.resize(needed, 0);
                n = unsafe {
                    ffi::llama_tokenize(
                        self.vocab,
                        text.as_ptr() as *const c_char,
                        text.len() as i32,
                        tokens.as_mut_ptr(),
                        tokens.len() as i32,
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
            if self.vocab.is_null() || tokens.is_empty() {
                return String::new();
            }
            let mut buf = vec![0_u8; tokens.len() * 8 + 16];
            let mut n = unsafe {
                ffi::llama_detokenize(
                    self.vocab,
                    tokens.as_ptr(),
                    tokens.len() as i32,
                    buf.as_mut_ptr() as *mut c_char,
                    buf.len() as i32,
                    false,
                    false,
                )
            };
            if n < 0 {
                let needed = (-n) as usize;
                buf.resize(needed, 0);
                n = unsafe {
                    ffi::llama_detokenize(
                        self.vocab,
                        tokens.as_ptr(),
                        tokens.len() as i32,
                        buf.as_mut_ptr() as *mut c_char,
                        buf.len() as i32,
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
            if self.vocab.is_null() {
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
                let needed = (-n) as usize;
                let mut large = vec![0_u8; needed];
                let n2 = unsafe {
                    ffi::llama_token_to_piece(
                        self.vocab,
                        token,
                        large.as_mut_ptr() as *mut c_char,
                        large.len() as i32,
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
            // Two-pass dynamic buffer for `tokenizer.chat_template` so templates
            // larger than 8 KiB (e.g. MiniCPM5-1B's 9,062-byte template) work.
            let key = c"tokenizer.chat_template";
            let mut probe: c_char = 0;
            let tn = unsafe {
                ffi::llama_model_meta_val_str(self.model, key.as_ptr(), &mut probe, 1)
            };
            if tn > 0 {
                let mut tmpl = vec![0_u8; (tn as usize) + 1];
                unsafe {
                    ffi::llama_model_meta_val_str(
                        self.model,
                        key.as_ptr(),
                        tmpl.as_mut_ptr() as *mut c_char,
                        tmpl.len(),
                    );
                }
                if let Ok(content_c) = CString::new(system_prompt) {
                    let msg = ffi::llama_chat_message {
                        role: c"system".as_ptr(),
                        content: content_c.as_ptr(),
                    };
                    let mut out = vec![0_u8; system_prompt.len() * 2 + 512];
                    let mut n = unsafe {
                        ffi::llama_chat_apply_template(
                            tmpl.as_ptr() as *const c_char,
                            &msg,
                            1,
                            true,
                            out.as_mut_ptr() as *mut c_char,
                            out.len() as i32,
                        )
                    };
                    if n > out.len() as i32 {
                        out.resize(n as usize, 0);
                        n = unsafe {
                            ffi::llama_chat_apply_template(
                                tmpl.as_ptr() as *const c_char,
                                &msg,
                                1,
                                true,
                                out.as_mut_ptr() as *mut c_char,
                                out.len() as i32,
                            )
                        };
                    }
                    if n > 0 {
                        out.truncate(n as usize);
                        let rendered = String::from_utf8_lossy(&out);
                        return self.tokenize(&rendered, true, true);
                    }
                }
            }
            self.tokenize(system_prompt, true, false)
        }

        fn eval_next(&mut self, tokens: &[TokenId], cancel: Option<&CancelToken>) -> Option<Vec<f32>> {
            if self.ctx.is_null() {
                return None;
            }
            let ctx = self.ctx;
            let batch = self.batch;
            let mem = self.mem;
            let n_vocab = self.n_vocab.max(0) as usize;
            let n_ctx = self.n_ctx();
            let batch_limit = self.n_batch().max(1) as usize;

            let probs = eval_next_chunked(
                tokens,
                &mut self.n_past,
                n_ctx,
                batch_limit,
                cancel,
                |chunk_base, chunk, is_last_chunk| {
                    unsafe { ffi::llama_batch_ext_clear(batch) };
                    let chunk_len = chunk.len();
                    for (offset, &tok) in chunk.iter().enumerate() {
                        let idx = unsafe { ffi::llama_batch_ext_add_token(batch, 0, tok) };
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
                    let rc = unsafe {
                        ffi::llama_process(ctx, ffi::LLAMA_PROCESS_TYPE_DECODE, batch)
                    };
                    if rc != 0 {
                        return Err(rc);
                    }
                    Ok(())
                },
                |base| {
                    if !mem.is_null() {
                        unsafe { ffi::llama_memory_seq_rm(mem, 0, base, -1) };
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
            self.n_past
        }

        fn set_n_past(&mut self, pos: KvPos) {
            self.n_past = pos.max(0);
        }

        fn memory_clear(&mut self) {
            if !self.mem.is_null() {
                unsafe { ffi::llama_memory_clear(self.mem, true) };
            }
            self.n_past = 0;
        }

        fn seq_rm(&mut self, p0: KvPos, p1: KvPos) {
            if !self.mem.is_null() {
                unsafe { ffi::llama_memory_seq_rm(self.mem, 0, p0, p1) };
            }
            self.n_past = p0.max(0);
        }

        fn save_seq_state(&mut self) -> Vec<u8> {
            if self.ctx.is_null() {
                return Vec::new();
            }
            let size = unsafe { ffi::llama_state_seq_get_size(self.ctx, 0) };
            if size == 0 {
                return Vec::new();
            }
            let mut data = vec![0_u8; size];
            let written = unsafe {
                ffi::llama_state_seq_get_data(self.ctx, data.as_mut_ptr(), data.len(), 0)
            };
            if written == 0 {
                return Vec::new();
            }
            data.truncate(written);
            data
        }

        fn load_seq_state(&mut self, data: &[u8]) -> bool {
            // Clear sequence memory and reset `n_past` on entry and on failure
            // so callers never reuse stale KV metadata.
            self.memory_clear();
            if self.ctx.is_null() || data.is_empty() {
                return false;
            }
            let read = unsafe {
                ffi::llama_state_seq_set_data(self.ctx, data.as_ptr(), data.len(), 0)
            };
            if read == 0 {
                self.memory_clear();
                return false;
            }
            true
        }
    }
}

#[cfg(not(feature = "link-llama"))]
mod linked {
    use llm_ime_be_core::{CancelToken, DeviceInfo, InferenceEngine, KvPos, TokenId};

    use super::LlamaEngineOptions;

    /// Stub engine compiled when `link-llama` is disabled (e.g. Linux CI).
    pub struct LlamaEngine {
        device: DeviceInfo,
        n_past: KvPos,
    }

    impl LlamaEngine {
        pub fn load(_options: LlamaEngineOptions) -> Result<Self, String> {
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
            0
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
            self.n_past
        }

        fn set_n_past(&mut self, pos: KvPos) {
            self.n_past = pos.max(0);
        }

        fn memory_clear(&mut self) {
            self.n_past = 0;
        }

        fn seq_rm(&mut self, p0: KvPos, _p1: KvPos) {
            self.n_past = p0.max(0);
        }

        fn save_seq_state(&mut self) -> Vec<u8> {
            Vec::new()
        }

        fn load_seq_state(&mut self, _data: &[u8]) -> bool {
            self.n_past = 0;
            false
        }
    }
}

pub use linked::LlamaEngine;
