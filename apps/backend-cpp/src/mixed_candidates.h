#pragma once

#include <functional>
#include <string>
#include <vector>

#include "candidates.h"
#include "english.h"
#include "mixed_input.h"
#include "pinyin.h"

namespace llm_ime {

class UserLexicon;

// Port of apps/server/runtime/mixed_candidates.ts buildMixedCandidates(): joins English
// literal runs with per-run pinyin candidates and adds literal / pure-Chinese fallbacks.
struct MixedEnv {
  const Dict& dict;
  const EnglishLexicon& english;
  // Raw candidates for one pinyin run (sorted tiered, no charset conversion).
  std::function<std::vector<Candidate>(const std::string& keys, bool use_model)>
      segment_candidates;
  // Segmentations for a run; no_correct disables autocorrect (pure-Chinese fallback).
  std::function<std::vector<PinyinSegmentation>(const std::string& keys, bool no_correct)>
      segmentations;
  // Frequency overlay for dict sentences / homophone gate / path margin; the n-gram
  // boost happens once at BuildMixedCandidates' exit (tail), never inside generate.
  const UserLexicon* lexicon = nullptr;
  const std::string* tail = nullptr;
};

std::vector<Candidate> BuildMixedCandidates(const std::string& keys, const MixedSplit& split,
                                            const MixedEnv& env);

}  // namespace llm_ime