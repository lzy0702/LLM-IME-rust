#include "llm_ime/settings_client.h"

#include <Windows.h>
#include <winhttp.h>

#include <array>
#include <stdexcept>
#include <string_view>

#include "llm_ime/settings.h"

namespace llm_ime {
namespace {

constexpr std::size_t kMaxSettingsBytes = 64 * 1024;

struct RequestTimeouts {
  int resolve_ms;
  int connect_ms;
  int send_ms;
  int receive_ms;
};

constexpr RequestTimeouts kSettingsTimeouts{500, 500, 750, 750};
constexpr RequestTimeouts kStatusTimeouts{400, 400, 600, 600};

class InternetHandle final {
 public:
  explicit InternetHandle(HINTERNET value = nullptr) : value_(value) {}
  ~InternetHandle() {
    if (value_ != nullptr) WinHttpCloseHandle(value_);
  }
  InternetHandle(const InternetHandle&) = delete;
  InternetHandle& operator=(const InternetHandle&) = delete;
  HINTERNET get() const { return value_; }

 private:
  HINTERNET value_;
};

void CheckWinHttp(BOOL result, const char* operation) {
  if (!result) {
    throw std::runtime_error(std::string(operation) + " failed with Win32 error " +
                             std::to_string(GetLastError()));
  }
}

std::string RequestBackendJson(const std::wstring& base_url, const wchar_t* method,
                               std::wstring_view endpoint, const std::string* body,
                               const RequestTimeouts& timeouts) {
  if (base_url.empty() || base_url.size() > 2048 || method == nullptr ||
      endpoint.empty()) {
    throw std::invalid_argument("Invalid backend HTTP request");
  }
  std::array<wchar_t, 256> host = {};
  std::array<wchar_t, 2048> path = {};
  URL_COMPONENTS components = {};
  components.dwStructSize = sizeof(components);
  components.lpszHostName = host.data();
  components.dwHostNameLength = static_cast<DWORD>(host.size());
  components.lpszUrlPath = path.data();
  components.dwUrlPathLength = static_cast<DWORD>(path.size());
  CheckWinHttp(WinHttpCrackUrl(base_url.c_str(), 0, 0, &components),
               "WinHttpCrackUrl");
  if (components.nScheme != INTERNET_SCHEME_HTTP &&
      components.nScheme != INTERNET_SCHEME_HTTPS) {
    throw std::invalid_argument("Backend settings URL must use HTTP(S)");
  }

  std::wstring request_path(path.data(), components.dwUrlPathLength);
  if (request_path.empty() || request_path.back() != L'/') request_path.push_back(L'/');
  request_path += endpoint;
  InternetHandle session(WinHttpOpen(L"LLM-IME/0.6 settings",
                                     WINHTTP_ACCESS_TYPE_NO_PROXY,
                                     WINHTTP_NO_PROXY_NAME,
                                     WINHTTP_NO_PROXY_BYPASS, 0));
  if (session.get() == nullptr) {
    throw std::runtime_error("WinHttpOpen failed with Win32 error " +
                             std::to_string(GetLastError()));
  }
  CheckWinHttp(WinHttpSetTimeouts(session.get(), timeouts.resolve_ms,
                                  timeouts.connect_ms, timeouts.send_ms,
                                  timeouts.receive_ms),
               "WinHttpSetTimeouts");
  InternetHandle connection(
      WinHttpConnect(session.get(), host.data(), components.nPort, 0));
  if (connection.get() == nullptr) {
    throw std::runtime_error("WinHttpConnect failed with Win32 error " +
                             std::to_string(GetLastError()));
  }
  const DWORD flags = components.nScheme == INTERNET_SCHEME_HTTPS
                          ? WINHTTP_FLAG_SECURE
                          : 0;
  InternetHandle request(WinHttpOpenRequest(
      connection.get(), method, request_path.c_str(), nullptr,
      WINHTTP_NO_REFERER, WINHTTP_DEFAULT_ACCEPT_TYPES, flags));
  if (request.get() == nullptr) {
    throw std::runtime_error("WinHttpOpenRequest failed with Win32 error " +
                             std::to_string(GetLastError()));
  }
  const wchar_t content_type[] = L"Content-Type: application/json; charset=utf-8\r\n";
  CheckWinHttp(WinHttpSendRequest(
                   request.get(), body == nullptr ? WINHTTP_NO_ADDITIONAL_HEADERS
                                                  : content_type,
                   body == nullptr ? 0 : static_cast<DWORD>(std::size(content_type) - 1),
                   body == nullptr ? WINHTTP_NO_REQUEST_DATA
                                   : const_cast<char*>(body->data()),
                   body == nullptr ? 0 : static_cast<DWORD>(body->size()),
                   body == nullptr ? 0 : static_cast<DWORD>(body->size()), 0),
               "WinHttpSendRequest");
  CheckWinHttp(WinHttpReceiveResponse(request.get(), nullptr),
               "WinHttpReceiveResponse");

  DWORD status = 0;
  DWORD status_size = sizeof(status);
  CheckWinHttp(WinHttpQueryHeaders(
                   request.get(),
                   WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                   WINHTTP_HEADER_NAME_BY_INDEX, &status, &status_size,
                   WINHTTP_NO_HEADER_INDEX),
               "WinHttpQueryHeaders");
  if (status != 200) {
    throw std::runtime_error("Backend HTTP request returned " +
                             std::to_string(status));
  }

  std::string response;
  for (;;) {
    DWORD available = 0;
    CheckWinHttp(WinHttpQueryDataAvailable(request.get(), &available),
                 "WinHttpQueryDataAvailable");
    if (available == 0) break;
    if (response.size() + available > kMaxSettingsBytes) {
      throw std::runtime_error("Backend HTTP response exceeds 64 KiB");
    }
    const std::size_t old_size = response.size();
    response.resize(old_size + available);
    DWORD read = 0;
    CheckWinHttp(WinHttpReadData(request.get(), response.data() + old_size,
                                 available, &read),
                 "WinHttpReadData");
    response.resize(old_size + read);
    if (read == 0) break;
  }
  return response;
}

}  // namespace

std::string FetchFrontendSettingsJson() {
  return RequestBackendJson(GetServerBaseUrl(), L"GET", L"api/settings", nullptr,
                            kSettingsTimeouts);
}

std::string FetchFrontendSettingsJson(const std::wstring& base_url) {
  return RequestBackendJson(base_url, L"GET", L"api/settings", nullptr,
                            kSettingsTimeouts);
}

std::string FetchBackendStatusJson(const std::wstring& base_url) {
  return RequestBackendJson(base_url, L"GET", L"api/status", nullptr,
                            kStatusTimeouts);
}

std::string UpdateFrontendSettingsJson(const std::string& patch_json) {
  return RequestBackendJson(GetServerBaseUrl(), L"POST", L"api/settings",
                            &patch_json, kSettingsTimeouts);
}

std::string UpdateFrontendSettingsJson(const std::wstring& base_url,
                                       const std::string& patch_json) {
  if (patch_json.empty() || patch_json.size() > 4096) {
    throw std::invalid_argument("Invalid settings patch size");
  }
  return RequestBackendJson(base_url, L"POST", L"api/settings", &patch_json,
                            kSettingsTimeouts);
}

}  // namespace llm_ime
