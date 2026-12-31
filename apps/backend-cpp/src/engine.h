#pragma once

#include <cstdint>
#include <string>
#include <vector>

#include "device.h"
#include "llama.h"

namespace llm_ime {

struct EngineOptions {
  std::string model_path;
  DeviceInfo device;
  std::uint32_t context_size = 4096;
  int context_slots = 1;  // requested slots; Engine pins n_seq_max to 1 (single sequence)
  int threads = 0;        // 0 = llama.cpp default
};

// Thin wrapper over the llama.cpp C API: model/context lifetime, tokenization,
// decoding via the extended batch API, full-vocab next-token probabilities, and
// KV-cache position management. All decoding runs on sequence 0.
class Engine {
 public:
  Engine() = default;
  ~Engine();
  Engine(const Engine&) = delete;
  Engine& operator=(const Engine&) = delete;

  bool load(const EngineOptions& options);
  void unload();
  bool ready() const { return ctx_ != nullptr; }

  std::int32_t n_vocab() const { return n_vocab_; }
  std::uint32_t n_ctx() const;
  std::uint32_t n_batch() const { return ctx_ ? llama_n_batch(ctx_) : 0; }
  std::uint32_t n_seq_max() const { return ctx_ ? llama_n_seq_max(ctx_) : 0; }
  const llama_vocab* vocab() const { return vocab_; }
  const DeviceInfo& device() const { return device_; }

  std::vector<llama_token> tokenize(const std::string& text, bool add_special,
                                    bool parse_special) const;
  std::string detokenize(const std::vector<llama_token>& tokens) const;
  std::string token_piece(llama_token token) const;

  // Build the initial prompt tokens for a system instruction using the model's chat
  // template (falls back to plain tokenization when no template is present).
  std::vector<llama_token> build_prompt(const std::string& system_prompt) const;

  // Decode tokens on sequence 0 starting at the current position, returning absolute
  // next-token probabilities over the full vocabulary (softmax of the last token's
  // logits). Advances the tracked position by tokens.size() only on success. Inputs
  // longer than llama_n_batch(ctx) are split into batch-sized chunks; the call is
  // atomic on failure ({} returned): the whole batch is capacity-checked up front and
  // a failure in any chunk rolls the KV back to the starting position.
  std::vector<float> eval_next(const std::vector<llama_token>& tokens);

  // Total tokens fed through eval_next (diagnostic/test observability).
  std::uint64_t tokens_evaluated() const { return tokens_evaluated_; }

  // KV-cache management on sequence 0.
  void memory_clear();
  void seq_rm(llama_pos p0, llama_pos p1);  // [p0, p1); p1 < 0 means to the end
  llama_pos n_past() const { return n_past_; }
  void set_n_past(llama_pos p) { n_past_ = p; }

  // Per-sequence KV snapshot (used for multi-session switching). load_seq_state()
  // replaces sequence 0 and resets n_past() to 0 (the snapshot carries no token
  // count, so the caller must set_n_past() to the snapshot's length). On failure
  // (corrupt or truncated data) sequence 0 is left empty and n_past() stays 0:
  // callers must rebuild the context instead of trusting their previous metadata.
  std::vector<std::uint8_t> save_seq_state();
  bool load_seq_state(const std::vector<std::uint8_t>& data);

 private:
  llama_model* model_ = nullptr;
  llama_context* ctx_ = nullptr;
  const llama_vocab* vocab_ = nullptr;
  llama_batch_ext* batch_ = nullptr;
  llama_memory_t mem_ = nullptr;
  std::int32_t n_vocab_ = 0;
  llama_pos n_past_ = 0;
  std::uint64_t tokens_evaluated_ = 0;
  DeviceInfo device_;
};

// Cooperative decode cancellation (M21 gui-tail-spike-fix, R1+R2). The pipe
// handler opens an outer DecodeCancelScope per dispatch: it stamps a
// monotonic request epoch into thread-local state and records it into the
// connection state (PipeConnState) so pipe_server's disconnect watcher can
// raise the cancel epoch to THAT connection's request (monotonic max, so a
// stale connection's late disconnect cannot lower it). The gate arms only
// while a scope with cancellable=true is active; R2 nests them: the outer
// dispatch scope is cancellable=false (ensure_session/replay_session, commit,
// trim stay transactional) and Backend::complete_sentence opens an inner
// scope(true) reusing the dispatch epoch, so cancellation hits only the
// sentence-completion eval loop (R2: replay-fallback evals keep KV/metadata
// consistent with n_past).
class DecodeCancelScope {
 public:
  explicit DecodeCancelScope(bool cancellable);
  ~DecodeCancelScope();
  std::int64_t epoch() const { return epoch_; }

 private:
  std::int64_t epoch_;
  std::int64_t prev_epoch_;
  bool prev_allowed_;
  bool prev_pipe_candidates_ = false;
};

std::int64_t NextDecodeRequestEpoch();
void SetDecodeCancelEpoch(std::int64_t epoch);

}  // namespace llm_ime
