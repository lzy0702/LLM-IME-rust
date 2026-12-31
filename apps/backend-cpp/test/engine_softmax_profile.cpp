// M27 engine-level softmax profile / equivalence (mission 2026-12-16-engine-softmax-long-input).
//
//   ime_engine_softmax_profile steps     <model.gguf> [cpu|igpu] [ctx]
//       Single-token eval_next latency (decode+softmax) at growing n_past:
//       prompt-only, ~300, ~1500, ~3000. p50/p95/p99 per bucket.
//   ime_engine_softmax_profile longinput <model.gguf> [cpu|igpu] [ctx] [rounds] [steps]
//       complete_sentence-shaped greedy decode loop (argmax token per step);
//       per-round latency distribution = the long-input workload.
//   ime_engine_softmax_profile cancel    <model.gguf> [cpu|igpu]
//       DecodeCancelScope gate: armed inner scope + raised epoch => empty probs;
//       unarmed / scope-exited => non-empty. Softmax refactor must not break it.
//   ime_engine_softmax_profile equiv     <model.gguf> [cpu|igpu] [assets] <out.tsv>
//       Fixed key corpus through Backend::candidates_full: word list + modelProb
//       per key (TSV). A/B diff proves candidate equivalence.
//   ime_engine_softmax_profile diff      <a.tsv> <b.tsv>
//       top1 / count / order / prob-tolerance comparison of two equiv outputs.
#include <algorithm>
#include <chrono>
#include <cmath>
#include <cstdio>
#include <cstdlib>
#include <fstream>
#include <sstream>
#include <string>
#include <vector>

#include "backend.h"
#include "device.h"
#include "engine.h"
#include "llama.h"

using namespace llm_ime;

