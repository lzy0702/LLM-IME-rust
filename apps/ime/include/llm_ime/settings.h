#pragma once

#include <Windows.h>

#include <filesystem>
#include <string>

namespace llm_ime {

std::wstring GetAdminPageUrl();
std::wstring GetAdminPageUrlFromDiscovery(
    const std::filesystem::path& discovery_path);
std::wstring GetServerBaseUrl();
HRESULT OpenAdminPage(HWND owner);

}  // namespace llm_ime
