#include "pipe_server.h"

#include <windows.h>

#include <aclapi.h>

#include <algorithm>
#include <atomic>
#include <cctype>
#include <chrono>
#include <cstdint>
#include <cstdio>
#include <cstring>
#include <limits>
#include <memory>
#include <mutex>
#include <thread>
#include <vector>

#include "json.h"
#include "protocol.h"

namespace llm_ime {
namespace {

constexpr std::size_t kHeaderSize = 8;  // "LIM1" + uint32 BE length

// Upper bound for one buffered wire message. 4 MiB is the largest message both
// ends already accept: PipeClient::kMaxResponseBytes caps a JSON line and a LIM1
// payload at 4 MiB (apps/ime/src/pipe_client.cpp) and DecodeMessagePack rejects
// payloads above kMaxPayload = 4 MiB (msgpack.cpp). Anything larger can never be
// a valid request, so the server refuses it before buffering or allocating it.
constexpr std::size_t kMaxFrameBytes = 4 * 1024 * 1024;

struct PipeSecurity {
  SECURITY_DESCRIPTOR sd{};
  PACL acl = nullptr;
  SECURITY_ATTRIBUTES sa{};

  ~PipeSecurity() {
    if (acl != nullptr) LocalFree(acl);
  }
};

// Explicit pipe DACL: the current process user's SID and SYSTEM get full access. Without
// it CreateNamedPipe uses the token default DACL, so an elevated launcher (installer)
// produces a pipe whose owner is the admin token and a same-user, non-elevated frontend
// can be denied; an explicit same-user DACL keeps the frontend working regardless of the
// backend's elevation (the installer now also launches the backend unelevated).
bool BuildPipeSecurity(PipeSecurity& out) {
  HANDLE token = nullptr;
  if (!OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &token)) return false;
  DWORD size = 0;
  GetTokenInformation(token, TokenUser, nullptr, 0, &size);
  std::vector<unsigned char> buffer(size);
  const bool got_user =
      size != 0 && GetTokenInformation(token, TokenUser, buffer.data(), size, &size) != FALSE;
  CloseHandle(token);
  if (!got_user) return false;

  EXPLICIT_ACCESSW entries[2] = {};
  std::size_t count = 0;
  auto add_sid = [&](PSID sid) {
    EXPLICIT_ACCESSW& entry = entries[count++];
    entry.grfAccessPermissions = GENERIC_ALL;
    entry.grfAccessMode = SET_ACCESS;
    entry.grfInheritance = NO_INHERITANCE;
    entry.Trustee.TrusteeForm = TRUSTEE_IS_SID;
    entry.Trustee.TrusteeType = TRUSTEE_IS_USER;
    entry.Trustee.ptstrName = reinterpret_cast<LPWSTR>(sid);
  };
  add_sid(reinterpret_cast<TOKEN_USER*>(buffer.data())->User.Sid);
  unsigned char system_sid[SECURITY_MAX_SID_SIZE] = {};
  DWORD system_sid_size = sizeof(system_sid);
  if (CreateWellKnownSid(WinLocalSystemSid, nullptr, system_sid, &system_sid_size)) {
    add_sid(system_sid);
  }

