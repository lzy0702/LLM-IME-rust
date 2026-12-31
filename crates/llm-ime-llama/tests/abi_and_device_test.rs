use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use llm_ime_be_core::{CancelToken, DeviceBackend, DeviceKind};
use llm_ime_llama::{
    BackendDeviceEntry, GGML_DEV_TYPE_CPU, GGML_DEV_TYPE_GPU, GGML_DEV_TYPE_IGPU,
    GPU_OFFLOAD_LAYERS, abi_layout, enumerate_statuses_from_registry_for_os, eval_next_chunked,
    last_prepared_preference, prepare_device_env, resolve_device_from_registry_for_os,
};
use llm_ime_proto::DevicePreference;

fn cpu_entry(index: usize) -> BackendDeviceEntry {
    BackendDeviceEntry {
        index,
        name: "CPU".to_string(),
        description: "ggml-cpu".to_string(),
        dev_type: GGML_DEV_TYPE_CPU,
    }
}

fn vulkan_igpu_entry(index: usize) -> BackendDeviceEntry {
    BackendDeviceEntry {
        index,
        name: "Vulkan0".to_string(),
        description: "Intel Arc 140V".to_string(),
        dev_type: GGML_DEV_TYPE_IGPU,
    }
}

fn vulkan_dgpu_entry(index: usize) -> BackendDeviceEntry {
    BackendDeviceEntry {
        index,
        name: "Vulkan0".to_string(),
        description: "AMD Radeon RX 7800 XT".to_string(),
        dev_type: GGML_DEV_TYPE_GPU,
    }
}

fn cuda_dgpu_entry(index: usize) -> BackendDeviceEntry {
    BackendDeviceEntry {
        index,
        name: "CUDA0".to_string(),
        description: "NVIDIA GeForce RTX 4090".to_string(),
        dev_type: GGML_DEV_TYPE_GPU,
    }
}

fn metal_gpu_entry(index: usize) -> BackendDeviceEntry {
    BackendDeviceEntry {
        index,
        name: "MTL0".to_string(),
        description: "Apple M3".to_string(),
        dev_type: GGML_DEV_TYPE_GPU, // ggml-metal registers GPU(1), not IGPU(2)
    }
}

#[test]
fn abi_layouts_match_pinned_llama_cpp_1579b025_x64() {
    let l = abi_layout();

    assert_eq!(l.model_params_size, 80);
    assert_eq!(l.model_params_devices_offset, 0);
    assert_eq!(l.model_params_n_gpu_layers_offset, 16);
    assert_eq!(l.model_params_load_mode_offset, 24);
    assert_eq!(l.model_params_load_mtp_offset, 77);

    assert_eq!(l.context_params_size, 176);
    assert_eq!(l.context_params_n_ctx_offset, 0);
    assert_eq!(l.context_params_n_batch_offset, 4);
    assert_eq!(l.context_params_n_ubatch_offset, 8);
    assert_eq!(l.context_params_n_seq_max_offset, 12);
    assert_eq!(l.context_params_n_threads_offset, 28);
    assert_eq!(l.context_params_kv_unified_offset, 149);

    assert_eq!(l.chat_message_size, 16);
    assert_eq!(l.chat_message_role_offset, 0);
    assert_eq!(l.chat_message_content_offset, 8);
}

