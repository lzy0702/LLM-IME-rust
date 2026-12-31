#pragma once

#include <cstddef>
#include <functional>
#include <string>
#include <unordered_map>
#include <vector>

#include "char_index.h"
#include "dict.h"
#include "model_index.h"
#include "pinyin.h"

namespace llm_ime {

class UserLexicon;

struct Candidate {
  std::string word;
  std::size_t consumed_keys = 0;
  double score = 0;
  std::vector<std::string> pinyin;      // matched syllables (ind)
  std::vector<std::string> remainkeys;  // remaining syllables (ind)
  std::string preedit;
  double model_prob = -1;  // -1 = dictionary candidate (no model probability)
  bool model_sentence = false;
};

// Long-sentence completion result: the seed token text plus every token decoded after it,
// the input groups those tokens covered, and the accumulated model probability.
struct SentenceCompletion {
  std::string word;
  std::vector<ZiIndAndKey> matched;  // seed groups followed by the completion groups
  double prob = 0;                   // product of the token probabilities
};

// Decodes the rest of the pinyin after `seed` and returns one completed sentence. The
// implementation (Backend) owns the KV state and must restore it before returning.
using SentenceCompleter =
    std::function<bool(const ModelIndex::Match& seed, const ZiIndL& rest, SentenceCompletion* out)>;

// Candidate generation core (reference engine singleCi).
class CandidateEngine {
 public:
  CandidateEngine(const Dict& dict, const CharIndex& ci, const ModelIndex* model)
      : dict_(dict), ci_(ci), model_(model) {}

  // last_result: full-vocab next-token probabilities (nullptr = dictionary-only).
  // completer: optional long-sentence completion (model sentence candidate).
  // lexicon: user-word store (score floor + frequency overlay; V2-gated internally).
  // tail: committed tail for the n-gram boost (pure-Chinese sole boost owner; the mixed
  // path leaves it null and boosts once at BuildMixedCandidates' exit).
  std::vector<Candidate> generate(const std::string& keys, const PinyinOptions& op,
                                  const std::vector<float>* last_result,
                                  const SentenceCompleter* completer = nullptr,
                                  const UserLexicon* lexicon = nullptr,
                                  const std::string* tail = nullptr) const;

 private:
  const Dict& dict_;
  const CharIndex& ci_;
  const ModelIndex* model_;
};

// Learned-user-word score curve (see candidates.cpp for the band/tier rationale).
double UserWordScore(int count, bool static_word, bool v2_enabled);

// Dictionary K-best margin for a syllable run (2nd best - best; +inf when unavailable).
// overlay: frequency-weighted DP costs (spec §4.3 single caliber).
double DictPathMargin(const Dict& dict, const std::vector<std::string>& syllables,
                      const UserLexicon* overlay = nullptr);

// Homophone override gate. Mutates scores only; returns true when a candidate was promoted
// (callers re-sort). allow_word_level=true is the mixed-input path. The promoted score is
// 1 + kNGramBNG when the overlay is V2-enabled (promote-to-front above any single boosted
// competitor) and the legacy 1.0 otherwise (spec §4.4.3, R3-1).
bool PromoteHomophone(const Dict& dict, const std::vector<std::string>& syllables,
                      const std::string& dict_word, std::vector<Candidate>& candidates,
                      bool allow_word_level, const UserLexicon* overlay = nullptr);

}  // namespace llm_ime