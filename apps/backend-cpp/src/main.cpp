#include <windows.h>

#include <chrono>
#include <cstdio>
#include <cstdlib>
#include <filesystem>
#include <fstream>
#include <string>

#include "backend.h"
#include "device.h"
#include "http_api.h"
#include "pipe_server.h"
#include "protocol.h"
#include "settings.h"

using namespace llm_ime;
namespace fs = std::filesystem;

namespace {

// Restart hand-off: the instance that spawned this process sets LLM_IME_WAIT_PID to its
// own pid. Wait (bounded) for it to exit before the port bind, pipe creation and discovery
// write, so an old and a new backend never serve at the same time. A pid that no longer
// exists is treated as already exited.
void WaitForPreviousInstance() {
  const char* raw = std::getenv("LLM_IME_WAIT_PID");
  if (raw == nullptr || raw[0] == '\0') return;
  const unsigned long pid = std::strtoul(raw, nullptr, 10);
  // One-shot: do not leak the request into anything this process starts later.
  SetEnvironmentVariableW(L"LLM_IME_WAIT_PID", nullptr);
  if (pid == 0 || pid == GetCurrentProcessId()) return;
  HANDLE previous = OpenProcess(SYNCHRONIZE, FALSE, static_cast<DWORD>(pid));
  if (previous == nullptr) {
    std::printf("restart: previous backend pid=%lu already exited\n", pid);
    std::fflush(stdout);
    return;
  }
  std::printf("restart: waiting up to 20s for previous backend pid=%lu to exit\n", pid);
  std::fflush(stdout);
  const DWORD result = WaitForSingleObject(previous, 20000);
  CloseHandle(previous);
  if (result == WAIT_TIMEOUT) {
    std::fprintf(stderr, "restart: previous backend pid=%lu still running; continuing\n", pid);
  }
}

std::string Env(const char* name, const std::string& fallback) {
  const char* v = std::getenv(name);
  return (v && v[0]) ? std::string(v) : fallback;
}

// Maps a canonical device preference from settings.json to the same DeviceKind the
// env-driven ResolveDevicePreference() (device.cpp) picks, including auto->iGPU.
// Keep in sync with device.cpp when a new preference is added.
DeviceKind DeviceKindFromPreference(const std::string& preference) {
  const std::string value = NormalizeDevicePreference(preference);
  if (value == "cpu") return DeviceKind::Cpu;
  if (value == "npu") return DeviceKind::Npu;
  if (value == "dgpu") return DeviceKind::DGpu;
  return DeviceKind::IGpu;  // auto / igpu
}

std::string ExeDir() {
  char buf[MAX_PATH];
  DWORD n = GetModuleFileNameA(nullptr, buf, MAX_PATH);
  if (n == 0 || n >= MAX_PATH) return {};
  return fs::path(buf).parent_path().string();
}

int EnvPort() {
  const int port = std::atoi(Env("PORT", Env("LLM_IME_PORT", "40001")).c_str());
  return (port >= 40001 && port <= 65535) ? port : 40001;
}

// Same contract as apps/server/runtime/paths.ts loadRuntimeEnv(): repo-root .env entries
// are applied only when the process environment does not already define them.
void LoadDotEnv(const fs::path& path) {
  std::ifstream in(path, std::ios::binary);
  if (!in) return;
  std::string line;
  bool first = true;
  while (std::getline(in, line)) {
    if (!line.empty() && line.back() == '\r') line.pop_back();
    if (first) {
      first = false;
      if (line.rfind("\xEF\xBB\xBF", 0) == 0) line = line.substr(3);
    }
    std::size_t a = 0;
    while (a < line.size() && (line[a] == ' ' || line[a] == '\t')) ++a;
    if (a == line.size() || line[a] == '#') continue;
    const std::size_t eq = line.find('=', a);
    if (eq == std::string::npos) continue;
    std::string key = line.substr(a, eq - a);
    while (!key.empty() && (key.back() == ' ' || key.back() == '\t')) key.pop_back();
    std::string value = line.substr(eq + 1);
    a = 0;
    while (a < value.size() && (value[a] == ' ' || value[a] == '\t')) ++a;
    value = value.substr(a);
    while (!value.empty() && (value.back() == ' ' || value.back() == '\t')) value.pop_back();
    if (value.size() >= 2 && (value.front() == '"' || value.front() == '\'') &&
        value.back() == value.front()) {
      value = value.substr(1, value.size() - 2);
    }
    if (key.empty()) continue;
    const char* existing = std::getenv(key.c_str());
    if (existing != nullptr) continue;
    _putenv_s(key.c_str(), value.c_str());
  }
}

}  // namespace

