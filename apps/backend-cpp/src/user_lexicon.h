#pragma once

#include <cstddef>
#include <cstdint>
#include <string>
#include <unordered_map>
#include <unordered_set>
#include <vector>

#include "candidates.h"
#include "char_index.h"

namespace llm_ime {

// 2-8 letters/numbers (word, not a sentence) — mirrors normalizeLearnedWord().
std::string NormalizeLearnedWord(const std::string& text);

// Learned user-word store (user-words.json) plus the v2 external conditional n-gram
// table (committed-tail suffix -> next word). Holds no session state: the committed
// tail is always an explicit call parameter (spec 2026-12-13-user-lexicon-design R4).
class UserLexicon {
 public:
  static constexpr double kStackBMax = 0.5;    // log10-frequency units, stack delta cap
  static constexpr int kStackCMax = 100;       // stack delta saturation point
  static constexpr double kNGramBNG = 0.05;    // multiplicative n-gram boost bound (x1.05)
  static constexpr std::size_t kNGramMaxCtxChars = 3;
  static constexpr std::size_t kNGramMaxPerCtx = 8;
  static constexpr std::size_t kNGramMaxPairs = 4096;
  // Learned-word cap (B2): lowest count, then least recently used, then
  // byte-smallest word is evicted; Load enforces the same cap. Learning a new
  // word makes room first, so the just-learned word always survives this round.
  static constexpr std::size_t kMaxWordCount = 16384;

  explicit UserLexicon(bool v2_enabled);

  bool v2_enabled() const { return v2_enabled_; }
  const std::unordered_map<std::string, int>& counts() const { return counts_; }
  // Fixture/test access (all Backend uses stay under mu_). Mutating the map
  // invalidates the first-syllable index; the next lookup rebuilds it.
  std::unordered_map<std::string, int>& counts_mut() {
    index_dirty_ = true;
    return counts_;
  }
  const std::unordered_map<std::string, std::unordered_map<std::string, int>>& ngrams() const {
    return ngrams_;
  }
  // Fixture/test access (mirrors counts_mut).
  std::unordered_map<std::string, std::unordered_map<std::string, int>>& ngrams_mut() {
    return ngrams_;
  }

  // Pure functions (spec §4.3/§4.4.3).
  static double StackDelta(int count);
  static double NgramConfidence(int count);
  // Weighted-cost delta for `word` under `overlay` (0 when overlay is null or V2=0).
  static double OverlayDelta(const UserLexicon* overlay, const std::string& word);
  // Prompt injection list: count desc / word asc, optional static-duplicate filter, cap.
  static std::vector<std::string> BuildPromptWords(const std::unordered_map<std::string, int>& counts,
                                                   const Dict& dict, std::size_t cap,
                                                   bool filter_static_duplicates);

  // One learned word matched by first syllable, with its cached readings (the
  // same per-character lists CharIndex::trans returns, computed once per word on
  // Load / first learn instead of on every keystroke). `word` points into counts_
  // and `readings` into the index cache; both stay valid until the next
  // non-const call on this lexicon.
  struct UserWordHit {
    const std::string* word = nullptr;
    int count = 0;
    const std::vector<std::vector<std::string>>* readings = nullptr;
  };

  // First-syllable inverted lookup (B2): returns every learned word whose first
  // character has a reading in `first_syllables`, in the legacy full-scan order
  // (counts_ iteration order). The index is built lazily from counts_ with `ci`
  // (and refreshed after counts_mut / Load without a CharIndex).
  std::vector<UserWordHit> LookupByFirstSyllable(
      const CharIndex& ci, const std::vector<std::string>& first_syllables) const;

  // Learning entry. tail_before = committed tail BEFORE the new text is appended;
  // text = the committed text. Gate: NormalizeLearnedWord + ci.trans(word).size()>1.
  // Passing the gate increments counts_ unconditionally (legacy word-count learning);
  // n-gram accumulation only when v2_enabled_. Returns true when the gate passed.
  bool ObserveCommit(const std::string& tail_before, const std::string& text, const CharIndex& ci);

