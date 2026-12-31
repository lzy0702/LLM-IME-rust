#include "llm_ime/backend_launcher.h"

#include <shellapi.h>

#include <algorithm>
#include <atomic>
#include <cstdint>
#include <filesystem>
#include <fstream>
#include <iterator>
#include <sstream>
#include <stdexcept>
#include <string_view>
#include <utility>

#include "llm_ime/diagnostics.h"
#include "llm_ime/launch_decision.h"
#include "llm_ime/pipe_client.h"
#include "llm_ime/protocol.h"
#include "llm_ime/runtime_paths.h"
#include "llm_ime/settings_client.h"

namespace llm_ime {
namespace {

constexpr ULONGLONG kLaunchThrottleMs = 15000;
constexpr DWORD kTerminateWaitMs = 5000;
constexpr ULONGLONG kElevatedStopTimeoutMs = 15000;
constexpr DWORD kElevatedStopPollMs = 100;
constexpr std::size_t kMaxDiscoveryBytes = 16 * 1024;

std::wstring ReadEnvironment(const wchar_t* name) {
  const DWORD required = GetEnvironmentVariableW(name, nullptr, 0);
  if (required == 0) return {};
  std::wstring value(required, L'\0');
  const DWORD written = GetEnvironmentVariableW(name, value.data(), required);
  if (written == 0 || written >= required) return {};
  value.resize(written);
  return value;
}

std::wstring SystemRoot() {
  std::wstring root = ReadEnvironment(L"SystemRoot");
  return root.empty() ? L"C:\\Windows" : root;
}

enum class ProcessState {
  Dead,
  Alive,
  AccessDenied,
};

struct DiscoveryFile {
  bool present = false;
  std::uint32_t pid = 0;
  bool has_url = false;
  bool has_instance_id = false;
  std::string url;
  std::string instance_id;
};

struct StopOutcome {
  bool stopped = false;
  DWORD error = ERROR_SUCCESS;
};

bool ReadTextFile(const std::filesystem::path& path, std::string* contents) {
  try {
    std::ifstream input(path, std::ios::binary);
    if (!input) return false;
    std::string data((std::istreambuf_iterator<char>(input)),
                     std::istreambuf_iterator<char>());
    if (data.size() > kMaxDiscoveryBytes) return false;
    *contents = std::move(data);
    return true;
  } catch (...) {
    return false;
  }
}

DiscoveryFile ReadDiscoveryFile() {
  DiscoveryFile file;
  std::string contents;
  if (!ReadTextFile(GetServerDiscoveryPath(), &contents)) return file;
  const BackendDiscovery parsed = ParseBackendDiscovery(contents);
  if (!parsed.has_pid || parsed.pid == 0) return file;
  file.present = true;
  file.pid = parsed.pid;
  file.has_url = parsed.has_url;
  file.has_instance_id = parsed.has_instance_id;
  file.url = parsed.url;
  file.instance_id = parsed.instance_id;
  return file;
}

ProcessState QueryProcessState(std::uint32_t pid, std::wstring* image_path) {
  if (pid == 0 || pid == 4 || pid == GetCurrentProcessId()) {
    return ProcessState::Dead;
  }
  HANDLE process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE,
                               FALSE, pid);
  if (process == nullptr) {
    return GetLastError() == ERROR_ACCESS_DENIED ? ProcessState::AccessDenied
                                                 : ProcessState::Dead;
  }
  if (WaitForSingleObject(process, 0) == WAIT_OBJECT_0) {
    CloseHandle(process);
    return ProcessState::Dead;
  }
  std::wstring path;
  std::wstring buffer(1024, L'\0');
  for (;;) {
    DWORD size = static_cast<DWORD>(buffer.size());
    if (QueryFullProcessImageNameW(process, 0, buffer.data(), &size)) {
      path.assign(buffer.data(), size);
      break;
    }
    if (GetLastError() != ERROR_INSUFFICIENT_BUFFER || buffer.size() >= 32768) break;
    buffer.resize(buffer.size() * 2);
  }
  CloseHandle(process);
  if (image_path != nullptr) *image_path = std::move(path);
  return ProcessState::Alive;
}

bool InCurrentSession(std::uint32_t pid) {
  DWORD session_id = 0;
  if (!ProcessIdToSessionId(pid, &session_id)) return true;
  return session_id == GetRuntimeSessionId();
}

bool ProbeHttpHealth(const DiscoveryFile& discovery) {
  if (!discovery.has_url || discovery.url.empty()) return false;
  const std::wstring url = WideFromUtf8(discovery.url);
  if (url.empty()) return false;
  try {
    const std::string status = FetchBackendStatusJson(url);
    return StatusMatchesDiscovery(status, discovery.pid, discovery.instance_id);
  } catch (...) {
    return false;
  }
}

bool ProbePipeHealth(const std::wstring& pipe_path) {
  try {
    PipeClient client(pipe_path, false);
    client.Probe();
    return true;
  } catch (...) {
    return false;
  }
}

std::wstring FindPowerShell() {
  const std::wstring program_files = ReadEnvironment(L"ProgramFiles");
  if (!program_files.empty()) {
    const std::wstring pwsh = program_files + L"\\PowerShell\\7\\pwsh.exe";
    std::error_code error;
    if (std::filesystem::is_regular_file(pwsh, error)) return pwsh;
  }
  return SystemRoot() + L"\\System32\\WindowsPowerShell\\v1.0\\powershell.exe";
}

bool StopWithElevation(std::uint32_t pid) {
  const std::wstring shell = FindPowerShell();
  const std::wstring arguments = BuildElevatedStopArguments(pid);
  const HINSTANCE result = ShellExecuteW(nullptr, L"runas", shell.c_str(),
                                         arguments.c_str(), nullptr, SW_HIDE);
  const INT_PTR code = reinterpret_cast<INT_PTR>(result);
  if (code <= 32) {
    WriteDiagnostic(L"backend event=stop method=elevated result=unavailable code=" +
                    std::to_wstring(code));
    return false;
  }
  const ULONGLONG deadline = GetTickCount64() + kElevatedStopTimeoutMs;
  for (;;) {
    if (QueryProcessState(pid, nullptr) == ProcessState::Dead) return true;
    if (GetTickCount64() >= deadline) {
      WriteDiagnostic(L"backend event=stop method=elevated result=timeout pid=" +
                      std::to_wstring(pid));
      return false;
    }
    Sleep(kElevatedStopPollMs);
  }
}

StopOutcome StopBackendProcess(std::uint32_t pid) {
  StopOutcome outcome;
  bool denied = false;
  HANDLE process = OpenProcess(PROCESS_TERMINATE | SYNCHRONIZE, FALSE, pid);
  if (process == nullptr) {
    outcome.error = GetLastError();
    denied = outcome.error == ERROR_ACCESS_DENIED;
  } else {
    if (TerminateProcess(process, 1)) {
      outcome.stopped = WaitForSingleObject(process, kTerminateWaitMs) == WAIT_OBJECT_0;
      outcome.error = outcome.stopped ? ERROR_SUCCESS : ERROR_TIMEOUT;
    } else {
      outcome.error = GetLastError();
      denied = outcome.error == ERROR_ACCESS_DENIED;
    }
    CloseHandle(process);
  }
  if (outcome.stopped) return outcome;
  if (QueryProcessState(pid, nullptr) == ProcessState::Dead) {
    outcome.stopped = true;
    outcome.error = ERROR_SUCCESS;
    return outcome;
  }
  WriteDiagnostic(L"backend event=stop method=terminate result=failed pid=" +
                  std::to_wstring(pid) + L" error=" +
                  std::to_wstring(outcome.error));
  if (!denied) return outcome;
  WriteDiagnostic(L"backend event=stop method=elevated result=requested pid=" +
                  std::to_wstring(pid));
  if (StopWithElevation(pid)) {
    outcome.stopped = true;
    outcome.error = ERROR_SUCCESS;
  } else if (outcome.error == ERROR_SUCCESS) {
    outcome.error = ERROR_ACCESS_DENIED;
  }
  return outcome;
}

void RemoveStaleDiscoveryFile(const DiscoveryFile& discovered) {
  try {
    std::string contents;
    if (!ReadTextFile(GetServerDiscoveryPath(), &contents)) return;
    const BackendDiscovery current = ParseBackendDiscovery(contents);
    if (!current.has_pid || current.pid != discovered.pid) return;
    if (discovered.has_instance_id &&
        (!current.has_instance_id ||
         current.instance_id != discovered.instance_id)) {
      return;
    }
    std::error_code error;
    std::filesystem::remove(GetServerDiscoveryPath(), error);
    WriteDiagnostic(std::wstring(L"backend event=discovery action=removed pid=") +
                    std::to_wstring(discovered.pid) +
                    (error ? L" result=failed" : L" result=ok"));
  } catch (...) {
  }
}

std::wstring LowerAscii(std::wstring value) {
  for (wchar_t& c : value) {
    if (c >= L'A' && c <= L'Z') c += L'a' - L'A';
  }
  return value;
}

bool AllDigits(std::wstring_view value) {
  return !value.empty() &&
         std::all_of(value.begin(), value.end(),
                     [](wchar_t c) { return c >= L'0' && c <= L'9'; });
}

// Installers bake the install-time session id into the launch config, and a
// later logon may run under a different session id; baked per-session values
// are retargeted to the caller's session so the frontend and the backend keep
// agreeing on the pipe name and data directory. Custom values pass through.
std::wstring RetargetSessionPipe(std::wstring pipe) {
  constexpr std::wstring_view kPrefix = L"\\\\.\\pipe\\llm_ime_s";
  const DWORD session = GetRuntimeSessionId();
  if (session == 0 || pipe.size() <= kPrefix.size()) return pipe;
  if (LowerAscii(pipe.substr(0, kPrefix.size())) != kPrefix) return pipe;
  if (!AllDigits(std::wstring_view(pipe).substr(kPrefix.size()))) return pipe;
  return std::wstring(kPrefix) + std::to_wstring(session);
}

std::wstring RetargetSessionDataDirectory(std::wstring directory) {
  constexpr std::wstring_view kMarker = L"\\llm-ime\\sessions\\";
  const DWORD session = GetRuntimeSessionId();
  if (session == 0) return directory;
  const std::wstring lowered = LowerAscii(directory);
  const std::size_t pos = lowered.rfind(kMarker);
  if (pos == std::wstring::npos) return directory;
  const std::size_t leaf = pos + kMarker.size();
  if (!AllDigits(std::wstring_view(lowered).substr(leaf))) return directory;
  return directory.substr(0, leaf) + std::to_wstring(session);
}

}  // namespace

