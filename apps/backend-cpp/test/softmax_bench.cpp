// M27 softmax phase bench + eval_next denominator (mission
// 2026-12-16-engine-softmax-long-input). The M27 optimization (runtime-dispatched
// AVX2 softmax, ratio 0.532 vs this baseline) stayed below end-to-end noise and
// was reverted (M21 precedent); this harness reproduces the share numbers on any
// machine: phase decomposition at n=130560 + the real eval_next loop that forms
// the softmax-share denominator.
//
//   ime_softmax_bench bench [iters]        per-phase timing (p50/p95/p99)
//   ime_softmax_bench real <model.gguf> [cpu|igpu] [ctx] [iters]
//
// SoftmaxBaseline is a frozen copy of the e519067 eval_next softmax body:
// vector<float>(n) zero-init, scalar max chain, std::exp, sequential double sum,
// float inverse scale.
#include <algorithm>
#include <chrono>
#include <cmath>
#include <cstdio>
#include <cstdlib>
#include <random>
#include <string>
#include <vector>

#include "device.h"
#include "engine.h"
#include "llama.h"

using namespace llm_ime;

namespace {

constexpr int kN_vocab = 130560;  // MiniCPM5-1B

std::vector<float> SoftmaxBaseline(const float* logits, int n) {
  std::vector<float> probs(static_cast<std::size_t>(n > 0 ? n : 0));
  float max_logit = -INFINITY;
  for (int i = 0; i < n; ++i) max_logit = std::max(max_logit, logits[i]);
  double sum = 0.0;
  for (int i = 0; i < n; ++i) {
    probs[static_cast<std::size_t>(i)] = std::exp(logits[i] - max_logit);
    sum += probs[static_cast<std::size_t>(i)];
  }
  if (sum > 0.0) {
    const float inv = static_cast<float>(1.0 / sum);
    for (float& v : probs) v *= inv;
  }
  return probs;
}

double SteadyMs() {
  return std::chrono::duration<double, std::milli>(
             std::chrono::steady_clock::now().time_since_epoch())
      .count();
}

void Percentiles(std::vector<double> v, double& p50, double& p95, double& p99) {
  if (v.empty()) {
    p50 = p95 = p99 = 0;
    return;
  }
  std::sort(v.begin(), v.end());
  const std::size_t n = v.size();
  p50 = v[n / 2];
  p95 = v[std::min(n - 1, static_cast<std::size_t>(n * 0.95))];
  p99 = v[std::min(n - 1, static_cast<std::size_t>(n * 0.99))];
}

// Realistic-shaped logits: bulk around -4..0 with a hot tail (Chinese
// punctuation / characters) and a few spikes, matching the MiniCPM5
// post-prompt distribution (top prob ~0.1-0.9, median prob ~1e-5..1e-4 =>
// logit median ~12 below the max).
std::vector<float> SyntheticRealistic(int n, std::uint32_t seed) {
  std::mt19937 rng(seed);
  std::normal_distribution<float> bulk(-4.0f, 6.0f);
  std::vector<float> v(static_cast<std::size_t>(n));
  for (float& x : v) x = bulk(rng);
  std::uniform_int_distribution<int> pick(0, n - 1);
  std::uniform_real_distribution<float> hot(6.0f, 16.0f);
  for (int i = 0; i < 400 && n > 0; ++i) {
    v[static_cast<std::size_t>(pick(rng))] += hot(rng);
  }
  for (int i = 0; i < 8 && n > 0; ++i) {
    v[static_cast<std::size_t>(pick(rng))] = 18.0f + static_cast<float>(i);
  }
  return v;
}

struct PhaseTimes {
  std::string name;
  std::vector<double> samples;
};

double RunPhase(const std::string& name, const std::vector<float>& logits,
                int iters, volatile double* sink) {
  const int n = static_cast<int>(logits.size());
  PhaseTimes ph{name, {}};
  for (int it = 0; it < iters; ++it) {
    const double t0 = SteadyMs();
    if (name == "alloc_zero") {
      std::vector<float> probs(static_cast<std::size_t>(n));
      *sink += probs[0] + probs[static_cast<std::size_t>(n) - 1];
    } else if (name == "max_pass") {
      float max_logit = -INFINITY;
      for (int i = 0; i < n; ++i) max_logit = std::max(max_logit, logits[i]);
      *sink += max_logit;
    } else if (name == "exp_sum_pass") {
      std::vector<float> probs(static_cast<std::size_t>(n));
      float max_logit = -INFINITY;
      for (int i = 0; i < n; ++i) max_logit = std::max(max_logit, logits[i]);
      double sum = 0.0;
      for (int i = 0; i < n; ++i) {
        probs[static_cast<std::size_t>(i)] =
            std::exp(logits[static_cast<std::size_t>(i)] - max_logit);
        sum += probs[static_cast<std::size_t>(i)];
      }
      *sink += static_cast<double>(sum);
    } else if (name == "scale_pass") {
      std::vector<float> probs(static_cast<std::size_t>(n), 1e-6f);
      const float inv = 1.0f / static_cast<float>(n);
      for (float& v : probs) v *= inv;
      *sink += probs[0];
    } else if (name == "baseline_full") {
      const std::vector<float> p = SoftmaxBaseline(logits.data(), n);
      *sink += p[0] + p[static_cast<std::size_t>(n) - 1];
    } else {
      std::fprintf(stderr, "unknown phase %s\n", name.c_str());
      return 1;
    }
    ph.samples.push_back(SteadyMs() - t0);
  }
  double p50 = 0, p95 = 0, p99 = 0;
  Percentiles(ph.samples, p50, p95, p99);
  std::printf("phase %-14s n=%d iters=%d p50=%.4f p95=%.4f p99=%.4f ms\n",
              ph.name.c_str(), n, iters, p50, p95, p99);
  return p50;
}

int RunBench(int iters) {
  const std::vector<float> logits = SyntheticRealistic(kN_vocab, 42);
  volatile double sink = 0;
  volatile double* sp = &sink;
  std::printf("bench: n=%d iters=%d (warmup + measured)\n", kN_vocab, iters);
  const char* phases[] = {"alloc_zero",  "max_pass",      "exp_sum_pass",
                          "scale_pass",  "baseline_full"};
  for (int i = 0; i < 5; ++i) {
    RunPhase(phases[i], logits, std::max(20, iters / 4), sp);  // warmup
    RunPhase(phases[i], logits, iters, sp);                     // measured
  }
  return 0;
}

int RunReal(const std::string& model, const std::string& device_arg, int ctx,
            int iters) {
  DeviceKind kind = DeviceKind::Cpu;
  if (device_arg == "igpu") kind = DeviceKind::IGpu;
  else if (device_arg == "npu") kind = DeviceKind::Npu;
  else if (device_arg == "dgpu") kind = DeviceKind::DGpu;
  DeviceInfo device = SelectDevice(kind);
  llama_backend_init();
  std::printf("real: device=%s model=%s ctx=%d iters=%d\n",
              DeviceKindName(device.kind), model.c_str(), ctx, iters);
  Engine engine;
  EngineOptions opt;
  opt.model_path = model;
  opt.device = device;
  opt.context_size = static_cast<std::uint32_t>(ctx);
  if (!engine.load(opt)) {
    std::fprintf(stderr, "real: engine load failed\n");
    llama_backend_free();
    return 2;
  }
  std::printf("real: n_vocab=%d\n", engine.n_vocab());
  const std::vector<llama_token> prompt =
      engine.tokenize("今天天气很好我们出去散步吧明天见你好世界测试输入法", true, false);
  std::vector<float> probs = engine.eval_next(prompt);
  if (probs.empty()) {
    std::fprintf(stderr, "real: prompt eval failed\n");
    llama_backend_free();
    return 2;
  }
  const std::vector<llama_token> feed =
      engine.tokenize("系统监控显示内存使用曲线呈现持续缓慢上升的趋势需要排查", false, false);
  std::vector<double> samples;
  samples.reserve(static_cast<std::size_t>(iters));
  for (int it = 0; it < iters; ++it) {
    const double t0 = SteadyMs();
    probs = engine.eval_next({feed[static_cast<std::size_t>(it) % feed.size()]});
    samples.push_back(SteadyMs() - t0);
    if (probs.empty()) {
      std::fprintf(stderr, "real: eval failed at %d\n", it);
      break;
    }
  }
  double p50 = 0, p95 = 0, p99 = 0;
  Percentiles(samples, p50, p95, p99);
  std::printf("real: eval_next p50=%.3f p95=%.3f p99=%.3f ms n_past=%d "
              "(softmax-share denominator)\n",
              p50, p95, p99, engine.n_past());
  engine.unload();
  llama_backend_free();
  return 0;
}

}  // namespace

int main(int argc, char** argv) {
  if (argc < 2) {
    std::fprintf(stderr,
                 "usage:\n"
                 "  ime_softmax_bench bench [iters]\n"
                 "  ime_softmax_bench real <model.gguf> [cpu|igpu] [ctx] [iters]\n");
    return 2;
  }
  const std::string mode = argv[1];
  if (mode == "bench") return RunBench(argc >= 3 ? std::atoi(argv[2]) : 300);
  if (mode == "real") {
    if (argc < 3) {
      std::fprintf(stderr, "real requires <model.gguf>\n");
      return 2;
    }
    return RunReal(argv[2], argc >= 4 ? argv[3] : "cpu",
                   argc >= 5 ? std::atoi(argv[4]) : 4096,
                   argc >= 6 ? std::atoi(argv[5]) : 200);
  }
  std::fprintf(stderr, "unknown mode %s\n", mode.c_str());
  return 2;
}