// P1: the admin HTTP API is loopback-only with a same-origin CORS guard (no auth).
//
// Covers the pure guard helpers (http_guard in http_api.h) and the live server:
//   - foreign Origin GET /api/context      -> 403 (route never runs)
//   - foreign Origin POST /api/settings    -> 403 (body is never read/saved)
//   - no-Origin GET /api/settings          -> 200, no CORS header at all
//   - local Origin GET /api/settings       -> 200, ACAO echoes the origin, Vary
//   - forged Host (evil.com / wrong port)  -> 403 (DNS-rebinding guard)
//   - Host localhost:<port>               -> 200 (case-insensitive name)
//   - OPTIONS preflight foreign origin     -> 403
//   - OPTIONS preflight local origin       -> 204 + allowed methods/headers
//   - OPTIONS without Origin              -> 204
//   - non-loopback HOST option            -> HttpApiUrl() still 127.0.0.1
//   - /api/ime/* shared-secret gate        -> unchanged (401 / 200 with bearer)
//
// ASCII only: the test exe compiles without /utf-8, so every literal stays ASCII.
// exit 0 = pass, 1 = failure.
// usage: ime_http_api_guard_test [tmp-dir]
//        ime_http_api_guard_test --serve <port> [tmp-dir]
//        (--serve starts the same server on a non-default port and blocks until
//         the process is stopped, for manual curl verification)
// No <windows.h>: it pulls winsock.h, which conflicts with httplib's winsock2.h.
// WIN32_LEAN_AND_MEAN keeps any transitive <windows.h> from pulling winsock.h too.
#ifndef WIN32_LEAN_AND_MEAN
#define WIN32_LEAN_AND_MEAN
#endif

#include <chrono>
#include <cstdio>
#include <cstdlib>
#include <filesystem>
#include <string>
#include <thread>

#include "httplib.h"
#include "backend.h"
#include "http_api.h"
#include "settings.h"

using namespace llm_ime;
namespace fs = std::filesystem;