  if (!InitializeSecurityDescriptor(&out.sd, SECURITY_DESCRIPTOR_REVISION)) return false;
  if (SetEntriesInAclW(static_cast<ULONG>(count), entries, nullptr, &out.acl) != ERROR_SUCCESS) {
    return false;
  }
  if (!SetSecurityDescriptorDacl(&out.sd, TRUE, out.acl, FALSE)) return false;
  out.sa.nLength = sizeof(SECURITY_ATTRIBUTES);
  out.sa.lpSecurityDescriptor = &out.sd;
  out.sa.bInheritHandle = FALSE;
  return true;
}

// ---- overlapped pipe I/O --------------------------------------------------
// The pipe instance is created FILE_FLAG_OVERLAPPED, so every connect/read/write
// passes its own OVERLAPPED and an event the thread waits on: an idle connection
// costs no wakeups instead of a 1ms PeekNamedPipe poll. An OVERLAPPED must stay
// alive until the kernel completes the operation, so any early exit cancels and
// drains it first (CancelIoEx + GetOverlappedResult(TRUE)) - the same rule the
// frontend follows since the A2 use-after-free fix.

void DrainOverlappedIo(HANDLE pipe, OVERLAPPED* overlapped) {
  CancelIoEx(pipe, overlapped);
  DWORD ignored = 0;
  GetOverlappedResult(pipe, overlapped, &ignored, TRUE);
}

bool IsPipeGone(DWORD error) {
  return error == ERROR_BROKEN_PIPE || error == ERROR_PIPE_NOT_CONNECTED ||
         error == ERROR_NO_DATA || error == ERROR_OPERATION_ABORTED;
}

enum class IoStatus { kOk, kEof, kError };

IoStatus ReadChunk(HANDLE pipe, HANDLE event, char* data, DWORD size, DWORD& read) {
  OVERLAPPED overlapped{};
  overlapped.hEvent = event;
  ResetEvent(event);
  read = 0;
  if (ReadFile(pipe, data, size, &read, &overlapped)) {
    return read == 0 ? IoStatus::kEof : IoStatus::kOk;
  }
  DWORD error = GetLastError();
  if (error != ERROR_IO_PENDING) {
    return IsPipeGone(error) ? IoStatus::kEof : IoStatus::kError;
  }
  if (WaitForSingleObject(event, INFINITE) != WAIT_OBJECT_0) {
    DrainOverlappedIo(pipe, &overlapped);
    return IoStatus::kError;
  }
  if (!GetOverlappedResult(pipe, &overlapped, &read, FALSE)) {
    error = GetLastError();
    if (error == ERROR_MORE_DATA) return IoStatus::kOk;  // partial message, byte mode
    return IsPipeGone(error) ? IoStatus::kEof : IoStatus::kError;
  }
  return read == 0 ? IoStatus::kEof : IoStatus::kOk;
}

bool WriteAll(HANDLE pipe, HANDLE event, const void* data, DWORD size) {
  const char* p = static_cast<const char*>(data);
  DWORD remaining = size;
  while (remaining > 0) {
    OVERLAPPED overlapped{};
    overlapped.hEvent = event;
    ResetEvent(event);
    DWORD written = 0;
    if (!WriteFile(pipe, p, remaining, &written, &overlapped)) {
      const DWORD error = GetLastError();
      if (error != ERROR_IO_PENDING) return false;
      if (WaitForSingleObject(event, INFINITE) != WAIT_OBJECT_0) {
        DrainOverlappedIo(pipe, &overlapped);
        return false;
      }
      if (!GetOverlappedResult(pipe, &overlapped, &written, FALSE)) return false;
    }
    if (written == 0) return false;
    p += written;
    remaining -= written;
  }
  return true;
}

// ConnectNamedPipe must be overlapped on an overlapped instance; ERROR_PIPE_CONNECTED
// means the client connected between CreateNamedPipe and this call.
bool ConnectPipe(HANDLE pipe, HANDLE event) {
  OVERLAPPED overlapped{};
  overlapped.hEvent = event;
  ResetEvent(event);
  if (ConnectNamedPipe(pipe, &overlapped)) return true;
  DWORD error = GetLastError();
  if (error == ERROR_PIPE_CONNECTED) return true;
  if (error != ERROR_IO_PENDING) return false;
  if (WaitForSingleObject(event, INFINITE) != WAIT_OBJECT_0) {
    DrainOverlappedIo(pipe, &overlapped);
    return false;
  }
  DWORD ignored = 0;
  if (GetOverlappedResult(pipe, &overlapped, &ignored, FALSE)) return true;
  return GetLastError() == ERROR_PIPE_CONNECTED;
}

bool SendResponse(HANDLE h, HANDLE event, const MsgValue& resp, bool binary) {
  if (binary) {
    auto frame = EncodeLim1Frame(resp);
    return WriteAll(h, event, frame.data(), static_cast<DWORD>(frame.size()));
  }
  std::string line = SerializeJson(resp);
  line += '\n';
  return WriteAll(h, event, line.data(), static_cast<DWORD>(line.size()));
}

// Consume as many complete frames as possible from buffer; returns false when the
// connection should be dropped (oversized/malformed frame or a failed write).
bool ProcessBuffer(std::vector<std::uint8_t>& buffer, HANDLE h, HANDLE event,
                   const PipeHandler& handler, int& binary, PipeConnState& conn) {
  while (true) {
    if (binary < 0) {
      if (buffer.size() < 4) return true;
      binary = (std::memcmp(buffer.data(), "LIM1", 4) == 0) ? 1 : 0;
    }
    if (binary == 1) {
      if (buffer.size() < kHeaderSize) return true;
      const std::uint32_t length = (static_cast<std::uint32_t>(buffer[4]) << 24) |
                                   (static_cast<std::uint32_t>(buffer[5]) << 16) |
                                   (static_cast<std::uint32_t>(buffer[6]) << 8) |
                                   static_cast<std::uint32_t>(buffer[7]);
      if (length > kMaxFrameBytes) {
        std::fprintf(stderr,
                     "pipe: LIM1 frame length %lu exceeds the %zu-byte limit; dropping "
                     "connection%c",
                     static_cast<unsigned long>(length), kMaxFrameBytes, 10);
        return false;
      }
      // Compare before adding so a wrapped kHeaderSize + length can never pass.
      if (length > (std::numeric_limits<std::size_t>::max)() - kHeaderSize) return false;
      const std::size_t frame_size = kHeaderSize + static_cast<std::size_t>(length);
      if (buffer.size() < frame_size) return true;
      std::vector<std::uint8_t> payload(buffer.begin() + kHeaderSize,
                                        buffer.begin() + frame_size);
      buffer.erase(buffer.begin(), buffer.begin() + frame_size);
      MsgValue resp;
      try {
        MsgValue req = DecodeMessagePack(payload);
        resp = handler(req, true, conn);
      } catch (const std::exception& e) {
        resp = MakeError(e.what());
      }
      if (!SendResponse(h, event, resp, true)) return false;
    } else {
      auto it = std::find(buffer.begin(), buffer.end(), static_cast<std::uint8_t>('\n'));
      if (it == buffer.end()) {
        // A JSON line declares no length; cap the partial line too so a client
        // cannot grow the buffer without bound.
        if (buffer.size() > kMaxFrameBytes) {
          std::fprintf(stderr, "pipe: JSON line exceeds the %zu-byte limit; dropping connection%c",
                       kMaxFrameBytes, 10);
          return false;
        }
        return true;
      }
      // Same cap as the LIM1 path, applied before the line is materialized: the
      // partial-line check above only covers a line still waiting for '\n'.
      if (static_cast<std::size_t>(it - buffer.begin()) > kMaxFrameBytes) {
        std::fprintf(stderr, "pipe: JSON line exceeds the %zu-byte limit; dropping connection%c",
                     kMaxFrameBytes, 10);
        return false;
      }
      std::string line(buffer.begin(), it);
      buffer.erase(buffer.begin(), it + 1);
      // trim
      std::size_t a = 0, b = line.size();
      while (a < b && std::isspace(static_cast<unsigned char>(line[a]))) ++a;
      while (b > a && std::isspace(static_cast<unsigned char>(line[b - 1]))) --b;
      if (a == b) continue;
      MsgValue resp;
      try {
        MsgValue req = ParseJson(std::string_view(line).substr(a, b - a));
        resp = handler(req, false, conn);
      } catch (const std::exception& e) {
        resp = MakeError(e.what());
      }
      if (!SendResponse(h, event, resp, false)) return false;
    }
  }
}

void ServeConnection(HANDLE h, const PipeHandler& handler,
                     const std::function<void(const PipeConnState&)>& on_disconnect) {
  HANDLE io_event = CreateEventW(nullptr, TRUE, FALSE, nullptr);
  HANDLE handler_event = CreateEventW(nullptr, FALSE, FALSE, nullptr);
  if (io_event == nullptr || handler_event == nullptr) {
    if (io_event != nullptr) CloseHandle(io_event);
    if (handler_event != nullptr) CloseHandle(handler_event);
    DisconnectNamedPipe(h);
    return;
  }

  // M21 cooperative cancel: while the handler runs (the model decode), the
  // watcher peeks the pipe so a client disconnect mid-decode can cancel THIS
  // connection's served epoch (PeekNamedPipe runs beside ReadFile without
  // consuming request bytes; R1: per-connection binding). It polls only while a
  // handler is active - an idle connection waits on overlapped I/O instead - and
  // backs off 1ms..50ms: Peek has no overlapped form, and a concurrent overlapped
  // read would consume the next request's bytes.
  PipeConnState conn_state;
  std::atomic<bool> handler_active{false};
  std::atomic<bool> stop_watcher{false};
  std::thread watcher;
  if (on_disconnect) {
    watcher = std::thread([&]() {
      while (true) {
        WaitForSingleObject(handler_event, INFINITE);
        if (stop_watcher.load()) return;
        DWORD backoff_ms = 1;
        while (handler_active.load()) {
          DWORD available = 0;
          DWORD messages = 0;
          if (!PeekNamedPipe(h, nullptr, 0, nullptr, &available, &messages)) {
            on_disconnect(conn_state);
            return;
          }
          std::this_thread::sleep_for(std::chrono::milliseconds(backoff_ms));
          backoff_ms = (std::min<DWORD>)(backoff_ms * 2, 50);
        }
      }
    });
  }
  // Bracket each handler call so the watcher polls only while it is useful.
  const auto gated_handler = [&](const MsgValue& req, bool binary, PipeConnState& conn) {
    handler_active.store(true);
    SetEvent(handler_event);
    try {
      MsgValue result = handler(req, binary, conn);
      handler_active.store(false);
      return result;
    } catch (...) {
      handler_active.store(false);
      throw;
    }
  };

  std::vector<std::uint8_t> buffer;
  int binary = -1;
  char chunk[8192];
  while (true) {
    DWORD read = 0;
    if (ReadChunk(h, io_event, chunk, sizeof(chunk), read) != IoStatus::kOk) break;
    buffer.insert(buffer.end(), chunk, chunk + read);
    if (!ProcessBuffer(buffer, h, io_event, gated_handler, binary, conn_state)) break;
  }
  FlushFileBuffers(h);
  DisconnectNamedPipe(h);
  stop_watcher.store(true);
  if (watcher.joinable()) {
    SetEvent(handler_event);
    watcher.join();
  }
  CloseHandle(io_event);
  CloseHandle(handler_event);
}

// Owns the per-connection serving threads. A worker keeps its shared state alive,
// and the pool keeps the threads joinable so RunPipeServer can never return while
// a worker is still touching caller-owned objects (handler, on_disconnect, the
// engine behind them): the old detached thread captured RunPipeServer's stack by
// reference and could outlive it.
class ConnectionPool {
 public:
  ConnectionPool() = default;
  ConnectionPool(const ConnectionPool&) = delete;
  ConnectionPool& operator=(const ConnectionPool&) = delete;
  ~ConnectionPool() { Shutdown(); }

