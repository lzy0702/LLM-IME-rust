#include <cstdio>
#include <string>
#include <vector>

#include "candidates.h"
#include "char_index.h"
#include "dict.h"
#include "engine.h"
#include "model_index.h"
#include "pinyin.h"

using namespace llm_ime;

namespace {
const char* kBasePrompt =
    "你是中英文输入法引擎。把上下文的最后一段文字当作用户正在写的半句话，直接续写最可能出现的下一两个字或词，"
    "不要回答、不要解释。英文单词、品牌名和技术术语（如 nvidia、gpu、powershell）是句子里的实体：先理解它们的含义，"
    "再选择合适的中文同音词，例如「极限不在nvidia」用「不在」（位置或存在），不用「不再」（动作停止或重复）。"
    "中文候选应当符合现代汉语习惯，英文部分原样保留。";

void PrintCandidates(const std::vector<Candidate>& cands, std::size_t n) {
  for (std::size_t i = 0; i < cands.size() && i < n; ++i) {
    const auto& c = cands[i];
    std::printf("  %-12s score=%.5f keys=%zu mp=%.5f%s\n", c.word.c_str(), c.score,
                c.consumed_keys, c.model_prob, c.model_sentence ? " [sentence]" : "");
  }
}
}  // namespace

int main(int argc, char** argv) {
  if (argc < 2) {
    std::fprintf(stderr, "usage: ime_cand_test <assets dir> [model.gguf] [device]\n");
    return 2;
  }
  const std::string assets = argv[1];
  Dict dict;
  if (!dict.load(assets + "/dict/ms_dict.tsv")) { std::fprintf(stderr, "dict load failed\n"); return 1; }
  CharIndex ci;
  if (!ci.load(assets + "/pinyin/8105.dict.yaml", assets + "/pinyin/41448.dict.yaml", dict)) {
    std::fprintf(stderr, "char index load failed\n"); return 1;
  }
  PinyinOptions op;
  op.syllable_pair_score = [&](const std::string& a, const std::string& b) { return dict.syllable_pair_score(a, b); };
  op.syllable_score = [&](const std::string& s) { return dict.syllable_score(s); };

  std::vector<std::string> tests = {"nihao", "women", "bj", "fangan", "ni"};

  std::printf("===== dictionary-only =====\n");
  CandidateEngine dict_only(dict, ci, nullptr);
  for (const auto& keys : tests) {
    std::printf("\n[%s]\n", keys.c_str());
    PrintCandidates(dict_only.generate(keys, op, nullptr), 6);
  }

  if (argc < 3) return 0;

  DeviceKind kind = DeviceKind::IGpu;
  if (argc >= 4) {
    std::string d = argv[3];
    if (d == "cpu") kind = DeviceKind::Cpu;
    else if (d == "npu") kind = DeviceKind::Npu;
    else if (d == "dgpu") kind = DeviceKind::DGpu;
  }
  EngineOptions opt;
  opt.model_path = argv[2];
  opt.device = SelectDevice(kind);
  llama_backend_init();
  Engine engine;
  if (!engine.load(opt)) { std::fprintf(stderr, "engine load failed\n"); return 1; }
  std::printf("\n===== model-ranked (%s) =====\n", DeviceKindName(opt.device.kind));
  ModelIndex mi;
  mi.build(engine, ci, dict);
  std::printf("model index tokens: %zu\n", mi.indexed_tokens());
  auto prompt = engine.build_prompt(kBasePrompt);
  auto probs = engine.eval_next(prompt);
  std::printf("prompt tokens: %zu, probs: %zu\n", prompt.size(), probs.size());

  CandidateEngine with_model(dict, ci, &mi);
  for (const auto& keys : tests) {
    std::printf("\n[%s]\n", keys.c_str());
    PrintCandidates(with_model.generate(keys, op, &probs), 8);
  }
  engine.unload();
  llama_backend_free();
  return 0;
}
