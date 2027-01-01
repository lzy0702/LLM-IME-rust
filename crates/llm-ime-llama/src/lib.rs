//! Minimal C FFI wrapper for pinned `llama.cpp` commit
//! `1579b02545274244eb159d204218d8dfab37baf0` and two-phase device manager
//! (Option A: `CPU + Vulkan + CUDA`).

mod device;
mod engine;
mod ffi;

pub use device::{
    BackendDeviceEntry, GGML_DEV_TYPE_CPU, GGML_DEV_TYPE_GPU, GGML_DEV_TYPE_IGPU,
    GPU_OFFLOAD_LAYERS, LlamaBackendGuard, ResolvedDevice, enumerate_device_statuses,
    enumerate_statuses_from_registry, enumerate_statuses_from_registry_for_os,
    last_prepared_preference, prepare_device_env, resolve_and_pin_device,
    resolve_device_from_registry, resolve_device_from_registry_for_os,
};
pub use engine::{
    INTERNAL_TOTAL_SEQ_SLOTS, LlamaEngine, LlamaEngineOptions, MAX_UNIFIED_KV_CELLS,
    TRANSIENT_BRANCH_KV_HEADROOM, compute_unified_kv_cells, eval_next_chunked,
    validate_trie_batch_spec,
};

/// Layout snapshot of the 3 by-value C ABI structs in the private `ffi` module,
/// exposed strictly for compile/integration-time ABI verification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AbiLayout {
    pub model_params_size: usize,
    pub model_params_devices_offset: usize,
    pub model_params_n_gpu_layers_offset: usize,
    pub model_params_load_mode_offset: usize,
    pub model_params_load_mtp_offset: usize,

    pub context_params_size: usize,
    pub context_params_n_ctx_offset: usize,
    pub context_params_n_batch_offset: usize,
    pub context_params_n_ubatch_offset: usize,
    pub context_params_n_seq_max_offset: usize,
    pub context_params_n_threads_offset: usize,
    pub context_params_kv_unified_offset: usize,

    pub chat_message_size: usize,
    pub chat_message_role_offset: usize,
    pub chat_message_content_offset: usize,
}

/// Returns the `size_of` and `offset_of!` layout of the private `ffi` structs.
pub const fn abi_layout() -> AbiLayout {
    use core::mem::{offset_of, size_of};
    AbiLayout {
        model_params_size: size_of::<ffi::llama_model_params>(),
        model_params_devices_offset: offset_of!(ffi::llama_model_params, devices),
        model_params_n_gpu_layers_offset: offset_of!(ffi::llama_model_params, n_gpu_layers),
        model_params_load_mode_offset: offset_of!(ffi::llama_model_params, load_mode),
        model_params_load_mtp_offset: offset_of!(ffi::llama_model_params, load_mtp),

        context_params_size: size_of::<ffi::llama_context_params>(),
        context_params_n_ctx_offset: offset_of!(ffi::llama_context_params, n_ctx),
        context_params_n_batch_offset: offset_of!(ffi::llama_context_params, n_batch),
        context_params_n_ubatch_offset: offset_of!(ffi::llama_context_params, n_ubatch),
        context_params_n_seq_max_offset: offset_of!(ffi::llama_context_params, n_seq_max),
        context_params_n_threads_offset: offset_of!(ffi::llama_context_params, n_threads),
        context_params_kv_unified_offset: offset_of!(ffi::llama_context_params, kv_unified),

        chat_message_size: size_of::<ffi::llama_chat_message>(),
        chat_message_role_offset: offset_of!(ffi::llama_chat_message, role),
        chat_message_content_offset: offset_of!(ffi::llama_chat_message, content),
    }
}
