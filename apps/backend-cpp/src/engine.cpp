#include "engine.h"

#include <algorithm>
#include <atomic>
#include <cmath>
#include <cstdio>
#include <thread>

namespace llm_ime {

Engine::~Engine() { unload(); }

void Engine::unload() {
  if (batch_) { llama_batch_ext_free(batch_); batch_ = nullptr; }
  if (ctx_) { llama_free(ctx_); ctx_ = nullptr; }
  if (model_) { llama_model_free(model_); model_ = nullptr; }
  vocab_ = nullptr;
  mem_ = nullptr;
  n_vocab_ = 0;
  n_past_ = 0;
  tokens_evaluated_ = 0;
}

bool Engine::load(const EngineOptions& options) {
  unload();
  device_ = options.device;

  llama_model_params mparams = llama_model_default_params();
  ConfigureModelParams(mparams, device_);

  model_ = llama_model_load_from_file(options.model_path.c_str(), mparams);
  if (!model_) {
    std::fprintf(stderr, "engine: failed to load model %s\n", options.model_path.c_str());
    return false;
  }
  vocab_ = llama_model_get_vocab(model_);
  n_vocab_ = llama_vocab_n_tokens(vocab_);

  llama_context_params cparams = llama_context_default_params();
  cparams.n_ctx = options.context_size;
  cparams.n_batch = std::min<std::uint32_t>(options.context_size, 512);
  // Single-sequence engine: every decode/snapshot runs on sequence 0, so extra
  // sequences only reserve KV metadata. With kv_unified=false they also split the
  // window into n_ctx/n_seq_max per sequence, shrinking what sequence 0 can use.
  // Pin to one sequence and keep the whole window for it until multi-sequence
  // decoding actually exists; a legacy settings value of 2-8 is ineffective.
  if (options.context_slots > 1) {
    std::fprintf(stderr, "engine: contextSlots=%d ignored; single-sequence engine uses 1\n",
                 options.context_slots);
  }
  cparams.n_seq_max = 1;
  cparams.kv_unified = true;
  if (options.threads > 0) {
    cparams.n_threads = options.threads;
    cparams.n_threads_batch = options.threads;
  }

  ctx_ = llama_init_from_model(model_, cparams);
  if (!ctx_) {
    std::fprintf(stderr, "engine: failed to create context\n");
    unload();
    return false;
  }
  mem_ = llama_get_memory(ctx_);
  batch_ = llama_batch_ext_init(ctx_);
  n_past_ = 0;
  return true;
}

// Per-sequence window: capacity and trim math run on sequence 0, so with a
// non-unified KV cache the total n_ctx must not be used (it would overestimate
// by n_seq_max). n_seq_max is pinned to 1 today, making the two equal.
std::uint32_t Engine::n_ctx() const { return ctx_ ? llama_n_ctx_seq(ctx_) : 0; }

std::vector<llama_token> Engine::tokenize(const std::string& text, bool add_special,
                                          bool parse_special) const {
  if (!vocab_) return {};
  std::vector<llama_token> tokens(text.size() + 8);
  int n = llama_tokenize(vocab_, text.c_str(), static_cast<int>(text.size()),
                         tokens.data(), static_cast<int>(tokens.size()),
                         add_special, parse_special);
  if (n < 0) {
    tokens.resize(-n);
    n = llama_tokenize(vocab_, text.c_str(), static_cast<int>(text.size()),
                       tokens.data(), static_cast<int>(tokens.size()),
                       add_special, parse_special);
  }
  if (n < 0) return {};
  tokens.resize(n);
  return tokens;
}

std::string Engine::detokenize(const std::vector<llama_token>& tokens) const {
  if (!vocab_ || tokens.empty()) return {};
  std::string text(tokens.size() * 8 + 16, '\0');
  int n = llama_detokenize(vocab_, tokens.data(), static_cast<int>(tokens.size()),
                           text.data(), static_cast<int>(text.size()), false, false);
  if (n < 0) {
    text.resize(-n);
    n = llama_detokenize(vocab_, tokens.data(), static_cast<int>(tokens.size()),
                         text.data(), static_cast<int>(text.size()), false, false);
  }
  if (n < 0) return {};
  text.resize(n);
  return text;
}

std::string Engine::token_piece(llama_token token) const {
  if (!vocab_) return {};
  char buf[256];
  int n = llama_token_to_piece(vocab_, token, buf, sizeof(buf), 0, false);
  if (n < 0) return {};
  return std::string(buf, n);
}

std::vector<llama_token> Engine::build_prompt(const std::string& system_prompt) const {
  if (!model_) return {};
  // Two-pass fetch: llama_model_meta_val_str returns the full value length even when
  // the buffer truncates it (llama.h: allocate length + 1 for the NUL), so size the
  // buffer from that return instead of the former fixed char[8192]. MiniCPM5-1B
  // embeds a 9062-byte template, which the fixed buffer silently dropped, falling
  // back to plain tokenization and losing the <|im_start|> framing. Every fallback
  // path logs to stderr so it is observable.
  char probe = '\0';
  const int tn = llama_model_meta_val_str(model_, "tokenizer.chat_template", &probe, sizeof(probe));
  if (tn > 0) {
    std::string tmpl(static_cast<std::size_t>(tn) + 1, '\0');
    llama_model_meta_val_str(model_, "tokenizer.chat_template", tmpl.data(), tmpl.size());
    llama_chat_message msg{"system", system_prompt.c_str()};
    std::string buf(system_prompt.size() * 2 + 512, '\0');
    int n = llama_chat_apply_template(tmpl.c_str(), &msg, 1, true, buf.data(),
                                      static_cast<int>(buf.size()));
    if (n > 0) {
      if (n > static_cast<int>(buf.size())) {
        buf.resize(static_cast<std::size_t>(n));
        n = llama_chat_apply_template(tmpl.c_str(), &msg, 1, true, buf.data(),
                                      static_cast<int>(buf.size()));
      }
      if (n > 0) {
        buf.resize(static_cast<std::size_t>(n));
        return tokenize(buf, true, true);
      }
      std::fprintf(stderr,
                   "engine: chat template apply failed rc=%d (template %d bytes); "
                   "plain tokenization\n",
                   n, tn);
    } else {
      std::fprintf(stderr, "engine: chat template not recognized rc=%d (template %d bytes); "
                           "plain tokenization\n",
                   n, tn);
    }
  } else {
    std::fprintf(stderr, "engine: no usable tokenizer.chat_template metadata rc=%d; "
                         "plain tokenization\n",
                 tn);
  }
  return tokenize(system_prompt, true, false);
}

namespace {
std::atomic<std::int64_t> g_decode_request_epoch{0};
std::atomic<std::int64_t> g_decode_cancel_epoch{-1};
thread_local std::int64_t t_request_epoch = 0;
thread_local bool t_cancel_allowed = false;
thread_local bool t_pipe_candidates = false;
thread_local int t_scope_depth = 0;
}  // namespace

std::int64_t NextDecodeRequestEpoch() {
  return ++g_decode_request_epoch;
}

void SetDecodeCancelEpoch(std::int64_t epoch) {
  // Monotonic max (R2 P2): connection watchers run concurrently; a stale
  // connection's late disconnect must not lower the epoch below a newer
  // request's cancel target.
  std::int64_t current = g_decode_cancel_epoch.load(std::memory_order_relaxed);
  while (epoch > current &&
         !g_decode_cancel_epoch.compare_exchange_weak(
             current, epoch, std::memory_order_release, std::memory_order_relaxed)) {
  }
}

// Scope inheritance (R3): the outermost (depth-0) scope stamps the dispatch
// epoch and MARKS t_pipe_candidates from its argument; the outer scope never
// arms the gate itself (replay/commit/trim stay transactional). Inner scopes
// (Backend::complete_sentence) reuse the dispatch epoch and arm the gate ONLY
// when a legitimate outer pipe candidates dispatch marked t_pipe_candidates;
// a direct complete_sentence call with no outer scope (HTTP thread, depth 0)
// never arms, so a newer pipe disconnect cannot truncate in-flight HTTP
// candidates (cancel only ever matches the owning request's epoch).
DecodeCancelScope::DecodeCancelScope(bool cancellable)
    : prev_epoch_(t_request_epoch), prev_allowed_(t_cancel_allowed) {
  if (t_scope_depth == 0) {
    epoch_ = NextDecodeRequestEpoch();
    t_request_epoch = epoch_;
    prev_pipe_candidates_ = t_pipe_candidates;
    t_pipe_candidates = cancellable;
    t_cancel_allowed = false;
  } else {
    epoch_ = t_request_epoch;
    t_cancel_allowed = t_pipe_candidates;
  }
  ++t_scope_depth;
}

DecodeCancelScope::~DecodeCancelScope() {
  --t_scope_depth;
  if (t_scope_depth == 0) {
    t_request_epoch = prev_epoch_;
    t_cancel_allowed = prev_allowed_;
    t_pipe_candidates = prev_pipe_candidates_;
  }
}

std::vector<float> Engine::eval_next(const std::vector<llama_token>& tokens) {
  if (!ctx_ || tokens.empty()) return {};
  // Cooperative cancel (M21): a client disconnect during this request's handler
  // stops the remaining decode loop (complete_sentence breaks on empty probs).
  if (t_cancel_allowed &&
      g_decode_cancel_epoch.load(std::memory_order_acquire) >= t_request_epoch) {
    return {};
  }
  const std::size_t chunk_limit =
      std::max<std::uint32_t>(1, llama_n_batch(ctx_));
  const std::size_t n = tokens.size();
  const llama_pos base = n_past_;
  // Capacity is validated before the first chunk: chunked decoding is not
  // transactional inside llama.cpp, so a mid-way overflow would leave earlier
  // chunks in the KV while this function reports failure.
  const std::size_t ctx_size = n_ctx();
  if (base < 0 || static_cast<std::size_t>(base) > ctx_size ||
      n > ctx_size - static_cast<std::size_t>(base)) {
    std::fprintf(stderr, "engine: eval_next out of context (pos=%d n=%zu n_ctx=%zu)\n",
                 static_cast<int>(base), n, ctx_size);
    return {};
  }
  // Undo any chunks already written when a later chunk fails: callers only apply
  // their own bookkeeping (n_past, context tokens) when probabilities are returned.
  auto rollback = [this, base]() {
    if (mem_) llama_memory_seq_rm(mem_, 0, base, -1);
  };
  for (std::size_t start = 0; start < n; start += chunk_limit) {
    const std::size_t end = std::min(n, start + chunk_limit);
    llama_batch_ext_clear(batch_);
    for (std::size_t i = start; i < end; ++i) {
      int idx = llama_batch_ext_add_token(batch_, 0, tokens[i]);
      if (idx < 0) {
        rollback();
        return {};
      }
      llama_pos pos = base + static_cast<llama_pos>(i);
      llama_batch_ext_set_pos(batch_, idx, &pos);
      llama_batch_ext_set_output_logits(batch_, idx, i + 1 == n);
    }
    int rc = llama_process(ctx_, LLAMA_PROCESS_TYPE_DECODE, batch_);
    if (rc != 0) {
      std::fprintf(stderr, "engine: llama_process failed rc=%d\n", rc);
      rollback();
      return {};
    }
  }
  const float* logits = llama_get_logits_ith(ctx_, -1);
  if (!logits) {
    rollback();
    return {};
  }

  std::vector<float> probs(n_vocab_);
  float max_logit = -INFINITY;
  for (int i = 0; i < n_vocab_; ++i) max_logit = std::max(max_logit, logits[i]);
  double sum = 0.0;
  for (int i = 0; i < n_vocab_; ++i) {
    probs[i] = std::exp(logits[i] - max_logit);
    sum += probs[i];
  }
  if (sum > 0.0) {
    const float inv = static_cast<float>(1.0 / sum);
    for (int i = 0; i < n_vocab_; ++i) probs[i] *= inv;
  }
  n_past_ = base + static_cast<llama_pos>(n);
  tokens_evaluated_ += static_cast<std::uint64_t>(n);
  return probs;
}

void Engine::memory_clear() {
  if (mem_) llama_memory_clear(mem_, true);
  n_past_ = 0;
}

void Engine::seq_rm(llama_pos p0, llama_pos p1) {
  if (mem_) llama_memory_seq_rm(mem_, 0, p0, p1);
  n_past_ = p0;
}

std::vector<std::uint8_t> Engine::save_seq_state() {
  if (!ctx_) return {};
  const std::size_t size = llama_state_seq_get_size(ctx_, 0);
  if (size == 0) return {};
  std::vector<std::uint8_t> data(size);
  const std::size_t written = llama_state_seq_get_data(ctx_, data.data(), data.size(), 0);
  if (written == 0) return {};
  data.resize(written);
  return data;
}

bool Engine::load_seq_state(const std::vector<std::uint8_t>& data) {
  if (!ctx_ || data.empty()) return false;
  // The restore is not transactional: the live sequence is dropped first and a
  // corrupt/truncated snapshot can fail halfway through. On failure leave the
  // sequence empty and n_past at 0 so callers cannot keep using stale metadata
  // (they must rebuild the prompt instead of trusting their old prefix).
  if (mem_) llama_memory_clear(mem_, true);
  n_past_ = 0;
  const std::size_t read = llama_state_seq_set_data(ctx_, data.data(), data.size(), 0);
  if (read == 0) {
    if (mem_) llama_memory_clear(mem_, true);
    n_past_ = 0;
    return false;
  }
  return true;
}

}  // namespace llm_ime
