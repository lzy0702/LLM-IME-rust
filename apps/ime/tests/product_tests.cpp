#include <WinSock2.h>
#include <WS2tcpip.h>
#include <Windows.h>

#include <array>
#include <atomic>
#include <chrono>
#include <condition_variable>
#include <exception>
#include <filesystem>
#include <fstream>
#include <iostream>
#include <iterator>
#include <mutex>
#include <stdexcept>
#include <string>
#include <thread>
#include <vector>

#include "llm_ime/backend_launcher.h"
#include "llm_ime/backend_worker.h"
#include "llm_ime/diagnostics.h"
#include "llm_ime/language_bar.h"
#include "llm_ime/pipe_client.h"
#include "llm_ime/protocol.h"
#include "llm_ime/runtime_paths.h"
#include "llm_ime/settings.h"
#include "llm_ime/settings_client.h"
#include "llm_ime/settings_watcher.h"

namespace {

void Require(bool condition, const char* message) {
  if (!condition) throw std::runtime_error(message);
}

class EnvironmentGuard final {
 public:
  explicit EnvironmentGuard(const wchar_t* name) : name_(name) {
    const DWORD size = GetEnvironmentVariableW(name, nullptr, 0);
    if (size > 0) {
      present_ = true;
      value_.resize(size, L'\0');
      GetEnvironmentVariableW(name, value_.data(), size);
      value_.resize(size - 1);
    }
  }
  ~EnvironmentGuard() {
    if (present_) SetEnvironmentVariableW(name_.c_str(), value_.c_str());
    else SetEnvironmentVariableW(name_.c_str(), nullptr);
  }
  void Set(const wchar_t* value) {
    SetEnvironmentVariableW(name_.c_str(), value);
  }
  void Clear() { SetEnvironmentVariableW(name_.c_str(), nullptr); }

