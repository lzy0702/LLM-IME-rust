#include "user_lexicon.h"

#include <windows.h>

#include <algorithm>
#include <cmath>
#include <cstdio>
#include <cstdlib>
#include <filesystem>
#include <iterator>
#include <unordered_set>
#include <utility>

#include "json.h"
#include "utf8.h"

namespace llm_ime {
namespace {

// Last n UTF-8 characters of s ("" when s holds fewer).
std::string Utf8Suffix(const std::string& s, std::size_t n) {
  const auto chars = Utf8Chars(s);
  if (chars.size() < n) return {};
  std::string out;
  for (std::size_t i = chars.size() - n; i < chars.size(); ++i) out += chars[i];
  return out;
}

std::size_t NgramPairCount(const std::unordered_map<std::string, std::unordered_map<std::string, int>>& ngrams) {
  std::size_t total = 0;
  for (const auto& entry : ngrams) total += entry.second.size();
  return total;
}

// Win32 whole-file IO (avoids iostream/locale overhead on the 360KB worst-case file).
bool ReadFileAll(const std::string& path, std::string& out) {
  const HANDLE h = CreateFileA(path.c_str(), GENERIC_READ, FILE_SHARE_READ | FILE_SHARE_WRITE,
                               nullptr, OPEN_EXISTING, FILE_FLAG_SEQUENTIAL_SCAN, nullptr);
  if (h == INVALID_HANDLE_VALUE) return false;
  const DWORD size = GetFileSize(h, nullptr);
  out.clear();
  if (size != INVALID_FILE_SIZE && size > 0) {
    out.resize(size);
    DWORD read = 0;
    if (!ReadFile(h, out.data(), size, &read, nullptr)) {
      out.clear();
    } else {
      out.resize(read);
    }
  }
  CloseHandle(h);
  return true;
}

bool WriteFileAll(const std::string& path, const std::string& data) {
  const HANDLE h = CreateFileA(path.c_str(), GENERIC_WRITE, 0, nullptr, CREATE_ALWAYS,
                               FILE_FLAG_SEQUENTIAL_SCAN, nullptr);
  if (h == INVALID_HANDLE_VALUE) return false;
  DWORD written = 0;
  const bool ok = WriteFile(h, data.data(), static_cast<DWORD>(data.size()), &written, nullptr) &&
                  written == data.size();
  CloseHandle(h);
  return ok;
}

// json.cpp EscapeString rules (byte-identical; json.h does not export it).
void AppendEscapedJsonString(std::string& out, const std::string& s) {
  out += '"';
  for (unsigned char c : s) {
    switch (c) {
      case '"': out += "\\\""; break;
      case '\\': out += "\\\\"; break;
      case '\b': out += "\\b"; break;
      case '\f': out += "\\f"; break;
      case '\n': out += "\\n"; break;
      case '\r': out += "\\r"; break;
      case '\t': out += "\\t"; break;
      default:
        if (c < 0x20) {
          char buf[8];
          std::snprintf(buf, sizeof(buf), "\\u%04x", c);
          out += buf;
        } else {
          out += static_cast<char>(c);
        }
    }
  }
  out += '"';
}

// Load-side next validation (allocation-free equivalent of NormalizeLearnedWord for
// persisted values: 2-8 chars, ASCII alnum or non-ASCII).
bool ValidLearnedNext(const std::string& s) {
  std::size_t n = 0;
  for (std::size_t i = 0; i < s.size();) {
    const unsigned char c = static_cast<unsigned char>(s[i]);
    const std::size_t len = c >= 0xF0 ? 4 : (c >= 0xE0 ? 3 : (c >= 0xC0 ? 2 : 1));
    if (i + len > s.size()) return false;
    if (len == 1) {
      const bool alnum = (c >= '0' && c <= '9') || (c >= 'a' && c <= 'z') ||
                         (c >= 'A' && c <= 'Z');
      if (!alnum) return false;
    }
    ++n;
    i += len;
  }
  return n >= 2 && n <= 8;
}

// Eviction priority for the learned-word cap: lower count first, then least
// recently used, then byte-smallest word (a deterministic total order).
bool EvictsBefore(int a_count, std::uint64_t a_use, const std::string& a_word, int b_count,
                  std::uint64_t b_use, const std::string& b_word) {
  if (a_count != b_count) return a_count < b_count;
  if (a_use != b_use) return a_use < b_use;
  return a_word < b_word;
}

// Lexicographic comparison of the virtual keys a_ctx + '\x01' + a_next and
// b_ctx + '\x01' + b_next without building either string: the n-gram eviction
// tie-break is defined on the concatenated byte order (spec §4.4.2).
int CompareJoinedKey(const std::string& a_ctx, const std::string& a_next,
                     const std::string& b_ctx, const std::string& b_next) {
  const std::size_t a_len = a_ctx.size() + 1 + a_next.size();
  const std::size_t b_len = b_ctx.size() + 1 + b_next.size();
  const std::size_t common = a_len < b_len ? a_len : b_len;
  const auto byte_at = [](const std::string& ctx, const std::string& next, std::size_t i) {
    if (i < ctx.size()) return static_cast<unsigned char>(ctx[i]);
    if (i == ctx.size()) return static_cast<unsigned char>(0x01);
    return static_cast<unsigned char>(next[i - ctx.size() - 1]);
  };
  for (std::size_t i = 0; i < common; ++i) {
    const unsigned char a = byte_at(a_ctx, a_next, i);
    const unsigned char b = byte_at(b_ctx, b_next, i);
    if (a != b) return a < b ? -1 : 1;
  }
  if (a_len == b_len) return 0;
  return a_len < b_len ? -1 : 1;
}

}  // namespace

UserLexicon::UserLexicon(bool v2_enabled) : v2_enabled_(v2_enabled) {}

std::string NormalizeLearnedWord(const std::string& text) {
  std::size_t a = 0, b = text.size();
  const auto is_space = [](char c) { return c == ' ' || c == '\t' || c == '\r' || c == '\n'; };
  while (a < b && is_space(text[a])) ++a;
  while (b > a && is_space(text[b - 1])) --b;
  const std::string word = text.substr(a, b - a);
  auto chars = Utf8Chars(word);
  if (chars.size() < 2 || chars.size() > 8) return {};
  for (const auto& ch : chars) {
    auto cps = Utf8ToUtf32(ch);
    if (cps.size() != 1) return {};
    const char32_t cp = cps[0];
    const bool ascii_alnum = (cp >= '0' && cp <= '9') || (cp >= 'a' && cp <= 'z') ||
                             (cp >= 'A' && cp <= 'Z');
    const bool non_ascii_letter = cp >= 0x80;
    if (!ascii_alnum && !non_ascii_letter) return {};
  }
  return word;
}

double UserLexicon::StackDelta(int count) {
  if (count <= 0) return 0.0;
  const double ratio = std::log10(1.0 + count) / std::log10(1.0 + kStackCMax);
  return kStackBMax * std::min(1.0, ratio);
}

double UserLexicon::NgramConfidence(int count) {
  return std::min(1.0, std::log10(1.0 + (count > 0 ? count : 0)) / 2.0);
}

double UserLexicon::OverlayDelta(const UserLexicon* overlay, const std::string& word) {
  if (overlay == nullptr || !overlay->v2_enabled_) return 0.0;
  const auto it = overlay->counts_.find(word);
  return it != overlay->counts_.end() ? StackDelta(it->second) : 0.0;
}

std::vector<std::string> UserLexicon::BuildPromptWords(
    const std::unordered_map<std::string, int>& counts, const Dict& dict, std::size_t cap,
    bool filter_static_duplicates) {
  std::vector<std::pair<std::string, int>> sorted(counts.begin(), counts.end());
  std::sort(sorted.begin(), sorted.end(), [](const auto& a, const auto& b) {
    if (a.second != b.second) return a.second > b.second;
    return a.first < b.first;
  });
  std::vector<std::string> out;
  for (const auto& entry : sorted) {
    if (filter_static_duplicates && dict.contains_word(entry.first)) continue;
    out.push_back(entry.first);
    if (out.size() >= cap) break;
  }
  return out;
}

void UserLexicon::AddNgram(const std::string& ctx, const std::string& next) {
  auto& by_next = ngrams_[ctx];
  by_next[next] += 1;
  // Per-ctx cap: only the just-touched context can exceed it. Evict the smallest
  // count, ties by next byte order (spec §4.4.2).
  while (by_next.size() > kNGramMaxPerCtx) {
    auto worst = by_next.end();
    for (auto it = by_next.begin(); it != by_next.end(); ++it) {
      if (worst == by_next.end() || it->second < worst->second ||
          (it->second == worst->second && it->first < worst->first)) {
        worst = it;
      }
    }
    by_next.erase(worst);
  }
  // Global cap: evict the smallest count, ties by ctx\x01next byte order. Count
  // once and decrement per eviction; compare keys through CompareJoinedKey so no
  // temporary concatenated key is allocated.
  std::size_t total = NgramPairCount(ngrams_);
  while (total > kNGramMaxPairs) {
    auto worst_ctx = ngrams_.end();
    auto worst_it = ngrams_.begin()->second.begin();
    int worst_count = 0;
    for (auto entry = ngrams_.begin(); entry != ngrams_.end(); ++entry) {
      for (auto pair = entry->second.begin(); pair != entry->second.end(); ++pair) {
        if (worst_ctx == ngrams_.end() || pair->second < worst_count ||
            (pair->second == worst_count &&
             CompareJoinedKey(entry->first, pair->first, worst_ctx->first, worst_it->first) <
                 0)) {
          worst_count = pair->second;
          worst_ctx = entry;
          worst_it = pair;
        }
      }
    }
    if (worst_ctx == ngrams_.end()) return;  // defensive: no pair to evict
    worst_ctx->second.erase(worst_it);
    --total;
    // Empty outer keys would grow unboundedly with learned history and shadow the
    // 3->2->1 fallback on the query side (R1 P1-2).
    if (worst_ctx->second.empty()) ngrams_.erase(worst_ctx);
  }
}

bool UserLexicon::ObserveCommit(const std::string& tail_before, const std::string& text,
                               const CharIndex& ci) {
  const std::string word = NormalizeLearnedWord(text);
  if (word.empty()) return false;
  // Compute the readings once: the gate and the index cache share them.
  std::vector<std::vector<std::string>> readings = ci.trans(word);
  if (readings.size() <= 1) return false;
  LearnWord(word, std::move(readings));
  if (v2_enabled_) {
    const auto chars = Utf8Chars(tail_before);
    for (std::size_t s = 1; s <= kNGramMaxCtxChars && s <= chars.size(); ++s) {
      AddNgram(Utf8Suffix(tail_before, s), word);
    }
  }
  return true;
}

void UserLexicon::LearnWord(const std::string& word,
                            std::vector<std::vector<std::string>> readings) {
  ++use_clock_;
  // Make room before inserting: with a full store whose entries all have
  // count >= 2, inserting first would make the fresh count-1 word the immediate
  // eviction victim and the learn a no-op.
  if (counts_.find(word) == counts_.end()) {
    while (counts_.size() >= kMaxWordCount) EvictOneWord();
  }
  counts_[word] += 1;
  last_use_[word] = use_clock_;
  if (!index_dirty_) {
    auto it = word_meta_.find(word);
    if (it == word_meta_.end()) {
      WordMeta meta;
      meta.order = next_index_order_++;
      meta.readings = std::move(readings);
      AddToFirstSyllableIndex(word, meta.readings);
      word_meta_.emplace(word, std::move(meta));
    }
  }
  if (counts_.size() > kMaxWordCount) EvictOneWord();
}

void UserLexicon::EvictOneWord() {
  if (counts_.empty()) return;
  auto worst = counts_.begin();
  for (auto it = std::next(counts_.begin()); it != counts_.end(); ++it) {
    if (EvictsBefore(it->second, LastUse(it->first), it->first, worst->second,
                     LastUse(worst->first), worst->first)) {
      worst = it;
    }
  }
  const std::string word = worst->first;
  counts_.erase(worst);
  last_use_.erase(word);
  if (!index_dirty_) RemoveWordFromIndex(word);
}

void UserLexicon::TrimWordCountsToCap() {
  if (counts_.size() <= kMaxWordCount) return;
  struct Ranked {
    int count;
    std::uint64_t use;
    const std::string* word;
  };
  std::vector<Ranked> ranked;
  ranked.reserve(counts_.size());
  for (const auto& entry : counts_) {
    ranked.push_back({entry.second, LastUse(entry.first), &entry.first});
  }
  const std::size_t excess = counts_.size() - kMaxWordCount;
  std::nth_element(ranked.begin(), ranked.begin() + static_cast<std::ptrdiff_t>(excess),
                   ranked.end(), [](const Ranked& a, const Ranked& b) {
                     return EvictsBefore(a.count, a.use, *a.word, b.count, b.use, *b.word);
                   });
  for (std::size_t i = 0; i < excess; ++i) {
    // Copy the key first: counts_.erase destroys the node ranked[i].word points
    // into, so reusing it for last_use_.erase would be a use-after-free.
    const std::string word = *ranked[i].word;
    counts_.erase(word);
    last_use_.erase(word);
  }
  index_dirty_ = true;  // stale entries may remain in the caches until rebuild
}

std::uint64_t UserLexicon::LastUse(const std::string& word) const {
  const auto it = last_use_.find(word);
  return it == last_use_.end() ? 0 : it->second;
}

void UserLexicon::AddToFirstSyllableIndex(
    const std::string& word, const std::vector<std::vector<std::string>>& readings) const {
  if (readings.empty()) return;
  // Every reading of the first character can satisfy the legacy matcher, so the
  // word is filed under each of them.
  for (const auto& reading : readings.front()) by_first_syllable_[reading].push_back(word);
}

void UserLexicon::RemoveWordFromIndex(const std::string& word) const {
  const auto meta = word_meta_.find(word);
  if (meta == word_meta_.end()) return;
  if (!meta->second.readings.empty()) {
    for (const auto& reading : meta->second.readings.front()) {
      const auto bucket = by_first_syllable_.find(reading);
      if (bucket == by_first_syllable_.end()) continue;
      auto& words = bucket->second;
      words.erase(std::remove(words.begin(), words.end(), word), words.end());
      if (words.empty()) by_first_syllable_.erase(bucket);
    }
  }
  word_meta_.erase(meta);
}

void UserLexicon::EnsureIndex(const CharIndex& ci) const {
  if (!index_dirty_) return;
  // Rebuild into locals and publish only on success: if ci.trans (or an
  // allocation) throws, index_dirty_ stays set and the next lookup retries
  // instead of serving a half-built index as clean.
  std::unordered_map<std::string, WordMeta> word_meta;
  std::unordered_map<std::string, std::vector<std::string>> by_first_syllable;
  std::uint64_t order = 0;
  word_meta.reserve(counts_.size());
  for (const auto& entry : counts_) {
    WordMeta meta;
    meta.order = order++;
    meta.readings = ci.trans(entry.first);
    if (!meta.readings.empty()) {
      for (const auto& reading : meta.readings.front()) {
        by_first_syllable[reading].push_back(entry.first);
      }
    }
    word_meta.emplace(entry.first, std::move(meta));
  }
  word_meta_ = std::move(word_meta);
  by_first_syllable_ = std::move(by_first_syllable);
  next_index_order_ = order;
  index_dirty_ = false;
}

std::vector<UserLexicon::UserWordHit> UserLexicon::LookupByFirstSyllable(
    const CharIndex& ci, const std::vector<std::string>& first_syllables) const {
  EnsureIndex(ci);
  std::vector<UserWordHit> hits;
  if (first_syllables.empty()) return hits;
  std::unordered_set<std::string> seen;
  for (const auto& syllable : first_syllables) {
    const auto bucket = by_first_syllable_.find(syllable);
    if (bucket == by_first_syllable_.end()) continue;
    for (const auto& word : bucket->second) {
      if (!seen.insert(word).second) continue;
      const auto meta = word_meta_.find(word);
      const auto count = counts_.find(word);
      if (meta == word_meta_.end() || count == counts_.end()) continue;
      hits.push_back({&count->first, count->second, &meta->second.readings});
    }
  }
  // Legacy scan order is counts_ iteration order, captured as WordMeta::order.
  std::sort(hits.begin(), hits.end(), [this](const UserWordHit& a, const UserWordHit& b) {
    return word_meta_.at(*a.word).order < word_meta_.at(*b.word).order;
  });
  return hits;
}

void UserLexicon::ApplyNgramBoost(std::vector<Candidate>& cands, const std::string& tail) const {
  if (!v2_enabled_ || tail.empty()) return;
  const auto chars = Utf8Chars(tail);
  for (std::size_t s = kNGramMaxCtxChars; s >= 1; --s) {
    if (chars.size() < s) continue;
    const std::string ctx = Utf8Suffix(tail, s);
    const auto ctx_it = ngrams_.find(ctx);
    if (ctx_it == ngrams_.end() || ctx_it->second.empty()) continue;  // empty = miss
    for (auto& cand : cands) {
      const auto next_it = ctx_it->second.find(cand.word);
      if (next_it != ctx_it->second.end() && next_it->second > 0) {
        cand.score *= 1.0 + kNGramBNG * NgramConfidence(next_it->second);
      }
    }
    return;  // Longest hit wins: no cross-length summation.
  }
}

bool UserLexicon::Load(const std::string& path, const CharIndex* ci) {
  counts_.clear();
  ngrams_.clear();
  last_use_.clear();
  index_dirty_ = true;
  std::string buffer;
  if (!ReadFileAll(path, buffer)) return false;
  try {
    const MsgValue root = ParseJson(buffer);
    const MsgValue* words = root.Find("words");
    if (words != nullptr && words->type == MsgValue::Type::Array) {
      for (const auto& item : words->items) {
        if (item.type != MsgValue::Type::Map) continue;
        const MsgValue* word = item.Find("word");
        const MsgValue* count = item.Find("count");
        if (word == nullptr || word->type != MsgValue::Type::String) continue;
        const std::string normalized = NormalizeLearnedWord(word->text);
        if (normalized.empty()) continue;
        int value = 0;
        if (count != nullptr && count->type == MsgValue::Type::UInt) {
          value = static_cast<int>(count->unsigned_value);
        } else if (count != nullptr && count->type == MsgValue::Type::Int) {
          value = static_cast<int>(count->signed_value);
        }
        if (value < 0) continue;
        counts_[normalized] = value;
      }
    }
    // M32: "freqs" holds count-only entries for words present in the static
    // dictionary (word as map key; the text duplicates ms_dict.tsv). Same
    // whole-section rule as n-grams: a type-mismatched section or any illegal
    // entry (key not a valid learned word, non-integer or negative count) drops
    // the section; words survive. A word in both sections -> freqs wins.
    const MsgValue* freqs = root.Find("freqs");
    if (freqs != nullptr) {
      std::unordered_map<std::string, int> freq_counts;
      bool section_ok = freqs->type == MsgValue::Type::Map;
      if (section_ok) {
        for (const auto& member : freqs->members) {
          if (!ValidLearnedNext(member.first)) {
            section_ok = false;
            break;
          }
          int value = 0;
          if (member.second.type == MsgValue::Type::UInt) {
            value = static_cast<int>(member.second.unsigned_value);
          } else if (member.second.type == MsgValue::Type::Int) {
            value = static_cast<int>(member.second.signed_value);
          } else {
            section_ok = false;
            break;
          }
          if (value < 0) {
            section_ok = false;
            break;
          }
          freq_counts[member.first] = value;
        }
      }
      if (section_ok) {
        for (const auto& entry : freq_counts) counts_[entry.first] = entry.second;
      }
    }
    const MsgValue* ngrams = root.Find("ngrams");
    if (ngrams != nullptr && ngrams->type == MsgValue::Type::Array) {
      // Spec §4.6/T5d (R1 P2-4): a type-mismatched section OR any illegal entry drops
      // the whole n-gram section (words survive); no per-entry salvage.
      bool section_ok = true;
      for (const auto& item : ngrams->items) {
        if (item.type != MsgValue::Type::Map) {
          section_ok = false;
          break;
        }
        const MsgValue* ctx = item.Find("ctx");
        const MsgValue* next = item.Find("next");
        const MsgValue* count = item.Find("count");
        if (ctx == nullptr || ctx->type != MsgValue::Type::String || ctx->text.empty()) {
          section_ok = false;
          break;
        }
        if (Utf8Length(ctx->text) > kNGramMaxCtxChars) {
          section_ok = false;
          break;
        }
        if (next == nullptr || next->type != MsgValue::Type::String) {
          section_ok = false;
          break;
        }
        if (!ValidLearnedNext(next->text)) {
          section_ok = false;
          break;
        }
        int value = 0;
        if (count != nullptr && count->type == MsgValue::Type::UInt) {
          value = static_cast<int>(count->unsigned_value);
        } else if (count != nullptr && count->type == MsgValue::Type::Int) {
          value = static_cast<int>(count->signed_value);
        }
        if (value < 0) {
          section_ok = false;
          break;
        }
        ngrams_[ctx->text][next->text] = value;
      }
      if (!section_ok) ngrams_.clear();
      // Deterministic per-ctx cap on load (same rule as AddNgram: smallest count,
      // ties by next byte order).
      for (auto& entry : ngrams_) {
        auto& by_next = entry.second;
        while (by_next.size() > kNGramMaxPerCtx) {
          auto worst = by_next.end();
          for (auto it = by_next.begin(); it != by_next.end(); ++it) {
            if (worst == by_next.end() || it->second < worst->second ||
                (it->second == worst->second && it->first < worst->first)) {
              worst = it;
            }
          }
          by_next.erase(worst);
        }
      }
      // Load trim (spec §4.7): only when the entry count exceeds the cap — sort by
      // (count desc, key asc) and keep the top kNGramMaxPairs.
      if (NgramPairCount(ngrams_) > kNGramMaxPairs) {
        std::vector<std::pair<std::pair<std::string, std::string>, int>> pairs;
        for (const auto& entry : ngrams_) {
          for (const auto& pair : entry.second) pairs.push_back({{entry.first, pair.first}, pair.second});
        }
        std::sort(pairs.begin(), pairs.end(), [](const auto& a, const auto& b) {
          if (a.second != b.second) return a.second > b.second;
          return a.first < b.first;
        });
        pairs.resize(kNGramMaxPairs);
        ngrams_.clear();
        for (const auto& pair : pairs) ngrams_[pair.first.first][pair.first.second] = pair.second;
      }
    }
  } catch (const std::exception& e) {
    std::fprintf(stderr, "user_lexicon: cannot read %s (%s)\n", path.c_str(), e.what());
  }
  // Cap applies to loaded files too (JSON round trip compatible: excess entries
  // are simply dropped from memory and disappear on the next Persist).
  TrimWordCountsToCap();
  // Eager index build when the caller has the CharIndex (Backend); otherwise the
  // first lookup builds it.
  if (ci != nullptr) EnsureIndex(*ci);
  return true;
}

UserLexicon::PersistSnapshot UserLexicon::TakeSnapshot() const {
  PersistSnapshot snapshot;
  snapshot.v2_enabled = v2_enabled_;
  snapshot.counts = counts_;
  snapshot.ngrams = ngrams_;
  return snapshot;
}

std::string UserLexicon::Serialize(const Dict* static_dict) const {
  PersistSnapshot snapshot = TakeSnapshot();
  if (snapshot.v2_enabled && static_dict != nullptr) {
    for (const auto& entry : snapshot.counts) {
      if (static_dict->contains_word(entry.first)) snapshot.static_words.insert(entry.first);
    }
  }
  return SerializeSnapshot(snapshot);
}

std::string UserLexicon::SerializeSnapshot(const PersistSnapshot& snapshot) {
  std::vector<std::pair<std::string, int>> sorted_words(snapshot.counts.begin(),
                                                       snapshot.counts.end());
  std::sort(sorted_words.begin(), sorted_words.end());
  // M32 dedupe (V2=1 only): words present in the static dictionary persist as
  // count-only entries in "freqs" (word as map key, no duplicate
  // {"word","count"} text entry); words absent from the dictionary - and every
  // V2=0 write - keep the words-array format. Both sections stay word-ascending
  // (deterministic, spec §4.5). An empty static_words set means no dedupe.
  const bool dedupe =
      snapshot.v2_enabled && !sorted_words.empty() && !snapshot.static_words.empty();
  std::vector<std::pair<std::string, int>> words_out;
  std::vector<std::pair<std::string, int>> freqs_out;
  for (const auto& entry : sorted_words) {
    if (dedupe && snapshot.static_words.count(entry.first) > 0) freqs_out.push_back(entry);
    else words_out.push_back(entry);
  }
  std::vector<std::pair<std::pair<std::string, std::string>, int>> pairs;
  for (const auto& entry : snapshot.ngrams) {
    for (const auto& pair : entry.second) pairs.push_back({{entry.first, pair.first}, pair.second});
  }
  std::sort(pairs.begin(), pairs.end(),
            [](const auto& a, const auto& b) { return a.first < b.first; });
  // Byte-identical to SerializeJson of the equivalent MsgValue tree (version, words,
  // freqs, ngrams; word/count and ctx/next/count member order; json.cpp escape rules;
  // freqs omitted when empty so the V2=0 / all-non-dict shape stays byte-identical
  // to the pre-M32 file).
  std::string json;
  json.reserve(128 + words_out.size() * 80 + freqs_out.size() * 48 + pairs.size() * 112);
  json += "{\"version\":2,\"words\":[";
  for (std::size_t i = 0; i < words_out.size(); ++i) {
    if (i) json += ',';
    json += "{\"word\":";
    AppendEscapedJsonString(json, words_out[i].first);
    json += ",\"count\":";
    json += std::to_string(words_out[i].second);
    json += '}';
  }
  json += ']';
  if (!freqs_out.empty()) {
    json += ",\"freqs\":{";
    for (std::size_t i = 0; i < freqs_out.size(); ++i) {
      if (i) json += ',';
      AppendEscapedJsonString(json, freqs_out[i].first);
      json += ':';
      json += std::to_string(freqs_out[i].second);
    }
    json += '}';
  }
  json += ",\"ngrams\":[";
  for (std::size_t i = 0; i < pairs.size(); ++i) {
    if (i) json += ',';
    json += "{\"ctx\":";
    AppendEscapedJsonString(json, pairs[i].first.first);
    json += ",\"next\":";
    AppendEscapedJsonString(json, pairs[i].first.second);
    json += ",\"count\":";
    json += std::to_string(pairs[i].second);
    json += '}';
  }
  json += "]}";
  json += "\n";
  return json;
}

bool UserLexicon::WriteAtomic(const std::string& path, const std::string& data) {
  if (path.empty()) return false;
  try {
    const std::filesystem::path target(path);
    if (target.has_parent_path()) std::filesystem::create_directories(target.parent_path());
    const std::string tmp = path + ".tmp";
    if (!WriteFileAll(tmp, data)) return false;
    std::error_code ec;
    std::filesystem::rename(tmp, target, ec);
    return !ec;
  } catch (const std::exception& e) {
    std::fprintf(stderr, "user_lexicon: cannot save %s (%s)\n", path.c_str(), e.what());
    return false;
  }
}

bool UserLexicon::Persist(const std::string& path, const Dict* static_dict) const {
  if (path.empty()) return false;
  // The old content-identical read-back is gone: this runs right after a change,
  // so the read could never match and only added a full-file read per persist.
  return WriteAtomic(path, Serialize(static_dict));
}

}  // namespace llm_ime