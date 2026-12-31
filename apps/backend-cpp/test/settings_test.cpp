// Settings regression tests for contextSize/contextSlots (M14), the env-file
// line merge that backend-launch.env sync uses, the M26 admin model selector
// (settings model field, VBS-faithful env reader/remover, model catalog scan,
// model-ID validation, OpenVINO device probe), and the M33 camelCaseEnglish
// toggle (json/env/patch/wire + the in-memory CamelCaseEnglishEnabled reader).
//
// ASCII only: the test exe compiles without /utf-8, so every literal stays ASCII.
// exit 0 = pass, 1 = failure, 2 = usage / fixture precondition.
// usage: ime_settings_test [tmp-dir]   (default %TEMP%)
#include <windows.h>

#include <cstdio>
#include <cstdlib>
#include <filesystem>
#include <fstream>
#include <sstream>
#include <string>
#include <utility>
#include <vector>

#include "device.h"
#include "ggml-backend.h"
#include "http_api.h"
#include "json.h"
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

void CheckEq(int got, int want, const char* what) {
  if (got != want) {
    ++g_failures;
    std::printf("FAIL: %s (got %d, want %d)\n", what, got, want);
  }
}

void CheckEqStr(const std::string& got, const std::string& want, const char* what) {
  if (got != want) {
    ++g_failures;
    std::printf("FAIL: %s (got '%s', want '%s')\n", what, got.c_str(), want.c_str());
  }
}

void SetEnv(const char* key, const std::string& value) { _putenv_s(key, value.c_str()); }

void UnsetEnv(const char* key) { _putenv_s(key, ""); }

void ClearContextEnv() {
  UnsetEnv("LLM_IME_CTX");
  UnsetEnv("LLM_IME_CONTEXT_SIZE");
  UnsetEnv("LLM_IME_SLOTS");
}

std::string ReadFile(const fs::path& path) {
  std::ifstream in(path, std::ios::binary);
  std::stringstream buffer;
  buffer << in.rdbuf();
  return buffer.str();
}

void WriteFile(const fs::path& path, const std::string& content) {
  std::ofstream out(path, std::ios::binary | std::ios::trunc);
  out << content;
}

// ---- defaults / env precedence ----

void DefaultsWithoutJson(const fs::path& tmp) {
  ClearContextEnv();
  const Settings s = LoadSettings((tmp / "missing-settings.json").string());
  CheckEq(s.context_size, 4096, "defaults context_size");
  CheckEq(s.context_slots, 1, "defaults context_slots");
}

void EnvOverride(const fs::path& tmp) {
  ClearContextEnv();
  SetEnv("LLM_IME_CTX", "2048");
  SetEnv("LLM_IME_SLOTS", "4");
  const Settings s = LoadSettings((tmp / "missing-settings.json").string());
  CheckEq(s.context_size, 2048, "env LLM_IME_CTX override");
  CheckEq(s.context_slots, 4, "env LLM_IME_SLOTS override");
}

void EnvLegacyAlias(const fs::path& tmp) {
  ClearContextEnv();
  SetEnv("LLM_IME_CONTEXT_SIZE", "1536");
  const Settings s = LoadSettings((tmp / "missing-settings.json").string());
  CheckEq(s.context_size, 1536, "env LLM_IME_CONTEXT_SIZE legacy alias");
  CheckEq(s.context_slots, 1, "legacy alias leaves slots default");
}

void EnvClamps(const fs::path& tmp) {
  const fs::path missing = tmp / "missing-settings.json";
  struct Case {
    const char* ctx;
    int want_ctx;
    const char* slots;
    int want_slots;
  } cases[] = {
      {"9999", 8192, nullptr, 1},
      {"999", 1024, nullptr, 1},
      {"7", 1024, nullptr, 1},
      {"abc", 1024, nullptr, 1},  // atoi -> 0, clamped to the floor
      {nullptr, 4096, "0", 1},
      {nullptr, 4096, "99", 8},
      {nullptr, 4096, "abc", 1},
  };
  for (const auto& c : cases) {
    ClearContextEnv();
    if (c.ctx) SetEnv("LLM_IME_CTX", c.ctx);
    if (c.slots) SetEnv("LLM_IME_SLOTS", c.slots);
    const Settings s = LoadSettings(missing.string());
    CheckEq(s.context_size, c.want_ctx, "env ctx clamp");
    CheckEq(s.context_slots, c.want_slots, "env slots clamp");
  }
}