BackendLaunchConfig GetBackendLaunchConfig() {
  BackendLaunchConfig config;
  config.data_directory = GetDataDirectory().wstring();
  config.pipe_path = GetDefaultPipeName();
  try {
    std::ifstream input(GetBackendLaunchConfigPath(), std::ios::binary);
    if (input) {
      std::string contents((std::istreambuf_iterator<char>(input)),
                           std::istreambuf_iterator<char>());
      if (contents.size() <= 16 * 1024) {
        if (contents.starts_with("\xef\xbb\xbf")) contents.erase(0, 3);
        std::istringstream lines(contents);
        std::string script;
        std::string working;
        std::string marker;
        std::string data_directory;
        std::string pipe_path;
        std::getline(lines, script);
        std::getline(lines, working);
        std::getline(lines, marker);
        std::getline(lines, data_directory);
        std::getline(lines, pipe_path);
        if (!script.empty() && script.back() == '\r') script.pop_back();
        if (!working.empty() && working.back() == '\r') working.pop_back();
        if (!data_directory.empty() && data_directory.back() == '\r') data_directory.pop_back();
        if (!pipe_path.empty() && pipe_path.back() == '\r') pipe_path.pop_back();
        config.script_path = WideFromUtf8(script);
        config.working_directory = WideFromUtf8(working);
        if (!data_directory.empty() && data_directory.front() != '#') {
          config.data_directory = WideFromUtf8(data_directory);
        }
        if (!pipe_path.empty()) config.pipe_path = WideFromUtf8(pipe_path);
      }
    }
  } catch (...) {
  }

  const std::wstring script_override = ReadEnvironment(L"LLM_IME_BACKEND_SCRIPT");
  if (!script_override.empty()) config.script_path = script_override;
  const std::wstring repo_override = ReadEnvironment(L"LLM_IME_REPO_ROOT");
  if (!repo_override.empty()) config.working_directory = repo_override;
  config.pipe_path = RetargetSessionPipe(NormalizePipeName(std::move(config.pipe_path)));
  config.data_directory = RetargetSessionDataDirectory(std::move(config.data_directory));
  return config;
}

