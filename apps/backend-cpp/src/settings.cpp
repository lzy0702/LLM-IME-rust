#include "settings.h"

#include <windows.h>

#include <algorithm>
#include <atomic>
#include <cctype>
#include <cstdio>
#include <cstdlib>
#include <filesystem>
#include <fstream>
#include <limits>
#include <sstream>
#include <utility>

#include "json.h"

namespace llm_ime {
namespace {

std::string Env(const char* name) {
  const char* v = std::getenv(name);
  return v ? std::string(v) : std::string();
}

std::string Lower(std::string s) {
  std::transform(s.begin(), s.end(), s.begin(),
                 [](unsigned char c) { return static_cast<char>(std::tolower(c)); });
  return s;
}

// Accept booleans as JSON booleans; the reference server also accepts only real booleans.
const MsgValue* FindField(const MsgValue& v, const char* name) { return v.Find(name); }

bool ReadBool(const MsgValue& v, const char* name, bool fallback) {
  const MsgValue* f = FindField(v, name);
  if (f == nullptr) return fallback;
  if (f->type == MsgValue::Type::Bool) return f->boolean;
  if (f->type == MsgValue::Type::UInt) return f->unsigned_value != 0;
  if (f->type == MsgValue::Type::String) {
    const std::string s = Lower(f->text);
    return s == "1" || s == "true";
  }
  return fallback;
}

std::string ReadString(const MsgValue& v, const char* name, const std::string& fallback) {
  const MsgValue* f = FindField(v, name);
  if (f == nullptr || f->type != MsgValue::Type::String || f->text.empty()) return fallback;
  return f->text;
}

int ReadInt(const MsgValue& v, const char* name, int fallback) {
  const MsgValue* f = FindField(v, name);
  if (f == nullptr) return fallback;
  if (f->type == MsgValue::Type::UInt) return static_cast<int>(f->unsigned_value);
  if (f->type == MsgValue::Type::Int) return static_cast<int>(f->signed_value);
  if (f->type == MsgValue::Type::Double) return static_cast<int>(f->double_value);
  return fallback;
}

// Clamp in the 64-bit domain before narrowing to int: static_cast<int>(4294967296)
// wraps to 0, which would clamp a too-large value to the lower bound (review R1 P2).
// Out-of-range values beyond int64 saturate first so the comparison stays correct.
bool Numeric64(const MsgValue& v, const char* name, std::int64_t* out) {
  const MsgValue* f = FindField(v, name);
  if (f == nullptr) return false;
  constexpr std::int64_t kMax = std::numeric_limits<std::int64_t>::max();
  constexpr std::int64_t kMin = std::numeric_limits<std::int64_t>::min();
  if (f->type == MsgValue::Type::UInt) {
    *out = f->unsigned_value > static_cast<std::uint64_t>(kMax)
               ? kMax
               : static_cast<std::int64_t>(f->unsigned_value);
    return true;
  }
  if (f->type == MsgValue::Type::Int) {
    *out = f->signed_value;
    return true;
  }
  if (f->type == MsgValue::Type::Double) {
    if (f->double_value >= static_cast<double>(kMax)) {
      *out = kMax;
    } else if (f->double_value <= static_cast<double>(kMin)) {
      *out = kMin;
    } else {
      *out = static_cast<std::int64_t>(f->double_value);
    }
    return true;
  }
  return false;
}

int Clamp64(std::int64_t value, int lo, int hi) {
  if (value < lo) return lo;
  if (value > hi) return hi;
  return static_cast<int>(value);
}

std::string ReadDevice(const MsgValue& v, const std::string& fallback) {
  const MsgValue* f = FindField(v, "device");
  if (f == nullptr || f->type != MsgValue::Type::String) return fallback;
  const std::string device = NormalizeDevicePreference(f->text);
  return device.empty() ? fallback : device;
}

// M26: unlike ReadDevice/ReadString an empty string is a valid value here — it means
// "package default" (the admin clear action), so only the type guards the fallback.
std::string ReadModel(const MsgValue& v, const std::string& fallback) {
  const MsgValue* f = FindField(v, "model");
  if (f == nullptr || f->type != MsgValue::Type::String) return fallback;
  return f->text;
}

// Splits .env-style content into lines (trailing \r stripped) and records the file's
// EOL style and trailing-newline convention; shared by merge/remove so all three keep
// byte-identical conventions (M14 merge, M26 remove).
std::vector<std::string> ParseEnvLines(const std::string& content, bool* crlf,
                                       bool* ends_with_newline) {
  *crlf = content.find("\r\n") != std::string::npos;
  *ends_with_newline = !content.empty() && content.back() == '\n';
  std::vector<std::string> lines;
  std::stringstream in(content);
  std::string line;
  while (std::getline(in, line)) {
    if (!line.empty() && line.back() == '\r') line.pop_back();
    lines.push_back(line);
  }
  return lines;
}

bool EnvBool(const char* name, bool fallback) {
  const char* v = std::getenv(name);
  if (v == nullptr) return fallback;
  const std::string s = Lower(v);
  return s == "1" || s == "true";
}

// Initial settings: process environment (the launcher exports the user's choices), then
// settings.json overrides them. Matches apps/server/runtime/settings.ts precedence.
Settings EnvDefaults() {
  Settings s;
  s.fuzzy = EnvBool("LLM_IME_FUZZY", s.fuzzy);
  s.jianpin = EnvBool("LLM_IME_JIANPIN", s.jianpin);
  s.auto_correct = EnvBool("LLM_IME_AUTO_CORRECT", s.auto_correct);
  s.shuangpin = EnvBool("LLM_IME_SHUANGPIN", s.shuangpin);
  s.camel_case_english = EnvBool("LLM_IME_CAMEL_CASE_ENGLISH", s.camel_case_english);
  const std::string charset = Lower(Env("LLM_IME_CHARSET"));
  if (charset == "off" || charset == "simplified" || charset == "traditional") {
    s.charset = charset;
  }
  const std::string punct = Lower(Env("LLM_IME_PUNCT_STYLE"));
  if (punct == "full" || punct == "half" || punct == "auto") s.punct_style = punct;
  const std::string page_size = Env("LLM_IME_PAGE_SIZE");
  if (!page_size.empty()) s.page_size = std::clamp(std::atoi(page_size.c_str()), 1, 9);
  const std::string font_size = Env("LLM_IME_FONT_SIZE");
  if (!font_size.empty()) s.font_size = std::clamp(std::atoi(font_size.c_str()), 8, 32);
  std::string device = NormalizeDevicePreference(Env("LLM_IME_DEVICE"));
  if (device.empty()) device = NormalizeDevicePreference(Env("LLM_IME_BACKEND"));
  if (!device.empty()) s.device = device;
  const std::string ctx = Env("LLM_IME_CTX");
  const std::string ctx_legacy = Env("LLM_IME_CONTEXT_SIZE");
  const std::string ctx_raw = ctx.empty() ? ctx_legacy : ctx;
  if (!ctx_raw.empty()) s.context_size = std::clamp(std::atoi(ctx_raw.c_str()), 1024, 8192);
  const std::string slots = Env("LLM_IME_SLOTS");
  if (!slots.empty()) s.context_slots = std::clamp(std::atoi(slots.c_str()), 1, 8);
  return s;
}

std::string ReadCharset(const MsgValue& v, const std::string& fallback) {
  const std::string mode = Lower(ReadString(v, "charset", ""));
  if (mode == "off" || mode == "simplified" || mode == "traditional") return mode;
  return fallback;
}

std::string ReadPunctStyle(const MsgValue& v, const std::string& fallback) {
  const std::string style = Lower(ReadString(v, "punctStyle", ""));
  if (style == "full" || style == "half" || style == "auto") return style;
  return fallback;
}

void ReadPageKeys(const MsgValue& v, PageKeySettings& keys) {
  const MsgValue* obj = FindField(v, "pageKeys");
  if (obj == nullptr || obj->type != MsgValue::Type::Map) return;
  keys.comma_period = ReadBool(*obj, "commaPeriod", keys.comma_period);
  keys.minus_equal = ReadBool(*obj, "minusEqual", keys.minus_equal);
  keys.brackets = ReadBool(*obj, "brackets", keys.brackets);
  keys.page_up_down = ReadBool(*obj, "pageUpDown", keys.page_up_down);
}

}  // namespace

std::string DefaultSettingsPath() {
  const std::string data_dir = Env("LLM_IME_DATA_DIR");
  if (!data_dir.empty()) return (std::filesystem::path(data_dir) / "settings.json").string();
  const std::string local = Env("LOCALAPPDATA");
  if (!local.empty()) return (std::filesystem::path(local) / "llm-ime" / "settings.json").string();
  return "settings.json";
}

Settings LoadSettings(const std::string& path) {
  Settings settings = EnvDefaults();
  std::ifstream in(path, std::ios::binary);
  if (!in) return settings;
  std::stringstream buffer;
  buffer << in.rdbuf();
  try {
    MsgValue v = ParseJson(buffer.str());
    if (v.type != MsgValue::Type::Map) return settings;
    settings.fuzzy = ReadBool(v, "fuzzy", settings.fuzzy);
    settings.jianpin = ReadBool(v, "jianpin", settings.jianpin);
    settings.auto_correct = ReadBool(v, "autoCorrect", settings.auto_correct);
    settings.shuangpin = ReadBool(v, "shuangpin", settings.shuangpin);
    settings.camel_case_english = ReadBool(v, "camelCaseEnglish", settings.camel_case_english);
    settings.charset = ReadCharset(v, settings.charset);
    settings.punct_style = ReadPunctStyle(v, settings.punct_style);
    settings.page_size = std::clamp(ReadInt(v, "pageSize", settings.page_size), 1, 9);
    settings.font_size = std::clamp(ReadInt(v, "fontSize", settings.font_size), 8, 32);
    std::int64_t context_value;
    if (Numeric64(v, "contextSize", &context_value)) {
      settings.context_size = Clamp64(context_value, 1024, 8192);
    }
    if (Numeric64(v, "contextSlots", &context_value)) {
      settings.context_slots = Clamp64(context_value, 1, 8);
    }
    settings.device = ReadDevice(v, settings.device);
    settings.model = ReadModel(v, settings.model);
    ReadPageKeys(v, settings.page_keys);
  } catch (const std::exception& e) {
    std::fprintf(stderr, "settings: %s is not valid JSON (%s); using defaults\n", path.c_str(),
                 e.what());
  }
  return settings;
}

bool SaveSettings(const std::string& path, const Settings& settings) {
  try {
    const std::filesystem::path target(path);
    if (target.has_parent_path()) std::filesystem::create_directories(target.parent_path());
    const std::string body = SerializeJson(SettingsToMsg(settings)) + "\n";
    const std::string tmp = path + ".tmp";
    {
      std::ofstream out(tmp, std::ios::binary | std::ios::trunc);
      if (!out) return false;
      out << body;
    }
    std::error_code ec;
    std::filesystem::rename(tmp, target, ec);
    if (ec) {
      std::fprintf(stderr, "settings: cannot replace %s: %s\n", path.c_str(), ec.message().c_str());
      return false;
    }
    return true;
  } catch (const std::exception& e) {
    std::fprintf(stderr, "settings: save failed: %s\n", e.what());
    return false;
  }
}

void ApplySettingsPatch(Settings& settings, const MsgValue& patch) {
  if (patch.type != MsgValue::Type::Map) return;
  settings.fuzzy = ReadBool(patch, "fuzzy", settings.fuzzy);
  settings.jianpin = ReadBool(patch, "jianpin", settings.jianpin);
  settings.auto_correct = ReadBool(patch, "autoCorrect", settings.auto_correct);
  settings.shuangpin = ReadBool(patch, "shuangpin", settings.shuangpin);
  settings.camel_case_english = ReadBool(patch, "camelCaseEnglish", settings.camel_case_english);
  settings.charset = ReadCharset(patch, settings.charset);
  settings.punct_style = ReadPunctStyle(patch, settings.punct_style);
  if (patch.Find("pageSize") != nullptr) {
    settings.page_size = std::clamp(ReadInt(patch, "pageSize", settings.page_size), 1, 9);
  }
  if (patch.Find("fontSize") != nullptr) {
    settings.font_size = std::clamp(ReadInt(patch, "fontSize", settings.font_size), 8, 32);
  }
  std::int64_t context_value;
  if (Numeric64(patch, "contextSize", &context_value)) {
    settings.context_size = Clamp64(context_value, 1024, 8192);
  }
  if (Numeric64(patch, "contextSlots", &context_value)) {
    settings.context_slots = Clamp64(context_value, 1, 8);
  }
  settings.device = ReadDevice(patch, settings.device);
  settings.model = ReadModel(patch, settings.model);
  ReadPageKeys(patch, settings.page_keys);
}

MsgValue SettingsToMsg(const Settings& settings) {
  MsgValue m = MsgValue::Map();
  m.members.emplace_back("fuzzy", MsgValue::Bool(settings.fuzzy));
  m.members.emplace_back("jianpin", MsgValue::Bool(settings.jianpin));
  m.members.emplace_back("autoCorrect", MsgValue::Bool(settings.auto_correct));
  m.members.emplace_back("shuangpin", MsgValue::Bool(settings.shuangpin));
  m.members.emplace_back("camelCaseEnglish", MsgValue::Bool(settings.camel_case_english));
  m.members.emplace_back("charset", MsgValue::String(settings.charset));
  m.members.emplace_back("punctStyle", MsgValue::String(settings.punct_style));
  m.members.emplace_back("pageSize", MsgValue::UInt(static_cast<std::uint64_t>(settings.page_size)));
  m.members.emplace_back("fontSize", MsgValue::UInt(static_cast<std::uint64_t>(settings.font_size)));
  MsgValue keys = MsgValue::Map();
  keys.members.emplace_back("commaPeriod", MsgValue::Bool(settings.page_keys.comma_period));
  keys.members.emplace_back("minusEqual", MsgValue::Bool(settings.page_keys.minus_equal));
  keys.members.emplace_back("brackets", MsgValue::Bool(settings.page_keys.brackets));
  keys.members.emplace_back("pageUpDown", MsgValue::Bool(settings.page_keys.page_up_down));
  m.members.emplace_back("pageKeys", std::move(keys));
  m.members.emplace_back("device", MsgValue::String(settings.device));
  m.members.emplace_back("model", MsgValue::String(settings.model));
  m.members.emplace_back("contextSize",
                         MsgValue::UInt(static_cast<std::uint64_t>(settings.context_size)));
  m.members.emplace_back("contextSlots",
                         MsgValue::UInt(static_cast<std::uint64_t>(settings.context_slots)));
  return m;
}

std::string MergeEnvFileLines(const std::string& content,
                              const std::vector<std::pair<std::string, std::string>>& entries) {
  bool crlf = false;
  bool ends_with_newline = false;
  std::vector<std::string> lines = ParseEnvLines(content, &crlf, &ends_with_newline);
  const std::string eol = crlf ? "\r\n" : "\n";
  for (const auto& entry : entries) {
    bool replaced = false;
    std::vector<std::string> merged_lines;
    merged_lines.reserve(lines.size() + 1);
    for (const auto& line : lines) {
      std::size_t i = 0;
      while (i < line.size() && (line[i] == ' ' || line[i] == '\t')) ++i;
      if (line.compare(i, entry.first.size(), entry.first) == 0) {
        std::size_t j = i + entry.first.size();
        while (j < line.size() && (line[j] == ' ' || line[j] == '\t')) ++j;
        if (j < line.size() && line[j] == '=') {
          // Keep a single entry (the first position), replacing the value.
          if (!replaced) {
            merged_lines.push_back(entry.first + "=" + entry.second);
            replaced = true;
          }
          continue;
        }
      }
      merged_lines.push_back(line);
    }
    if (!replaced) merged_lines.push_back(entry.first + "=" + entry.second);
    lines = std::move(merged_lines);
  }
  std::string out;
  for (std::size_t i = 0; i < lines.size(); ++i) {
    if (i) out += eol;
    out += lines[i];
  }
  if (ends_with_newline || content.empty()) out += eol;
  return out;
}

std::string ReadEnvFileValue(const std::string& path, const std::string& key) {
  std::ifstream in(path, std::ios::binary);
  if (!in) return {};
  std::string found;
  std::string line;
  bool first = true;
  while (std::getline(in, line)) {
    if (!line.empty() && line.back() == '\r') line.pop_back();
    if (first) {
      first = false;
      if (line.rfind("\xEF\xBB\xBF", 0) == 0) line = line.substr(3);
    }
    // VBS LoadEnvFile: Trim the line, then Split(line, "=", 2) — the key is NOT
    // trimmed around '=' and the value keeps any further '='.
    std::size_t a = 0;
    while (a < line.size() && (line[a] == ' ' || line[a] == '\t')) ++a;
    std::size_t b = line.size();
    while (b > a && (line[b - 1] == ' ' || line[b - 1] == '\t')) --b;
    line = line.substr(a, b - a);
    if (line.empty()) continue;
    const std::size_t eq = line.find('=');
    if (eq == std::string::npos || eq == 0) continue;  // VBS InStr(line, "=", 2) > 1
    if (line.substr(0, eq) == key) found = line.substr(eq + 1);  // later wins
  }
  return found;
}

std::string RemoveEnvFileEntry(const std::string& content, const std::string& key) {
  if (content.empty()) return content;
  bool crlf = false;
  bool ends_with_newline = false;
  const std::vector<std::string> lines = ParseEnvLines(content, &crlf, &ends_with_newline);
  const std::string eol = crlf ? "\r\n" : "\n";
  std::string out;
  for (const std::string& line : lines) {
    // Same key matching as MergeEnvFileLines: skip leading spaces/tabs, then the
    // key, then optional spaces/tabs before '='.
    std::size_t i = 0;
    while (i < line.size() && (line[i] == ' ' || line[i] == '\t')) ++i;
    std::size_t k = i + key.size();
    if (line.compare(i, key.size(), key) == 0) {
      while (k < line.size() && (line[k] == ' ' || line[k] == '\t')) ++k;
      if (k < line.size() && line[k] == '=') continue;  // drop this line
    }
    if (!out.empty()) out += eol;
    out += line;
  }
  if (ends_with_newline) out += eol;
  return out;
}

std::string NormalizeDevicePreference(const std::string& raw) {
  const std::string value = Lower(raw);
  if (value == "gpu" || value == "vulkan") return "igpu";
  if (value == "cuda") return "dgpu";
  if (value == "auto" || value == "cpu" || value == "igpu" || value == "npu" || value == "dgpu") {
    return value;
  }
  return {};
}

SettingsStore::SettingsStore(std::string path)
    : path_(std::move(path)), settings_(LoadSettings(path_)) {
  SetCamelCaseEnglishEnabled(settings_.camel_case_english);
}

Settings SettingsStore::snapshot() const {
  std::lock_guard<std::mutex> guard(mu_);
  return settings_;
}

MsgValue SettingsStore::snapshot_msg() const {
  std::lock_guard<std::mutex> guard(mu_);
  return SettingsToMsg(settings_);
}

Settings SettingsStore::apply(const MsgValue& patch) {
  std::lock_guard<std::mutex> guard(mu_);
  ApplySettingsPatch(settings_, patch);
  SaveSettings(path_, settings_);
  SetCamelCaseEnglishEnabled(settings_.camel_case_english);
  return settings_;
}

namespace {
// M33: the effective toggle is held in memory. SettingsStore owns the file; the
// mixed-input split only reads this value, so a keystroke never stats settings.json.
// The env base covers callers that run without a SettingsStore.
std::atomic<bool> g_camel_case_english{
    EnvBool("LLM_IME_CAMEL_CASE_ENGLISH", false)};
}  // namespace

bool CamelCaseEnglishEnabled() {
  return g_camel_case_english.load(std::memory_order_relaxed);
}

void SetCamelCaseEnglishEnabled(bool enabled) {
  g_camel_case_english.store(enabled, std::memory_order_relaxed);
}

}  // namespace llm_ime