// ---- settings.json round-trip / clamps / invalid values ----

void JsonRoundTrip(const fs::path& tmp) {
  ClearContextEnv();
  Settings s;
  s.context_size = 3072;
  s.context_slots = 3;
  const fs::path path = tmp / "roundtrip.json";
  Check(SaveSettings(path.string(), s), "SaveSettings roundtrip write");
  const Settings loaded = LoadSettings(path.string());
  CheckEq(loaded.context_size, 3072, "roundtrip context_size");
  CheckEq(loaded.context_slots, 3, "roundtrip context_slots");
}

void JsonOutOfRangeClamps(const fs::path& tmp) {
  ClearContextEnv();
  struct Case {
    const char* json;
    const char* field;
    int want;
  } cases[] = {
      {"{\"contextSize\":512}", "context_size", 1024},
      {"{\"contextSize\":99999}", "context_size", 8192},
      {"{\"contextSize\":-5}", "context_size", 1024},
      {"{\"contextSlots\":0}", "context_slots", 1},
      {"{\"contextSlots\":99}", "context_slots", 8},
      {"{\"contextSlots\":-1}", "context_slots", 1},
  };
  int index = 0;
  for (const auto& c : cases) {
    const fs::path path = tmp / ("clamp-" + std::to_string(index++) + ".json");
    WriteFile(path, c.json);
    const Settings s = LoadSettings(path.string());
    CheckEq(c.field == std::string("context_size") ? s.context_size : s.context_slots, c.want,
            "json out-of-range clamp");
  }
}

void JsonInvalidTypes(const fs::path& tmp) {
  // A wrong-typed field must fall back to the env/default value, not to garbage.
  ClearContextEnv();
  SetEnv("LLM_IME_CTX", "2048");
  SetEnv("LLM_IME_SLOTS", "4");
  struct Case {
    const char* json;
    bool is_slots;
  } cases[] = {
      {"{\"contextSize\":\"4096\"}", false},
      {"{\"contextSize\":null}", false},
      {"{\"contextSlots\":true}", true},
      {"{\"contextSlots\":\"4\"}", true},
  };
  int index = 0;
  for (const auto& c : cases) {
    const fs::path path = tmp / ("invalid-" + std::to_string(index++) + ".json");
    WriteFile(path, c.json);
    const Settings s = LoadSettings(path.string());
    CheckEq(c.is_slots ? s.context_slots : s.context_size, c.is_slots ? 4 : 2048,
            "json invalid type keeps fallback");
  }
}

// Review R1 P2: values beyond int must clamp in the 64-bit domain (4294967296 ->
// the upper bound, like 99999 does), not wrap through static_cast<int> to 0.
void JsonExtremeValues(const fs::path& tmp) {
  ClearContextEnv();
  struct Case {
    const char* json;
    bool is_slots;
    int want;
  } cases[] = {
      {"{\"contextSize\":4294967296}", false, 8192},
      {"{\"contextSize\":18446744073709551615}", false, 8192},
      {"{\"contextSize\":-4294967296}", false, 1024},
      {"{\"contextSlots\":4294967296}", true, 8},
      {"{\"contextSlots\":18446744073709551615}", true, 8},
      {"{\"contextSlots\":-4294967296}", true, 1},
  };
  int index = 0;
  for (const auto& c : cases) {
    const fs::path path = tmp / ("extreme-" + std::to_string(index++) + ".json");
    WriteFile(path, c.json);
    const Settings s = LoadSettings(path.string());
    CheckEq(c.is_slots ? s.context_slots : s.context_size, c.want, "json extreme clamp");
  }
}

