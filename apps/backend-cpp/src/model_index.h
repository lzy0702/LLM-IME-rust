#pragma once

#include <cstddef>
#include <string>
#include <unordered_map>
#include <vector>

#include "char_index.h"
#include "dict.h"
#include "engine.h"
#include "pinyin.h"

namespace llm_ime {

// Inverted index over the model vocabulary: token -> per-character readings, and
// first-syllable -> tokens. Used to rank model next-token probabilities against the
// typed pinyin (the reference engine's filterByPinyin).
class ModelIndex {
 public:
  struct Match {
    llama_token token = 0;
    std::vector<ZiIndAndKey> py;  // matched input groups, one per token character
    double prob = 0;
    std::string text;
  };

  void build(const Engine& engine, const CharIndex& ci, const Dict& dict);

  std::vector<llama_token> group_tokens_for(const std::vector<std::string>& inds,
                                            std::size_t max_tokens) const;
  // Rank tokens whose readings match the input pinyin prefix by normalized probability.
  std::vector<Match> filter_by_pinyin(const ZiIndL& input, const std::vector<float>& probs) const;

  double pinyin_mass(const std::string& ind, const std::vector<float>& probs) const;
  const std::string& token_text(llama_token token) const;
  std::size_t indexed_tokens() const { return token_pinyin_.size(); }

 private:
  std::unordered_map<llama_token, std::vector<std::vector<std::string>>> token_pinyin_;
  std::unordered_map<std::string, std::vector<llama_token>> first_pinyin_token_;
  std::unordered_map<llama_token, std::string> token_text_;
  std::unordered_map<llama_token, double> token_prior_;
};

}  // namespace llm_ime
