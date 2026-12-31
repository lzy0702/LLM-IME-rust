// Context retention regression tests (M14).
//
// Part 1 (no model): ComputeRetainedUserTokens — the retention policy that replaces the
// former 75% tail rule: after the 90% trigger, the trim keeps the full system prompt plus
// the most recent committed user tokens; target total = max(max_count/4, prompt_len+512)
// capped below the trigger by a hysteresis margin max(128, max_count/5), so a trimmed
// context does not immediately re-trigger on the next commit. Degenerate window: when the
// prompt alone is past that ceiling the policy keeps half of the room left before the
// reserve (room/2) and the context may re-trigger on every commit (the prompt is never
// truncated). max_count = n_ctx - 64 (decode reserve).
//
// Part 2 (model): n_seq_max pinned to 1 regardless of the requested slots (1/2/8) with
// seq-0 decode and KV snapshot round-trip; n_batch cap + chunked long eval; UTF-8
// token-boundary alignment; backend
// trim end-to-end at ctx 1024 (steady state = prompt + policy keep), UTF-8-safe tail
// clamp, ctx 4096 no-trim, oversized-commit window adaptation, session save/restore, KV
// snapshot release after load, TTL/limit session eviction, replay prefix reuse and window
// overflow truncation, corrupt-snapshot load failure recovery, complete_sentence decode
// budget.
//
// ASCII only (the exe compiles without /utf-8; UTF-8 fixtures use hex escapes).
// exit 0 = pass, 1 = failure, 2 = usage / fixture precondition.
// usage: ime_context_test <model.gguf> [cpu|igpu|npu|dgpu] [assets-dir]
#define NOMINMAX
#include <windows.h>

#include <algorithm>
#include <chrono>
#include <cmath>
#include <cstdio>
#include <cstdlib>
#include <filesystem>
#include <stdexcept>
#include <string>
#include <utility>
#include <vector>

#include "backend.h"
#include "device.h"
#include "engine.h"
#include "json.h"
#include "protocol.h"

using namespace llm_ime;
namespace fs = std::filesystem;

namespace llm_ime {

struct BackendTestAccess {
  static bool SessionExists(Backend& b, const std::string& id) {
    return b.sessions_.find(id) != b.sessions_.end();
  }
  static bool SessionHasKv(Backend& b, const std::string& id) {
    auto it = b.sessions_.find(id);
    return it != b.sessions_.end() && it->second.has_kv;
  }
  static std::size_t SessionKvBytes(Backend& b, const std::string& id) {
    auto it = b.sessions_.find(id);
    return it == b.sessions_.end() ? 0
                                   : it->second.kv.capacity() * sizeof(std::uint8_t);
  }
  static void SetSessionUpdatedAt(Backend& b, const std::string& id, std::uint64_t ms) {
    auto it = b.sessions_.find(id);
    if (it != b.sessions_.end()) it->second.updated_at_ms = ms;
  }
  static void SetSessionCommittedTail(Backend& b, const std::string& id,
                                      const std::string& tail) {
    auto it = b.sessions_.find(id);
    if (it != b.sessions_.end()) it->second.committed_tail = tail;
  }
  static void ClearSessionKv(Backend& b, const std::string& id) {
    auto it = b.sessions_.find(id);
    if (it == b.sessions_.end()) return;
    it->second.kv.clear();
    it->second.kv.shrink_to_fit();
    it->second.has_kv = false;
  }
  // Turns a saved snapshot into a corrupt/truncated one so load_seq_state() fails.
  static bool CorruptSessionKv(Backend& b, const std::string& id) {
    auto it = b.sessions_.find(id);
    if (it == b.sessions_.end() || !it->second.has_kv || it->second.kv.empty()) return false;
    if (it->second.kv.size() > 8) {
      it->second.kv.resize(8);  // valid header prefix, truncated payload
    } else {
      it->second.kv[0] ^= 0xFF;  // too short to truncate: break the magic
    }
    return true;
  }
  static std::uint64_t TokensEvaluated(Backend& b) {
    return b.engine_.tokens_evaluated();
  }
  static llama_pos EngineNPast(Backend& b) { return b.engine_.n_past(); }
  static std::vector<llama_token> Tokenize(Backend& b, const std::string& s) {
    return b.engine_.tokenize(s, false, false);
  }
  static std::vector<llama_token> ContextTokens(Backend& b) {
    return b.context_tokens_;
  }
  static std::string CommittedTail(Backend& b) { return b.committed_tail_; }
  static std::string LastContext(Backend& b) { return b.last_context_; }
  static void SetLastContext(Backend& b, const std::string& context) {
    b.last_context_ = context;
  }
  static void CorruptPromptPrefix(Backend& b) {
    if (!b.context_tokens_.empty()) b.context_tokens_[0] = -1;
  }
  static std::vector<ModelIndex::Match> FilterByPinyin(Backend& b, const ZiIndL& input) {
    return b.mi_.filter_by_pinyin(input, b.last_result_);
  }
  static bool CompleteSentence(Backend& b, const ModelIndex::Match& seed, const ZiIndL& rest,
                               SentenceCompletion* out) {
    return b.complete_sentence(seed, rest, out);
  }
  static std::vector<float> LastResult(Backend& b) { return b.last_result_; }
  static void SetLastResult(Backend& b, std::vector<float> value) {
    b.last_result_ = std::move(value);
  }
  static std::string Detokenize(Backend& b, const std::vector<llama_token>& tokens) {
    return b.engine_.detokenize(tokens);
  }
  static std::string TokenPiece(Backend& b, llama_token token) {
    return b.engine_.token_piece(token);
  }
  static void SetContextTokens(Backend& b, const std::vector<llama_token>& tokens) {
    b.context_tokens_ = tokens;
  }
  static void SetPromptTokens(Backend& b, const std::vector<llama_token>& tokens) {
    b.prompt_tokens_ = tokens;
  }
  // Pushes the live KV to the decode reserve (max_count) so a following commit
  // finds room = 0. Filler is ASCII, so no UTF-8 boundary can be split.
  static void FillContextToMax(Backend& b) {
    const std::uint32_t n_ctx = b.engine_.n_ctx();
    const std::size_t max_count =
        n_ctx > 64 ? static_cast<std::size_t>(n_ctx) - 64 : static_cast<std::size_t>(n_ctx);
    const std::size_t pos = static_cast<std::size_t>(b.engine_.n_past());
    if (pos >= max_count) return;
    const std::vector<llama_token> unit = b.engine_.tokenize(" the", false, false);
    if (unit.empty()) return;
    std::vector<llama_token> pad;
    while (pad.size() < max_count - pos) {
      for (llama_token token : unit) {
        if (pad.size() >= max_count - pos) break;
        pad.push_back(token);
      }
    }
    const std::vector<float> probs = b.engine_.eval_next(pad);
    if (probs.empty()) return;
    b.last_result_ = probs;
    b.context_tokens_.insert(b.context_tokens_.end(), pad.begin(), pad.end());
    b.commit_offset_ = b.engine_.n_past();
  }
};

}  // namespace llm_ime