void EnvExtremeValues(const fs::path& tmp) {
  const fs::path missing = tmp / "missing-settings.json";
  ClearContextEnv();
  SetEnv("LLM_IME_CTX", "4294967296");
  SetEnv("LLM_IME_SLOTS", "4294967296");
  Settings s = LoadSettings(missing.string());
  CheckEq(s.context_size, 8192, "env extreme ctx clamp");
  CheckEq(s.context_slots, 8, "env extreme slots clamp");
  ClearContextEnv();
  SetEnv("LLM_IME_CTX", "-4294967296");
  SetEnv("LLM_IME_SLOTS", "-4294967296");
  s = LoadSettings(missing.string());
  CheckEq(s.context_size, 1024, "env negative extreme ctx clamp");
  CheckEq(s.context_slots, 1, "env negative extreme slots clamp");
}

void PatchExtremeValues() {
  Settings s;
  MsgValue patch = MsgValue::Map();
  patch.members.emplace_back("contextSize", MsgValue::UInt(4294967296ULL));
  patch.members.emplace_back("contextSlots", MsgValue::UInt(4294967296ULL));
  ApplySettingsPatch(s, patch);
  CheckEq(s.context_size, 8192, "patch extreme contextSize clamp");
  CheckEq(s.context_slots, 8, "patch extreme contextSlots clamp");
  MsgValue neg = MsgValue::Map();
  neg.members.emplace_back("contextSize", MsgValue::Int(-4294967296LL));
  ApplySettingsPatch(s, neg);
  CheckEq(s.context_size, 1024, "patch negative extreme contextSize clamp");
}

void JsonGarbage(const fs::path& tmp) {
  ClearContextEnv();
  const fs::path path = tmp / "garbage.json";
  WriteFile(path, "{not json");
  const Settings s = LoadSettings(path.string());
  CheckEq(s.context_size, 4096, "garbage json falls back to defaults");
  CheckEq(s.context_slots, 1, "garbage json slots default");
}

// ---- patch + wire ----

void PatchRules(const fs::path& tmp) {
  ClearContextEnv();
  Settings s;
  MsgValue patch = MsgValue::Map();
  patch.members.emplace_back("contextSize", MsgValue::UInt(2048));
  patch.members.emplace_back("contextSlots", MsgValue::UInt(2));
  ApplySettingsPatch(s, patch);
  CheckEq(s.context_size, 2048, "patch applies contextSize");
  CheckEq(s.context_slots, 2, "patch applies contextSlots");

  ApplySettingsPatch(s, MsgValue::Map());
  CheckEq(s.context_size, 2048, "empty patch keeps contextSize");
  CheckEq(s.context_slots, 2, "empty patch keeps contextSlots");

  MsgValue huge = MsgValue::Map();
  huge.members.emplace_back("contextSize", MsgValue::UInt(12345));
  ApplySettingsPatch(s, huge);
  CheckEq(s.context_size, 8192, "patch clamps out-of-range contextSize");
  (void)tmp;
}

void WireNames() {
  Settings s;
  s.context_size = 3072;
  s.context_slots = 3;
  const MsgValue m = SettingsToMsg(s);
  const MsgValue* ctx = m.Find("contextSize");
  const MsgValue* slots = m.Find("contextSlots");
  Check(ctx != nullptr && ctx->type == MsgValue::Type::UInt && ctx->unsigned_value == 3072,
        "wire contextSize UInt 3072");
  Check(slots != nullptr && slots->type == MsgValue::Type::UInt && slots->unsigned_value == 3,
        "wire contextSlots UInt 3");
}

// ---- backend-launch.env line merge ----

