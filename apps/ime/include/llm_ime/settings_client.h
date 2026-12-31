#pragma once

#include <string>

namespace llm_ime {

std::string FetchFrontendSettingsJson();
std::string FetchFrontendSettingsJson(const std::wstring& base_url);
std::string FetchBackendStatusJson(const std::wstring& base_url);
std::string UpdateFrontendSettingsJson(const std::string& patch_json);
std::string UpdateFrontendSettingsJson(const std::wstring& base_url,
                                       const std::string& patch_json);

}  // namespace llm_ime