std::wstring BuildBackendCommandLine(const BackendLaunchConfig& config) {
  const std::wstring host = SystemRoot() + L"\\System32\\wscript.exe";
  return L"\"" + host + L"\" //B //Nologo \"" + config.script_path + L"\"";
}

std::wstring BuildBackendEnvironment(const BackendLaunchConfig& config,
                                     DWORD wait_pid) {
  std::wstring environment;
  const wchar_t* current = GetEnvironmentStringsW();
  if (current != nullptr) {
    const wchar_t* entry = current;
    while (*entry != L'\0') {
      const std::wstring_view item(entry);
      if (!item.starts_with(L"LLM_IME_DATA_DIR=") &&
          !item.starts_with(L"LLM_IME_PIPE=") &&
          !item.starts_with(L"LLM_IME_WAIT_PID=")) {
        environment.append(item);
        environment.push_back(L'\0');
      }
      entry += item.size() + 1;
    }
    FreeEnvironmentStringsW(const_cast<wchar_t*>(current));
  }
  environment += L"LLM_IME_DATA_DIR=" + config.data_directory;
  environment.push_back(L'\0');
  environment += L"LLM_IME_PIPE=" + config.pipe_path;
  environment.push_back(L'\0');
  if (wait_pid != 0) {
    environment += L"LLM_IME_WAIT_PID=" + std::to_wstring(wait_pid);
    environment.push_back(L'\0');
  }
  environment.push_back(L'\0');
  return environment;
}