int main(int argc, char** argv) {
  WaitForPreviousInstance();
  // Defaults are derived from the executable location (apps/backend-cpp/build).
  fs::path exe_dir = ExeDir();
  fs::path repo = exe_dir.parent_path().parent_path().parent_path();
  fs::path deploy = repo.parent_path();
  LoadDotEnv(repo / ".env");
  std::string default_assets = (repo / "apps" / "server" / "assets").string();
  std::string default_model =
      (deploy / "models" / "MNN-Pocket-0.3B-GGUF" / "MNN-Pocket-0.3B-Instruct-Q4_1.gguf").string();

  std::string assets = Env("LLM_IME_ASSETS", default_assets);
  std::string pipe = Env("LLM_IME_PIPE", "\\\\.\\pipe\\llm_ime");
  if (argc >= 3) assets = argv[2];

  // Settings/data live in the per-session data dir the IME frontend exports, matching
  // apps/server/runtime/paths.ts (LLM_IME_DATA_DIR, else %LOCALAPPDATA%\llm-ime).
  std::string data_dir = Env("LLM_IME_DATA_DIR", "");
  if (data_dir.empty()) {
    const std::string local = Env("LOCALAPPDATA", "");
    data_dir = local.empty() ? (repo / ".local" / "llm-ime").string()
                             : (fs::path(local) / "llm-ime").string();
  }
  SettingsStore settings_store((fs::path(data_dir) / "settings.json").string());
  Settings settings = settings_store.snapshot();
  const std::string user_words_path =
      Env("LLM_IME_DYNAMIC_WORDS_PATH", (fs::path(data_dir) / "user-words.json").string());

  // Model precedence: argv[1] (dev override) > explicit env > settings.json
  // selection > packaged default. The saved ID resolves against the same catalog
  // dir the admin page enumerated (backend\model), and must stay a leaf name:
  // settings.json can be edited by hand, so reject separators/drive prefixes
  // before joining (the HTTP save/restart paths enforce the same rule).
  std::string model;
  if (argc >= 2 && argv[1][0] != '\0') {
    model = argv[1];
  } else {
    model = Env("LLM_IME_MODEL", "");
    if (model.empty()) model = Env("LLM_IME_MODEL_PATH", "");
    if (model.empty() && !settings.model.empty()) {
      if (settings.model.find_first_of("/\\:") != std::string::npos ||
          settings.model == "." || settings.model == "..") {
        std::fprintf(stderr,
                     "model: settings selection '%s' is not a plain model file name; using "
                     "default\n",
                     settings.model.c_str());
      } else {
        const std::string catalog_dir = ResolveModelCatalogDir();
        std::error_code model_ec;
        const std::string selected =
            catalog_dir.empty() ? std::string() : (fs::path(catalog_dir) / settings.model).string();
        if (!selected.empty() && fs::is_regular_file(selected, model_ec)) {
          model = selected;
        } else {
          std::fprintf(stderr, "model: settings selection '%s' not found in '%s'; using default\n",
                       settings.model.c_str(), catalog_dir.c_str());
        }
      }
    }
    if (model.empty()) model = default_model;
  }

  // Device precedence: explicit env (LLM_IME_DEVICE / LLM_IME_BACKEND) > settings.json
  // device > auto. ResolveDevicePreference() only reads the env, so the saved value is
  // mapped with the same rules here.
  const bool explicit_device = !Env("LLM_IME_DEVICE", Env("LLM_IME_BACKEND", "")).empty();
  // Select the device (sets GGML_OPENVINO_DEVICE) before llama_backend_init caches it.
  DeviceKind kind = explicit_device ? ResolveDevicePreference()
                                    : DeviceKindFromPreference(settings.device);
  DeviceInfo device = SelectDevice(kind);
  llama_backend_init();

  Backend backend;
  backend.set_user_words_path(user_words_path);
  // Context window and slots come from the settings snapshot (env LLM_IME_CTX /
  // LLM_IME_SLOTS as base, settings.json overriding); both apply on restart only.
  // The engine pins n_seq_max to 1, so context_slots is accepted but ineffective.
  if (!backend.init(model, device, assets,
                    static_cast<std::uint32_t>(settings.context_size), settings.context_slots)) {
    std::fprintf(stderr, "backend init failed\n");
    llama_backend_free();
    return 1;
  }
  backend.apply_settings(settings);

  // Install/first-run precompile: evaluate a token and one candidate set, which compiles the
  // OpenVINO prefill and decode graphs into the persistent cache, then exit.
  if (std::getenv("LLM_IME_PRECOMPILE") != nullptr &&
      std::string(std::getenv("LLM_IME_PRECOMPILE")) == "1") {
    const auto started = std::chrono::steady_clock::now();
    Request commit;
    commit.type = "commit";
    commit.text = "你好";
    commit.new_ = true;
    commit.learn = false;
    backend.dispatch(commit, false);
    Request candidates;
    candidates.type = "candidates";
    candidates.keys = "nihao";
    backend.dispatch(candidates, false);
    const auto elapsed = std::chrono::duration_cast<std::chrono::milliseconds>(
                             std::chrono::steady_clock::now() - started)
                             .count();
    std::printf("precompile: done in %lld ms\n", static_cast<long long>(elapsed));
    llama_backend_free();
    return 0;
  }

  HttpApiOptions http_options;
  http_options.port = EnvPort();
  http_options.host = Env("HOST", Env("LLM_IME_HOST", "127.0.0.1"));
  http_options.web_dist = Env("LLM_IME_WEB_DIST", (repo / "apps" / "web" / "dist").string());
  http_options.data_dir = data_dir;
  http_options.loaded_model_path = model;
  const bool http_started = StartHttpApi(backend, settings_store, http_options);
  if (!http_started) {
    std::fprintf(stderr, "http: admin API disabled (bind failed)\n");
  }

  // M21 cooperative cancel (R1): per-connection epoch binding. Each pipe
  // dispatch opens a DecodeCancelScope (cancellable only for candidates); the
  // scope's epoch is recorded into the connection state. A disconnect raises
  // the engine cancel epoch to THAT connection's served epoch, so a stale
  // connection's late disconnect cannot cancel the newer active request, and
  // HTTP/commit/trim/session dispatches (no scope) never see empty probs.
  PipeHandler handler = [&](const MsgValue& req, bool binary, PipeConnState& conn) {
    Request r = RequestFromMsg(req);
    // Outer scope: stamps the dispatch epoch + records it into the connection
    // state (cancel target) and MARKS pipe-candidates dispatches (R3: only an
    // outer pipe candidates scope lets Backend::complete_sentence's nested
    // scope arm the gate; HTTP / commit / trim / session stay uncancelled).
    DecodeCancelScope scope(r.type == "candidates");
    conn.served_epoch.store(scope.epoch());
    return backend.dispatch(r, binary);
  };
  // Publish runtime/server.json only after the pipe is listening (the HTTP port is already
  // bound): the frontend must never see a discovery file for a backend it cannot talk to.
  bool ok = RunPipeServer(pipe, handler, [http_started]() {
    if (http_started && !PublishDiscovery()) {
      std::fprintf(stderr, "http: discovery file not written\n");
    }
  },
                          [](const PipeConnState& conn) {
                            SetDecodeCancelEpoch(conn.served_epoch.load());
                          });
  StopHttpApi();
  llama_backend_free();
  return ok ? 0 : 1;
}
