#include "llm_ime/pipe_client.h"

#include <array>
#include <utility>

#include "llm_ime/diagnostics.h"
#include "llm_ime/msgpack.h"

namespace llm_ime {
namespace {

constexpr std::size_t kMaxResponseBytes = 4 * 1024 * 1024;
constexpr std::size_t kCandidatePageSize = 512;

// Last Win32 code raised by this module, queried by protocol_stress_tests to pin
// the busy-pipe (ERROR_SEM_TIMEOUT) and cold-start (ERROR_FILE_NOT_FOUND)
// branches. One relaxed store on the error path only: no production behaviour
// or performance change.
std::atomic<DWORD> g_last_win32_error{ERROR_SUCCESS};

class Win32Exception final : public std::runtime_error {
 public:
  Win32Exception(DWORD code, const char* operation)
      : std::runtime_error(std::string(operation) +
                           " failed with Win32 error " + std::to_string(code)),
        code(code) {}
  const DWORD code;
};

[[noreturn]] void ThrowWin32(DWORD error, const char* operation) {
  g_last_win32_error.store(error, std::memory_order_relaxed);
  throw Win32Exception(error, operation);
}

bool IsDisconnect(DWORD error) {
  return error == ERROR_BROKEN_PIPE || error == ERROR_PIPE_NOT_CONNECTED ||
         error == ERROR_NO_DATA;
}

DWORD RemainingTimeout(ULONGLONG deadline) {
  const ULONGLONG now = GetTickCount64();
  if (now >= deadline) return 0;
  const ULONGLONG remaining = deadline - now;
  return remaining > MAXDWORD ? MAXDWORD : static_cast<DWORD>(remaining);
}

// Drain a pending overlapped operation before its stack OVERLAPPED/buffer
// leaves scope, so the kernel can never complete into an unwound frame.
// CancelIoEx returns FALSE with ERROR_NOT_FOUND when the I/O already
// completed; GetOverlappedResult(..., TRUE) then returns the stored
// completion immediately, so an already-finished request does not block.
void DrainOverlappedIo(HANDLE pipe, OVERLAPPED* overlapped) {
  CancelIoEx(pipe, overlapped);
  DWORD ignored = 0;
  GetOverlappedResult(pipe, overlapped, &ignored, TRUE);
}

void LogPipeConnection(const std::wstring& path, std::wstring_view stage, DWORD error) {
  WriteDiagnostic(L"pipe path=" + path + L" stage=" + std::wstring(stage) +
                  (error == ERROR_SUCCESS ? L" result=success" : L" result=failure") +
                  L" error=" + std::to_wstring(error));
}

std::string EscapeJson(std::string_view value) {
  constexpr char hex[] = "0123456789abcdef";
  std::string escaped;
  escaped.reserve(value.size() + 2);
  for (const unsigned char ch : value) {
    switch (ch) {
      case '"': escaped += "\\\""; break;
      case '\\': escaped += "\\\\"; break;
      case '\b': escaped += "\\b"; break;
      case '\f': escaped += "\\f"; break;
      case '\n': escaped += "\\n"; break;
      case '\r': escaped += "\\r"; break;
      case '\t': escaped += "\\t"; break;
      default:
        if (ch < 0x20) {
          escaped += "\\u00";
          escaped += hex[(ch >> 4) & 0x0f];
          escaped += hex[ch & 0x0f];
        } else {
          escaped += static_cast<char>(ch);
        }
        break;
    }
  }
  return escaped;
}

class ActiveRequestGuard final {
 public:
  explicit ActiveRequestGuard(std::atomic<int>& active) : active_(active) {}
  ~ActiveRequestGuard() { active_.store(0); }