namespace {

int g_failures = 0;

void Check(bool ok, const char* what) {
  if (!ok) {
    ++g_failures;
    std::printf("FAIL: %s\n", what);
  }
}

void CheckEqStr(const std::string& got, const std::string& want, const char* what) {
  if (got != want) {
    ++g_failures;
    std::printf("FAIL: %s (got '%s', want '%s')\n", what, got.c_str(), want.c_str());
  }
}

// Status check that prints the response body on mismatch (HTTP-layer debugging).
void CheckStatus(const httplib::Result& res, int want, const char* what) {
  if (!res) {
    ++g_failures;
    std::printf("FAIL: %s (no response)\n", what);
    return;
  }
  if (res->status != want) {
    ++g_failures;
    std::printf("FAIL: %s (got %d, want %d) body: %s\n", what, res->status, want,
                res->body.c_str());
  }
}

void SetEnv(const char* key, const std::string& value) { _putenv_s(key, value.c_str()); }

void UnsetEnv(const char* key) { _putenv_s(key, ""); }

// ---- pure helpers ----

void GuardHelperChecks() {
  Check(http_guard::IsLoopbackAddress("127.0.0.1"), "loopback 127.0.0.1");
  Check(http_guard::IsLoopbackAddress("127.31.5.7"), "loopback 127/8");
  Check(http_guard::IsLoopbackAddress("::1"), "loopback ::1");
  Check(http_guard::IsLoopbackAddress("::ffff:127.0.0.1"), "loopback v4-mapped");
  Check(!http_guard::IsLoopbackAddress("192.168.1.10"), "LAN address rejected");
  Check(!http_guard::IsLoopbackAddress("10.0.0.1"), "RFC1918 address rejected");
  Check(!http_guard::IsLoopbackAddress("127.evil.example"), "127.-prefixed host rejected");
  Check(!http_guard::IsLoopbackAddress("127.0.0.1.evil.example"), "127. suffix spoof rejected");
  Check(!http_guard::IsLoopbackAddress("127.0.0.999"), "out-of-range octet rejected");
  Check(!http_guard::IsLoopbackAddress("127.0.0.256"), "256 octet rejected");
  Check(!http_guard::IsLoopbackAddress("::ffff:192.168.1.10"), "v4-mapped LAN address rejected");
  Check(!http_guard::IsLoopbackAddress(""), "empty address rejected");

  Check(http_guard::IsLocalOrigin("http://127.0.0.1:45991"), "local origin by IP");
  Check(http_guard::IsLocalOrigin("http://localhost:8080"), "local origin by name");
  Check(!http_guard::IsLocalOrigin("https://evil.example"), "foreign origin rejected");
  Check(!http_guard::IsLocalOrigin("http://127.0.0.1.evil.example:80"), "suffix spoof rejected");
  Check(!http_guard::IsLocalOrigin("http://localhost.evil.example:80"), "localhost spoof rejected");
  Check(!http_guard::IsLocalOrigin("HTTP://127.0.0.1:80"), "uppercase scheme rejected (fail closed)");
  Check(!http_guard::IsLocalOrigin("http://127.0.0.1"), "origin without port rejected");
  Check(!http_guard::IsLocalOrigin("http://[::1]:45991"), "IPv6 origin not supported yet");
  Check(!http_guard::IsLocalOrigin("null"), "null origin rejected");
  Check(!http_guard::IsLocalOrigin(""), "empty origin is not local");

  CheckEqStr(http_guard::LoopbackBindHost("127.0.0.1"), "127.0.0.1", "bind keeps loopback ip");
  CheckEqStr(http_guard::LoopbackBindHost("127.31.5.7"), "127.31.5.7", "bind keeps 127/8 ip");
  CheckEqStr(http_guard::LoopbackBindHost("localhost"), "localhost", "bind keeps localhost");
  CheckEqStr(http_guard::LoopbackBindHost("::1"), "127.0.0.1",
             "bind normalizes ::1 (discovery URL cannot express IPv6)");
  CheckEqStr(http_guard::LoopbackBindHost("0.0.0.0"), "127.0.0.1", "bind forces loopback for 0.0.0.0");
  CheckEqStr(http_guard::LoopbackBindHost("::"), "127.0.0.1", "bind forces loopback for ::");
  CheckEqStr(http_guard::LoopbackBindHost("192.168.1.5"), "127.0.0.1", "bind forces loopback for LAN");
  CheckEqStr(http_guard::LoopbackBindHost(""), "127.0.0.1", "empty host defaults to loopback");

  // Host guard: only localhost / 127.0.0.0/8 with the actually bound port.
  Check(http_guard::IsAllowedHost("127.0.0.1:46111", 46111), "Host 127.0.0.1:port allowed");
  Check(http_guard::IsAllowedHost("127.31.5.7:46111", 46111), "Host 127/8:port allowed");
  Check(http_guard::IsAllowedHost("localhost:46111", 46111), "Host localhost:port allowed");
  Check(http_guard::IsAllowedHost("LOCALHOST:46111", 46111), "Host name is case-insensitive");
  Check(http_guard::IsAllowedHost("127.0.0.1", 80), "Host without port means port 80");
  Check(!http_guard::IsAllowedHost("127.0.0.1", 46111), "Host without port rejected on non-80");
  Check(!http_guard::IsAllowedHost("127.0.0.1:80", 46111), "Host default port rejected");
  Check(!http_guard::IsAllowedHost("127.0.0.1:46112", 46111), "Host wrong port rejected");
  Check(!http_guard::IsAllowedHost("evil.com:46111", 46111), "Host foreign name rejected");
  Check(!http_guard::IsAllowedHost("127.0.0.1.evil.example:46111", 46111),
        "Host 127. suffix spoof rejected");
  Check(!http_guard::IsAllowedHost("192.168.1.10:46111", 46111), "Host LAN address rejected");
  Check(!http_guard::IsAllowedHost("[::1]:46111", 46111), "Host IPv6 literal rejected");
  Check(!http_guard::IsAllowedHost("localhost:", 80), "Host empty port rejected");
  Check(!http_guard::IsAllowedHost("", 46111), "Host empty rejected");
  Check(!http_guard::IsAllowedHost("127.0.0.1:46111", 0), "Host rejected when port unknown");
}

// ---- live server (started through StartHttpApi, same code path as production) ----

// StartHttpApi/RegisterRoutes keep references to options/backend/settings for the
// lifetime of the server (main() owns them in production), so all three must be
// owned by an object that outlives the running server here too.
HttpApiOptions MakeOptions(const fs::path& tmp, int port) {
  HttpApiOptions options;
  options.host = "127.0.0.1";
  options.port = port;
  options.web_dist = (tmp / "no-web-dist").string();
  options.data_dir = tmp.string();
  return options;
}

struct RunningApi {
  Backend backend;
  HttpApiOptions options;
  SettingsStore settings;
  RunningApi(const fs::path& tmp, int port)
      : options(MakeOptions(tmp, port)), settings((tmp / "settings.json").string()) {}
};

bool StartForTest(RunningApi& api) {
  SetEnv("LLM_IME_SHARED_SECRET", "guard-test-secret");
  return StartHttpApi(api.backend, api.settings, api.options);
}

void LiveServerChecks(const fs::path& tmp) {
  RunningApi api(tmp, 46111);
  if (!StartForTest(api)) {
    Check(false, "StartHttpApi on a non-default port");
    return;
  }
  const int port = HttpApiPort();
  Check(port >= 46111 && port <= 46211, "bound within the requested port range");
  Check(HttpApiUrl().rfind("http://127.0.0.1:", 0) == 0, "url is loopback-only");

  httplib::Client cli("127.0.0.1", port);
  cli.set_connection_timeout(5);
  cli.set_read_timeout(5);
  const std::string local_origin = "http://127.0.0.1:" + std::to_string(port);

  // (a) foreign browser origin must be rejected before the route runs.
  {
    auto res = cli.Get("/api/context", {{"Origin", "https://evil.example"}});
    Check(static_cast<bool>(res), "foreign-origin GET /api/context answers");
    CheckStatus(res, 403, "foreign-origin GET /api/context -> 403");
  }
  {
    auto res = cli.Post("/api/settings", {{"Origin", "https://evil.example"}}, "{}",
                        "application/json");
    Check(static_cast<bool>(res), "foreign-origin POST /api/settings answers");
    CheckStatus(res, 403, "foreign-origin POST /api/settings -> 403");
  }

  // (b) non-browser client (no Origin header): served, with no CORS header.
  {
    auto res = cli.Get("/api/settings");
    Check(static_cast<bool>(res), "no-Origin GET /api/settings answers");
    if (res) {
      CheckStatus(res, 200, "no-Origin GET /api/settings -> 200");
      CheckEqStr(res->get_header_value("Access-Control-Allow-Origin"), "",
                 "no-Origin response carries no ACAO");
    }
  }

  // (b2) contextSlots is pinned to the engine's single sequence: 2 is rejected,
  //      1 is accepted and persisted.
  {
    auto res = cli.Post("/api/settings", "{\"contextSlots\":2}", "application/json");
    Check(static_cast<bool>(res), "POST /api/settings contextSlots=2 answers");
    CheckStatus(res, 400, "POST /api/settings contextSlots=2 -> 400");
  }
  {
    auto res = cli.Post("/api/settings", "{\"contextSlots\":1}", "application/json");
    Check(static_cast<bool>(res), "POST /api/settings contextSlots=1 answers");
    CheckStatus(res, 200, "POST /api/settings contextSlots=1 -> 200");
  }

  // (c) same-machine origin: served, ACAO echoes that exact origin (never *).
  {
    auto res = cli.Get("/api/settings", {{"Origin", local_origin}});
    Check(static_cast<bool>(res), "local-origin GET /api/settings answers");
    if (res) {
      CheckStatus(res, 200, "local-origin GET /api/settings -> 200");
      CheckEqStr(res->get_header_value("Access-Control-Allow-Origin"), local_origin,
                 "local origin is echoed in ACAO");
      CheckEqStr(res->get_header_value("Vary"), "Origin", "response varies on Origin");
    }
  }

  // (c2) DNS-rebinding guard: the Host header must name this loopback instance
  //      with the actually bound port, whatever the connection address was.
  {
    auto res = cli.Get("/api/settings", {{"Host", "evil.com:" + std::to_string(port)}});
    Check(static_cast<bool>(res), "foreign-Host GET answers");
    CheckStatus(res, 403, "foreign-Host GET -> 403");
    if (res) {
      CheckEqStr(res->get_header_value("Connection"), "close",
                 "rejected request asks to close the connection");
    }
  }
  {
    auto res = cli.Get("/api/settings", {{"Host", "127.0.0.1:" + std::to_string(port + 1)}});
    Check(static_cast<bool>(res), "wrong-port Host GET answers");
    CheckStatus(res, 403, "wrong-port Host GET -> 403");
  }
  {
    auto res = cli.Get("/api/settings", {{"Host", "127.0.0.1"}});
    Check(static_cast<bool>(res), "portless Host GET answers");
    CheckStatus(res, 403, "portless Host GET -> 403 (port is not 80)");
  }
  {
    auto res = cli.Get("/api/settings", {{"Host", "localhost:" + std::to_string(port)}});
    Check(static_cast<bool>(res), "localhost-Host GET answers");
    CheckStatus(res, 200, "localhost-Host GET -> 200");
  }
  {
    auto res = cli.Get("/api/settings", {{"Host", "LOCALHOST:" + std::to_string(port)}});
    Check(static_cast<bool>(res), "uppercase localhost-Host GET answers");
    CheckStatus(res, 200, "uppercase localhost-Host GET -> 200 (case-insensitive)");
  }

  // (d) preflight: foreign origin 403, local origin 204 + allowed methods/headers.
  {
    auto res = cli.Options("/api/settings", {{"Origin", "https://evil.example"}});
    Check(static_cast<bool>(res), "foreign-origin OPTIONS answers");
    CheckStatus(res, 403, "foreign-origin OPTIONS -> 403");
  }
  {
    auto res = cli.Options("/api/settings", {{"Origin", local_origin}});
    Check(static_cast<bool>(res), "local-origin OPTIONS answers");
    if (res) {
      CheckStatus(res, 204, "local-origin OPTIONS -> 204");
      CheckEqStr(res->get_header_value("Access-Control-Allow-Origin"), local_origin,
                 "local preflight echoes ACAO");
      Check(res->get_header_value("Access-Control-Allow-Methods").find("GET") != std::string::npos,
            "preflight allows GET");
      Check(res->get_header_value("Access-Control-Allow-Headers").find("Authorization") !=
                std::string::npos,
            "preflight allows Authorization");
    }
  }
  {
    auto res = cli.Options("/api/settings");
    Check(static_cast<bool>(res), "no-Origin OPTIONS answers");
    CheckStatus(res, 204, "no-Origin OPTIONS -> 204");
  }

  // No-Origin response must never advertise the old wildcard.
  {
    auto res = cli.Get("/api/status");
    Check(static_cast<bool>(res), "no-Origin GET /api/status answers");
    if (res) {
      CheckStatus(res, 200, "no-Origin GET /api/status -> 200");
      Check(res->get_header_value("Access-Control-Allow-Origin") != "*",
            "wildcard ACAO is gone");
    }
  }

  // (3) /api/ime/* shared-secret gate is unchanged: 401 without, 200 with bearer.
  {
    auto res = cli.Get("/api/ime/health");
    Check(static_cast<bool>(res), "GET /api/ime/health answers");
    CheckStatus(res, 401, "ime route without secret -> 401");
  }
  {
    auto res = cli.Get("/api/ime/health", {{"Authorization", "Bearer guard-test-secret"}});
    Check(static_cast<bool>(res), "GET /api/ime/health with bearer answers");
    CheckStatus(res, 200, "ime route with secret -> 200");
  }

  StopHttpApi();

  // (e) a non-loopback HOST option is rebound to 127.0.0.1: HttpApiUrl advertises
  //     loopback and the rebound instance serves there. The bind mapping itself
  //     (0.0.0.0 -> 127.0.0.1) is covered by the LoopbackBindHost checks above;
  //     this block only proves the started server uses that address. Starts a
  //     second instance after the first one was stopped (StartHttpApi keeps
  //     process-global state).
  {
    RunningApi wide(tmp, 46221);
    wide.options.host = "0.0.0.0";
    if (!StartForTest(wide)) {
      Check(false, "StartHttpApi with a 0.0.0.0 host option");
    } else {
      Check(HttpApiUrl().rfind("http://127.0.0.1:", 0) == 0,
            "0.0.0.0 HOST is rebound to 127.0.0.1");
      // Hit the instance once: httplib::Server::stop() only closes the listen
      // socket when the accept loop already set is_running_, so stopping right
      // after StartHttpApi can hang the join. A served request proves it runs.
      httplib::Client wide_cli("127.0.0.1", HttpApiPort());
      wide_cli.set_connection_timeout(1);
      wide_cli.set_read_timeout(1);
      bool answered = false;
      for (int attempt = 0; attempt < 100 && !answered; ++attempt) {
        answered = static_cast<bool>(wide_cli.Get("/api/settings"));
        if (!answered) std::this_thread::sleep_for(std::chrono::milliseconds(20));
      }
      Check(answered, "rebound instance serves on 127.0.0.1");
      StopHttpApi();
    }
  }

  UnsetEnv("LLM_IME_SHARED_SECRET");
}

}  // namespace

