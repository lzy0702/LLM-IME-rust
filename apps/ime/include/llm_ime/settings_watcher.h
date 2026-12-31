#pragma once

#include <Windows.h>

#include <atomic>
#include <filesystem>
#include <functional>
#include <thread>

namespace llm_ime {

class SettingsWatcher final {
 public:
  using Callback = std::function<void()>;

  SettingsWatcher(std::filesystem::path settings_path, Callback callback);
  ~SettingsWatcher();

  SettingsWatcher(const SettingsWatcher&) = delete;
  SettingsWatcher& operator=(const SettingsWatcher&) = delete;

  void Start();
  void Stop();

 private:
  void Run();

  std::filesystem::path settings_path_;
  Callback callback_;
  std::thread thread_;
  HANDLE stop_event_ = nullptr;
  std::atomic<HANDLE> directory_{INVALID_HANDLE_VALUE};
};

}  // namespace llm_ime