void MergeAppendsAndPreserves() {
  const std::string content =
      "LLM_IME_MODEL=x\r\n# comment\r\nLLM_IME_PROMPT_DEDUP=1\r\n";
  const std::string merged = MergeEnvFileLines(
      content, {{"LLM_IME_CTX", "2048"}, {"LLM_IME_SLOTS", "4"}});
  Check(merged ==
            "LLM_IME_MODEL=x\r\n# comment\r\nLLM_IME_PROMPT_DEDUP=1\r\n"
            "LLM_IME_CTX=2048\r\nLLM_IME_SLOTS=4\r\n",
        "merge appends new keys, preserves other lines, keeps CRLF");
}

void MergeReplacesFirstAndDedupes() {
  const std::string content =
      "A=1\r\nLLM_IME_CTX=1024\r\nB=2\r\nLLM_IME_CTX=999\r\n";
  const std::string merged = MergeEnvFileLines(content, {{"LLM_IME_CTX", "2048"}});
  Check(merged == "A=1\r\nLLM_IME_CTX=2048\r\nB=2\r\n",
        "merge replaces first key occurrence and drops duplicates");
}

void MergeNormalizesSpacedKey() {
  const std::string content = "  LLM_IME_CTX = 7\r\nA=1\r\n";
  const std::string merged = MergeEnvFileLines(content, {{"LLM_IME_CTX", "2048"}});
  Check(merged == "LLM_IME_CTX=2048\r\nA=1\r\n",
        "merge normalizes leading spaces around the key");
}

void MergeLfAndEmpty() {
  const std::string lf = "A=1\nLLM_IME_CTX=1\n";
  Check(MergeEnvFileLines(lf, {{"LLM_IME_CTX", "2048"}}) == "A=1\nLLM_IME_CTX=2048\n",
        "merge keeps LF style");
  Check(MergeEnvFileLines("", {{"LLM_IME_CTX", "2048"}}) == "LLM_IME_CTX=2048\n",
        "merge on empty content appends with trailing newline");
}

// ---- M26: settings model field (settings.json / wire / patch) ----

void ModelFieldDefaults() {
  Settings s;
  Check(s.model.empty(), "model default empty");
  const MsgValue m = SettingsToMsg(s);
  const MsgValue* model = m.Find("model");
  Check(model != nullptr && model->type == MsgValue::Type::String && model->text.empty(),
        "wire model is an empty string");
}

void ModelJsonRoundTrip(const fs::path& tmp) {
  Settings s;
  s.model = "MiniCPM5-1B-Q4_K_M.gguf";
  const fs::path path = tmp / "model-roundtrip.json";
  Check(SaveSettings(path.string(), s), "model roundtrip write");
  CheckEqStr(LoadSettings(path.string()).model, "MiniCPM5-1B-Q4_K_M.gguf", "model roundtrip");
}

void ModelJsonInvalidTypes(const fs::path& tmp) {
  const fs::path path = tmp / "model-invalid.json";
  WriteFile(path, "{\"model\":5}");
  CheckEqStr(LoadSettings(path.string()).model, "", "model wrong type falls back");
  WriteFile(path, "{\"model\":null}");
  CheckEqStr(LoadSettings(path.string()).model, "", "model null falls back");
  WriteFile(path, "{\"model\":\"x.gguf\"}");
  CheckEqStr(LoadSettings(path.string()).model, "x.gguf", "model string reads");
  // Upgrade path: an older settings.json without the field keeps the empty default.
  WriteFile(path, "{\"device\":\"cpu\"}");
  CheckEqStr(LoadSettings(path.string()).model, "", "model absent from json keeps default");
}

