#include "english.h"

#include <algorithm>
#include <cctype>
#include <fstream>
#include <string>

namespace llm_ime {

bool EnglishLexicon::load(const std::string& path) {
  std::ifstream in(path, std::ios::binary);
  if (!in) return false;
  std::string line;
  while (std::getline(in, line)) {
    if (!line.empty() && line.back() == '\r') line.pop_back();
    if (line.empty() || line[0] == '#') continue;
    std::string word;
    word.reserve(line.size());
    bool valid = true;
    for (char c : line) {
      if (c == ' ' || c == '\t') continue;
      if (c < 'a' || c > 'z') {
        valid = false;
        break;
      }
      word += c;
    }
    if (!valid || word.size() < 2) continue;
    words_.insert(std::move(word));
  }
  sorted_.assign(words_.begin(), words_.end());
  std::sort(sorted_.begin(), sorted_.end());
  loaded_ = !sorted_.empty();
  return loaded_;
}

bool EnglishLexicon::has_prefix(const std::string& prefix) const {
  if (prefix.empty() || sorted_.empty()) return false;
  auto it = std::lower_bound(sorted_.begin(), sorted_.end(), prefix);
  return it != sorted_.end() && it->rfind(prefix, 0) == 0;
}

}  // namespace llm_ime