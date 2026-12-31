//! Two-phase device manager for Option A (`CPU + Vulkan + CUDA`).
//!
//! Phase 1 ([`prepare_device_env`]) runs before `llama_backend_init()` and only
//! records the preference — zero FFI device queries and zero static device caches
//! (fixes the `GGML_BACKEND_DL=ON` CUDA empty-cache bug from the C++ backend).
//!
//! Phase 2 ([`resolve_and_pin_device`] and [`enumerate_device_statuses`]) runs
//! after [`LlamaBackendGuard::init`] and enumerates live registered devices.

use std::sync::atomic::{AtomicU8, Ordering};

use llm_ime_be_core::{DeviceBackend, DeviceInfo, DeviceKind};
use llm_ime_proto::DevicePreference;

pub const GGML_DEV_TYPE_CPU: u32 = 0;
pub const GGML_DEV_TYPE_GPU: u32 = 1;
pub const GGML_DEV_TYPE_IGPU: u32 = 2;

pub const GPU_OFFLOAD_LAYERS: i32 = 999;

const PREF_UNSET: u8 = 0;
const PREF_AUTO: u8 = 1;
const PREF_CPU: u8 = 2;
const PREF_IGPU: u8 = 3;
const PREF_NPU: u8 = 4;
const PREF_DGPU: u8 = 5;

static PREPARED_PREF: AtomicU8 = AtomicU8::new(PREF_UNSET);

fn encode_pref(pref: DevicePreference) -> u8 {
    match pref {
        DevicePreference::Auto => PREF_AUTO,
        DevicePreference::Cpu => PREF_CPU,
        DevicePreference::IGpu => PREF_IGPU,
        DevicePreference::Npu => PREF_NPU,
        DevicePreference::DGpu => PREF_DGPU,
    }
}

fn decode_pref(raw: u8) -> Option<DevicePreference> {
    match raw {
        PREF_AUTO => Some(DevicePreference::Auto),
        PREF_CPU => Some(DevicePreference::Cpu),
        PREF_IGPU => Some(DevicePreference::IGpu),
        PREF_NPU => Some(DevicePreference::Npu),
        PREF_DGPU => Some(DevicePreference::DGpu),
        _ => None,
    }
}

/// Phase 1: record the requested device preference before `llama_backend_init()`.
///
/// Performs zero FFI device queries and populates no static device cache.
pub fn prepare_device_env(pref: DevicePreference) {
    PREPARED_PREF.store(encode_pref(pref), Ordering::Release);
}

/// Returns the last preference passed to [`prepare_device_env`], if any.
pub fn last_prepared_preference() -> Option<DevicePreference> {
    decode_pref(PREPARED_PREF.load(Ordering::Acquire))
}

/// RAII guard for `llama_backend_init()` / `llama_backend_free()`.
pub struct LlamaBackendGuard {
    _private: (),
}

impl LlamaBackendGuard {
    pub fn init() -> Self {
        #[cfg(feature = "link-llama")]
        unsafe {
            crate::ffi::llama_backend_init();
        }
        Self { _private: () }
    }
}

impl Drop for LlamaBackendGuard {
    fn drop(&mut self) {
        #[cfg(feature = "link-llama")]
        unsafe {
            crate::ffi::llama_backend_free();
        }
    }
}

/// Snapshot of a single registered ggml backend device.
///
/// `dev_type` matches `enum ggml_backend_dev_type`:
/// `CPU = 0`, `GPU = 1`, `IGPU = 2`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackendDeviceEntry {
    pub index: usize,
    pub name: String,
    pub description: String,
    pub dev_type: u32,
}

/// Result of Phase 2 device resolution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedDevice {
    pub info: DeviceInfo,
    pub device_index: Option<usize>,
    pub n_gpu_layers: i32,
}

fn is_metal_gpu(e: &BackendDeviceEntry) -> bool {
    e.dev_type == GGML_DEV_TYPE_GPU && e.name.starts_with("MTL")
}

fn is_vulkan_igpu(e: &BackendDeviceEntry) -> bool {
    e.dev_type == GGML_DEV_TYPE_IGPU && e.name.starts_with("Vulkan")
}

fn is_cuda_dgpu(e: &BackendDeviceEntry) -> bool {
    e.dev_type == GGML_DEV_TYPE_GPU && e.name.starts_with("CUDA")
}

fn is_vulkan_dgpu(e: &BackendDeviceEntry) -> bool {
    e.dev_type == GGML_DEV_TYPE_GPU && e.name.starts_with("Vulkan")
}

fn is_cpu(e: &BackendDeviceEntry) -> bool {
    e.dev_type == GGML_DEV_TYPE_CPU
}

