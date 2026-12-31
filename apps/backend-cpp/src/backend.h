#pragma once

#include <chrono>
#include <condition_variable>
#include <cstddef>
#include <cstdint>
#include <map>
#include <memory>
#include <mutex>
#include <stdexcept>
#include <string>
#include <thread>
#include <vector>

#include "candidates.h"
#include "char_index.h"
#include "charset.h"
#include "dict.h"
#include "device.h"
#include "engine.h"
#include "english.h"
#include "mixed_input.h"
#include "model_index.h"
#include "protocol.h"
#include "settings.h"
#include "user_lexicon.h"

namespace llm_ime {

struct SessionSwitch {
  std::string id;
  bool created = false;
  bool activated = false;
  bool from_snapshot = false;
  double took_ms = 0;
  std::size_t session_count = 1;
};

// Owns the model/engine, linguistic assets and candidate core. Keeps one live KV state plus
// per-session KV snapshots so switching sessions (apps) restores context without replaying.
//
// Every public entry point takes the internal mutex: the named-pipe handler and the HTTP
// admin API share one engine and one KV state.
// Retention policy used by trim_context_if_needed: how many of the most recent committed
// user tokens survive a trim. The retained total targets 25% of the generation window
// (max_count = n_ctx minus the 64-token decode reserve) with a floor of 512 user tokens,
// but is capped below the 90% trigger by a hysteresis margin (at least 128 tokens or 20%
// of max_count) so a trim cannot immediately re-trigger on the next commit. Degenerate
// window: when the prompt alone exceeds that hysteresis ceiling the margin is impossible;
// the policy then keeps half of the room left before the decode reserve and documents
// that trim may re-trigger on every commit (the system prompt is never truncated).
std::size_t ComputeRetainedUserTokens(std::size_t prompt_len, std::uint32_t n_ctx);

// Decode budget for Backend::complete_sentence: each accepted pinyin group costs
// one single-token eval_next. Measured single-step eval_next is 16.1-24.9 ms p50
// from n_past 94 to 3080 (docs/deployment/engine-softmax-long-input.md), so 6
// steps bound the speculative tail at roughly 100-150 ms; the wall-clock budget
// independently catches slower states (cold cache, longer n_past) without
// changing the step cap. Both gates are checked only between eval_next calls, so
// the KV always ends on an eval boundary and is rewound to the entry position.
inline constexpr std::size_t kCompleteSentenceMaxSteps = 6;
inline constexpr std::chrono::milliseconds kCompleteSentenceTimeBudget{100};

// Moves a token slice start forward past UTF-8 continuation-byte tokens so a tail
// detokenized from that boundary cannot begin with a broken multi-byte character.
std::size_t AlignUtf8TokenStart(const Engine& engine, const std::vector<llama_token>& tokens,
                               std::size_t start);

// Fixed-capacity FIFO sample buffer: pushing past capacity overwrites the oldest entry.
// Used by the per-offset input log so memory per offset stays bounded at 4096 doubles.
struct DoubleRingBuffer {
  static constexpr std::size_t kCapacity = 4096;

  void Push(double value) {
    if (data_.size() < kCapacity) {
      data_.push_back(value);
      return;
    }
    data_[head_] = value;
    head_ = (head_ + 1) % kCapacity;
  }
  std::size_t size() const { return data_.size(); }
  // Precondition: i < size(). Index 0 is the oldest live sample, size()-1 the newest.
  // An empty buffer has no elements: the modulo below would divide by zero, so empty
  // or out-of-range access throws instead of returning garbage.
  const double& operator[](std::size_t i) const {
    if (i >= data_.size()) {
      throw std::out_of_range("DoubleRingBuffer::operator[] index out of range");
    }
    return data_[(head_ + i) % data_.size()];
  }

 private:
  std::vector<double> data_;
  std::size_t head_ = 0;
};

struct BackendTestAccess;

class Backend {
 public:
  // Reads LLM_IME_USER_LEXICON_V2 once at construction (spec §4.6).
  Backend();
  ~Backend();