 private:
  std::wstring name_;
  std::wstring value_;
  bool present_ = false;
};

void WriteText(const std::filesystem::path& path, const std::string& text) {
  std::ofstream output(path, std::ios::binary | std::ios::trunc);
  Require(static_cast<bool>(output), "Could not create product test file");
  output << text;
}

std::string ReadText(const std::filesystem::path& path) {
  std::ifstream input(path, std::ios::binary);
  Require(static_cast<bool>(input), "Could not read product test file");
  return std::string(std::istreambuf_iterator<char>(input),
                     std::istreambuf_iterator<char>());
}

std::filesystem::path TestRoot() {
  const auto path = std::filesystem::current_path() /
                    ("product-test-" + std::to_string(GetCurrentProcessId()));
  std::filesystem::remove_all(path);
  std::filesystem::create_directories(path);
  return path;
}

void TestDiscoveryAndLanguageBarState() {
  const auto root = TestRoot();
  try {
    const auto discovery = root / "server.json";
    WriteText(discovery, "{\"url\":\"http://127.0.0.1:43210\"}");
    Require(llm_ime::GetAdminPageUrlFromDiscovery(discovery) ==
                L"http://127.0.0.1:43210/admin",
            "Dynamic discovery port/admin path is incorrect");
    WriteText(discovery, "not json");
    Require(llm_ime::GetAdminPageUrlFromDiscovery(discovery) ==
                L"http://127.0.0.1:40001/admin",
            "Malformed discovery did not use the fallback URL");

    llm_ime::LanguageBarState state;
    Require(llm_ime::BuildLanguageBarText(state) == L"中",
            "Default language bar text mismatch");
    state.ascii_mode = true;
    state.punct_style = llm_ime::PunctStyle::Half;
    state.charset = llm_ime::CharsetMode::Traditional;
    state.backend = llm_ime::BackendUiState::Offline;
    const std::wstring text = llm_ime::BuildLanguageBarText(state);
    const std::wstring tooltip = llm_ime::BuildLanguageBarTooltip(state);
    Require(text == L"英" && tooltip.find(L"离线") != std::wstring::npos &&
                tooltip.find(L"繁体") != std::wstring::npos,
            "Language bar offline/charset state is incorrect");
    Require(llm_ime::LanguageBarActionForClick(TF_LBI_CLK_LEFT) ==
                    llm_ime::LanguageBarClickAction::ToggleAsciiMode &&
                llm_ime::LanguageBarActionForClick(TF_LBI_CLK_RIGHT) ==
                    llm_ime::LanguageBarClickAction::ShowMenu &&
                llm_ime::LanguageBarActionForClick(static_cast<TfLBIClick>(99)) ==
                    llm_ime::LanguageBarClickAction::None,
            "Language bar left/right click routing is incorrect");
  } catch (...) {
    std::filesystem::remove_all(root);
    throw;
  }
  std::filesystem::remove_all(root);
}

void TestBackendLaunchConfiguration() {
  EnvironmentGuard data_guard(L"LLM_IME_DATA_DIR");
  EnvironmentGuard script_guard(L"LLM_IME_BACKEND_SCRIPT");
  EnvironmentGuard repo_guard(L"LLM_IME_REPO_ROOT");
  EnvironmentGuard pipe_guard(L"LLM_IME_PIPE");
  const auto root = TestRoot();
  try {
    const auto data = root / "data";
    const auto repo = root / "repo";
    const auto script = repo / "scripts" / "start-backend-hidden.vbs";
    std::filesystem::create_directories(script.parent_path());
    WriteText(script, "' isolated test only\n");
    data_guard.Set(data.c_str());
    repo_guard.Set(repo.c_str());
    script_guard.Clear();
    const auto config_path = llm_ime::GetBackendLaunchConfigPath();
    std::filesystem::create_directories(config_path.parent_path());
    WriteText(config_path, llm_ime::Utf8FromWide(script.wstring()) + "\n" +
                               llm_ime::Utf8FromWide(repo.wstring()) +
                               "\n# llm-ime-installer\n");

    pipe_guard.Clear();
    auto config = llm_ime::GetBackendLaunchConfig();
    Require(config.script_path == script.wstring() &&
                config.working_directory == repo.wstring() &&
                llm_ime::GetDataDirectory() == data,
            "Backend launch config/discovery data directory parsing failed");
    const std::wstring command = llm_ime::BuildBackendCommandLine(config);
    Require(command.find(L"//B //Nologo") != std::wstring::npos &&
                command.find(script.wstring()) != std::wstring::npos,
            "Hidden backend command line is incorrect");
    pipe_guard.Clear();
    const std::wstring expected_pipe = L"\\\\.\\pipe\\llm_ime_s" +
                                       std::to_wstring(llm_ime::GetRuntimeSessionId());
    Require(config.pipe_path == expected_pipe &&
                llm_ime::GetDefaultPipeName() == expected_pipe,
            "Per-session pipe isolation failed");
    Require(llm_ime::NormalizePipeName(L"llm_ime_bare") ==
                    L"\\\\.\\pipe\\llm_ime_bare" &&
                llm_ime::NormalizePipeName(L"\\\\.\\pipe\\llm_ime_full") ==
                    L"\\\\.\\pipe\\llm_ime_full" &&
                llm_ime::NormalizePipeName(L"\\\\?\\pipe\\llm_ime_full") ==
                    L"\\\\?\\pipe\\llm_ime_full",
            "Pipe path normalization is incorrect");
    const std::wstring environment = llm_ime::BuildBackendEnvironment(config);
    Require(environment.find(L"LLM_IME_DATA_DIR=" + data.wstring()) !=
                std::wstring::npos &&
                environment.find(L"LLM_IME_PIPE=" + expected_pipe) !=
                    std::wstring::npos,
            "Backend child environment is missing session overrides");
    const std::wstring restart_environment =
        llm_ime::BuildBackendEnvironment(config, 4242);
    Require(restart_environment.find(L"LLM_IME_WAIT_PID=4242") !=
                std::wstring::npos &&
                environment.find(L"LLM_IME_WAIT_PID=") == std::wstring::npos,
            "Backend restart hand-off pid was not scoped to the child environment");

    WriteText(config_path, llm_ime::Utf8FromWide(script.wstring()) + "\n" +
                               llm_ime::Utf8FromWide(repo.wstring()) +
                               "\n# llm-ime-installer\n" +
                               llm_ime::Utf8FromWide(data.wstring()) +
                               "\nllm_ime_legacy_bare\n");
    config = llm_ime::GetBackendLaunchConfig();
    const std::wstring legacy_environment = llm_ime::BuildBackendEnvironment(config);
    Require(config.pipe_path == L"\\\\.\\pipe\\llm_ime_legacy_bare" &&
                legacy_environment.find(L"LLM_IME_PIPE=" + config.pipe_path) !=
                    std::wstring::npos,
            "Legacy launch pipe was not normalized for both frontend and backend");

    // The installer bakes its own session id into the launch config; after a
    // re-logon the per-session pipe/data directory must be retargeted to the
    // current session, while custom values pass through untouched.
    const std::wstring current_session =
        std::to_wstring(llm_ime::GetRuntimeSessionId());
    const auto stale_data = root / "llm-ime" / "sessions" / "99999";
    WriteText(config_path, llm_ime::Utf8FromWide(script.wstring()) + "\n" +
                               llm_ime::Utf8FromWide(repo.wstring()) +
                               "\n# llm-ime-installer\n" +
                               llm_ime::Utf8FromWide(stale_data.wstring()) +
                               "\nllm_ime_s99999\n");
    config = llm_ime::GetBackendLaunchConfig();
    Require(config.pipe_path == L"\\\\.\\pipe\\llm_ime_s" + current_session,
            "Baked per-session pipe was not retargeted to the current session");
    const auto expected_data =
        (root / "llm-ime" / "sessions" / current_session).wstring();
    Require(config.data_directory == expected_data,
            "Baked per-session data directory was not retargeted");
    WriteText(config_path, llm_ime::Utf8FromWide(script.wstring()) + "\n" +
                               llm_ime::Utf8FromWide(repo.wstring()) +
                               "\n# llm-ime-installer\n" +
                               llm_ime::Utf8FromWide((root / "custom-data").wstring()) +
                               "\nllm_ime_s99999x\n");
    config = llm_ime::GetBackendLaunchConfig();
    Require(config.pipe_path == L"\\\\.\\pipe\\llm_ime_s99999x" &&
                config.data_directory == (root / "custom-data").wstring(),
            "Custom launch pipe/data directory must not be retargeted");

    script_guard.Set(L"C:\\ isolated override.vbs");
    config = llm_ime::GetBackendLaunchConfig();
    Require(config.script_path == L"C:\\ isolated override.vbs",
            "Backend script environment override failed");
  } catch (...) {
    std::filesystem::remove_all(root);
    throw;
  }
  std::filesystem::remove_all(root);
}

void TestSuccessfulDiagnosticConnection(const std::wstring& bare_path) {
  const std::wstring full_path = llm_ime::NormalizePipeName(bare_path);
  HANDLE pipe = CreateNamedPipeW(
      full_path.c_str(), PIPE_ACCESS_DUPLEX,
      PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT |
          PIPE_REJECT_REMOTE_CLIENTS,
      1, 4096, 4096, 0, nullptr);
  Require(pipe != INVALID_HANDLE_VALUE, "Diagnostic CreateNamedPipe failed");

  std::exception_ptr server_error;
  std::thread server([&]() {
    try {
      const BOOL connected = ConnectNamedPipe(pipe, nullptr);
      Require(connected || GetLastError() == ERROR_PIPE_CONNECTED,
              "Diagnostic ConnectNamedPipe failed");
      std::string request;
      std::array<char, 1024> buffer = {};
      while (request.find('\n') == std::string::npos) {
        DWORD bytes = 0;
        Require(ReadFile(pipe, buffer.data(), static_cast<DWORD>(buffer.size()),
                         &bytes, nullptr) &&
                    bytes > 0,
                "Diagnostic request was not received");
        request.append(buffer.data(), bytes);
      }
      Require(request.find("\"type\":\"session\"") != std::string::npos,
              "Diagnostic session request is incorrect");
      const std::string response = "{\"sessionId\":\"private-session\"}\n";
      DWORD written = 0;
      Require(WriteFile(pipe, response.data(), static_cast<DWORD>(response.size()),
                        &written, nullptr) &&
                  written == response.size(),
              "Diagnostic response was not sent");
      FlushFileBuffers(pipe);
      DisconnectNamedPipe(pipe);
    } catch (...) {
      server_error = std::current_exception();
    }
  });

  std::exception_ptr client_error;
  try {
    llm_ime::PipeClient client(bare_path, false);
    const std::string response = client.CreateSession("private-session");
    Require(response.find("private-session") != std::string::npos,
            "Diagnostic session response is incorrect");
  } catch (...) {
    client_error = std::current_exception();
    CancelIoEx(pipe, nullptr);
    DisconnectNamedPipe(pipe);
  }
  server.join();
  CloseHandle(pipe);
  if (client_error) std::rethrow_exception(client_error);
  if (server_error) std::rethrow_exception(server_error);
}

void TestDiagnosticsDefaultOff() {
  EnvironmentGuard data_guard(L"LLM_IME_DATA_DIR");
  EnvironmentGuard verbose_guard(L"LLM_IME_DIAG_VERBOSE");
  const auto root = TestRoot();
  try {
    data_guard.Set(root.c_str());
    verbose_guard.Clear();
    const auto log_path = llm_ime::GetDiagnosticsDirectory() /
                          llm_ime::kDiagnosticLogFileName;
    llm_ime::WriteDiagnostic(L"routine candidate ui update stays quiet");
    Require(!std::filesystem::exists(log_path),
            "Routine diagnostic was written without LLM_IME_DIAG_VERBOSE");
    // The old substring filter matched the bare word "offline" in this routine
    // line; the structured filter must not.
    llm_ime::WriteDiagnostic(
        L"candidate ui show=0 composing=1 context=1 fresh=0 loading=0 offline=0");
    Require(!std::filesystem::exists(log_path),
            "Routine candidate UI line was written without LLM_IME_DIAG_VERBOSE");
    llm_ime::WriteDiagnostic(L"candidate position hr=0x80004005");
    llm_ime::WriteDiagnostic(L"key commit wait=timeout loading=1 composing=1 offline=1");
    llm_ime::WriteDiagnostic(L"context document focus changed; input cancelled");
    llm_ime::WriteDiagnostic(L"backend event=launch hr=0x80070002");
    const std::string defaults = ReadText(log_path);
    Require(defaults.find("hr=0x80004005") != std::string::npos,
            "Failure diagnostic was dropped by default");
    Require(defaults.find("wait=timeout") != std::string::npos,
            "Commit timeout diagnostic was dropped by default");
    Require(defaults.find("context document focus changed") != std::string::npos,
            "Context lifecycle diagnostic was dropped by default");
    Require(defaults.find("backend event=launch") != std::string::npos,
            "Backend lifecycle diagnostic was dropped by default");
    verbose_guard.Set(L"1");
    llm_ime::WriteDiagnostic(L"routine candidate ui update verbose");
    Require(ReadText(log_path).find("routine candidate ui update verbose") !=
                std::string::npos,
            "LLM_IME_DIAG_VERBOSE did not restore routine diagnostics");
  } catch (...) {
    std::filesystem::remove_all(root);
    throw;
  }
  std::filesystem::remove_all(root);
}

void TestDiagnostics() {
  EnvironmentGuard data_guard(L"LLM_IME_DATA_DIR");
  EnvironmentGuard script_guard(L"LLM_IME_BACKEND_SCRIPT");
  EnvironmentGuard repo_guard(L"LLM_IME_REPO_ROOT");
  EnvironmentGuard verbose_guard(L"LLM_IME_DIAG_VERBOSE");
  verbose_guard.Set(L"1");
  const auto root = TestRoot();
  try {
    const auto data = root / "data";
    data_guard.Set(data.c_str());
    script_guard.Clear();
    repo_guard.Clear();
    const std::wstring suffix = std::to_wstring(GetCurrentProcessId());
    const std::wstring success_pipe = L"llm_ime_diagnostics_success_" + suffix;
    TestSuccessfulDiagnosticConnection(success_pipe);

    const std::wstring missing_pipe = L"llm_ime_diagnostics_missing_" + suffix;
    std::mutex mutex;
    std::condition_variable condition;
    std::vector<llm_ime::BackendResult> results;
    {
      llm_ime::BackendWorker worker(
          missing_pipe,
          [&](llm_ime::BackendResult&& result) {
            {
              std::lock_guard lock(mutex);
              results.push_back(std::move(result));
            }
            condition.notify_all();
          },
          false);
      worker.Start("private-session");
      {
        std::unique_lock lock(mutex);
        Require(condition.wait_for(lock, std::chrono::seconds(5),
                                   [&]() { return !results.empty(); }),
                "Diagnostic launch failure was not reported");
      }
      worker.Stop();
    }
    Require(results.size() == 1 && !results[0].error.empty(),
            "Diagnostic launch failure result is incorrect");

    const auto log_path = llm_ime::GetDiagnosticsDirectory() /
                          llm_ime::kDiagnosticLogFileName;
    std::string log = ReadText(log_path);
    const std::string success_path =
        llm_ime::Utf8FromWide(llm_ime::NormalizePipeName(success_pipe));
    const std::string missing_path =
        llm_ime::Utf8FromWide(llm_ime::NormalizePipeName(missing_pipe));
    Require(log.find("pipe path=" + success_path +
                     " stage=create result=success error=0") != std::string::npos &&
                log.find("pipe path=" + missing_path +
                         " stage=create result=failure error=2") != std::string::npos,
            "Diagnostic pipe paths or connection results are missing");
    Require(log.find("backend event=launch hr=0x80070002") != std::string::npos,
            "Diagnostic launch HRESULT is missing");

    llm_ime::BackendResult sensitive;
    sensitive.operation = llm_ime::BackendOperation::Candidates;
    sensitive.session_id = "private-session";
    sensitive.keys = "secretpinyin";
    sensitive.generation = 7;
    sensitive.candidates = {{L"秘密候选", 1}};
    sensitive.error = "sensitive backend details";
    const std::wstring message = llm_ime::BuildBackendLogMessage(sensitive);
    llm_ime::WriteDiagnostic(message);
    llm_ime::WriteDiagnostic(L"diagnostic utf8=\u8bca\u65ad");
    log = ReadText(log_path);
    Require(log.find("candidates=1") != std::string::npos &&
                log.find("offline") != std::string::npos &&
                log.find(llm_ime::Utf8FromWide(L"\u8bca\u65ad")) != std::string::npos,
            "Diagnostic candidate metadata or UTF-8 text is missing");
    Require(log.find("private-session") == std::string::npos &&
                log.find("secretpinyin") == std::string::npos &&
                log.find(llm_ime::Utf8FromWide(L"秘密候选")) == std::string::npos &&
                log.find("sensitive backend details") == std::string::npos,
            "Diagnostic log contains private input or backend error text");

    llm_ime::WriteDiagnostic(L"diagnostic rollover=first");
    const std::wstring padding(900, L'x');
    for (int index = 0; index < 320; ++index) {
      llm_ime::WriteDiagnostic(L"diagnostic rollover sequence=" +
                               std::to_wstring(index) + L" " + padding);
    }
    llm_ime::WriteDiagnostic(L"diagnostic rollover=last");
    const auto previous_path = llm_ime::GetDiagnosticsDirectory() /
                               llm_ime::kDiagnosticPreviousLogFileName;
    Require(std::filesystem::is_regular_file(previous_path) &&
                std::filesystem::file_size(log_path) <= 256 * 1024 &&
                std::filesystem::file_size(previous_path) <= 256 * 1024,
            "Diagnostic rollover did not retain two bounded files");
    const std::string current_log = ReadText(log_path);
    const std::string previous_log = ReadText(previous_path);
    Require(previous_log.find("diagnostic rollover=first") != std::string::npos &&
                current_log.find("diagnostic rollover=last") != std::string::npos,
            "Diagnostic rollover order is incorrect");
    const std::string combined = previous_log + current_log;
    Require(combined.find("private-session") == std::string::npos &&
                combined.find("secretpinyin") == std::string::npos &&
                combined.find(llm_ime::Utf8FromWide(L"秘密候选")) == std::string::npos &&
                combined.find("sensitive backend details") == std::string::npos,
            "Rolled diagnostic logs contain private data");

    const auto blocked = root / "blocked";
    WriteText(blocked, "unchanged");
    data_guard.Set(blocked.c_str());
    llm_ime::WriteDiagnostic(L"diagnostic write failure must not escape");
    Require(ReadText(blocked) == "unchanged",
            "Diagnostic write failure changed the blocking path");
    data_guard.Set(data.c_str());
  } catch (...) {
    std::filesystem::remove_all(root);
    throw;
  }
  std::filesystem::remove_all(root);
}

void TestSettingsPostAndWatchers() {
  const auto root = TestRoot();
  const auto settings_path = root / "settings.json";
  std::mutex mutex;
  std::condition_variable condition;
  int first_notifications = 0;
  int second_notifications = 0;
  const auto notify = [&](int* counter) {
    std::lock_guard lock(mutex);
    ++*counter;
    condition.notify_all();
  };
  llm_ime::SettingsWatcher first(settings_path, [&]() { notify(&first_notifications); });
  llm_ime::SettingsWatcher second(settings_path, [&]() { notify(&second_notifications); });
  first.Start();
  second.Start();

  // A sibling file (the backend also rewrites user-words.json here) must not
  // wake the settings sync; only settings.json changes may fire the callback.
  WriteText(root / "user-words.json", "{\"words\":[]}");
  std::this_thread::sleep_for(std::chrono::milliseconds(500));
  {
    std::lock_guard lock(mutex);
    Require(first_notifications == 0 && second_notifications == 0,
            "Settings watcher fired for an unrelated file");
  }

  WSADATA wsa_data = {};
  Require(WSAStartup(MAKEWORD(2, 2), &wsa_data) == 0, "WSAStartup failed");
  SOCKET listener = socket(AF_INET, SOCK_STREAM, IPPROTO_TCP);
  Require(listener != INVALID_SOCKET, "Settings POST socket failed");
  try {
    sockaddr_in address = {};
    address.sin_family = AF_INET;
    address.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    Require(bind(listener, reinterpret_cast<sockaddr*>(&address), sizeof(address)) == 0 &&
                listen(listener, 1) == 0,
            "Settings POST bind/listen failed");
    socklen_t address_size = sizeof(address);
    Require(getsockname(listener, reinterpret_cast<sockaddr*>(&address),
                        &address_size) == 0,
            "Settings POST getsockname failed");
    const unsigned short port = ntohs(address.sin_port);

    std::exception_ptr server_error;
    std::thread server([&]() {
      try {
        fd_set read_set;
        FD_ZERO(&read_set);
        FD_SET(listener, &read_set);
        timeval timeout = {5, 0};
        Require(select(0, &read_set, nullptr, nullptr, &timeout) == 1,
                "Settings POST accept timed out");
        SOCKET client = accept(listener, nullptr, nullptr);
        Require(client != INVALID_SOCKET, "Settings POST accept failed");
        std::string request;
        std::array<char, 4096> buffer = {};
        while (request.find("Content-Length:") == std::string::npos ||
               request.find("\r\n\r\n") == std::string::npos) {
          const int received = recv(client, buffer.data(), static_cast<int>(buffer.size()), 0);
          Require(received > 0, "Settings POST headers were not received");
          request.append(buffer.data(), static_cast<std::size_t>(received));
        }
        const std::size_t content_key = request.find("Content-Length:");
        const std::size_t value_start = request.find(':', content_key) + 1;
        const std::size_t value_end = request.find("\r\n", value_start);
        const std::size_t content_length =
            std::stoul(request.substr(value_start, value_end - value_start));
        const std::size_t body_start = request.find("\r\n\r\n") + 4;
        while (request.size() - body_start < content_length) {
          const int received = recv(client, buffer.data(), static_cast<int>(buffer.size()), 0);
          Require(received > 0, "Settings POST body was truncated");
          request.append(buffer.data(), static_cast<std::size_t>(received));
        }
        Require(request.starts_with("POST /api/settings HTTP/") &&
                    request.find("\"punctStyle\":\"half\"") != std::string::npos &&
                    request.find("\"charset\":\"traditional\"") != std::string::npos,
                "Settings POST method/body mismatch");
        const std::string body =
            "{\"settings\":{\"pageSize\":5,\"fontSize\":19,"
            "\"punctStyle\":\"half\",\"charset\":\"traditional\","
            "\"pageKeys\":{\"pageUpDown\":true,\"minusEqual\":false}}}";
        const std::string response =
            "HTTP/1.1 200 OK\r\nContent-Type: application/json; charset=utf-8\r\n"
            "Content-Length: " + std::to_string(body.size()) +
            "\r\nConnection: close\r\n\r\n" + body;
        std::size_t offset = 0;
        while (offset < response.size()) {
          const int sent = send(client, response.data() + offset,
                                static_cast<int>(response.size() - offset), 0);
          Require(sent > 0, "Settings POST response send failed");
          offset += static_cast<std::size_t>(sent);
        }
        closesocket(client);
        WriteText(root / "settings.tmp", body);
        std::filesystem::rename(root / "settings.tmp", settings_path);
      } catch (...) {
        server_error = std::current_exception();
      }
    });

    std::exception_ptr client_error;
    llm_ime::FrontendSettings settings;
    try {
      const std::string url = "http://127.0.0.1:" + std::to_string(port);
      settings = llm_ime::ParseFrontendSettings(llm_ime::UpdateFrontendSettingsJson(
          llm_ime::WideFromUtf8(url),
          "{\"punctStyle\":\"half\",\"charset\":\"traditional\"}"));
    } catch (...) {
      client_error = std::current_exception();
      shutdown(listener, SD_BOTH);
      closesocket(listener);
      listener = INVALID_SOCKET;
    }
    server.join();
    if (server_error) std::rethrow_exception(server_error);
    if (client_error) std::rethrow_exception(client_error);
    Require(settings.page_size == 5 && settings.font_size == 19 &&
                settings.punct_style == llm_ime::PunctStyle::Half &&
                settings.charset == llm_ime::CharsetMode::Traditional &&
                !settings.minus_equal,
            "Settings POST response parsing failed");

    {
      std::unique_lock lock(mutex);
      Require(condition.wait_for(lock, std::chrono::seconds(5), [&]() {
                return first_notifications > 0 && second_notifications > 0;
              }),
              "Both settings watchers did not observe the atomic update");
    }
    first.Stop();
    second.Stop();
  } catch (...) {
    first.Stop();
    second.Stop();
    if (listener != INVALID_SOCKET) closesocket(listener);
    WSACleanup();
    std::filesystem::remove_all(root);
    throw;
  }
  closesocket(listener);
  WSACleanup();
  std::filesystem::remove_all(root);
}

}  // namespace

int wmain() {
  try {
    TestDiscoveryAndLanguageBarState();
    TestBackendLaunchConfiguration();
    TestDiagnosticsDefaultOff();
    TestDiagnostics();
    TestSettingsPostAndWatchers();
    std::cout << "LLM IME M6 discovery/language-bar/settings-sync tests passed\n";
    return 0;
  } catch (const std::exception& error) {
    std::cerr << "Product test failed: " << error.what() << '\n';
    return 1;
  }
}
