#include "llm_ime/runtime_paths.h"

#include <Windows.h>
#include <ShlObj.h>

#include <array>
#include <stdexcept>
#include <utility>

namespace llm_ime {

std::filesystem::path GetDataDirectory() {
  const DWORD required = GetEnvironmentVariableW(L"LLM_IME_DATA_DIR", nullptr, 0);
  if (required > 0) {
    std::wstring value(required, L'\0');
    const DWORD written = GetEnvironmentVariableW(L"LLM_IME_DATA_DIR", value.data(),
                                                  required);
    if (written > 0 && written < required) {
      value.resize(written);
      if (!value.empty()) return std::filesystem::path(value);
    }
  }

  PWSTR known_path = nullptr;
  const HRESULT hr = SHGetKnownFolderPath(FOLDERID_LocalAppData, KF_FLAG_DEFAULT,
                                          nullptr, &known_path);
  if (FAILED(hr)) throw std::runtime_error("LOCALAPPDATA is unavailable");
  std::filesystem::path path(known_path);
  CoTaskMemFree(known_path);
  return path / L"llm-ime" / L"sessions" / std::to_wstring(GetRuntimeSessionId());
}

std::filesystem::path GetRuntimeDirectory() {
  return GetDataDirectory() / L"runtime";
}

std::filesystem::path GetServerDiscoveryPath() {
  return GetRuntimeDirectory() / L"server.json";
}

std::filesystem::path GetSettingsFilePath() {
  return GetDataDirectory() / L"settings.json";
}

std::filesystem::path GetBackendLaunchConfigPath() {
  return GetRuntimeDirectory() / L"backend-launch.txt";
}

}  // namespace llm_ime


namespace llm_ime {

std::filesystem::path GetDiagnosticsDirectory() {
  return GetDataDirectory() / L"diagnostics";
}

DWORD GetRuntimeSessionId() {
  DWORD session_id = 0;
  if (!ProcessIdToSessionId(GetCurrentProcessId(), &session_id)) return 0;
  return session_id;
}

std::wstring NormalizePipeName(std::wstring name) {
  if (name.starts_with(L"\\\\.\\pipe\\") || name.starts_with(L"\\\\?\\pipe\\")) {
    return name;
  }
  return L"\\\\.\\pipe\\" + name;
}

std::wstring GetDefaultPipeName() {
  const DWORD required = GetEnvironmentVariableW(L"LLM_IME_PIPE", nullptr, 0);
  if (required > 0) {
    std::wstring value(required, L'\0');
    const DWORD written = GetEnvironmentVariableW(L"LLM_IME_PIPE", value.data(), required);
    if (written > 0 && written < required) {
      value.resize(written);
      if (!value.empty()) return NormalizePipeName(std::move(value));
    }
  }
  return NormalizePipeName(L"llm_ime_s" + std::to_wstring(GetRuntimeSessionId()));
}

}  // namespace llm_ime
