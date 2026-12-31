#include <cstdio>
#include <string>
#include <vector>

#include "char_index.h"
#include "dict.h"
#include "pinyin.h"

using namespace llm_ime;

int main(int argc, char** argv) {
  if (argc < 2) {
    std::fprintf(stderr, "usage: ime_dict_test <apps/server/assets dir> [keys]\n");
    return 2;
  }
  const std::string assets = argv[1];
  Dict dict;
  if (!dict.load(assets + "/dict/ms_dict.tsv")) {
    std::fprintf(stderr, "failed to load dict\n");
    return 1;
  }
  std::printf("dict entries: %zu\n", dict.size());
  CharIndex ci;
  if (!ci.load(assets + "/pinyin/8105.dict.yaml", assets + "/pinyin/41448.dict.yaml", dict)) {
    std::fprintf(stderr, "failed to load char index\n");
    return 1;
  }
  std::printf("char index symbols: %zu\n", ci.symbol_count());

  PinyinOptions op;
  op.syllable_pair_score = [&](const std::string& a, const std::string& b) {
    return dict.syllable_pair_score(a, b);
  };
  op.syllable_score = [&](const std::string& s) { return dict.syllable_score(s); };

  std::vector<std::string> tests = {"nihao", "fangan", "nihaow", "bj", "d", "women"};
  if (argc >= 3) tests = {argv[2]};
  for (const auto& keys : tests) {
    auto segs = PinyinSegmentations(keys, op);
    std::printf("\n=== keys '%s' -> %zu segmentations ===\n", keys.c_str(), segs.size());
    if (segs.empty()) continue;
    std::vector<std::string> base;
    std::printf("primary syllables:");
    for (const auto& g : segs[0].groups) {
      base.push_back(g[0].ind);
      std::printf(" %s", g[0].ind.c_str());
    }
    std::printf("\n");
    auto paths = dict.segment_sentence_k(base, 3);
    std::printf("sentence paths:\n");
    for (const auto& p : paths) {
      std::string w;
      for (const auto& x : p.words) w += x;
      std::printf("  %s  cost=%.3f\n", w.c_str(), p.cost);
    }
    auto words = dict.lookup_words(base, 6);
    std::printf("prefix words:");
    for (const auto& e : words) std::printf(" %s(%.0f)", e.word.c_str(), e.freq);
    std::printf("\n");
  }

  std::printf("\nchars for 'ni':");
  const auto& chars = ci.characters("ni");
  for (std::size_t i = 0; i < chars.size() && i < 12; ++i) {
    std::printf(" %s", chars[i].ch.c_str());
  }
  std::printf("\n");
  return 0;
}
