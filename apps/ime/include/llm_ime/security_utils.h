#pragma once

#include <Windows.h>

#include <filesystem>
#include <string>

namespace llm_ime {

inline constexpr wchar_t kLowPrivilegePipeSddl[] =
    L"D:(A;;GA;;;WD)S:(ML;;NW;;;LW)";

std::wstring GetPipeSecuritySddl(HANDLE pipe);
HRESULT SetPipeSecuritySddl(HANDLE pipe, const std::wstring& sddl);
HRESULT GrantLowPrivilegePipeAccess(HANDLE pipe);

void InstallCrashReporter();
void RemoveCrashReporter();
HRESULT WriteMiniDumpForTest(const std::filesystem::path& output_path);

}  // namespace llm_ime
