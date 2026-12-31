#pragma once

#include <cstddef>
#include <optional>
#include <string>
#include <vector>

#include "english.h"

namespace llm_ime {

struct MixedSegment {
  enum class Kind { Pinyin, Literal };
  Kind kind = Kind::Pinyin;
  std::string text;
  std::size_t start = 0;
  std::size_t end = 0;
  std::vector<std::string> syllables;  // pinyin segments only (last may be partial)
  bool partial = false;
};

struct MixedSplit {
  enum class Kind { Literal, Mixed };
  Kind kind = Kind::Literal;
  std::string keys;
  std::vector<MixedSegment> segments;
};

// True when the trailing text (after stripping trailing punctuation/space) ends with an
// ASCII letter — runtime/boundary_context.ts endsWithEnglishText().
bool EndsWithEnglishText(const std::string& text);

// High-frequency 2-letter English words that stay English even for a whole 2-letter key.
bool IsShortEnglishWord(const std::string& word);

// Splits keys into English literals and pinyin runs. Returns std::nullopt when the input
// belongs to the normal pinyin pipeline (full pinyin / jianpin / half pinyin / typo).
// Port of apps/server/key_map/pinyin/mixed_input.ts split_mixed_input().
//
// M33 camelCase: when camel_case_english resolves on (std::nullopt consults
// CamelCaseEnglishEnabled()), a key run that mixes upper and lower case and stays within
// [A-Za-z0-9] is returned as one Literal split carrying the exact typed characters
// (getUserName, GetUserName, XMLHttpRequest, myVar2). An all-upper run (XML) is not
// camelCase and keeps the pinyin pipeline. Off = byte-identical to main.
std::optional<MixedSplit> SplitMixedInput(const std::string& keys, const EnglishLexicon& english,
                                          bool english_context,
                                          std::optional<bool> camel_case_english = std::nullopt);

}  // namespace llm_ime