#[test]
fn two_phase_device_init_fixes_dl_cuda_and_auto_falls_back_to_cpu_without_gpu() {
    // Phase 1: record preference before backend init, no device cache populated.
    prepare_device_env(DevicePreference::DGpu);
    assert_eq!(last_prepared_preference(), Some(DevicePreference::DGpu));

    // Phase 2: dynamic registry loaded after `llama_backend_init()`.
    let full = vec![cpu_entry(0), vulkan_igpu_entry(1), cuda_dgpu_entry(2)];

    let (info, idx, ngl) =
        resolve_device_from_registry_for_os(DevicePreference::DGpu, &full, false);
    assert_eq!(info.kind, DeviceKind::DGpu);
    assert_eq!(info.backend, DeviceBackend::Cuda);
    assert_eq!(idx, Some(2));
    assert_eq!(ngl, GPU_OFFLOAD_LAYERS);

    // dGPU falls back to Vulkan GPU(1) when CUDA is absent.
    let vulkan_only_dgpu = vec![cpu_entry(0), vulkan_dgpu_entry(1)];
    let (info, idx, ngl) =
        resolve_device_from_registry_for_os(DevicePreference::DGpu, &vulkan_only_dgpu, false);
    assert_eq!(info.kind, DeviceKind::DGpu);
    assert_eq!(info.backend, DeviceBackend::Vulkan);
    assert_eq!(idx, Some(1));
    assert_eq!(ngl, GPU_OFFLOAD_LAYERS);

    // dGPU falls back to CPU when no GPU exists.
    let cpu_only = vec![cpu_entry(0)];
    let (info, idx, ngl) =
        resolve_device_from_registry_for_os(DevicePreference::DGpu, &cpu_only, false);
    assert_eq!(info.kind, DeviceKind::Cpu);
    assert_eq!(info.backend, DeviceBackend::Cpu);
    assert_eq!(info.name, "CPU (dGPU unavailable, fallback)");
    assert_eq!(idx, Some(0));
    assert_eq!(ngl, 0);

    // iGPU selects Vulkan IGPU(2), else falls back to CPU.
    let (info, idx, ngl) =
        resolve_device_from_registry_for_os(DevicePreference::IGpu, &full, false);
    assert_eq!(info.kind, DeviceKind::IGpu);
    assert_eq!(info.backend, DeviceBackend::Vulkan);
    assert_eq!(idx, Some(1));
    assert_eq!(ngl, GPU_OFFLOAD_LAYERS);

    let (info, idx, ngl) =
        resolve_device_from_registry_for_os(DevicePreference::IGpu, &cpu_only, false);
    assert_eq!(info.kind, DeviceKind::Cpu);
    assert_eq!(info.backend, DeviceBackend::Cpu);
    assert_eq!(info.name, "CPU (iGPU/Vulkan unavailable, fallback)");
    assert_eq!(idx, Some(0));
    assert_eq!(ngl, 0);

    // NPU is unsupported under Option A and falls back directly to CPU.
    let (info, idx, ngl) =
        resolve_device_from_registry_for_os(DevicePreference::Npu, &full, false);
    assert_eq!(info.kind, DeviceKind::Cpu);
    assert_eq!(info.backend, DeviceBackend::Cpu);
    assert_eq!(info.name, "CPU (NPU unsupported, fallback)");
    assert_eq!(idx, Some(0));
    assert_eq!(ngl, 0);

    // Auto priority: Vulkan IGPU(2) -> CUDA GPU(1) -> Vulkan GPU(1) -> CPU(0).
    let (auto_full, idx, ngl) =
        resolve_device_from_registry_for_os(DevicePreference::Auto, &full, false);
    assert_eq!(auto_full.kind, DeviceKind::IGpu);
    assert_eq!(auto_full.backend, DeviceBackend::Vulkan);
    assert_eq!(idx, Some(1));
    assert_eq!(ngl, GPU_OFFLOAD_LAYERS);

    let cuda_and_vulkan_dgpu = vec![cpu_entry(0), vulkan_dgpu_entry(1), cuda_dgpu_entry(2)];
    let (auto_cuda, idx, ngl) =
        resolve_device_from_registry_for_os(DevicePreference::Auto, &cuda_and_vulkan_dgpu, false);
    assert_eq!(auto_cuda.kind, DeviceKind::DGpu);
    assert_eq!(auto_cuda.backend, DeviceBackend::Cuda);
    assert_eq!(idx, Some(2));
    assert_eq!(ngl, GPU_OFFLOAD_LAYERS);

    let (auto_vk_dgpu, idx, ngl) =
        resolve_device_from_registry_for_os(DevicePreference::Auto, &vulkan_only_dgpu, false);
    assert_eq!(auto_vk_dgpu.kind, DeviceKind::DGpu);
    assert_eq!(auto_vk_dgpu.backend, DeviceBackend::Vulkan);
    assert_eq!(idx, Some(1));
    assert_eq!(ngl, GPU_OFFLOAD_LAYERS);

    let (auto_cpu, idx, ngl) =
        resolve_device_from_registry_for_os(DevicePreference::Auto, &cpu_only, false);
    assert_eq!(auto_cpu.kind, DeviceKind::Cpu);
    assert_eq!(auto_cpu.backend, DeviceBackend::Cpu);
    assert_eq!(idx, Some(0));
    assert_eq!(ngl, 0);

    // enumerate_statuses_from_registry_for_os truthfully reports all 4 device slots.
    let statuses = enumerate_statuses_from_registry_for_os(&full, &auto_full, false);
    assert_eq!(statuses[0].kind, DeviceKind::Cpu);
    assert!(statuses[0].available);
    assert_eq!(statuses[1].kind, DeviceKind::IGpu);
    assert!(statuses[1].available);
    assert_eq!(statuses[1].backend, DeviceBackend::Vulkan);
    assert_eq!(statuses[2].kind, DeviceKind::Npu);
    assert!(!statuses[2].available);
    assert_eq!(statuses[2].note.as_deref(), Some("暂不支持 NPU 推理"));
    assert_eq!(statuses[3].kind, DeviceKind::DGpu);
    assert!(statuses[3].available);
    assert_eq!(statuses[3].backend, DeviceBackend::Cuda);

    let statuses_cpu = enumerate_statuses_from_registry_for_os(&cpu_only, &auto_cpu, false);
    assert!(statuses_cpu[0].available);
    assert!(!statuses_cpu[1].available);
    assert!(!statuses_cpu[2].available);
    assert_eq!(statuses_cpu[2].note.as_deref(), Some("暂不支持 NPU 推理"));
    assert!(!statuses_cpu[3].available);

    let statuses_vk_dgpu =
        enumerate_statuses_from_registry_for_os(&vulkan_only_dgpu, &auto_vk_dgpu, false);
    assert!(!statuses_vk_dgpu[1].available);
    assert!(statuses_vk_dgpu[3].available);
    assert_eq!(statuses_vk_dgpu[3].backend, DeviceBackend::Vulkan);
}