namespace {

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

DeviceKind ParseDevice(const std::string& d) {
  if (d == "igpu") return DeviceKind::IGpu;
  if (d == "npu") return DeviceKind::Npu;
  if (d == "dgpu") return DeviceKind::DGpu;
  return DeviceKind::Cpu;
}

std::vector<llama_token> FeedTokens(const Engine& engine, std::size_t want) {
  static const char* kSentences[] = {
      "今天天气很好，我们出去散步吧。",
      "人工智能技术正在快速发展，越来越多人开始关注它。",
      "系统监控显示内存使用曲线呈现持续缓慢上升的趋势。",
      "数据分析和机器学习在工业领域的应用越来越广泛。"};
  std::string text;
  for (int i = 0; text.size() < want * 3u; ++i) {
    text += kSentences[static_cast<std::size_t>(i) % 4];
  }
  return engine.tokenize(text, false, false);
}

int RunSteps(const std::string& model, const std::string& device_arg, int ctx) {
  DeviceInfo device = SelectDevice(ParseDevice(device_arg));
  llama_backend_init();
  std::printf("steps: device=%s model=%s ctx=%d\n",
              DeviceKindName(device.kind), model.c_str(), ctx);
  Engine engine;
  EngineOptions opt;
  opt.model_path = model;
  opt.device = device;
  opt.context_size = static_cast<std::uint32_t>(ctx);
  if (!engine.load(opt)) {
    std::fprintf(stderr, "steps: engine load failed\n");
    llama_backend_free();
    return 2;
  }
  std::printf("steps: n_vocab=%d\n", engine.n_vocab());
  const std::vector<llama_token> prompt =
      engine.tokenize("今天天气很好我们出去散步吧明天见你好世界测试输入法", true, false);
  std::vector<float> probs = engine.eval_next(prompt);
  if (probs.empty()) {
    std::fprintf(stderr, "steps: prompt eval failed\n");
    llama_backend_free();
    return 2;
  }
  const std::vector<llama_token> feed_all = FeedTokens(engine, 3200);
  const std::vector<llama_token> single =
      engine.tokenize("的", false, false);
  const int targets[] = {300, 1500, 3000};
  for (int t = -1; t < 3; ++t) {
    if (t >= 0) {
      const std::size_t want =
          static_cast<std::size_t>(targets[t]) -
          static_cast<std::size_t>(engine.n_past());
      if (want > 0 && want <= feed_all.size()) {
        probs = engine.eval_next(std::vector<llama_token>(
            feed_all.begin(),
            feed_all.begin() + static_cast<std::ptrdiff_t>(want)));
        if (probs.empty()) {
          std::fprintf(stderr, "steps: fill eval failed at target %d\n",
                       targets[t]);
          break;
        }
      }
    }
    std::vector<double> samples;
    samples.reserve(80);
    for (int it = 0; it < 80; ++it) {
      const double t0 = SteadyMs();
      probs = engine.eval_next(single);
      samples.push_back(SteadyMs() - t0);
      if (probs.empty()) break;
    }
    double p50 = 0, p95 = 0, p99 = 0;
    Percentiles(samples, p50, p95, p99);
    std::printf("steps: n_past=%d eval_next p50=%.3f p95=%.3f p99=%.3f ms "
                "(n=%zu)\n",
                engine.n_past(), p50, p95, p99, samples.size());
  }
  engine.unload();
  llama_backend_free();
  return 0;
}

int RunLongInput(const std::string& model, const std::string& device_arg, int ctx,
                 int rounds, int steps_per_round) {
  DeviceInfo device = SelectDevice(ParseDevice(device_arg));
  llama_backend_init();
  Engine engine;
  EngineOptions opt;
  opt.model_path = model;
  opt.device = device;
  opt.context_size = static_cast<std::uint32_t>(ctx);
  if (!engine.load(opt)) {
    std::fprintf(stderr, "longinput: engine load failed\n");
    llama_backend_free();
    return 2;
  }
  const std::vector<llama_token> prompt =
      engine.tokenize("今天天气很好我们出去散步吧明天见你好世界测试输入法", true, false);
  std::vector<float> probs = engine.eval_next(prompt);
  if (probs.empty()) {
    std::fprintf(stderr, "longinput: prompt eval failed\n");
    llama_backend_free();
    return 2;
  }
  std::vector<llama_token> current =
      engine.tokenize("今天", false, false);
  std::vector<double> round_ms;
  std::vector<double> step_ms;
  round_ms.reserve(static_cast<std::size_t>(rounds));
  step_ms.reserve(static_cast<std::size_t>(rounds) *
                  static_cast<std::size_t>(steps_per_round));
  for (int r = 0; r < rounds; ++r) {
    engine.set_n_past(static_cast<llama_pos>(prompt.size()));
    engine.seq_rm(static_cast<llama_pos>(prompt.size()), -1);
    engine.set_n_past(static_cast<llama_pos>(prompt.size()));
    const double t0 = SteadyMs();
    for (int s = 0; s < steps_per_round; ++s) {
      const double s0 = SteadyMs();
      probs = engine.eval_next(current);
      const double s1 = SteadyMs();
      step_ms.push_back(s1 - s0);
      if (probs.empty()) break;
      const llama_token best = static_cast<llama_token>(
          std::max_element(probs.begin(), probs.end()) - probs.begin());
      current.clear();
      current.push_back(best);
    }
    round_ms.push_back(SteadyMs() - t0);
  }
  double rp50 = 0, rp95 = 0, rp99 = 0;
  Percentiles(round_ms, rp50, rp95, rp99);
  double sp50 = 0, sp95 = 0, sp99 = 0;
  Percentiles(step_ms, sp50, sp95, sp99);
  std::printf("longinput: rounds=%d steps=%d round p50=%.3f p95=%.3f p99=%.3f "
              "max=%.3f ms | step p50=%.3f p95=%.3f p99=%.3f ms\n",
              rounds, steps_per_round, rp50, rp95, rp99,
              round_ms.empty() ? 0.0 : *std::max_element(round_ms.begin(),
                                                         round_ms.end()),
              sp50, sp95, sp99);
  engine.unload();
  llama_backend_free();
  return 0;
}

int RunCancel(const std::string& model, const std::string& device_arg) {
  DeviceInfo device = SelectDevice(ParseDevice(device_arg));
  llama_backend_init();
  Engine engine;
  EngineOptions opt;
  opt.model_path = model;
  opt.device = device;
  opt.context_size = 1024;
  if (!engine.load(opt)) {
    std::fprintf(stderr, "cancel: engine load failed\n");
    llama_backend_free();
    return 2;
  }
  const std::vector<llama_token> prompt =
      engine.tokenize("你好世界", true, false);
  std::vector<float> probs = engine.eval_next(prompt);
  if (probs.empty()) {
    std::fprintf(stderr, "cancel: prompt eval failed\n");
    llama_backend_free();
    return 2;
  }
  const std::vector<llama_token> single = engine.tokenize("的", false, false);
  bool ok = true;
  // 1) depth-0 scope(false): stamps the epoch but never arms -> eval stays full.
  {
    DecodeCancelScope outer(false);
    SetDecodeCancelEpoch(outer.epoch());
    const std::vector<float> p = engine.eval_next(single);
    const bool pass = !p.empty();
    std::printf("%s cancel-unarmed-outer: empty=%d\n", pass ? "PASS" : "FAIL",
                static_cast<int>(p.empty()));
    ok = ok && pass;
  }
  // 2) pipe-dispatch pattern (R3): outer(true) marks t_pipe_candidates, the
  // nested inner(true) reuses the dispatch epoch and arms the gate -> empty.
  {
    DecodeCancelScope outer(true);
    {
      DecodeCancelScope inner(true);
      SetDecodeCancelEpoch(outer.epoch());
      const std::vector<float> p = engine.eval_next(single);
      const bool pass = p.empty();
      std::printf("%s cancel-armed-inner: empty=%d\n", pass ? "PASS" : "FAIL",
                  static_cast<int>(p.empty()));
      ok = ok && pass;
    }
    // 3) inner scope exit at depth>0 does NOT restore t_cancel_allowed (M21
    // R2: the gate stays armed until the outermost dispatch scope ends).
    const std::vector<float> p2 = engine.eval_next(single);
    const bool pass = p2.empty();
    std::printf("%s cancel-inner-exit-stays-armed: empty=%d\n",
                pass ? "PASS" : "FAIL", static_cast<int>(p2.empty()));
    ok = ok && pass;
  }
  // 3b) at depth 0 the scope restores allowed/epoch state -> a fresh dispatch
  // (new epoch > raised cancel epoch) evaluates normally again.
  {
    const std::vector<float> p3 = engine.eval_next(single);
    const bool pass = !p3.empty();
    std::printf("%s cancel-dispatch-exit: empty=%d\n", pass ? "PASS" : "FAIL",
                static_cast<int>(p3.empty()));
    ok = ok && pass;
  }
  // 4) transactional outer(false) (commit/trim/HTTP): inner(true) never arms
  // (t_pipe_candidates=false) -> eval stays full even with the epoch raised.
  {
    DecodeCancelScope outer(false);
    DecodeCancelScope inner(true);
    SetDecodeCancelEpoch(outer.epoch());
    const std::vector<float> p = engine.eval_next(single);
    const bool pass = !p.empty();
    std::printf("%s cancel-transactional-outer: empty=%d\n",
                pass ? "PASS" : "FAIL", static_cast<int>(p.empty()));
    ok = ok && pass;
  }
  std::printf("cancel: %s\n", ok ? "ALL PASS" : "FAILURES");
  engine.unload();
  llama_backend_free();
  return ok ? 0 : 1;
}

const std::vector<std::string>& EquivKeys() {
  static const std::vector<std::string> keys = {
      "ni",                          "bj",
      "d",                           "nihao",
      "shangwu",                     "jintiantianqi",
      "fangan",                      "women",
      "powershellmingling",          "zhongguorengongzhineng",
      "jintiantianqihenhaoaosheng",  "aosheng"};
  return keys;
}

int RunEquiv(const std::string& model, const std::string& device_arg,
             const std::string& assets, const std::string& out_path) {
  DeviceInfo device = SelectDevice(ParseDevice(device_arg));
  Backend backend;
  if (!backend.init(model, device, assets, 4096, 1)) {
    std::fprintf(stderr, "equiv: backend init failed\n");
    return 2;
  }
  std::printf("equiv: n_vocab=%d indexed_tokens=%zu ratio=%.4f\n",
              backend.model_vocab(), backend.model_indexed_tokens(),
              backend.n_vocab_ratio());
  std::ofstream out(out_path, std::ios::binary);
  for (const std::string& key : EquivKeys()) {
    const MsgValue resp = backend.candidates_full("m27-equiv", key);
    const MsgValue* arr = resp.Find("candidates");
    std::vector<std::string> words;
    std::vector<std::string> probs;
    if (arr != nullptr) {
      for (const MsgValue& item : arr->items) {
        const MsgValue* w = item.Find("word");
        words.push_back(w != nullptr ? w->text : std::string());
        const MsgValue* mp = item.Find("modelProb");
        probs.push_back(mp != nullptr && mp->type == MsgValue::Type::Double
                            ? std::to_string(mp->double_value)
                            : std::string());
      }
    }
    out << key << '\t' << words.size() << '\t';
    for (std::size_t i = 0; i < words.size(); ++i) {
      if (i) out << '\x1f';
      out << words[i];
    }
    out << '\t';
    for (std::size_t i = 0; i < probs.size(); ++i) {
      if (i) out << '\x1f';
      out << probs[i];
    }
    out << '\n';
  }
  out.close();
  std::printf("equiv: wrote %s (%zu keys)\n", out_path.c_str(),
              EquivKeys().size());
  return 0;
}

std::vector<std::string> SplitLine(const std::string& line, char sep) {
  std::vector<std::string> parts;
  std::string cur;
  for (char c : line) {
    if (c == sep) {
      parts.push_back(cur);
      cur.clear();
    } else {
      cur += c;
    }
  }
  parts.push_back(cur);
  return parts;
}

int RunDiff(const std::string& a_path, const std::string& b_path) {
  std::ifstream fa(a_path, std::ios::binary);
  std::ifstream fb(b_path, std::ios::binary);
  if (!fa || !fb) {
    std::fprintf(stderr, "diff: cannot open %s / %s\n", a_path.c_str(),
                 b_path.c_str());
    return 2;
  }
  std::string la;
  std::string lb;
  int lines = 0;
  int top1_mismatch = 0;
  int count_mismatch = 0;
  int order_mismatch = 0;
  double max_prob_delta = 0.0;
  while (std::getline(fa, la) && std::getline(fb, lb)) {
    if (la.empty() && lb.empty()) continue;
    const std::vector<std::string> pa = SplitLine(la, '\t');
    const std::vector<std::string> pb = SplitLine(lb, '\t');
    if (pa.size() < 3 || pb.size() < 3 || pa[0] != pb[0]) {
      std::printf("FAIL diff line structure: %s vs %s\n", la.c_str(),
                  lb.c_str());
      return 1;
    }
    ++lines;
    const long ca = std::atol(pa[1].c_str());
    const long cb = std::atol(pb[1].c_str());
    if (ca != cb) ++count_mismatch;
    const std::vector<std::string> wa = SplitLine(pa[2], '\x1f');
    const std::vector<std::string> wb = SplitLine(pb[2], '\x1f');
    if (!wa.empty() && !wb.empty() && wa[0] != wb[0]) ++top1_mismatch;
    if (wa != wb) ++order_mismatch;
    if (pa.size() > 3 && pb.size() > 3) {
      const std::vector<std::string> qa = SplitLine(pa[3], '\x1f');
      const std::vector<std::string> qb = SplitLine(pb[3], '\x1f');
      const std::size_t qn = std::min(qa.size(), qb.size());
      for (std::size_t i = 0; i < qn; ++i) {
        if (qa[i].empty() && qb[i].empty()) continue;
        const double da = qa.empty() ? 0.0 : std::atof(qa[i].c_str());
        const double db = qb.empty() ? 0.0 : std::atof(qb[i].c_str());
        max_prob_delta = std::max(max_prob_delta, std::fabs(da - db));
      }
    }
  }
  const bool ok = top1_mismatch == 0 && count_mismatch == 0 &&
                  order_mismatch == 0;
  std::printf("diff: lines=%d top1_mismatch=%d count_mismatch=%d "
              "order_mismatch=%d max_prob_delta=%.3e -> %s\n",
              lines, top1_mismatch, count_mismatch, order_mismatch,
              max_prob_delta, ok ? "PASS" : "FAIL");
  return ok ? 0 : 1;
}

}  // namespace

