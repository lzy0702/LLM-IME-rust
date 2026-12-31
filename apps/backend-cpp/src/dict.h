#pragma once

#include <cstddef>
#include <string>
#include <unordered_map>
#include <unordered_set>
#include <vector>

namespace llm_ime {

class UserLexicon;

struct DictEntry {
  std::string word;
  std::vector<std::string> syllables;
  double freq = 0;
  double cost = 0;
};

struct SegmentedPath {
  std::vector<std::string> words;
  double cost = 0;
  std::vector<std::string> syllables;
};

// Per-position allowed syllable sets (jianpin / half-pinyin: one key span -> many syllables).
using SyllableLattice = std::vector<std::unordered_set<std::string>>;

double WordCost(double freq);

class Dict {
 public:
  bool load(const std::string& ms_dict_path);
  std::size_t size() const;
  double char_frequency(const std::string& ch) const;

  // True when the word surface exists in the loaded dictionary (lazily built set).
  bool contains_word(const std::string& word) const;

  // overlay != null (and V2-enabled): effective cost = raw cost - StackDelta(count),
  // applied before top-N truncation and to DP path costs (spec §4.3 single caliber).
  std::vector<SegmentedPath> segment_sentence_k(const std::vector<std::string>& syll, int k,
                                                const SyllableLattice* lattice = nullptr,
                                                const UserLexicon* overlay = nullptr) const;
  std::vector<DictEntry> lookup_words(const std::vector<std::string>& syll, int limit,
                                      const SyllableLattice* lattice = nullptr,
                                      const UserLexicon* overlay = nullptr) const;
  double syllable_pair_score(const std::string& first, const std::string& second) const;
  double syllable_score(const std::string& syl) const;

 private:
  std::unordered_map<std::string, std::vector<DictEntry>> by_first_;
  std::unordered_map<std::string, double> char_freq_;
  mutable std::unordered_map<std::string, std::unordered_map<std::string, double>> pair_cache_;
  mutable std::unordered_map<std::string, double> syllable_cache_;
  mutable std::unordered_set<std::string> word_set_;
  mutable bool word_set_built_ = false;
};

}  // namespace llm_ime
