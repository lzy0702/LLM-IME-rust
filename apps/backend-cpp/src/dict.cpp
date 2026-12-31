#include "dict.h"

#include <algorithm>
#include <cmath>
#include <deque>
#include <fstream>
#include <sstream>

#include "user_lexicon.h"
#include "utf8.h"

namespace llm_ime {
namespace {

constexpr double kWordPenalty = 9.3;
constexpr double kUnknownFreq = 100;

bool IsHan(char32_t cp) {
  return (cp >= 0x4E00 && cp <= 0x9FFF) || (cp >= 0x3400 && cp <= 0x4DBF) ||
         (cp >= 0x20000 && cp <= 0x2A6DF) || (cp >= 0x2A700 && cp <= 0x2EBEF) ||
         (cp >= 0xF900 && cp <= 0xFAFF) || (cp >= 0x2F800 && cp <= 0x2FA1F) || cp == 0x3007;
}

bool AllHan(const std::string& word) {
  auto cps = Utf8ToUtf32(word);
  if (cps.empty()) return false;
  for (char32_t cp : cps) {
    if (!IsHan(cp)) return false;
  }
  return true;
}

std::string Trim(const std::string& s) {
  std::size_t a = 0, b = s.size();
  while (a < b && std::isspace(static_cast<unsigned char>(s[a]))) ++a;
  while (b > a && std::isspace(static_cast<unsigned char>(s[b - 1]))) --b;
  return s.substr(a, b - a);
}

std::vector<std::string> SplitTab(const std::string& line) {
  std::vector<std::string> parts;
  std::size_t start = 0;
  while (true) {
    std::size_t pos = line.find('\t', start);
    if (pos == std::string::npos) {
      parts.push_back(line.substr(start));
      break;
    }
    parts.push_back(line.substr(start, pos - start));
    start = pos + 1;
  }
  return parts;
}

std::vector<std::string> SplitSpace(const std::string& s) {
  std::vector<std::string> out;
  std::istringstream iss(s);
  std::string tok;
  while (iss >> tok) out.push_back(tok);
  return out;
}

bool MatchesAt(const DictEntry& entry, const std::vector<std::string>& syll, std::size_t i,
               const SyllableLattice* lattice) {
  const std::size_t L = entry.syllables.size();
  if (i + L > syll.size()) return false;
  for (std::size_t k = 0; k < L; ++k) {
    if (lattice) {
      if (!(*lattice)[i + k].count(entry.syllables[k])) return false;
    } else if (entry.syllables[k] != syll[i + k]) {
      return false;
    }
  }
  return true;
}

std::vector<std::string> SyllablesAt(const std::vector<std::string>& syll, std::size_t i,
                                     const SyllableLattice* lattice) {
  if (lattice) {
    return std::vector<std::string>((*lattice)[i].begin(), (*lattice)[i].end());
  }
  return {syll[i]};
}

}  // namespace

double WordCost(double freq) {
  return kWordPenalty - std::log10(1.0 + (freq > 0 ? freq : kUnknownFreq));
}

bool Dict::load(const std::string& ms_dict_path) {
  by_first_.clear();
  char_freq_.clear();
  std::ifstream in(ms_dict_path, std::ios::binary);
  if (!in) return false;
  std::string line;
  while (std::getline(in, line)) {
    if (!line.empty() && line.back() == '\r') line.pop_back();
    if (line.empty() || line[0] == '#') continue;
    auto parts = SplitTab(line);
    if (parts.size() < 2) continue;
    std::string word = Trim(parts[0]);
    std::string py = Trim(parts[1]);
    if (word.empty() || py.empty() || word.find(':') != std::string::npos) continue;
    if (!AllHan(word)) continue;
    auto syllables = SplitSpace(py);
    if (syllables.empty()) continue;
    double freq = parts.size() >= 3 ? std::atof(parts[2].c_str()) : 0;
    if (Utf8Length(word) == 1 && freq > char_freq_[word]) char_freq_[word] = freq;
    DictEntry entry{word, syllables, freq, WordCost(freq)};
    by_first_[syllables[0]].push_back(std::move(entry));
  }
  return true;
}

std::size_t Dict::size() const {
  std::size_t n = 0;
  for (const auto& entry : by_first_) n += entry.second.size();
  return n;
}

double Dict::char_frequency(const std::string& ch) const {
  auto it = char_freq_.find(ch);
  return it != char_freq_.end() ? it->second : 0;
}

bool Dict::contains_word(const std::string& word) const {
  if (!word_set_built_) {
    for (const auto& entry : by_first_) {
      for (const auto& item : entry.second) word_set_.insert(item.word);
    }
    word_set_built_ = true;
  }
  return word_set_.count(word) > 0;
}

std::vector<SegmentedPath> Dict::segment_sentence_k(const std::vector<std::string>& syll, int k,
                                                    const SyllableLattice* lattice,
                                                    const UserLexicon* overlay) const {
  const std::size_t n = syll.size();
  if (n == 0) return {};
  struct Node {
    double cost;
    int prev;
    const DictEntry* entry;
  };
  std::deque<Node> pool;
  std::vector<std::vector<int>> best(n + 1);
  pool.push_back({0, -1, nullptr});
  best[0].push_back(0);

  for (std::size_t i = 0; i < n; ++i) {
    auto& indices = best[i];
    if (indices.empty()) continue;
    std::sort(indices.begin(), indices.end(),
              [&](int a, int b) { return pool[a].cost < pool[b].cost; });
    if (static_cast<int>(indices.size()) > k) indices.resize(k);
    for (int ni : indices) {
      const Node node = pool[ni];
      for (const auto& first : SyllablesAt(syll, i, lattice)) {
        auto it = by_first_.find(first);
        if (it == by_first_.end()) continue;
        for (const auto& entry : it->second) {
          if (!MatchesAt(entry, syll, i, lattice)) continue;
          std::size_t to = i + entry.syllables.size();
          pool.push_back({node.cost + entry.cost - UserLexicon::OverlayDelta(overlay, entry.word),
                          ni, &entry});
          best[to].push_back(static_cast<int>(pool.size()) - 1);
        }
      }
    }
  }

  std::vector<SegmentedPath> results;
  std::unordered_set<std::string> seen;
  auto& end = best[n];
  std::sort(end.begin(), end.end(), [&](int a, int b) { return pool[a].cost < pool[b].cost; });
  for (int ni : end) {
    if (static_cast<int>(results.size()) >= k) break;
    SegmentedPath path;
    path.cost = pool[ni].cost;
    int cur = ni;
    while (cur >= 0 && pool[cur].entry) {
      path.words.insert(path.words.begin(), pool[cur].entry->word);
      path.syllables.insert(path.syllables.begin(), pool[cur].entry->syllables.begin(),
                            pool[cur].entry->syllables.end());
      cur = pool[cur].prev;
    }
    if (path.words.empty()) continue;
    std::string text;
    for (const auto& w : path.words) text += w;
    if (seen.count(text)) continue;
    seen.insert(text);
    results.push_back(std::move(path));
  }
  return results;
}

std::vector<DictEntry> Dict::lookup_words(const std::vector<std::string>& syll, int limit,
                                          const SyllableLattice* lattice,
                                          const UserLexicon* overlay) const {
  if (syll.empty()) return {};
  std::vector<DictEntry> hits;
  for (const auto& head : SyllablesAt(syll, 0, lattice)) {
    auto it = by_first_.find(head);
    if (it == by_first_.end()) continue;
    for (const auto& entry : it->second) {
      if (entry.syllables.size() < 2) continue;
      if (!MatchesAt(entry, syll, 0, lattice)) continue;
      hits.push_back(entry);
    }
  }
  const auto effective_cost = [&](const DictEntry& entry) {
    return entry.cost - UserLexicon::OverlayDelta(overlay, entry.word);
  };
  std::sort(hits.begin(), hits.end(), [&](const DictEntry& a, const DictEntry& b) {
    const double ca = effective_cost(a);
    const double cb = effective_cost(b);
    if (ca != cb) return ca < cb;
    return a.syllables.size() > b.syllables.size();
  });
  if (static_cast<int>(hits.size()) > limit) hits.resize(limit);
  return hits;
}

double Dict::syllable_pair_score(const std::string& first, const std::string& second) const {
  auto it = pair_cache_.find(first);
  if (it == pair_cache_.end()) {
    std::unordered_map<std::string, double> index;
    auto eit = by_first_.find(first);
    if (eit != by_first_.end()) {
      for (const auto& entry : eit->second) {
        if (entry.syllables.size() != 2) continue;
        double& prev = index[entry.syllables[1]];
        if (entry.freq > prev) prev = entry.freq;
      }
    }
    it = pair_cache_.emplace(first, std::move(index)).first;
  }
  auto fit = it->second.find(second);
  double freq = fit != it->second.end() ? fit->second : 0;
  return freq > 0 ? std::log10(1 + freq) : 0;
}

double Dict::syllable_score(const std::string& syl) const {
  auto it = syllable_cache_.find(syl);
  if (it != syllable_cache_.end()) return it->second;
  double best = 0;
  auto eit = by_first_.find(syl);
  if (eit != by_first_.end()) {
    for (const auto& entry : eit->second) {
      if (entry.syllables.size() == 1 && entry.freq > best) best = entry.freq;
    }
  }
  double score = best > 0 ? std::log10(1 + best) : 0;
  syllable_cache_.emplace(syl, score);
  return score;
}

}  // namespace llm_ime