 private:
  std::atomic<int>& active_;
};

}  // namespace

// Test query (declared in protocol_stress_tests.cpp): the Win32 code behind the
// most recent PipeClient failure. Kept out of the public header on purpose.
DWORD LastPipeClientWin32Error() {
  return g_last_win32_error.load(std::memory_order_relaxed);
}

PipeClient::PipeClient(std::wstring pipe_path, bool prefer_binary)
    : pipe_path_(NormalizePipeName(std::move(pipe_path))), binary_mode_(prefer_binary) {
  io_event_ = CreateEventW(nullptr, TRUE, FALSE, nullptr);
  cancel_event_ = CreateEventW(nullptr, TRUE, FALSE, nullptr);
  if (io_event_ == nullptr || cancel_event_ == nullptr) {
    const DWORD error = GetLastError();
    if (io_event_ != nullptr) CloseHandle(io_event_);
    if (cancel_event_ != nullptr) CloseHandle(cancel_event_);
    io_event_ = nullptr;
    cancel_event_ = nullptr;
    ThrowWin32(error, "CreateEvent");
  }
}

PipeClient::~PipeClient() {
  ClosePipe();
  if (io_event_ != nullptr) CloseHandle(io_event_);
  if (cancel_event_ != nullptr) CloseHandle(cancel_event_);
}

void PipeClient::SetGenerationTracker(
    const std::atomic<std::uint64_t>* generation) {
  generation_tracker_ = generation;
}

void PipeClient::CancelOutstanding(bool include_non_candidates) const {
  const int active = active_request_type_.load();
  if (active == 0 || (active != 1 && !include_non_candidates)) return;
  cancel_count_.fetch_add(1);
  SetEvent(cancel_event_);
  std::lock_guard lock(handle_mutex_);
  if (pipe_ != INVALID_HANDLE_VALUE) CancelIoEx(pipe_, nullptr);
}

std::string PipeClient::CreateSession(std::string_view session_id,
                                      DWORD timeout_ms) const {
  return Request("session", session_id, nullptr, nullptr, true, true, timeout_ms, 0);
}

std::string PipeClient::Warmup(std::string_view session_id,
                               DWORD timeout_ms) const {
  return Request("warmup", session_id, nullptr, nullptr, true, true, timeout_ms, 0);
}

std::string PipeClient::Probe(DWORD timeout_ms) const {
  return Request("settings", "llm-ime-launch-probe", nullptr, nullptr, false,
                 false, timeout_ms, 0);
}

std::string PipeClient::RequestCandidates(std::string_view session_id,
                                          std::string_view keys,
                                          DWORD timeout_ms,
                                          std::uint64_t generation) const {
  const std::string owned_keys(keys);
  return Request("candidates", session_id, &owned_keys, nullptr, true, true,
                 timeout_ms, generation);
}

std::string PipeClient::Commit(std::string_view session_id,
                               std::string_view utf8_text, bool is_new,
                               bool update, DWORD timeout_ms) const {
  if (utf8_text.empty()) throw std::invalid_argument("Empty commit text");
  const std::string owned_text(utf8_text);
  return Request("commit", session_id, nullptr, &owned_text, is_new, update,
                 timeout_ms, 0);
}

std::string PipeClient::Reset(std::string_view session_id,
                              DWORD timeout_ms) const {
  return Request("reset", session_id, nullptr, nullptr, true, true, timeout_ms, 0);
}

void PipeClient::CheckCurrent(std::string_view type,
                              std::uint64_t generation) const {
  if (type == "candidates" && generation_tracker_ != nullptr &&
      generation != generation_tracker_->load(std::memory_order_acquire)) {
    throw RequestCancelled();
  }
}

std::string PipeClient::Request(std::string_view type,
                                std::string_view session_id,
                                const std::string* keys,
                                const std::string* text, bool is_new,
                                bool update, DWORD timeout_ms,
                                std::uint64_t generation) const {
  if (type.empty() || session_id.empty() || timeout_ms == 0) {
    throw std::invalid_argument("Invalid pipe request");
  }
  CheckCurrent(type, generation);
  ResetEvent(cancel_event_);
  active_generation_.store(generation);
  active_request_type_.store(type == "candidates" ? 1 : 2);
  ActiveRequestGuard active_guard(active_request_type_);

  if (binary_mode_) {
    try {
      return RequestBinary(type, session_id, keys, text, is_new, update,
                           GetTickCount64() + timeout_ms);
    } catch (const RequestCancelled&) {
      ClosePipe();
      throw;
    } catch (const Win32Exception& error) {
      // WaitForIo already drained the pending OVERLAPPED before the throw, so
      // closing here is safe (d063482).
      ClosePipe();
      // Transient stalls surface once and keep the binary channel - the next
      // keystroke reconnects and retries binary:
      //  - a disconnect (server gone / pipe closed),
      //  - ERROR_TIMEOUT: an overlapped read/write wait expired,
      //  - ERROR_SEM_TIMEOUT: WaitNamedPipeW's wait expired because every pipe
      //    instance is busy (the documented error for this case),
      //  - ERROR_FILE_NOT_FOUND: the pipe does not exist yet (backend still
      //    starting).
      // Retrying in JSON inside the same call would double the stall (2x
      // timeout) and permanently downgrade a merely slow or not-yet-started
      // backend - and JSON would use the same pipe anyway.
      if (IsDisconnect(error.code) || error.code == ERROR_TIMEOUT ||
          error.code == ERROR_SEM_TIMEOUT || error.code == ERROR_FILE_NOT_FOUND) {
        throw;
      }
      // Any other Win32 failure means the server cannot serve the binary
      // protocol: fall back to JSON for this process.
      binary_mode_ = false;
      if (type == "commit") throw;
    } catch (...) {
      ClosePipe();
      binary_mode_ = false;
      if (type == "commit") throw;
    }
  }

  try {
    return RequestJson(type, session_id, keys, text, is_new, update,
                       GetTickCount64() + timeout_ms);
  } catch (...) {
    ClosePipe();
    throw;
  }
}

std::string PipeClient::RequestJson(std::string_view type,
                                    std::string_view session_id,
                                    const std::string* keys,
                                    const std::string* text, bool is_new,
                                    bool update, ULONGLONG deadline) const {
  std::string request = "{\"type\":\"" + EscapeJson(type) +
                        "\",\"sessionId\":\"" + EscapeJson(session_id) + "\"";
  if (keys != nullptr) request += ",\"keys\":\"" + EscapeJson(*keys) + "\"";
  if (text != nullptr) {
    request += ",\"text\":\"" + EscapeJson(*text) + "\"";
    request += ",\"new\":";
    request += is_new ? "true" : "false";
    request += ",\"update\":";
    request += update ? "true" : "false";
  }
  request += "}\n";
  CheckCurrent(type, active_generation_.load());
  EnsureConnected(deadline);
  WriteAll(request, deadline);
  return ReadLine(deadline);
}

std::string PipeClient::RequestBinary(std::string_view type,
                                      std::string_view session_id,
                                      const std::string* keys,
                                      const std::string* text, bool is_new,
                                      bool update, ULONGLONG deadline) const {
  MsgValue request = MsgValue::Map();
  request.members.emplace_back("type", MsgValue::String(std::string(type)));
  request.members.emplace_back("sessionId",
                               MsgValue::String(std::string(session_id)));
  if (keys != nullptr) {
    request.members.emplace_back("keys", MsgValue::String(*keys));
    request.members.emplace_back("format", MsgValue::String("packed"));
    request.members.emplace_back("page", MsgValue::UInt(1));
    request.members.emplace_back("pageSize", MsgValue::UInt(kCandidatePageSize));
  }
  if (text != nullptr) {
    request.members.emplace_back("text", MsgValue::String(*text));
    request.members.emplace_back("new", MsgValue::Bool(is_new));
    request.members.emplace_back("update", MsgValue::Bool(update));
  }
  const auto frame = EncodeLim1Frame(request);
  const std::string_view bytes(reinterpret_cast<const char*>(frame.data()), frame.size());
  CheckCurrent(type, active_generation_.load());
  EnsureConnected(deadline);
  WriteAll(bytes, deadline);
  return ReadBinaryFrame(deadline);
}

void PipeClient::EnsureConnected(ULONGLONG deadline) const {
  {
    std::lock_guard lock(handle_mutex_);
    if (pipe_ != INVALID_HANDLE_VALUE) return;
  }
  for (;;) {
    HANDLE raw = CreateFileW(pipe_path_.c_str(), GENERIC_READ | GENERIC_WRITE, 0,
                             nullptr, OPEN_EXISTING,
                             FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OVERLAPPED, nullptr);
    if (raw != INVALID_HANDLE_VALUE) {
      {
        std::lock_guard lock(handle_mutex_);
        pipe_ = raw;
      }
      connect_count_.fetch_add(1);
      LogPipeConnection(pipe_path_, L"create", ERROR_SUCCESS);
      return;
    }
    const DWORD error = GetLastError();
    LogPipeConnection(pipe_path_, L"create", error);
    if (error != ERROR_PIPE_BUSY) ThrowWin32(error, "CreateFile(pipe)");
    const DWORD timeout = RemainingTimeout(deadline);
    if (timeout == 0) {
      LogPipeConnection(pipe_path_, L"wait", ERROR_TIMEOUT);
      ThrowWin32(ERROR_TIMEOUT, "Connect(pipe)");
    }
    if (!WaitNamedPipeW(pipe_path_.c_str(), timeout)) {
      const DWORD wait_error = GetLastError();
      LogPipeConnection(pipe_path_, L"wait", wait_error);
      ThrowWin32(wait_error, "WaitNamedPipe");
    }
  }
}

void PipeClient::ClosePipe() const {
  std::lock_guard lock(handle_mutex_);
  if (pipe_ != INVALID_HANDLE_VALUE) {
    CloseHandle(pipe_);
    pipe_ = INVALID_HANDLE_VALUE;
  }
}

DWORD PipeClient::WaitForIo(OVERLAPPED* overlapped, DWORD timeout_ms,
                            DWORD* transferred) const {
  if (active_request_type_.load() == 1 && generation_tracker_ != nullptr &&
      active_generation_.load() != generation_tracker_->load(std::memory_order_acquire)) {
    DrainOverlappedIo(pipe_, overlapped);
    throw RequestCancelled();
  }
  HANDLE events[] = {io_event_, cancel_event_};
  const DWORD wait = WaitForMultipleObjects(2, events, FALSE, timeout_ms);
  if (wait == WAIT_OBJECT_0 + 1) {
    DrainOverlappedIo(pipe_, overlapped);
    throw RequestCancelled();
  }
  if (wait == WAIT_TIMEOUT) {
    DrainOverlappedIo(pipe_, overlapped);
    return ERROR_TIMEOUT;
  }
  if (wait != WAIT_OBJECT_0) {
    const DWORD wait_error =
        wait == WAIT_FAILED ? GetLastError() : ERROR_GEN_FAILURE;
    DrainOverlappedIo(pipe_, overlapped);
    return wait_error;
  }
  if (!GetOverlappedResult(pipe_, overlapped, transferred, FALSE)) {
    const DWORD error = GetLastError();
    if (error == ERROR_IO_INCOMPLETE) {
      DrainOverlappedIo(pipe_, overlapped);
    }
    if (error == ERROR_OPERATION_ABORTED) throw RequestCancelled();
    return error;
  }
  return ERROR_SUCCESS;
}

void PipeClient::WriteAll(std::string_view data, ULONGLONG deadline) const {
  std::size_t offset = 0;
  while (offset < data.size()) {
    OVERLAPPED overlapped = {};
    overlapped.hEvent = io_event_;
    ResetEvent(io_event_);
    DWORD written = 0;
    const BOOL ok = WriteFile(pipe_, data.data() + offset,
                              static_cast<DWORD>(data.size() - offset), &written,
                              &overlapped);
    if (!ok) {
      const DWORD error = GetLastError();
      if (error != ERROR_IO_PENDING) ThrowWin32(error, "WriteFile(pipe)");
      const DWORD wait_error =
          WaitForIo(&overlapped, RemainingTimeout(deadline), &written);
      if (wait_error != ERROR_SUCCESS) ThrowWin32(wait_error, "WriteFile(pipe wait)");
    }
    if (written == 0) ThrowWin32(ERROR_WRITE_FAULT, "WriteFile(pipe)");
    offset += written;
  }
}

void PipeClient::ReadExact(char* target, std::size_t size,
                           ULONGLONG deadline) const {
  std::size_t offset = 0;
  while (offset < size) {
    OVERLAPPED overlapped = {};
    overlapped.hEvent = io_event_;
    ResetEvent(io_event_);
    DWORD bytes = 0;
    const BOOL ok = ReadFile(pipe_, target + offset,
                             static_cast<DWORD>(size - offset), &bytes, &overlapped);
    if (!ok) {
      const DWORD error = GetLastError();
      if (error != ERROR_IO_PENDING) ThrowWin32(error, "ReadFile(pipe)");
      const DWORD wait_error =
          WaitForIo(&overlapped, RemainingTimeout(deadline), &bytes);
      if (wait_error != ERROR_SUCCESS) ThrowWin32(wait_error, "ReadFile(pipe wait)");
    }
    if (bytes == 0) ThrowWin32(ERROR_BROKEN_PIPE, "ReadFile(pipe)");
    offset += bytes;
  }
}

std::string PipeClient::ReadLine(ULONGLONG deadline) const {
  std::string response;
  std::array<char, 4096> buffer = {};
  for (;;) {
    OVERLAPPED overlapped = {};
    overlapped.hEvent = io_event_;
    ResetEvent(io_event_);
    DWORD bytes = 0;
    const BOOL ok = ReadFile(pipe_, buffer.data(), static_cast<DWORD>(buffer.size()),
                             &bytes, &overlapped);
    if (!ok) {
      const DWORD error = GetLastError();
      if (error != ERROR_IO_PENDING) ThrowWin32(error, "ReadFile(pipe)");
      const DWORD wait_error =
          WaitForIo(&overlapped, RemainingTimeout(deadline), &bytes);
      if (wait_error != ERROR_SUCCESS) ThrowWin32(wait_error, "ReadFile(pipe wait)");
    }
    if (bytes == 0) ThrowWin32(ERROR_BROKEN_PIPE, "ReadFile(pipe)");
    response.append(buffer.data(), bytes);
    if (response.size() > kMaxResponseBytes) {
      throw std::runtime_error("Pipe response exceeds 4 MiB");
    }
    const std::size_t newline = response.find('\n');
    if (newline != std::string::npos) {
      response.resize(newline);
      if (!response.empty() && response.back() == '\r') response.pop_back();
      if (response.empty()) throw std::runtime_error("Empty pipe response");
      return response;
    }
  }
}

std::string PipeClient::ReadBinaryFrame(ULONGLONG deadline) const {
  std::string response(8, '\0');
  ReadExact(response.data(), response.size(), deadline);
  if (!response.starts_with("LIM1")) {
    throw std::runtime_error("Pipe response is not a LIM1 frame");
  }
  const auto* bytes = reinterpret_cast<const unsigned char*>(response.data());
  const std::uint32_t payload = (static_cast<std::uint32_t>(bytes[4]) << 24) |
                                (static_cast<std::uint32_t>(bytes[5]) << 16) |
                                (static_cast<std::uint32_t>(bytes[6]) << 8) | bytes[7];
  if (payload > kMaxResponseBytes) {
    throw std::runtime_error("LIM1 response exceeds 4 MiB");
  }
  const std::size_t old_size = response.size();
  response.resize(old_size + payload);
  ReadExact(response.data() + old_size, payload, deadline);
  return response;
}

}  // namespace llm_ime
