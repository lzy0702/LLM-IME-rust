#pragma once

#include <Windows.h>

#include <string>

namespace llm_ime {

struct BackendLaunchConfig {
  std::wstring script_path;
  std::wstring working_directory;
  std::wstring data_directory;
  std::wstring pipe_path;
};

BackendLaunchConfig GetBackendLaunchConfig();
std::wstring BuildBackendCommandLine(const BackendLaunchConfig& config);
std::wstring BuildBackendEnvironment(const BackendLaunchConfig& config,
                                     DWORD wait_pid = 0);
HRESULT LaunchBackendProcess();

}  // namespace llm_ime
