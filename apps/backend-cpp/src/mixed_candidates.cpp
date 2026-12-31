#include "mixed_candidates.h"

#include <algorithm>
#include <functional>
#include <optional>
#include <unordered_map>

#include "user_lexicon.h"

namespace llm_ime {
namespace {

constexpr std::size_t kMaxMixedCandidates = 60;
constexpr double kRawLiteralScore = 0.00002;
constexpr double kPureChineseScore = 0.00001;
constexpr std::size_t kMultiRunPerRun = 3;
constexpr std::size_t kMultiRunCombos = 12;
constexpr double kEnglishPrefixScore = 0.5;

struct RunPlan {
  std::size_t seg_index = 0;
  std::vector<std::string> syllables;
  std::string dict_word;
  std::vector<Candidate> covering;  // score-descending
  std::vector<Candidate> partial;   // remainkeys non-empty
};

std::string JoinPreedit(const std::string& left, const std::string& right) {
  if (left.empty()) return right;
  if (right.empty()) return left;
  return left + " " + right;
}

std::vector<Candidate> DedupeAndSort(std::vector<Candidate> candidates,
                                     const UserLexicon* lexicon) {
  // V2=1 adds a word byte-order tie breaker after score (spec §4.5); V2=0 keeps the
  // legacy score-only comparator for bit-identical legacy ordering.
  const bool v2_ties = lexicon != nullptr && lexicon->v2_enabled();
  std::sort(candidates.begin(), candidates.end(),
            [v2_ties](const Candidate& a, const Candidate& b) {
              if (a.score != b.score) return a.score > b.score;
              if (!v2_ties) return false;
              return a.word < b.word;
            });
  std::unordered_map<std::string, std::size_t> by_word;
  std::vector<Candidate> out;
  out.reserve(std::min<std::size_t>(candidates.size(), kMaxMixedCandidates));
  for (auto& candidate : candidates) {
    if (candidate.word.empty()) continue;
    auto it = by_word.find(candidate.word);
    if (it != by_word.end()) {
      Candidate& kept = out[it->second];
      if (kept.model_prob < 0 && candidate.model_prob >= 0) kept.model_prob = candidate.model_prob;
      if (!kept.model_sentence && candidate.model_sentence) kept.model_sentence = true;
      continue;
    }
    by_word[candidate.word] = out.size();
    out.push_back(std::move(candidate));
    if (out.size() >= kMaxMixedCandidates) break;
  }
  return out;
}

std::optional<std::vector<std::string>> PrimarySyllables(
    const std::vector<PinyinSegmentation>& segs) {
  if (segs.empty()) return std::nullopt;
  const auto& primary = segs[0];
  std::vector<std::string> syllables;
  for (const auto& group : primary.groups) {
    if (group.empty() || group[0].ind.empty()) return std::nullopt;
    syllables.push_back(group[0].ind);
  }
  return syllables;
}

std::string DictSentence(const Dict& dict, const std::vector<std::string>& syllables,
                         const UserLexicon* overlay) {
  auto paths = dict.segment_sentence_k(syllables, 1, nullptr, overlay);
  if (paths.empty()) return {};
  std::string word;
  for (const auto& w : paths[0].words) word += w;
  return word;
}

Candidate DictCandidate(const std::string& keys, const std::vector<std::string>& syllables,
                        const std::string& word, const std::string& preedit) {
  Candidate cand;
  cand.word = word;
  cand.score = 0.99;
  cand.pinyin = syllables;
  cand.consumed_keys = keys.size();
  cand.preedit = preedit;
  return cand;
}

Candidate PureChineseCandidate(const std::string& keys, const Dict& dict,
                               const std::vector<PinyinSegmentation>& segs,
                               const UserLexicon* overlay) {
  Candidate cand;
  if (segs.empty()) return cand;
  auto syllables = PrimarySyllables(segs);
  if (!syllables) return cand;
  const std::string word = DictSentence(dict, *syllables, overlay);
  if (word.empty()) return cand;
  cand.word = word;
  cand.score = kPureChineseScore;
  cand.pinyin = *syllables;
  cand.consumed_keys = keys.size();
  for (std::size_t i = 0; i < segs[0].groups.size(); ++i) {
    if (i) cand.preedit += " ";
    cand.preedit += segs[0].groups[i][0].preedit_show;
  }
  return cand;
}

Candidate LiteralCandidate(const std::string& keys, const std::string& text) {
  Candidate cand;
  cand.word = text;
  cand.score = 0.99;
  cand.pinyin = {text};
  cand.preedit = text;
  cand.consumed_keys = keys.size();
  return cand;
}

Candidate RawLiteralCandidate(const std::string& keys, const std::string& text) {
  Candidate cand;
  cand.word = text;
  cand.score = kRawLiteralScore;
  cand.pinyin = {text};
  cand.preedit = text;
  cand.consumed_keys = keys.size();
  return cand;
}

bool IsCovering(const Candidate& candidate, std::size_t syllable_count) {
  return candidate.remainkeys.empty() && candidate.pinyin.size() == syllable_count;
}

RunPlan PlanRun(const MixedSegment& seg, std::size_t seg_index, const MixedEnv& env,
                bool use_model) {
  RunPlan plan;
  plan.seg_index = seg_index;
  if (seg.partial) return plan;
  const auto segs = env.segmentations(seg.text, false);
  auto syllables = PrimarySyllables(segs);
  if (!syllables) return plan;
  plan.syllables = *syllables;
  plan.dict_word = DictSentence(env.dict, plan.syllables, env.lexicon);
  if (!plan.dict_word.empty()) {
    std::string preedit;
    for (std::size_t i = 0; i < segs[0].groups.size(); ++i) {
      if (i) preedit += " ";
      preedit += segs[0].groups[i][0].preedit_show;
    }
    plan.covering.push_back(DictCandidate(seg.text, plan.syllables, plan.dict_word, preedit));
  }
  if (!use_model) return plan;

  for (auto& candidate : env.segment_candidates(seg.text, true)) {
    if (candidate.word.empty()) continue;
    if (IsCovering(candidate, plan.syllables.size())) {
      if (!plan.dict_word.empty() && candidate.word == plan.dict_word) {
        Candidate& dict_entry = plan.covering[0];
        if (dict_entry.model_prob < 0 && candidate.model_prob >= 0) {
          dict_entry.model_prob = candidate.model_prob;
        }
        if (!dict_entry.model_sentence && candidate.model_sentence) {
          dict_entry.model_sentence = true;
        }
      } else {
        plan.covering.push_back(std::move(candidate));
      }
      continue;
    }
    plan.partial.push_back(std::move(candidate));
  }

  if (!plan.dict_word.empty()) {
    PromoteHomophone(env.dict, plan.syllables, plan.dict_word, plan.covering, true, env.lexicon);
  }
  std::sort(plan.covering.begin(), plan.covering.end(),
            [](const Candidate& a, const Candidate& b) { return a.score > b.score; });
  return plan;
}

std::string LiteralText(const std::vector<MixedSegment>& segments) {
  std::string text;
  for (const auto& seg : segments) {
    if (seg.kind == MixedSegment::Kind::Literal) text += seg.text;
  }
  return text;
}

std::vector<Candidate> SingleRunCandidates(const RunPlan& plan,
                                           const std::vector<MixedSegment>& segments,
                                           std::size_t seg_index, const std::string& keys) {
  std::string prefix_text;
  std::size_t prefix_keys = 0;
  for (std::size_t i = 0; i < seg_index; ++i) {
    if (segments[i].kind == MixedSegment::Kind::Literal) prefix_text += segments[i].text;
    prefix_keys += segments[i].end - segments[i].start;
  }
  std::string suffix_text;
  std::size_t suffix_keys = 0;
  for (std::size_t i = seg_index + 1; i < segments.size(); ++i) {
    if (segments[i].kind == MixedSegment::Kind::Literal) suffix_text += segments[i].text;
    suffix_keys += segments[i].end - segments[i].start;
  }
  std::vector<Candidate> out;
  for (const auto& candidate : plan.covering) {
    Candidate joined;
    joined.word = prefix_text + candidate.word + suffix_text;
    joined.score = candidate.score;
    if (!prefix_text.empty()) joined.pinyin.push_back(prefix_text);
    joined.pinyin.insert(joined.pinyin.end(), candidate.pinyin.begin(), candidate.pinyin.end());
    if (!suffix_text.empty()) joined.pinyin.push_back(suffix_text);
    joined.preedit = JoinPreedit(JoinPreedit(prefix_text, candidate.preedit), suffix_text);
    joined.consumed_keys = prefix_keys + candidate.consumed_keys + suffix_keys;
    joined.model_prob = candidate.model_prob;
    joined.model_sentence = candidate.model_sentence;
    out.push_back(std::move(joined));
  }
  if (!suffix_text.empty()) return out;
  for (const auto& candidate : plan.partial) {
    Candidate joined;
    joined.word = prefix_text + candidate.word;
    joined.score = candidate.score;
    if (!prefix_text.empty()) joined.pinyin.push_back(prefix_text);
    joined.pinyin.insert(joined.pinyin.end(), candidate.pinyin.begin(), candidate.pinyin.end());
    joined.remainkeys = candidate.remainkeys;
    joined.preedit = JoinPreedit(prefix_text, candidate.preedit);
    joined.consumed_keys = prefix_keys + candidate.consumed_keys;
    joined.model_prob = candidate.model_prob;
    joined.model_sentence = candidate.model_sentence;
    out.push_back(std::move(joined));
  }
  (void)keys;
  return out;
}

std::optional<std::pair<std::string, std::size_t>> LeadingLiteral(
    const std::vector<MixedSegment>& segments) {
  std::string text;
  std::size_t keys = 0;
  for (const auto& seg : segments) {
    if (seg.kind != MixedSegment::Kind::Literal) break;
    text += seg.text;
    keys += seg.end - seg.start;
  }
  if (text.empty()) return std::nullopt;
  return std::make_pair(text, keys);
}

std::vector<Candidate> MultiRunCandidates(const std::vector<RunPlan>& plans,
                                          const std::vector<MixedSegment>& segments,
                                          const std::string& keys) {
  for (const auto& plan : plans) {
    if (plan.syllables.empty() || plan.dict_word.empty() || plan.covering.empty()) return {};
  }
  std::vector<std::vector<std::size_t>> picks_list;
  std::vector<std::size_t> picks;
  std::function<void(std::size_t)> build = [&](std::size_t depth) {
    if (picks_list.size() >= kMultiRunCombos) return;
    if (depth == plans.size()) {
      picks_list.push_back(picks);
      return;
    }
    const std::size_t count = std::min(kMultiRunPerRun, plans[depth].covering.size());
    for (std::size_t i = 0; i < count; ++i) {
      picks.push_back(i);
      build(depth + 1);
      picks.pop_back();
      if (picks_list.size() >= kMultiRunCombos) return;
    }
  };
  build(0);

  std::unordered_map<std::size_t, const RunPlan*> plan_by_index;
  for (const auto& plan : plans) plan_by_index[plan.seg_index] = &plan;

  std::vector<Candidate> out;
  for (const auto& selection : picks_list) {
    std::string word;
    double score = 1.0;
    std::vector<std::string> pinyin;
    std::vector<std::string> preedit;
    std::size_t pick = 0;
    bool complete = true;
    for (std::size_t idx = 0; idx < segments.size(); ++idx) {
      const auto& seg = segments[idx];
      if (seg.kind == MixedSegment::Kind::Literal) {
        word += seg.text;
        pinyin.push_back(seg.text);
        preedit.push_back(seg.text);
        continue;
      }
      auto it = plan_by_index.find(idx);
      if (it == plan_by_index.end() || pick >= selection.size()) {
        complete = false;
        break;
      }
      const auto& candidate = it->second->covering[selection[pick++]];
      word += candidate.word;
      score *= candidate.score;
      pinyin.insert(pinyin.end(), candidate.pinyin.begin(), candidate.pinyin.end());
      preedit.insert(preedit.end(), candidate.pinyin.begin(), candidate.pinyin.end());
    }
    if (!complete || word.empty()) continue;
    Candidate joined;
    joined.word = word;
    joined.score = score;
    joined.pinyin = std::move(pinyin);
    joined.consumed_keys = keys.size();
    for (std::size_t i = 0; i < preedit.size(); ++i) {
      if (i) joined.preedit += " ";
      joined.preedit += preedit[i];
    }
    out.push_back(std::move(joined));
  }
  return out;
}

}  // namespace

std::vector<Candidate> BuildMixedCandidates(const std::string& keys, const MixedSplit& split,
                                            const MixedEnv& env) {
  std::vector<Candidate> candidates;
  const std::string literals = LiteralText(split.segments);
  const Candidate pure =
      PureChineseCandidate(keys, env.dict, env.segmentations(keys, true), env.lexicon);

  // Sole n-gram boost owner for the mixed path (spec §4.4.3, R2-1): one pass over the
  // final candidate vector before DedupeAndSort; the two return branches are exclusive,
  // so every candidate is multiplied at most once end-to-end.
  const auto apply_final_boost = [&]() {
    if (env.lexicon != nullptr && env.tail != nullptr) {
      env.lexicon->ApplyNgramBoost(candidates, *env.tail);
    }
  };

  if (split.kind == MixedSplit::Kind::Literal) {
    candidates.push_back(LiteralCandidate(keys, literals.empty() ? keys : literals));
    if (!pure.word.empty()) candidates.push_back(pure);
    apply_final_boost();
    return DedupeAndSort(std::move(candidates), env.lexicon);
  }

  std::vector<std::size_t> run_indices;
  for (std::size_t i = 0; i < split.segments.size(); ++i) {
    if (split.segments[i].kind == MixedSegment::Kind::Pinyin) run_indices.push_back(i);
  }
  std::vector<std::vector<std::string>> run_syllables;
  run_syllables.reserve(run_indices.size());
  for (std::size_t index : run_indices) {
    const auto& run = split.segments[index];
    if (run.partial) {
      run_syllables.emplace_back();
      continue;
    }
    auto segs = env.segmentations(run.text, false);
    auto syllables = PrimarySyllables(segs);
    run_syllables.push_back(syllables ? *syllables : std::vector<std::string>{});
  }
  std::size_t model_run = 0;
  if (run_indices.size() == 1) {
    model_run = 0;
  } else {
    std::size_t ambiguous = run_indices.size();
    for (std::size_t i = 0; i < run_syllables.size(); ++i) {
      if (!run_syllables[i].empty() && DictPathMargin(env.dict, run_syllables[i], env.lexicon) <= 0.5) {
        ambiguous = i;
      }
    }
    model_run = ambiguous != run_indices.size() ? ambiguous : run_indices.size() - 1;
  }

  std::vector<RunPlan> plans;
  plans.reserve(run_indices.size());
  for (std::size_t i = 0; i < run_indices.size(); ++i) {
    const bool use_model = i == model_run && !run_syllables[i].empty();
    plans.push_back(PlanRun(split.segments[run_indices[i]], run_indices[i], env, use_model));
  }

  if (plans.size() == 1) {
    auto single = SingleRunCandidates(plans[0], split.segments, plans[0].seg_index, keys);
    candidates.insert(candidates.end(), single.begin(), single.end());
  } else {
    auto multi = MultiRunCandidates(plans, split.segments, keys);
    candidates.insert(candidates.end(), multi.begin(), multi.end());
  }

  if (auto leading = LeadingLiteral(split.segments)) {
    Candidate cand;
    cand.word = leading->first;
    cand.score = kEnglishPrefixScore;
    cand.pinyin = {leading->first};
    cand.preedit = leading->first;
    cand.consumed_keys = leading->second;
    candidates.push_back(std::move(cand));
  }

  candidates.push_back(RawLiteralCandidate(keys, keys));
  if (!pure.word.empty()) candidates.push_back(pure);
  apply_final_boost();
  return DedupeAndSort(std::move(candidates), env.lexicon);
}

}  // namespace llm_ime