int main(int argc, char** argv) {
  if (argc < 2) {
    std::fprintf(stderr,
                 "usage:\n"
                 "  ime_engine_softmax_profile steps <model> [dev] [ctx]\n"
                 "  ime_engine_softmax_profile longinput <model> [dev] [ctx] "
                 "[rounds] [steps]\n"
                 "  ime_engine_softmax_profile cancel <model> [dev]\n"
                 "  ime_engine_softmax_profile equiv <model> [dev] [assets] "
                 "<out.tsv>\n"
                 "  ime_engine_softmax_profile diff <a.tsv> <b.tsv>\n");
    return 2;
  }
  const std::string mode = argv[1];
  if (mode == "diff") {
    if (argc < 4) {
      std::fprintf(stderr, "diff requires <a.tsv> <b.tsv>\n");
      return 2;
    }
    return RunDiff(argv[2], argv[3]);
  }
  if (argc < 3) {
    std::fprintf(stderr, "%s requires <model.gguf>\n", mode.c_str());
    return 2;
  }
  const std::string model = argv[2];
  const std::string dev = argc >= 4 ? argv[3] : "cpu";
  if (mode == "steps") {
    return RunSteps(model, dev, argc >= 5 ? std::atoi(argv[4]) : 4096);
  }
  if (mode == "longinput") {
    return RunLongInput(model, dev, argc >= 5 ? std::atoi(argv[4]) : 4096,
                        argc >= 6 ? std::atoi(argv[5]) : 20,
                        argc >= 7 ? std::atoi(argv[6]) : 16);
  }
  if (mode == "cancel") return RunCancel(model, dev);
  if (mode == "equiv") {
    const std::string assets =
        argc >= 5 ? argv[4] : "apps/server/assets";
    const std::string out = argc >= 6 ? argv[5] : "m27-equiv.tsv";
    return RunEquiv(model, dev, assets, out);
  }
  std::fprintf(stderr, "unknown mode %s\n", mode.c_str());
  return 2;
}