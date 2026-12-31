#pragma once

#include <cstddef>
#include <functional>
#include <string>
#include <vector>

namespace llm_ime {

// One syllable interpretation of a key span: ind indexes hanzi, key is the typed
// span, preeditShow is what the preedit displays.
struct ZiIndAndKey {
  std::string ind;
  std::string key;
  std::string preedit_show;
};
// A segmentation: per-syllable groups of alternative interpretations (first = primary).
using ZiIndL = std::vector<std::vector<ZiIndAndKey>>;

enum class SegmentationKind { Primary, Alternative, Corrected };

struct PinyinSegmentation {
  ZiIndL groups;
  SegmentationKind kind = SegmentationKind::Primary;
  std::size_t keys_len = 0;
};

struct PinyinOptions {
  // Commonness of an adjacent syllable pair forming a word (0 if none); injected by dict.
  std::function<double(const std::string&, const std::string&)> syllable_pair_score;
  // Commonness of a single syllable (for abbreviation / half-pinyin ordering).
  std::function<double(const std::string&)> syllable_score;
  bool jianpin = true;          // accept initial abbreviations (bj -> bei jing)
  bool fuzzy = false;           // accept fuzzy initials/finals (zh/z, an/ang, ...)
  bool auto_correct = false;    // add corrected segmentations for typos (jign -> jing)
  bool shuangpin = false;       // 自然码 double pinyin (two keys per syllable)
  int max_segmentations = 3;    // primary + alternatives
};

// Full-pinyin segmentations of a key string (primary first, then same-syllable-count
// alternatives). Handles apostrophe-separated pieces and a trailing half syllable.
std::vector<PinyinSegmentation> PinyinSegmentations(const std::string& keys,
                                                    const PinyinOptions& op);
ZiIndL KeysToPinyin(const std::string& keys, const PinyinOptions& op);

bool IsPinyinSyllable(const std::string& s);
bool IsPinyinPrefix(const std::string& s);
std::size_t MaxPinyinSyllableLen();

// Whole string parses as complete pinyin syllables (no partial tail, no jianpin).
bool IsFullPinyin(const std::string& piece);
// A typo that autocorrect can restore to complete pinyin (mixed-input guard).
bool IsPinyinCorrectable(const std::string& piece);

}  // namespace llm_ime
