#include <Windows.h>
#include <Psapi.h>

#include <array>
#include <atomic>
#include <chrono>
#include <condition_variable>
#include <cstdint>
#include <exception>
#include <iostream>
#include <mutex>
#include <stdexcept>
#include <string>
#include <thread>
#include <vector>

#include "llm_ime/backend_worker.h"
#include "llm_ime/msgpack.h"

namespace {

using llm_ime::BackendOperation;
using llm_ime::BackendResult;
using llm_ime::MsgValue;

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
  const auto* bytes = reinterpret_cast<const unsigned char*>(header.data());
  const std::uint32_t size = (static_cast<std::uint32_t>(bytes[4]) << 24) |
                             (static_cast<std::uint32_t>(bytes[5]) << 16) |
                             (static_cast<std::uint32_t>(bytes[6]) << 8) | bytes[7];
  if (size > 4 * 1024 * 1024) return false;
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
  DWORD written = 0;
  return WriteFile(pipe, data, static_cast<DWORD>(frame.size()), &written,
                   nullptr) &&
         written == frame.size() && FlushFileBuffers(pipe);
}

void Connect(HANDLE pipe) {
  const BOOL connected = ConnectNamedPipe(pipe, nullptr);
  if (!connected && GetLastError() != ERROR_PIPE_CONNECTED) {
    throw std::runtime_error("Stability mock ConnectNamedPipe failed");
  }
}

struct ResourceSnapshot {
  DWORD handles = 0;
  SIZE_T private_bytes = 0;
};

ResourceSnapshot Snapshot() {
  PROCESS_MEMORY_COUNTERS_EX memory = {};
  GetProcessMemoryInfo(GetCurrentProcess(),
                       reinterpret_cast<PPROCESS_MEMORY_COUNTERS>(&memory),
                       sizeof(memory));
  DWORD handles = 0;
  GetProcessHandleCount(GetCurrentProcess(), &handles);
  return {handles, memory.PrivateUsage};
}

void TestLongRunAndLeaks() {
  constexpr int kRequests = 1000;
  const std::wstring path = L"\\\\.\\pipe\\llm_ime_stability_" +
                            std::to_wstring(GetCurrentProcessId());
  HANDLE pipe = CreateNamedPipeW(
      path.c_str(), PIPE_ACCESS_DUPLEX,
      PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT |
          PIPE_REJECT_REMOTE_CLIENTS,
      4, 64 * 1024, 64 * 1024, 0, nullptr);
  Require(pipe != INVALID_HANDLE_VALUE, "Stability CreateNamedPipe failed");
  std::atomic<bool> stop = false;
  std::exception_ptr server_error;
  std::thread server([&]() {
    try {
      int candidates = 0;
      while (!stop) {
        Connect(pipe);
        while (!stop) {
          MsgValue request;
          if (!ReadFrame(pipe, &request)) break;
          const std::string type = llm_ime::MsgString(request.Find("type"), "type");
          MsgValue response = MsgValue::Map();
          if (type == "session") {
            response.members.emplace_back("sessionId", MsgValue::String("stable"));
          } else {
            response.members.emplace_back("cand", MsgValue::String("甲\x1f" "1"));
            response.members.emplace_back("total", MsgValue::UInt(1));
            ++candidates;
          }
          const DWORD delay = candidates % 100 == 0 ? 2 : 1;
          std::this_thread::sleep_for(std::chrono::milliseconds(delay));
          if (!WriteFrame(pipe, response)) break;
          if (candidates > 0 && candidates % 100 == 0) {
            DisconnectNamedPipe(pipe);
            break;
          }
        }
        if (candidates >= kRequests && stop) break;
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
  const ResourceSnapshot before = Snapshot();
  worker.Start("stable");
  int errors = 0;
  for (int generation = 1; generation <= kRequests; ++generation) {
    worker.RequestCandidates("stable", "a", static_cast<std::uint64_t>(generation));
    std::unique_lock lock(mutex);
    const bool arrived = condition.wait_for(lock, std::chrono::seconds(10), [&]() {
      return !results.empty() &&
             results.back().operation == BackendOperation::Candidates &&
             results.back().generation == static_cast<std::uint64_t>(generation);
    });
    Require(arrived, "Sequential stability response timed out");
    if (!results.back().error.empty()) ++errors;
    Require(!results.back().cancelled, "Sequential request was unexpectedly cancelled");
  }
  worker.Stop();
  for (int cycle = 0; cycle < 25; ++cycle) {
    llm_ime::BackendWorker transient(path, [&](BackendResult&&) {});
    transient.Start("stable");
    transient.Stop();
  }
  stop = true;
  CancelIoEx(pipe, nullptr);
  DisconnectNamedPipe(pipe);
  server.join();
  CloseHandle(pipe);
  if (server_error) std::rethrow_exception(server_error);
  const ResourceSnapshot after = Snapshot();
  const auto metrics = worker.metrics();
  Require(metrics.completed >= kRequests && errors <= 10 && metrics.connects >= 10,
          "Long-run completion/reconnect metrics are incorrect");
  Require(after.handles <= before.handles + 4,
          "Process handle count grew after worker shutdown");
  Require(after.private_bytes <= before.private_bytes + 32 * 1024 * 1024,
          "Process private memory grew excessively after worker shutdown");
}

}  // namespace

int wmain() {
  try {
    TestLongRunAndLeaks();
    std::cout << "LLM IME long-run/reconnect/resource-leak tests passed\n";
    return 0;
  } catch (const std::exception& error) {
    std::cerr << "Stability test failed: " << error.what() << '\n';
    return 1;
  }
}
