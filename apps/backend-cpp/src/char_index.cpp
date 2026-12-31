#include "char_index.h"

#include <algorithm>
#include <cmath>
#include <fstream>

#include "utf8.h"

namespace llm_ime {
namespace {

std::string Trim(const std::string& s) {
  std::size_t a = 0, b = s.size();
  while (a < b && std::isspace(static_cast<unsigned char>(s[a]))) ++a;
  while (b > a && std::isspace(static_cast<unsigned char>(s[b - 1]))) --b;
  return s.substr(a, b - a);
}

// Parse a Rime dict YAML into char -> ordered readings. Data lines are
// "char<TAB>reading[<TAB>weight]"; the YAML header and '#' comments are skipped.
std::unordered_map<std::string, std::vector<std::string>> ParseDictPy(const std::string& path) {
  std::unordered_map<std::string, std::vector<std::string>> d;
  std::ifstream in(path, std::ios::binary);
  if (!in) return d;
  std::string line;
  while (std::getline(in, line)) {
    if (!line.empty() && line.back() == '\r') line.pop_back();
    if (line.empty() || line[0] == '#') continue;
    std::size_t tab = line.find('\t');
    if (tab == std::string::npos) continue;
    std::string zi = line.substr(0, tab);
    std::string rest = line.substr(tab + 1);
    std::size_t tab2 = rest.find('\t');
    std::string py = Trim(tab2 == std::string::npos ? rest : rest.substr(0, tab2));
    if (zi.empty() || py.empty()) continue;
    if (Utf8Length(zi) != 1) continue;
    auto& l = d[zi];
    if (std::find(l.begin(), l.end(), py) == l.end()) l.push_back(py);
  }
  return d;
}

}  // namespace

double CharScore(double freq, int group) {
  const double base = group == 0 ? 0.00012 : 0.00005;
  return base + 0.00003 * std::min(1.0, std::log10(1 + freq) / 7.0);
}

bool CharIndex::load(const std::string& yaml8105, const std::string& yaml41448, const Dict& dict) {
  dict_ = &dict;
  auto a = ParseDictPy(yaml8105);
  auto b = ParseDictPy(yaml41448);
  if (a.empty()) return false;

  // Common readings for model-token matching: 8105 readings win; 41448 only for
  // characters absent from 8105 (avoids archaic readings polluting common words).
  for (const auto& entry : a) {
    common_[entry.first] = entry.second;
    core_.insert(entry.first);
  }
  for (const auto& entry : b) {
    if (!common_.count(entry.first)) common_[entry.first] = entry.second;
  }

  // Full ordered readings: 8105 characters first (in table order), then 41448-only.
  for (const auto& entry : a) readings_[entry.first] = entry.second;
  for (const auto& entry : b) {
    auto it = readings_.find(entry.first);
    if (it == readings_.end()) {
      readings_[entry.first] = entry.second;
    } else {
      for (const auto& py : entry.second) {
        if (std::find(it->second.begin(), it->second.end(), py) == it->second.end()) {
          it->second.push_back(py);
        }
      }
    }
  }

  int order = 0;
  for (const auto& entry : readings_) {
    const std::string& ch = entry.first;
    CharEntry ce{ch, dict.char_frequency(ch), core_.count(ch) ? 0 : 1, order++};
    for (const auto& py : entry.second) by_syllable_[py].push_back(ce);
  }
  for (auto& entry : by_syllable_) {
    auto& list = entry.second;
    std::sort(list.begin(), list.end(), [](const CharEntry& x, const CharEntry& y) {
      if (x.group != y.group) return x.group < y.group;
      if (x.freq != y.freq) return x.freq > y.freq;
      return x.order < y.order;
    });
  }
  return true;
}

const std::vector<CharEntry>& CharIndex::characters(const std::string& syllable) const {
  static const std::vector<CharEntry> kEmpty;
  auto it = by_syllable_.find(syllable);
  return it != by_syllable_.end() ? it->second : kEmpty;
}

std::vector<std::vector<std::string>> CharIndex::trans(const std::string& text) const {
  std::vector<std::vector<std::string>> l;
  for (const auto& ch : Utf8Chars(text)) {
    auto it = common_.find(ch);
    if (it == common_.end()) return {};
    l.push_back(it->second);
  }
  return l;
}

double CharIndex::zi_score(const std::string& zi) const {
  int group = core_.count(zi) ? 0 : 1;
  return CharScore(dict_ ? dict_->char_frequency(zi) : 0, group);
}

}  // namespace llm_ime