namespace {

int g_failures = 0;
// Set by the SentenceStateGuard test hook: proves the mid-call write ran, so a
// passed restore assertion cannot be vacuous.
bool g_hook_ran = false;

void Check(bool ok, const char* what) {
  if (!ok) {
    ++g_failures;
    std::printf("FAIL: %s\n", what);
  }
}

void CheckEq(std::size_t got, std::size_t want, const char* what) {
  if (got != want) {
    ++g_failures;
    std::printf("FAIL: %s (got %zu, want %zu)\n", what, got, want);
  }
}

std::string ExeDir() {
  char buf[MAX_PATH];
  const DWORD n = GetModuleFileNameA(nullptr, buf, MAX_PATH);
  if (n == 0 || n >= MAX_PATH) return {};
  return fs::path(buf).parent_path().string();
}

std::uint64_t NowMsForTest() {
  using namespace std::chrono;
  return static_cast<std::uint64_t>(
      duration_cast<milliseconds>(system_clock::now().time_since_epoch()).count());
}

std::string Repeat(const std::string& s, int n) {
  std::string out;
  for (int i = 0; i < n; ++i) out += s;
  return out;
}

// ---- part 1: retention policy fixtures (no model) ----

void RetentionFixtures() {
  struct Case {
    std::size_t prompt_len;
    std::uint32_t n_ctx;
    std::size_t want;
    const char* note;
  } cases[] = {
      // 1024: safe ceiling = trigger(864) - max(128, 960/5=192) = 672.
      {300, 1024, 372, "hysteresis ceiling"},
      {448, 1024, 224, "ceiling below old floor"},
      {449, 1024, 223, "cap suppresses floor"},
      {480, 1024, 192, "double prompt boundary"},
      {352, 1024, 320, "prompt=352 boundary"},
      {600, 1024, 72, "cap branch"},
      {960, 1024, 0, "prompt alone exhausts the budget"},
      {0, 1024, 512, "empty prompt"},
      // 4096 / 8192: 25% of the budget exceeds prompt+512 -> the target wins.
      {300, 4096, 708, "25% target at 4096"},
      {300, 8192, 1732, "25% target at 8192"},
      {2000, 4096, 512, "long prompt: floor wins at 4096"},
      {5000, 8192, 512, "very long prompt: cap at 8192"},
      // n_ctx <= 64: max_count = n_ctx, trigger too small -> safe ceiling = trigger/2.
      {100, 64, 0, "tiny context"},
  };
  for (const auto& c : cases) {
    const std::size_t got = ComputeRetainedUserTokens(c.prompt_len, c.n_ctx);
    if (got != c.want) {
      ++g_failures;
      std::printf("FAIL: retention (%zu,%u)=%zu want %zu [%s]\n", c.prompt_len, c.n_ctx, got,
                  c.want, c.note);
    }
  }

  // Hysteresis property: for representative prompt sizes at n_ctx=1024, the trimmed
  // total is strictly below the 90% trigger with the full hysteresis margin (192 tokens).
  const std::size_t max_count = 1024 - 64;
  const std::size_t trigger = static_cast<std::size_t>(max_count * 0.9);
  const std::size_t hysteresis = std::max<std::size_t>(128, max_count / 5);
  const std::size_t safe_ceiling = trigger - hysteresis;
  for (const std::size_t prompt_len : {std::size_t{352}, std::size_t{480},
                                       std::size_t{672}}) {
    const std::size_t keep = ComputeRetainedUserTokens(prompt_len, 1024);
    const std::size_t total = prompt_len + keep;
    if (!(total < trigger)) {
      ++g_failures;
      std::printf("FAIL: hysteresis prompt=%zu total=%zu !< trigger=%zu\n", prompt_len, total,
                  trigger);
    }
    if (trigger < total || trigger - total < hysteresis) {
      ++g_failures;
      std::printf("FAIL: hysteresis margin prompt=%zu total=%zu trigger=%zu want>=%zu\n",
                  prompt_len, total, trigger, hysteresis);
    }
  }

  // Degenerate property (prompt past the hysteresis ceiling): the full margin is
  // impossible, so the documented policy keeps half of the room left before the decode
  // reserve and never plans past it. The trimmed total may exceed the trigger (the
  // prompt alone already does when prompt >= trigger); it must never exceed max_count
  // while the prompt itself fits.
  for (std::size_t prompt_len = safe_ceiling + 1; prompt_len <= max_count; prompt_len += 37) {
    const std::size_t keep = ComputeRetainedUserTokens(prompt_len, 1024);
    const std::size_t total = prompt_len + keep;
    const std::size_t want_keep = (max_count - prompt_len) / 2;
    if (keep != want_keep) {
      ++g_failures;
      std::printf("FAIL: degenerate prompt=%zu keep=%zu want %zu\n", prompt_len, keep,
                  want_keep);
    }
    if (total > max_count) {
      ++g_failures;
      std::printf("FAIL: degenerate prompt=%zu total=%zu > max_count=%zu\n", prompt_len,
                  total, max_count);
    }
  }
  CheckEq(ComputeRetainedUserTokens(max_count + 1, 1024), 0,
          "degenerate: prompt past the window keeps nothing");
}

void RingBufferFixtures() {
  DoubleRingBuffer tiny_ring;
  for (int i = 0; i < 10; ++i) tiny_ring.Push(static_cast<double>(i));
  CheckEq(tiny_ring.size(), 10, "ring small size");
  Check(tiny_ring[0] == 0.0 && tiny_ring[9] == 9.0, "ring small order");

  DoubleRingBuffer ring;
  for (int i = 0; i < 5000; ++i) ring.Push(static_cast<double>(i));
  CheckEq(ring.size(), 4096, "ring capacity");
  Check(ring[0] == 904.0, "ring oldest overwritten");
  Check(ring[4095] == 4999.0, "ring newest");
  bool ordered = true;
  for (std::size_t i = 0; i < ring.size(); ++i) {
    if (ring[i] != static_cast<double>(904 + i)) {
      ordered = false;
      break;
    }
  }
  Check(ordered, "ring FIFO order after wrap");

  // Precondition i < size(): an empty buffer (or an out-of-range index) has no
  // element and would divide by zero / read past the ring, so it must throw.
  DoubleRingBuffer empty_ring;
  bool empty_threw = false;
  try {
    (void)empty_ring[0];
  } catch (const std::out_of_range&) {
    empty_threw = true;
  }
  Check(empty_threw, "ring empty access throws");
  bool range_threw = false;
  try {
    (void)ring[ring.size()];
  } catch (const std::out_of_range&) {
    range_threw = true;
  }
  Check(range_threw, "ring out-of-range access throws");
}

// ---- part 2 helpers ----

std::size_t StatusCount(const MsgValue& status) {
  const MsgValue* v = status.Find("contextTokenCount");
  return (v && v->type == MsgValue::Type::UInt) ? static_cast<std::size_t>(v->unsigned_value) : 0;
}

Request CommitReq(const std::string& text) {
  Request r;
  r.type = "commit";
  r.new_ = true;
  r.text = text;
  return r;
}

Request CommitReqFor(const std::string& session, const std::string& text) {
  Request r = CommitReq(text);
  r.session_id = session;
  return r;
}

// ---- part 2: engine slots + KV ----

void EngineSlots(const std::string& model, DeviceInfo device) {
  // Single-sequence engine: the requested slot count is accepted for compatibility
  // but n_seq_max is pinned to 1, so sequence 0 always owns the full KV window.
  for (int slots : {1, 2, 8}) {
    EngineOptions opt;
    opt.model_path = model;
    opt.device = device;
    opt.context_size = 512;
    opt.context_slots = slots;
    Engine engine;
    if (!engine.load(opt)) {
      Check(false, "engine load with slots");
      continue;
    }
    CheckEq(engine.n_seq_max(), static_cast<std::size_t>(1), "n_seq_max pinned to 1");
    const std::vector<llama_token> tokens = engine.tokenize("the ", false, false);
    std::vector<float> probs = engine.eval_next(tokens);
    Check(!probs.empty(), "seq-0 decode with slots");
    const std::vector<std::uint8_t> state = engine.save_seq_state();
    Check(!state.empty(), "seq-0 KV snapshot with slots");
    Check(engine.load_seq_state(state), "KV snapshot round-trip with slots");
    engine.unload();
  }
}

void EngineBatchChunking(const std::string& model, DeviceInfo device) {
  EngineOptions opt;
  opt.model_path = model;
  opt.device = device;
  opt.context_size = 576;
  opt.context_slots = 1;
  Engine a;
  Engine b;
  if (!a.load(opt) || !b.load(opt)) {
    Check(false, "engine load for chunking");
    return;
  }
  Check(a.n_batch() <= 512, "n_batch capped at 512");
  CheckEq(a.n_batch(), 512, "n_batch for ctx 576");
  const std::vector<llama_token> base = a.tokenize("the quick brown fox jumps over ", false, false);
  Check(!base.empty(), "chunking base tokenize");
  if (base.empty()) return;
  std::vector<llama_token> seq;
  const std::size_t want_len = a.n_batch() + 16;
  while (seq.size() < want_len) {
    for (llama_token t : base) {
      seq.push_back(t);
      if (seq.size() >= want_len) break;
    }
  }
  const std::vector<float> p1 = a.eval_next(seq);
  Check(!p1.empty() && p1.size() == static_cast<std::size_t>(a.n_vocab()),
        "chunked eval returns probs");
  CheckEq(static_cast<std::size_t>(a.n_past()), seq.size(), "chunked eval n_past");

  const std::size_t split = a.n_batch() / 2;
  const std::vector<llama_token> first(seq.begin(), seq.begin() + static_cast<std::ptrdiff_t>(split));
  const std::vector<llama_token> rest(seq.begin() + static_cast<std::ptrdiff_t>(split), seq.end());
  const std::vector<float> pf = b.eval_next(first);
  const std::vector<float> p2 = b.eval_next(rest);
  Check(!pf.empty() && !p2.empty(), "split baseline probs");
  CheckEq(static_cast<std::size_t>(b.n_past()), seq.size(), "split baseline n_past");
  if (!p1.empty() && p1.size() == p2.size()) {
    float max_diff = 0.0f;
    for (std::size_t i = 0; i < p1.size(); ++i) {
      max_diff = std::max(max_diff, std::fabs(p1[i] - p2[i]));
    }
    if (!(max_diff < 2e-3f)) {
      ++g_failures;
      std::printf("FAIL: chunked eval mismatch max_diff=%g\n", static_cast<double>(max_diff));
    }
  }

  // Atomic failure: a batch that cannot fit is rejected up front - no KV is written and
  // n_past stays put, so a later small eval lands on the same position.
  const llama_pos pos_before = b.n_past();
  const std::vector<llama_token> too_long(static_cast<std::size_t>(b.n_ctx()) + 1, base[0]);
  Check(b.eval_next(too_long).empty(), "overflow eval returns empty");
  CheckEq(static_cast<std::size_t>(b.n_past()), static_cast<std::size_t>(pos_before),
          "overflow eval keeps n_past");
  Check(!b.eval_next({base[0]}).empty(), "eval after rejected overflow");
  CheckEq(static_cast<std::size_t>(b.n_past()),
          static_cast<std::size_t>(pos_before) + 1, "eval after overflow advances by one");
}

// ---- part 2: UTF-8 token boundary ----

// A token slice must never start inside a multi-byte character. Construct the smallest
// natural case: one character the tokenizer splits into byte-fallback tokens, sliced at
// a continuation token. Without AlignUtf8TokenStart the tail would start mid-character.
void Utf8BoundaryAlignment(const std::string& model, DeviceInfo device) {
  EngineOptions opt;
  opt.model_path = model;
  opt.device = device;
  opt.context_size = 512;
  opt.context_slots = 1;
  Engine engine;
  if (!engine.load(opt)) {
    Check(false, "utf8: engine load");
    return;
  }
  // One character each, repeated twice so the aligned tail is still non-empty. A
  // tokenizer without a merged vocabulary entry falls back to byte tokens, which is
  // exactly the split this test needs.
  const char* fixtures[] = {"\xF0\x9F\x98\x80",  // U+1F600, 4-byte emoji
                            "\xF0\xA0\x80\x80",  // U+20000, 4-byte CJK
                            "\xE4\xB8\xAD"};     // U+4E2D, 3-byte CJK
  bool exercised = false;
  for (const char* fixture : fixtures) {
    const std::vector<llama_token> tokens =
        engine.tokenize(std::string(fixture) + fixture, false, false);
    std::size_t split = tokens.size();
    for (std::size_t i = 1; i < tokens.size(); ++i) {
      const std::string piece = engine.token_piece(tokens[i]);
      if (!piece.empty() && (static_cast<unsigned char>(piece[0]) & 0xC0) == 0x80) {
        split = i;
        break;
      }
    }
    if (split >= tokens.size()) continue;
    exercised = true;
    const std::size_t aligned = AlignUtf8TokenStart(engine, tokens, split);
    Check(aligned > split, "utf8: alignment skips continuation tokens");
    if (aligned < tokens.size()) {
      const std::string first = engine.token_piece(tokens[aligned]);
      Check(!first.empty() && (static_cast<unsigned char>(first[0]) & 0xC0) != 0x80,
            "utf8: aligned boundary starts a character");
    }
    const std::vector<llama_token> tail(
        tokens.begin() + static_cast<std::ptrdiff_t>(aligned), tokens.end());
    const std::string tail_text = engine.detokenize(tail);
    const std::string full = engine.detokenize(tokens);
    Check(tail_text.find("\xEF\xBF\xBD") == std::string::npos,
          "utf8: aligned tail has no U+FFFD");
    Check(!tail_text.empty() &&
              (static_cast<unsigned char>(tail_text[0]) & 0xC0) != 0x80,
          "utf8: aligned text starts at a character");
    Check(full.size() >= tail_text.size() &&
              full.compare(full.size() - tail_text.size(), tail_text.size(), tail_text) == 0,
          "utf8: aligned tail is an exact suffix");
    break;
  }
  Check(exercised, "utf8: fixture splits a multi-byte character");
  engine.unload();
}

// ---- part 2: backend trim end-to-end ----

const char* const kChunk =
    "the quick brown fox jumps over the lazy dog 0123456789 ";

// A single prompt is the default (B3); LLM_IME_PROMPT_DEDUP=0 restores the historical
// double injection, where the prompt is evaluated and kept in the KV twice.
void PromptDedupDefault(const std::string& model, const std::string& assets,
                        DeviceInfo device) {
  // RAII: pin the env for this function and restore the single-prompt mode for the tests
  // below on every exit path (including the early returns).
  struct DedupEnvGuard {
    ~DedupEnvGuard() { _putenv_s("LLM_IME_PROMPT_DEDUP", "1"); }
  } guard;

  // Reference: explicit =1, i.e. exactly one prompt in the KV. Every later assertion is
  // relative to this, so a regression that made the default double would fail below.
  _putenv_s("LLM_IME_PROMPT_DEDUP", "1");
  std::size_t reference = 0;
  {
    Backend backend;
    if (!backend.init(model, device, assets, 1024, 1)) {
      Check(false, "dedup: init with LLM_IME_PROMPT_DEDUP=1");
      return;
    }
    reference = backend.prompt_token_count();
    Check(reference > 0, "dedup: single prompt is non-empty");
    CheckEq(static_cast<std::size_t>(BackendTestAccess::EngineNPast(backend)), reference,
            "dedup: =1 KV holds the prompt once");
  }
  // MS CRT: an empty value deletes the variable, so this is the unset/default case.
  _putenv_s("LLM_IME_PROMPT_DEDUP", "");
  {
    Backend backend;
    if (!backend.init(model, device, assets, 1024, 1)) {
      Check(false, "dedup: init with default env");
      return;
    }
    CheckEq(backend.prompt_token_count(), reference, "dedup: default keeps the prompt once");
    CheckEq(static_cast<std::size_t>(BackendTestAccess::EngineNPast(backend)), reference,
            "dedup: default KV holds the prompt once");
  }
  _putenv_s("LLM_IME_PROMPT_DEDUP", "0");
  {
    Backend backend;
    if (!backend.init(model, device, assets, 1024, 1)) {
      Check(false, "dedup: init with LLM_IME_PROMPT_DEDUP=0");
      return;
    }
    CheckEq(backend.prompt_token_count(), 2 * reference,
            "dedup: LLM_IME_PROMPT_DEDUP=0 keeps the prompt twice");
    // Metadata must match the KV: both say twice, and R3 only doubles after a successful
    // second evaluation.
    CheckEq(static_cast<std::size_t>(BackendTestAccess::EngineNPast(backend)),
            2 * reference, "dedup: =0 KV holds the prompt twice");
  }
}

void BackendTrimAndSessions(const std::string& model, const std::string& assets,
                            DeviceInfo device) {
  // Single prompt (also the default): one build_prompt() pass, and an ambient
  // LLM_IME_PROMPT_DEDUP=0 cannot double it underneath the length math below.
  _putenv_s("LLM_IME_PROMPT_DEDUP", "1");

  // ctx 4096: commits stay below the 90% trigger -> no trim, linear growth.
  {
    Backend backend;
    if (!backend.init(model, device, assets, 4096, 1)) {
      Check(false, "backend init 4096");
      return;
    }
    const std::size_t base = StatusCount(backend.status());
    backend.dispatch(CommitReq(kChunk), false);
    const std::size_t after1 = StatusCount(backend.status());
    backend.dispatch(CommitReq(kChunk), false);
    const std::size_t after2 = StatusCount(backend.status());
    Check(after1 > base, "4096: first commit grows the context");
    CheckEq(after2 - base, 2 * (after1 - base), "4096: linear growth below trigger");
    CheckEq(after2, base + 2 * (after1 - base), "4096: no trim below trigger");
  }

  // ctx 1024: commit far past the trigger; the steady state after every commit is
  // prompt + ComputeRetainedUserTokens(prompt, 1024).
  Backend backend;
  if (!backend.init(model, device, assets, 1024, 1)) {
    Check(false, "backend init 1024");
    return;
  }
  const std::size_t prompt_len = backend.prompt_token_count();
  // Independent expectation derived from the policy constants at run time instead of
  // calling the function under test: at n_ctx=1024 max_count=960 and trigger=864; the
  // hysteresis margin is max(128, 960/5)=192, so the safe ceiling is 864-192=672 and
  // the steady state is min(max(960/4, prompt+512), 672). The prompt length is the
  // model's, so the same formula holds for every checkpoint: MiniCPM5-1B prompts 116
  // tokens -> min(max(240, 628), 672) = 628 (the 512-token user floor dominates the
  // 25% target and stays below the ceiling).
  constexpr std::size_t kMaxCount1024 = 960;
  constexpr std::size_t kTrigger1024 = 864;
  constexpr std::size_t kSafeCeiling1024 = 672;
  const std::size_t expected =
      std::min(std::max(kMaxCount1024 / 4, prompt_len + 512), kSafeCeiling1024);
  Check(expected < kTrigger1024, "1024: derived steady state below trigger");
  Check(prompt_len < kSafeCeiling1024, "1024: prompt below the hysteresis ceiling");
  Check(prompt_len < expected, "1024: prompt below steady state");
  // Independent model of trim_context_if_needed's start selection for a context
  // already above the trigger: keep the policy's retained user tokens (the
  // steady state minus the prompt), never start below the prompt, then move
  // forward to a UTF-8 character start. The tokenizer decides whether a
  // character is split, so the same model holds for every checkpoint.
  const auto predict_trim_start = [&](const std::vector<llama_token>& tokens) {
    const std::size_t keep = expected > prompt_len ? expected - prompt_len : 0;
    std::size_t start = tokens.size() > keep ? tokens.size() - keep : prompt_len;
    if (start < prompt_len) start = prompt_len;
    while (start < tokens.size()) {
      const std::string piece = BackendTestAccess::TokenPiece(backend, tokens[start]);
      if (piece.empty() || (static_cast<unsigned char>(piece[0]) & 0xC0) != 0x80) break;
      ++start;
    }
    return start;
  };
  // While prompt+keep stays below the trigger the context regrows between trims, so the
  // count oscillates; commit until it lands on the trimmed steady state.
  bool reached = false;
  for (int i = 0; i < 400 && !reached; ++i) {
    backend.dispatch(CommitReq(kChunk), false);
    reached = StatusCount(backend.status()) == expected;
  }
  Check(reached, "1024: steady state after trim");
  const MsgValue context = backend.user_data();
  const MsgValue* arr = context.Find("context");
  CheckEq(arr ? arr->items.size() : 0, expected, "1024: /api/context length matches");

  // Oversized commit: adapt to the window instead of failing. The response must
  // still carry the full text (user input is never dropped), KV and metadata must
  // stay in sync (n_past == context_tokens_.size()), and the commit must trim
  // back to the steady state. The fixture is multi-byte and every segment is
  // distinguishable (3-byte CJK char + digit), so keeping the OLDEST room tokens
  // (the bug) cannot satisfy the newest-suffix assertions, and a split character
  // would surface as U+FFFD.
  {
    // Start from the prompt alone so the truncated commit (room > 512 tokens)
    // is the only source of the kept tail: a mixed tail could hide an
    // oldest-kept truncation behind the previous commits.
    Request reset;
    reset.type = "reset";
    backend.dispatch(reset, false);
    std::string oversized;
    for (int i = 0; i < 400; ++i) {
      oversized += "\xE7\xAC\xAC";  // 3-byte CJK lead
      oversized += std::to_string(i % 10);
      oversized += "\xE6\xAE\xB5";  // 3-byte CJK
    }
    const std::string final_marker = "\xE7\xBB\x88";  // 3-byte CJK marker
    oversized += final_marker;
    const MsgValue resp = backend.dispatch(CommitReq(oversized), false);
    const MsgValue* committed = resp.Find("committedText");
    Check(committed != nullptr && committed->type == MsgValue::Type::String &&
              committed->text == oversized,
          "1024: oversized commit reports the full text");

    const std::string tail = BackendTestAccess::CommittedTail(backend);
    // Truncation keeps the NEWEST tokens: the tail is a strict non-empty suffix
    // of the commit (an oldest-kept truncation would start at the commit prefix).
    const bool tail_is_suffix =
        !tail.empty() && tail.size() < oversized.size() &&
        oversized.compare(oversized.size() - tail.size(), tail.size(), tail) == 0;
    Check(tail_is_suffix, "1024: oversized commit keeps the newest suffix");
    Check(tail.ends_with(final_marker), "1024: oversized commit tail reaches the end");
    Check(!tail.empty() && (static_cast<unsigned char>(tail[0]) & 0xC0) != 0x80,
          "1024: oversized commit tail starts at a character boundary");
    Check(tail.find("\xEF\xBF\xBD") == std::string::npos,
          "1024: oversized commit tail has no U+FFFD");

    const std::size_t context_size = StatusCount(backend.status());
    // The trim keeps at most the steady-state total: when its start lands on a
    // continuation-byte token it moves forward, so fewer tokens survive. An
    // equality here would assume the tokenizer never splits a character.
    Check(context_size <= expected,
          "1024: oversized commit retains at most the steady state");
    CheckEq(static_cast<std::size_t>(BackendTestAccess::EngineNPast(backend)), context_size,
            "1024: oversized commit keeps n_past == context size");
    // After the trim the textual tail is exactly the detokenized KV tail after
    // the prompt: metadata and KV describe the same tokens.
    const std::vector<llama_token> context_tokens = BackendTestAccess::ContextTokens(backend);
    const std::vector<llama_token> kv_tail(
        context_tokens.begin() + static_cast<std::ptrdiff_t>(prompt_len),
        context_tokens.end());
    Check(BackendTestAccess::Detokenize(backend, kv_tail) == tail,
          "1024: committed tail matches the KV tail");
    Request cands;
    cands.type = "candidates";
    cands.keys = "nihao";
    const MsgValue cand_resp = backend.dispatch(cands, false);
    const MsgValue* list = cand_resp.Find("candidates");
    Check(list != nullptr && list->type == MsgValue::Type::Array && !list->items.empty(),
          "1024: candidates after oversized commit");
  }

  // Session save/restore: switch to "sess-b" and back; the trimmed context must survive.
  // Compare against the pre-switch size: a trim that starts on a continuation-byte
  // token retains fewer tokens than `expected`, so an equality with expected would
  // assume the tokenizer never splits a character (same reason as the check above).
  const std::size_t before_switch = StatusCount(backend.status());
  Request session_b;
  session_b.type = "session";
  session_b.session_id = "sess-b";
  backend.dispatch(session_b, false);
  Request session_default;
  session_default.type = "session";
  session_default.session_id = "default";
  backend.dispatch(session_default, false);
  CheckEq(StatusCount(backend.status()), before_switch, "1024: session restore keeps context");

  // UTF-8 boundary end-to-end: repeated 3-byte Chinese chars must leave the trimmed tail
  // on a character boundary. The dedicated Utf8BoundaryAlignment test constructs the
  // minimal split case; here we check the tail never starts with a continuation byte.
  const std::string zh = Repeat("\xE4\xB8\xAD", 16);
  for (int i = 0; i < 20; ++i) {
    backend.dispatch(CommitReq(zh), false);
  }
  const std::string tail = BackendTestAccess::CommittedTail(backend);
  Check(!tail.empty() && (static_cast<unsigned char>(tail[0]) & 0xC0) != 0x80,
        "1024: trimmed tail starts at a character boundary");
  Check(tail.find("\xEF\xBF\xBD") == std::string::npos,
        "1024: trimmed tail has no U+FFFD");

  // Window parked at the decode reserve (room = 0): a commit must force one trim
  // and then fit instead of being silently discarded with committedText = null.
  {
    BackendTestAccess::FillContextToMax(backend);
    const std::vector<llama_token> parked = BackendTestAccess::ContextTokens(backend);
    CheckEq(parked.size(), 960, "1024: window parked at max_count");
    // Predict the trimmed base exactly the way trim_context_if_needed does,
    // using the same model-independent policy formula as above (not a
    // hard-coded 512, which only holds while the 512-token floor dominates).
    const std::size_t start = predict_trim_start(parked);
    const std::size_t trimmed_base = prompt_len + (parked.size() - start);

    const std::string text = Repeat(kChunk, 5);
    const std::size_t text_tokens = BackendTestAccess::Tokenize(backend, text).size();
    Check(text_tokens > 0 && text_tokens <= 960 - trimmed_base,
          "1024: room=0 fixture fits after the trim");
    const MsgValue resp = backend.dispatch(CommitReq(text), false);
    const MsgValue* committed = resp.Find("committedText");
    Check(committed != nullptr && committed->type == MsgValue::Type::String &&
              committed->text == text,
          "1024: room=0 commit is not dropped");
    CheckEq(StatusCount(backend.status()), trimmed_base + text_tokens,
            "1024: room=0 commit lands after the forced trim");
    CheckEq(static_cast<std::size_t>(BackendTestAccess::EngineNPast(backend)),
            StatusCount(backend.status()), "1024: room=0 commit keeps n_past in sync");
  }
}

void BackendSessionLifecycle(const std::string& model, const std::string& assets,
                             DeviceInfo device) {
  _putenv_s("LLM_IME_PROMPT_DEDUP", "1");
  Backend backend;
  if (!backend.init(model, device, assets, 1024, 1)) {
    Check(false, "backend init session lifecycle");
    return;
  }
  // KV snapshot release: after loading a session's snapshot the active entry drops its
  // byte copy while the inactive session keeps its saved snapshot.
  backend.dispatch(CommitReq(kChunk), false);
  const SessionSwitch sw1 = backend.activate_session("kv-b");
  Check(sw1.activated, "kv-b activated");
  Check(BackendTestAccess::SessionHasKv(backend, "default"),
        "default snapshot saved on switch");
  Check(!BackendTestAccess::SessionHasKv(backend, "kv-b"),
        "new active session has no snapshot");
  backend.dispatch(CommitReqFor("kv-b", kChunk), false);
  const SessionSwitch sw2 = backend.activate_session("default");
  Check(sw2.from_snapshot, "default restored from snapshot");
  Check(!BackendTestAccess::SessionHasKv(backend, "default"),
        "active snapshot flag cleared after load");
  CheckEq(BackendTestAccess::SessionKvBytes(backend, "default"), 0,
          "active session kv storage released");
  Check(BackendTestAccess::SessionHasKv(backend, "kv-b"),
        "inactive kv-b snapshot retained");

  // Inactive-session cap: 32 inactive + 1 active max, oldest evicted first.
  for (int i = 1; i <= 40; ++i) {
    Sleep(5);
    char id[32];
    std::snprintf(id, sizeof(id), "cap-%02d", i);
    backend.activate_session(id);
  }
  CheckEq(backend.session_count(), 33, "session cap total");
  Check(!BackendTestAccess::SessionExists(backend, "default"),
        "oldest default evicted by cap");
  Check(!BackendTestAccess::SessionExists(backend, "cap-01"),
        "oldest cap-01 evicted by cap");
  Check(BackendTestAccess::SessionExists(backend, "cap-08"),
        "cap-08 kept after cap");
  Check(BackendTestAccess::SessionExists(backend, "cap-40"),
        "active cap-40 kept after cap");

  // TTL 15m: expired inactive evicted, fresh inactive kept, active never evicted.
  const std::uint64_t now = NowMsForTest();
  BackendTestAccess::SetSessionUpdatedAt(backend, "cap-40", 0);
  BackendTestAccess::SetSessionUpdatedAt(backend, "cap-39", 0);
  BackendTestAccess::SetSessionUpdatedAt(backend, "cap-38", now);
  backend.activate_session("cap-40");  // same active still runs unified retention
  Check(BackendTestAccess::SessionExists(backend, "cap-40"),
        "active session survives TTL");
  Check(!BackendTestAccess::SessionExists(backend, "cap-39"),
        "expired inactive session evicted by TTL");
  Check(BackendTestAccess::SessionExists(backend, "cap-38"),
        "fresh inactive session kept by TTL");
}

void BackendReplayAndTruncation(const std::string& model, const std::string& assets,
                                DeviceInfo device) {
  _putenv_s("LLM_IME_PROMPT_DEDUP", "1");
  Backend backend;
  if (!backend.init(model, device, assets, 512, 1)) {
    Check(false, "backend init replay");
    return;
  }
  const std::size_t prompt_len = backend.prompt_token_count();
  const std::size_t max_count = 512 - 64;
  Check(prompt_len < max_count, "replay: prompt fits in window");

  // Prefix reuse: replay a session without KV while the live engine already holds the
  // shared prompt prefix; only the committed tail tokens should be evaluated.
  backend.activate_session("replay-a");
  backend.dispatch(CommitReqFor("replay-a", "hello world "), false);
  backend.activate_session("replay-b");
  const std::string short_tail = "hello world ";
  BackendTestAccess::ClearSessionKv(backend, "replay-a");
  BackendTestAccess::SetSessionCommittedTail(backend, "replay-a", short_tail);
  const std::vector<llama_token> short_tokens = BackendTestAccess::Tokenize(backend, short_tail);
  Check(!short_tokens.empty(), "replay: short tail tokenizes");
  std::uint64_t before = BackendTestAccess::TokensEvaluated(backend);
  backend.activate_session("replay-a");
  std::uint64_t after = BackendTestAccess::TokensEvaluated(backend);
  CheckEq(static_cast<std::size_t>(after - before), short_tokens.size(),
          "replay: reuses prompt KV prefix");
  CheckEq(BackendTestAccess::ContextTokens(backend).size(),
          prompt_len + short_tokens.size(), "replay: prefix+tail context size");

  // Overflow truncation: committed_tail longer than max_count - prompt_len keeps only
  // the trailing tokens, and still reuses the prompt prefix.
  backend.activate_session("replay-big");
  backend.activate_session("replay-away");
  const std::string long_text = Repeat(kChunk, 80);
  const std::vector<llama_token> all_tokens = BackendTestAccess::Tokenize(backend, long_text);
  const std::size_t budget = max_count > prompt_len ? max_count - prompt_len : 0;
  Check(budget > 0 && all_tokens.size() > budget, "replay: fixture exceeds window budget");
  BackendTestAccess::ClearSessionKv(backend, "replay-big");
  BackendTestAccess::SetSessionCommittedTail(backend, "replay-big", long_text);
  before = BackendTestAccess::TokensEvaluated(backend);
  const SessionSwitch big_sw = backend.activate_session("replay-big");
  after = BackendTestAccess::TokensEvaluated(backend);
  Check(!big_sw.from_snapshot, "replay-big fell back to replay");
  CheckEq(static_cast<std::size_t>(after - before), budget,
          "replay: overflow clamps evaluated tail and reuses prefix");
  const std::vector<llama_token> big_ctx = BackendTestAccess::ContextTokens(backend);
  CheckEq(big_ctx.size(), max_count, "replay: context capped at max_count");
  bool suffix_ok = big_ctx.size() == max_count && all_tokens.size() >= budget;
  if (suffix_ok) {
    for (std::size_t i = 0; i < budget; ++i) {
      if (big_ctx[prompt_len + i] != all_tokens[all_tokens.size() - budget + i]) {
        suffix_ok = false;
        break;
      }
    }
  }
  Check(suffix_ok, "replay: overflow keeps trailing tokens");
  CheckEq(static_cast<std::size_t>(BackendTestAccess::EngineNPast(backend)),
          big_ctx.size(), "replay: n_past matches truncated context");
  // Truncation must also shrink the textual tail: committed_tail64()/save_live_session()
  // otherwise keep feeding the model text the KV no longer holds (and, below 64 chars,
  // resurrect trimmed text into the candidate context).
  const std::string replayed_tail = BackendTestAccess::CommittedTail(backend);
  Check(!replayed_tail.empty() && replayed_tail.size() < long_text.size(),
        "replay: committed tail follows the KV truncation");
  Check(long_text.size() >= replayed_tail.size() &&
            long_text.compare(long_text.size() - replayed_tail.size(),
                              replayed_tail.size(), replayed_tail) == 0,
        "replay: committed tail is the exact UTF-8 suffix");

  // Invalid prefix: full rebuild evaluates prompt + tail.
  backend.activate_session("replay-away");
  BackendTestAccess::ClearSessionKv(backend, "replay-big");
  const std::string tiny_tail = "abc ";
  BackendTestAccess::SetSessionCommittedTail(backend, "replay-big", tiny_tail);
  const std::vector<llama_token> tiny_tokens = BackendTestAccess::Tokenize(backend, tiny_tail);
  BackendTestAccess::CorruptPromptPrefix(backend);
  before = BackendTestAccess::TokensEvaluated(backend);
  backend.activate_session("replay-big");
  after = BackendTestAccess::TokensEvaluated(backend);
  CheckEq(static_cast<std::size_t>(after - before), prompt_len + tiny_tokens.size(),
          "replay: full rebuild when prefix invalid");
  CheckEq(BackendTestAccess::ContextTokens(backend).size(),
          prompt_len + tiny_tokens.size(), "replay: rebuild context size");
}

// Sentence completion runs a speculative decode loop; without a budget a long pinyin
// tail at a large n_past costs 10-16 single-token evals per keystroke. The budget is a
// hard step cap plus a wall-clock gate, both checked only at eval boundaries: the KV
// must be rewound to its entry position and the prior distribution restored whatever
// the truncation point.
void CompleteSentenceBudget(const std::string& model, const std::string& assets,
                            DeviceInfo device) {
  _putenv_s("LLM_IME_PROMPT_DEDUP", "1");
  Backend backend;
  if (!backend.init(model, device, assets, 4096, 1)) {
    Check(false, "budget: backend init");
    return;
  }
  // Grow n_past first: the budget matters when the session is long.
  for (int i = 0; i < 6; ++i) backend.dispatch(CommitReq(Repeat(kChunk, 20)), false);
  const std::size_t prompt_len = backend.prompt_token_count();
  Check(BackendTestAccess::EngineNPast(backend) >
            static_cast<llama_pos>(prompt_len + 500),
        "budget: session context grew");

  const ZiIndL seed_input{{ZiIndAndKey{"shi", "shi"}}};
  const std::vector<ModelIndex::Match> seeds =
      BackendTestAccess::FilterByPinyin(backend, seed_input);
  Check(!seeds.empty(), "budget: shi has an indexed token");
  if (seeds.empty()) return;
  // 2000 identical groups: the seed syllable always has an indexed token, so
  // matching keeps succeeding and only the budget can stop the loop.
  const std::vector<ZiIndAndKey> seed_group{seeds[0].py[0]};
  ZiIndL rest(2000, seed_group);
  const llama_pos n_past_before = BackendTestAccess::EngineNPast(backend);
  const std::size_t context_before = BackendTestAccess::ContextTokens(backend).size();
  const std::vector<float> prior_before = BackendTestAccess::LastResult(backend);
  // Perturb last_result_ before the call: complete_sentence snapshots the value
  // it sees at entry and must put exactly that value back on exit. The entry
  // snapshot is the perturbed vector, not the pre-existing prior.
  const std::vector<float> perturbed = {-1.0f, 0.5f, 2.5f};
  BackendTestAccess::SetLastResult(backend, perturbed);
  const std::vector<float> saved_result = BackendTestAccess::LastResult(backend);
  Check(saved_result != prior_before, "budget: prior was perturbed before the call");
  // Make the restore assertion non-vacuous: complete_sentence never writes
  // last_result_ inside the loop, so overwrite it from the test hook after the
  // guard snapshotted the entry value. Only the guard's destructor can put the
  // snapshot back; without the guard this write would survive the call.
  g_hook_ran = false;
  SetSentenceStateTestHookForTest([](std::vector<float>& last_result) {
    g_hook_ran = true;
    last_result = {-7.0f, 3.0f};
  });
  const std::uint64_t evals_before = BackendTestAccess::TokensEvaluated(backend);
  const auto started = std::chrono::steady_clock::now();
  SentenceCompletion completion;
  const bool ok = BackendTestAccess::CompleteSentence(backend, seeds[0], rest, &completion);
  SetSentenceStateTestHookForTest(nullptr);
  const double elapsed_ms =
      std::chrono::duration<double, std::milli>(std::chrono::steady_clock::now() - started)
          .count();
  const std::uint64_t steps = BackendTestAccess::TokensEvaluated(backend) - evals_before;
  std::printf("context_test: complete_sentence steps=%llu elapsed=%.1f ms word=%zu\n",
              static_cast<unsigned long long>(steps), elapsed_ms, completion.word.size());
  Check(ok && !completion.word.empty(), "budget: completion produced a candidate");
  Check(steps <= kCompleteSentenceMaxSteps, "budget: decode step cap");
  // The wall-clock branch cannot be forced at compile time (it depends on the
  // host): the printf above is the behaviour evidence - on this machine the loop
  // is stopped by the 100 ms budget after 4-6 steps. The assertion covers both
  // legal stop reasons: the step cap, or the time budget when it stopped early.
  Check(steps == kCompleteSentenceMaxSteps ||
            elapsed_ms >= static_cast<double>(kCompleteSentenceTimeBudget.count()),
        "budget: stopped early only on the time budget");
  Check(BackendTestAccess::EngineNPast(backend) == n_past_before,
        "budget: KV position restored");
  CheckEq(BackendTestAccess::ContextTokens(backend).size(), context_before,
          "budget: context metadata untouched");
  Check(g_hook_ran, "budget: mid-call last_result_ write ran");
  Check(BackendTestAccess::LastResult(backend) == saved_result,
        "budget: prior distribution restored to the entry value");
}

// Corrupt/truncated KV snapshot: the failed load must not leave stale metadata claiming a
// prompt prefix that the KV no longer holds. Replay has to rebuild prompt + tail fully.
void BackendCorruptSnapshot(const std::string& model, const std::string& assets,
                            DeviceInfo device) {
  _putenv_s("LLM_IME_PROMPT_DEDUP", "1");
  Backend backend;
  if (!backend.init(model, device, assets, 512, 1)) {
    Check(false, "backend init corrupt snapshot");
    return;
  }
  const std::size_t prompt_len = backend.prompt_token_count();
  const std::string tail_text = "hello world ";
  const std::vector<llama_token> tail_tokens = BackendTestAccess::Tokenize(backend, tail_text);
  Check(!tail_tokens.empty(), "corrupt: tail tokenizes");

  // Build a real snapshot for "corrupt-a", then leave it (activation saves the KV).
  backend.activate_session("corrupt-a");
  backend.dispatch(CommitReqFor("corrupt-a", tail_text), false);
  backend.activate_session("corrupt-away");
  Check(BackendTestAccess::SessionHasKv(backend, "corrupt-a"),
        "corrupt: snapshot saved on switch");
  Check(BackendTestAccess::CorruptSessionKv(backend, "corrupt-a"),
        "corrupt: snapshot corrupted");

  const std::uint64_t before = BackendTestAccess::TokensEvaluated(backend);
  const SessionSwitch sw = backend.activate_session("corrupt-a");
  const std::uint64_t after = BackendTestAccess::TokensEvaluated(backend);
  Check(!sw.from_snapshot, "corrupt: load fails and falls back to replay");
  // A full rebuild evaluates prompt + tail; trusting the stale prefix would evaluate
  // only the tail (the pre-fix behaviour).
  CheckEq(static_cast<std::size_t>(after - before), prompt_len + tail_tokens.size(),
          "corrupt: failed load forces a full prompt+tail rebuild");
  CheckEq(static_cast<std::size_t>(BackendTestAccess::EngineNPast(backend)),
          BackendTestAccess::ContextTokens(backend).size(),
          "corrupt: n_past matches the rebuilt context");

  // The rebuilt state must remain usable: a later commit keeps KV and metadata in sync.
  backend.dispatch(CommitReqFor("corrupt-a", "next "), false);
  CheckEq(static_cast<std::size_t>(BackendTestAccess::EngineNPast(backend)),
          BackendTestAccess::ContextTokens(backend).size(),
          "corrupt: commit after recovery stays consistent");
}

// update-mode failure rollback: a failed update commit must restore last_context_.
// Otherwise retrying the same text sends an empty new_text and the failed segment
// never enters the KV. The first failure is constructed at the decode reserve with
// metadata lag (SYNTHETIC FAULT INJECTION): the KV is parked at max_count while
// context_tokens_ still reports the pre-fill size, so the forced trim sees
// <= trigger and cannot free room. Production paths (reset/trim/replay/load/commit)
// keep context_tokens_ and commit_offset_ in sync, so this state is only reachable
// from the test; the retry block then restores the real parked metadata.
void BackendUpdateRollback(const std::string& model, const std::string& assets,
                           DeviceInfo device) {
  _putenv_s("LLM_IME_PROMPT_DEDUP", "1");
  Backend backend;
  if (!backend.init(model, device, assets, 1024, 1)) {
    Check(false, "update: backend init");
    return;
  }
  backend.dispatch(CommitReq(kChunk), false);
  const std::vector<llama_token> live = BackendTestAccess::ContextTokens(backend);
  const std::string prefix = "seed ";
  BackendTestAccess::SetLastContext(backend, prefix);

  BackendTestAccess::FillContextToMax(backend);
  const std::vector<llama_token> parked = BackendTestAccess::ContextTokens(backend);
  BackendTestAccess::SetContextTokens(backend, live);

  const std::string suffix = "\xE4\xBD\xA0\xE5\xA5\xBD";  // 2 CJK chars
  Request update = CommitReq(prefix + suffix);
  update.update = true;
  update.new_ = false;
  const MsgValue failed = backend.dispatch(update, false);
  const MsgValue* failed_commit = failed.Find("committedText");
  Check(failed_commit == nullptr || failed_commit->type != MsgValue::Type::String,
        "update: commit fails with no room");
  Check(BackendTestAccess::LastContext(backend) == prefix,
        "update: failure rolls last_context_ back");

  // Restore the metadata: the KV really is at max_count, so the retry's forced
  // trim frees room. Only the rolled-back prefix makes new_text the suffix again;
  // without the rollback the retry would send an empty update and commit nothing.
  BackendTestAccess::SetContextTokens(backend, parked);
  const MsgValue retried = backend.dispatch(update, false);
  const MsgValue* retried_commit = retried.Find("committedText");
  Check(retried_commit != nullptr && retried_commit->type == MsgValue::Type::String &&
            retried_commit->text == suffix,
        "update: retry commits the full suffix");
  const std::string tail = BackendTestAccess::CommittedTail(backend);
  Check(tail.size() >= suffix.size() &&
            tail.compare(tail.size() - suffix.size(), suffix.size(), suffix) == 0,
        "update: retry text enters the context");

  // Trim actually ran, then the commit still failed. Park the KV at max_count and
  // make the whole window the prompt: keep = 0, so the forced trim leaves the
  // context exactly at the decode reserve and the commit cannot enter the KV.
  // trim_context_if_needed clears last_context_ on its success path, so only the
  // rollback can restore the update prefix. The prompt swap is a synthetic seam:
  // the real prompt is shorter and the state exists only to force this branch.
  BackendTestAccess::FillContextToMax(backend);
  const std::vector<llama_token> full = BackendTestAccess::ContextTokens(backend);
  BackendTestAccess::SetPromptTokens(backend, full);
  const std::vector<float> sentinel = {-1.0f, 0.5f, 2.5f};
  BackendTestAccess::SetLastResult(backend, sentinel);
  BackendTestAccess::SetLastContext(backend, prefix);
  const MsgValue trim_failed = backend.dispatch(update, false);
  const MsgValue* trim_failed_commit = trim_failed.Find("committedText");
  Check(trim_failed_commit == nullptr ||
            trim_failed_commit->type != MsgValue::Type::String,
        "update: trim-then-fail commit reports no text");
  // trim rewrote last_result_ from the prompt result: the sentinel is gone even
  // though the commit failed, proving the trim branch ran before the failure.
  Check(BackendTestAccess::LastResult(backend) != sentinel,
        "update: trim ran before the failing commit");
  Check(BackendTestAccess::LastContext(backend) == prefix,
        "update: trim-then-fail rolls last_context_ back");
}

}  // namespace

