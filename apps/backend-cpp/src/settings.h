#pragma once

#include <mutex>
#include <string>
#include <utility>
#include <vector>

#include "llm_ime/msgpack.h"

namespace llm_ime {

struct PageKeySettings {
  bool comma_period = true;
  bool minus_equal = true;
  bool brackets = false;
  bool page_up_down = true;
};

// Backend settings. The JSON schema matches apps/server/runtime/settings.ts so the admin
// page and the node backend can read the same settings.json.
struct Settings {
  bool fuzzy = false;
  bool jianpin = true;
  bool auto_correct = true;
  bool shuangpin = false;
  // M33: mixed-case ASCII runs (getUserName, XMLHttpRequest, myVar2) stay one English
  // literal with the exact typed case instead of becoming pinyin at uppercase
  // boundaries. Default off = main behaviour.
  bool camel_case_english = false;
  std::string charset = "simplified";    // off | simplified | traditional
  std::string punct_style = "full";      // full | half | auto
  int page_size = 9;
  int font_size = 14;
  PageKeySettings page_keys;
  std::string device = "auto";           // auto | cpu | igpu | npu | dgpu
  // M26 admin model selection: packaged model ID (leaf file name under the model
  // dir). Empty = package default (backend/model-default.txt). Mirrored into the
  // session backend-launch.env as LLM_IME_MODEL; restart-only, like device.
  std::string model;
  int context_size = 4096;               // KV window in tokens, 1024–8192 (restart)
  int context_slots = 1;                 // llama n_seq_max, 1–8 (restart; decode stays on seq 0)
};

// Canonical device preference; legacy aliases cuda->dgpu, gpu/vulkan->igpu. Empty when
// the value is not a known preference.
std::string NormalizeDevicePreference(const std::string& raw);

// settings.json lives next to the backend's data dir (%LOCALAPPDATA%\llm-ime by default,
// LLM_IME_DATA_DIR overrides). Missing or corrupt files fall back to the defaults.
Settings LoadSettings(const std::string& path);
bool SaveSettings(const std::string& path, const Settings& settings);

// Apply the known fields of a PATCH body (unknown fields are ignored, values are clamped),
// mirroring apps/server/runtime/settings.ts updateSettings().
void ApplySettingsPatch(Settings& settings, const MsgValue& patch);

// Wire representation: {"fuzzy":..,"pageKeys":{"commaPeriod":..,...},...}
MsgValue SettingsToMsg(const Settings& settings);

// M33: effective camelCaseEnglish (env LLM_IME_CAMEL_CASE_ENGLISH as base, settings.json
// overriding, via LoadSettings) for components that never see Backend::apply_settings —
// the mixed-input split consults it per call. SettingsStore publishes the loaded value
// on construction and after every apply(), so the per-key path never touches the file
// system and an /api/settings change takes effect immediately.
bool CamelCaseEnglishEnabled();
void SetCamelCaseEnglishEnabled(bool enabled);

// Default settings.json path for this process.
std::string DefaultSettingsPath();

// Line-level merge of KEY=VALUE entries into .env-style content (backend-launch.env):
// each entry replaces the first existing line for that key and drops later duplicates;
// every other line, comment, the file's EOL style and its trailing-newline convention
// are preserved.
std::string MergeEnvFileLines(const std::string& content,
                              const std::vector<std::pair<std::string, std::string>>& entries);

// M26: reads one KEY=VALUE from .env-style content with start-backend-hidden.vbs
// LoadEnvFile semantics: lines are trimmed, split at the first '=', a later
// occurrence of the key overwrites an earlier one, the first line's BOM is stripped
// and the value keeps any further '='. Missing file / key yields the empty string.
std::string ReadEnvFileValue(const std::string& path, const std::string& key);

// Mirror of MergeEnvFileLines: drops every line for `key` (first occurrence and
// duplicates), preserving all other lines, comments, the EOL style and the
// trailing-newline convention.
std::string RemoveEnvFileEntry(const std::string& content, const std::string& key);

// Thread-safe owner of the process settings: the pipe handler and the HTTP API both read
// (and the admin API writes) through this one instance.
class SettingsStore {
 public:
  explicit SettingsStore(std::string path);

  Settings snapshot() const;
  MsgValue snapshot_msg() const;
  // Applies the patch, persists settings.json, returns the resulting settings.
  Settings apply(const MsgValue& patch);

  const std::string& path() const { return path_; }

 private:
  mutable std::mutex mu_;
  std::string path_;
  Settings settings_;
};

}  // namespace llm_ime