void ModelPatchRules() {
  Settings s;
  MsgValue patch = MsgValue::Map();
  patch.members.emplace_back("model", MsgValue::String("a.gguf"));
  ApplySettingsPatch(s, patch);
  CheckEqStr(s.model, "a.gguf", "patch sets model");
  MsgValue clear = MsgValue::Map();
  clear.members.emplace_back("model", MsgValue::String(""));
  ApplySettingsPatch(s, clear);
  CheckEqStr(s.model, "", "patch clears model with an empty string");
  ApplySettingsPatch(s, MsgValue::Map());
  CheckEqStr(s.model, "", "empty patch keeps model");
  MsgValue num = MsgValue::Map();
  num.members.emplace_back("model", MsgValue::UInt(7));
  ApplySettingsPatch(s, num);
  CheckEqStr(s.model, "", "patch non-string keeps model");
}

// ---- M33: camelCaseEnglish setting (default / json / patch / wire / cached reader) ----

void CamelCaseDefaults() {
  ClearContextEnv();
  UnsetEnv("LLM_IME_CAMEL_CASE_ENGLISH");
  Settings s;
  Check(!s.camel_case_english, "camel_case_english default false");
  const MsgValue m = SettingsToMsg(s);
  const MsgValue* wire = m.Find("camelCaseEnglish");
  Check(wire != nullptr && wire->type == MsgValue::Type::Bool && !wire->boolean,
        "wire camelCaseEnglish defaults to false");
}

void CamelCaseJsonRules(const fs::path& tmp) {
  ClearContextEnv();
  UnsetEnv("LLM_IME_CAMEL_CASE_ENGLISH");
  Settings s;
  s.camel_case_english = true;
  const fs::path path = tmp / "camel-roundtrip.json";
  Check(SaveSettings(path.string(), s), "camel roundtrip write");
  Check(LoadSettings(path.string()).camel_case_english, "camel roundtrip");
  struct Case {
    const char* json;
    bool want;
  } cases[] = {
      {"{\"camelCaseEnglish\":true}", true},
      {"{\"camelCaseEnglish\":false}", false},
      {"{\"camelCaseEnglish\":null}", false},   // null keeps the default
      {"{\"camelCaseEnglish\":\"true\"}", true},  // ReadBool accepts "true"
      {"{\"jianpin\":true}", false},            // upgrade: field absent keeps default
  };
  int index = 0;
  for (const auto& c : cases) {
    const fs::path json_path = tmp / ("camel-" + std::to_string(index++) + ".json");
    WriteFile(json_path, c.json);
    CheckEq(static_cast<int>(LoadSettings(json_path.string()).camel_case_english),
            static_cast<int>(c.want), "camel json rule");
  }
}

void CamelCasePatchRules() {
  Settings s;
  MsgValue patch = MsgValue::Map();
  patch.members.emplace_back("camelCaseEnglish", MsgValue::Bool(true));
  ApplySettingsPatch(s, patch);
  Check(s.camel_case_english, "patch sets camelCaseEnglish");
  ApplySettingsPatch(s, MsgValue::Map());
  Check(s.camel_case_english, "empty patch keeps camelCaseEnglish");
  MsgValue off = MsgValue::Map();
  off.members.emplace_back("camelCaseEnglish", MsgValue::Bool(false));
  ApplySettingsPatch(s, off);
  Check(!s.camel_case_english, "patch clears camelCaseEnglish");
}

void CamelCaseInMemoryReader(const fs::path& tmp) {
  ClearContextEnv();
  UnsetEnv("LLM_IME_CAMEL_CASE_ENGLISH");
  SetCamelCaseEnglishEnabled(false);
  Check(!CamelCaseEnglishEnabled(), "camel reader defaults off");
  SetCamelCaseEnglishEnabled(true);
  Check(CamelCaseEnglishEnabled(), "camel reader follows the in-memory setter");

  // SettingsStore publishes settings.json on construction and after apply(),
  // so the keystroke path only reads memory.
  const fs::path dir = tmp / "camel-dir";
  fs::create_directories(dir);
  const fs::path path = dir / "settings.json";
  WriteFile(path, "{\"camelCaseEnglish\":true}");
  {
    SettingsStore store(path.string());
    Check(CamelCaseEnglishEnabled(), "camel reader picks up the store snapshot");
    MsgValue patch = MsgValue::Map();
    patch.members.emplace_back("camelCaseEnglish", MsgValue::Bool(false));
    store.apply(patch);
    Check(!CamelCaseEnglishEnabled(), "camel reader follows an applied patch");
  }
  SetCamelCaseEnglishEnabled(false);
}

