#include <algorithm>
#include <cstdio>
#include <cstdlib>
#include <string>
#include <vector>

#include "device.h"
#include "engine.h"

using namespace llm_ime;

int main(int argc, char** argv) {
  if (argc < 2) {
    std::fprintf(stderr, "usage: ime_probe <model.gguf> [cpu|igpu|npu|dgpu] [ctx]\n");
    return 2;
  }
  const std::string model_path = argv[1];
  DeviceKind kind = DeviceKind::IGpu;
  if (argc >= 3) {
    std::string d = argv[2];
    if (d == "cpu") kind = DeviceKind::Cpu;
    else if (d == "npu") kind = DeviceKind::Npu;
    else if (d == "dgpu") kind = DeviceKind::DGpu;
    else kind = DeviceKind::IGpu;
  }
  EngineOptions opt;
  opt.model_path = model_path;
  opt.context_size = argc >= 4 ? static_cast<std::uint32_t>(std::atoi(argv[3])) : 4096;

  // Select the device first: this sets GGML_OPENVINO_DEVICE, which the OpenVINO
  // backend reads and caches during llama_backend_init().
  opt.device = SelectDevice(kind);
  llama_backend_init();
  std::printf("device: %s [%s%s]\n", DeviceKindName(opt.device.kind),
              opt.device.name.c_str(),
              opt.device.openvino_device.empty() ? "" : (" " + opt.device.openvino_device).c_str());

  Engine engine;
  if (!engine.load(opt)) {
    std::fprintf(stderr, "probe: engine load failed\n");
    llama_backend_free();
    return 1;
  }
  std::printf("loaded: n_vocab=%d n_ctx=%u\n", engine.n_vocab(), engine.n_ctx());

  auto tokens = engine.tokenize("你好", true, false);
  std::printf("tokenize '你好' -> %zu tokens:", tokens.size());
  for (auto t : tokens) std::printf(" %d", t);
  std::printf("\n");

  auto probs = engine.eval_next(tokens);
  if (probs.empty()) {
    std::fprintf(stderr, "probe: eval_next returned no probs\n");
    engine.unload();
    llama_backend_free();
    return 1;
  }
  std::vector<int> idx(probs.size());
  for (std::size_t i = 0; i < idx.size(); ++i) idx[i] = static_cast<int>(i);
  std::partial_sort(idx.begin(), idx.begin() + 5, idx.end(),
                    [&](int a, int b) { return probs[a] > probs[b]; });
  std::printf("top-5 next tokens after '你好' (n_past=%d):\n", engine.n_past());
  for (int i = 0; i < 5; ++i) {
    int t = idx[i];
    std::printf("  %6d  p=%.5f  '%s'\n", t, probs[t], engine.token_piece(t).c_str());
  }

  // Second eval to confirm positions continue correctly from the KV cache.
  auto more = engine.tokenize("世界", false, false);
  auto probs2 = engine.eval_next(more);
  std::printf("second eval ok: %zu probs, n_past=%d\n", probs2.size(), engine.n_past());

  engine.unload();
  llama_backend_free();
  std::printf("probe: OK\n");
  return 0;
}