#[test]
fn macos_metal_device_matrix_and_fallback() {
    let mac_entries = vec![cpu_entry(0), metal_gpu_entry(1)];

    // Auto & IGpu select MTL0 as kind=IGpu, backend=Metal, n_gpu_layers=999
    for pref in [DevicePreference::Auto, DevicePreference::IGpu] {
        let (info, idx, ngl) = resolve_device_from_registry_for_os(pref, &mac_entries, true);
        assert_eq!(info.kind, DeviceKind::IGpu);
        assert_eq!(info.backend, DeviceBackend::Metal);
        assert!(info.available);
        assert!(info.name.contains("Apple M3"));
        assert_eq!(idx, Some(1));
        assert_eq!(ngl, GPU_OFFLOAD_LAYERS);
    }

    // DGpu & Npu on macOS fall back to active CPU (available=true) with explanatory note
    let (dgpu_fb, idx, ngl) =
        resolve_device_from_registry_for_os(DevicePreference::DGpu, &mac_entries, true);
    assert_eq!(dgpu_fb.kind, DeviceKind::Cpu);
    assert_eq!(dgpu_fb.backend, DeviceBackend::Cpu);
    assert!(dgpu_fb.available);
    assert_eq!(
        dgpu_fb.note.as_deref(),
        Some("Apple Silicon 使用统一内存 Metal GPU，请选择自动或核显")
    );
    assert_eq!(idx, Some(0));
    assert_eq!(ngl, 0);

    let (npu_fb, idx, ngl) =
        resolve_device_from_registry_for_os(DevicePreference::Npu, &mac_entries, true);
    assert_eq!(npu_fb.kind, DeviceKind::Cpu);
    assert_eq!(npu_fb.backend, DeviceBackend::Cpu);
    assert!(npu_fb.available);
    assert_eq!(npu_fb.note.as_deref(), Some("暂不支持 NPU/ANE 推理"));
    assert_eq!(idx, Some(0));
    assert_eq!(ngl, 0);

    // Cpu on macOS selects CPU(0)
    let (cpu_info, idx, ngl) =
        resolve_device_from_registry_for_os(DevicePreference::Cpu, &mac_entries, true);
    assert_eq!(cpu_info.kind, DeviceKind::Cpu);
    assert_eq!(cpu_info.backend, DeviceBackend::Cpu);
    assert!(cpu_info.available);
    assert_eq!(idx, Some(0));
    assert_eq!(ngl, 0);

    // GET /api/devices [cpu, igpu, npu, dgpu]: only cpu and igpu(metal) are available=true
    let statuses = enumerate_statuses_from_registry_for_os(&mac_entries, &dgpu_fb, true);
    assert!(statuses[0].available && statuses[0].kind == DeviceKind::Cpu);
    assert!(
        statuses[1].available
            && statuses[1].kind == DeviceKind::IGpu
            && statuses[1].backend == DeviceBackend::Metal
            && statuses[1].name.contains("Apple M3")
    );
    assert!(
        !statuses[2].available
            && statuses[2].kind == DeviceKind::Npu
            && statuses[2].note.as_deref() == Some("暂不支持 NPU/ANE 推理")
    );
    assert!(
        !statuses[3].available
            && statuses[3].kind == DeviceKind::DGpu
            && statuses[3].note.as_deref()
                == Some("Apple Silicon 使用统一内存 Metal GPU，请选择自动或核显")
    );

    // CPU-only fallback on macOS when MTL* is absent
    let cpu_only = vec![cpu_entry(0)];
    let (auto_fb, idx, ngl) =
        resolve_device_from_registry_for_os(DevicePreference::Auto, &cpu_only, true);
    assert_eq!(auto_fb.kind, DeviceKind::Cpu);
    assert_eq!(idx, Some(0));
    assert_eq!(ngl, 0);

    let (igpu_fb, idx, ngl) =
        resolve_device_from_registry_for_os(DevicePreference::IGpu, &cpu_only, true);
    assert_eq!(igpu_fb.kind, DeviceKind::Cpu);
    assert_eq!(idx, Some(0));
    assert_eq!(ngl, 0);

    let statuses_no_mtl = enumerate_statuses_from_registry_for_os(&cpu_only, &igpu_fb, true);
    assert!(statuses_no_mtl[0].available);
    assert!(!statuses_no_mtl[1].available);
    assert_eq!(statuses_no_mtl[1].backend, DeviceBackend::Metal);
    assert!(!statuses_no_mtl[2].available);
    assert!(!statuses_no_mtl[3].available);
}

