#pragma once

#include <string>
#include <unordered_map>
#include <unordered_set>
#include <vector>

#include "dict.h"

namespace llm_ime {

struct CharEntry {
  std::string ch;
  double freq = 0;
  int group = 0;  // 0 = common (8105), 1 = large-table-only (41448)
  int order = 0;
};

double CharScore(double freq, int group);

// Reading -> character inverted index over the 8105 + 41448 tables, and the
// per-character common-readings map used to match model tokens against pinyin.
class CharIndex {
 public:
  bool load(const std::string& yaml8105, const std::string& yaml41448, const Dict& dict);

  const std::vector<CharEntry>& characters(const std::string& syllable) const;
  // Per-character common readings (8105 preferred); empty if any character is unknown.
  std::vector<std::vector<std::string>> trans(const std::string& text) const;
  double zi_score(const std::string& zi) const;
  std::size_t symbol_count() const { return readings_.size(); }

 private:
  std::unordered_map<std::string, std::vector<CharEntry>> by_syllable_;
  std::unordered_map<std::string, std::vector<std::string>> readings_;
  std::unordered_map<std::string, std::vector<std::string>> common_;
  std::unordered_set<std::string> core_;
  const Dict* dict_ = nullptr;
};

}  // namespace llm_ime
