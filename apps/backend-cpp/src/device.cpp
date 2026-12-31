#include "device.h"

#include <algorithm>
#include <cctype>
#include <cstdlib>
#include <cstring>
#include <vector>

#include "ggml-backend.h"

namespace llm_ime {
namespace {

std::string Lower(std::string s) {
  std::transform(s.begin(), s.end(), s.begin(),
                 [](unsigned char c) { return static_cast<char>(std::tolower(c)); });
  return s;
}

std::string Env(const char* name) {
  const char* v = std::getenv(name);
  return v ? std::string(v) : std::string();
}

void SetEnv(const char* name, const std::string& value) {
  _putenv_s(name, value.c_str());
}

bool HasPrefix(const std::string& s, const char* prefix) {
  return s.rfind(prefix, 0) == 0;
}

}  // namespace

const char* DeviceKindName(DeviceKind kind) {
  switch (kind) {
    case DeviceKind::Cpu: return "cpu";
    case DeviceKind::IGpu: return "igpu";
    case DeviceKind::Npu: return "npu";
    case DeviceKind::DGpu: return "dgpu";
  }
  return "cpu";
}

DeviceKind ResolveDevicePreference() {
  std::string raw = Lower(Env("LLM_IME_DEVICE"));
  if (raw.empty()) raw = Lower(Env("LLM_IME_BACKEND"));
  if (raw.empty()) raw = "auto";
  if (raw == "gpu" || raw == "vulkan") return DeviceKind::IGpu;
  if (raw == "cuda") return DeviceKind::DGpu;
  if (raw == "cpu") return DeviceKind::Cpu;
  if (raw == "npu") return DeviceKind::Npu;
  if (raw == "igpu") return DeviceKind::IGpu;
  if (raw == "dgpu") return DeviceKind::DGpu;
  return DeviceKind::IGpu;  // auto: iGPU is the most energy-efficient on Lunar Lake
}

namespace {
ggml_backend_dev_t* OpenVinoDeviceList(const std::string& plugin);
void DumpDevicesOnce();
}  // namespace

bool OpenVinoKindAvailable(DeviceKind kind) {
#ifdef LLM_IME_ENABLE_OPENVINO
  const char* needle = kind == DeviceKind::Npu ? "NPU" : "GPU";
  const size_t n = ggml_backend_dev_count();
  for (size_t i = 0; i < n; ++i) {
    ggml_backend_dev_t dev = ggml_backend_dev_get(i);
    const char* name = ggml_backend_dev_name(dev);
    if (name == nullptr || !HasPrefix(name, "OPENVINO")) continue;
    const char* desc = ggml_backend_dev_description(dev);
    if (desc != nullptr && std::string(desc).find(needle) != std::string::npos) return true;
  }
#else
  (void)kind;
#endif
  return false;
}

DeviceInfo SelectDevice(DeviceKind preference) {
  DeviceInfo d;
  d.kind = preference;
  switch (preference) {
    case DeviceKind::Cpu:
      d.backend = DeviceBackend::Cpu;
      d.name = "CPU (ggml runtime ISA dispatch)";
      break;
    case DeviceKind::Npu: {
      d.backend = DeviceBackend::OpenVino;
      std::string cur = Env("GGML_OPENVINO_DEVICE");
      d.openvino_device = HasPrefix(cur, "NPU") ? cur : "NPU";
      SetEnv("GGML_OPENVINO_DEVICE", d.openvino_device);
      d.name = "Intel AI Boost (NPU)";
      break;
    }
    case DeviceKind::IGpu: {
      d.backend = DeviceBackend::OpenVino;
      std::string cur = Env("GGML_OPENVINO_DEVICE");
      d.openvino_device = HasPrefix(cur, "GPU") ? cur : "GPU.0";
      SetEnv("GGML_OPENVINO_DEVICE", d.openvino_device);
      d.name = "Intel Arc Graphics (iGPU)";
      break;
    }
    case DeviceKind::DGpu:
      if (cuda_backend::IsAvailable()) {
        d.backend = DeviceBackend::Cuda;
        d.name = cuda_backend::DeviceName();
      } else {
        // No CUDA device/build: fall back to CPU rather than failing the session.
        d.kind = DeviceKind::Cpu;
        d.backend = DeviceBackend::Cpu;
        d.name = "CPU (dGPU/CUDA unavailable, fallback)";
      }
      break;
  }
  return d;
}

namespace {

// Cached, null-terminated device list for the ggml-openvino backend that matches the
// selected plugin (its description names GGML_OPENVINO_DEVICE, e.g. "GPU.0"). Returns
// nullptr when OpenVINO is not linked in or exposes no device.
ggml_backend_dev_t* OpenVinoDeviceList(const std::string& plugin) {
#ifdef LLM_IME_ENABLE_OPENVINO
  static std::string cached_plugin;
  static std::vector<ggml_backend_dev_t> devices;
  if (!cached_plugin.empty() && cached_plugin == plugin) {
    return devices.empty() ? nullptr : devices.data();
  }
  cached_plugin = plugin;
  devices.clear();
  bool saw_openvino = false;
  const size_t n = ggml_backend_dev_count();
  for (size_t i = 0; i < n; ++i) {
    ggml_backend_dev_t dev = ggml_backend_dev_get(i);
    const char* name = ggml_backend_dev_name(dev);
    if (name == nullptr || !HasPrefix(name, "OPENVINO")) continue;
    saw_openvino = true;
    const char* desc = ggml_backend_dev_description(dev);
    if (desc != nullptr && !plugin.empty() && std::string(desc).find(plugin) != std::string::npos) {
      devices.clear();
      devices.push_back(dev);
      devices.push_back(nullptr);
      return devices.data();
    }
    devices.push_back(dev);
    devices.push_back(nullptr);
  }
  if (!saw_openvino || devices.size() <= 1) {
    devices.clear();
    return nullptr;
  }
  return devices.data();
#else
  (void)plugin;
  return nullptr;
#endif
}

// LLM_IME_DUMP_DEVICES=1 prints the ggml device list (name/type/description) at startup;
// used to debug which backends a build actually exposes.
void DumpDevicesOnce() {
  if (Env("LLM_IME_DUMP_DEVICES") != "1") return;
  static bool dumped = false;
  if (dumped) return;
  dumped = true;
  const size_t n = ggml_backend_dev_count();
  std::fprintf(stderr, "[devices] %zu ggml device(s)%c", n, 10);
  for (size_t i = 0; i < n; ++i) {
    ggml_backend_dev_t dev = ggml_backend_dev_get(i);
    const char* name = ggml_backend_dev_name(dev);
    const char* desc = ggml_backend_dev_description(dev);
    std::fprintf(stderr, "[devices] %s type=%d desc=%s%c", name ? name : "?",
                 static_cast<int>(ggml_backend_dev_type(dev)), desc ? desc : "", 10);
  }
}

}  // namespace

void ConfigureModelParams(llama_model_params& params, const DeviceInfo& device) {
  // llama_backend_init() (which loads the dynamic backends under BACKEND_DL) has
  // already run here, so the dump sees the real device list. Dumping from
  // SelectDevice() would cache an empty list before the backends load.
  DumpDevicesOnce();
  switch (device.backend) {
    case DeviceBackend::Cpu: {
      params.n_gpu_layers = 0;
      // When OpenVINO is linked it registers a CPU plugin as a GPU-type device,
      // which llama.cpp would otherwise pick even at n_gpu_layers=0.
      // Restrict offloading to the native ggml-cpu device so "cpu" means ggml-cpu.
      static std::vector<ggml_backend_dev_t> cpu_devices;
      if (cpu_devices.empty()) {
        const size_t n = ggml_backend_dev_count();
        for (size_t i = 0; i < n; ++i) {
          ggml_backend_dev_t dev = ggml_backend_dev_get(i);
          if (ggml_backend_dev_type(dev) == GGML_BACKEND_DEVICE_TYPE_CPU) {
            cpu_devices.push_back(dev);
          }
        }
        cpu_devices.push_back(nullptr);
      }
      if (cpu_devices.size() > 1) params.devices = cpu_devices.data();
      break;
    }
    case DeviceBackend::OpenVino: {
      // OpenVINO offload requires all layers handed to the backend device. When the binary
      // also links ggml-cuda (four-device build) llama.cpp would otherwise prefer CUDA, so
      // pin the OpenVINO device that matches the requested plugin (GPU.0 / NPU / ...).
      params.n_gpu_layers = 999;
      if (auto* devices = OpenVinoDeviceList(device.openvino_device)) {
        params.devices = devices;
      }
      break;
    }
    case DeviceBackend::Cuda:
      cuda_backend::Configure(params);
      break;
  }
}

namespace cuda_backend {

#ifdef LLM_IME_ENABLE_CUDA

// ggml-cuda registers one GPU-type device per NVIDIA GPU whose name starts with "CUDA"
// (CUDA0, CUDA1, ...). Enumerating through the public ggml API keeps this file free of
// CUDA headers/toolkit imports, so it compiles with both the CUDA and the CPU toolchain.
namespace {

std::vector<ggml_backend_dev_t> CudaDevices() {
  std::vector<ggml_backend_dev_t> devices;
  const size_t n = ggml_backend_dev_count();
  for (size_t i = 0; i < n; ++i) {
    ggml_backend_dev_t dev = ggml_backend_dev_get(i);
    if (ggml_backend_dev_type(dev) != GGML_BACKEND_DEVICE_TYPE_GPU) continue;
    const char* name = ggml_backend_dev_name(dev);
    if (name != nullptr && HasPrefix(name, "CUDA")) devices.push_back(dev);
  }
  return devices;
}

// Cache: llama_backend_init/load may query multiple times, and the device list must stay
// alive for params.devices (llama.cpp keeps the pointer).
std::vector<ggml_backend_dev_t>& CudaDeviceList() {
  static std::vector<ggml_backend_dev_t> devices = CudaDevices();
  return devices;
}

}  // namespace

// The CUDA device is only reported available when ggml-cuda is actually loaded and sees at
// least one NVIDIA GPU; otherwise dgpu falls back to CPU with an explicit device name.
bool IsAvailable() {
  return !CudaDeviceList().empty();
}

std::string DeviceName() {
  const auto& devices = CudaDeviceList();
  if (devices.empty()) return "NVIDIA dGPU (CUDA unavailable)";
  std::string name = "NVIDIA dGPU (CUDA)";
  const char* desc = ggml_backend_dev_description(devices.front());
  if (desc != nullptr && desc[0] != (char)0) name += std::string(": ") + desc;
  return name;
}

void Configure(llama_model_params& params) {
  // Offload every layer; without an explicit device list llama.cpp still picks the CUDA
  // device first for GPU offload, but pin it so a second OpenVINO-linked build cannot
  // route layers to the OpenVINO plugin.
  params.n_gpu_layers = 999;
  auto& devices = CudaDeviceList();
  if (!devices.empty()) {
    static std::vector<ggml_backend_dev_t> with_sentinel;
    if (with_sentinel.empty() || with_sentinel[0] != devices.front()) {
      with_sentinel = devices;
      with_sentinel.push_back(nullptr);
    }
    params.devices = with_sentinel.data();
  }
}

#else

bool IsAvailable() { return false; }
std::string DeviceName() { return {}; }
void Configure(llama_model_params& params) { params.n_gpu_layers = 0; }

#endif

}  // namespace cuda_backend

}  // namespace llm_ime
