#include "candidates.h"

#include <algorithm>
#include <cmath>
#include <limits>
#include <unordered_map>
#include <unordered_set>

#include "user_lexicon.h"

namespace llm_ime {
namespace {

std::string JoinPreedit(const std::vector<ZiIndAndKey>& groups) {
  std::string s;
  for (std::size_t i = 0; i < groups.size(); ++i) {
    if (i) s += " ";
    s += groups[i].preedit_show;
  }
  return s;
}

std::size_t ConsumedKeys(const std::vector<ZiIndAndKey>& groups) {
  std::size_t n = 0;
  for (const auto& g : groups) n += g.key.size();
  return n;
}

std::vector<std::string> Inds(const std::vector<ZiIndAndKey>& groups) {
  std::vector<std::string> out;
  for (const auto& g : groups) out.push_back(g.ind);
  return out;
}

std::vector<std::string> PrimaryInds(const ZiIndL& groups, std::size_t from) {
  std::vector<std::string> out;
  for (std::size_t i = from; i < groups.size(); ++i) out.push_back(groups[i][0].ind);
  return out;
}

std::string JoinStr(const std::vector<std::string>& v, const char* sep) {
  std::string s;
  for (std::size_t i = 0; i < v.size(); ++i) {
    if (i) s += sep;
    s += v[i];
  }
  return s;
}

int Tier(const Candidate& x, std::size_t input_len) {
  if (x.remainkeys.empty() && x.pinyin.size() == input_len && x.pinyin.size() > 1) return 0;
  return x.pinyin.size() > 1 ? 1 : 2;
}

}  // namespace

// Learned user words score just above noise so they surface when typed again
// (mirrors userWordProbability in apps/server/userword/user_words.ts). Under V2
// only, out-of-dictionary words with count >= 3 leave the noise band and enter
// 0.62-0.78, rising smoothly with count and saturating at 48; static-dictionary
// words keep the legacy floor (their rank comes from the dict overlay) and
// counts below 3 stay noise so one-off commits do not jump tiers. V2=0 keeps the
// legacy curve for bit-identical old ordering.
// The 0.62-0.78 band deliberately overlaps the dictionary-prefix range
// (0.6-0.95): tier (sentence > multi-char word > single char) is compared first,
// and equal scores fall back to pinyin size and the V2 word tie-break, so the
// band only orders user words against similarly scored prefix words, never
// across tiers.
double UserWordScore(int count, bool static_word, bool v2_enabled) {
  if (v2_enabled && !static_word && count >= 3) {
    const double t = std::min(1.0, std::log2(static_cast<double>(count) / 3.0) / 4.0);
    return 0.62 + 0.16 * t;
  }
  return 0.0001 * (1.0 + std::min(3.0, std::log2(static_cast<double>(count) + 1.0)));
}

std::vector<Candidate> CandidateEngine::generate(
    const std::string& keys, const PinyinOptions& op, const std::vector<float>* last_result,
    const SentenceCompleter* completer, const UserLexicon* lexicon,
    const std::string* tail) const {
  auto segs = PinyinSegmentations(keys, op);
  if (segs.empty() || segs[0].groups.empty() || segs[0].groups[0].empty()) return {};
  const ZiIndL& primary = segs[0].groups;
  const std::size_t input_len = primary.size();

  std::vector<Candidate> c;
  std::vector<std::string> base_syll = PrimaryInds(primary, 0);
  std::string full_preedit = JoinPreedit([&] {
    std::vector<ZiIndAndKey> v;
    for (const auto& g : primary) v.push_back(g[0]);
    return v;
  }());
  std::size_t full_keys = 0;
  for (const auto& g : primary) full_keys += g[0].key.size();

  // Syllable lattice for jianpin / half-pinyin (a key span -> several syllables).
  SyllableLattice alt_sets;
  bool has_alt = false;
  for (const auto& group : primary) {
    std::unordered_set<std::string> set;
    for (const auto& v : group) {
      if (!v.ind.empty()) set.insert(v.ind);
    }
    if (set.size() > 1) has_alt = true;
    alt_sets.push_back(std::move(set));
  }
  const SyllableLattice* lattice = has_alt ? &alt_sets : nullptr;
  auto lattice_words = dict_.lookup_words(base_syll, lattice ? 16 : 8, lattice, lexicon);

  struct SentenceCand {
    std::string word;
    std::vector<std::string> syllables;
    double cost;
  };
  std::vector<SentenceCand> sentence_cands;
  auto best_path = dict_.segment_sentence_k(base_syll, 1, nullptr, lexicon);
  if (!best_path.empty()) {
    sentence_cands.push_back({JoinStr(best_path[0].words, ""), best_path[0].syllables,
                              best_path[0].cost});
  }
  if (lattice) {
    for (const auto& entry : lattice_words) {
      if (entry.syllables.size() == input_len) {
        // Weighted cost, same caliber as the DP sentence candidates (spec §4.3).
        sentence_cands.push_back(
            {entry.word, entry.syllables,
             entry.cost - UserLexicon::OverlayDelta(lexicon, entry.word)});
        break;
      }
    }
  }

  std::unordered_set<std::string> seen_segs;
  seen_segs.insert(JoinStr(base_syll, "'"));
  struct AltSentence {
    const PinyinSegmentation* seg;
    std::vector<std::string> syll;
    std::string preedit;
  };
  std::vector<AltSentence> alt_sentences;
  for (std::size_t si = 1; si < segs.size(); ++si) {
    const auto& seg = segs[si];
    if (seg.kind == SegmentationKind::Corrected) continue;
    std::vector<std::string> syll;
    std::vector<ZiIndAndKey> firsts;
    bool ok = true;
    for (const auto& g : seg.groups) {
      if (g.empty() || g[0].ind.empty()) { ok = false; break; }
      syll.push_back(g[0].ind);
      firsts.push_back(g[0]);
    }
    if (!ok || syll.size() != seg.groups.size()) continue;
    std::string seg_key = JoinStr(syll, "'");
    if (seen_segs.count(seg_key)) continue;
    seen_segs.insert(seg_key);
    alt_sentences.push_back({&seg, syll, JoinPreedit(firsts)});
    auto path = dict_.segment_sentence_k(syll, 1, nullptr, lexicon);
    if (!path.empty()) {
      sentence_cands.push_back({JoinStr(path[0].words, ""), path[0].syllables, path[0].cost});
    }
  }

  std::sort(sentence_cands.begin(), sentence_cands.end(),
            [](const SentenceCand& a, const SentenceCand& b) { return a.cost < b.cost; });
  std::unordered_set<std::string> seen_words;
  std::vector<SentenceCand> ordered;
  for (const auto& sc : sentence_cands) {
    if (seen_words.count(sc.word)) continue;
    seen_words.insert(sc.word);
    ordered.push_back(sc);
  }
  for (std::size_t rank = 0; rank < ordered.size(); ++rank) {
    Candidate cand;
    cand.pinyin = ordered[rank].syllables;
    cand.score = 0.99 - rank * 0.005;
    cand.word = ordered[rank].word;
    cand.preedit = full_preedit;
    cand.consumed_keys = full_keys;
    c.push_back(std::move(cand));
  }

  // Dictionary prefix words (multi-character), ordered by frequency.
  for (const auto& entry : lattice_words) {
    std::size_t L = entry.syllables.size();
    if (L > input_len) continue;
    std::vector<ZiIndAndKey> cover;
    for (std::size_t i = 0; i < L; ++i) cover.push_back(primary[i][0]);
    auto rmpy = PrimaryInds(primary, L);
    Candidate cand;
    cand.pinyin = entry.syllables;
    cand.score = 0.6 +
                0.35 * std::min(1.0, (std::log10(1 + entry.freq) +
                                          UserLexicon::OverlayDelta(lexicon, entry.word)) /
                                         6.0);
    cand.word = entry.word;
    cand.remainkeys = rmpy;
    cand.preedit = JoinPreedit(cover) + (rmpy.empty() ? "" : " ");
    cand.consumed_keys = ConsumedKeys(cover);
    c.push_back(std::move(cand));
  }

  // Alternative-segmentation prefix words (small penalty vs the primary reading).
  for (std::size_t ai = 0; ai < alt_sentences.size(); ++ai) {
    const auto& alt = alt_sentences[ai];
    double penalty = 0.005 + ai * 0.005;
    for (const auto& entry : dict_.lookup_words(alt.syll, 4, nullptr, lexicon)) {
      std::size_t L = entry.syllables.size();
      if (alt.seg->groups.size() < L) continue;
      std::vector<ZiIndAndKey> cover;
      for (std::size_t i = 0; i < L; ++i) cover.push_back(alt.seg->groups[i][0]);
      std::vector<std::string> rmpy(alt.syll.begin() + L, alt.syll.end());
      Candidate cand;
      cand.pinyin = entry.syllables;
      cand.score = 0.6 +
                  0.35 * std::min(1.0,
                                  (std::log10(1 + entry.freq) +
                                       UserLexicon::OverlayDelta(lexicon, entry.word)) /
                                      6.0) -
                  penalty;
      cand.word = entry.word;
      cand.remainkeys = rmpy;
      cand.preedit = JoinPreedit(cover) + (rmpy.empty() ? "" : " ");
      cand.consumed_keys = ConsumedKeys(cover);
      c.push_back(std::move(cand));
    }
  }

  // Model single-token candidates ranked by context probability.
  if (model_ && last_result && !last_result->empty()) {
    auto matches = model_->filter_by_pinyin(primary, *last_result);
    if (!matches.empty()) {
      // Long-sentence completion: decode the remaining syllables from the top token and
      // emit one model sentence candidate (score 0.9, below the dictionary sentences).
      if (completer != nullptr && matches[0].py.size() < primary.size()) {
        ZiIndL rest(primary.begin() + static_cast<std::ptrdiff_t>(matches[0].py.size()),
                    primary.end());
        SentenceCompletion completion;
        if ((*completer)(matches[0], rest, &completion) && completion.matched.size() > 1) {
          Candidate cand;
          cand.pinyin = Inds(completion.matched);
          cand.score = 0.9;
          cand.word = completion.word;
          cand.remainkeys = PrimaryInds(primary, completion.matched.size());
          cand.preedit = JoinPreedit(completion.matched) + (cand.remainkeys.empty() ? "" : " ");
          cand.consumed_keys = ConsumedKeys(completion.matched);
          cand.model_prob = completion.prob;
          cand.model_sentence = true;
          c.push_back(std::move(cand));
        }
      }
    }
    for (const auto& m : matches) {
      auto rmpy = PrimaryInds(primary, m.py.size());
      Candidate cand;
      cand.pinyin = Inds(m.py);
      cand.score = m.py.size() == 1 ? ci_.zi_score(m.text) : m.prob;
      cand.word = m.text;
      cand.remainkeys = rmpy;
      cand.preedit = JoinPreedit(m.py) + (rmpy.empty() ? "" : " ");
      cand.consumed_keys = ConsumedKeys(m.py);
      cand.model_prob = m.prob;
      c.push_back(std::move(cand));
    }
  }

  // Single-character candidates from the full reading index.
  const auto& first_group = primary[0];
  bool whole_syllable = input_len == 1;
  if (whole_syllable) {
    for (const auto& v : first_group) {
      if (v.ind != v.preedit_show) { whole_syllable = false; break; }
    }
  }
  const std::size_t kInf = std::numeric_limits<std::size_t>::max();
  std::size_t per_syllable = whole_syllable ? kInf : (first_group.size() == 1 ? 24 : 8);
  std::size_t char_total = whole_syllable ? kInf : (first_group.size() == 1 ? 24 : 96);
  std::size_t char_count = 0;
  auto rest_inds = PrimaryInds(primary, 1);
  for (const auto& py : first_group) {
    const auto& chars = ci_.characters(py.ind);
    for (std::size_t i = 0; i < chars.size() && i < per_syllable && char_count < char_total; ++i) {
      const auto& entry = chars[i];
      Candidate cand;
      cand.pinyin = {py.ind};
      cand.score = CharScore(entry.freq, entry.group);
      cand.word = entry.ch;
      cand.remainkeys = rest_inds;
      cand.preedit = py.preedit_show + (input_len > 1 ? " " : "");
      cand.consumed_keys = py.key.size();
      c.push_back(std::move(cand));
      ++char_count;
    }
  }

  // User words: emit a candidate for each learned word whose reading matches the input, and
  // give matching dictionary/model candidates a score floor. The first-syllable inverted
  // index narrows the scan to words that can match primary[0] at all; the cached readings
  // replace a per-key ci_.trans over the whole vocabulary.
  if (lexicon != nullptr && !lexicon->counts().empty()) {
    std::vector<std::string> first_syllables;
    first_syllables.reserve(first_group.size());
    for (const auto& v : first_group) first_syllables.push_back(v.ind);
    for (const auto& hit : lexicon->LookupByFirstSyllable(ci_, first_syllables)) {
      const std::string& word = *hit.word;
      const auto& readings = *hit.readings;
      if (readings.empty() || readings.size() > primary.size()) continue;
      std::vector<ZiIndAndKey> matched;
      matched.reserve(readings.size());
      bool ok = true;
      for (std::size_t i = 0; i < readings.size() && ok; ++i) {
        bool found = false;
        for (const auto& reading : readings[i]) {
          for (const auto& x : primary[i]) {
            if (x.ind == reading) {
              matched.push_back(x);
              found = true;
              break;
            }
          }
          if (found) break;
        }
        ok = found;
      }
      if (!ok || matched.empty()) continue;
      Candidate cand;
      cand.pinyin = Inds(matched);
      // contains_word only feeds the V2 boosted range (count >= 3); short-circuit
      // so V2=0 and low counts never pay for the lookup, including the first
      // lazy set build.
      cand.score = UserWordScore(hit.count,
                                 lexicon->v2_enabled() && hit.count >= 3 &&
                                     dict_.contains_word(word),
                                 lexicon->v2_enabled());
      cand.word = word;
      cand.remainkeys = PrimaryInds(primary, matched.size());
      cand.preedit = JoinPreedit(matched) + (cand.remainkeys.empty() ? "" : " ");
      cand.consumed_keys = ConsumedKeys(matched);
      cand.model_prob = 0;
      c.push_back(std::move(cand));
    }
    for (auto& cand : c) {
      auto it = lexicon->counts().find(cand.word);
      if (it == lexicon->counts().end()) continue;
      // contains_word only matters in the V2 boosted range; skip the lookup otherwise.
      const bool static_word =
          (lexicon->v2_enabled() && it->second >= 3) ? dict_.contains_word(cand.word) : true;
      cand.score =
          std::max(cand.score, UserWordScore(it->second, static_word, lexicon->v2_enabled()));
    }
  }

  // External conditional n-gram boost (pure-Chinese sole owner; no-op when V2=0).
  if (lexicon != nullptr && tail != nullptr) {
    lexicon->ApplyNgramBoost(c, *tail);
  }

  // Tiered sort: full sentence > multi-char word > single char; score within a tier.
  // V2=1 adds a word byte-order tie breaker after the legacy three keys (spec §4.5);
  // V2=0 keeps the old comparator for bit-identical legacy ordering.
  const bool v2_ties = lexicon != nullptr && lexicon->v2_enabled();
  auto sort_tiered = [&](std::vector<Candidate>& list) {
    std::sort(list.begin(), list.end(), [&](const Candidate& a, const Candidate& b) {
      int ta = Tier(a, input_len), tb = Tier(b, input_len);
      if (ta != tb) return ta < tb;
      if (a.score != b.score) return a.score > b.score;
      if (a.pinyin.size() != b.pinyin.size()) return a.pinyin.size() > b.pinyin.size();
      if (!v2_ties) return false;
      return a.word < b.word;
    });
  };
  sort_tiered(c);

  // Deduplicate by word, keeping the highest score; preserve a model probability.
  std::unordered_map<std::string, std::size_t> kept;
  std::vector<Candidate> deduped;
  for (auto& cand : c) {
    auto it = kept.find(cand.word);
    if (it != kept.end()) {
      Candidate& k = deduped[it->second];
      if (k.model_prob < 0 && cand.model_prob >= 0) k.model_prob = cand.model_prob;
      continue;
    }
    kept[cand.word] = deduped.size();
    deduped.push_back(std::move(cand));
  }

  // Homophone override (runtime/homophone_override.ts): when the dictionary sentence and a
  // confident model candidate conflict, promote the model word to the front. Pure Chinese
  // input only accepts full model sentences; the mixed path allows word-level candidates.
  if (input_len > 1 && !ordered.empty() && !deduped.empty()) {
    if (PromoteHomophone(dict_, ordered[0].syllables, ordered[0].word, deduped, false, lexicon)) {
      sort_tiered(deduped);
    }
  }

  return deduped;
}

double DictPathMargin(const Dict& dict, const std::vector<std::string>& syllables,
                      const UserLexicon* overlay) {
  if (syllables.size() < 2) return std::numeric_limits<double>::infinity();
  auto paths = dict.segment_sentence_k(syllables, 4, nullptr, overlay);
  if (paths.size() < 2) return std::numeric_limits<double>::infinity();
  return paths[1].cost - paths[0].cost;
}

bool PromoteHomophone(const Dict& dict, const std::vector<std::string>& syllables,
                      const std::string& dict_word, std::vector<Candidate>& candidates,
                      bool allow_word_level, const UserLexicon* overlay) {
  const std::size_t n = syllables.size();
  if (dict_word.empty() || n < 2) return false;
  const auto covers = [&](const Candidate& cand) {
    return cand.remainkeys.empty() && cand.pinyin == syllables;
  };
  std::vector<Candidate*> considered;
  for (auto& cand : candidates) {
    if (cand.word != dict_word && cand.model_prob >= 0 && covers(cand) &&
        (allow_word_level || cand.model_sentence)) {
      considered.push_back(&cand);
    }
  }
  if (considered.empty()) return false;

  auto paths = dict.segment_sentence_k(syllables, 4, nullptr, overlay);
  if (paths.empty()) return false;
  const double best_cost = paths[0].cost;
  const auto path_for = [&](const std::string& word) -> const SegmentedPath* {
    for (const auto& path : paths) {
      if (JoinStr(path.words, "") == word) return &path;
    }
    return nullptr;
  };
  if (path_for(dict_word) == nullptr) return false;

  double dict_prob = -1;
  for (const auto& cand : candidates) {
    if (cand.word == dict_word && covers(cand) && cand.model_prob >= 0 &&
        cand.model_prob > dict_prob) {
      dict_prob = cand.model_prob;
    }
  }

  Candidate* best = nullptr;
  double best_confidence = -1;
  for (Candidate* cand : considered) {
    const SegmentedPath* path = path_for(cand->word);
    if (path == nullptr) continue;
    if (path->cost - best_cost > 0.5) continue;
    const double geomean = std::pow(cand->model_prob, 1.0 / static_cast<double>(n));
    const bool has_ratio = dict_prob > 0;
    const double ratio = has_ratio ? cand->model_prob / dict_prob : 0.0;
    const bool confident = has_ratio ? ratio >= 4.0 : geomean >= 0.3;
    if (!confident) continue;
    const double confidence = has_ratio ? ratio : geomean;
    if (confidence > best_confidence) {
      best_confidence = confidence;
      best = cand;
    }
  }
  if (best == nullptr) return false;
  // Promote-to-front above any single boosted competitor (<= 1 + kNGramBNG) when V2=1;
  // the legacy 1.0 otherwise (spec §4.4.3, R3-1).
  best->score = (overlay != nullptr && overlay->v2_enabled()) ? 1.0 + UserLexicon::kNGramBNG : 1.0;
  return true;
}

}  // namespace llm_ime
