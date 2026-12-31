#pragma once

#include <Windows.h>

#include <atomic>
#include <cstdint>
#include <mutex>
#include <stdexcept>
#include <string>
#include <string_view>

#include "llm_ime/runtime_paths.h"

namespace llm_ime {

inline constexpr wchar_t kDefaultPipePath[] = L"\\\\.\\pipe\\llm_ime";

class RequestCancelled final : public std::runtime_error {
 public:
  RequestCancelled() : std::runtime_error("Pipe request cancelled") {}
};

class PipeClient final {
 public:
  explicit PipeClient(std::wstring pipe_path = GetDefaultPipeName(),
                      bool prefer_binary = true);
  ~PipeClient();

  PipeClient(const PipeClient&) = delete;
  PipeClient& operator=(const PipeClient&) = delete;

  std::string CreateSession(std::string_view session_id,
                            DWORD timeout_ms = 2000) const;
  std::string Probe(DWORD timeout_ms = 800) const;
  std::string Warmup(std::string_view session_id,
                     DWORD timeout_ms = 3000) const;
  std::string RequestCandidates(std::string_view session_id,
                                std::string_view keys,
                                DWORD timeout_ms = 1500,
                                std::uint64_t generation = 0) const;
  std::string Commit(std::string_view session_id, std::string_view utf8_text,
                     bool is_new, bool update, DWORD timeout_ms = 1500) const;
  std::string Reset(std::string_view session_id,
                    DWORD timeout_ms = 1500) const;

  void SetGenerationTracker(const std::atomic<std::uint64_t>* generation);
  void CancelOutstanding(bool include_non_candidates = false) const;
  std::uint64_t connect_count() const { return connect_count_.load(); }
  std::uint64_t cancel_count() const { return cancel_count_.load(); }

 private:
  std::string Request(std::string_view type, std::string_view session_id,
                      const std::string* keys, const std::string* text,
                      bool is_new, bool update, DWORD timeout_ms,
                      std::uint64_t generation) const;
  std::string RequestJson(std::string_view type, std::string_view session_id,
                          const std::string* keys, const std::string* text,
                          bool is_new, bool update, ULONGLONG deadline) const;
  std::string RequestBinary(std::string_view type, std::string_view session_id,
                            const std::string* keys, const std::string* text,
                            bool is_new, bool update, ULONGLONG deadline) const;

  void CheckCurrent(std::string_view type, std::uint64_t generation) const;
  void EnsureConnected(ULONGLONG deadline) const;
  void ClosePipe() const;
  void WriteAll(std::string_view data, ULONGLONG deadline) const;
  std::string ReadLine(ULONGLONG deadline) const;
  std::string ReadBinaryFrame(ULONGLONG deadline) const;
  void ReadExact(char* target, std::size_t size, ULONGLONG deadline) const;
  DWORD WaitForIo(OVERLAPPED* overlapped, DWORD timeout_ms,
                  DWORD* transferred) const;

  std::wstring pipe_path_;
  mutable bool binary_mode_;
  const std::atomic<std::uint64_t>* generation_tracker_ = nullptr;
  mutable std::mutex handle_mutex_;
  mutable HANDLE pipe_ = INVALID_HANDLE_VALUE;
  mutable HANDLE io_event_ = nullptr;
  mutable HANDLE cancel_event_ = nullptr;
  mutable std::atomic<int> active_request_type_{0};
  mutable std::atomic<std::uint64_t> active_generation_{0};
  mutable std::atomic<std::uint64_t> connect_count_{0};
  mutable std::atomic<std::uint64_t> cancel_count_{0};
};

}  // namespace llm_ime