fn format_gpu_name(prefix: &str, entry: &BackendDeviceEntry) -> String {
    if entry.description.is_empty() {
        format!("{prefix} ({})", entry.name)
    } else {
        format!("{prefix}: {}", entry.description)
    }
}

fn cpu_device_info(name: &str, note: Option<&str>) -> DeviceInfo {
    DeviceInfo {
        kind: DeviceKind::Cpu,
        backend: DeviceBackend::Cpu,
        name: name.to_string(),
        openvino_device: None,
        note: note.map(str::to_string),
        available: true,
    }
}

const MACOS_DGPU_NOTE: &str = "Apple Silicon 使用统一内存 Metal GPU，请选择自动或核显";
const MACOS_NPU_NOTE: &str = "暂不支持 NPU/ANE 推理";

/// Pure device selector runnable on any host OS without prebuilt `llama.cpp` libraries.
///
/// When `is_macos` is `true`:
/// - `Auto` / `IGpu`: `MTL*` GPU (`kind: IGpu`, `backend: Metal`, `n_gpu_layers: 999`) -> `Cpu(0)`
/// - `DGpu`: `Cpu(0)` with [`MACOS_DGPU_NOTE`]
/// - `Npu`:  `Cpu(0)` with [`MACOS_NPU_NOTE`]
/// - `Cpu`:  `Cpu(0)`
///
/// When `is_macos` is `false` (Windows/Linux Option A):
/// - `Auto`: `Vulkan IGPU(2)` -> `CUDA GPU(1)` -> `Vulkan GPU(1)` -> `Cpu(0)`
/// - `IGpu`: `Vulkan IGPU(2)` -> `Cpu(0)` (`"CPU (iGPU/Vulkan unavailable, fallback)"`)
/// - `DGpu`: `CUDA GPU(1)` -> `Vulkan GPU(1)` -> `Cpu(0)` (`"CPU (dGPU unavailable, fallback)"`)
/// - `Npu`:  `Cpu(0)` (`"CPU (NPU unsupported, fallback)"`)
/// - `Cpu`:  `Cpu(0)` (`"CPU (ggml runtime ISA dispatch)"`)
pub fn resolve_device_from_registry_for_os(
    pref: DevicePreference,
    entries: &[BackendDeviceEntry],
    is_macos: bool,
) -> (DeviceInfo, Option<usize>, i32) {
    let cpu_idx = entries.iter().find(|e| is_cpu(e)).map(|e| e.index);

    if is_macos {
        let metal_gpu = entries.iter().find(|e| is_metal_gpu(e));
        let pick_metal_gpu = |e: &BackendDeviceEntry| {
            (
                DeviceInfo {
                    kind: DeviceKind::IGpu,
                    backend: DeviceBackend::Metal,
                    name: format_gpu_name("Apple Silicon GPU (Metal)", e),
                    openvino_device: None,
                    note: None,
                    available: true,
                },
                Some(e.index),
                GPU_OFFLOAD_LAYERS,
            )
        };

        return match pref {
            DevicePreference::Auto => {
                if let Some(e) = metal_gpu {
                    pick_metal_gpu(e)
                } else {
                    (
                        cpu_device_info("CPU (ggml runtime ISA dispatch)", None),
                        cpu_idx,
                        0,
                    )
                }
            }
            DevicePreference::IGpu => {
                if let Some(e) = metal_gpu {
                    pick_metal_gpu(e)
                } else {
                    (
                        cpu_device_info("CPU (Metal unavailable, fallback)", None),
                        cpu_idx,
                        0,
                    )
                }
            }
            DevicePreference::DGpu => (
                cpu_device_info(
                    "CPU (dGPU unsupported on macOS, fallback)",
                    Some(MACOS_DGPU_NOTE),
                ),
                cpu_idx,
                0,
            ),
            DevicePreference::Npu => (
                cpu_device_info("CPU (NPU unsupported, fallback)", Some(MACOS_NPU_NOTE)),
                cpu_idx,
                0,
            ),
            DevicePreference::Cpu => (
                cpu_device_info("CPU (ggml runtime ISA dispatch)", None),
                cpu_idx,
                0,
            ),
        };
    }

    let vulkan_igpu = entries.iter().find(|e| is_vulkan_igpu(e));
    let cuda_dgpu = entries.iter().find(|e| is_cuda_dgpu(e));
    let vulkan_dgpu = entries.iter().find(|e| is_vulkan_dgpu(e));

    let pick_vulkan_igpu = |e: &BackendDeviceEntry| {
        (
            DeviceInfo {
                kind: DeviceKind::IGpu,
                backend: DeviceBackend::Vulkan,
                name: format_gpu_name("iGPU (Vulkan)", e),
                openvino_device: None,
                note: None,
                available: true,
            },
            Some(e.index),
            GPU_OFFLOAD_LAYERS,
        )
    };

    let pick_cuda_dgpu = |e: &BackendDeviceEntry| {
        (
            DeviceInfo {
                kind: DeviceKind::DGpu,
                backend: DeviceBackend::Cuda,
                name: format_gpu_name("NVIDIA dGPU (CUDA)", e),
                openvino_device: None,
                note: None,
                available: true,
            },
            Some(e.index),
            GPU_OFFLOAD_LAYERS,
        )
    };

    let pick_vulkan_dgpu = |e: &BackendDeviceEntry| {
        (
            DeviceInfo {
                kind: DeviceKind::DGpu,
                backend: DeviceBackend::Vulkan,
                name: format_gpu_name("dGPU (Vulkan)", e),
                openvino_device: None,
                note: None,
                available: true,
            },
            Some(e.index),
            GPU_OFFLOAD_LAYERS,
        )
    };

    match pref {
        DevicePreference::Auto => {
            if let Some(e) = vulkan_igpu {
                pick_vulkan_igpu(e)
            } else if let Some(e) = cuda_dgpu {
                pick_cuda_dgpu(e)
            } else if let Some(e) = vulkan_dgpu {
                pick_vulkan_dgpu(e)
            } else {
                (
                    cpu_device_info("CPU (ggml runtime ISA dispatch)", None),
                    cpu_idx,
                    0,
                )
            }
        }
        DevicePreference::IGpu => {
            if let Some(e) = vulkan_igpu {
                pick_vulkan_igpu(e)
            } else {
                (
                    cpu_device_info("CPU (iGPU/Vulkan unavailable, fallback)", None),
                    cpu_idx,
                    0,
                )
            }
        }
        DevicePreference::DGpu => {
            if let Some(e) = cuda_dgpu {
                pick_cuda_dgpu(e)
            } else if let Some(e) = vulkan_dgpu {
                pick_vulkan_dgpu(e)
            } else {
                (
                    cpu_device_info("CPU (dGPU unavailable, fallback)", None),
                    cpu_idx,
                    0,
                )
            }
        }
        DevicePreference::Npu => (
            cpu_device_info(
                "CPU (NPU unsupported, fallback)",
                Some("暂不支持 NPU 推理"),
            ),
            cpu_idx,
            0,
        ),
        DevicePreference::Cpu => (
            cpu_device_info("CPU (ggml runtime ISA dispatch)", None),
            cpu_idx,
            0,
        ),
    }
}

