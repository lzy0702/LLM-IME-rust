#pragma once

#include <Windows.h>

#include <filesystem>
#include <string>

namespace llm_ime {

std::filesystem::path GetDataDirectory();
std::filesystem::path GetRuntimeDirectory();
std::filesystem::path GetServerDiscoveryPath();
std::filesystem::path GetSettingsFilePath();
std::filesystem::path GetBackendLaunchConfigPath();
std::filesystem::path GetDiagnosticsDirectory();
DWORD GetRuntimeSessionId();
std::wstring NormalizePipeName(std::wstring name);
std::wstring GetDefaultPipeName();

}  // namespace llm_ime
