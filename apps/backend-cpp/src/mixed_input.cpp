#include "mixed_input.h"

#include <algorithm>
#include <array>
#include <cctype>
#include <memory>
#include <unordered_set>

#include "pinyin.h"
#include "settings.h"
#include "utf8.h"

namespace llm_ime {
namespace {

constexpr double kPinyinLetter = 1.0;
constexpr double kPartialLetter = 0.6;
constexpr double kLiteralLetter = 0.45;
constexpr double kLiteralWordBonus = 3.0;
constexpr double kLiteralShortWordBonus = 1.0;
constexpr double kLiteralShortTerminalWordBonus = 2.5;
constexpr double kLiteralPrefixBonus = 0.3;
constexpr double kLiteralUnknownPenalty = 1.2;
constexpr double kBoundaryPenalty = 1.5;
constexpr double kStolenLetterPenalty = 2.0;
constexpr std::size_t kMinKnownNonterminalLen = 3;
constexpr std::size_t kMinUnknownNonterminalLen = 4;
constexpr std::size_t kMinTerminalLen = 2;

const std::unordered_set<std::string>& ShortEnglishWords() {
  static const std::unordered_set<std::string> kWords = {
      "am", "an", "as", "at", "be", "by", "do", "go", "he", "hi", "id", "if", "in", "is",
      "it", "me", "my", "no", "of", "ok", "on", "or", "pc", "so", "to", "tv", "ui", "up",
      "us", "we"};
  return kWords;
}

struct Node {
  double score = 0;
  const Node* prev = nullptr;
  std::size_t start = 0;
  std::size_t end = 0;
  std::string text;
  std::vector<std::string> syllables;
  bool partial = false;
  int seg_count = 0;
  int pinyin_letters = 0;
  int run_letters = 0;
  bool run_from_start = false;
};

const Node* Better(const Node* a, const Node* b) {
  if (a == nullptr) return b;
  constexpr double kEps = 1e-9;
  if (b->score > a->score + kEps) return b;
  if (b->score < a->score - kEps) return a;
  if (b->pinyin_letters != a->pinyin_letters) {
    return b->pinyin_letters > a->pinyin_letters ? b : a;
  }
  if (b->seg_count != a->seg_count) return b->seg_count < a->seg_count ? b : a;
  return a;
}

bool LooksEnglish(const std::string& word) {
  if (word.size() < 4 || word.size() > 32) return false;
  bool vowel = false;
  int consonant_run = 0;
  for (char c : word) {
    const bool is_vowel = c == 'a' || c == 'e' || c == 'i' || c == 'o' || c == 'u' || c == 'y';
    if (is_vowel) {
      vowel = true;
      consonant_run = 0;
    } else {
      if (++consonant_run >= 5) return false;
    }
  }
  if (!vowel) return false;
  return !IsPinyinCorrectable(word);
}

std::optional<double> LiteralScore(const std::string& word, const EnglishLexicon& english,
                                   bool terminal, bool whole_input, bool english_context) {
  if (word.size() < 2) return std::nullopt;
  if (IsFullPinyin(word)) return std::nullopt;
  if (english.contains(word)) {
    if (word.size() <= 2 && whole_input && !english_context &&
        ShortEnglishWords().count(word) == 0) {
      return std::nullopt;
    }
    const double bonus = word.size() <= 2
                             ? (terminal ? kLiteralShortTerminalWordBonus
                                         : kLiteralShortWordBonus)
                             : kLiteralWordBonus;
    return static_cast<double>(word.size()) * kLiteralLetter + bonus;
  }
  if (word.size() >= 3 && english.has_prefix(word)) {
    return static_cast<double>(word.size()) * kLiteralLetter + kLiteralPrefixBonus;
  }
  if (!LooksEnglish(word)) return std::nullopt;
  return static_cast<double>(word.size()) * kLiteralLetter - kLiteralUnknownPenalty;
}

std::vector<bool> PinyinStartPositions(const std::string& keys) {
  const std::size_t n = keys.size();
  const std::size_t max_len = MaxPinyinSyllableLen();
  std::vector<bool> ok(n + 1, false);
  ok[n] = true;
  for (std::size_t i = 0; i < n; ++i) {
    bool full = false;
    for (std::size_t len = 1; len <= max_len && i + len <= n; ++len) {
      if (IsPinyinSyllable(keys.substr(i, len))) {
        full = true;
        break;
      }
    }
    ok[i] = full || IsPinyinPrefix(keys.substr(i));
  }
  return ok;
}

std::vector<MixedSegment> NodesToSegments(const std::vector<const Node*>& nodes,
                                          const std::string& keys) {
  std::vector<MixedSegment> segments;
  for (const Node* node : nodes) {
    if (!node->syllables.empty()) {
      if (!segments.empty()) {
        MixedSegment& last = segments.back();
        if (last.kind == MixedSegment::Kind::Pinyin && last.end == node->start) {
          last.syllables.insert(last.syllables.end(), node->syllables.begin(),
                                node->syllables.end());
          last.text += node->text;
          last.end = node->end;
          last.partial = node->partial;
          continue;
        }
      }
      MixedSegment seg;
      seg.kind = MixedSegment::Kind::Pinyin;
      seg.text = keys.substr(node->start, node->end - node->start);
      seg.start = node->start;
      seg.end = node->end;
      seg.syllables = node->syllables;
      seg.partial = node->partial;
      segments.push_back(std::move(seg));
      continue;
    }
    MixedSegment seg;
    seg.kind = MixedSegment::Kind::Literal;
    seg.text = keys.substr(node->start, node->end - node->start);
    seg.start = node->start;
    seg.end = node->end;
    segments.push_back(std::move(seg));
  }
  return segments;
}

}  // namespace

bool EndsWithEnglishText(const std::string& text) {
  // Trailing whitespace / (ASCII + CJK) punctuation is stripped before the check.
  auto chars = Utf8Chars(text);
  while (!chars.empty()) {
    const std::string& ch = chars.back();
    const unsigned char c = static_cast<unsigned char>(ch[0]);
    const bool ascii_ws = ch.size() == 1 && std::isspace(c) != 0;
    const bool ascii_punct =
        ch.size() == 1 && std::string(".,;:!?…·\"'“”‘’)]}").find(ch[0]) != std::string::npos;
    const bool cjk_punct =
        ch.size() > 1 && (ch == "，" || ch == "。" || ch == "、" || ch == "；" || ch == "：" ||
                          ch == "！" || ch == "？" || ch == "…" || ch == "·" || ch == "”" ||
                          ch == "’" || ch == "）" || ch == "】" || ch == "》" || ch == "」" ||
                          ch == "』");
    if (!ascii_ws && !ascii_punct && !cjk_punct) break;
    chars.pop_back();
  }
  if (chars.empty()) return false;
  const std::string& last = chars.back();
  return last.size() == 1 &&
         ((last[0] >= 'a' && last[0] <= 'z') || (last[0] >= 'A' && last[0] <= 'Z'));
}

bool IsShortEnglishWord(const std::string& word) {
  return ShortEnglishWords().count(word) > 0;
}

std::optional<MixedSplit> SplitMixedInput(const std::string& keys, const EnglishLexicon& english,
                                          bool english_context,
                                          std::optional<bool> camel_case_english) {
  if (keys.empty() || keys.size() < 2) return std::nullopt;
  // M33 camelCase: a run that mixes upper and lower case and stays within [A-Za-z0-9]
  // is one English literal carrying the exact typed characters. Off (or no upper case)
  // falls through to the lowercase-only pipeline below, byte-identical to main.
  const bool camel = camel_case_english.value_or(CamelCaseEnglishEnabled());
  bool has_upper = false;
  bool has_lower = false;
  if (camel) {
    for (char c : keys) {
      if (c >= 'A' && c <= 'Z') has_upper = true;
      else if (c >= 'a' && c <= 'z') has_lower = true;
    }
  }
  if (camel && has_upper && has_lower) {
    for (char c : keys) {
      const bool alnum = (c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') ||
                         (c >= '0' && c <= '9');
      if (!alnum) return std::nullopt;
    }
    MixedSplit split;
    split.kind = MixedSplit::Kind::Literal;
    split.keys = keys;
    MixedSegment seg;
    seg.kind = MixedSegment::Kind::Literal;
    seg.text = keys;
    seg.start = 0;
    seg.end = keys.size();
    split.segments.push_back(std::move(seg));
    return split;
  }
  for (char c : keys) {
    if (c < 'a' || c > 'z') return std::nullopt;
  }
  const std::size_t n = keys.size();
  if (IsFullPinyin(keys)) return std::nullopt;

  // A long prefix of an English word (powershel) is English outright.
  if (n >= 6 && !english.contains(keys) && english.has_prefix(keys)) {
    MixedSplit split;
    split.kind = MixedSplit::Kind::Literal;
    split.keys = keys;
    MixedSegment seg;
    seg.kind = MixedSegment::Kind::Literal;
    seg.text = keys;
    seg.start = 0;
    seg.end = n;
    split.segments.push_back(std::move(seg));
    return split;
  }

  const std::size_t max_len = MaxPinyinSyllableLen();
  const std::vector<bool> pinyin_start = PinyinStartPositions(keys);
  std::vector<std::array<const Node*, 2>> best(n + 1, {nullptr, nullptr});
  std::vector<std::unique_ptr<Node>> arena;
  arena.reserve(n * 16);

  auto push = [&](std::size_t at, int kind, Node node) {
    arena.push_back(std::make_unique<Node>(std::move(node)));
    const Node* candidate = arena.back().get();
    best[at][kind] = Better(best[at][kind], candidate);
  };

  for (std::size_t len = 1; len <= max_len && len <= n; ++len) {
    const std::string syl = keys.substr(0, len);
    if (!IsPinyinSyllable(syl)) continue;
    Node node;
    node.score = static_cast<double>(len) * kPinyinLetter;
    node.start = 0;
    node.end = len;
    node.text = syl;
    node.syllables = {syl};
    node.seg_count = 1;
    node.pinyin_letters = static_cast<int>(len);
    node.run_letters = static_cast<int>(len);
    node.run_from_start = true;
    push(len, 0, std::move(node));
  }
  for (std::size_t len = 2; len <= n; ++len) {
    if (!pinyin_start[len]) continue;
    const std::string word = keys.substr(0, len);
    const auto score = LiteralScore(word, english, len == n, len == n, english_context);
    if (!score) continue;
    Node node;
    node.score = *score;
    node.start = 0;
    node.end = len;
    node.text = word;
    node.seg_count = 1;
    push(len, 1, std::move(node));
  }
  if (n <= max_len && IsPinyinPrefix(keys)) {
    Node node;
    node.score = static_cast<double>(n) * kPartialLetter;
    node.start = 0;
    node.end = n;
    node.text = keys;
    node.syllables = {keys};
    node.partial = true;
    node.seg_count = 1;
    node.run_from_start = true;
    push(n, 0, std::move(node));
  }

  for (std::size_t i = 1; i < n; ++i) {
    for (int kind = 0; kind < 2; ++kind) {
      const Node* cur = best[i][kind];
      if (cur == nullptr) continue;
      const double boundary = kind == 1 ? kBoundaryPenalty : 0.0;

      for (std::size_t len = 1; len <= max_len && i + len <= n; ++len) {
        const std::string syl = keys.substr(i, len);
        if (!IsPinyinSyllable(syl)) continue;
        Node node;
        node.score = cur->score + static_cast<double>(len) * kPinyinLetter - boundary;
        node.prev = cur;
        node.start = i;
        node.end = i + len;
        node.text = syl;
        node.syllables = {syl};
        node.seg_count = cur->seg_count + (kind == 1 ? 1 : 0);
        node.pinyin_letters = cur->pinyin_letters + static_cast<int>(len);
        node.run_letters = kind == 0 ? cur->run_letters + static_cast<int>(len)
                                     : static_cast<int>(len);
        node.run_from_start = kind == 0 ? cur->run_from_start : false;
        push(i + len, 0, std::move(node));
      }

      if (kind == 0 && (cur->run_from_start || cur->run_letters >= 4)) {
        for (std::size_t j = i + 2; j <= n; ++j) {
          if (!pinyin_start[j]) continue;
          const std::string word = keys.substr(i, j - i);
          const auto score = LiteralScore(word, english, j == n, false, english_context);
          if (!score) continue;
          const std::size_t min_len =
              j == n ? kMinTerminalLen
                     : (english.contains(word) ? kMinKnownNonterminalLen
                                               : kMinUnknownNonterminalLen);
          if (j - i < min_len) continue;
          const std::string stolen_try = cur->text + word[0];
          const double stolen = IsPinyinSyllable(stolen_try) ? kStolenLetterPenalty : 0.0;
          Node node;
          node.score = cur->score + *score - kBoundaryPenalty - stolen;
          node.prev = cur;
          node.start = i;
          node.end = j;
          node.text = word;
          node.seg_count = cur->seg_count + 1;
          node.pinyin_letters = cur->pinyin_letters;
          push(j, 1, std::move(node));
        }
      }

      const std::string rest = keys.substr(i);
      if (rest.size() <= max_len && IsPinyinPrefix(rest)) {
        Node node;
        node.score = cur->score + static_cast<double>(rest.size()) * kPartialLetter - boundary;
        node.prev = cur;
        node.start = i;
        node.end = n;
        node.text = rest;
        node.syllables = {rest};
        node.partial = true;
        node.seg_count = cur->seg_count + (kind == 1 ? 1 : 0);
        node.pinyin_letters = cur->pinyin_letters;
        node.run_letters = (kind == 0 ? cur->run_letters : 0) + static_cast<int>(rest.size());
        node.run_from_start = kind == 0 ? cur->run_from_start : false;
        push(n, 0, std::move(node));
      }
    }
  }

  const Node* end_pinyin = best[n][0];
  const Node* end_literal = best[n][1];
  const Node* end_node = end_pinyin == nullptr
                             ? end_literal
                             : (end_literal == nullptr ? end_pinyin
                                                       : Better(end_pinyin, end_literal));
  if (end_node == nullptr) return std::nullopt;

  std::vector<const Node*> nodes;
  for (const Node* node = end_node; node != nullptr; node = node->prev) nodes.push_back(node);
  if (nodes.empty() || nodes.back()->start != 0) return std::nullopt;
  std::reverse(nodes.begin(), nodes.end());
  bool has_literal_node = false;
  for (const Node* node : nodes) {
    if (node->syllables.empty()) has_literal_node = true;
  }
  if (!has_literal_node) return std::nullopt;

  std::vector<MixedSegment> segments = NodesToSegments(nodes, keys);
  bool has_literal = false;
  bool has_pinyin = false;
  for (const auto& seg : segments) {
    if (seg.kind == MixedSegment::Kind::Literal) has_literal = true;
    else has_pinyin = true;
  }
  if (!has_literal) return std::nullopt;

  MixedSplit split;
  split.kind = has_pinyin ? MixedSplit::Kind::Mixed : MixedSplit::Kind::Literal;
  split.keys = keys;
  split.segments = std::move(segments);
  return split;
}

}  // namespace llm_ime