#include "llm_ime/backend_worker.h"

#include <exception>
#include <iterator>
#include <stdexcept>
#include <utility>

#include "llm_ime/backend_launcher.h"
#include "llm_ime/diagnostics.h"
#include "llm_ime/pipe_client.h"
#include "llm_ime/protocol.h"
#include "llm_ime/settings_client.h"
#include "llm_ime/symbol_table.h"

namespace llm_ime {

BackendWorker::BackendWorker(std::wstring pipe_path, Callback callback,
                             bool prefer_binary)
    : client_(std::move(pipe_path), prefer_binary),
      callback_(std::move(callback)) {}

BackendWorker::~BackendWorker() {
  Stop();
}

void BackendWorker::Start(std::string session_id) {
  if (thread_.joinable()) throw std::logic_error("Backend worker already started");
  client_.SetGenerationTracker(&latest_generation_);
  stopping_ = false;
  thread_ = std::thread(&BackendWorker::Run, this);
  Request session;
  session.operation = BackendOperation::Session;
  session.session_id = session_id;
  Enqueue(std::move(session));
}

void BackendWorker::Stop() {
  client_.CancelOutstanding(true);
  {
    std::lock_guard lock(mutex_);
    stopping_ = true;
    queue_.clear();
  }
  condition_.notify_all();
  if (thread_.joinable()) thread_.join();
}

void BackendWorker::RequestCandidates(std::string session_id, std::string keys,
                                      std::uint64_t generation) {
  latest_generation_.store(generation, std::memory_order_release);
  client_.CancelOutstanding();
  Request request;
  request.operation = BackendOperation::Candidates;
  request.session_id = std::move(session_id);
  request.keys = std::move(keys);
  request.generation = generation;
  {
    std::lock_guard lock(mutex_);
    if (stopping_) return;
    auto position = queue_.end();
    while (position != queue_.begin()) {
      const auto previous = std::prev(position);
      if (previous->operation != BackendOperation::Settings) break;
      position = previous;
    }
    queue_.insert(position, std::move(request));
  }
  condition_.notify_one();
}

void BackendWorker::RequestSettings(std::string session_id) {
  Request request;
  request.operation = BackendOperation::Settings;
  request.session_id = std::move(session_id);
  Enqueue(std::move(request));
}

void BackendWorker::UpdateSettings(std::string session_id,
                                   std::string patch_json) {
  Request request;
  request.operation = BackendOperation::UpdateSettings;
  request.session_id = std::move(session_id);
  request.payload = std::move(patch_json);
  Enqueue(std::move(request));
}

void BackendWorker::StartBackend(std::string session_id) {
  Request request;
  request.operation = BackendOperation::StartBackend;
  request.session_id = std::move(session_id);
  Enqueue(std::move(request));
}

void BackendWorker::Warmup(std::string session_id) {
  Request request;
  request.operation = BackendOperation::Warmup;
  request.session_id = std::move(session_id);
  Enqueue(std::move(request));
}

void BackendWorker::Commit(std::string session_id, std::wstring text, bool is_new) {
  Request request;
  request.operation = BackendOperation::Commit;
  request.session_id = std::move(session_id);
  request.text = std::move(text);
  request.is_new = is_new;
  Enqueue(std::move(request));
}

void BackendWorker::Reset(std::string session_id) {
  Request request;
  request.operation = BackendOperation::Reset;
  request.session_id = std::move(session_id);
  Enqueue(std::move(request));
}

void BackendWorker::Enqueue(Request request) {
  {
    std::lock_guard lock(mutex_);
    if (stopping_) return;
    if (request.operation == BackendOperation::Settings) {
      for (Request& queued : queue_) {
        if (queued.operation == BackendOperation::Settings) {
          queued = std::move(request);
          condition_.notify_one();
          return;
        }
      }
    }
    queue_.push_back(std::move(request));
  }
  condition_.notify_one();
}

std::string BackendWorker::EnsureSession(const std::string& session_id) {
  try {
    std::string response = client_.CreateSession(session_id);
    WriteDiagnostic(L"backend event=session attempt=initial hr=" +
                    FormatDiagnosticHresult(S_OK));
    return response;
  } catch (const RequestCancelled&) {
    throw;
  } catch (...) {
  }

  const HRESULT launch_hr = LaunchBackendProcess();
  WriteDiagnostic(L"backend event=launch hr=" + FormatDiagnosticHresult(launch_hr));
  if (FAILED(launch_hr)) {
    throw std::runtime_error("Backend is offline and its launcher is unavailable: " +
                             std::to_string(static_cast<unsigned long>(launch_hr)));
  }
  const auto deadline = std::chrono::steady_clock::now() + std::chrono::seconds(10);
  for (;;) {
    {
      std::lock_guard lock(mutex_);
      if (stopping_) throw RequestCancelled();
    }
    try {
      std::string response = client_.CreateSession(session_id);
      WriteDiagnostic(L"backend event=session attempt=retry hr=" +
                      FormatDiagnosticHresult(S_OK));
      return response;
    } catch (const RequestCancelled&) {
      throw;
    } catch (...) {
    }
    if (std::chrono::steady_clock::now() >= deadline) break;
    std::this_thread::sleep_for(std::chrono::milliseconds(250));
  }
  const HRESULT timeout_hr = HRESULT_FROM_WIN32(ERROR_TIMEOUT);
  WriteDiagnostic(L"backend event=session attempt=retry hr=" +
                  FormatDiagnosticHresult(timeout_hr));
  throw std::runtime_error("Backend did not become ready after launch");
}

void BackendWorker::Run() {
  for (;;) {
    Request request;
    {
      std::unique_lock lock(mutex_);
      condition_.wait(lock, [&]() { return stopping_ || !queue_.empty(); });
      if (stopping_) return;
      request = std::move(queue_.front());
      queue_.pop_front();
    }

    const auto started = std::chrono::steady_clock::now();
    if (request.operation == BackendOperation::Candidates &&
        request.generation != latest_generation_.load(std::memory_order_acquire)) {
      cancelled_.fetch_add(1);
      continue;
    }

    BackendResult result;
    result.operation = request.operation;
    result.session_id = request.session_id;
    result.keys = request.keys;
    result.generation = request.generation;
    result.queue_us = static_cast<std::uint64_t>(
        std::chrono::duration_cast<std::chrono::microseconds>(started - request.enqueued_at)
            .count());
    try {
      std::string response;
      switch (request.operation) {
        case BackendOperation::Session:
        case BackendOperation::StartBackend:
          response = EnsureSession(request.session_id);
          ValidateBackendResponse(response);
          break;
        case BackendOperation::Settings: {
          const FrontendSettings settings =
              ParseFrontendSettings(FetchFrontendSettingsJson());
          result.page_size = settings.page_size;
          result.font_size = settings.font_size;
          result.page_up_down = settings.page_up_down;
          result.minus_equal = settings.minus_equal;
          result.comma_period = settings.comma_period;
          result.brackets = settings.brackets;
          result.camel_case_english = settings.camel_case_english;
          result.punct_style = settings.punct_style;
          result.has_punct_style = true;
          result.charset = settings.charset;
          break;
        }
        case BackendOperation::UpdateSettings: {
          const FrontendSettings settings = ParseFrontendSettings(
              UpdateFrontendSettingsJson(request.payload));
          result.page_size = settings.page_size;
          result.font_size = settings.font_size;
          result.page_up_down = settings.page_up_down;
          result.minus_equal = settings.minus_equal;
          result.comma_period = settings.comma_period;
          result.brackets = settings.brackets;
          result.camel_case_english = settings.camel_case_english;
          result.punct_style = settings.punct_style;
          result.has_punct_style = true;
          result.charset = settings.charset;
          break;
        }
        case BackendOperation::Warmup:
          response = client_.Warmup(request.session_id);
          ValidateBackendResponse(response);
          break;
        case BackendOperation::Candidates: {
          response = client_.RequestCandidates(request.session_id, request.keys, 1500,
                                      request.generation);
          CandidatesResponse parsed = ParseCandidatesResponseEx(response);
          const std::size_t backend_count = parsed.candidates.size();
          result.candidates =
              MergeInlineSymbolCandidates(request.keys, std::move(parsed.candidates));
          result.punct_style = parsed.punct_style;
          result.has_punct_style = parsed.has_punct_style;
          result.total_count = parsed.total_count +
                               (result.candidates.size() - backend_count);
          break;
        }
        case BackendOperation::Commit:
          response = client_.Commit(request.session_id, Utf8FromWide(request.text),
                                    request.is_new, true);
          ValidateBackendResponse(response);
          break;
        case BackendOperation::Reset:
          response = client_.Reset(request.session_id);
          ValidateBackendResponse(response);
          break;
      }
    } catch (const RequestCancelled&) {
      result.cancelled = true;
    } catch (const std::exception& error) {
      result.error = error.what();
    } catch (...) {
      result.error = "Unknown backend error";
    }
    result.round_trip_us = static_cast<std::uint64_t>(
        std::chrono::duration_cast<std::chrono::microseconds>(
            std::chrono::steady_clock::now() - started)
            .count());
    total_queue_us_.fetch_add(result.queue_us);
    total_round_trip_us_.fetch_add(result.round_trip_us);
    std::uint64_t current_max = max_queue_us_.load();
    while (current_max < result.queue_us &&
           !max_queue_us_.compare_exchange_weak(current_max, result.queue_us)) {
    }
    if (result.cancelled) {
      cancelled_.fetch_add(1);
    } else {
      completed_.fetch_add(1);
    }
    callback_(std::move(result));
  }
}

std::wstring BuildBackendLogMessage(const BackendResult& result) {
  return L"LLM IME backend op=" + std::to_wstring(static_cast<int>(result.operation)) +
         L" generation=" + std::to_wstring(result.generation) +
         L" candidates=" + std::to_wstring(result.candidates.size()) +
         L" queueUs=" + std::to_wstring(result.queue_us) +
         L" roundTripUs=" + std::to_wstring(result.round_trip_us) +
         (result.error.empty() ? L"\n" : L" offline\n");
}

BackendMetrics BackendWorker::metrics() const {
  return {completed_.load(), cancelled_.load(), total_queue_us_.load(),
          max_queue_us_.load(), total_round_trip_us_.load(),
          client_.connect_count(), client_.cancel_count()};
}

}  // namespace llm_ime
