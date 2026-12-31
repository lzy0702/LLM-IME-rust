#include "http_api.h"

#include <cstdlib>
#include <cstring>

#include "httplib.h"

#define WIN32_LEAN_AND_MEAN
#include <windows.h>

#include <algorithm>
#include <atomic>
#include <chrono>
#include <cmath>
#include <cstdio>
#include <filesystem>
#include <fstream>
#include <memory>
#include <mutex>
#include <sstream>
#include <string>
#include <thread>
#include <vector>

#include "backend.h"
#include "device.h"
#include "json.h"
#include "settings.h"
#include "utf8.h"

namespace llm_ime {
namespace {

namespace fs = std::filesystem;

struct ServerState {
  std::unique_ptr<httplib::Server> server;
  std::thread thread;
  std::atomic<int> port{0};
  std::string url;
  std::string instance_id;
  std::string discovery_path;
  std::string shared_secret;
  std::string data_dir;
  bool started = false;
};

ServerState g_state;
std::mutex g_lifecycle;

std::uint64_t NowMs() {
  using namespace std::chrono;
  return static_cast<std::uint64_t>(
      duration_cast<milliseconds>(system_clock::now().time_since_epoch()).count());
}

std::string Env(const char* name) {
  const char* v = std::getenv(name);
  return v ? std::string(v) : std::string();
}

std::string Trim(const std::string& s) {
  std::size_t a = 0, b = s.size();
  while (a < b && (s[a] == ' ' || s[a] == '\t' || s[a] == '\r' || s[a] == '\n')) ++a;
  while (b > a && (s[b - 1] == ' ' || s[b - 1] == '\t' || s[b - 1] == '\r' || s[b - 1] == '\n')) --b;
  return s.substr(a, b - a);
}

void SetJson(httplib::Response& res, const MsgValue& value, int status = 200) {
  res.status = status;
  res.set_content(SerializeJson(value), "application/json; charset=utf-8");
}

void SetError(httplib::Response& res, int status, const std::string& message) {
  MsgValue m = MsgValue::Map();
  m.members.emplace_back("error", MsgValue::String(message));
  SetJson(res, m, status);
}

const MsgValue* Field(const MsgValue& v, const char* name) { return v.Find(name); }

std::string FieldString(const MsgValue& v, const char* name) {
  const MsgValue* f = Field(v, name);
  return (f && f->type == MsgValue::Type::String) ? f->text : std::string();
}

bool FieldBool(const MsgValue& v, const char* name, bool fallback) {
  const MsgValue* f = Field(v, name);
  return (f && f->type == MsgValue::Type::Bool) ? f->boolean : fallback;
}

// Parses the request body; returns false and fills res on malformed JSON.
bool ParseBody(const httplib::Request& req, httplib::Response& res, MsgValue& out) {
  try {
    out = ParseJson(req.body);
  } catch (const std::exception&) {
    SetError(res, 400, "请求体不是合法的 JSON");
    return false;
  }
  if (out.type != MsgValue::Type::Map) {
    SetError(res, 400, "请求体必须是 JSON 对象");
    return false;
  }
  return true;
}

MsgValue DeviceMsg(const DeviceInfo& d) {
  MsgValue m = MsgValue::Map();
  m.members.emplace_back("kind", MsgValue::String(DeviceKindName(d.kind)));
  m.members.emplace_back("name", MsgValue::String(d.name));
  const char* backend = d.backend == DeviceBackend::OpenVino ? "openvino"
                        : d.backend == DeviceBackend::Cuda   ? "cuda"
                                                             : "cpu";
  m.members.emplace_back("backend", MsgValue::String(backend));
  m.members.emplace_back("available", MsgValue::Bool(d.available));
  if (!d.openvino_device.empty()) {
    m.members.emplace_back("openvinoDevice", MsgValue::String(d.openvino_device));
  }
  return m;
}

MsgValue DevicesMsg(const Backend& backend) {
  const DeviceInfo& active = backend.device();
  MsgValue arr = MsgValue::Array();
  {
    DeviceInfo cpu;
    cpu.kind = DeviceKind::Cpu;
    cpu.backend = DeviceBackend::Cpu;
    cpu.name = "CPU (ggml runtime ISA dispatch)";
    arr.items.push_back(DeviceMsg(cpu));
  }
  if (active.kind != DeviceKind::Cpu) arr.items.push_back(DeviceMsg(active));
#ifdef LLM_IME_ENABLE_OPENVINO
  if (active.kind != DeviceKind::IGpu) {
    DeviceInfo igpu;
    igpu.kind = DeviceKind::IGpu;
    igpu.backend = DeviceBackend::OpenVino;
    igpu.openvino_device = "GPU.0";
    igpu.name = "Intel Arc Graphics (iGPU, OpenVINO GPU.0)";
    // M26: report runtime truth — the 0.9.0 packages drop the NPU runtime and a
    // machine without the plugins must not offer igpu/npu as saveable choices.
    igpu.available = OpenVinoKindAvailable(DeviceKind::IGpu);
    arr.items.push_back(DeviceMsg(igpu));
  }
  if (active.kind != DeviceKind::Npu) {
    DeviceInfo npu;
    npu.kind = DeviceKind::Npu;
    npu.backend = DeviceBackend::OpenVino;
    npu.openvino_device = "NPU";
    npu.name = "Intel AI Boost (NPU, OpenVINO)";
    npu.available = OpenVinoKindAvailable(DeviceKind::Npu);
    arr.items.push_back(DeviceMsg(npu));
  }
#endif
#ifdef LLM_IME_ENABLE_CUDA
  if (active.kind != DeviceKind::DGpu && cuda_backend::IsAvailable()) {
    DeviceInfo dgpu;
    dgpu.kind = DeviceKind::DGpu;
    dgpu.backend = DeviceBackend::Cuda;
    dgpu.name = cuda_backend::DeviceName();
    arr.items.push_back(DeviceMsg(dgpu));
  }
#else
  (void)backend;
#endif
  return arr;
}

// ---- discovery (runtime/server.json, read by the IME frontend) ----

void WriteDiscovery() {
  if (g_state.discovery_path.empty()) return;
  MsgValue m = MsgValue::Map();
  m.members.emplace_back("url", MsgValue::String(g_state.url));
  m.members.emplace_back("host", MsgValue::String("127.0.0.1"));
  m.members.emplace_back("port", MsgValue::UInt(static_cast<std::uint64_t>(g_state.port.load())));
  m.members.emplace_back("pid", MsgValue::UInt(GetCurrentProcessId()));
  m.members.emplace_back("instanceId", MsgValue::String(g_state.instance_id));
  m.members.emplace_back("startedAt", MsgValue::UInt(NowMs()));
  try {
    const fs::path target(g_state.discovery_path);
    if (target.has_parent_path()) fs::create_directories(target.parent_path());
    const std::string tmp = g_state.discovery_path + ".tmp";
    {
      std::ofstream out(tmp, std::ios::binary | std::ios::trunc);
      if (!out) return;
      out << SerializeJson(m) << "\n";
    }
    std::error_code ec;
    fs::rename(tmp, target, ec);
  } catch (const std::exception& e) {
    std::fprintf(stderr, "http: cannot write discovery file: %s\n", e.what());
  }
}

void RemoveDiscoveryIfOwned() {
  if (g_state.discovery_path.empty() || g_state.instance_id.empty()) return;
  try {
    std::string content;
    {
      std::ifstream in(g_state.discovery_path, std::ios::binary);
      if (!in) return;
      std::stringstream buffer;
      buffer << in.rdbuf();
      content = buffer.str();
    }
    MsgValue v = ParseJson(content);
    const MsgValue* id = v.Find("instanceId");
    if (id && id->type == MsgValue::Type::String && id->text == g_state.instance_id) {
      std::error_code ec;
      fs::remove(g_state.discovery_path, ec);
    }
  } catch (const std::exception&) {
    // Unreadable discovery file: leave it alone (another instance may own it).
  }
}

// ---- backend launch config (runtime/backend-launch.txt lines from apps/ime) ----

struct LaunchConfig {
  bool ok = false;
  std::string script;
  std::string cwd;
  std::string pipe;
};

LaunchConfig ReadLaunchConfig(const std::string& data_dir) {
  LaunchConfig config;
  const fs::path path = fs::path(data_dir) / "runtime" / "backend-launch.txt";
  std::ifstream in(path, std::ios::binary);
  if (!in) return config;
  std::vector<std::string> lines;
  std::string line;
  while (std::getline(in, line)) {
    if (!line.empty() && line.back() == '\r') line.pop_back();
    lines.push_back(line);
  }
  if (lines.empty()) return config;
  config.script = Trim(lines[0]);
  if (config.script.rfind("\xEF\xBB\xBF", 0) == 0) config.script = config.script.substr(3);
  if (config.script.empty()) return config;
  config.cwd = lines.size() > 1 ? Trim(lines[1]) : std::string();
  config.pipe = lines.size() > 4 ? Trim(lines[4]) : std::string();
  std::error_code ec;
  config.ok = fs::exists(config.script, ec);
  return config;
}

struct DeviceEnvSync {
  bool written = false;
  bool changed = false;
  std::string path;
  std::string error;
};

DeviceEnvSync SyncEnvEntries(
    const std::string& data_dir,
    const std::vector<std::pair<std::string, std::string>>& entries) {
  DeviceEnvSync result;
  result.path = (fs::path(data_dir) / "backend-launch.env").string();
  try {
    fs::create_directories(data_dir);
    std::string existing;
    {
      std::ifstream in(result.path, std::ios::binary);
      if (in) {
        std::stringstream buffer;
        buffer << in.rdbuf();
        existing = buffer.str();
      }
    }
    const std::string content = MergeEnvFileLines(existing, entries);
    if (existing == content) return result;
    const std::string tmp = result.path + ".tmp";
    {
      std::ofstream out(tmp, std::ios::binary | std::ios::trunc);
      if (!out) {
        result.error = "无法写入临时文件：" + tmp;
        return result;
      }
      out << content;
    }
    std::error_code ec;
    fs::rename(tmp, result.path, ec);
    if (ec) {
      result.error = "无法替换文件：" + result.path + "（" + ec.message() + "）";
      return result;
    }
    result.written = true;
    result.changed = true;
  } catch (const std::exception& e) {
    result.error = e.what();
  }
  return result;
}

DeviceEnvSync SyncDeviceEnv(const std::string& data_dir, const std::string& device) {
  return SyncEnvEntries(data_dir, {{"LLM_IME_DEVICE", device}});
}

// LLM_IME_CTX / LLM_IME_SLOTS ride the same file; the backend reads them at startup, so
// a change only takes effect after a restart.
DeviceEnvSync SyncContextEnv(const std::string& data_dir, int context_size, int context_slots) {
  return SyncEnvEntries(data_dir, {{"LLM_IME_CTX", std::to_string(context_size)},
                                   {"LLM_IME_SLOTS", std::to_string(context_slots)}});
}

// M26: removes one KEY from the session backend-launch.env (the admin "clear model
// override" action), with the same write/error semantics as SyncEnvEntries.
DeviceEnvSync SyncEnvRemoval(const std::string& data_dir, const std::string& key) {
  DeviceEnvSync result;
  result.path = (fs::path(data_dir) / "backend-launch.env").string();
  try {
    fs::create_directories(data_dir);
    std::string existing;
    {
      std::ifstream in(result.path, std::ios::binary);
      if (in) {
        std::stringstream buffer;
        buffer << in.rdbuf();
        existing = buffer.str();
      }
    }
    const std::string content = RemoveEnvFileEntry(existing, key);
    if (existing == content) return result;
    const std::string tmp = result.path + ".tmp";
    {
      std::ofstream out(tmp, std::ios::binary | std::ios::trunc);
      if (!out) {
        result.error = "无法写入临时文件：" + tmp;
        return result;
      }
      out << content;
    }
    std::error_code ec;
    fs::rename(tmp, result.path, ec);
    if (ec) {
      result.error = "无法替换文件：" + result.path + "（" + ec.message() + "）";
      return result;
    }
    result.written = true;
    result.changed = true;
  } catch (const std::exception& e) {
    result.error = e.what();
  }
  return result;
}

// ---- M26 model catalog helpers ----

std::string ExeDir() {
  char buf[MAX_PATH] = {};
  const DWORD n = GetModuleFileNameA(nullptr, buf, MAX_PATH);
  if (n == 0 || n >= MAX_PATH) return {};
  return fs::path(buf).parent_path().string();
}

bool SamePathNoCase(const std::string& a, const std::string& b) {
  const fs::path na = fs::path(a).lexically_normal();
  const fs::path nb = fs::path(b).lexically_normal();
  return _stricmp(na.string().c_str(), nb.string().c_str()) == 0;
}

// The catalog ID of a model path: only when the normalized (case-insensitive) full
// path is exactly catalogDir\<id>, so an external file that merely shares the leaf
// name (the model-prep override) stays an override with id null.
std::string CatalogIdForPath(const ModelCatalog& catalog, const std::string& path) {
  if (path.empty() || catalog.dir.empty()) return {};
  for (const ModelCatalogEntry& entry : catalog.entries) {
    if (SamePathNoCase(path, (fs::path(catalog.dir) / entry.id).string())) return entry.id;
  }
  return {};
}

ModelCatalog LoadCatalog() {
  const std::string dir = ResolveModelCatalogDir();
  const std::string default_file =
      dir.empty() ? std::string()
                  : (fs::path(dir).parent_path() / "model-default.txt").string();
  return ScanModelCatalog(dir, default_file);
}

// The model this process loaded: the launcher-resolved env wins (packaged
// behavior), else the final path main.cpp resolved (argv[1] dev override,
// settings.json selection or packaged default) passed through HttpApiOptions.
std::string CurrentModelPath(const HttpApiOptions& options) {
  const std::string model = Env("LLM_IME_MODEL");
  if (!model.empty()) return model;
  const std::string path = Env("LLM_IME_MODEL_PATH");
  return path.empty() ? options.loaded_model_path : path;
}

struct NextModelResolution {
  std::string path;
  std::string source;  // session-env | package-env | model-default | none
};

// The model the NEXT launch will use, replicating the VBS order: the session env
// loads last and wins, then the package env, then the model-default.txt chain.
NextModelResolution ResolveNextModel(const ModelCatalog& catalog,
                                     const std::string& package_env_path,
                                     const std::string& session_env_path) {
  const std::string session_value = ReadEnvFileValue(session_env_path, "LLM_IME_MODEL");
  if (!session_value.empty()) return {session_value, "session-env"};
  const std::string package_value = ReadEnvFileValue(package_env_path, "LLM_IME_MODEL");
  if (!package_value.empty()) return {package_value, "package-env"};
  if (catalog.dir.empty()) return {{}, "none"};
  return {(fs::path(catalog.dir) / catalog.default_id).string(), "model-default"};
}

bool SpawnRestart(const LaunchConfig& config, const std::string& data_dir,
                  const std::string& pipe) {
  wchar_t system_root[MAX_PATH] = {};
  GetEnvironmentVariableW(L"SystemRoot", system_root, MAX_PATH);
  const std::wstring wscript = std::wstring(system_root) + L"\\System32\\wscript.exe";
  const std::wstring cmd = L"\"" + wscript + L"\" //B //Nologo \"" +
                           WideFromUtf8(config.script) + L"\"";
  const std::wstring cwd = WideFromUtf8(config.cwd);
  // The child inherits this environment block through wscript -> VBS (process env, both
  // start-backend-hidden.vbs copies) -> cmd/pwsh -> start.ps1 -> backend exe. The launcher
  // scripts only add/override entries, so LLM_IME_WAIT_PID survives and the new backend
  // waits for this process to exit before it binds the port and creates the pipe.
  const std::wstring wait_pid = std::to_wstring(GetCurrentProcessId());
  SetEnvironmentVariableW(L"LLM_IME_WAIT_PID", wait_pid.c_str());
  SetEnvironmentVariableW(L"LLM_IME_DATA_DIR", WideFromUtf8(data_dir).c_str());
  if (!pipe.empty()) SetEnvironmentVariableW(L"LLM_IME_PIPE", WideFromUtf8(pipe).c_str());
  STARTUPINFOW si{};
  si.cb = sizeof(si);
  PROCESS_INFORMATION pi{};
  const BOOL ok = CreateProcessW(nullptr, const_cast<wchar_t*>(cmd.c_str()), nullptr, nullptr,
                                 FALSE, CREATE_NO_WINDOW, nullptr,
                                 cwd.empty() ? nullptr : cwd.c_str(), &si, &pi);
  if (!ok) return false;
  CloseHandle(pi.hThread);
  CloseHandle(pi.hProcess);
  return true;
}

// ---- request helpers ----

Request CommitRequestFrom(const MsgValue& body, const std::string& session_id) {
  Request r;
  r.type = "commit";
  r.session_id = session_id;
  r.text = FieldString(body, "text");
  r.new_ = FieldBool(body, "new", true);
  r.update = FieldBool(body, "update", false);
  return r;
}

MsgValue CommitResponseFrom(const MsgValue& dispatched) {
  MsgValue out = MsgValue::Map();
  const MsgValue* message = dispatched.Find("message");
  const MsgValue* committed = dispatched.Find("committedText");
  out.members.emplace_back("message", message ? *message : MsgValue::String("文本提交成功"));
  out.members.emplace_back("committedText", committed ? *committed : MsgValue::Nil());
  return out;
}

bool RequireSessionField(const MsgValue& body, httplib::Response& res, std::string& session_id) {
  session_id = FieldString(body, "sessionId");
  if (session_id.empty()) {
    SetError(res, 400, "sessionId 必填");
    return false;
  }
  return true;
}

std::uint64_t SessionTtlMs() {
  const std::string raw = Env("LLM_IME_SESSION_TTL_MS").empty() ? Env("LIME_SESSION_TTL_MS")
                                                                : Env("LLM_IME_SESSION_TTL_MS");
  const double value = raw.empty() ? 15.0 * 60.0 * 1000.0 : std::atof(raw.c_str());
  return value > 0 ? static_cast<std::uint64_t>(value) : 15u * 60u * 1000u;
}

bool IsIntegerValue(const MsgValue& v) {
  if (v.type == MsgValue::Type::UInt || v.type == MsgValue::Type::Int) return true;
  return v.type == MsgValue::Type::Double && std::floor(v.double_value) == v.double_value;
}

double NumericValue(const MsgValue& v) {
  if (v.type == MsgValue::Type::UInt) return static_cast<double>(v.unsigned_value);
  if (v.type == MsgValue::Type::Int) return static_cast<double>(v.signed_value);
  return v.double_value;
}

bool IsOneOf(const MsgValue& v, std::initializer_list<const char*> allowed) {
  if (v.type != MsgValue::Type::String) return false;
  for (const char* candidate : allowed) {
    if (v.text == candidate) return true;
  }
  return false;
}

// Mirrors the zod schema in apps/server/main.ts: wrong types or out-of-range values are a
// 400 instead of a silently ignored patch.
bool ValidateSettingsPatch(const MsgValue& patch, std::string& error) {
  for (const char* name :
       {"fuzzy", "jianpin", "autoCorrect", "shuangpin", "camelCaseEnglish"}) {
    const MsgValue* field = patch.Find(name);
    if (field != nullptr && field->type != MsgValue::Type::Bool) {
      error = std::string(name) + " 必须是布尔值";
      return false;
    }
  }
  const MsgValue* charset = patch.Find("charset");
  if (charset != nullptr && !IsOneOf(*charset, {"off", "simplified", "traditional"})) {
    error = "charset 必须是 off/simplified/traditional";
    return false;
  }
  const MsgValue* punct = patch.Find("punctStyle");
  if (punct != nullptr && !IsOneOf(*punct, {"full", "half", "auto"})) {
    error = "punctStyle 必须是 full/half/auto";
    return false;
  }
  const MsgValue* page_size = patch.Find("pageSize");
  if (page_size != nullptr) {
    if (!IsIntegerValue(*page_size) || NumericValue(*page_size) < 1 ||
        NumericValue(*page_size) > 9) {
      error = "pageSize 必须是 1–9 的整数";
      return false;
    }
  }
  const MsgValue* font_size = patch.Find("fontSize");
  if (font_size != nullptr) {
    if (!IsIntegerValue(*font_size) || NumericValue(*font_size) < 8 ||
        NumericValue(*font_size) > 32) {
      error = "fontSize 必须是 8–32 的整数";
      return false;
    }
  }
  const MsgValue* context_size = patch.Find("contextSize");
  if (context_size != nullptr) {
    if (!IsIntegerValue(*context_size) || NumericValue(*context_size) < 1024 ||
        NumericValue(*context_size) > 8192) {
      error = "contextSize 必须是 1024–8192 的整数";
      return false;
    }
  }
  const MsgValue* context_slots = patch.Find("contextSlots");
  if (context_slots != nullptr) {
    if (!IsIntegerValue(*context_slots) || NumericValue(*context_slots) < 1 ||
        NumericValue(*context_slots) > 8) {
      error = "contextSlots 必须是 1–8 的整数";
      return false;
    }
    // The engine is single-sequence (n_seq_max pinned to 1): accepting 2-8 would
    // persist a value that can never take effect.
    if (NumericValue(*context_slots) != 1) {
      error = "contextSlots 当前固定为 1：引擎为单序列实现，多槽暂不生效";
      return false;
    }
  }
  const MsgValue* device = patch.Find("device");
  if (device != nullptr && !IsOneOf(*device, {"auto", "cpu", "igpu", "npu", "dgpu"})) {
    error = "device 必须是 auto/cpu/igpu/npu/dgpu";
    return false;
  }
  const MsgValue* model = patch.Find("model");
  if (model != nullptr && model->type != MsgValue::Type::String) {
    error = "model 必须是字符串（模型目录中的文件名；空串 = 清除覆盖、用包默认）";
    return false;
  }
  const MsgValue* page_keys = patch.Find("pageKeys");
  if (page_keys != nullptr) {
    if (page_keys->type != MsgValue::Type::Map) {
      error = "pageKeys 必须是对象";
      return false;
    }
    for (const char* name : {"commaPeriod", "minusEqual", "brackets", "pageUpDown"}) {
      const MsgValue* field = page_keys->Find(name);
      if (field != nullptr && field->type != MsgValue::Type::Bool) {
        error = std::string("pageKeys.") + name + " 必须是布尔值";
        return false;
      }
    }
  }
  return true;
}

MsgValue SettingsStateMsg(SettingsStore& settings_store, const HttpApiOptions& options) {
  MsgValue body = MsgValue::Map();
  body.members.emplace_back("settings", settings_store.snapshot_msg());
  body.members.emplace_back(
      "deviceEnvPath",
      MsgValue::String((fs::path(options.data_dir) / "backend-launch.env").string()));
  const LaunchConfig config = ReadLaunchConfig(options.data_dir);
  body.members.emplace_back("restartScriptPath",
                            config.ok ? MsgValue::String(config.script) : MsgValue::Nil());
  return body;
}

void RegisterRoutes(httplib::Server& svr, Backend& backend, SettingsStore& settings_store,
                    const HttpApiOptions& options) {
  svr.Get("/api/status", [&](const httplib::Request&, httplib::Response& res) {
    MsgValue body = backend.status();
    body.members.emplace_back("port", MsgValue::UInt(static_cast<std::uint64_t>(g_state.port.load())));
    body.members.emplace_back("url", MsgValue::String(g_state.url));
    body.members.emplace_back("pid", MsgValue::UInt(GetCurrentProcessId()));
    body.members.emplace_back("instanceId", MsgValue::String(g_state.instance_id));
    body.members.emplace_back("device", DeviceMsg(backend.device()));
    SetJson(res, body);
  });

  svr.Get("/api/devices", [&](const httplib::Request&, httplib::Response& res) {
    SetJson(res, DevicesMsg(backend));
  });

  svr.Get("/api/settings", [&](const httplib::Request&, httplib::Response& res) {
    SetJson(res, SettingsStateMsg(settings_store, options));
  });

  // M26 model enumeration for the admin page: catalog scan (IDs only, no arbitrary
  // paths), the model this process loaded, and what the next launch will resolve to
  // through the launcher env chain.
  svr.Get("/api/models", [&](const httplib::Request&, httplib::Response& res) {
    const ModelCatalog catalog = LoadCatalog();
    const std::string exe_dir = ExeDir();
    const std::string package_env =
        exe_dir.empty() ? std::string()
                        : (fs::path(exe_dir) / "backend-launch.env").string();
    const std::string session_env =
        (fs::path(options.data_dir) / "backend-launch.env").string();
    const std::string current_path = CurrentModelPath(options);
    const std::string current_id = CatalogIdForPath(catalog, current_path);

    MsgValue body = MsgValue::Map();
    body.members.emplace_back(
        "catalogDir", catalog.dir.empty() ? MsgValue::Nil() : MsgValue::String(catalog.dir));
    MsgValue models = MsgValue::Array();
    for (const ModelCatalogEntry& entry : catalog.entries) {
      MsgValue entry_msg = MsgValue::Map();
      entry_msg.members.emplace_back("id", MsgValue::String(entry.id));
      entry_msg.members.emplace_back("name", MsgValue::String(entry.name));
      entry_msg.members.emplace_back("sizeBytes", MsgValue::UInt(entry.size_bytes));
      entry_msg.members.emplace_back("isDefault", MsgValue::Bool(entry.is_default));
      entry_msg.members.emplace_back("current",
                                     MsgValue::Bool(!current_id.empty() && current_id == entry.id));
      models.items.push_back(std::move(entry_msg));
    }
    body.members.emplace_back("models", std::move(models));
    body.members.emplace_back("defaultId",
                              catalog.default_id.empty() ? MsgValue::Nil()
                                                         : MsgValue::String(catalog.default_id));
    MsgValue current = MsgValue::Map();
    current.members.emplace_back(
        "path", current_path.empty() ? MsgValue::Nil() : MsgValue::String(current_path));
    current.members.emplace_back(
        "id", current_id.empty() ? MsgValue::Nil() : MsgValue::String(current_id));
    body.members.emplace_back("current", std::move(current));
    const NextModelResolution next = ResolveNextModel(catalog, package_env, session_env);
    const std::string next_id = CatalogIdForPath(catalog, next.path);
    MsgValue next_msg = MsgValue::Map();
    next_msg.members.emplace_back(
        "path", next.path.empty() ? MsgValue::Nil() : MsgValue::String(next.path));
    next_msg.members.emplace_back(
        "id", next_id.empty() ? MsgValue::Nil() : MsgValue::String(next_id));
    next_msg.members.emplace_back("source", MsgValue::String(next.source));
    body.members.emplace_back("next", std::move(next_msg));
    body.members.emplace_back("sessionEnvPath", MsgValue::String(session_env));
    body.members.emplace_back("packageEnvPath", MsgValue::String(package_env));
    if (!catalog.error.empty()) {
      body.members.emplace_back("error", MsgValue::String(catalog.error));
    }
    SetJson(res, body);
  });

  svr.Post("/api/settings", [&](const httplib::Request& req, httplib::Response& res) {
    MsgValue patch;
    if (!ParseBody(req, res, patch)) return;
    std::string validation_error;
    if (!ValidateSettingsPatch(patch, validation_error)) {
      SetError(res, 400, validation_error);
      return;
    }
    const bool has_device = patch.Find("device") != nullptr;
    const bool has_context = patch.Find("contextSize") != nullptr ||
                             patch.Find("contextSlots") != nullptr;
    const bool has_model = patch.Find("model") != nullptr;
    // M26: the saved model must be an enumerated catalog ID (membership check also
    // blocks traversal / arbitrary paths); validate before anything is written so a
    // bad ID leaves settings.json and the env mirror untouched.
    ModelCatalog model_catalog;
    if (has_model && !FieldString(patch, "model").empty()) {
      model_catalog = LoadCatalog();
      const std::string wanted = FieldString(patch, "model");
      if (!IsModelId(model_catalog, wanted)) {
        std::string message = "model 必须是模型目录中的文件名";
        if (!model_catalog.error.empty()) {
          message += "：" + model_catalog.error;
        } else {
          message += "（可用：";
          for (std::size_t i = 0; i < model_catalog.entries.size(); ++i) {
            if (i) message += "、";
            message += model_catalog.entries[i].id;
          }
          message += "）";
        }
        SetError(res, 400, message);
        return;
      }
    }
    const Settings applied = settings_store.apply(patch);
    backend.apply_settings(applied);

    MsgValue body = SettingsStateMsg(settings_store, options);
    if (has_device) {
      const DeviceEnvSync sync = SyncDeviceEnv(options.data_dir, applied.device);
      const bool pending = applied.device != "auto" &&
                           applied.device != DeviceKindName(backend.device().kind);
      MsgValue device_sync = MsgValue::Map();
      device_sync.members.emplace_back(
          "path", sync.path.empty() ? MsgValue::Nil() : MsgValue::String(sync.path));
      device_sync.members.emplace_back("written", MsgValue::Bool(sync.written));
      device_sync.members.emplace_back("changed", MsgValue::Bool(sync.changed));
      device_sync.members.emplace_back("restartRequired",
                                       MsgValue::Bool(sync.changed || pending));
      if (!sync.error.empty()) {
        device_sync.members.emplace_back("error", MsgValue::String(sync.error));
      }
      body.members.emplace_back("deviceSync", std::move(device_sync));
    }
    if (has_context) {
      // The engine pins n_seq_max to 1 (single-sequence implementation), so mirror
      // and compare the effective value: a legacy slots value >1 is ineffective and
      // must not keep "restart required" stuck forever.
      constexpr int kEffectiveSlots = 1;
      const DeviceEnvSync sync =
          SyncContextEnv(options.data_dir, applied.context_size, kEffectiveSlots);
      // The engine reads n_ctx / n_seq_max at startup only: any difference from the
      // running values means the change needs a restart.
      const bool pending = applied.context_size != static_cast<int>(backend.context_size()) ||
                           kEffectiveSlots != static_cast<int>(backend.context_slots());
      MsgValue context_sync = MsgValue::Map();
      context_sync.members.emplace_back(
          "path", sync.path.empty() ? MsgValue::Nil() : MsgValue::String(sync.path));
      context_sync.members.emplace_back("written", MsgValue::Bool(sync.written));
      context_sync.members.emplace_back("changed", MsgValue::Bool(sync.changed));
      context_sync.members.emplace_back("restartRequired",
                                        MsgValue::Bool(sync.changed || pending));
      if (!sync.error.empty()) {
        context_sync.members.emplace_back("error", MsgValue::String(sync.error));
      }
      body.members.emplace_back("contextSync", std::move(context_sync));
    }
    if (has_model) {
      // Mirror the selection into the session env (the VBS loads it last, so the
      // next launch picks it up). Empty = clear: drop the LLM_IME_MODEL line so the
      // launcher default chain (model-default.txt) applies again.
      const std::string wanted = applied.model;
      DeviceEnvSync sync;
      if (wanted.empty()) {
        sync = SyncEnvRemoval(options.data_dir, "LLM_IME_MODEL");
      } else {
        sync = SyncEnvEntries(options.data_dir, {{"LLM_IME_MODEL",
                                                  (fs::path(model_catalog.dir) / wanted).string()}});
      }
      const std::string current_path = CurrentModelPath(options);
      const std::string exe_dir = ExeDir();
      const NextModelResolution next = ResolveNextModel(
          LoadCatalog(),
          exe_dir.empty() ? std::string() : (fs::path(exe_dir) / "backend-launch.env").string(),
          sync.path);
      const bool restart_required = sync.changed || !SamePathNoCase(next.path, current_path);
      MsgValue model_sync = MsgValue::Map();
      model_sync.members.emplace_back("path", MsgValue::String(sync.path));
      model_sync.members.emplace_back("written", MsgValue::Bool(sync.written));
      model_sync.members.emplace_back("changed", MsgValue::Bool(sync.changed));
      model_sync.members.emplace_back("cleared", MsgValue::Bool(wanted.empty()));
      model_sync.members.emplace_back("restartRequired", MsgValue::Bool(restart_required));
      if (!sync.error.empty()) {
        model_sync.members.emplace_back("error", MsgValue::String(sync.error));
      }
      body.members.emplace_back("modelSync", std::move(model_sync));
    }
    SetJson(res, body);
  });

  svr.Post("/api/backend/restart", [&](const httplib::Request&, httplib::Response& res) {
    const LaunchConfig config = ReadLaunchConfig(options.data_dir);
    if (!config.ok) {
      SetError(res, 409,
               "未找到后端启动配置（runtime/backend-launch.txt）或启动脚本不存在，无法自动重启；"
               "请手动重启后端服务");
      return;
    }
    const Settings restart_settings = settings_store.snapshot();
    SyncDeviceEnv(options.data_dir, restart_settings.device);
    // Slots are pinned to 1 by the engine; mirror the effective value.
    SyncContextEnv(options.data_dir, restart_settings.context_size, 1);
    // M26: mirror the saved model selection (idempotent). An empty selection leaves
    // any existing launcher override untouched — the admin clear action removes the
    // line explicitly — and an ID that vanished from the catalog is skipped with a
    // warning so the successor still starts on the launcher default.
    if (!restart_settings.model.empty()) {
      const ModelCatalog catalog = LoadCatalog();
      if (IsModelId(catalog, restart_settings.model)) {
        SyncEnvEntries(options.data_dir,
                       {{"LLM_IME_MODEL",
                         (fs::path(catalog.dir) / restart_settings.model).string()}});
      } else {
        std::fprintf(stderr,
                     "restart: settings model '%s' not in catalog (%s); keeping launcher model\n",
                     restart_settings.model.c_str(), catalog.dir.c_str());
      }
    }
    const std::string pipe = Env("LLM_IME_PIPE").empty() ? config.pipe : Env("LLM_IME_PIPE");
    if (!SpawnRestart(config, options.data_dir, pipe)) {
      SetError(res, 500, "无法启动后端启动脚本：" + config.script);
      return;
    }
    MsgValue body = MsgValue::Map();
    body.members.emplace_back("restarting", MsgValue::Bool(true));
    body.members.emplace_back("scriptPath", MsgValue::String(config.script));
    body.members.emplace_back("message", MsgValue::String("后端正在按启动配置重启，请稍候刷新状态"));
    SetJson(res, body);
    // SpawnRestart handed this pid to the new backend (LLM_IME_WAIT_PID); let the response
    // flush, then exit so the child proceeds to bind the port and create the pipe.
    std::thread([]() {
      std::this_thread::sleep_for(std::chrono::milliseconds(500));
      RemoveDiscoveryIfOwned();
      ExitProcess(0);
    }).detach();
  });

  // Graceful shutdown for scripts/quit-for-update.ps1. spawn=0 exits without relaunching;
  // the default relaunches through runtime/backend-launch.txt when it is available.
  svr.Post("/api/quit-for-update", [&](const httplib::Request& req, httplib::Response& res) {
    const std::string spawn = req.get_param_value("spawn");
    const bool respawn = spawn.empty() || (spawn != "0" && spawn != "false");
    bool relaunched = false;
    if (respawn) {
      const LaunchConfig config = ReadLaunchConfig(options.data_dir);
      if (config.ok) {
        const std::string pipe =
            Env("LLM_IME_PIPE").empty() ? config.pipe : Env("LLM_IME_PIPE");
        relaunched = SpawnRestart(config, options.data_dir, pipe);
      }
    }
    MsgValue body = MsgValue::Map();
    body.members.emplace_back("quitting", MsgValue::Bool(true));
    body.members.emplace_back("spawn", MsgValue::Bool(respawn));
    body.members.emplace_back("relaunched", MsgValue::Bool(relaunched));
    SetJson(res, body);
    std::thread([]() {
      std::this_thread::sleep_for(std::chrono::milliseconds(500));
      RemoveDiscoveryIfOwned();
      ExitProcess(0);
    }).detach();
  });

  svr.Post("/api/candidates", [&](const httplib::Request& req, httplib::Response& res) {
    MsgValue body;
    if (!ParseBody(req, res, body)) return;
    SetJson(res, backend.candidates_full("", FieldString(body, "keys")));
  });

  svr.Post("/api/commit", [&](const httplib::Request& req, httplib::Response& res) {
    MsgValue body;
    if (!ParseBody(req, res, body)) return;
    if (FieldString(body, "text").empty()) {
      SetError(res, 400, "未提供文本内容");
      return;
    }
    const Request request = CommitRequestFrom(body, "");
    SetJson(res, CommitResponseFrom(backend.dispatch(request, false)));
  });

  svr.Get("/api/userdata", [&](const httplib::Request&, httplib::Response& res) {
    SetJson(res, backend.user_data());
  });

  svr.Get("/api/context", [&](const httplib::Request&, httplib::Response& res) {
    SetJson(res, backend.context_snapshot());
  });

  svr.Get("/api/inputlog", [&](const httplib::Request&, httplib::Response& res) {
    SetJson(res, backend.input_log());
  });

  svr.Post("/api/learntext", [&](const httplib::Request& req, httplib::Response& res) {
    MsgValue body;
    if (!ParseBody(req, res, body)) return;
    Request request;
    request.type = "commit";
    request.text = FieldString(body, "text");
    request.new_ = true;
    request.update = true;
    backend.dispatch(request, false);
    MsgValue out = MsgValue::Map();
    out.members.emplace_back("message", MsgValue::String("文本提交成功"));
    SetJson(res, out);
  });

  svr.Post("/api/ime/session", [&](const httplib::Request& req, httplib::Response& res) {
    MsgValue body;
    if (!ParseBody(req, res, body)) return;
    const std::string session_id = FieldString(body, "sessionId");
    const SessionSwitch session = backend.activate_session(session_id);
    MsgValue out = MsgValue::Map();
    out.members.emplace_back("sessionId", MsgValue::String(session.id));
    out.members.emplace_back("created", MsgValue::Bool(session.created));
    out.members.emplace_back("expiresAt", MsgValue::Nil());
    SetJson(res, out);
  });

  svr.Post("/api/ime/warmup", [&](const httplib::Request& req, httplib::Response& res) {
    MsgValue body;
    if (!ParseBody(req, res, body)) return;
    const std::string session_id = FieldString(body, "sessionId");
    const std::uint64_t started = NowMs();
    const SessionSwitch session = backend.activate_session(session_id);
    MsgValue out = MsgValue::Map();
    out.members.emplace_back("sessionId", MsgValue::String(session.id));
    out.members.emplace_back("created", MsgValue::Bool(session.created));
    out.members.emplace_back("activated", MsgValue::Bool(session.activated));
    out.members.emplace_back("restoredFromSnapshot",
                             MsgValue::Bool(session.from_snapshot));
    out.members.emplace_back("tookMs", MsgValue::Double(session.took_ms));
    out.members.emplace_back("totalMs", MsgValue::Double(static_cast<double>(NowMs() - started)));
    out.members.emplace_back("activeSessionId",
                             MsgValue::String(backend.active_session_id()));
    out.members.emplace_back("sessionCount",
                             MsgValue::UInt(static_cast<std::uint64_t>(backend.session_count())));
    out.members.emplace_back("expiresAt", MsgValue::Nil());
    SetJson(res, out);
  });

  svr.Post("/api/ime/candidates", [&](const httplib::Request& req, httplib::Response& res) {
    MsgValue body;
    if (!ParseBody(req, res, body)) return;
    std::string session_id;
    if (!RequireSessionField(body, res, session_id)) return;
    SetJson(res, backend.candidates_full(session_id, FieldString(body, "keys")));
  });

  svr.Post("/api/ime/commit", [&](const httplib::Request& req, httplib::Response& res) {
    MsgValue body;
    if (!ParseBody(req, res, body)) return;
    std::string session_id;
    if (!RequireSessionField(body, res, session_id)) return;
    if (FieldString(body, "text").empty()) {
      SetError(res, 400, "未提供文本内容");
      return;
    }
    SetJson(res, CommitResponseFrom(backend.dispatch(CommitRequestFrom(body, session_id), false)));
  });

  svr.Post("/api/ime/reset", [&](const httplib::Request& req, httplib::Response& res) {
    MsgValue body;
    if (!ParseBody(req, res, body)) return;
    std::string session_id;
    if (!RequireSessionField(body, res, session_id)) return;
    Request request;
    request.type = "reset";
    request.session_id = session_id;
    backend.dispatch(request, false);
    MsgValue out = MsgValue::Map();
    out.members.emplace_back("message", MsgValue::String("输入会话已重置"));
    SetJson(res, out);
  });

  svr.Get("/api/ime/health", [&](const httplib::Request&, httplib::Response& res) {
    MsgValue out = MsgValue::Map();
    out.members.emplace_back("status", MsgValue::String("ok"));
    out.members.emplace_back("activeSessionId", MsgValue::String(backend.active_session_id()));
    out.members.emplace_back("sessionCount",
                             MsgValue::UInt(static_cast<std::uint64_t>(backend.session_count())));
    out.members.emplace_back("sessionTtlMs", MsgValue::UInt(SessionTtlMs()));
    SetJson(res, out);
  });

  // Static admin page: assets from web/dist, index.html as the SPA fallback.
  const fs::path assets = fs::path(options.web_dist) / "assets";
  std::error_code ec;
  if (fs::is_directory(assets, ec)) {
    svr.set_mount_point("/assets", assets.string());
  }
  svr.Get(R"(/.*)", [&](const httplib::Request&, httplib::Response& res) {
    const fs::path index = fs::path(options.web_dist) / "index.html";
    std::ifstream in(index, std::ios::binary);
    if (!in) {
      res.status = 503;
      res.set_content("Web UI not built. Run `pnpm --filter web build` in llm-ime first.",
                      "text/plain; charset=utf-8");
      return;
    }
    std::stringstream buffer;
    buffer << in.rdbuf();
    res.set_content(buffer.str(), "text/html; charset=utf-8");
  });
}

}  // namespace

std::string ResolveModelCatalogDir() {
  const std::string env = Trim(Env("LLM_IME_MODEL_DIR"));
  if (!env.empty()) return env;
  const std::string exe_dir = ExeDir();
  if (exe_dir.empty()) return {};
  const fs::path candidate = fs::path(exe_dir) / "model";
  std::error_code ec;
  if (fs::is_directory(candidate, ec)) return candidate.string();
  return {};
}

ModelCatalog ScanModelCatalog(const std::string& model_dir, const std::string& default_file) {
  ModelCatalog catalog;
  catalog.dir = model_dir;
  if (model_dir.empty()) {
    catalog.error =
        "未解析到模型目录（设置 LLM_IME_MODEL_DIR，或确认 backend\\model 与后端可执行文件同包）";
    return catalog;
  }
  std::error_code ec;
  if (!fs::is_directory(model_dir, ec)) {
    catalog.error = "模型目录不存在：" + model_dir;
    return catalog;
  }
  for (fs::directory_iterator it(model_dir, ec), end; !ec && it != end; it.increment(ec)) {
    if (ec) break;
    const fs::path path = it->path();
    std::error_code fec;
    if (!it->is_regular_file(fec) || fec) continue;
    const std::string ext = path.extension().string();
    if (ext != ".gguf" && ext != ".GGUF") continue;
    ModelCatalogEntry entry;
    entry.id = path.filename().string();
    entry.name = entry.id.substr(0, entry.id.size() - ext.size());
    entry.size_bytes = it->file_size(fec);
    catalog.entries.push_back(std::move(entry));
  }
  std::sort(catalog.entries.begin(), catalog.entries.end(),
            [](const ModelCatalogEntry& a, const ModelCatalogEntry& b) { return a.id < b.id; });
  // Package default: the model-default.txt leaf (VBS Trim + CR/LF/Tab strip). When
  // the file is absent or names a model that is not in this package, the first
  // enumerated model (sorted by ID) is the default - a cpm5-only package has no
  // MNN file at all. Only an empty catalog keeps the historical 0.8.0 MNN name.
  std::string default_name;
  {
    std::ifstream in(default_file, std::ios::binary);
    if (in) {
      std::stringstream buffer;
      buffer << in.rdbuf();
      default_name = Trim(buffer.str());
      default_name.erase(std::remove(default_name.begin(), default_name.end(), '\r'),
                         default_name.end());
      default_name.erase(std::remove(default_name.begin(), default_name.end(), '\n'),
                         default_name.end());
      default_name.erase(std::remove(default_name.begin(), default_name.end(), '\t'),
                         default_name.end());
    }
  }
  std::error_code exc;
  const bool named_exists =
      !default_name.empty() && fs::is_regular_file(fs::path(model_dir) / default_name, exc);
  if (default_name.empty() || !named_exists) {
    default_name = catalog.entries.empty() ? "MNN-Pocket-0.3B-Instruct-Q4_1.gguf"
                                           : catalog.entries.front().id;
  }
  catalog.default_id = default_name;
  for (ModelCatalogEntry& entry : catalog.entries) {
    entry.is_default = _stricmp(entry.id.c_str(), default_name.c_str()) == 0;
  }
  if (catalog.entries.empty()) {
    catalog.error = "模型目录中未发现 .gguf 模型：" + model_dir;
  }
  return catalog;
}

bool IsModelId(const ModelCatalog& catalog, const std::string& id) {
  if (id.empty()) return false;
  if (id.find_first_of("/\\:") != std::string::npos) return false;
  for (const ModelCatalogEntry& entry : catalog.entries) {
    if (entry.id == id) return true;
  }
  return false;
}

// ---- P1 loopback + same-origin guard (http_guard, see http_api.h) ----

namespace http_guard {

namespace {

// True for a dotted IPv4 literal: exactly four decimal octets 0..255. Rejects
// look-alikes such as "127.evil.example" or "127.1.2.3.4".
bool IsIpv4Literal(const std::string& s) {
  int octets = 0;
  std::size_t i = 0;
  while (i < s.size()) {
    int value = 0, digits = 0;
    while (i < s.size() && s[i] >= '0' && s[i] <= '9') {
      value = value * 10 + (s[i] - '0');
      if (value > 255 || ++digits > 3) return false;
      ++i;
    }
    if (digits == 0) return false;
    if (++octets == 4) return i == s.size();
    if (i >= s.size() || s[i] != '.') return false;
    ++i;
  }
  return false;
}

}  // namespace

bool IsLoopbackAddress(const std::string& addr) {
  if (addr == "::1") return true;
  const std::string v4 = addr.rfind("::ffff:", 0) == 0 ? addr.substr(7) : addr;
  return v4.rfind("127.", 0) == 0 && IsIpv4Literal(v4);
}

bool IsLocalOrigin(const std::string& origin) {
  // Browsers lowercase the scheme and host of the Origin header, so the exact
  // prefixes cover http://127.0.0.1:<port> and http://localhost:<port>.
  // Uppercase schemes and origin forms without a port are rejected on purpose:
  // real browsers never send them, so failing closed costs nothing.
  return origin.rfind("http://127.0.0.1:", 0) == 0 ||
         origin.rfind("http://localhost:", 0) == 0;
}

bool IsAllowedHost(const std::string& host_header, int port) {
  if (port <= 0 || port > 65535) return false;
  // IPv6 literals ([::1]:port) are not supported: the server binds IPv4
  // loopback only, and discovery/IsLocalOrigin cannot express them yet.
  if (host_header.empty() || host_header[0] == '[') return false;
  const std::size_t colon = host_header.rfind(':');
  const std::string name = colon == std::string::npos ? host_header
                                                     : host_header.substr(0, colon);
  int host_port = 80;  // no port means the HTTP default
  if (colon != std::string::npos) {
    const std::string port_text = host_header.substr(colon + 1);
    if (port_text.empty()) return false;
    int value = 0;
    for (const char c : port_text) {
      if (c < '0' || c > '9') return false;
      value = value * 10 + (c - '0');
      if (value > 65535) return false;
    }
    host_port = value;
  }
  if (host_port != port) return false;
  std::string lower = name;
  for (char& c : lower) {
    if (c >= 'A' && c <= 'Z') c = static_cast<char>(c - 'A' + 'a');
  }
  if (lower == "localhost") return true;
  return lower.rfind("127.", 0) == 0 && IsIpv4Literal(lower);
}

std::string LoopbackBindHost(const std::string& requested) {
  // ::1 is normalized too: the discovery URL would be http://::1:port, which is
  // not a valid URL (IPv6 needs brackets) and the frontend WinHTTP cannot parse.
  if (requested == "localhost") return requested;
  if (requested.rfind("127.", 0) == 0 && IsIpv4Literal(requested)) return requested;
  return "127.0.0.1";
}

}  // namespace http_guard

bool StartHttpApi(Backend& backend, SettingsStore& settings_store,
                  const HttpApiOptions& options) {
  std::lock_guard<std::mutex> guard(g_lifecycle);
  if (g_state.started) return true;

  g_state.data_dir = options.data_dir;
  g_state.discovery_path = (fs::path(options.data_dir) / "runtime" / "server.json").string();
  g_state.instance_id = std::to_string(GetCurrentProcessId()) + "-" + std::to_string(NowMs());
  g_state.shared_secret = Trim(Env("LLM_IME_SHARED_SECRET"));
  if (g_state.shared_secret.empty()) g_state.shared_secret = Trim(Env("LIME_SHARED_SECRET"));

  auto configure = [](httplib::Server& server) {
    // No Access-Control-Allow-Origin default header: a wildcard would let any
    // web page read the admin responses. The pre-routing handler below echoes
    // only loopback origins; requests without an Origin header (the IME
    // frontend WinHTTP, curl, pwsh) get no CORS header at all and are served
    // as before. The OPTIONS route is handled there too, so a foreign origin
    // never reaches it.
    server.set_pre_routing_handler(
        [](const httplib::Request& req, httplib::Response& res) {
          // Every response depends on Origin (the ACAO echo below), including
          // the no-CORS ones, so caches must key on it.
          res.set_header("Vary", "Origin");
          // Rejections happen before read_content(), so a kept-alive connection
          // would parse the leftover request body as the next request line.
          // Mark the response close; the server itself is capped to one request
          // per connection (set_keep_alive_max_count below).
          auto reject = [&res](int status, const std::string& message) {
            res.set_header("Connection", "close");
            SetError(res, status, message);
            return httplib::Server::HandlerResponse::Handled;
          };
          // 1) Connection layer: only loopback peers may talk to the admin API,
          //    even if the socket were ever bound wider than 127.0.0.1.
          if (!http_guard::IsLoopbackAddress(req.remote_addr)) {
            return reject(403, "forbidden: loopback clients only");
          }
          // 2) Host guard (DNS rebinding): a page on evil.com rebound to
          //    127.0.0.1 still sends Host: evil.com, and same-origin GETs carry
          //    no Origin at all, so the Origin check alone would let it read
          //    /api/context, /api/userdata, /api/settings, /api/inputlog.
          //    The port is the one actually bound (g_state.port is set before
          //    listen starts, so a request can never observe 0).
          if (!http_guard::IsAllowedHost(req.get_header_value("Host"), g_state.port.load())) {
            return reject(403, "forbidden: unexpected Host header");
          }
          // 3) Browser cross-site guard (not authentication): a page on another
          //    origin must not read /api/context, /api/userdata or call
          //    /api/quit-for-update. No Origin header means a non-browser
          //    client, which stays unrestricted by this check.
          const std::string origin = req.get_header_value("Origin");
          if (!origin.empty()) {
            if (!http_guard::IsLocalOrigin(origin)) {
              return reject(403, "forbidden: cross-site origin");
            }
            res.set_header("Access-Control-Allow-Origin", origin);
          }
          // 4) Preflight: local origins (and non-browser clients) get 204 + the
          //    allowed methods/headers; foreign origins returned 403 above.
          if (req.method == "OPTIONS") {
            res.status = 204;
            res.set_header("Access-Control-Allow-Methods", "GET, POST, OPTIONS");
            res.set_header("Access-Control-Allow-Headers", "Content-Type, Authorization");
            return httplib::Server::HandlerResponse::Handled;
          }
          // 5) /api/ime/* shared-secret gate (unchanged, P1 is not auth).
          if (req.path.rfind("/api/ime/", 0) != 0) {
            return httplib::Server::HandlerResponse::Unhandled;
          }
          if (g_state.shared_secret.empty()) return httplib::Server::HandlerResponse::Unhandled;
          if (req.get_header_value("Authorization") == "Bearer " + g_state.shared_secret) {
            return httplib::Server::HandlerResponse::Unhandled;
          }
          return reject(401, "IME 接口未授权");
        });
    // One request per connection: cpp-httplib's server keep-alive loop only
    // honours the *request* Connection header, so the Connection: close set on
    // rejected responses would not stop it from parsing a leftover body as the
    // next request. The admin API is loopback-only, so reconnecting is free.
    server.set_keep_alive_max_count(1);
    server.set_logger([](const httplib::Request&, const httplib::Response&) {});
  };

  // Loopback-only bind: HOST / LLM_IME_HOST may not widen the admin API beyond
  // 127.0.0.1 (0.0.0.0, ::, a LAN address all normalize to 127.0.0.1).
  const std::string bind_host = http_guard::LoopbackBindHost(options.host);
  if (bind_host != options.host) {
    std::fprintf(stderr, "http: host '%s' is not loopback; binding %s instead\n",
                 options.host.c_str(), bind_host.c_str());
  }

  // The port is bound exclusively (SO_EXCLUSIVEADDRUSE), and cpp-httplib decommissions a
  // Server after one failed bind, so the scan over the next 100 ports needs a fresh
  // instance per candidate; reusing one decommissioned server would fail every attempt.
  std::unique_ptr<httplib::Server> server;
  int port = options.port > 0 ? options.port : 40001;
  const int last_port = std::min(port + 100, 65535);
  for (; port <= last_port; ++port) {
    auto candidate = std::make_unique<httplib::Server>();
    configure(*candidate);
    if (candidate->bind_to_port(bind_host, port)) {
      server = std::move(candidate);
      break;
    }
  }
  if (!server) {
    std::fprintf(stderr, "http: no free port in [%d, %d] on %s\n", options.port, last_port,
                 bind_host.c_str());
    return false;
  }

  RegisterRoutes(*server, backend, settings_store, options);

  g_state.port = port;
  g_state.url = "http://" + bind_host + ":" + std::to_string(port);
  g_state.server = std::move(server);
  std::printf("http: %s (admin page; discovery %s once the pipe is up)\n", g_state.url.c_str(),
              g_state.discovery_path.c_str());
  std::fflush(stdout);

  g_state.thread = std::thread([]() { g_state.server->listen_after_bind(); });
  g_state.started = true;
  return true;
}

bool PublishDiscovery() {
  std::lock_guard<std::mutex> guard(g_lifecycle);
  if (!g_state.started) return false;
  WriteDiscovery();
  return true;
}

void StopHttpApi() {
  std::lock_guard<std::mutex> guard(g_lifecycle);
  if (!g_state.started) return;
  g_state.server->stop();
  if (g_state.thread.joinable()) g_state.thread.join();
  RemoveDiscoveryIfOwned();
  g_state.started = false;
}

int HttpApiPort() { return g_state.port.load(); }

std::string HttpApiUrl() { return g_state.url; }

}  // namespace llm_ime