  void Start(HANDLE pipe, PipeHandler handler,
             std::function<void(const PipeConnState&)> on_disconnect) {
    auto worker = std::make_shared<Worker>();
    worker->pipe = pipe;
    std::lock_guard<std::mutex> lock(mutex_);
    // Reserve the slot before the thread exists: push_back must not throw once
    // it runs. The worker lambda keeps the Worker alive, so an allocation
    // failure at push_back would destroy the joinable std::thread inside that
    // very thread (std::terminate). Start is driven by the single accept loop,
    // so the reserved slot is still free at push_back.
    workers_.reserve(workers_.size() + 1);
    worker->thread =
        std::thread([worker, handler = std::move(handler),
                     on_disconnect = std::move(on_disconnect)]() {
          ServeConnection(worker->pipe, handler, on_disconnect);
          worker->done.store(true);
        });
    workers_.push_back(std::move(worker));
  }

  void ReapFinished() {
    std::vector<std::shared_ptr<Worker>> finished;
    {
      std::lock_guard<std::mutex> lock(mutex_);
      for (auto it = workers_.begin(); it != workers_.end();) {
        if ((*it)->done.load()) {
          finished.push_back(std::move(*it));
          it = workers_.erase(it);
        } else {
          ++it;
        }
      }
    }
    for (const auto& worker : finished) Join(*worker);
  }

