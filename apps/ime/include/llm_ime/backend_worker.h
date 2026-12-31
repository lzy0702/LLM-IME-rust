#pragma once

#include <Windows.h>

#include <atomic>
#include <chrono>
#include <condition_variable>
#include <cstdint>
#include <deque>
#include <functional>
#include <mutex>
#include <string>
#include <thread>
#include <vector>

#include "llm_ime/input_state.h"
#include "llm_ime/pipe_client.h"

namespace llm_ime {

enum class BackendOperation {
  Session,
  Settings,
  UpdateSettings,
  StartBackend,
  Warmup,
  Candidates,
  Commit,
  Reset
};

struct BackendResult {
  BackendOperation operation = BackendOperation::Session;
  std::string session_id;
  std::string keys;
  std::uint64_t generation = 0;
  std::vector<Candidate> candidates;
  std::size_t page_size = 0;
  std::size_t font_size = 0;
  bool page_up_down = true;
  bool minus_equal = true;
  bool comma_period = true;
  bool brackets = false;
  bool camel_case_english = false;
  PunctStyle punct_style = PunctStyle::Full;
  bool has_punct_style = false;
  CharsetMode charset = CharsetMode::Off;
  std::size_t total_count = 0;
  std::uint64_t queue_us = 0;
  std::uint64_t round_trip_us = 0;
  bool cancelled = false;
  std::string error;
};

std::wstring BuildBackendLogMessage(const BackendResult& result);

struct BackendMetrics {
  std::uint64_t completed = 0;
  std::uint64_t cancelled = 0;
  std::uint64_t total_queue_us = 0;
  std::uint64_t max_queue_us = 0;
  std::uint64_t total_round_trip_us = 0;
  std::uint64_t connects = 0;
  std::uint64_t cancellations = 0;
};

class BackendWorker final {
 public:
  using Callback = std::function<void(BackendResult&&)>;

  BackendWorker(std::wstring pipe_path, Callback callback,
                bool prefer_binary = true);
  ~BackendWorker();

  BackendWorker(const BackendWorker&) = delete;
  BackendWorker& operator=(const BackendWorker&) = delete;

  void Start(std::string session_id);
  void Stop();
  void RequestCandidates(std::string session_id, std::string keys,
                         std::uint64_t generation);
  void RequestSettings(std::string session_id);
  void UpdateSettings(std::string session_id, std::string patch_json);
  void StartBackend(std::string session_id);
  void Warmup(std::string session_id);
  void Commit(std::string session_id, std::wstring text, bool is_new = true);
  void Reset(std::string session_id);
  BackendMetrics metrics() const;

 private:
  struct Request {
    BackendOperation operation = BackendOperation::Session;
    std::string session_id;
    std::string keys;
    std::wstring text;
    std::string payload;
    bool is_new = true;
    std::uint64_t generation = 0;
    std::chrono::steady_clock::time_point enqueued_at =
        std::chrono::steady_clock::now();
  };

  void Enqueue(Request request);
  std::string EnsureSession(const std::string& session_id);
  void Run();

  PipeClient client_;
  Callback callback_;
  std::mutex mutex_;
  std::condition_variable condition_;
  std::deque<Request> queue_;
  bool stopping_ = false;
  std::thread thread_;
  std::atomic<std::uint64_t> latest_generation_{0};
  std::atomic<std::uint64_t> completed_{0};
  std::atomic<std::uint64_t> cancelled_{0};
  std::atomic<std::uint64_t> total_queue_us_{0};
  std::atomic<std::uint64_t> max_queue_us_{0};
  std::atomic<std::uint64_t> total_round_trip_us_{0};
};

}  // namespace llm_ime
