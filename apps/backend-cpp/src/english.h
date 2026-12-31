#pragma once

#include <string>
#include <unordered_set>
#include <vector>

namespace llm_ime {

// English word list used only to decide whether a letter run is an English literal
// (apps/server/assets/dict/en_words.txt, lowercase a-z, 2+ letters).
class EnglishLexicon {
 public:
  bool load(const std::string& path);

  bool contains(const std::string& word) const { return words_.count(word) > 0; }
  // True when some word starts with `prefix` (binary search over the sorted list).
  bool has_prefix(const std::string& prefix) const;

  bool loaded() const { return loaded_; }
  std::size_t size() const { return words_.size(); }

 private:
  std::unordered_set<std::string> words_;
  std::vector<std::string> sorted_;
  bool loaded_ = false;
};

}  // namespace llm_ime