  // Raw n-gram insert with capacity enforcement (per-ctx and global caps, spec §4.4.2).
  void AddNgram(const std::string& ctx, const std::string& next);

  // Query side (stateless; tail is a parameter). No-op when V2=0, tail empty, or no hit.
  // Longest suffix (3/2/1 UTF-8 chars) wins; each matching candidate is multiplied once.
  void ApplyNgramBoost(std::vector<Candidate>& cands, const std::string& tail) const;

  // v1/v2/v2+freqs compatible load (never rewrites the file); when `ci` is
  // given the first-syllable index is built eagerly, otherwise on the first
  // lookup. Atomic v2 persist with V2=1 static-dictionary dedupe into "freqs"
  // (spec §4.6/§4.7, M32): `static_dict` is the caller's already-loaded
  // dictionary (nullptr disables dedupe); no separate ms_dict.tsv read.
  bool Load(const std::string& path, const CharIndex* ci = nullptr);
  bool Persist(const std::string& path, const Dict* static_dict = nullptr) const;
  // JSON body (no I/O) and the atomic tmp+rename write used by Persist and the
  // Backend's asynchronous writer.
  std::string Serialize(const Dict* static_dict = nullptr) const;
  static bool WriteAtomic(const std::string& path, const std::string& data);

  // Persistence snapshot (B2): the Backend copies counts_/ngrams_ under its
  // mutex, then sorts and builds the JSON outside it. static_words caches the
  // Dict::contains_word results used by the V2 "freqs" split; the caller fills
  // it (the Backend forces the Dict's one-time set build under mu_ first, then
  // probes word by word outside it).
  struct PersistSnapshot {
    bool v2_enabled = true;
    std::unordered_map<std::string, int> counts;
    std::unordered_map<std::string, std::unordered_map<std::string, int>> ngrams;
    std::unordered_set<std::string> static_words;
  };
  PersistSnapshot TakeSnapshot() const;
  static std::string SerializeSnapshot(const PersistSnapshot& snapshot);

  // Fixture/test access to the LRU clock and the cap maintenance (mirrors
  // counts_mut; the Backend never calls these).
  std::unordered_map<std::string, std::uint64_t>& last_use_mut() { return last_use_; }
  const std::unordered_map<std::string, std::uint64_t>& last_use() const { return last_use_; }
  void TrimToCapForTest() { TrimWordCountsToCap(); }
  void EvictOneForTest() { EvictOneWord(); }

 private:
  // Index / cap maintenance (single-threaded per instance; Backend calls under mu_).
  void EnsureIndex(const CharIndex& ci) const;
  void AddToFirstSyllableIndex(const std::string& word,
                              const std::vector<std::vector<std::string>>& readings) const;
  void RemoveWordFromIndex(const std::string& word) const;
  void LearnWord(const std::string& word,
                 std::vector<std::vector<std::string>> readings);
  void EvictOneWord();
  void TrimWordCountsToCap();
  std::uint64_t LastUse(const std::string& word) const;

  struct WordMeta {
    // Stable tie-break snapshot of counts_ iteration order captured when the
    // index is built. A later counts_ rehash can change the live iteration
    // order, so this is not promised to match it; the rebuild protocol
    // (index_dirty_ on every counts_ mutation) keeps the indexed set consistent.
    std::uint64_t order = 0;
    std::vector<std::vector<std::string>> readings;
  };

  bool v2_enabled_;
  std::unordered_map<std::string, int> counts_;
  std::unordered_map<std::string, std::unordered_map<std::string, int>> ngrams_;
  // Cached readings + first-syllable inverted index (rebuilt lazily when dirty).
  mutable std::unordered_map<std::string, WordMeta> word_meta_;
  mutable std::unordered_map<std::string, std::vector<std::string>> by_first_syllable_;
  mutable bool index_dirty_ = true;
  mutable std::uint64_t next_index_order_ = 0;
  // LRU clock for the counts_ cap (touched on every learned word). Session
  // only: it is not persisted, so after a restart ties fall back to byte order.
  std::unordered_map<std::string, std::uint64_t> last_use_;
  std::uint64_t use_clock_ = 0;
};

}  // namespace llm_ime