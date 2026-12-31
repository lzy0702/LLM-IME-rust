#pragma once

#include <algorithm>
#include <chrono>
#include <cstdint>
#include <functional>

#include "llm_ime/input_state.h"

namespace llm_ime {

// Budget for a selection key (space/digit/punctuation) pressed while the
// backend is still loading candidates. The wait only blocks the UI thread
// during loading; docs/deployment/engine-softmax-long-input.md measures
// longinput rounds at p50 259.8ms with the tail extending to ~400ms, so
// 400ms covers the common tail while slower results fall through to the
// deferred-selection path in TextService::HandleKeyDown.
inline constexpr std::chrono::milliseconds kCandidateRefreshWait{400};

// Waits for an in-flight candidate request so a selection key can use the
// refreshed candidates. Returns true only when fresh candidates are available.
// The seq snapshot is captured before draining: results already queued (or
// enqueued while draining) are then observed by the drain itself, instead of
// a wait for the *next* result dead-waiting on a seq that already moved.
inline bool WaitForCandidateRefresh(
    InputStateMachine& input, const std::function<void()>& drain,
    const std::function<std::uint64_t()>& snapshot_seq,
    const std::function<bool(std::uint64_t, std::chrono::milliseconds)>& wait_since,
    std::chrono::milliseconds timeout) {
  const auto deadline = std::chrono::steady_clock::now() + timeout;
  while (true) {
    const std::uint64_t seq = snapshot_seq();
    if (drain) drain();
    if (input.has_fresh_candidates()) return true;
    if (!input.loading() || !input.composing()) return false;
    const auto now = std::chrono::steady_clock::now();
    if (now >= deadline) return false;
    const auto remaining = std::max(
        std::chrono::milliseconds(1),
        std::chrono::duration_cast<std::chrono::milliseconds>(deadline - now));
    if (!wait_since(seq, remaining)) return false;
  }
}

}  // namespace llm_ime