// ---- M26: env-file reader / remover (VBS LoadEnvFile fidelity) ----

void ReadEnvFileValueRules(const fs::path& tmp) {
  const fs::path missing = tmp / "missing-env.env";
  CheckEqStr(ReadEnvFileValue(missing.string(), "LLM_IME_MODEL"), "", "missing env file");
  const fs::path path = tmp / "read-env.env";
  WriteFile(path, "A=1\r\nLLM_IME_MODEL=x.gguf\r\n");
  CheckEqStr(ReadEnvFileValue(path.string(), "LLM_IME_MODEL"), "x.gguf", "env read");
  WriteFile(path, "LLM_IME_MODEL=old.gguf\r\nB=2\r\nLLM_IME_MODEL=new.gguf\r\n");
  CheckEqStr(ReadEnvFileValue(path.string(), "LLM_IME_MODEL"), "new.gguf",
             "last occurrence wins (VBS LoadEnvFile overwrites)");
  WriteFile(path, "LLM_IME_MODEL=\r\n");
  CheckEqStr(ReadEnvFileValue(path.string(), "LLM_IME_MODEL"), "", "empty value reads as empty");
  WriteFile(path, "  LLM_IME_MODEL = y.gguf\r\n");
  CheckEqStr(ReadEnvFileValue(path.string(), "LLM_IME_MODEL"), "",
             "VBS does not trim around the key separator");
  WriteFile(path, "LLM_IME_MODEL=a=b.gguf\r\n");
  CheckEqStr(ReadEnvFileValue(path.string(), "LLM_IME_MODEL"), "a=b.gguf",
             "value keeps later '=' (Split limit 2)");
  WriteFile(path, "\xEF\xBB\xBFLLM_IME_MODEL=z.gguf\r\n");
  CheckEqStr(ReadEnvFileValue(path.string(), "LLM_IME_MODEL"), "z.gguf", "first-line BOM stripped");
  WriteFile(path, "LLM_IME_MODEL=q.gguf");
  CheckEqStr(ReadEnvFileValue(path.string(), "LLM_IME_MODEL"), "q.gguf", "no trailing newline");
}

void RemoveEnvEntryRules() {
  CheckEqStr(RemoveEnvFileEntry("A=1\r\nLLM_IME_MODEL=x\r\nB=2\r\n", "LLM_IME_MODEL"),
             "A=1\r\nB=2\r\n", "remove drops the key line, keeps others");
  CheckEqStr(RemoveEnvFileEntry("LLM_IME_MODEL=1\r\nA=2\r\nLLM_IME_MODEL=3\r\n", "LLM_IME_MODEL"),
             "A=2\r\n", "remove drops every occurrence");
  CheckEqStr(RemoveEnvFileEntry("A=1\r\nB=2\r\n", "LLM_IME_MODEL"),
             "A=1\r\nB=2\r\n", "remove absent key is a no-op");
  CheckEqStr(RemoveEnvFileEntry("A=1\nLLM_IME_MODEL=1\n", "LLM_IME_MODEL"),
             "A=1\n", "remove keeps LF style");
  CheckEqStr(RemoveEnvFileEntry("A=1", "LLM_IME_MODEL"),
             "A=1", "remove keeps the no-trailing-newline convention");
  CheckEqStr(RemoveEnvFileEntry("", "LLM_IME_MODEL"), "", "remove on empty content");
  CheckEqStr(RemoveEnvFileEntry("  LLM_IME_MODEL =x\r\nA=1\r\n", "LLM_IME_MODEL"),
             "A=1\r\n", "remove matches spaced keys like merge does");
  CheckEqStr(RemoveEnvFileEntry("# c\r\nLLM_IME_MODEL=1\r\n", "LLM_IME_MODEL"),
             "# c\r\n", "remove keeps comments");
}

