#ifndef _CRT_SECURE_NO_WARNINGS
#define _CRT_SECURE_NO_WARNINGS
#endif

#include <Windows.h>

#include <array>
#include <atomic>
#include <chrono>
#include <condition_variable>
#include <cstdint>
#include <cstdlib>
#include <exception>
#include <iostream>
#include <mutex>
#include <stdexcept>
#include <string>
#include <thread>
#include <vector>

#include "llm_ime/backend_worker.h"
#include "llm_ime/input_state.h"
#include "llm_ime/msgpack.h"
#include "llm_ime/pipe_client.h"
#include "llm_ime/protocol.h"

namespace llm_ime {
// Test-only query defined in pipe_client.cpp; the public header stays unchanged.
DWORD LastPipeClientWin32Error();
}

namespace {

using llm_ime::BackendOperation;
using llm_ime::BackendResult;
using llm_ime::MsgValue;

// 1.5x is the local criterion for "one timeout budget, not two". The measured
// span also contains DrainOverlappedIo (CancelIoEx + GetOverlappedResult) and
// the scheduler wake-up after the wait, which are not part of the budget and
// can stretch on a loaded CI host. CI or an explicit override widens the bound
// to 1.75x - still below the 2x a same-call JSON retry would take, so the
// one-budget-vs-two discriminator stays valid.
double TimeoutSlack() {
  if (const char* value = std::getenv("LLM_IME_STRESS_TIMEOUT_SLACK")) {
    const double parsed = std::atof(value);
    if (parsed > 1.0 && parsed < 2.0) return parsed;
  }
  return std::getenv("CI") != nullptr ? 1.75 : 1.5;
}

void Require(bool condition, const char* message) {
  if (!condition) throw std::runtime_error(message);
}

bool ReadExact(HANDLE pipe, char* target, std::size_t size) {
  std::size_t offset = 0;
  while (offset < size) {
    DWORD bytes = 0;
    if (!ReadFile(pipe, target + offset, static_cast<DWORD>(size - offset), &bytes,
                  nullptr)) {
      return false;
    }
    if (bytes == 0) return false;
    offset += bytes;
  }
  return true;
}

bool ReadFrame(HANDLE pipe, MsgValue* value) {
  std::array<char, 8> header = {};
  if (!ReadExact(pipe, header.data(), header.size())) return false;
  if (!std::string_view(header.data(), 4).starts_with("LIM")) {
    throw std::runtime_error("Mock received a non-LIM1 request");
  }
  if (header[3] != '1') throw std::runtime_error("Mock frame magic mismatch");
  const auto* bytes = reinterpret_cast<const unsigned char*>(header.data());
  const std::uint32_t size = (static_cast<std::uint32_t>(bytes[4]) << 24) |
                             (static_cast<std::uint32_t>(bytes[5]) << 16) |
                             (static_cast<std::uint32_t>(bytes[6]) << 8) | bytes[7];
  if (size > 4 * 1024 * 1024) throw std::runtime_error("Mock request is too large");
  std::vector<std::uint8_t> frame = {'L', 'I', 'M', '1'};
  frame.insert(frame.end(), header.begin() + 4, header.end());
  const std::size_t old_size = frame.size();
  frame.resize(old_size + size);
  if (!ReadExact(pipe, reinterpret_cast<char*>(frame.data() + old_size), size)) {
    return false;
  }
  *value = llm_ime::DecodeLim1Frame(frame);
  return true;
}

bool WriteFrame(HANDLE pipe, const MsgValue& value) {
  const auto frame = llm_ime::EncodeLim1Frame(value);
  const char* data = reinterpret_cast<const char*>(frame.data());
  std::size_t offset = 0;
  while (offset < frame.size()) {
    DWORD written = 0;
    if (!WriteFile(pipe, data + offset, static_cast<DWORD>(frame.size() - offset),
                   &written, nullptr)) {
      return false;
    }
    offset += written;
  }
  return FlushFileBuffers(pipe) != 0;
}

std::wstring PipePath(std::wstring_view suffix) {
  return L"\\\\.\\pipe\\llm_ime_" + std::wstring(suffix) + L"_" +
         std::to_wstring(GetCurrentProcessId());
}

HANDLE CreatePipe(const std::wstring& path) {
  HANDLE pipe = CreateNamedPipeW(
      path.c_str(), PIPE_ACCESS_DUPLEX,
      PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT |
          PIPE_REJECT_REMOTE_CLIENTS,
      4, 64 * 1024, 64 * 1024, 0, nullptr);
  Require(pipe != INVALID_HANDLE_VALUE, "CreateNamedPipe failed");
  return pipe;
}

void Connect(HANDLE pipe) {
  const BOOL connected = ConnectNamedPipe(pipe, nullptr);
  if (!connected && GetLastError() != ERROR_PIPE_CONNECTED) {
    throw std::runtime_error("ConnectNamedPipe failed");
  }
}

MsgValue Candidates(std::string packed, std::string style = "full") {
  MsgValue response = MsgValue::Map();
  response.members.emplace_back("cand", MsgValue::String(std::move(packed)));
  response.members.emplace_back("punctStyle", MsgValue::String(std::move(style)));
  response.members.emplace_back("total", MsgValue::UInt(2));
  response.members.emplace_back("count", MsgValue::UInt(2));
  return response;
}

void TestMsgPackAndPackedCandidates() {
  MsgValue root = MsgValue::Map();
  root.members.emplace_back("nil", MsgValue::Nil());
  root.members.emplace_back("bool", MsgValue::Bool(true));
  root.members.emplace_back("uint", MsgValue::UInt(0x1'0000'0001ULL));
  root.members.emplace_back("int", MsgValue::Int(-1234567));
  root.members.emplace_back("double", MsgValue::Double(1.25));
  root.members.emplace_back("text", MsgValue::String("你好"));
  const auto frame = llm_ime::EncodeLim1Frame(root);
  const MsgValue decoded = llm_ime::DecodeLim1Frame(frame);
  Require(decoded.type == MsgValue::Type::Map &&
              decoded.Find("uint")->unsigned_value == 0x1'0000'0001ULL &&
              decoded.Find("int")->signed_value == -1234567 &&
              decoded.Find("double")->double_value == 1.25 &&
              decoded.Find("text")->text == "你好",
          "MessagePack round trip failed");

  MsgValue response = Candidates("拳脚\x1f" "4\x1e" "全角\x1f" "8", "auto");
  response.members.emplace_back("page", MsgValue::UInt(1));
  response.members.emplace_back("pageSize", MsgValue::UInt(512));
  const auto packed_frame = llm_ime::EncodeLim1Frame(response);
  const std::string bytes(reinterpret_cast<const char*>(packed_frame.data()),
                          packed_frame.size());
  const auto parsed = llm_ime::ParseCandidatesResponseEx(bytes);
  Require(parsed.candidates.size() == 2 &&
              parsed.candidates[0].word == L"拳脚" &&
              parsed.candidates[0].consumed_keys == 4 &&
              parsed.candidates[1].consumed_keys == 8 &&
              parsed.has_punct_style &&
              parsed.punct_style == llm_ime::PunctStyle::Auto,
          "Packed LIM1 candidate parsing failed");
  bool rejected = false;
  try {
    llm_ime::DecodeLim1Frame(std::span<const std::uint8_t>(packed_frame.data(), 7));
  } catch (const std::exception&) {
    rejected = true;
  }
  Require(rejected, "Truncated LIM1 frame was accepted");
}

void TestPersistentPartialCommit() {
  const std::wstring path = PipePath(L"persistent");
  HANDLE pipe = CreatePipe(path);
  std::exception_ptr server_error;
  std::thread server([&]() {
    try {
      Connect(pipe);
      for (int index = 0; index < 5; ++index) {
        MsgValue request;
        Require(ReadFrame(pipe, &request), "Persistent mock request ended early");
        const std::string type = llm_ime::MsgString(request.Find("type"), "type");
        if (index == 0) {
          Require(type == "session", "Persistent session was not first");
          MsgValue response = MsgValue::Map();
          response.members.emplace_back("sessionId", MsgValue::String("worker"));
          response.members.emplace_back("created", MsgValue::Bool(true));
          Require(WriteFrame(pipe, response), "Persistent session response failed");
        } else if (index == 1 || index == 3) {
          Require(type == "candidates", "Persistent candidates type mismatch");
          Require(llm_ime::MsgString(request.Find("format"), "format") == "packed" &&
                      llm_ime::MsgUnsigned(request.Find("page"), "page") == 1 &&
                      llm_ime::MsgUnsigned(request.Find("pageSize"), "pageSize") == 512,
                  "Binary page/pageSize request mismatch");
          const std::string keys = llm_ime::MsgString(request.Find("keys"), "keys");
          Require(WriteFrame(pipe, Candidates(index == 1 ? "拳脚\x1f" "4\x1e" "全角\x1f" "8"
                                                        : "脚\x1f" "4")),
                  "Persistent candidate response failed");
          Require((index == 1 && keys == "quanjiao") || (index == 3 && keys == "jiao"),
                  "Persistent remaining keys mismatch");
        } else {
          Require(type == "commit", "Persistent commit type mismatch");
          const MsgValue* is_new = request.Find("new");
          Require(is_new != nullptr && is_new->type == MsgValue::Type::Bool &&
                      is_new->boolean == (index == 4),
                  "Partial/final commit new flag mismatch");
          MsgValue response = MsgValue::Map();
          response.members.emplace_back("committedText",
                                        MsgValue::String(index == 2 ? "拳脚" : "脚"));
          Require(WriteFrame(pipe, response), "Persistent commit response failed");
        }
      }
      DisconnectNamedPipe(pipe);
    } catch (...) {
      server_error = std::current_exception();
    }
  });

  std::mutex mutex;
  std::condition_variable condition;
  std::vector<BackendResult> results;
  llm_ime::BackendWorker worker(path, [&](BackendResult&& result) {
    {
      std::lock_guard lock(mutex);
      results.push_back(std::move(result));
    }
    condition.notify_all();
  });
  worker.Start("worker");
  worker.RequestCandidates("worker", "quanjiao", 1);
  {
      std::unique_lock lock(mutex);
      Require(condition.wait_for(lock, std::chrono::seconds(8), [&]() {
                return !results.empty() &&
                       results.back().operation == BackendOperation::Candidates;
              }),
              "First persistent candidates timed out");
  }
  worker.Commit("worker", L"拳脚", false);
  worker.RequestCandidates("worker", "jiao", 2);
  {
      std::unique_lock lock(mutex);
      Require(condition.wait_for(lock, std::chrono::seconds(8), [&]() {
                return results.size() >= 4 &&
                       results[3].operation == BackendOperation::Candidates;
              }),
              "Remaining persistent candidates timed out");
  }
  worker.Commit("worker", L"脚", true);
  {
      std::unique_lock lock(mutex);
      Require(condition.wait_for(lock, std::chrono::seconds(8),
                                 [&]() { return results.size() == 5; }),
              "Final persistent commit timed out");
  }
  worker.Stop();
  server.join();
  CloseHandle(pipe);
  if (server_error) std::rethrow_exception(server_error);
  Require(results.size() == 5 && results[1].candidates.size() == 2 &&
              results[3].candidates.size() == 2 &&
              results[3].candidates[1].word == L"∠" &&
              worker.metrics().connects == 1,
          "Persistent binary connection was not reused");
}

// A server that answers the binary request with a plain JSON line cannot speak
// the binary protocol: the client downgrades to JSON and retries once.
void TestJsonFallback() {
  const std::wstring path = PipePath(L"fallback");
  HANDLE pipe = CreatePipe(path);
  std::exception_ptr server_error;
  std::thread server([&]() {
    try {
      Connect(pipe);
      MsgValue request;
      Require(ReadFrame(pipe, &request), "Fallback binary request was not received");
      const std::string not_binary = "{\"sessionId\":\"fallback\",\"created\":true}\n";
      DWORD written = 0;
      Require(WriteFile(pipe, not_binary.data(), static_cast<DWORD>(not_binary.size()),
                        &written, nullptr) && written == not_binary.size(),
              "Fallback non-binary response failed");
      FlushFileBuffers(pipe);
      DisconnectNamedPipe(pipe);

      Connect(pipe);
      std::string request_json;
      std::array<char, 256> buffer = {};
      while (request_json.find('\n') == std::string::npos) {
        DWORD bytes = 0;
        Require(ReadFile(pipe, buffer.data(), static_cast<DWORD>(buffer.size()),
                         &bytes, nullptr) && bytes > 0,
                "Fallback JSON request failed");
        request_json.append(buffer.data(), bytes);
      }
      Require(request_json.find("\"type\":\"session\"") != std::string::npos,
              "Fallback request was not line JSON");
      const std::string response = "{\"sessionId\":\"fallback\",\"created\":true}\n";
      DWORD written_json = 0;
      Require(WriteFile(pipe, response.data(), static_cast<DWORD>(response.size()),
                        &written_json, nullptr) && written_json == response.size(),
              "Fallback JSON response failed");
      FlushFileBuffers(pipe);
      DisconnectNamedPipe(pipe);
    } catch (...) {
      server_error = std::current_exception();
    }
  });

  llm_ime::PipeClient client(path);
  std::string response;
  std::exception_ptr client_error;
  try {
    response = client.CreateSession("fallback", 500);
  } catch (...) {
    client_error = std::current_exception();
    CancelIoEx(pipe, nullptr);
    DisconnectNamedPipe(pipe);
  }
  server.join();
  CloseHandle(pipe);
  if (server_error) std::rethrow_exception(server_error);
  if (client_error) std::rethrow_exception(client_error);
  Require(response.find("\"sessionId\":\"fallback\"") != std::string::npos,
          "Binary-to-JSON fallback response mismatch");
}

// A timeout is a transient stall, not a protocol mismatch: the binary channel
// must stay selected (no permanent JSON downgrade) and the failure costs one
// timeout budget, not two. The mock stalls the first binary request for two
// budgets, then serves the retry and records its framing. RED on the old
// same-call JSON retry: it would wait for the reconnect and succeed after ~2x
// the budget (and retry_mode would be "json"); GREEN after the fix: the first
// call surfaces the timeout after one budget and the retry stays binary.
void TestTimeoutKeepsBinary() {
  const std::wstring path = PipePath(L"timeout-binary");
  HANDLE pipe = CreatePipe(path);
  constexpr DWORD kTimeoutMs = 300;
  std::string retry_mode;
  std::exception_ptr server_error;
  std::thread server([&]() {
    try {
      Connect(pipe);
      MsgValue request;
      Require(ReadFrame(pipe, &request), "Timeout binary request was not received");
      // Stall past the client deadline, then accept its next connection.
      std::this_thread::sleep_for(std::chrono::milliseconds(2 * kTimeoutMs));
      DisconnectNamedPipe(pipe);

      Connect(pipe);
      std::array<char, 8> header = {};
      Require(ReadExact(pipe, header.data(), header.size()),
              "Timeout retry request was not received");
      if (std::string_view(header.data(), 4) == "LIM1") {
        retry_mode = "binary";
        const auto* bytes = reinterpret_cast<const unsigned char*>(header.data());
        const std::uint32_t size = (static_cast<std::uint32_t>(bytes[4]) << 24) |
                                   (static_cast<std::uint32_t>(bytes[5]) << 16) |
                                   (static_cast<std::uint32_t>(bytes[6]) << 8) | bytes[7];
        Require(size <= 64 * 1024, "Timeout binary payload is too large");
        std::vector<char> payload(size);
        Require(ReadExact(pipe, payload.data(), payload.size()),
                "Timeout binary payload was not received");
        MsgValue response = MsgValue::Map();
        response.members.emplace_back("sessionId", MsgValue::String("timeout"));
        Require(WriteFrame(pipe, response), "Timeout binary response failed");
      } else {
        retry_mode = "json";
        std::string request_json(header.data(), header.size());
        std::array<char, 256> buffer = {};
        while (request_json.find('\n') == std::string::npos) {
          DWORD bytes_read = 0;
          Require(ReadFile(pipe, buffer.data(), static_cast<DWORD>(buffer.size()),
                           &bytes_read, nullptr) && bytes_read > 0,
                  "Timeout JSON request failed");
          request_json.append(buffer.data(), bytes_read);
        }
        const std::string response = "{\"sessionId\":\"timeout\"}\n";
        DWORD written = 0;
        Require(WriteFile(pipe, response.data(), static_cast<DWORD>(response.size()),
                          &written, nullptr) && written == response.size(),
                "Timeout JSON response failed");
        FlushFileBuffers(pipe);
      }
      DisconnectNamedPipe(pipe);
    } catch (...) {
      server_error = std::current_exception();
    }
  });

  llm_ime::PipeClient client(path);
  const auto started = std::chrono::steady_clock::now();
  bool timed_out = false;
  try {
    client.CreateSession("timeout", kTimeoutMs);
  } catch (const std::exception&) {
    timed_out = true;
  }
  const double elapsed_ms =
      std::chrono::duration<double, std::milli>(std::chrono::steady_clock::now() - started)
          .count();
  std::string retry_response;
  std::exception_ptr retry_error;
  if (timed_out) {
    try {
      retry_response = client.CreateSession("timeout", 2000);
    } catch (...) {
      retry_error = std::current_exception();
      // Unblock the mock's ConnectNamedPipe so join cannot hang.
      CancelIoEx(pipe, nullptr);
      DisconnectNamedPipe(pipe);
    }
  }
  server.join();
  CloseHandle(pipe);
  if (retry_error) std::rethrow_exception(retry_error);
  if (server_error) std::rethrow_exception(server_error);
  Require(timed_out, "Timeout did not surface to the caller");
  // Only the FIRST call is timed: a second in-call timeout (old JSON retry)
  // would land at ~2x the budget, so 1.5x separates one budget from two.
  Require(elapsed_ms < TimeoutSlack() * kTimeoutMs,
          "Timeout blocked for more than one timeout budget");
  llm_ime::ValidateBackendResponse(retry_response);
  Require(retry_mode == "binary", "Timeout permanently downgraded the pipe to JSON");
}

// WaitNamedPipeW reports ERROR_SEM_TIMEOUT when its wait expires on a busy
// pipe. That is a transient stall, not a protocol mismatch: the call must
// throw once and keep the binary channel for the next call.
void TestBusyPipeTimeoutKeepsBinary() {
  const std::wstring path = PipePath(L"busy-timeout");
  constexpr DWORD kTimeoutMs = 300;
  HANDLE pipe = CreateNamedPipeW(
      path.c_str(), PIPE_ACCESS_DUPLEX,
      PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS, 1,
      64 * 1024, 64 * 1024, 0, nullptr);
  Require(pipe != INVALID_HANDLE_VALUE, "Busy CreateNamedPipe failed");
  // Occupy the single instance: the client's CreateFile gets ERROR_PIPE_BUSY and
  // WaitNamedPipeW waits until the deadline.
  HANDLE holder = CreateFileW(path.c_str(), GENERIC_READ | GENERIC_WRITE, 0, nullptr,
                              OPEN_EXISTING, 0, nullptr);
  Require(holder != INVALID_HANDLE_VALUE, "Busy holder CreateFile failed");
  std::atomic<bool> release{false};
  std::string retry_mode;
  std::exception_ptr server_error;
  std::thread server([&]() {
    try {
      Connect(pipe);
      while (!release.load()) std::this_thread::sleep_for(std::chrono::milliseconds(5));
      DisconnectNamedPipe(pipe);
      Connect(pipe);
      std::array<char, 8> header = {};
      Require(ReadExact(pipe, header.data(), header.size()),
              "Busy retry request was not received");
      if (std::string_view(header.data(), 4) == "LIM1") {
        retry_mode = "binary";
        const auto* bytes = reinterpret_cast<const unsigned char*>(header.data());
        const std::uint32_t size = (static_cast<std::uint32_t>(bytes[4]) << 24) |
                                   (static_cast<std::uint32_t>(bytes[5]) << 16) |
                                   (static_cast<std::uint32_t>(bytes[6]) << 8) | bytes[7];
        Require(size <= 64 * 1024, "Busy binary payload is too large");
        std::vector<char> payload(size);
        Require(ReadExact(pipe, payload.data(), payload.size()),
                "Busy binary payload was not received");
        MsgValue response = MsgValue::Map();
        response.members.emplace_back("sessionId", MsgValue::String("busy"));
        Require(WriteFrame(pipe, response), "Busy binary response failed");
      } else {
        retry_mode = "json";
        std::string request_json(header.data(), header.size());
        std::array<char, 256> buffer = {};
        while (request_json.find('\n') == std::string::npos) {
          DWORD bytes = 0;
          Require(ReadFile(pipe, buffer.data(), static_cast<DWORD>(buffer.size()), &bytes,
                           nullptr) && bytes > 0,
                  "Busy JSON request failed");
          request_json.append(buffer.data(), bytes);
        }
        const std::string response = "{\"sessionId\":\"busy\"}\n";
        DWORD written = 0;
        Require(WriteFile(pipe, response.data(), static_cast<DWORD>(response.size()),
                          &written, nullptr) && written == response.size(),
                "Busy JSON response failed");
        FlushFileBuffers(pipe);
      }
      DisconnectNamedPipe(pipe);
    } catch (...) {
      server_error = std::current_exception();
    }
  });

  llm_ime::PipeClient client(path);
  bool timed_out = false;
  DWORD error_code = ERROR_SUCCESS;
  const auto started = std::chrono::steady_clock::now();
  try {
    client.CreateSession("busy", kTimeoutMs);
  } catch (const std::exception&) {
    timed_out = true;
    error_code = llm_ime::LastPipeClientWin32Error();
  }
  const double elapsed_ms =
      std::chrono::duration<double, std::milli>(std::chrono::steady_clock::now() - started)
          .count();
  release.store(true);
  std::string retry_response;
  std::exception_ptr retry_error;
  if (timed_out) {
    try {
      retry_response = client.CreateSession("busy", 2000);
    } catch (...) {
      retry_error = std::current_exception();
      CancelIoEx(pipe, nullptr);
      DisconnectNamedPipe(pipe);
    }
  }
  server.join();
  CloseHandle(holder);
  CloseHandle(pipe);
  if (retry_error) std::rethrow_exception(retry_error);
  if (server_error) std::rethrow_exception(server_error);
  Require(timed_out, "Busy pipe wait did not time out");
  // Pin the exact failure: WaitNamedPipeW's ERROR_SEM_TIMEOUT (121), not a
  // generic deadline ERROR_TIMEOUT (1460) or an immediate ERROR_FILE_NOT_FOUND
  // (2). Without this, any exception would count as the busy-pipe branch.
  Require(error_code == ERROR_SEM_TIMEOUT,
          "Busy pipe wait did not fail with ERROR_SEM_TIMEOUT");
  // About one budget: an immediate failure is far below the lower bound, and a
  // same-call JSON retry would take two budgets.
  Require(elapsed_ms >= 0.75 * kTimeoutMs && elapsed_ms < TimeoutSlack() * kTimeoutMs,
          "Busy pipe wait did not consume about one timeout budget");
  Require(retry_mode == "binary",
          "Busy pipe wait permanently downgraded the pipe to JSON");
  llm_ime::ValidateBackendResponse(retry_response);
}

// Cold start: the backend pipe does not exist yet. ERROR_FILE_NOT_FOUND is a
// transient error (backend still starting), so the first call must throw
// without downgrading the channel to JSON; once the server exists, the next
// call must still send a LIM1 binary frame.
void TestMissingPipeKeepsBinary() {
  const std::wstring path = PipePath(L"cold-start");
  llm_ime::PipeClient client(path);
  bool failed = false;
  try {
    client.CreateSession("cold", 500);
  } catch (const std::exception&) {
    failed = true;
  }
  Require(failed, "Missing pipe did not surface an error");
  Require(llm_ime::LastPipeClientWin32Error() == ERROR_FILE_NOT_FOUND,
          "Missing pipe failed for an unexpected reason");

  HANDLE pipe = CreatePipe(path);
  std::string request_mode;
  std::exception_ptr server_error;
  std::thread server([&]() {
    try {
      Connect(pipe);
      MsgValue request;
      Require(ReadFrame(pipe, &request), "Cold-start request was not received");
      request_mode = "binary";
      MsgValue response = MsgValue::Map();
      response.members.emplace_back("sessionId", MsgValue::String("cold"));
      Require(WriteFrame(pipe, response), "Cold-start response failed");
      DisconnectNamedPipe(pipe);
    } catch (...) {
      server_error = std::current_exception();
    }
  });
  std::string response;
  std::exception_ptr client_error;
  try {
    response = client.CreateSession("cold", 2000);
  } catch (...) {
    client_error = std::current_exception();
    CancelIoEx(pipe, nullptr);
    DisconnectNamedPipe(pipe);
  }
  server.join();
  CloseHandle(pipe);
  if (client_error) std::rethrow_exception(client_error);
  if (server_error) std::rethrow_exception(server_error);
  Require(request_mode == "binary", "Cold start downgraded the pipe to JSON");
  llm_ime::ValidateBackendResponse(response);
}

// A Win32 failure that is neither a timeout nor a disconnect means the server
// cannot serve the binary protocol: the client downgrades to JSON for the rest
// of the process. A pipe created with PIPE_ACCESS_INBOUND only lets the client
// write, so CreateFile(read|write) fails with ERROR_ACCESS_DENIED. The next
// call against a healthy duplex mock must arrive as line JSON and succeed.
void TestNonTimeoutWin32DowngradesToJson() {
  const std::wstring path = PipePath(L"win32-fallback");
  HANDLE denied = CreateNamedPipeW(
      path.c_str(), PIPE_ACCESS_INBOUND,
      PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS, 1,
      64 * 1024, 64 * 1024, 0, nullptr);
  Require(denied != INVALID_HANDLE_VALUE, "Win32 fallback CreateNamedPipe failed");
  llm_ime::PipeClient client(path);
  bool failed = false;
  try {
    client.CreateSession("fallback", 500);
  } catch (const std::exception&) {
    failed = true;
  }
  CloseHandle(denied);
  Require(failed, "Access-denied pipe did not surface an error");

  HANDLE pipe = CreatePipe(path);
  std::string request_mode;
  std::exception_ptr server_error;
  std::thread server([&]() {
    try {
      Connect(pipe);
      std::array<char, 8> header = {};
      Require(ReadExact(pipe, header.data(), header.size()),
              "Fallback retry request was not received");
      if (std::string_view(header.data(), 4) == "LIM1") {
        request_mode = "binary";
      } else {
        request_mode = "json";
        std::string request_json(header.data(), header.size());
        std::array<char, 256> buffer = {};
        while (request_json.find('\n') == std::string::npos) {
          DWORD bytes = 0;
          Require(ReadFile(pipe, buffer.data(), static_cast<DWORD>(buffer.size()), &bytes,
                           nullptr) && bytes > 0,
                  "Fallback JSON request read failed");
          request_json.append(buffer.data(), bytes);
        }
        Require(request_json.find("\"type\":\"session\"") != std::string::npos,
                "Fallback retry was not line JSON");
        const std::string response = "{\"sessionId\":\"fallback\"}\n";
        DWORD written = 0;
        Require(WriteFile(pipe, response.data(), static_cast<DWORD>(response.size()),
                          &written, nullptr) && written == response.size(),
                "Fallback JSON response failed");
        FlushFileBuffers(pipe);
      }
      DisconnectNamedPipe(pipe);
    } catch (...) {
      server_error = std::current_exception();
    }
  });
  std::string response;
  std::exception_ptr client_error;
  try {
    response = client.CreateSession("fallback", 2000);
  } catch (...) {
    client_error = std::current_exception();
    CancelIoEx(pipe, nullptr);
    DisconnectNamedPipe(pipe);
  }
  server.join();
  CloseHandle(pipe);
  if (client_error) std::rethrow_exception(client_error);
  if (server_error) std::rethrow_exception(server_error);
  Require(request_mode == "json", "Non-timeout Win32 failure did not downgrade to JSON");
  llm_ime::ValidateBackendResponse(response);
}

void TestReconnectAfterDisconnect() {
  const std::wstring path = PipePath(L"reconnect");
  HANDLE pipe = CreatePipe(path);
  std::exception_ptr server_error;
  std::thread server([&]() {
    try {
      Connect(pipe);
      MsgValue request;
      Require(ReadFrame(pipe, &request), "Reconnect session request failed");
      MsgValue response = MsgValue::Map();
      response.members.emplace_back("sessionId", MsgValue::String("reconnect"));
      Require(WriteFrame(pipe, response), "Reconnect session response failed");
      DisconnectNamedPipe(pipe);

      Connect(pipe);
      Require(ReadFrame(pipe, &request), "Reconnect dropped request failed");
      DisconnectNamedPipe(pipe);

      Connect(pipe);
      Require(ReadFrame(pipe, &request), "Reconnect recovery request failed");
      Require(WriteFrame(pipe, response), "Reconnect recovery response failed");
      DisconnectNamedPipe(pipe);
    } catch (...) {
      server_error = std::current_exception();
    }
  });

  llm_ime::PipeClient client(path);
  llm_ime::ValidateBackendResponse(client.CreateSession("reconnect"));
  bool dropped = false;
  bool recovered = false;
  for (int attempt = 0; attempt < 3 && !recovered; ++attempt) {
    try {
      llm_ime::ValidateBackendResponse(client.Warmup("reconnect", 1000));
      recovered = true;
    } catch (const std::exception&) {
      dropped = true;
    }
  }
  Require(dropped && recovered, "Pipe did not recover after service loss");
  Require(client.connect_count() == 3, "Pipe did not reconnect after service loss");
  server.join();
  CloseHandle(pipe);
  if (server_error) std::rethrow_exception(server_error);
}

void TestCancellationStress() {
  constexpr std::size_t kGenerations = 30;
  const std::wstring path = PipePath(L"stress");
  HANDLE pipe = CreatePipe(path);
  std::atomic<bool> stop_server = false;
  std::mutex request_mutex;
  std::condition_variable request_condition;
  bool first_request = false;
  std::exception_ptr server_error;
  std::thread server([&]() {
    try {
      bool final_response = false;
      while (!stop_server && !final_response) {
        Connect(pipe);
        while (!stop_server) {
          MsgValue request;
          if (!ReadFrame(pipe, &request)) break;
          const std::string type = llm_ime::MsgString(request.Find("type"), "type");
          if (type == "session") {
            MsgValue response = MsgValue::Map();
            response.members.emplace_back("sessionId", MsgValue::String("stress"));
            if (!WriteFrame(pipe, response)) break;
            continue;
          }
          const std::string keys = llm_ime::MsgString(request.Find("keys"), "keys");
          {
            std::lock_guard lock(request_mutex);
            if (keys == "a") first_request = true;
          }
          request_condition.notify_all();
          std::this_thread::sleep_for(keys == "a" ? std::chrono::milliseconds(150)
                                                 : std::chrono::milliseconds(4));
          MsgValue response = Candidates("新\x1f" + std::to_string(keys.size()));
          if (!WriteFrame(pipe, response)) break;
          if (keys.size() == kGenerations) {
            final_response = true;
            break;
          }
        }
        DisconnectNamedPipe(pipe);
      }
    } catch (...) {
      server_error = std::current_exception();
    }
  });

  std::mutex mutex;
  std::condition_variable condition;
  std::vector<BackendResult> results;
  llm_ime::BackendWorker worker(path, [&](BackendResult&& result) {
    {
      std::lock_guard lock(mutex);
      results.push_back(std::move(result));
    }
    condition.notify_all();
  });
  worker.Start("stress");
  worker.RequestCandidates("stress", "a", 1);
  {
    std::unique_lock lock(request_mutex);
    Require(request_condition.wait_for(lock, std::chrono::seconds(5),
                                       [&]() { return first_request; }),
            "Stress first request did not start");
  }

  llm_ime::InputStateMachine input;
  for (std::size_t generation = 1; generation <= kGenerations; ++generation) {
    const auto decision = input.PreviewKey('A', {});
    input.Apply(decision);
    if (generation > 1) {
      worker.RequestCandidates("stress", std::string(generation, 'a'), generation);
    }
  }

  bool accepted_final = false;
  const auto deadline = std::chrono::steady_clock::now() + std::chrono::seconds(15);
  while (!accepted_final && std::chrono::steady_clock::now() < deadline) {
    std::vector<BackendResult> pending;
    {
      std::unique_lock lock(mutex);
      condition.wait_for(lock, std::chrono::milliseconds(100),
                         [&]() { return !results.empty(); });
      pending.swap(results);
    }
    for (const auto& result : pending) {
      if (result.operation != BackendOperation::Candidates || !result.error.empty()) {
        continue;
      }
      if (input.ApplyCandidates(result.generation, result.keys, result.candidates)) {
        Require(result.generation == kGenerations,
                "A stale stress response replaced current candidates");
        accepted_final = true;
      }
    }
  }
  stop_server = true;
  worker.Stop();
  CancelIoEx(pipe, nullptr);
  DisconnectNamedPipe(pipe);
  server.join();
  CloseHandle(pipe);
  if (server_error) std::rethrow_exception(server_error);

  const auto metrics = worker.metrics();
  Require(accepted_final && input.raw_keys() == std::string(kGenerations, 'a') &&
              input.candidates().size() == 1 && input.candidates()[0].word == L"新",
          "Final stress candidate did not arrive intact");
  Require(metrics.cancelled > 0 && metrics.cancellations > 0 && metrics.connects >= 2,
          "Stress did not exercise active cancellation/reconnect");
  Require(metrics.max_queue_us > 0 && metrics.total_round_trip_us > 0 &&
              metrics.completed >= 2,
          "Queue/round-trip metrics were not collected");
}

// A2 regression: when the candidate generation changes while a request is
// blocked connecting to a busy pipe, WaitForIo's generation pre-check must
// drain the pending stack OVERLAPPED (CancelIoEx + GetOverlappedResult(TRUE))
// before throwing RequestCancelled. A single connected instance forces the
// client into WaitNamedPipe after RequestBinary's CheckCurrent; bumping the
// tracker while it waits guarantees the pre-check sees the stale generation
// once a second instance lets EnsureConnected return and async pipe I/O
// starts.
//
// The pre-check must also cancel well before the binary timeout: without it,
// the pending ReadFile times out (>= 4000 ms), Request falls back to JSON, and
// RequestJson's CheckCurrent throws the same RequestCancelled with an empty
// error string, mimicking the fixed path. PipeClient has no existing
// binary-only/test hook to disable that fallback, so a strict wall-clock bound
// below the binary timeout is the observable discriminator.
//
// To avoid the scheduling race where the tracker is bumped before the requester
// reaches RequestBinary's CheckCurrent (which would cancel before connecting),
// each attempt waits for an explicit requester-done event while waiting for the
// second instance connect, and the whole case is bounded to three attempts.
void TestGenerationCancelPrecheckDrain() {
  constexpr DWORD kMaxInstances = 2;
  constexpr DWORD kRequestTimeoutMs = 4000;
  constexpr auto kPrecheckBudget = std::chrono::milliseconds(2000);
  constexpr auto kSettle = std::chrono::milliseconds(150);
  constexpr int kMaxAttempts = 3;

  for (int attempt = 1; attempt <= kMaxAttempts; ++attempt) {
    const std::wstring path =
        PipePath(L"generation-drain-" + std::to_wstring(attempt));
    const auto create_server_pipe = [&]() {
      return CreateNamedPipeW(
          path.c_str(), PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED,
          PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT |
              PIPE_REJECT_REMOTE_CLIENTS,
          kMaxInstances, 4096, 4096, 0, nullptr);
    };
    const auto connect_server_pipe = [](HANDLE pipe, DWORD timeout_ms) {
      HANDLE event = CreateEventW(nullptr, TRUE, FALSE, nullptr);
      if (event == nullptr) return false;
      OVERLAPPED overlapped = {};
      overlapped.hEvent = event;
      bool connected = false;
      const BOOL started = ConnectNamedPipe(pipe, &overlapped);
      if (started) {
        connected = true;
      } else {
        const DWORD error = GetLastError();
        if (error == ERROR_PIPE_CONNECTED) {
          connected = true;
        } else if (error == ERROR_IO_PENDING) {
          if (WaitForSingleObject(event, timeout_ms) == WAIT_OBJECT_0) {
            DWORD ignored = 0;
            connected =
                GetOverlappedResult(pipe, &overlapped, &ignored, FALSE) != FALSE;
          } else {
            CancelIoEx(pipe, &overlapped);
            DWORD ignored = 0;
            GetOverlappedResult(pipe, &overlapped, &ignored, TRUE);
          }
        }
      }
      CloseHandle(event);
      return connected;
    };

    HANDLE busy_pipe = create_server_pipe();
    Require(busy_pipe != INVALID_HANDLE_VALUE,
            "Generation drain seed pipe failed");
    HANDLE dummy = INVALID_HANDLE_VALUE;
    std::thread dummy_client([&]() {
      dummy = CreateFileW(path.c_str(), GENERIC_READ | GENERIC_WRITE, 0,
                          nullptr, OPEN_EXISTING, 0, nullptr);
    });
    const bool busy_connected = connect_server_pipe(busy_pipe, 5000);
    if (!busy_connected) CloseHandle(busy_pipe);
    dummy_client.join();
    if (!busy_connected) busy_pipe = INVALID_HANDLE_VALUE;
    if (busy_pipe == INVALID_HANDLE_VALUE || dummy == INVALID_HANDLE_VALUE) {
      if (dummy != INVALID_HANDLE_VALUE) CloseHandle(dummy);
      if (busy_pipe != INVALID_HANDLE_VALUE) CloseHandle(busy_pipe);
      Require(false, "Generation drain could not seed a connected pipe instance");
    }

    DWORD probe_error = ERROR_SUCCESS;
    HANDLE probe = CreateFileW(path.c_str(), GENERIC_READ | GENERIC_WRITE, 0,
                               nullptr, OPEN_EXISTING, 0, nullptr);
    if (probe != INVALID_HANDLE_VALUE) {
      CloseHandle(probe);
    } else {
      probe_error = GetLastError();
    }
    if (probe_error != ERROR_PIPE_BUSY) {
      CloseHandle(dummy);
      CloseHandle(busy_pipe);
      Require(false, "Generation drain seed pipe was not busy");
    }

    HANDLE requester_done = CreateEventW(nullptr, TRUE, FALSE, nullptr);
    HANDLE serve_connect_event = CreateEventW(nullptr, TRUE, FALSE, nullptr);
    if (requester_done == nullptr || serve_connect_event == nullptr) {
      if (requester_done != nullptr) CloseHandle(requester_done);
      if (serve_connect_event != nullptr) CloseHandle(serve_connect_event);
      CloseHandle(dummy);
      CloseHandle(busy_pipe);
      Require(false, "Generation drain event creation failed");
    }

    std::atomic<std::uint64_t> tracker{42};
    llm_ime::PipeClient client(path);
    client.SetGenerationTracker(&tracker);
    std::atomic<bool> started{false};
    bool cancelled = false;
    std::string error_text;
    const auto attempt_start = std::chrono::steady_clock::now();
    std::thread requester([&]() {
      started.store(true, std::memory_order_release);
      try {
        client.RequestCandidates("gen-drain", "aa", kRequestTimeoutMs, 42);
      } catch (const llm_ime::RequestCancelled&) {
        cancelled = true;
      } catch (const std::exception& error) {
        error_text = error.what();
      }
      SetEvent(requester_done);
    });
    while (!started.load(std::memory_order_acquire)) std::this_thread::yield();
    std::this_thread::sleep_for(kSettle);
    tracker.store(43, std::memory_order_release);

    HANDLE serve_pipe = create_server_pipe();
    bool serve_connected = false;
    if (serve_pipe != INVALID_HANDLE_VALUE) {
      OVERLAPPED overlapped = {};
      overlapped.hEvent = serve_connect_event;
      const BOOL started_connect = ConnectNamedPipe(serve_pipe, &overlapped);
      if (started_connect) {
        serve_connected = true;
      } else {
        const DWORD connect_error = GetLastError();
        if (connect_error == ERROR_PIPE_CONNECTED) {
          serve_connected = true;
        } else if (connect_error == ERROR_IO_PENDING) {
          HANDLE waits[] = {serve_connect_event, requester_done};
          const DWORD wait = WaitForMultipleObjects(2, waits, FALSE, 5000);
          if (wait == WAIT_OBJECT_0) {
            DWORD ignored = 0;
            serve_connected =
                GetOverlappedResult(serve_pipe, &overlapped, &ignored, FALSE) !=
                FALSE;
          } else {
            CancelIoEx(serve_pipe, &overlapped);
            DWORD ignored = 0;
            GetOverlappedResult(serve_pipe, &overlapped, &ignored, TRUE);
          }
        }
      }
    }
    requester.join();
    const auto join_elapsed = std::chrono::steady_clock::now() - attempt_start;
    CloseHandle(serve_connect_event);
    CloseHandle(requester_done);
    if (serve_pipe != INVALID_HANDLE_VALUE) CloseHandle(serve_pipe);
    CloseHandle(dummy);
    CloseHandle(busy_pipe);

    const bool scheduling_race =
        !serve_connected && cancelled && error_text.empty();
    if (scheduling_race && attempt < kMaxAttempts) continue;
    if (scheduling_race) {
      Require(false,
              "Generation drain requester raced past CheckCurrent on all attempts");
    }
    Require(error_text.empty(), "Generation drain raised an unexpected error");
    Require(cancelled,
            "Generation change during EnsureConnected did not cancel the request");
    Require(serve_connected,
            "Generation drain client never reached the second pipe instance");
    Require(join_elapsed < kPrecheckBudget,
            "Generation drain pre-check did not cancel before the binary timeout");
    return;
  }
}

}  // namespace

int wmain() {
  try {
    TestMsgPackAndPackedCandidates();
    TestPersistentPartialCommit();
    TestJsonFallback();
    TestTimeoutKeepsBinary();
    TestBusyPipeTimeoutKeepsBinary();
    TestMissingPipeKeepsBinary();
    TestNonTimeoutWin32DowngradesToJson();
    TestReconnectAfterDisconnect();
    TestCancellationStress();
    TestGenerationCancelPrecheckDrain();
    std::cout << "LLM IME LIM1/persistence/reconnect/stress tests passed\n";
    return 0;
  } catch (const std::exception& error) {
    std::cerr << "Protocol stress test failed: " << error.what() << '\n';
    return 1;
  }
}
