//! Private C ABI bindings for pinned `llama.cpp` commit
//! `1579b02545274244eb159d204218d8dfab37baf0`.
//!
//! Strictly declares EXACTLY 9 types (6 opaque handles + 3 by-value structs)
//! and EXACTLY 42 C functions (under `feature = "link-llama"`).

#![allow(non_camel_case_types, dead_code)]

use std::ffi::{c_char, c_void};

// --- 6 opaque handle types ---

#[repr(C)]
pub(crate) struct llama_model {
    _private: [u8; 0],
}

#[repr(C)]
pub(crate) struct llama_context {
    _private: [u8; 0],
}

#[repr(C)]
pub(crate) struct llama_vocab {
    _private: [u8; 0],
}

#[repr(C)]
pub(crate) struct llama_batch_ext {
    _private: [u8; 0],
}

pub(crate) type llama_memory_t = *mut c_void;
pub(crate) type ggml_backend_dev_t = *mut c_void;

// --- 3 by-value C ABI structs (llama.cpp 1579b02545274244eb159d204218d8dfab37baf0 x64) ---

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub(crate) struct llama_model_params {
    pub devices: *mut ggml_backend_dev_t,
    pub tensor_buft_overrides: *const c_void,
    pub n_gpu_layers: i32,
    pub split_mode: i32,
    pub load_mode: i32,
    pub lazy_mode: i32,
    pub main_gpu: i32,
    pub tensor_split: *const f32,
    pub progress_callback: Option<unsafe extern "C" fn(progress: f32, user_data: *mut c_void) -> bool>,
    pub progress_callback_user_data: *mut c_void,
    pub kv_overrides: *const c_void,
    pub vocab_only: bool,
    pub check_tensors: bool,
    pub use_extra_bufts: bool,
    pub no_host: bool,
    pub no_alloc: bool,
    pub load_mtp: bool,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub(crate) struct llama_context_params {
    pub n_ctx: u32,
    pub n_batch: u32,
    pub n_ubatch: u32,
    pub n_seq_max: u32,
    pub n_rs_seq: u32,
    pub n_outputs_max: u32,
    pub n_outputs_max_per_seq: u32,
    pub n_threads: i32,
    pub n_threads_batch: i32,
    pub ctx_type: i32,
    pub rope_scaling_type: i32,
    pub pooling_type: i32,
    pub attention_type: i32,
    pub flash_attn_type: i32,
    pub rope_freq_base: f32,
    pub rope_freq_scale: f32,
    pub yarn_ext_factor: f32,
    pub yarn_attn_factor: f32,
    pub yarn_beta_fast: f32,
    pub yarn_beta_slow: f32,
    pub yarn_orig_ctx: u32,
    pub cb_eval: Option<unsafe extern "C" fn(t: *mut c_void, ask: bool, user_data: *mut c_void) -> bool>,
    pub cb_eval_user_data: *mut c_void,
    pub type_k: i32,
    pub type_v: i32,
    pub moe_cache_size: usize,
    pub moe_cache_cpu_share: f32,
    pub abort_callback: Option<unsafe extern "C" fn(data: *mut c_void) -> bool>,
    pub abort_callback_data: *mut c_void,
    pub embeddings: bool,
    pub offload_kqv: bool,
    pub no_perf: bool,
    pub op_offload: bool,
    pub swa_full: bool,
    pub kv_unified: bool,
    pub samplers: *mut c_void,
    pub n_samplers: usize,
    pub ctx_other: *mut llama_context,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub(crate) struct llama_chat_message {
    pub role: *const c_char,
    pub content: *const c_char,
}

// --- Constants from llama.h / ggml-backend.h ---

pub(crate) const LLAMA_PROCESS_TYPE_DECODE: i32 = 1;

// --- 42 C functions (only linked when `link-llama` feature is enabled) ---

#[cfg(feature = "link-llama")]
unsafe extern "C" {
    pub(crate) fn llama_backend_init();
    pub(crate) fn llama_backend_free();

    pub(crate) fn ggml_backend_dev_count() -> usize;
    pub(crate) fn ggml_backend_dev_get(index: usize) -> ggml_backend_dev_t;
    pub(crate) fn ggml_backend_dev_name(device: ggml_backend_dev_t) -> *const c_char;
    pub(crate) fn ggml_backend_dev_description(device: ggml_backend_dev_t) -> *const c_char;
    pub(crate) fn ggml_backend_dev_type(device: ggml_backend_dev_t) -> u32;

    pub(crate) fn llama_model_default_params() -> llama_model_params;
    pub(crate) fn llama_model_load_from_file(
        path_model: *const c_char,
        params: llama_model_params,
    ) -> *mut llama_model;
    pub(crate) fn llama_model_free(model: *mut llama_model);
    pub(crate) fn llama_model_get_vocab(model: *const llama_model) -> *const llama_vocab;
    pub(crate) fn llama_vocab_n_tokens(vocab: *const llama_vocab) -> i32;
    pub(crate) fn llama_model_is_recurrent(model: *const llama_model) -> bool;
    pub(crate) fn llama_model_is_hybrid(model: *const llama_model) -> bool;

    pub(crate) fn llama_context_default_params() -> llama_context_params;
    pub(crate) fn llama_init_from_model(
        model: *mut llama_model,
        params: llama_context_params,
    ) -> *mut llama_context;
    pub(crate) fn llama_free(ctx: *mut llama_context);

    pub(crate) fn llama_n_ctx_seq(ctx: *const llama_context) -> u32;
    pub(crate) fn llama_n_batch(ctx: *const llama_context) -> u32;
    pub(crate) fn llama_n_seq_max(ctx: *const llama_context) -> u32;

    pub(crate) fn llama_tokenize(
        vocab: *const llama_vocab,
        text: *const c_char,
        text_len: i32,
        tokens: *mut i32,
        n_tokens_max: i32,
        add_special: bool,
        parse_special: bool,
    ) -> i32;
    pub(crate) fn llama_detokenize(
        vocab: *const llama_vocab,
        tokens: *const i32,
        n_tokens: i32,
        text: *mut c_char,
        text_len_max: i32,
        remove_special: bool,
        unparse_special: bool,
    ) -> i32;
    pub(crate) fn llama_token_to_piece(
        vocab: *const llama_vocab,
        token: i32,
        buf: *mut c_char,
        length: i32,
        lstrip: i32,
        special: bool,
    ) -> i32;

    pub(crate) fn llama_model_meta_val_str(
        model: *const llama_model,
        key: *const c_char,
        buf: *mut c_char,
        buf_size: usize,
    ) -> i32;
    pub(crate) fn llama_chat_apply_template(
        tmpl: *const c_char,
        chat: *const llama_chat_message,
        n_msg: usize,
        add_ass: bool,
        buf: *mut c_char,
        length: i32,
    ) -> i32;

    pub(crate) fn llama_batch_ext_init(ctx: *mut llama_context) -> *mut llama_batch_ext;
    pub(crate) fn llama_batch_ext_free(batch: *mut llama_batch_ext);
    pub(crate) fn llama_batch_ext_clear(batch: *mut llama_batch_ext);
    pub(crate) fn llama_batch_ext_add_token(
        batch: *mut llama_batch_ext,
        seq_id: i32,
        id: i32,
    ) -> i32;
    pub(crate) fn llama_batch_ext_add_seq(
        batch: *mut llama_batch_ext,
        idx: i32,
        seq_id: i32,
    ) -> bool;
    pub(crate) fn llama_batch_ext_set_pos(
        batch: *mut llama_batch_ext,
        idx: i32,
        pos: *const i32,
    ) -> bool;
    pub(crate) fn llama_batch_ext_set_output_logits(
        batch: *mut llama_batch_ext,
        idx: i32,
        value: bool,
    ) -> bool;

    pub(crate) fn llama_process(
        ctx: *mut llama_context,
        process_type: i32,
        batch: *mut llama_batch_ext,
    ) -> i32;
    pub(crate) fn llama_get_logits_ith(ctx: *mut llama_context, i: i32) -> *mut f32;

    pub(crate) fn llama_get_memory(ctx: *const llama_context) -> llama_memory_t;
    pub(crate) fn llama_memory_clear(mem: llama_memory_t, data: bool);
    pub(crate) fn llama_memory_seq_rm(
        mem: llama_memory_t,
        seq_id: i32,
        p0: i32,
        p1: i32,
    ) -> bool;
    pub(crate) fn llama_memory_seq_cp(
        mem: llama_memory_t,
        seq_id_src: i32,
        seq_id_dst: i32,
        p0: i32,
        p1: i32,
    );
    pub(crate) fn llama_memory_seq_keep(mem: llama_memory_t, seq_id: i32);

    pub(crate) fn llama_state_seq_get_size(ctx: *mut llama_context, seq_id: i32) -> usize;
    pub(crate) fn llama_state_seq_get_data(
        ctx: *mut llama_context,
        dst: *mut u8,
        size: usize,
        seq_id: i32,
    ) -> usize;
    pub(crate) fn llama_state_seq_set_data(
        ctx: *mut llama_context,
        src: *const u8,
        size: usize,
        dest_seq_id: i32,
    ) -> usize;
}
