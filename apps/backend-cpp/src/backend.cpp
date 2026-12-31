#include "backend.h"

#include <algorithm>
#include <atomic>
#include <chrono>
#include <cstdio>
#include <cstdlib>
#include <filesystem>
#include <fstream>
#include <sstream>
#include <unordered_set>
#include <utility>

#include "json.h"
#include "mixed_candidates.h"
#include "utf8.h"

namespace llm_ime {
namespace {

const char* kBasePrompt =
    "你是中英文输入法引擎。把上下文的最后一段文字当作用户正在写的半句话，直接续写最可能出现的下一两个"
    "字或词，不要回答、不要解释。英文单词、品牌名和技术术语（如 nvidia、gpu、powershell）是句子里的实体："
    "先理解它们的含义，再选择合适的中文同音词，例如「极限不在nvidia」用「不在」（位置或存在），不用「不再」"
    "（动作停止或重复）。中文候选应当符合现代汉语习惯，英文部分原样保留。";

constexpr std::size_t kInputLogMaxLen = 100000;

// Async user-words writer: give up after this many consecutive failed writes
// (backoff 1/2/4/.../60 s in between) instead of retrying forever.
constexpr int kMaxPersistFailures = 8;

// Test-only overrides for the writer's give-up/backoff policy (0 = production).
// Namespace-scope atomics keep Backend's layout unchanged, like the flush
// timeout below.
std::atomic<int> g_persist_max_failures_for_test{0};
std::atomic<std::chrono::milliseconds::rep> g_persist_backoff_base_ms_for_test{0};

int MaxPersistFailures() {
  const int value = g_persist_max_failures_for_test.load();
  return value > 0 ? value : kMaxPersistFailures;
}

std::chrono::milliseconds PersistBackoff(int failures) {
  const int shift = std::min(failures - 1, 6);
  const std::chrono::milliseconds::rep base_ms = g_persist_backoff_base_ms_for_test.load();
  if (base_ms > 0) {
    constexpr std::chrono::milliseconds::rep kCapMs = 60000;
    return std::chrono::milliseconds(std::min(kCapMs, base_ms << shift));
  }
  return std::chrono::seconds(std::min(60, 1 << shift));
}

// FlushUserWords' bounded wait. A namespace-scope atomic (not a Backend
// member); the setter exists only for tests.
std::atomic<std::chrono::milliseconds::rep> g_user_words_flush_timeout_ms{10000};

// Test-only mid-call hook for SentenceStateGuard restore coverage; null in
// production (context_test overwrites last_result_ from inside the call).
// Atomic: the test thread stores it while the decode thread loads it.
std::atomic<SentenceStateTestHook> g_sentence_state_test_hook{nullptr};

// Test-only hook inside WriteUserWords' persist_write_mu_ critical section,
// between snapshot serialization and the atomic write; null in production.
// Atomic: the test thread stores it while the background persist thread loads it.
std::atomic<UserWordsWriteTestHook> g_user_words_write_test_hook{nullptr};

std::chrono::milliseconds UserWordsFlushTimeout() {
  return std::chrono::milliseconds(g_user_words_flush_timeout_ms.load());
}

void AddString(MsgValue& m, const char* key, const std::string& v) {
  m.members.emplace_back(key, MsgValue::String(v));
}
void AddUInt(MsgValue& m, const char* key, std::uint64_t v) {
  m.members.emplace_back(key, MsgValue::UInt(v));
}
void AddDouble(MsgValue& m, const char* key, double v) {
  m.members.emplace_back(key, MsgValue::Double(v));
}

std::uint64_t NowMs() {
  using namespace std::chrono;
  return static_cast<std::uint64_t>(
      duration_cast<milliseconds>(system_clock::now().time_since_epoch()).count());
}

void LimitPush(std::vector<double>& list, double value) {
  list.push_back(value);
  if (list.size() > kInputLogMaxLen) {
    list.erase(list.begin(), list.begin() + (list.size() - kInputLogMaxLen));
  }
}

void LimitPush(DoubleRingBuffer& list, double value) { list.Push(value); }

bool PromptPrefixInKv(const Engine& engine, const std::vector<llama_token>& prompt,
                      const std::vector<llama_token>& context) {
  const auto prompt_pos = static_cast<llama_pos>(prompt.size());
  return engine.n_past() >= prompt_pos && context.size() >= prompt.size() &&
         std::equal(prompt.begin(), prompt.end(), context.begin());
}

// LLM_IME_USER_LEXICON_V2: unset or != "0" enables the v2 lexicon behaviour (spec §4.6,
// named after the LLM_IME_PROMPT_DEDUP convention).
bool UserLexiconV2Enabled() {
  const char* value = std::getenv("LLM_IME_USER_LEXICON_V2");
  return value == nullptr || std::string(value) != "0";
}

}  // namespace

// Moves a token slice start forward past UTF-8 continuation-byte tokens so a tail
// detokenized from that boundary cannot begin with a broken multi-byte character.
// Exposed in backend.h so the boundary behaviour is unit-testable.
std::size_t AlignUtf8TokenStart(const Engine& engine, const std::vector<llama_token>& tokens,
                               std::size_t start) {
  while (start < tokens.size()) {
    const std::string piece = engine.token_piece(tokens[start]);
    if (piece.empty()) break;
    if ((static_cast<unsigned char>(piece[0]) & 0xC0) != 0x80) break;
    ++start;
  }
  return start;
}

Backend::Backend() : user_lexicon_(UserLexiconV2Enabled()) {}

Backend::~Backend() {
  {
    std::lock_guard<std::mutex> guard(persist_mu_);
    persist_stop_ = true;
  }
  persist_cv_.notify_all();
  if (persist_thread_.joinable()) persist_thread_.join();
  // The writer exits on stop without retrying; make at most one final attempt
  // here (normal exit path: main returns and this destructor runs). Skipped
  // after the writer gave up, so a persistently failing path cannot hang exit.
  bool dirty = false;
  bool gave_up = false;
  {
    std::lock_guard<std::mutex> guard(persist_mu_);
    dirty = persist_dirty_;
    gave_up = persist_failures_ >= MaxPersistFailures();
  }
  if (dirty && !gave_up) WriteUserWords();
}

void Backend::StartUserWordsPersist() {
  if (persist_thread_.joinable()) return;
  persist_thread_ = std::thread([this] { UserWordsPersistLoop(); });
}

void Backend::MarkUserWordsDirty() {
  {
    std::lock_guard<std::mutex> guard(persist_mu_);
    persist_dirty_ = true;
    // New data re-arms a writer that gave up; the backoff restarts from 1 s.
    if (persist_failures_ >= MaxPersistFailures()) persist_failures_ = 0;
  }
  persist_cv_.notify_one();
}

// persist_write_mu_ is taken BEFORE mu_ (the one lock order in this file) and
// held across the whole snapshot+serialize+write: snapshot order equals write
// order, and two writers (worker vs FlushUserWords) can never interleave on
// path+".tmp" or rename an older snapshot over a newer one. mu_ is held only
// for the snapshot copy and the one-time Dict word-set build, never for
// sorting or disk I/O.
bool Backend::WriteUserWords() {
  std::lock_guard<std::mutex> write_guard(persist_write_mu_);
  std::string json;
  std::string path;
  UserLexicon::PersistSnapshot snapshot;
  {
    std::lock_guard<std::mutex> guard(mu_);
    if (user_words_path_.empty()) return true;
    path = user_words_path_;
    snapshot = user_lexicon_.TakeSnapshot();
    // The Dict lazy word set is mutable state shared with candidate
    // generation (which also runs under mu_): force its one-time build here
    // so the per-word contains_word calls below are read-only lookups.
    if (snapshot.v2_enabled && !snapshot.counts.empty()) {
      (void)dict_.contains_word(snapshot.counts.begin()->first);
    }
  }
  // Heavy part outside mu_: static-membership probe per word (cheap O(1)
  // after the build above), sorting and JSON construction.
  if (snapshot.v2_enabled && !snapshot.counts.empty()) {
    for (const auto& entry : snapshot.counts) {
      if (dict_.contains_word(entry.first)) snapshot.static_words.insert(entry.first);
    }
  }
  json = UserLexicon::SerializeSnapshot(snapshot);
  const UserWordsWriteTestHook hook = g_user_words_write_test_hook.load(std::memory_order_acquire);
  if (hook != nullptr) hook();
  return UserLexicon::WriteAtomic(path, json);
}

// Write-behind loop: wakes on every dirty commit (and at least every 5 s), so
// the file lags memory by one write at most. Immediate flush (instead of a 5 s
// debounce) keeps the loss window far below the 500 ms hand-off that
// http_api's restart/ExitProcess path allows, since ExitProcess runs no
// destructors and cannot be hooked from here without touching http_api.cpp.
// A failed write keeps the state dirty but backs off (1,2,4,...,60 s); after
// kMaxPersistFailures consecutive failures the writer gives up until the next
// learned word, so a read-only/full disk neither spins nor hangs Flush.
void Backend::UserWordsPersistLoop() {
  std::unique_lock<std::mutex> lock(persist_mu_);
  while (!persist_stop_) {
    if (!persist_dirty_) {
      persist_cv_.wait_for(lock, std::chrono::seconds(5),
                           [this] { return persist_stop_ || persist_dirty_; });
      continue;
    }
    if (persist_failures_ >= MaxPersistFailures()) {
      // Gave up: wait for stop or a new learned word (MarkUserWordsDirty resets).
      persist_cv_.wait_for(lock, std::chrono::seconds(5), [this] {
        return persist_stop_ || persist_failures_ < MaxPersistFailures();
      });
      continue;
    }
    if (persist_failures_ > 0) {
      // Backoff after a failure (new dirty signals do not shorten it).
      persist_cv_.wait_for(lock, PersistBackoff(persist_failures_),
                           [this] { return persist_stop_; });
      if (persist_stop_) return;
    }
    persist_dirty_ = false;
    persist_busy_ = true;
    lock.unlock();
    const bool ok = WriteUserWords();
    lock.lock();
    persist_busy_ = false;
    if (ok) {
      persist_failures_ = 0;
    } else {
      persist_dirty_ = true;
      ++persist_failures_;
      if (persist_failures_ >= MaxPersistFailures()) {
        std::fprintf(stderr,
                     "backend: user-words write failed %d times; giving up until the next "
                     "learned word\n",
                     persist_failures_);
      }
    }
    persist_cv_.notify_all();
  }
}

void SetUserWordsFlushTimeoutForTest(std::chrono::milliseconds timeout) {
  g_user_words_flush_timeout_ms.store(timeout.count());
}

void SetUserWordsPersistMaxFailuresForTest(int max_failures) {
  g_persist_max_failures_for_test.store(max_failures > 0 ? max_failures : 0);
}

void SetUserWordsPersistBackoffForTest(std::chrono::milliseconds base) {
  g_persist_backoff_base_ms_for_test.store(base.count() > 0 ? base.count() : 0);
}

void SetUserWordsWriteTestHookForTest(UserWordsWriteTestHook hook) {
  g_user_words_write_test_hook.store(hook, std::memory_order_release);
}

void SetSentenceStateTestHookForTest(SentenceStateTestHook hook) {
  g_sentence_state_test_hook.store(hook, std::memory_order_release);
}

bool Backend::FlushUserWords() {
  {
    std::unique_lock<std::mutex> lock(persist_mu_);
    if (persist_thread_.joinable()) {
      // Nudge the writer, then wait (bounded) until it is neither busy nor
      // holding unsaved state. Timeout or a given-up writer returns false
      // instead of blocking the caller forever.
      persist_cv_.notify_all();
      const bool done = persist_cv_.wait_for(lock, UserWordsFlushTimeout(), [this] {
        return (!persist_dirty_ && !persist_busy_) ||
               persist_failures_ >= MaxPersistFailures() || persist_stop_;
      });
      if (!done || persist_failures_ >= MaxPersistFailures()) return false;
    }
  }
  return WriteUserWords();
}

bool Backend::init(const std::string& model_path, const DeviceInfo& device,
                   const std::string& assets_dir, std::uint32_t context_size,
                   int context_slots) {
  device_ = device;
  if (!dict_.load(assets_dir + "/dict/ms_dict.tsv")) {
    std::fprintf(stderr, "backend: failed to load dict from %s\n", assets_dir.c_str());
    return false;
  }
  if (!ci_.load(assets_dir + "/pinyin/8105.dict.yaml", assets_dir + "/pinyin/41448.dict.yaml",
                dict_)) {
    std::fprintf(stderr, "backend: failed to load char index\n");
    return false;
  }
  if (!charset_.load(assets_dir)) {
    std::fprintf(stderr, "backend: charset conversion disabled (tables missing)\n");
  }
  op_.syllable_pair_score = [this](const std::string& a, const std::string& b) {
    return dict_.syllable_pair_score(a, b);
  };
  op_.syllable_score = [this](const std::string& s) { return dict_.syllable_score(s); };

  EngineOptions opt;
  opt.model_path = model_path;
  opt.device = device;
  opt.context_size = context_size;
  opt.context_slots = context_slots;
  if (!engine_.load(opt)) return false;

  mi_.build(engine_, ci_, dict_);
  ce_ = std::make_unique<CandidateEngine>(dict_, ci_, &mi_);
  if (!english_.load(assets_dir + "/dict/en_words.txt")) {
    std::fprintf(stderr, "backend: English lexicon missing; mixed input disabled\n");
  }
  if (!user_words_path_.empty()) user_lexicon_.Load(user_words_path_, &ci_);

  // Prompt injection: static-duplicate filter only when V2=1 (projection, not storage).
  std::string prompt = kBasePrompt;
  const auto prompt_words =
      UserLexicon::BuildPromptWords(user_lexicon_.counts(), dict_, 50, user_lexicon_.v2_enabled());
  if (!prompt_words.empty()) {
    prompt += "\n用户词库（这些是用户常用词，应优先作为候选）：";
    for (std::size_t i = 0; i < prompt_words.size(); ++i) {
      if (i) prompt += "、";
      prompt += prompt_words[i];
    }
  }

  prompt_tokens_ = engine_.build_prompt(prompt);
  prompt_result_ = engine_.eval_next(prompt_tokens_);
  // The node backend historically evaluated the system prompt twice at startup
  // (createImeEngine's initCtx plus setPromptUserWords' initCtx), so its KV context
  // was the prompt twice. A single prompt is the default now: the duplicate halved
  // the usable context and only strengthened the 0.3B model's homophone ranking.
  // LLM_IME_PROMPT_DEDUP=0 restores the historical double injection; the doubled
  // list is what reset trims to.
  const char* prompt_dedup = std::getenv("LLM_IME_PROMPT_DEDUP");
  if (prompt_dedup != nullptr && std::string(prompt_dedup) == "0") {
    const std::vector<llama_token> single = prompt_tokens_;
    // Only double when the second evaluation actually landed: on a full context
    // eval_next() returns an empty result and rolls the KV back, so doubling the
    // metadata here would leave prompt_tokens_/context_tokens_/reset_context ahead
    // of the real KV.
    if (!single.empty()) {
      std::vector<float> second = engine_.eval_next(single);
      if (!second.empty()) {
        prompt_result_ = std::move(second);
        prompt_tokens_.insert(prompt_tokens_.end(), single.begin(), single.end());
      } else {
        std::fprintf(stderr,
                     "backend: prompt dedup =0 second eval failed (n_past=%d n_ctx=%u); "
                     "keeping the single prompt\n",
                     static_cast<int>(engine_.n_past()), engine_.n_ctx());
      }
    }
  }
  last_result_ = prompt_result_;
  context_tokens_ = prompt_tokens_;
  commit_offset_ = engine_.n_past();
  ready_at_ms_ = NowMs();
  active_session_ = "default";
  sessions_.clear();
  Session initial;
  initial.context_tokens = context_tokens_;
  initial.commit_offset = commit_offset_;
  initial.last_result = last_result_;
  initial.updated_at_ms = ready_at_ms_;
  sessions_.emplace(active_session_, std::move(initial));
  std::printf("backend: dict=%zu chars=%zu model_tokens=%zu prompt=%zu device=%s\n", dict_.size(),
              ci_.symbol_count(), mi_.indexed_tokens(), prompt_tokens_.size(),
              DeviceKindName(device.kind));
  return true;
}

void Backend::apply_settings(const Settings& settings) {
  std::lock_guard<std::mutex> guard(mu_);
  punct_style_ = settings.punct_style;
  charset_mode_ = settings.charset;
  op_.jianpin = settings.jianpin;
  op_.fuzzy = settings.fuzzy;
  op_.auto_correct = settings.auto_correct;
  op_.shuangpin = settings.shuangpin;
}

std::string Backend::punct_style() const {
  std::lock_guard<std::mutex> guard(mu_);
  return punct_style_;
}

std::uint32_t Backend::context_size() const {
  std::lock_guard<std::mutex> guard(mu_);
  return engine_.n_ctx();
}

std::uint32_t Backend::context_slots() const {
  std::lock_guard<std::mutex> guard(mu_);
  return engine_.n_seq_max();
}

std::size_t Backend::prompt_token_count() const {
  std::lock_guard<std::mutex> guard(mu_);
  return prompt_tokens_.size();
}

void Backend::reset_context() {
  engine_.seq_rm(static_cast<llama_pos>(prompt_tokens_.size()), -1);
  last_result_ = prompt_result_;
  commit_offset_ = static_cast<llama_pos>(prompt_tokens_.size());
  context_tokens_ = prompt_tokens_;
  committed_tail_.clear();
  last_context_.clear();
  auto it = sessions_.find(active_session_.empty() ? "default" : active_session_);
  if (it != sessions_.end()) {
    it->second.context_tokens = prompt_tokens_;
    it->second.commit_offset = static_cast<llama_pos>(prompt_tokens_.size());
    it->second.last_result = prompt_result_;
    it->second.committed_tail.clear();
    it->second.last_context.clear();
    it->second.kv.clear();
    it->second.kv.shrink_to_fit();
    it->second.has_kv = false;
    it->second.updated_at_ms = NowMs();
  }
}

void Backend::save_live_session() {
  Session& session = sessions_[active_session_.empty() ? "default" : active_session_];
  session.context_tokens = context_tokens_;
  session.commit_offset = commit_offset_;
  session.last_result = last_result_;
  session.committed_tail = committed_tail_;
  session.last_context = last_context_;
  session.kv = engine_.save_seq_state();
  session.has_kv = !session.kv.empty();
  session.updated_at_ms = NowMs();
}

bool Backend::load_session_state(Session& session) {
  if (!session.has_kv || session.kv.empty()) return false;
  const bool loaded = engine_.load_seq_state(session.kv);
  // The engine now owns the live KV: release the snapshot copy (success or failure)
  // so the active session does not hold a duplicate snapshot plus a stale entry.
  session.kv.clear();
  session.kv.shrink_to_fit();
  session.has_kv = false;
  if (!loaded) {
    // A corrupt/truncated snapshot leaves the KV empty (Engine::load_seq_state
    // guarantees that). Do not let the previous session's metadata keep claiming a
    // valid prompt prefix: replay_session() must rebuild the prompt from scratch.
    context_tokens_.clear();
    committed_tail_.clear();
    last_context_.clear();
    engine_.set_n_past(0);
    return false;
  }
  context_tokens_ = session.context_tokens;
  commit_offset_ = session.commit_offset;
  last_result_ = session.last_result;
  committed_tail_ = session.committed_tail;
  last_context_ = session.last_context;
  engine_.set_n_past(static_cast<llama_pos>(context_tokens_.size()));
  return true;
}

// Fallback when a session has no KV snapshot (evicted or never saved): reuse the live
// prompt KV prefix when valid, then replay the committed text (clamped to the window).
void Backend::replay_session(Session& session) {
  const auto prompt_pos = static_cast<llama_pos>(prompt_tokens_.size());
  if (PromptPrefixInKv(engine_, prompt_tokens_, context_tokens_)) {
    engine_.seq_rm(prompt_pos, -1);
  } else {
    engine_.seq_rm(0, -1);
    if (!prompt_tokens_.empty()) engine_.eval_next(prompt_tokens_);
  }
  last_result_ = prompt_result_;
  context_tokens_ = prompt_tokens_;
  commit_offset_ = prompt_pos;
  committed_tail_ = session.committed_tail;
  last_context_ = session.last_context;
  if (!committed_tail_.empty()) {
    auto tokens = engine_.tokenize(committed_tail_, false, false);
    const std::uint32_t n_ctx = engine_.n_ctx();
    const std::size_t max_count = n_ctx > 64 ? static_cast<std::size_t>(n_ctx) - 64
                                             : static_cast<std::size_t>(n_ctx);
    const std::size_t budget =
        max_count > prompt_tokens_.size() ? max_count - prompt_tokens_.size() : 0;
    if (tokens.size() > budget) {
      std::size_t start = tokens.size() - budget;
      start = AlignUtf8TokenStart(engine_, tokens, start);
      tokens.erase(tokens.begin(), tokens.begin() + static_cast<std::ptrdiff_t>(start));
      // Keep the textual tail describing exactly the tokens that go into the KV
      // (same rule as trim_context_if_needed): committed_tail64() and
      // save_live_session() must not feed the model text the KV never saw, which
      // would resurrect trimmed text whenever the retained tail is < 64 chars.
      committed_tail_ = tokens.empty() ? std::string() : engine_.detokenize(tokens);
    }
    if (!tokens.empty()) {
      auto probs = engine_.eval_next(tokens);
      if (!probs.empty()) {
        last_result_ = std::move(probs);
        context_tokens_.insert(context_tokens_.end(), tokens.begin(), tokens.end());
        commit_offset_ = engine_.n_past();
      } else {
        // eval_next is atomic: the KV still ends at the prompt, so drop the tail
        // metadata instead of claiming tokens that were never evaluated.
        committed_tail_.clear();
      }
    }
  }
  session.context_tokens = context_tokens_;
  session.commit_offset = commit_offset_;
  session.last_result = last_result_;
  session.committed_tail = committed_tail_;
}

SessionSwitch Backend::activate_session_locked(const std::string& raw_id) {
  const std::string id = raw_id.empty() ? "default" : raw_id;
  SessionSwitch result;
  result.id = id;
  if (id != active_session_) {
    const double started = static_cast<double>(NowMs());
    save_live_session();
    auto it = sessions_.find(id);
    if (it == sessions_.end()) {
      Session session;
      session.context_tokens = prompt_tokens_;
      session.commit_offset = static_cast<llama_pos>(prompt_tokens_.size());
      session.last_result = prompt_result_;
      session.updated_at_ms = NowMs();
      it = sessions_.emplace(id, std::move(session)).first;
      result.created = true;
    }
    result.from_snapshot = load_session_state(it->second);
    if (!result.from_snapshot) replay_session(it->second);
    active_session_ = id;
    it->second.updated_at_ms = NowMs();
    result.activated = true;
    result.took_ms = NowMs() - started;
  }

  // Unified session retention: expire inactive sessions after 15 minutes, then cap
  // inactive entries at 32 (oldest first). The active session is never evicted.
  constexpr std::uint64_t kSessionTtlMs = 15ULL * 60ULL * 1000ULL;
  constexpr std::size_t kMaxInactiveSessions = 32;
  const std::uint64_t now = NowMs();
  for (auto sit = sessions_.begin(); sit != sessions_.end();) {
    if (sit->first != active_session_ && now > sit->second.updated_at_ms &&
        now - sit->second.updated_at_ms > kSessionTtlMs) {
      sit = sessions_.erase(sit);
    } else {
      ++sit;
    }
  }
  std::vector<std::pair<std::uint64_t, std::string>> inactive;
  for (const auto& entry : sessions_) {
    if (entry.first != active_session_) {
      inactive.emplace_back(entry.second.updated_at_ms, entry.first);
    }
  }
  if (inactive.size() > kMaxInactiveSessions) {
    std::sort(inactive.begin(), inactive.end());
    const std::size_t remove_count = inactive.size() - kMaxInactiveSessions;
    for (std::size_t i = 0; i < remove_count; ++i) {
      sessions_.erase(inactive[i].second);
    }
  }

  // Cap per-session KV snapshots (oldest first); the session's text stays for replay.
  constexpr std::size_t kMaxSnapshots = 4;
  std::size_t snapshots = 0;
  for (const auto& entry : sessions_) {
    if (entry.second.has_kv) ++snapshots;
  }
  if (snapshots > kMaxSnapshots) {
    std::vector<std::pair<std::uint64_t, std::string>> oldest;
    for (const auto& entry : sessions_) {
      if (entry.first == active_session_ || !entry.second.has_kv) continue;
      oldest.emplace_back(entry.second.updated_at_ms, entry.first);
    }
    std::sort(oldest.begin(), oldest.end());
    for (const auto& item : oldest) {
      if (snapshots <= kMaxSnapshots) break;
      Session& session = sessions_[item.second];
      session.kv.clear();
      session.kv.shrink_to_fit();
      session.has_kv = false;
      --snapshots;
    }
  }
  result.session_count = sessions_.size();
  return result;
}

void Backend::ensure_session(const std::string& id) { activate_session_locked(id); }

std::size_t ComputeRetainedUserTokens(std::size_t prompt_len, std::uint32_t n_ctx) {
  const std::size_t max_count =
      n_ctx > 64 ? static_cast<std::size_t>(n_ctx) - 64 : static_cast<std::size_t>(n_ctx);
  const std::size_t trigger = static_cast<std::size_t>(max_count * 0.9);
  // Keep a hysteresis margin below the trigger (at least 128 tokens or 20% of the
  // window) so the trimmed context cannot immediately re-trigger on the next commit.
  const std::size_t hysteresis = std::max<std::size_t>(128, max_count / 5);
  const std::size_t safe_ceiling =
      trigger > hysteresis ? trigger - hysteresis : trigger / 2;
  constexpr std::size_t kMinUserTail = 512;
  if (prompt_len > safe_ceiling) {
    // Degenerate window (review P2): the prompt alone is past the hysteresis ceiling
    // (tiny context or very long system prompt), so "strictly below the trigger with a
    // full margin" is impossible no matter how much user text is dropped. Degraded
    // policy: keep half of the room left before the decode reserve so a commit is not
    // discarded in full on every trim; never plan past the reserve. When the prompt
    // alone crosses the trigger trim still re-runs on each commit - unavoidable while
    // the system prompt is kept intact (it is never truncated).
    const std::size_t room = max_count > prompt_len ? max_count - prompt_len : 0;
    return room / 2;
  }
  const std::size_t target = std::max(max_count / 4, prompt_len + kMinUserTail);
  const std::size_t capped = std::min(target, safe_ceiling);
  return capped > prompt_len ? capped - prompt_len : 0;
}

// Incremental context cap: when the KV reaches 90% of the context window, rebuild the
// prompt plus the most recent committed tokens. ComputeRetainedUserTokens targets 25%
// of the generation window with a 512-token user floor, then caps below the trigger
// by a hysteresis margin max(128, max_count/5) so a trim cannot immediately re-trigger
// on the next commit; in the degenerate window (the prompt alone is past that ceiling)
// it keeps half of the remaining room (room/2) instead and trim may re-run on every
// commit. The system prompt and the tail of the conversation survive and refreshes
// stay rare; the node engine erases a middle range instead. No semantic compression.
bool Backend::trim_context_if_needed() {
  const std::uint32_t n_ctx = engine_.n_ctx();
  if (n_ctx == 0) return false;
  const std::size_t max_count = n_ctx > 64 ? n_ctx - 64 : n_ctx;
  const std::size_t trigger = static_cast<std::size_t>(max_count * 0.9);
  if (context_tokens_.size() <= trigger) return false;
  const std::size_t prompt_len = prompt_tokens_.size();
  const std::size_t keep = ComputeRetainedUserTokens(prompt_len, n_ctx);
  std::size_t start =
      context_tokens_.size() > keep ? context_tokens_.size() - keep : prompt_len;
  if (start < prompt_len) start = prompt_len;
  start = AlignUtf8TokenStart(engine_, context_tokens_, start);
  std::vector<llama_token> tail(context_tokens_.begin() + static_cast<std::ptrdiff_t>(start),
                                context_tokens_.end());
  const bool prefix_valid = PromptPrefixInKv(engine_, prompt_tokens_, context_tokens_);
  if (prefix_valid) {
    engine_.seq_rm(static_cast<llama_pos>(prompt_len), -1);
  } else {
    engine_.seq_rm(0, -1);
    if (!prompt_tokens_.empty()) engine_.eval_next(prompt_tokens_);
  }
  std::vector<float> probs = tail.empty() ? prompt_result_ : engine_.eval_next(tail);
  if (!probs.empty()) {
    last_result_ = std::move(probs);
  } else {
    // eval_next is atomic: on failure the KV ends at the prompt, so do not claim
    // tail tokens that were never evaluated and drop the stale pre-trim prior -
    // the next candidates would otherwise rank against a distribution of the
    // longer context the KV no longer holds.
    last_result_ = prompt_result_;
    tail.clear();
  }
  context_tokens_ = prompt_tokens_;
  context_tokens_.insert(context_tokens_.end(), tail.begin(), tail.end());
  commit_offset_ = engine_.n_past();
  committed_tail_ = tail.empty() ? std::string() : engine_.detokenize(tail);
  last_context_.clear();
  std::printf("backend: context trimmed to %zu tokens\n", context_tokens_.size());
  return true;
}

SessionSwitch Backend::activate_session(const std::string& id) {
  std::lock_guard<std::mutex> guard(mu_);
  return activate_session_locked(id);
}

std::size_t Backend::session_count() {
  std::lock_guard<std::mutex> guard(mu_);
  return sessions_.size();
}

std::size_t Backend::user_word_count() {
  std::lock_guard<std::mutex> guard(mu_);
  return user_lexicon_.counts().size();
}

void Backend::note_candidates(const std::string& keys, const std::vector<Candidate>& cands) {
  const double now = static_cast<double>(NowMs());
  if (last_key_time_ms_ < 0 || Utf8Length(keys) == 1) {
    last_key_time_ms_ = now;
    last_zi_time_ms_ = now;
  } else {
    LimitPush(key_delta_times_, now - last_key_time_ms_);
    last_key_time_ms_ = now;
  }
  last_candidates_.clear();
  last_candidates_.reserve(cands.size());
  for (const auto& c : cands) last_candidates_.push_back(c.word);
  last_candidates_time_ms_ = now;
}

void Backend::note_commit(const std::string& text, bool is_new, bool committed) {
  const double now = static_cast<double>(NowMs());
  const double units = static_cast<double>(std::max<std::size_t>(1, Utf8Length(text)));
  if (is_new) {
    if (last_zi_time_ms_ >= 0) LimitPush(zi_delta_times_, (now - last_zi_time_ms_) / units);
    last_zi_time_ms_ = -1;
    last_key_time_ms_ = -1;
    zi_count_ += Utf8Length(text);
  }
  if (committed) {
    auto it = std::find(last_candidates_.begin(), last_candidates_.end(), text);
    if (it != last_candidates_.end() && last_candidates_time_ms_ != 0) {
      const int offset = static_cast<int>(std::distance(last_candidates_.begin(), it));
      LimitPush(offset_times_[offset], now - last_candidates_time_ms_);
    }
  }
  last_candidates_.clear();
  last_candidates_time_ms_ = 0;
}

namespace {

// Restores the sentence-completion entry state (KV position + prior
// distribution) on every exit path, including an exception thrown from the
// decode loop (filter_by_pinyin and eval_next are not noexcept): without it a
// throw would leave the KV advanced past restore_pos and the next commit would
// rank against a half-advanced state.
class SentenceStateGuard {
 public:
  SentenceStateGuard(Engine& engine, llama_pos pos, std::vector<float>& last_result)
      : engine_(engine), pos_(pos), last_result_(last_result), saved_(last_result) {}
  ~SentenceStateGuard() {
    engine_.seq_rm(pos_, -1);
    last_result_ = std::move(saved_);
  }
  SentenceStateGuard(const SentenceStateGuard&) = delete;
  SentenceStateGuard& operator=(const SentenceStateGuard&) = delete;