  bool init(const std::string& model_path, const DeviceInfo& device,
            const std::string& assets_dir, std::uint32_t context_size = 4096,
            int context_slots = 1);

  MsgValue dispatch(const Request& req, bool binary);

  // Push settings that influence per-keystroke behaviour (punctuation style, jianpin,
  // charset conversion).
  void apply_settings(const Settings& settings);

  // HTTP admin helpers.
  MsgValue candidates_full(const std::string& session_id, const std::string& keys);
  MsgValue user_data();
  MsgValue input_log();
  MsgValue status();
  MsgValue context_snapshot();
  std::string active_session_id();
  std::size_t session_count();
  std::size_t user_word_count();

  // Session lifecycle (HTTP /api/ime/session and /api/ime/warmup).
  SessionSwitch activate_session(const std::string& id);

  // Learned-word store (user-words.json). Loaded at startup; commits only mark
  // it dirty and a background writer flushes it (never inside the commit lock).
  void set_user_words_path(const std::string& path);

  // Writes pending learned words now and waits (bounded by the 10 s default,
  // see SetUserWordsFlushTimeoutForTest) for an in-flight async write. Returns
  // false when the wait times out or the writer gave up after repeated
  // failures, so the wait never blocks forever; the subsequent direct write is
  // ordinary disk I/O serialized on persist_write_mu_. The destructor does not
  // call this - it stops/joins the writer itself and makes at most one final
  // attempt (see ~Backend in backend.cpp).
  bool FlushUserWords();

  const DeviceInfo& device() const { return device_; }
  std::string punct_style() const;

  // Running context configuration (settings changes need a restart to take effect).
  std::uint32_t context_size() const;
  std::uint32_t context_slots() const;
  std::size_t prompt_token_count() const;

  // Model/vocabulary diagnostics (M27 softmax profile: pinyin-token share of the
  // vocabulary, used to evaluate restricting softmax exp to the pinyin subset).
  std::int32_t model_vocab() const { return engine_.n_vocab(); }
  std::size_t model_indexed_tokens() const { return mi_.indexed_tokens(); }
  double n_vocab_ratio() const {
    const std::int32_t vocab = engine_.n_vocab();
    return vocab > 0
               ? static_cast<double>(mi_.indexed_tokens()) /
                     static_cast<double>(vocab)
               : 0.0;
  }

 private:
  friend struct BackendTestAccess;

  struct Session {
    std::vector<llama_token> context_tokens;
    llama_pos commit_offset = 0;
    std::vector<float> last_result;
    std::string committed_tail;
    std::string last_context;
    std::vector<std::uint8_t> kv;
    bool has_kv = false;
    std::uint64_t updated_at_ms = 0;
  };

  void ensure_session(const std::string& id);
  SessionSwitch activate_session_locked(const std::string& id);
  void save_live_session();
  bool load_session_state(Session& session);
  void replay_session(Session& session);
  // Returns true when a trim actually ran (the context was above the trigger).
  bool trim_context_if_needed();
  void reset_context();
  MsgValue handle_candidates(const Request& req, bool binary);
  MsgValue handle_commit(const Request& req);
  MsgValue candidates_msg(const std::vector<Candidate>& cands);
  MsgValue user_data_locked();

  void note_candidates(const std::string& keys, const std::vector<Candidate>& cands);
  void note_commit(const std::string& text, bool is_new, bool committed);
  bool complete_sentence(const ModelIndex::Match& seed, const ZiIndL& rest,
                         SentenceCompletion* out);
  std::vector<Candidate> generate(const std::string& keys);
  std::vector<Candidate> generate_raw(const std::string& keys);
  std::vector<Candidate> generate_pure(const std::string& keys);
  std::vector<Candidate> generate_mixed(const MixedSplit& split);
  void append_english_tail(const std::string& keys, std::vector<Candidate>& cands);
  void refine_english_first(const std::string& keys, std::vector<Candidate>& cands,
                            const std::vector<PinyinSegmentation>& segs);
  bool short_key_has_strong_chinese_word(const std::string& keys);
  std::string committed_tail64() const;

