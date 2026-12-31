#include "llm_ime/settings.h"

#include "llm_ime/runtime_paths.h"

#include <ShlObj.h>
#include <shellapi.h>

#include <cctype>
#include <filesystem>
#include <fstream>
#include <iterator>
#include <new>
#include <string_view>

namespace llm_ime {
namespace {

constexpr wchar_t kFallbackAdminUrl[] = L"http://127.0.0.1:40001/admin";

std::wstring Utf8ToWide(std::string_view value) {
  if (value.empty()) return {};
  const int length = MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS,
                                         value.data(),
                                         static_cast<int>(value.size()),
                                         nullptr, 0);
  if (length <= 0) return {};
  std::wstring result(static_cast<std::size_t>(length), L'\0');
  if (MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, value.data(),
                          static_cast<int>(value.size()), result.data(),
                          length) != length) {
    return {};
  }
  return result;
}

std::string ExtractDiscoveryUrl(const std::string& json) {
  const std::size_t key = json.find("\"url\"");
  if (key == std::string::npos) return {};
  const std::size_t colon = json.find(':', key + 5);
  if (colon == std::string::npos) return {};
  const std::size_t quote = json.find('"', colon + 1);
  if (quote == std::string::npos) return {};

  std::string value;
  bool escaped = false;
  for (std::size_t i = quote + 1; i < json.size(); ++i) {
    const char ch = json[i];
    if (escaped) {
      value += ch;
      escaped = false;
    } else if (ch == '\\') {
      escaped = true;
    } else if (ch == '"') {
      return value;
    } else {
      value += ch;
    }
  }
  return {};
}

bool IsWebUrl(const std::wstring& url) {
  if (url.size() > 2048) return false;
  if (!url.starts_with(L"http://") && !url.starts_with(L"https://")) {
    return false;
  }
  for (const wchar_t ch : url) {
    if (ch <= 0x20 || ch == 0x7f) return false;
  }
  return true;
}

std::wstring NormalizeAdminUrl(std::wstring url) {
  if (!IsWebUrl(url)) return kFallbackAdminUrl;
  while (url.size() > 1 && url.back() == L'/') url.pop_back();
  if (!url.ends_with(L"/admin")) url += L"/admin";
  return url;
}

}  // namespace

std::wstring GetAdminPageUrlFromDiscovery(
    const std::filesystem::path& discovery_path) {
  std::ifstream input(discovery_path, std::ios::binary);
  if (!input) return kFallbackAdminUrl;
  std::string json((std::istreambuf_iterator<char>(input)),
                   std::istreambuf_iterator<char>());
  if (json.size() > 16 * 1024) return kFallbackAdminUrl;
  return NormalizeAdminUrl(Utf8ToWide(ExtractDiscoveryUrl(json)));
}

std::wstring GetAdminPageUrl() {
  try {
    return GetAdminPageUrlFromDiscovery(GetServerDiscoveryPath());
  } catch (...) {
    return kFallbackAdminUrl;
  }
}

std::wstring GetServerBaseUrl() {
  std::wstring url = GetAdminPageUrl();
  constexpr std::wstring_view suffix = L"/admin";
  if (url.ends_with(suffix)) url.resize(url.size() - suffix.size());
  while (!url.empty() && url.back() == L'/') url.pop_back();
  return url;
}

HRESULT OpenAdminPage(HWND owner) {
  try {
    const std::wstring url = GetAdminPageUrl();
    const INT_PTR result = reinterpret_cast<INT_PTR>(
        ShellExecuteW(owner, L"open", url.c_str(), nullptr, nullptr,
                      SW_SHOWNORMAL));
    if (result <= 32) {
      return HRESULT_FROM_WIN32(static_cast<DWORD>(result));
    }
    return S_OK;
  } catch (const std::bad_alloc&) {
    return E_OUTOFMEMORY;
  } catch (...) {
    return E_FAIL;
  }
}

}  // namespace llm_ime