HRESULT LaunchBackendProcess() {
  static std::atomic<ULONGLONG> last_attempt = 0;
  const ULONGLONG now = GetTickCount64();
  ULONGLONG previous = last_attempt.load();
  if (previous != 0 && now - previous < kLaunchThrottleMs) return S_OK;
  if (!last_attempt.compare_exchange_strong(previous, now)) return S_OK;

  try {
    const BackendLaunchConfig config = GetBackendLaunchConfig();
    const DiscoveryFile discovery = ReadDiscoveryFile();
    BackendLaunchFacts facts;
    facts.discovery_present = discovery.present;
    if (facts.discovery_present) {
      std::wstring image_path;
      const ProcessState state = QueryProcessState(discovery.pid, &image_path);
      const bool same_session = InCurrentSession(discovery.pid);
      facts.pid_alive = state != ProcessState::Dead;
      if (state == ProcessState::Alive) {
        facts.image_matches = IsBackendImageName(image_path);
      } else if (state == ProcessState::AccessDenied) {
        // An elevated backend hides its image; the discovery file plus the health
        // probe below stand in for the identity check.
        facts.image_matches = true;
      }
      if (!same_session) facts.image_matches = false;
      if (facts.pid_alive && facts.image_matches) {
        facts.healthy = ProbeHttpHealth(discovery);
        if (!facts.healthy) facts.healthy = ProbePipeHealth(config.pipe_path);
      }
    }

    const LaunchAction action = DecideLaunchAction(facts);
    const std::wstring action_name(LaunchActionName(action));
    WriteDiagnostic(L"backend event=launch-decision action=" + action_name +
                    L" pid=" + std::to_wstring(discovery.present ? discovery.pid : 0) +
                    L" alive=" + (facts.pid_alive ? L"1" : L"0") +
                    L" image=" + (facts.image_matches ? L"1" : L"0") +
                    L" healthy=" + (facts.healthy ? L"1" : L"0"));
    if (action == LaunchAction::Skip) return S_OK;

    DWORD wait_pid = 0;
    if (action == LaunchAction::CleanThenLaunch) {
      RemoveStaleDiscoveryFile(discovery);
    } else if (action == LaunchAction::KillThenLaunch) {
      const StopOutcome stop = StopBackendProcess(discovery.pid);
      if (!stop.stopped) {
        WriteDiagnostic(L"backend event=launch result=blocked pid=" +
                        std::to_wstring(discovery.pid) + L" error=" +
                        std::to_wstring(stop.error));
        return HRESULT_FROM_WIN32(stop.error == ERROR_SUCCESS ? ERROR_TIMEOUT
                                                              : stop.error);
      }
      WriteDiagnostic(L"backend event=stop result=stopped pid=" +
                      std::to_wstring(discovery.pid));
      RemoveStaleDiscoveryFile(discovery);
      wait_pid = discovery.pid;
      last_attempt.store(0);
    }

    if (config.script_path.empty() ||
        !std::filesystem::is_regular_file(config.script_path)) {
      return HRESULT_FROM_WIN32(ERROR_FILE_NOT_FOUND);
    }
    std::wstring command = BuildBackendCommandLine(config);
    const std::wstring host = SystemRoot() + L"\\System32\\wscript.exe";
    STARTUPINFOW startup = {sizeof(startup)};
    startup.dwFlags = STARTF_USESHOWWINDOW;
    startup.wShowWindow = SW_HIDE;
    PROCESS_INFORMATION process = {};
    std::wstring environment = BuildBackendEnvironment(config, wait_pid);
    const BOOL created = CreateProcessW(
        host.c_str(), command.data(), nullptr, nullptr, FALSE,
        CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT, environment.data(),
        config.working_directory.empty() ? nullptr
                                         : config.working_directory.c_str(),
        &startup, &process);
    if (!created) return HRESULT_FROM_WIN32(GetLastError());
    CloseHandle(process.hThread);
    CloseHandle(process.hProcess);
    return S_OK;
  } catch (const std::bad_alloc&) {
    return E_OUTOFMEMORY;
  } catch (...) {
    return E_FAIL;
  }
}

}  // namespace llm_ime
