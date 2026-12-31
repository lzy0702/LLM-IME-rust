#pragma once

#include <string>

#include "llama.h"

namespace llm_ime {

enum class DeviceKind { Cpu, IGpu, Npu, DGpu };
enum class DeviceBackend { Cpu, OpenVino, Cuda };

struct DeviceInfo {
  DeviceKind kind = DeviceKind::Cpu;
  DeviceBackend backend = DeviceBackend::Cpu;
  std::string name;
  // OpenVINO device selector (e.g. "GPU.0", "NPU"); only used by the OpenVINO backend.
  std::string openvino_device;
  bool available = true;
};

const char* DeviceKindName(DeviceKind kind);

// Resolve LLM_IME_DEVICE (preferred) or legacy LLM_IME_BACKEND. "auto" picks the
// most energy-efficient available device (iGPU on Lunar Lake, else CPU).
DeviceKind ResolveDevicePreference();

// Probe availability and build a DeviceInfo for an explicit kind. For OpenVINO
// devices this sets GGML_OPENVINO_DEVICE in the process environment; it must run
// before llama_backend_init / model load so the backend picks the right device.
DeviceInfo SelectDevice(DeviceKind preference);

// M26 device truthfulness: true when the loaded ggml backends expose an OpenVINO
// device of this kind (GPU plugin for IGpu, NPU plugin for Npu — the plugin
// description names it, e.g. "GPU.0" / "NPU"). False when OpenVINO is not linked
// in, the runtime is absent, or the plugin was dropped from the package (0.9.0
// ships no NPU runtime). Does not change selection or model params.
bool OpenVinoKindAvailable(DeviceKind kind);

// Apply device-specific model parameters (layer offload). CPU keeps everything on
// the ggml-cpu backend (n_gpu_layers = 0); OpenVINO/CUDA offload all layers.
void ConfigureModelParams(llama_model_params& params, const DeviceInfo& device);

// dGPU/CUDA backend interface. The CUDA adaptation is completed on a CUDA-equipped
// machine; without LLM_IME_ENABLE_CUDA this is a stub that reports unavailable.
namespace cuda_backend {
bool IsAvailable();
std::string DeviceName();
void Configure(llama_model_params& params);
}  // namespace cuda_backend

}  // namespace llm_ime
