#pragma once

#include <cstdint>
#include <string>
#include <vector>

namespace llm_ime {

class Backend;
class SettingsStore;

struct HttpApiOptions {
  std::string host = "127.0.0.1";
  int port = 40001;
  std::string web_dist;  // apps/web/dist (static admin page)
  std::string data_dir;  // settings.json / runtime / backend-launch.env
  // Final model path main.cpp resolved (argv/env/settings/default); used for the
  // "current model" view when the launcher env does not name it.
  std::string loaded_model_path;
};

// ---- M26 admin model selection ----

// One packaged model: id is the leaf file name under the model dir (the stable ID
// the admin page saves), name is the display name (id without extension).
struct ModelCatalogEntry {
  std::string id;
  std::string name;
  std::uint64_t size_bytes = 0;
  bool is_default = false;  // matches the package default (model-default.txt resolution)
};

struct ModelCatalog {
  std::string dir;    // resolved model dir ("" when unresolved)
  std::string error;  // non-empty when the dir is missing or holds no models
  std::vector<ModelCatalogEntry> entries;
  std::string default_id;  // package default model ID (VBS fallback included)
};

// Model dir resolution: LLM_IME_MODEL_DIR env, else <exe dir>\model (the packaged
// backend\model layout). "" when neither exists.
std::string ResolveModelCatalogDir();

// Scans model_dir for *.gguf (sorted by ID) and resolves the package default from
// default_file (backend\model-default.txt): the trimmed leaf name when the named
// file exists, else the first catalog entry (an empty catalog keeps the 0.8.0 MNN
// name). error is set (entries may be empty) when the dir is missing/empty.
ModelCatalog ScanModelCatalog(const std::string& model_dir, const std::string& default_file);

// True when id is a non-empty catalog member without path characters (blocks
// traversal and arbitrary paths; the save endpoint only ever accepts these IDs).
bool IsModelId(const ModelCatalog& catalog, const std::string& id);

// ---- P1: loopback-only + same-origin guard (no auth by design) ----
// The admin API carries no authentication, so it is restricted to loopback peers
// and same-origin browser callers. These helpers are pure so the guard can be
// unit-tested (test/http_api_guard_test.cpp).
namespace http_guard {

// True for a loopback peer address: 127.0.0.0/8, ::1, or ::ffff:127.0.0.0/8.
// Anything else (LAN address, "127."-prefixed hostname) is not loopback.
bool IsLoopbackAddress(const std::string& addr);

// True for a browser Origin allowed to call the API: it must start with
// "http://127.0.0.1:" or "http://localhost:" (a local admin page over http).
// Requests without an Origin header (IME frontend WinHTTP, curl, pwsh) are not
// browser cross-site callers and never reach this check.
bool IsLocalOrigin(const std::string& origin);

// True for a Host header that names this loopback instance: "localhost" or a
// 127.0.0.0/8 IPv4 literal (case-insensitive), with the port the server actually
// bound. A missing port means the HTTP default 80, so it is rejected for any
// other port. This is the DNS-rebinding guard: a page on evil.com keeps
// Host: evil.com even after its DNS entry is rebound to 127.0.0.1, and
// same-origin GETs carry no Origin header. IPv6 literals ("[::1]:port") are
// rejected: the server only binds IPv4 loopback (see LoopbackBindHost).
bool IsAllowedHost(const std::string& host_header, int port);

// The host the HTTP server may bind to: the requested host when it is loopback
// IPv4 (127.0.0.0/8) or localhost, otherwise 127.0.0.1 — never 0.0.0.0 or a LAN
// address, whatever HOST / LLM_IME_HOST says. IPv6 is not fully supported yet:
// ::1 is normalized to 127.0.0.1 because http://::1:port is not a valid URL for
// the IME frontend's WinHTTP client (IPv6 needs brackets, which the discovery
// URL and IsLocalOrigin do not handle). IsLoopbackAddress still accepts ::1
// peers so the connection-layer check stays correct if IPv6 is bound later.
std::string LoopbackBindHost(const std::string& requested);

}  // namespace http_guard

// Starts the admin/web HTTP API on a background thread. The runtime/server.json discovery
// file is NOT written here: the caller publishes it with PublishDiscovery() once the named
// pipe is listening too, so the frontend never reads a half-ready backend. Returns false
// when no port could be bound.
bool StartHttpApi(Backend& backend, SettingsStore& settings, const HttpApiOptions& options);

// Writes runtime/server.json (url/host/port/pid/instanceId) for the running instance.
// Returns false when the HTTP API is not started (nothing is published then).
bool PublishDiscovery();

// Stops the HTTP server (used by tests; the production process exits instead).
void StopHttpApi();

int HttpApiPort();
std::string HttpApiUrl();

}  // namespace llm_ime