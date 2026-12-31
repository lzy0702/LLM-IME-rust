#pragma once

#include <cstddef>
#include <cstdint>
#include <cwctype>
#include <string>
#include <string_view>
#include <utility>

namespace llm_ime {

inline constexpr std::wstring_view kBackendImageName = L"llm_ime_backend.exe";

enum class LaunchAction {
  Skip,
  KillThenLaunch,
  CleanThenLaunch,
  Launch,
};

inline const wchar_t* LaunchActionName(LaunchAction action) {
  switch (action) {
    case LaunchAction::Skip:
      return L"skip";
    case LaunchAction::KillThenLaunch:
      return L"kill-then-launch";
    case LaunchAction::CleanThenLaunch:
      return L"clean-then-launch";
    case LaunchAction::Launch:
      return L"launch";
  }
  return L"launch";
}

struct BackendLaunchFacts {
  bool discovery_present = false;
  bool pid_alive = false;
  bool image_matches = false;
  bool healthy = false;
};

// Decides whether a relaunch may reuse the backend in runtime/server.json, must
// stop it first, must drop a stale discovery file, or may launch unconditionally.
inline LaunchAction DecideLaunchAction(const BackendLaunchFacts& facts) {
  if (!facts.discovery_present) return LaunchAction::Launch;
  if (!facts.pid_alive) return LaunchAction::CleanThenLaunch;
  if (!facts.image_matches) return LaunchAction::Launch;
  return facts.healthy ? LaunchAction::Skip : LaunchAction::KillThenLaunch;
}

struct BackendDiscovery {
  std::string url;
  std::string instance_id;
  std::uint32_t pid = 0;
  bool has_url = false;
  bool has_instance_id = false;
  bool has_pid = false;
};

inline std::size_t SkipJsonSpace(std::string_view json, std::size_t pos) {
  while (pos < json.size()) {
    const char ch = json[pos];
    if (ch != ' ' && ch != '\t' && ch != '\r' && ch != '\n') return pos;
    ++pos;
  }
  return pos;
}

inline bool JsonStringField(std::string_view json, std::string_view key,
                            std::string* value) {
  if (value == nullptr) return false;
  const std::string pattern = "\"" + std::string(key) + "\"";
  const std::size_t key_pos = json.find(pattern);
  if (key_pos == std::string_view::npos) return false;
  std::size_t pos = json.find(':', key_pos + pattern.size());
  if (pos == std::string_view::npos) return false;
  pos = SkipJsonSpace(json, pos + 1);
  if (pos >= json.size() || json[pos] != '"') return false;
  ++pos;
  std::string result;
  bool escaped = false;
  for (; pos < json.size(); ++pos) {
    const char ch = json[pos];
    if (escaped) {
      switch (ch) {
        case 'n':
          result.push_back('\n');
          break;
        case 'r':
          result.push_back('\r');
          break;
        case 't':
          result.push_back('\t');
          break;
        case 'b':
          result.push_back('\b');
          break;
        case 'f':
          result.push_back('\f');
          break;
        case 'u':
          result.append("\\u");
          break;
        default:
          result.push_back(ch);
          break;
      }
      escaped = false;
    } else if (ch == '\\') {
      escaped = true;
    } else if (ch == '"') {
      *value = std::move(result);
      return true;
    } else {
      result.push_back(ch);
    }
  }
  return false;
}

inline bool JsonUnsignedField(std::string_view json, std::string_view key,
                              std::uint32_t* value) {
  if (value == nullptr) return false;
  const std::string pattern = "\"" + std::string(key) + "\"";
  const std::size_t key_pos = json.find(pattern);
  if (key_pos == std::string_view::npos) return false;
  std::size_t pos = json.find(':', key_pos + pattern.size());
  if (pos == std::string_view::npos) return false;
  pos = SkipJsonSpace(json, pos + 1);
  std::uint64_t result = 0;
  bool digits = false;
  for (; pos < json.size(); ++pos) {
    const char ch = json[pos];
    if (ch < '0' || ch > '9') break;
    result = result * 10 + static_cast<std::uint64_t>(ch - '0');
    digits = true;
    if (result > 0xffffffffull) return false;
  }
  if (!digits) return false;
  if (pos < json.size() && (json[pos] == '.' || json[pos] == 'e' ||
                            json[pos] == 'E')) {
    return false;
  }
  *value = static_cast<std::uint32_t>(result);
  return true;
}

inline BackendDiscovery ParseBackendDiscovery(std::string_view json) {
  BackendDiscovery discovery;
  discovery.has_url = JsonStringField(json, "url", &discovery.url);
  discovery.has_instance_id =
      JsonStringField(json, "instanceId", &discovery.instance_id);
  discovery.has_pid = JsonUnsignedField(json, "pid", &discovery.pid);
  return discovery;
}

inline bool StatusMatchesDiscovery(std::string_view status_json,
                                   std::uint32_t pid,
                                   std::string_view instance_id) {
  std::uint32_t status_pid = 0;
  if (!JsonUnsignedField(status_json, "pid", &status_pid)) return false;
  if (status_pid != pid) return false;
  if (instance_id.empty()) return true;
  std::string status_instance;
  if (!JsonStringField(status_json, "instanceId", &status_instance)) {
    return false;
  }
  return std::string_view(status_instance) == instance_id;
}

// Elevated backends refuse TerminateProcess from a normal process; the fallback
// runs this inside an elevated PowerShell (UAC) and waits for the pid to vanish.
inline std::wstring BuildElevatedStopArguments(std::uint32_t pid) {
  return L"-NoProfile -Command \"Stop-Process -Id " + std::to_wstring(pid) +
         L" -Force\"";
}

inline bool IsBackendImageName(std::wstring_view image_path) {
  const std::size_t slash = image_path.find_last_of(L"\\/");
  const std::wstring_view name =
      slash == std::wstring_view::npos ? image_path : image_path.substr(slash + 1);
  if (name.size() != kBackendImageName.size()) return false;
  for (std::size_t i = 0; i < name.size(); ++i) {
    if (std::towlower(name[i]) != std::towlower(kBackendImageName[i])) {
      return false;
    }
  }
  return true;
}

}  // namespace llm_ime