/// Pure device selector delegating to [`resolve_device_from_registry_for_os`]
/// with `cfg!(target_os = "macos")`.
pub fn resolve_device_from_registry(
    pref: DevicePreference,
    entries: &[BackendDeviceEntry],
) -> (DeviceInfo, Option<usize>, i32) {
    resolve_device_from_registry_for_os(pref, entries, cfg!(target_os = "macos"))
}

/// Pure device-status enumerator returning `[cpu, igpu, npu, dgpu]` for the
/// specified OS policy.
pub fn enumerate_statuses_from_registry_for_os(
    entries: &[BackendDeviceEntry],
    _active: &DeviceInfo,
    is_macos: bool,
) -> [DeviceInfo; 4] {
    let cpu = cpu_device_info("CPU (ggml runtime ISA dispatch)", None);

    if is_macos {
        let metal_gpu = entries.iter().find(|e| is_metal_gpu(e));
        let igpu = match metal_gpu {
            Some(e) => DeviceInfo {
                kind: DeviceKind::IGpu,
                backend: DeviceBackend::Metal,
                name: format_gpu_name("Apple Silicon GPU (Metal)", e),
                openvino_device: None,
                note: None,
                available: true,
            },
            None => DeviceInfo {
                kind: DeviceKind::IGpu,
                backend: DeviceBackend::Metal,
                name: "Apple Silicon GPU (Metal unavailable)".to_string(),
                openvino_device: None,
                note: None,
                available: false,
            },
        };

        let npu = DeviceInfo {
            kind: DeviceKind::Npu,
            backend: DeviceBackend::Cpu,
            name: "NPU (unsupported)".to_string(),
            openvino_device: None,
            note: Some(MACOS_NPU_NOTE.to_string()),
            available: false,
        };

        let dgpu = DeviceInfo {
            kind: DeviceKind::DGpu,
            backend: DeviceBackend::Cpu,
            name: "dGPU (unified memory)".to_string(),
            openvino_device: None,
            note: Some(MACOS_DGPU_NOTE.to_string()),
            available: false,
        };

        return [cpu, igpu, npu, dgpu];
    }

    let vulkan_igpu = entries.iter().find(|e| is_vulkan_igpu(e));
    let cuda_dgpu = entries.iter().find(|e| is_cuda_dgpu(e));
    let vulkan_dgpu = entries.iter().find(|e| is_vulkan_dgpu(e));

    let igpu = match vulkan_igpu {
        Some(e) => DeviceInfo {
            kind: DeviceKind::IGpu,
            backend: DeviceBackend::Vulkan,
            name: format_gpu_name("iGPU (Vulkan)", e),
            openvino_device: None,
            note: None,
            available: true,
        },
        None => DeviceInfo {
            kind: DeviceKind::IGpu,
            backend: DeviceBackend::Vulkan,
            name: "iGPU (Vulkan unavailable)".to_string(),
            openvino_device: None,
            note: None,
            available: false,
        },
    };

    let npu = DeviceInfo {
        kind: DeviceKind::Npu,
        backend: DeviceBackend::Cpu,
        name: "NPU (unsupported)".to_string(),
        openvino_device: None,
        note: Some("暂不支持 NPU 推理".to_string()),
        available: false,
    };

    let dgpu = match (cuda_dgpu, vulkan_dgpu) {
        (Some(e), _) => DeviceInfo {
            kind: DeviceKind::DGpu,
            backend: DeviceBackend::Cuda,
            name: format_gpu_name("NVIDIA dGPU (CUDA)", e),
            openvino_device: None,
            note: None,
            available: true,
        },
        (None, Some(e)) => DeviceInfo {
            kind: DeviceKind::DGpu,
            backend: DeviceBackend::Vulkan,
            name: format_gpu_name("dGPU (Vulkan)", e),
            openvino_device: None,
            note: None,
            available: true,
        },
        (None, None) => DeviceInfo {
            kind: DeviceKind::DGpu,
            backend: DeviceBackend::Cuda,
            name: "dGPU (unavailable)".to_string(),
            openvino_device: None,
            note: None,
            available: false,
        },
    };

    [cpu, igpu, npu, dgpu]
}