#[test]
fn eval_next_chunked_cancel_rolls_back_kv_atomically() {
    let base_pos = 5;
    let tokens = [10, 11, 12, 13, 14];

    // 1. Cancel triggered before chunk 2.
    let watermark = Arc::new(AtomicU64::new(0));
    let disconnected = Arc::new(AtomicBool::new(false));
    let cancel = CancelToken::new(Arc::clone(&watermark), 1, disconnected);

    let mut n_past = base_pos;
    let mut chunk_count = 0usize;
    let mut rollback_pos = None;
    let wm_hook = Arc::clone(&watermark);

    let res = eval_next_chunked(
        &tokens,
        &mut n_past,
        64,
        2,
        Some(&cancel),
        |_chunk_base, _chunk, _is_last| {
            chunk_count += 1;
            if chunk_count == 1 {
                wm_hook.store(1, Ordering::Release);
            }
            Ok(())
        },
        |p| {
            rollback_pos = Some(p);
        },
        || Some(vec![0.0, 1.0, 2.0]),
    );
    assert!(res.is_none());
    assert_eq!(chunk_count, 1);
    assert_eq!(rollback_pos, Some(base_pos));
    assert_eq!(n_past, base_pos);

    // 2. `llama_process != 0` error on chunk 2.
    let mut n_past = base_pos;
    let mut chunk_count = 0usize;
    let mut rollback_pos = None;

    let res = eval_next_chunked(
        &tokens,
        &mut n_past,
        64,
        2,
        None,
        |_chunk_base, _chunk, _is_last| {
            chunk_count += 1;
            if chunk_count == 2 {
                Err(-1)
            } else {
                Ok(())
            }
        },
        |p| {
            rollback_pos = Some(p);
        },
        || Some(vec![0.0, 1.0, 2.0]),
    );
    assert!(res.is_none());
    assert_eq!(chunk_count, 2);
    assert_eq!(rollback_pos, Some(base_pos));
    assert_eq!(n_past, base_pos);

    // 3. Happy path multi-chunk decode advances n_past and returns softmax probs.
    let mut n_past = base_pos;
    let mut rollback_called = false;
    let mut saw_last = false;

    let probs = eval_next_chunked(
        &tokens,
        &mut n_past,
        64,
        2,
        None,
        |_chunk_base, _chunk, is_last| {
            if is_last {
                saw_last = true;
            }
            Ok(())
        },
        |_p| {
            rollback_called = true;
        },
        || Some(vec![0.0, 1.0, 2.0]),
    )
    .expect("expected probabilities");

    assert!(!rollback_called);
    assert!(saw_last);
    assert_eq!(n_past, base_pos + tokens.len() as i32);
    assert_eq!(probs.len(), 3);
    let sum: f32 = probs.iter().sum();
    assert!((sum - 1.0).abs() < 1e-5, "sum={sum}");
    assert!(probs[2] > probs[1] && probs[1] > probs[0]);
}