  // Async user-words persistence: commits set persist_dirty_ under mu_ and wake
  // the writer. WriteUserWords takes persist_write_mu_ BEFORE mu_ (lock order:
  // persist_write_mu_ -> mu_), snapshots the lexicon shortly under mu_, then
  // serializes and writes outside it - so snapshot order equals write order and
  // a keystroke never waits for JSON building or disk.
  void StartUserWordsPersist();
  void UserWordsPersistLoop();
  void MarkUserWordsDirty();
  bool WriteUserWords();

  Engine engine_;
  Dict dict_;
  CharIndex ci_;
  ModelIndex mi_;
  CharsetConverter charset_;
  EnglishLexicon english_;
  std::unique_ptr<CandidateEngine> ce_;
  PinyinOptions op_;
  DeviceInfo device_;

  std::vector<llama_token> prompt_tokens_;
  std::vector<float> prompt_result_;
  std::vector<float> last_result_;
  std::vector<llama_token> context_tokens_;
  llama_pos commit_offset_ = 0;
  std::string active_session_;
  std::string committed_tail_;
  std::string last_context_;
  std::string punct_style_ = "full";
  std::string charset_mode_ = "simplified";
  std::uint64_t ready_at_ms_ = 0;

  std::map<std::string, Session> sessions_;
  UserLexicon user_lexicon_;
  std::string user_words_path_;

  // Input log (mirrors apps/server engine_service inputLog) for the statistics page.
  std::vector<double> key_delta_times_;
  std::vector<double> zi_delta_times_;
  double last_key_time_ms_ = -1;
  double last_zi_time_ms_ = -1;
  std::uint64_t zi_count_ = 0;
  std::vector<std::string> last_candidates_;
  double last_candidates_time_ms_ = 0;
  std::map<int, DoubleRingBuffer> offset_times_;

  mutable std::mutex mu_;

  // Declared after the data they guard so they are destroyed first (the
  // destructor joins the writer while mu_/dict_/user_lexicon_ are still alive).
  std::thread persist_thread_;
  std::mutex persist_mu_;
  std::condition_variable persist_cv_;
  bool persist_dirty_ = false;  // guarded by persist_mu_
  bool persist_busy_ = false;   // guarded by persist_mu_
  bool persist_stop_ = false;   // guarded by persist_mu_
  // Consecutive write failures: the writer backs off 1/2/4/.../60 s between
  // attempts and gives up at kMaxPersistFailures (dirty stays set, no more
  // wake-ups) until the next learned word resets this to 0.
  int persist_failures_ = 0;    // guarded by persist_mu_
  std::mutex persist_write_mu_;  // serializes snapshot+write (worker vs FlushUserWords); always before mu_
};

// Test seam: overrides FlushUserWords' bounded wait (default 10 s). backend.cpp
// keeps the value in a namespace-scope atomic so Backend's layout is unchanged.
void SetUserWordsFlushTimeoutForTest(std::chrono::milliseconds timeout);

// Test seams for the async user-words writer. They default to the production
// policy (give up after 8 consecutive failures, backoff 1/2/4/.../60 s); tests
// use them to drive the give-up/re-arm path in milliseconds. Pass 0 to restore
// the production value. Production never calls these.
void SetUserWordsPersistMaxFailuresForTest(int max_failures);
void SetUserWordsPersistBackoffForTest(std::chrono::milliseconds base);

// Test seam: invoked by WriteUserWords after the snapshot is serialized and
// before the atomic write, while persist_write_mu_ is held; null in production.
using UserWordsWriteTestHook = void (*)();
void SetUserWordsWriteTestHookForTest(UserWordsWriteTestHook hook);

// Test seam: invoked once inside complete_sentence right after the restore guard
// snapshots the entry prior, so a test can overwrite last_result_ mid-call and
// prove the guard's destructor puts the snapshot back. Null in production.
using SentenceStateTestHook = void (*)(std::vector<float>& last_result);
void SetSentenceStateTestHookForTest(SentenceStateTestHook hook);

}  // namespace llm_ime