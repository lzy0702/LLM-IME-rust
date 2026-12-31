#pragma once

#include <atomic>
#include <cstdint>
#include <functional>
#include <string>

#include "llm_ime/msgpack.h"

namespace llm_ime {

// Per-connection cancel state (M21 R1): the handler side stores the request
// epoch it is serving (under handler_mutex) into served_epoch; the disconnect
// watcher hands the same state back so main.cpp can raise the engine cancel
// epoch to THAT connection's request only. A stale connection's late
// disconnect then targets an older epoch and cannot cancel the newer active
// request.
struct PipeConnState {
  std::atomic<std::int64_t> served_epoch{0};
};

// Handler receives a decoded request map, whether it arrived as a binary frame,
// and the serving connection's state; returns the response map. The server
// handles JSON-line / LIM1 framing.
using PipeHandler =
    std::function<MsgValue(const MsgValue& req, bool binary, PipeConnState& conn)>;

// Run a blocking named-pipe server loop (one connection at a time). on_listening, when
// set, runs once after the first (exclusive) pipe instance exists and before the server
// accepts connections; the caller uses it to publish discovery only when the pipe is up.
// on_disconnect, when set, runs with the disconnected connection's state once its client
// side goes away while the connection is being served (M21 cooperative cancel: the
// caller raises the engine's decode cancel epoch to that connection's served epoch).
// Returns false on a fatal pipe-creation error (for example another backend already owns
// the pipe).
bool RunPipeServer(const std::string& pipe_path, const PipeHandler& handler,
                   const std::function<void()>& on_listening = {},
                   const std::function<void(const PipeConnState&)>& on_disconnect = {});

}  // namespace llm_ime
