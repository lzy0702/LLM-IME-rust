#include "llm_ime/diagnostics.h"

#include <array>
#include <cstdio>
#include <cwchar>
#include <filesystem>
#include <fstream>
#include <mutex>
#include <string>
#include <system_error>

#include "llm_ime/protocol.h"
#include "llm_ime/runtime_paths.h"

namespace llm_ime {
namespace {

constexpr std::size_t kMaxDiagnosticLogBytes = 256 * 1024;
constexpr wchar_t kVerboseEnvironment[] = L"LLM_IME_DIAG_VERBOSE";
std::mutex g_diagnostic_mutex;

std::string DiagnosticTimestamp() {
  SYSTEMTIME time = {};
  GetSystemTime(&time);
  std::array<char, 32> buffer = {};
  const int length = std::snprintf(
      buffer.data(), buffer.size(), "%04u-%02u-%02uT%02u:%02u:%02u.%03uZ",
      static_cast<unsigned>(time.wYear), static_cast<unsigned>(time.wMonth),
      static_cast<unsigned>(time.wDay), static_cast<unsigned>(time.wHour),
      static_cast<unsigned>(time.wMinute), static_cast<unsigned>(time.wSecond),
      static_cast<unsigned>(time.wMilliseconds));
  return length > 0 ? std::string(buffer.data(), static_cast<std::size_t>(length))
                    : std::string();
}

wchar_t AsciiLower(wchar_t ch) {
  return ch >= L'A' && ch <= L'Z' ? static_cast<wchar_t>(ch + (L'a' - L'A')) : ch;
}

bool ContainsIgnoreCase(std::wstring_view text, std::wstring_view needle) {
  if (needle.empty() || text.size() < needle.size()) return false;
  for (std::size_t start = 0; start + needle.size() <= text.size(); ++start) {
    std::size_t index = 0;
    while (index < needle.size() &&
           AsciiLower(text[start + index]) == AsciiLower(needle[index])) {
      ++index;
    }
    if (index == needle.size()) return true;
  }
  return false;
}

bool StartsWithIgnoreCase(std::wstring_view text, std::wstring_view prefix) {
  if (text.size() < prefix.size()) return false;
  for (std::size_t index = 0; index < prefix.size(); ++index) {
    if (AsciiLower(text[index]) != AsciiLower(prefix[index])) return false;
  }
  return true;
}

bool EndsWithIgnoreCase(std::wstring_view text, std::wstring_view suffix) {
  return text.size() >= suffix.size() &&
         ContainsIgnoreCase(text.substr(text.size() - suffix.size()), suffix);
}

// Matches the value of every "hr=0x..." field, including prefixed spellings
// such as "caretHr=0x80004005". HRESULT severity is bit 31, so a leading hex
// digit of 8-F marks a failure while hr=0x0 stays routine.
bool HasFailedHresult(std::wstring_view message) {
  constexpr std::wstring_view kMarker = L"hr=0x";
  for (std::size_t start = 0; start + kMarker.size() < message.size(); ++start) {
    std::size_t index = 0;
    while (index < kMarker.size() &&
           AsciiLower(message[start + index]) == kMarker[index]) {
      ++index;
    }
    if (index != kMarker.size()) continue;
    const wchar_t digit = AsciiLower(message[start + kMarker.size()]);
    if ((digit >= L'8' && digit <= L'9') || (digit >= L'a' && digit <= L'f')) {
      return true;
    }
  }
  return false;
}

// Full diagnostics are opt-in: LLM_IME_DIAG_VERBOSE=1 restores every entry.
bool VerboseDiagnostics() {
  std::array<wchar_t, 8> value = {};
  const DWORD length = GetEnvironmentVariableW(kVerboseEnvironment, value.data(),
                                              static_cast<DWORD>(value.size()));
  return length == 1 && value[0] == L'1';
}

// Without the verbose switch only failures and lifecycle/startup events are
// written. Everything on the per-keystroke candidate path is routine and thus
// skipped before any lock or file I/O is touched. Rules match structured
// categories and exact markers - never bare words such as "offline", which
// also occurs in routine lines ("offline=0").
bool AlwaysLogged(std::wstring_view message) {
  // Whole categories that only carry lifecycle/startup events, not keystroke
  // traffic: backend launch/stop decisions, IME registration, the settings
  // entry points and pipe connection results.
  constexpr std::wstring_view kKeepPrefixes[] = {
      L"backend event=", L"registration ", L"config ", L"pipe "};
  for (const std::wstring_view prefix : kKeepPrefixes) {
    if (StartsWithIgnoreCase(message, prefix)) return true;
  }

  // Exact state markers: a real offline state, a commit wait that ran out and
  // the abnormal context/composition transitions.
  constexpr std::wstring_view kKeepMarkers[] = {
      L"offline=1",
      L"wait=timeout",
      L"context document focus changed",
      L"context change preserved",
      L"composition terminated unexpectedly",
      L"result=unavailable",
      L"result=no-current-context"};
  for (const std::wstring_view marker : kKeepMarkers) {
    if (ContainsIgnoreCase(message, marker)) return true;
  }

  // Any failed HRESULT anywhere in the line (candidate window, compartment or
  // composition failures) is kept; successful hr=0x0 lines stay routine.
  if (HasFailedHresult(message)) return true;

  // Backend result lines end with the offline marker only when the request
  // failed; the success variant ends with the round-trip numbers.
  std::wstring_view trimmed = message;
  while (!trimmed.empty() && (trimmed.back() == L'\r' || trimmed.back() == L'\n' ||
                             trimmed.back() == L' ')) {
    trimmed.remove_suffix(1);
  }
  return EndsWithIgnoreCase(trimmed, L"offline");
}

}  // namespace

void WriteDiagnostic(std::wstring_view message) noexcept {
  try {
    if (!VerboseDiagnostics() && !AlwaysLogged(message)) return;
    std::wstring sanitized(message);
    while (!sanitized.empty() &&
           (sanitized.back() == L'\r' || sanitized.back() == L'\n')) {
      sanitized.pop_back();
    }
    for (wchar_t& ch : sanitized) {
      if (ch == L'\r' || ch == L'\n') ch = L' ';
    }
    const std::string line = DiagnosticTimestamp() + " " + Utf8FromWide(sanitized) + "\n";

    std::lock_guard lock(g_diagnostic_mutex);
    const auto directory = GetDiagnosticsDirectory();
    std::filesystem::create_directories(directory);
    const auto current = directory / kDiagnosticLogFileName;
    const auto previous = directory / kDiagnosticPreviousLogFileName;
    std::error_code error;
    const std::uintmax_t size = std::filesystem::file_size(current, error);
    if (!error && size > 0 && size + line.size() > kMaxDiagnosticLogBytes) {
      std::filesystem::remove(previous, error);
      if (error) return;
      std::filesystem::rename(current, previous, error);
      if (error) return;
    }
    std::ofstream output(current, std::ios::binary | std::ios::app);
    if (!output) return;
    output.write(line.data(), static_cast<std::streamsize>(line.size()));
  } catch (...) {
  }
}

std::wstring FormatDiagnosticHresult(HRESULT hr) {
  std::array<wchar_t, 16> buffer = {};
  const int length = std::swprintf(buffer.data(), buffer.size(), L"0x%08lX",
                                   static_cast<unsigned long>(hr));
  return length > 0 ? std::wstring(buffer.data(), static_cast<std::size_t>(length))
                    : std::wstring();
}

}  // namespace llm_ime