int main(int argc, char** argv) {
  // Manual verification mode: start the server on a non-default port and block
  // until the process is stopped (curl checks run from outside).
  if (argc >= 3 && std::string(argv[1]) == "--serve") {
    const int port = std::atoi(argv[2]);
    fs::path tmp = argc >= 4 ? fs::path(argv[3]) : fs::temp_directory_path() / "ime-http-guard";
    std::error_code ec;
    fs::create_directories(tmp, ec);
    RunningApi api(tmp, port);
    if (!StartForTest(api)) {
      std::printf("serve: StartHttpApi failed\n");
      return 2;
    }
    std::printf("serve: listening on %s\n", HttpApiUrl().c_str());
    std::fflush(stdout);
    for (;;) std::this_thread::sleep_for(std::chrono::seconds(1));
  }

  fs::path tmp = argc >= 2 ? fs::path(argv[1]) : fs::temp_directory_path();
  std::error_code ec;
  fs::remove_all(tmp / "http-guard-test", ec);
  fs::create_directories(tmp / "http-guard-test", ec);
  tmp /= "http-guard-test";

  GuardHelperChecks();
  LiveServerChecks(tmp);

  if (g_failures) {
    std::printf("http_api_guard_test: %d failure(s)\n", g_failures);
    return 1;
  }
  std::printf("http_api_guard_test: all checks passed\n");
  return 0;
}