int main(int argc, char** argv) {
  RetentionFixtures();
  RingBufferFixtures();

  if (argc < 2) {
    std::fprintf(stderr, "usage: ime_context_test <model.gguf> [cpu|igpu|npu|dgpu] [assets-dir]\n");
    return 2;
  }
  const std::string model = argv[1];
  DeviceKind kind = DeviceKind::Cpu;
  if (argc >= 3) {
    const std::string d = argv[2];
    if (d == "igpu") kind = DeviceKind::IGpu;
    else if (d == "npu") kind = DeviceKind::Npu;
    else if (d == "dgpu") kind = DeviceKind::DGpu;
    else if (d != "cpu") {
      std::fprintf(stderr, "context_test: unknown device '%s'\n", d.c_str());
      return 2;
    }
  }
  std::string assets = argc >= 4 ? argv[3] : std::string();
  if (assets.empty()) {
    // build/ -> backend-cpp -> apps -> repo root.
    fs::path repo = fs::path(ExeDir()).parent_path().parent_path().parent_path();
    assets = (repo / "apps" / "server" / "assets").string();
  }

  llama_backend_init();
  const DeviceInfo device = SelectDevice(kind);
  std::printf("model: %s\ndevice: %s\nassets: %s\n", model.c_str(),
              DeviceKindName(device.kind), assets.c_str());

  EngineSlots(model, device);
  EngineBatchChunking(model, device);
  Utf8BoundaryAlignment(model, device);
  PromptDedupDefault(model, assets, device);
  BackendTrimAndSessions(model, assets, device);
  BackendSessionLifecycle(model, assets, device);
  BackendReplayAndTruncation(model, assets, device);
  BackendCorruptSnapshot(model, assets, device);
  BackendUpdateRollback(model, assets, device);
  CompleteSentenceBudget(model, assets, device);

  llama_backend_free();
  if (g_failures) {
    std::printf("context_test: %d failure(s)\n", g_failures);
    return 1;
  }
  std::printf("context_test: OK\n");
  return 0;
}
