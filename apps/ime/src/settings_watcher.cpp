#include "llm_ime/settings_watcher.h"

#include <array>
#include <cstddef>
#include <stdexcept>
#include <utility>

namespace llm_ime {
namespace {

// Drain a pending overlapped operation before its stack OVERLAPPED/buffer
// leaves scope, so the kernel can never complete into an unwound frame.
// CancelIoEx returns FALSE with ERROR_NOT_FOUND when the I/O already
// completed; GetOverlappedResult(..., TRUE) then returns the stored
// completion immediately, so an already-finished request does not block.
void DrainOverlappedIo(HANDLE directory, OVERLAPPED* overlapped) {
  CancelIoEx(directory, overlapped);
  DWORD ignored = 0;
  GetOverlappedResult(directory, overlapped, &ignored, TRUE);
}

// Walk the FILE_NOTIFY_INFORMATION chain and report whether any record names
// the watched settings file (case-insensitive). Sibling writes such as
// user-words.json must not wake every host's settings sync.
bool MentionsWatchedFile(const BYTE* buffer, DWORD transferred,
                         const std::filesystem::path& settings_path) {
  const std::wstring watched = settings_path.filename().wstring();
  if (watched.empty()) return false;
  constexpr DWORD kHeader = offsetof(FILE_NOTIFY_INFORMATION, FileName);
  DWORD offset = 0;
  while (offset + kHeader <= transferred) {
    const auto* info =
        reinterpret_cast<const FILE_NOTIFY_INFORMATION*>(buffer + offset);
    const DWORD available = transferred - offset - kHeader;
    const DWORD name_bytes = info->FileNameLength;
    if (name_bytes == 0 || name_bytes % sizeof(wchar_t) != 0 ||
        name_bytes > available) {
      // Truncated or malformed record: stop at the end of this batch.
      return false;
    }
    const int name_length = static_cast<int>(name_bytes / sizeof(wchar_t));
    if (CompareStringOrdinal(info->FileName, name_length, watched.c_str(),
                             static_cast<int>(watched.size()), TRUE) ==
        CSTR_EQUAL) {
      return true;
    }
    if (info->NextEntryOffset == 0) return false;
    if (info->NextEntryOffset > transferred - offset) return false;
    offset += info->NextEntryOffset;
  }
  return false;
}

}  // namespace

SettingsWatcher::SettingsWatcher(std::filesystem::path settings_path,
                                 Callback callback)
    : settings_path_(std::move(settings_path)), callback_(std::move(callback)) {
  stop_event_ = CreateEventW(nullptr, TRUE, FALSE, nullptr);
  if (stop_event_ == nullptr) {
    throw std::runtime_error("Could not create settings watcher stop event");
  }
}

SettingsWatcher::~SettingsWatcher() {
  Stop();
  if (stop_event_ != nullptr) CloseHandle(stop_event_);
}

void SettingsWatcher::Start() {
  if (thread_.joinable()) return;
  thread_ = std::thread(&SettingsWatcher::Run, this);
}

void SettingsWatcher::Stop() {
  if (!thread_.joinable()) return;
  SetEvent(stop_event_);
  HANDLE directory = directory_.load();
  if (directory != INVALID_HANDLE_VALUE) CancelIoEx(directory, nullptr);
  thread_.join();
}

void SettingsWatcher::Run() {
  HANDLE io_event = CreateEventW(nullptr, TRUE, FALSE, nullptr);
  if (io_event == nullptr) return;
  HANDLE directory = INVALID_HANDLE_VALUE;
  for (;;) {
    if (WaitForSingleObject(stop_event_, 0) == WAIT_OBJECT_0) break;
    if (directory == INVALID_HANDLE_VALUE) {
      try {
        std::filesystem::create_directories(settings_path_.parent_path());
      } catch (...) {
      }
      directory = CreateFileW(
          settings_path_.parent_path().c_str(), FILE_LIST_DIRECTORY,
          FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, nullptr,
          OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED,
          nullptr);
      directory_.store(directory);
      if (directory == INVALID_HANDLE_VALUE) {
        WaitForSingleObject(stop_event_, 2000);
        continue;
      }
    }

    std::array<BYTE, 4096> buffer = {};
    OVERLAPPED overlapped = {};
    overlapped.hEvent = io_event;
    ResetEvent(io_event);
    DWORD bytes = 0;
    const BOOL started = ReadDirectoryChangesW(
        directory, buffer.data(), static_cast<DWORD>(buffer.size()), FALSE,
        FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_LAST_WRITE |
            FILE_NOTIFY_CHANGE_SIZE | FILE_NOTIFY_CHANGE_CREATION,
        &bytes, &overlapped, nullptr);
    if (!started) {
      if (WaitForSingleObject(stop_event_, 0) == WAIT_OBJECT_0) break;
      CloseHandle(directory);
      directory = INVALID_HANDLE_VALUE;
      directory_.store(directory);
      continue;
    }

    HANDLE events[] = {stop_event_, io_event};
    const DWORD wait = WaitForMultipleObjects(2, events, FALSE, 2000);
    if (wait == WAIT_OBJECT_0) {
      DrainOverlappedIo(directory, &overlapped);
      break;
    }
    if (wait == WAIT_OBJECT_0 + 1) {
      DWORD transferred = 0;
      if (GetOverlappedResult(directory, &overlapped, &transferred, FALSE)) {
        if (transferred > 0 &&
            MentionsWatchedFile(buffer.data(), transferred, settings_path_) &&
            callback_) {
          try {
            callback_();
          } catch (...) {
          }
        }
      } else {
        DrainOverlappedIo(directory, &overlapped);
        CloseHandle(directory);
        directory = INVALID_HANDLE_VALUE;
        directory_.store(directory);
      }
    } else if (wait == WAIT_FAILED) {
      DrainOverlappedIo(directory, &overlapped);
      break;
    } else if (wait == WAIT_TIMEOUT) {
      DrainOverlappedIo(directory, &overlapped);
    } else {
      DrainOverlappedIo(directory, &overlapped);
      break;
    }
  }
  if (directory != INVALID_HANDLE_VALUE) CloseHandle(directory);
  directory_.store(INVALID_HANDLE_VALUE);
  CloseHandle(io_event);
}

}  // namespace llm_ime