 private:
  Engine& engine_;
  llama_pos pos_;
  std::vector<float>& last_result_;
  std::vector<float> saved_;
};

}  // namespace

bool Backend::complete_sentence(const ModelIndex::Match& seed, const ZiIndL& rest,
                                SentenceCompletion* out) {
  if (rest.empty() || seed.text.empty()) return false;
  // M21 R2: the cancel gate arms only inside the sentence-completion loop
  // (nested scope reuses the dispatch epoch). ensure_session/replay_session,
  // commit, trim and HTTP stay outside any armed scope, so their eval_next
  // never sees an empty result and KV/metadata stay consistent.
  const DecodeCancelScope cancel_scope(true);
  const llama_pos restore_pos = engine_.n_past();
  const SentenceStateGuard restore_guard(engine_, restore_pos, last_result_);
  const SentenceStateTestHook hook =
      g_sentence_state_test_hook.load(std::memory_order_acquire);
  if (hook != nullptr) hook(last_result_);
  std::string word = seed.text;
  std::vector<ZiIndAndKey> matched = seed.py;
  double prob = seed.prob;
  std::size_t used = 0;
  std::size_t steps = 1;  // the seed eval below
  const auto deadline = std::chrono::steady_clock::now() + kCompleteSentenceTimeBudget;
  std::vector<float> probs = engine_.eval_next({seed.token});
  bool ok = false;
  while (used < rest.size() && !probs.empty()) {
    ZiIndL remaining(rest.begin() + static_cast<std::ptrdiff_t>(used), rest.end());
    auto matches = mi_.filter_by_pinyin(remaining, probs);
    if (matches.empty()) break;
    const auto& m = matches.front();
    if (m.py.empty() || used + m.py.size() > rest.size()) break;
    word += m.text;
    matched.insert(matched.end(), m.py.begin(), m.py.end());
    prob *= m.prob;
    used += m.py.size();
    ok = true;
    if (used >= rest.size()) break;
    // Budget gate at an eval boundary: the completion covers only whole matched
    // groups and the KV ends exactly at the last evaluated token. The remaining
    // keys stay with the dictionary/DP candidates (candidates.cpp derives
    // remainkeys from matched.size()), so no half candidate is produced.
    if (steps >= kCompleteSentenceMaxSteps ||
        std::chrono::steady_clock::now() >= deadline) {
      break;
    }
    probs = engine_.eval_next({m.token});
    ++steps;
  }
  // restore_guard rewinds the KV and restores the prior at return.
  if (!ok) return false;
  out->word = std::move(word);
  out->matched = std::move(matched);
  out->prob = prob;
  return true;
}

std::vector<Candidate> Backend::generate(const std::string& keys) {
  auto cands = generate_raw(keys);
  charset_.convert_candidates(charset_mode_, cands);
  return cands;
}

std::string Backend::committed_tail64() const {
  auto chars = Utf8Chars(committed_tail_);
  if (chars.size() <= 64) return committed_tail_;
  std::string out;
  for (std::size_t i = chars.size() - 64; i < chars.size(); ++i) out += chars[i];
  return out;
}

std::vector<Candidate> Backend::generate_raw(const std::string& keys) {
  if (english_.loaded() && !op_.shuangpin) {
    const std::string tail = committed_tail64();
    const bool english_context = EndsWithEnglishText(tail);
    auto split = SplitMixedInput(keys, english_, english_context);
    // A whole 2-letter English word is English only when the context is English; in Chinese
    // context a strong jianpin word (my->没有, by->不要) keeps the pinyin pipeline.
    if (split && split->kind == MixedSplit::Kind::Literal && keys.size() <= 2 &&
        !english_context && IsShortEnglishWord(keys) &&
        short_key_has_strong_chinese_word(keys)) {
      split.reset();
    }
    if (split) return generate_mixed(*split);
  }
  return generate_pure(keys);
}

std::vector<Candidate> Backend::generate_pure(const std::string& keys) {
  SentenceCompleter completer = [this](const ModelIndex::Match& seed, const ZiIndL& rest,
                                       SentenceCompletion* out) {
    return complete_sentence(seed, rest, out);
  };
  // Session tail as an explicit per-call parameter (spec §4.4.4): UserLexicon holds no
  // session state, so session switching / reset isolation comes for free.
  const std::string tail = committed_tail64();
  auto segs = PinyinSegmentations(keys, op_);
  auto cands = ce_->generate(keys, op_, &last_result_, &completer, &user_lexicon_, &tail);
  append_english_tail(keys, cands);
  refine_english_first(keys, cands, segs);
  return cands;
}

std::vector<Candidate> Backend::generate_mixed(const MixedSplit& split) {
  const std::string tail = committed_tail64();
  // The env lambdas pass the lexicon (overlay + user-word floor) but NOT the tail: the
  // n-gram boost happens once at BuildMixedCandidates' exit (spec §4.4.3 sole owner).
  MixedEnv env{dict_,
               english_,
               [this](const std::string& segment_keys, bool use_model) {
                 if (!use_model) {
                   return ce_->generate(segment_keys, op_, nullptr, nullptr, &user_lexicon_,
                                        nullptr);
                 }
                 SentenceCompleter completer =
                     [this](const ModelIndex::Match& seed, const ZiIndL& rest,
                            SentenceCompletion* out) {
                       return complete_sentence(seed, rest, out);
                     };
                 return ce_->generate(segment_keys, op_, &last_result_, &completer,
                                      &user_lexicon_, nullptr);
               },
               [this](const std::string& segment_keys, bool no_correct) {
                 PinyinOptions op = op_;
                 if (no_correct) op.auto_correct = false;
                 return PinyinSegmentations(segment_keys, op);
               },
               &user_lexicon_, &tail};
  return BuildMixedCandidates(split.keys, split, env);
}

void Backend::append_english_tail(const std::string& keys,
                                  std::vector<Candidate>& cands) {
  if (!english_.loaded() || keys.size() < 2 || !english_.contains(keys)) return;
  for (const auto& cand : cands) {
    if (cand.word == keys) return;
  }
  Candidate tail;
  tail.word = keys;
  tail.score = 0.000005;
  tail.pinyin = {keys};
  tail.preedit = keys;
  tail.consumed_keys = keys.size();
  cands.push_back(std::move(tail));
}

void Backend::refine_english_first(const std::string& keys,
                                   std::vector<Candidate>& cands,
                                   const std::vector<PinyinSegmentation>& segs) {
  if (!english_.loaded() || op_.shuangpin) return;
  if (keys.size() < 3) return;
  for (char c : keys) {
    if (c < 'a' || c > 'z') return;
  }
  if (!english_.contains(keys) || !IsFullPinyin(keys)) return;
  if (!EndsWithEnglishText(committed_tail64())) return;
  std::string first_syllable;
  if (!segs.empty() && !segs[0].groups.empty() && !segs[0].groups[0].empty()) {
    first_syllable = segs[0].groups[0][0].ind;
  }
  if (!first_syllable.empty() && last_result_.size() > 0) {
    const double prior = mi_.pinyin_mass(first_syllable, last_result_);
    if (prior >= 0.02) return;  // the model expects Chinese
  }
  for (std::size_t i = 0; i < cands.size(); ++i) {
    if (cands[i].word != keys) continue;
    Candidate english = std::move(cands[i]);
    english.score = 1.0;
    cands.erase(cands.begin() + static_cast<std::ptrdiff_t>(i));
    cands.insert(cands.begin(), std::move(english));
    return;
  }
}

bool Backend::short_key_has_strong_chinese_word(const std::string& keys) {
  const auto segs = PinyinSegmentations(keys, op_);
  if (segs.empty() || segs[0].groups.size() < 2) return false;
  std::vector<std::string> primary;
  SyllableLattice lattice;
  bool has_alt = false;
  for (const auto& group : segs[0].groups) {
    if (group.empty()) return false;
    primary.push_back(group[0].ind);
    std::unordered_set<std::string> set;
    for (const auto& item : group) set.insert(item.ind);
    if (set.size() > 1) has_alt = true;
    lattice.push_back(std::move(set));
  }
  auto hits = dict_.lookup_words(primary, 1, has_alt ? &lattice : nullptr);
  if (hits.empty()) return false;
  return hits[0].syllables.size() == segs[0].groups.size() && hits[0].freq >= 200000.0;
}

MsgValue Backend::candidates_msg(const std::vector<Candidate>& cands) {
  MsgValue arr = MsgValue::Array();
  arr.items.reserve(cands.size());
  for (const auto& c : cands) {
    MsgValue obj = MsgValue::Map();
    AddString(obj, "word", c.word);
    AddDouble(obj, "score", c.score);
    MsgValue py = MsgValue::Array();
    for (const auto& s : c.pinyin) py.items.push_back(MsgValue::String(s));
    obj.members.emplace_back("pinyin", std::move(py));
    MsgValue rest = MsgValue::Array();
    for (const auto& s : c.remainkeys) rest.items.push_back(MsgValue::String(s));
    obj.members.emplace_back("remainkeys", std::move(rest));
    AddString(obj, "preedit", c.preedit);
    AddUInt(obj, "consumedkeys", c.consumed_keys);
    if (c.model_prob >= 0) AddDouble(obj, "modelProb", c.model_prob);
    if (c.model_sentence) obj.members.emplace_back("modelSentence", MsgValue::Bool(true));
    arr.items.push_back(std::move(obj));
  }
  MsgValue resp = MsgValue::Map();
  resp.members.emplace_back("candidates", std::move(arr));
  return resp;
}

MsgValue Backend::handle_candidates(const Request& req, bool binary) {
  ensure_session(req.session_id);
  auto cands = generate(req.keys);
  note_candidates(req.keys, cands);
  std::vector<WireCandidate> wire;
  wire.reserve(cands.size());
  for (const auto& c : cands) wire.push_back({c.word, c.consumed_keys});
  auto packed = PackCandidates(wire, req.page, req.page_size);

  std::string format = req.format.empty() ? (binary ? "packed" : "json") : req.format;
  MsgValue resp = MsgValue::Map();
  AddString(resp, "punctStyle", punct_style_);
  AddUInt(resp, "total", packed.total);
  AddUInt(resp, "count", packed.list.size());
  if (format == "packed") {
    AddString(resp, "cand", packed.cand);
  } else {
    MsgValue arr = MsgValue::Array();
    for (const auto& w : packed.list) {
      if (binary) {
        MsgValue pair = MsgValue::Array();
        pair.items.push_back(MsgValue::String(w.word));
        pair.items.push_back(MsgValue::UInt(w.consumedkeys));
        arr.items.push_back(std::move(pair));
      } else {
        MsgValue obj = MsgValue::Map();
        AddString(obj, "word", w.word);
        AddUInt(obj, "consumedkeys", w.consumedkeys);
        arr.items.push_back(std::move(obj));
      }
    }
    resp.members.emplace_back("candidates", std::move(arr));
  }
  return resp;
}

MsgValue Backend::handle_commit(const Request& req) {
  ensure_session(req.session_id);
  std::string new_text;
  bool nt = req.new_;
  const std::string& text = req.text;
  const std::string last_context_before = last_context_;
  bool update_matched = false;
  if (req.update) {
    if (text.rfind(last_context_, 0) == 0) {
      new_text = text.substr(last_context_.size());
      last_context_ = text;
      update_matched = true;
    } else {
      new_text = text;
      nt = true;
    }
  }
  if (nt) {
    last_context_.clear();
    if (!req.update) new_text = text;
  }
  MsgValue resp = MsgValue::Map();
  AddString(resp, "punctStyle", punct_style_);
  MsgValue committed = MsgValue::Nil();
  // Capture the committed tail BEFORE the append: n-gram learning consumes it below
  // (spec §4.4.1 — the learn call happens after the append otherwise).
  const std::string tail_before = committed_tail_;
  if (!new_text.empty()) {
    auto tokens = engine_.tokenize(new_text, false, false);
    if (!tokens.empty()) {
      // Adapt an oversized commit to the window instead of failing it: the
      // user's text must never be dropped because it is large. Same rule as
      // replay_session/trim_context_if_needed - keep the most recent tokens in
      // front of the 64-token decode reserve, starting on a UTF-8 character
      // boundary. The base is the live KV position, not the prompt length: a
      // previously committed tail already occupies the window.
      const std::uint32_t n_ctx = engine_.n_ctx();
      const std::size_t max_count = n_ctx > 64 ? static_cast<std::size_t>(n_ctx) - 64
                                               : static_cast<std::size_t>(n_ctx);
      const auto remaining_room = [&]() {
        const std::size_t pos = static_cast<std::size_t>(commit_offset_);
        return max_count > pos ? max_count - pos : 0;
      };
      // Textual tail describing the KV right before this commit. A trim below
      // rebuilds it from the surviving KV, so it then becomes the new base.
      std::string tail_base = tail_before;
      if (tokens.size() > remaining_room()) {
        // The window can be parked at the decode reserve with nothing left for
        // this commit. Trim once before adapting: the retained policy normally
        // frees room, and discarding the whole commit would lose user text.
        // Only when room is still zero afterwards does the commit fail (the
        // prompt alone can exhaust a degenerate window; it is never truncated).
        if (trim_context_if_needed()) tail_base = committed_tail_;
        const std::size_t room = remaining_room();
        if (tokens.size() > room) {
          std::size_t start = tokens.size() - room;
          start = AlignUtf8TokenStart(engine_, tokens, start);
          tokens.erase(tokens.begin(), tokens.begin() + static_cast<std::ptrdiff_t>(start));
          // Keep the textual tail describing exactly the tokens that go into the
          // KV (same invariant as replay/trim): committed_tail64() and
          // save_live_session() must not feed the model text the KV never saw.
          committed_tail_ = tail_base + engine_.detokenize(tokens);
        } else {
          committed_tail_ = tail_base + new_text;
        }
      } else {
        committed_tail_ = tail_before + new_text;
      }
      if (!tokens.empty()) {
        engine_.seq_rm(commit_offset_, -1);
        auto probs = engine_.eval_next(tokens);
        if (!probs.empty()) {
          last_result_ = std::move(probs);
          commit_offset_ = engine_.n_past();
          context_tokens_.insert(context_tokens_.end(), tokens.begin(), tokens.end());
          committed = MsgValue::String(new_text);
          trim_context_if_needed();
        } else {
          // eval_next is atomic: the KV was rolled back to commit_offset_. Do not
          // advance context_tokens_/commit_offset_ with tokens the KV never saw, and
          // drop the tail text too so candidates stay consistent with the KV.
          committed_tail_ = tail_base;
        }
      } else {
        // Nothing entered the KV (no room even after the trim): keep the tail
        // matching the KV instead of claiming the dropped text.
        committed_tail_ = tail_base;
      }
    } else {
      // Text without tokens keeps the old behaviour: it stays in the textual tail.
      committed_tail_ += new_text;
    }
  }
  // A failed (or empty-token) commit never reached the KV: undo the update-mode
  // advance, or a client retry with the same text sends an empty new_text and
  // the failed segment never enters the KV.
  if (update_matched && committed.type != MsgValue::Type::String) {
    last_context_ = last_context_before;
  }
  note_commit(nt ? text : new_text, nt, committed.type == MsgValue::Type::String);
  if (req.learn && nt && committed.type == MsgValue::Type::String) {
    // Memory update under mu_ only; the background writer owns the file.
    if (user_lexicon_.ObserveCommit(tail_before, new_text, ci_) &&
        !user_words_path_.empty()) {
      MarkUserWordsDirty();
    }
  }
  AddString(resp, "message", "文本提交成功");
  resp.members.emplace_back("committedText", std::move(committed));
  return resp;
}

MsgValue Backend::dispatch(const Request& req, bool binary) {
  std::lock_guard<std::mutex> guard(mu_);
  if (req.type == "candidates") return handle_candidates(req, binary);
  if (req.type == "commit") return handle_commit(req);
  if (req.type == "session") {
    ensure_session(req.session_id);
    MsgValue resp = MsgValue::Map();
    AddString(resp, "sessionId", active_session_);
    resp.members.emplace_back("ok", MsgValue::Bool(true));
    return resp;
  }
  if (req.type == "warmup") {
    ensure_session(req.session_id);
    MsgValue resp = MsgValue::Map();
    resp.members.emplace_back("ok", MsgValue::Bool(true));
    return resp;
  }
  if (req.type == "reset") {
    ensure_session(req.session_id);
    reset_context();
    MsgValue resp = MsgValue::Map();
    AddString(resp, "punctStyle", punct_style_);
    resp.members.emplace_back("ok", MsgValue::Bool(true));
    return resp;
  }
  if (req.type == "settings") {
    MsgValue resp = MsgValue::Map();
    AddString(resp, "punctStyle", punct_style_);
    return resp;
  }
  if (req.type == "update_settings") {
    // Punctuation style is the only setting the pipe path needs per keystroke.
    MsgValue resp = MsgValue::Map();
    AddString(resp, "punctStyle", punct_style_);
    return resp;
  }
  if (req.type == "start_backend") {
    MsgValue resp = MsgValue::Map();
    resp.members.emplace_back("ok", MsgValue::Bool(true));
    return resp;
  }
  return MakeError("unknown type");
}

MsgValue Backend::candidates_full(const std::string& session_id, const std::string& keys) {
  std::lock_guard<std::mutex> guard(mu_);
  ensure_session(session_id);
  auto cands = generate(keys);
  note_candidates(keys, cands);
  return candidates_msg(cands);
}

MsgValue Backend::user_data() {
  std::lock_guard<std::mutex> guard(mu_);
  return user_data_locked();
}

MsgValue Backend::user_data_locked() {
  MsgValue words = MsgValue::Array();
  std::vector<std::pair<std::string, int>> learned(user_lexicon_.counts().begin(),
                                                   user_lexicon_.counts().end());
  std::sort(learned.begin(), learned.end());
  for (const auto& entry : learned) {
    MsgValue item = MsgValue::Map();
    AddString(item, "word", entry.first);
    AddUInt(item, "count", static_cast<std::uint64_t>(entry.second));
    words.items.push_back(std::move(item));
  }
  MsgValue context = MsgValue::Array();
  context.items.reserve(context_tokens_.size());
  for (llama_token token : context_tokens_) {
    MsgValue entry = MsgValue::Map();
    AddString(entry, "t", Utf8Sanitize(engine_.token_piece(token)));
    entry.members.emplace_back("token", MsgValue::Int(static_cast<std::int64_t>(token)));
    context.items.push_back(std::move(entry));
  }
  MsgValue resp = MsgValue::Map();
  resp.members.emplace_back("words", std::move(words));
  resp.members.emplace_back("context", std::move(context));
  return resp;
}

MsgValue Backend::context_snapshot() {
  std::lock_guard<std::mutex> guard(mu_);
  MsgValue data = user_data_locked();
  MsgValue resp = MsgValue::Map();
  AddString(resp, "sessionId", active_session_.empty() ? "default" : active_session_);
  for (auto& member : data.members) resp.members.push_back(std::move(member));
  return resp;
}

MsgValue Backend::input_log() {
  std::lock_guard<std::mutex> guard(mu_);
  MsgValue resp = MsgValue::Map();
  MsgValue key_deltas = MsgValue::Array();
  for (double v : key_delta_times_) key_deltas.items.push_back(MsgValue::Double(v));
  resp.members.emplace_back("keyDeltaTimes", std::move(key_deltas));
  resp.members.emplace_back("lastKeyTime", last_key_time_ms_ < 0
                                               ? MsgValue::Nil()
                                               : MsgValue::Double(last_key_time_ms_));
  MsgValue zi_deltas = MsgValue::Array();
  for (double v : zi_delta_times_) zi_deltas.items.push_back(MsgValue::Double(v));
  resp.members.emplace_back("ziDeltaTimes", std::move(zi_deltas));
  resp.members.emplace_back("lastZiTime", last_zi_time_ms_ < 0
                                              ? MsgValue::Nil()
                                              : MsgValue::Double(last_zi_time_ms_));
  AddUInt(resp, "ziCount", zi_count_);
  MsgValue last_cands = MsgValue::Map();
  AddDouble(last_cands, "time", last_candidates_time_ms_);
  MsgValue cand_list = MsgValue::Array();
  for (const auto& w : last_candidates_) cand_list.items.push_back(MsgValue::String(w));
  last_cands.members.emplace_back("candidates", std::move(cand_list));
  resp.members.emplace_back("lastCandidates", std::move(last_cands));
  MsgValue offsets = MsgValue::Map();
  for (const auto& entry : offset_times_) {
    MsgValue times = MsgValue::Array();
    for (std::size_t i = 0; i < entry.second.size(); ++i) {
      times.items.push_back(MsgValue::Double(entry.second[i]));
    }
    offsets.members.emplace_back(std::to_string(entry.first), std::move(times));
  }
  resp.members.emplace_back("offsetTimes", std::move(offsets));
  return resp;
}

MsgValue Backend::status() {
  std::lock_guard<std::mutex> guard(mu_);
  MsgValue resp = MsgValue::Map();
  AddUInt(resp, "readyAt", ready_at_ms_);
  AddUInt(resp, "userWordCount", user_lexicon_.counts().size());
  AddUInt(resp, "contextTokenCount", context_tokens_.size());
  AddUInt(resp, "lastCandidateCount", last_candidates_.size());
  AddUInt(resp, "ziCount", zi_count_);
  return resp;
}

void Backend::set_user_words_path(const std::string& path) {
  // Flush pending learning before Load replaces the in-memory store with the
  // new file. FlushUserWords takes the persist locks and mu_ internally, so it
  // must run outside the mu_ guard below. A failed flush (timeout or a writer
  // that gave up) is logged; Load below then discards the unflushed words from
  // memory (the previous file on disk keeps the last successful persist).
  if (!FlushUserWords()) {
    std::fprintf(stderr, "backend: set_user_words_path: flush failed; unflushed learned words lost\n");
  }
  std::lock_guard<std::mutex> guard(mu_);
  user_words_path_ = path;
  // Before init() the dictionaries are not loaded yet; init() loads the file
  // instead. An empty path disables persistence without wiping learned words.
  if (!path.empty() && ci_.symbol_count() > 0) user_lexicon_.Load(path, &ci_);
  if (!path.empty()) StartUserWordsPersist();
}

std::string Backend::active_session_id() {
  std::lock_guard<std::mutex> guard(mu_);
  return active_session_.empty() ? "default" : active_session_;
}

}  // namespace llm_ime