// ---- M26: model catalog scan / model-ID validation ----

void WriteSmallFile(const fs::path& path, std::size_t size) {
  std::ofstream out(path, std::ios::binary | std::ios::trunc);
  for (std::size_t i = 0; i < size; ++i) out.put('x');
}

void CatalogScan(const fs::path& tmp) {
  const fs::path dir = tmp / "catalog";
  fs::create_directories(dir);
  WriteSmallFile(dir / "MiniCPM5-1B-Q4_K_M.gguf", 10);
  WriteSmallFile(dir / "MNN-Pocket-0.3B-Instruct-Q4_1.gguf", 20);
  WriteSmallFile(dir / "notes.txt", 5);
  const fs::path default_file = tmp / "model-default.txt";
  WriteFile(default_file, "MiniCPM5-1B-Q4_K_M.gguf\n");
  const ModelCatalog catalog = ScanModelCatalog(dir.string(), default_file.string());
  Check(catalog.error.empty(), "catalog scan ok");
  CheckEq(static_cast<int>(catalog.entries.size()), 2, "catalog lists both gguf");
  if (catalog.entries.size() == 2) {
    CheckEqStr(catalog.entries[0].id, "MNN-Pocket-0.3B-Instruct-Q4_1.gguf",
               "catalog sorted by id");
    CheckEqStr(catalog.entries[0].name, "MNN-Pocket-0.3B-Instruct-Q4_1",
               "display name strips the extension");
    CheckEq(static_cast<int>(catalog.entries[0].size_bytes), 20, "size bytes");
    CheckEqStr(catalog.entries[1].id, "MiniCPM5-1B-Q4_K_M.gguf", "second entry");
    CheckEq(static_cast<int>(catalog.entries[1].size_bytes), 10, "second size");
    Check(!catalog.entries[0].is_default && catalog.entries[1].is_default,
          "default flag on the named model");
  }
  CheckEqStr(catalog.default_id, "MiniCPM5-1B-Q4_K_M.gguf", "default_id from model-default.txt");
  // Add a model that sorts first: a missing default target must fall back to the
  // first catalog entry, not the historical MNN constant.
  WriteSmallFile(dir / "AAA.gguf", 1);
  WriteFile(default_file, "Ghost.gguf\n");
  const ModelCatalog fallback = ScanModelCatalog(dir.string(), default_file.string());
  CheckEqStr(fallback.default_id, "AAA.gguf",
             "missing default target falls back to the first catalog entry");
  std::error_code ec;
  fs::remove(default_file, ec);
  const ModelCatalog absent = ScanModelCatalog(dir.string(), default_file.string());
  CheckEqStr(absent.default_id, "AAA.gguf",
             "absent default file falls back to the first catalog entry");
  WriteFile(default_file, "  MiniCPM5-1B-Q4_K_M.gguf \r\n");
  const ModelCatalog trimmed = ScanModelCatalog(dir.string(), default_file.string());
  CheckEqStr(trimmed.default_id, "MiniCPM5-1B-Q4_K_M.gguf", "default file trimmed like VBS");
  const fs::path empty_dir = tmp / "empty-catalog";
  fs::create_directories(empty_dir);
  const ModelCatalog empty_catalog = ScanModelCatalog(empty_dir.string(), default_file.string());
  Check(!empty_catalog.error.empty() && empty_catalog.entries.empty(), "empty dir errors");
  CheckEqStr(empty_catalog.default_id, "MNN-Pocket-0.3B-Instruct-Q4_1.gguf",
             "empty catalog keeps the historical MNN fallback");
  const ModelCatalog missing_catalog =
      ScanModelCatalog((tmp / "no-such-dir").string(), default_file.string());
  Check(!missing_catalog.error.empty(), "missing dir errors");
  const ModelCatalog no_dir = ScanModelCatalog("", default_file.string());
  Check(!no_dir.error.empty(), "empty dir path errors");
}