  void Shutdown() {
    std::vector<std::shared_ptr<Worker>> workers;
    {
      std::lock_guard<std::mutex> lock(mutex_);
      workers.swap(workers_);
    }
    if (workers.empty()) return;
    // Unblock in-flight I/O, then let the disconnect watcher raise the cancel
    // epoch so a worker inside a long decode unwinds too.
    for (const auto& worker : workers) {
      DisconnectNamedPipe(worker->pipe);
      CancelIoEx(worker->pipe, nullptr);
    }
    for (const auto& worker : workers) Join(*worker);
  }

 private:
  struct Worker {
    std::thread thread;
    HANDLE pipe = INVALID_HANDLE_VALUE;
    std::atomic<bool> done{false};
  };

  static void Join(Worker& worker) {
    if (worker.thread.joinable()) worker.thread.join();
    if (worker.pipe != INVALID_HANDLE_VALUE) {
      CloseHandle(worker.pipe);
      worker.pipe = INVALID_HANDLE_VALUE;
    }
  }

  std::mutex mutex_;
  std::vector<std::shared_ptr<Worker>> workers_;
};

}  // namespace

bool RunPipeServer(const std::string& pipe_path_in, const PipeHandler& handler,
                   const std::function<void()>& on_listening,
                   const std::function<void(const PipeConnState&)>& on_disconnect) {
  // Accept both the full "\\.\pipe\name" form and a bare pipe name; the Win32 API only takes
  // the full form, and a bare LLM_IME_PIPE is the convenient thing to set from a shell.
  std::string pipe_path = pipe_path_in;
  {
    const std::string prefix = "\\\\.\\pipe\\";
    if (pipe_path.rfind(prefix, 0) != 0) pipe_path = prefix + pipe_path;
  }
  PipeSecurity security;
  if (!BuildPipeSecurity(security)) {
    std::fprintf(stderr, "pipe: cannot build a security descriptor for %s: %lu%c",
                 pipe_path.c_str(), GetLastError(), 10);
    return false;
  }
  std::printf("IME pipe server: %s (JSON line + LIM1, exclusive single instance)\n",
              pipe_path.c_str());
  std::fflush(stdout);

  // Workers share this block through a shared_ptr instead of capturing
  // RunPipeServer's stack by reference: handler and on_disconnect stay valid for
  // as long as any connection is served, and handler_mutex serializes model work
  // (one engine, one KV state).
  struct SharedState {
    std::mutex handler_mutex;
    PipeHandler handler;
    std::function<void(const PipeConnState&)> on_disconnect;
  };
  auto shared = std::make_shared<SharedState>();
  shared->handler = handler;
  shared->on_disconnect = on_disconnect;
  const PipeHandler locked_handler = [shared](const MsgValue& req, bool binary,
                                              PipeConnState& conn) {
    std::lock_guard<std::mutex> guard(shared->handler_mutex);
    return shared->handler(req, binary, conn);
  };

  HANDLE io_event = CreateEventW(nullptr, TRUE, FALSE, nullptr);
  if (io_event == nullptr) {
    std::fprintf(stderr, "pipe: CreateEvent failed: %lu%c", GetLastError(), 10);
    return false;
  }
  ConnectionPool pool;
  // FILE_FLAG_FIRST_PIPE_INSTANCE only applies to the creating call: it makes this process
  // the sole owner of the pipe name. A second backend fails here (ERROR_ACCESS_DENIED)
  // instead of silently joining the pipe and serving requests from the wrong process.
  bool first_instance = true;
  while (true) {
    pool.ReapFinished();
    DWORD open_mode = PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED;
    if (first_instance) open_mode |= FILE_FLAG_FIRST_PIPE_INSTANCE;
    HANDLE h = CreateNamedPipeA(pipe_path.c_str(), open_mode,
                                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                                PIPE_UNLIMITED_INSTANCES, 65536, 65536, 0, &security.sa);
    if (h == INVALID_HANDLE_VALUE) {
      const DWORD error = GetLastError();
      std::fprintf(stderr, "CreateNamedPipe(%s) failed: %lu", pipe_path.c_str(), error);
      if (first_instance) std::fprintf(stderr, " (another backend already owns this pipe)");
      std::fprintf(stderr, "%c", 10);
      CloseHandle(io_event);
      return false;  // ~ConnectionPool joins any workers still serving
    }
    if (first_instance) {
      first_instance = false;
      if (on_listening) on_listening();
    }
    if (!ConnectPipe(h, io_event)) {
      CloseHandle(h);
      continue;
    }
    try {
      pool.Start(h, locked_handler, shared->on_disconnect);
    } catch (const std::exception& e) {
      std::fprintf(stderr, "pipe: cannot start a connection thread: %s%c", e.what(), 10);
      DisconnectNamedPipe(h);
      CloseHandle(h);
    }
  }
  return true;
}

}  // namespace llm_ime