/// Pure device-status enumerator returning `[cpu, igpu, npu, dgpu]`, delegating
/// to [`enumerate_statuses_from_registry_for_os`] with `cfg!(target_os = "macos")`.
pub fn enumerate_statuses_from_registry(
    entries: &[BackendDeviceEntry],
    active: &DeviceInfo,
) -> [DeviceInfo; 4] {
    enumerate_statuses_from_registry_for_os(entries, active, cfg!(target_os = "macos"))
}

#[cfg(feature = "link-llama")]
fn read_live_registry() -> Vec<BackendDeviceEntry> {
    use std::ffi::CStr;

    let count = unsafe { crate::ffi::ggml_backend_dev_count() };
    let mut entries = Vec::with_capacity(count);
    for index in 0..count {
        let dev = unsafe { crate::ffi::ggml_backend_dev_get(index) };
        if dev.is_null() {
            continue;
        }
        let name_ptr = unsafe { crate::ffi::ggml_backend_dev_name(dev) };
        let desc_ptr = unsafe { crate::ffi::ggml_backend_dev_description(dev) };
        let name = if name_ptr.is_null() {
            String::new()
        } else {
            unsafe { CStr::from_ptr(name_ptr) }
                .to_string_lossy()
                .into_owned()
        };
        let description = if desc_ptr.is_null() {
            String::new()
        } else {
            unsafe { CStr::from_ptr(desc_ptr) }
                .to_string_lossy()
                .into_owned()
        };
        let dev_type = unsafe { crate::ffi::ggml_backend_dev_type(dev) };
        entries.push(BackendDeviceEntry {
            index,
            name,
            description,
            dev_type,
        });
    }
    entries
}

#[cfg(not(feature = "link-llama"))]
fn read_live_registry() -> Vec<BackendDeviceEntry> {
    Vec::new()
}

/// Phase 2: resolve and pin a compute device after [`LlamaBackendGuard::init`].
pub fn resolve_and_pin_device(
    _guard: &LlamaBackendGuard,
    pref: DevicePreference,
) -> ResolvedDevice {
    let entries = read_live_registry();
    let (info, device_index, n_gpu_layers) = resolve_device_from_registry(pref, &entries);
    ResolvedDevice {
        info,
        device_index,
        n_gpu_layers,
    }
}

/// Phase 2: enumerate truthful availability for `[cpu, igpu, npu, dgpu]`.
pub fn enumerate_device_statuses(
    _guard: &LlamaBackendGuard,
    active: &DeviceInfo,
) -> [DeviceInfo; 4] {
    let entries = read_live_registry();
    enumerate_statuses_from_registry(&entries, active)
}