void CatalogIdRules(const fs::path& tmp) {
  const fs::path dir = tmp / "id-catalog";
  fs::create_directories(dir);
  WriteSmallFile(dir / "a.gguf", 1);
  const ModelCatalog catalog =
      ScanModelCatalog(dir.string(), (tmp / "missing-default.txt").string());
  Check(IsModelId(catalog, "a.gguf"), "catalog id accepted");
  Check(!IsModelId(catalog, ""), "empty id rejected");
  Check(!IsModelId(catalog, "..\\evil.gguf"), "backslash traversal rejected");
  Check(!IsModelId(catalog, "../evil.gguf"), "slash traversal rejected");
  Check(!IsModelId(catalog, "C:\\a.gguf"), "drive colon rejected");
  Check(!IsModelId(catalog, "b.gguf"), "unknown id rejected");
}

void OpenVinoProbeMatchesRegistry() {
  // The test exe links the OpenVINO llama chain, so the ggml registry is populated
  // when it runs. The probe must agree with a direct scan of OPENVINO device
  // descriptions (GPU / NPU needles); the packaged-no-NPU case is covered by the
  // isolated fake-package launch (/api/devices npu available=false).
  bool expect_gpu = false;
  bool expect_npu = false;
  const size_t n = ggml_backend_dev_count();
  for (size_t i = 0; i < n; ++i) {
    ggml_backend_dev_t dev = ggml_backend_dev_get(i);
    const char* name = ggml_backend_dev_name(dev);
    if (name == nullptr || std::string(name).rfind("OPENVINO", 0) != 0) continue;
    const char* desc = ggml_backend_dev_description(dev);
    const std::string d = desc != nullptr ? desc : "";
    if (d.find("GPU") != std::string::npos) expect_gpu = true;
    if (d.find("NPU") != std::string::npos) expect_npu = true;
  }
  Check(OpenVinoKindAvailable(DeviceKind::IGpu) == expect_gpu, "igpu probe matches registry");
  Check(OpenVinoKindAvailable(DeviceKind::Npu) == expect_npu, "npu probe matches registry");
}

}  // namespace

int main(int argc, char** argv) {
  fs::path tmp = argc >= 2 ? fs::path(argv[1]) : fs::temp_directory_path();
  std::error_code ec;
  fs::create_directories(tmp / "settings-test", ec);
  tmp /= "settings-test";
  fs::remove_all(tmp, ec);
  fs::create_directories(tmp, ec);

  DefaultsWithoutJson(tmp);
  EnvOverride(tmp);
  EnvLegacyAlias(tmp);
  EnvClamps(tmp);
  JsonRoundTrip(tmp);
  JsonOutOfRangeClamps(tmp);
  JsonInvalidTypes(tmp);
  JsonExtremeValues(tmp);
  EnvExtremeValues(tmp);
  JsonGarbage(tmp);
  PatchRules(tmp);
  PatchExtremeValues();
  WireNames();
  MergeAppendsAndPreserves();
  MergeReplacesFirstAndDedupes();
  MergeNormalizesSpacedKey();
  MergeLfAndEmpty();
  ModelFieldDefaults();
  ModelJsonRoundTrip(tmp);
  ModelJsonInvalidTypes(tmp);
  ModelPatchRules();
  CamelCaseDefaults();
  CamelCaseJsonRules(tmp);
  CamelCasePatchRules();
  CamelCaseInMemoryReader(tmp);
  ReadEnvFileValueRules(tmp);
  RemoveEnvEntryRules();
  CatalogScan(tmp);
  CatalogIdRules(tmp);
  OpenVinoProbeMatchesRegistry();
  ClearContextEnv();

  if (g_failures) {
    std::printf("settings_test: %d failure(s)\n", g_failures);
    return 1;
  }
  std::printf("settings_test: all checks passed\n");
  return 0;
}