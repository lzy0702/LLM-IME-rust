// M31 replay gate: committed-case regression over the candidate pipeline.
//
// Dictionary level (default, no model): replays every case through the same
// library calls the backend uses (SplitMixedInput / BuildMixedCandidates /
// CandidateEngine::generate, plus the English tail/refine steps and charset
// conversion), with the committed fixture user lexicon and the case's context
// as the committed tail. Backend orchestration is replicated here because
// src/ is read-only for this mission; keep the Generate() flow in sync with
// Backend::generate_raw/generate_pure/generate_mixed when src/ changes.
//
// Model level: runs only when LLM_IME_MODEL_PATH points at an existing .gguf
// file; drives a real Backend (reset -> commit context -> candidates on the
// default session; per-case isolation without KV snapshots) with the device
// from LLM_IME_DEVICE and an isolated temp data dir removed at exit. M33
// camelCaseEnglish is pinned off (explicit false in the dict phase + a temp
// LLM_IME_DATA_DIR for the model phase's settings consult). No network
// access in either mode.
//
// Usage: ime_replay_gate [--record <recorded_from>] [cases.tsv] [assets_dir] [baseline.txt]
// Exit: 0 gate pass, 1 gate fail (Acc@1 below baseline or a redline fired),
//       2 usage / IO / missing baseline.
#define NOMINMAX
#include <windows.h>

#include <algorithm>
#include <cctype>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <ctime>
#include <filesystem>
#include <fstream>
#include <sstream>
#include <string>
#include <unordered_map>
#include <unordered_set>
#include <vector>

#include "backend.h"
#include "candidates.h"
#include "charset.h"
#include "char_index.h"
#include "dict.h"
#include "device.h"
#include "engine.h"
#include "english.h"
#include "llm_ime/msgpack.h"
#include "mixed_candidates.h"
#include "mixed_input.h"
#include "pinyin.h"
#include "protocol.h"
#include "settings.h"
#include "utf8.h"
#include "user_lexicon.h"

#ifndef LLM_IME_REPLAY_CASES
#define LLM_IME_REPLAY_CASES "cases.tsv"
#endif
#ifndef LLM_IME_REPLAY_BASELINE
#define LLM_IME_REPLAY_BASELINE "baseline.txt"
#endif
#ifndef LLM_IME_REPLAY_FIXTURE
#define LLM_IME_REPLAY_FIXTURE "fixtures/user_words.json"
#endif
#ifndef LLM_IME_REPLAY_ASSETS
#define LLM_IME_REPLAY_ASSETS "../../../apps/server/assets"
#endif

namespace fs = std::filesystem;
using namespace llm_ime;

namespace {

constexpr std::size_t kWindow = 5;  // Hit@5 / redline window

struct ReplayCase {
  std::string id;
  std::string keys;
  std::string context;  // "-" = empty committed tail
  std::vector<std::string> must_contain;
  std::vector<std::string> must_not_contain;
  std::string category;  // positive | redline
  bool anti_corruption = false;
  std::string profile = "default";  // default | fuzzy | shuangpin
};

std::string Trim(const std::string& s) {
  std::size_t a = 0, b = s.size();
  while (a < b && std::isspace(static_cast<unsigned char>(s[a]))) ++a;
  while (b > a && std::isspace(static_cast<unsigned char>(s[b - 1]))) --b;
  return s.substr(a, b - a);
}

std::vector<std::string> SplitTabs(const std::string& line) {
  std::vector<std::string> parts;
  std::size_t start = 0;
  while (true) {
    const std::size_t pos = line.find('\t', start);
    if (pos == std::string::npos) {
      parts.push_back(line.substr(start));
      break;
    }
    parts.push_back(line.substr(start, pos - start));
    start = pos + 1;
  }
  return parts;
}

std::vector<std::string> SplitSemi(const std::string& s) {
  std::vector<std::string> out;
  std::size_t start = 0;
  while (start <= s.size()) {
    const std::size_t pos = s.find(';', start);
    const std::string piece =
        pos == std::string::npos ? s.substr(start) : s.substr(start, pos - start);
    const std::string trimmed = Trim(piece);
    if (!trimmed.empty() && trimmed != "-") out.push_back(trimmed);
    if (pos == std::string::npos) break;
    start = pos + 1;
  }
  return out;
}

// Mirrors Backend::committed_tail64: last 64 UTF-8 characters.
std::string LastUtf8(const std::string& s, std::size_t n) {
  const auto chars = Utf8Chars(s);
  if (chars.size() <= n) return s;
  std::string out;
  for (std::size_t i = chars.size() - n; i < chars.size(); ++i) out += chars[i];
  return out;
}

bool Contains(const std::vector<std::string>& list, const std::string& word) {
  return std::find(list.begin(), list.end(), word) != list.end();
}

std::string BeijingStamp() {
  std::time_t now = std::time(nullptr) + 8 * 3600;  // UTC+8
  std::tm tm{};
#if defined(_WIN32)
  gmtime_s(&tm, &now);
#else
  gmtime_r(&now, &tm);
#endif
  char buf[40];
  std::strftime(buf, sizeof(buf), "%Y-%m-%d %H:%M:%S", &tm);
  return std::string(buf) + " (UTC+8)";
}

bool LoadCases(const std::string& path, std::vector<ReplayCase>& out) {
  std::ifstream in(path, std::ios::binary);
  if (!in) {
    std::fprintf(stderr, "replay: cannot open cases %s\n", path.c_str());
    return false;
  }
  std::string line;
  while (std::getline(in, line)) {
    if (!line.empty() && line.back() == '\r') line.pop_back();
    if (line.empty() || line[0] == '#') continue;
    auto parts = SplitTabs(line);
    if (parts.size() < 7) {
      std::fprintf(stderr, "replay: %s: expected >=7 tab-separated fields, got %zu\n",
                   line.c_str(), parts.size());
      return false;
    }
    ReplayCase c;
    c.id = Trim(parts[0]);
    c.keys = parts[1];
    c.context = Trim(parts[2]);
    c.must_contain = SplitSemi(parts[3]);
    c.must_not_contain = SplitSemi(parts[4]);
    c.category = Trim(parts[5]);
    c.anti_corruption = Trim(parts[6]) == "true" || Trim(parts[6]) == "1";
    if (parts.size() >= 8 && !Trim(parts[7]).empty()) c.profile = Trim(parts[7]);
    if (c.category != "positive" && c.category != "redline") {
      std::fprintf(stderr, "replay: case %s: bad category '%s'\n", c.id.c_str(),
                   c.category.c_str());
      return false;
    }
    out.push_back(std::move(c));
  }
  return true;
}

// Option set per case profile. Base = backend Settings defaults
// (jianpin=true, auto_correct=true, fuzzy=false, shuangpin=false).
PinyinOptions MakeOptions(const Dict& dict, const std::string& profile) {
  PinyinOptions op;
  op.syllable_pair_score = [&dict](const std::string& a, const std::string& b) {
    return dict.syllable_pair_score(a, b);
  };
  op.syllable_score = [&dict](const std::string& s) { return dict.syllable_score(s); };
  // Settings defaults the backend applies via apply_settings (PinyinOptions' own
  // auto_correct default is false, Settings.auto_correct is true).
  op.jianpin = true;
  op.auto_correct = true;
  if (profile == "fuzzy") op.fuzzy = true;
  if (profile == "shuangpin") op.shuangpin = true;
  if (profile != "default" && profile != "fuzzy" && profile != "shuangpin") {
    std::fprintf(stderr, "replay: unknown profile '%s'\n", profile.c_str());
    std::abort();
  }
  return op;
}

// Dictionary-level replay: replicates Backend::generate_raw -> generate_pure /
// generate_mixed (model-less) -> generate() charset conversion.
class DictReplay {
 public:
  bool Load(const std::string& assets_dir, const std::string& fixture) {
    if (!dict_.load(assets_dir + "/dict/ms_dict.tsv")) {
      std::fprintf(stderr, "replay: dict load failed (%s)\n", assets_dir.c_str());
      return false;
    }
    if (!ci_.load(assets_dir + "/pinyin/8105.dict.yaml",
                  assets_dir + "/pinyin/41448.dict.yaml", dict_)) {
      std::fprintf(stderr, "replay: char index load failed\n");
      return false;
    }
    if (!english_.load(assets_dir + "/dict/en_words.txt")) {
      std::fprintf(stderr, "replay: english lexicon missing; mixed input disabled\n");
    }
    charset_.load(assets_dir);
    lex_ = UserLexicon(true);  // LLM_IME_USER_LEXICON_V2 default = enabled
    if (!fixture.empty() && !lex_.Load(fixture)) {
      std::fprintf(stderr, "replay: fixture lexicon load failed (%s)\n", fixture.c_str());
      return false;
    }
    return true;
  }

  std::vector<Candidate> Generate(const std::string& keys, const std::string& context,
                                  const std::string& profile) {
    const PinyinOptions op = MakeOptions(dict_, profile);
    const std::string tail = context == "-" ? std::string() : LastUtf8(context, 64);
    std::vector<Candidate> cands;
    bool mixed = false;
    if (english_.loaded() && !op.shuangpin) {
      const bool english_context = EndsWithEnglishText(tail);
      // M33 camelCase pinned off: the personal settings.json must not steer the gate.
      auto split = SplitMixedInput(keys, english_, english_context, false);
      if (split && split->kind == MixedSplit::Kind::Literal && keys.size() <= 2 &&
          !english_context && IsShortEnglishWord(keys) && ShortKeyStrongChinese(keys, op)) {
        split.reset();
      }
      if (split) {
        MixedEnv env{dict_,
                     english_,
                     [this, &op](const std::string& segment_keys, bool) {
                       return engine_.generate(segment_keys, op, nullptr, nullptr, &lex_,
                                               nullptr);
                     },
                     [this, &op](const std::string& segment_keys, bool no_correct) {
                       PinyinOptions op2 = op;
                       if (no_correct) op2.auto_correct = false;
                       return PinyinSegmentations(segment_keys, op2);
                     },
                     &lex_, &tail};
        cands = BuildMixedCandidates(split->keys, *split, env);
        mixed = true;
      }
    }
    if (!mixed) {
      const auto segs = PinyinSegmentations(keys, op);
      cands = engine_.generate(keys, op, nullptr, nullptr, &lex_, &tail);
      AppendEnglishTail(keys, cands);
      RefineEnglishFirst(keys, cands, segs, tail, op);
    }
    charset_.convert_candidates("simplified", cands);
    return cands;
  }

 private:
  // Mirrors Backend::short_key_has_strong_chinese_word.
  bool ShortKeyStrongChinese(const std::string& keys, const PinyinOptions& op) {
    const auto segs = PinyinSegmentations(keys, op);
    if (segs.empty() || segs[0].groups.size() < 2) return false;
    std::vector<std::string> primary;
    SyllableLattice lattice;
    bool has_alt = false;
    for (const auto& group : segs[0].groups) {
      if (group.empty()) return false;
      primary.push_back(group[0].ind);
      std::unordered_set<std::string> set;
      for (const auto& item : group) set.insert(item.ind);
      if (set.size() > 1) has_alt = true;
      lattice.push_back(std::move(set));
    }
    auto hits = dict_.lookup_words(primary, 1, has_alt ? &lattice : nullptr);
    if (hits.empty()) return false;
    return hits[0].syllables.size() == segs[0].groups.size() && hits[0].freq >= 200000.0;
  }

  // Mirrors Backend::append_english_tail.
  void AppendEnglishTail(const std::string& keys, std::vector<Candidate>& cands) {
    if (!english_.loaded() || keys.size() < 2 || !english_.contains(keys)) return;
    for (const auto& cand : cands) {
      if (cand.word == keys) return;
    }
    Candidate tail;
    tail.word = keys;
    tail.score = 0.000005;
    tail.pinyin = {keys};
    tail.preedit = keys;
    tail.consumed_keys = keys.size();
    cands.push_back(std::move(tail));
  }

  // Mirrors Backend::refine_english_first without the model prior (no engine):
  // the last_result_ size check is false, so the prior gate never applies.
  void RefineEnglishFirst(const std::string& keys, std::vector<Candidate>& cands,
                          const std::vector<PinyinSegmentation>& segs,
                          const std::string& tail, const PinyinOptions& op) {
    if (!english_.loaded() || op.shuangpin) return;
    if (keys.size() < 3) return;
    for (char c : keys) {
      if (c < 'a' || c > 'z') return;
    }
    if (!english_.contains(keys) || !IsFullPinyin(keys)) return;
    if (!EndsWithEnglishText(tail)) return;
    for (std::size_t i = 0; i < cands.size(); ++i) {
      if (cands[i].word != keys) continue;
      Candidate english = std::move(cands[i]);
      english.score = 1.0;
      cands.erase(cands.begin() + static_cast<std::ptrdiff_t>(i));
      cands.insert(cands.begin(), std::move(english));
      return;
    }
    (void)segs;
  }

  Dict dict_;
  CharIndex ci_;
  EnglishLexicon english_;
  CharsetConverter charset_;
  UserLexicon lex_{false};
  CandidateEngine engine_{dict_, ci_, nullptr};
};

struct Metrics {
  std::size_t positive = 0;
  std::size_t acc1 = 0;
  std::size_t hit5 = 0;
  std::size_t redline_cases = 0;
  std::size_t redline_fires = 0;
};

std::vector<std::string> Window(std::vector<std::string> words) {
  words.resize(std::min(words.size(), kWindow));
  return words;
}

std::string JoinWindow(const std::vector<std::string>& words) {
  std::string out;
  for (std::size_t i = 0; i < words.size(); ++i) {
    if (i) out += "|";
    out += words[i];
  }
  return out;
}

struct Baseline {
  std::unordered_map<std::string, std::string> kv;
  bool present = false;
};

bool LoadBaseline(const std::string& path, Baseline& out) {
  std::ifstream in(path, std::ios::binary);
  if (!in) return false;
  std::string line;
  while (std::getline(in, line)) {
    if (!line.empty() && line.back() == '\r') line.pop_back();
    if (line.empty() || line[0] == '#') continue;
    const std::size_t eq = line.find('=');
    if (eq == std::string::npos) continue;
    out.kv[Trim(line.substr(0, eq))] = Trim(line.substr(eq + 1));
  }
  out.present = true;
  return true;
}

std::string BaseValue(const Baseline& b, const std::string& key, const std::string& fallback) {
  auto it = b.kv.find(key);
  return it == b.kv.end() ? fallback : it->second;
}

std::size_t BaseCount(const Baseline& b, const std::string& key) {
  const std::string raw = BaseValue(b, key, "");
  if (raw.empty() || raw == "-") return 0;
  return static_cast<std::size_t>(std::strtoull(raw.c_str(), nullptr, 10));
}

bool WriteBaseline(const std::string& path, const std::string& recorded_from,
                   const Metrics& dict, const Metrics& model, bool model_ran) {
  std::ofstream out(path, std::ios::binary | std::ios::trunc);
  if (!out) {
    std::fprintf(stderr, "replay: cannot write baseline %s\n", path.c_str());
    return false;
  }
  out << "# M31 replay-gate baseline (KEY=VALUE, '#' comments).\n";
  out << "# Gate: exit non-zero when dict-level Acc@1 falls below acc1 or redline_fires\n";
  out << "# rises above redline_fires; model-level fires gate the same way when the model runs.\n";
  out << "recorded_at=" << BeijingStamp() << "\n";
  out << "recorded_from=" << recorded_from << "\n";
  out << "positive=" << dict.positive << "\n";
  out << "acc1=" << dict.acc1 << "\n";
  out << "hit5=" << dict.hit5 << "\n";
  out << "redline_cases=" << dict.redline_cases << "\n";
  out << "redline_fires=" << dict.redline_fires << "\n";
  out << "model=" << (model_ran ? "run" : "skipped") << "\n";
  out << "model_acc1=" << (model_ran ? std::to_string(model.acc1) : "-") << "\n";
  out << "model_hit5=" << (model_ran ? std::to_string(model.hit5) : "-") << "\n";
  out << "model_redline_cases=" << (model_ran ? std::to_string(model.redline_cases) : "-") << "\n";
  out << "model_redline_fires=" << (model_ran ? std::to_string(model.redline_fires) : "-") << "\n";
  return true;
}

// Model-level replay: real Backend, commit context then candidates per case on the
// default session (reset between cases). Runs only for an existing .gguf; otherwise
// skipped with a reason.
bool RunModelLevel(const std::string& assets_dir,
                   const std::vector<ReplayCase>& cases,
                   std::vector<std::vector<std::string>>& words_out, std::string& skip_reason) {
  const char* env = std::getenv("LLM_IME_MODEL_PATH");
  const std::string raw = env != nullptr ? env : "";
  if (raw.empty()) {
    skip_reason = "LLM_IME_MODEL_PATH unset";
    return false;
  }
  const fs::path path(raw);
  if (!fs::exists(path)) {
    skip_reason = "LLM_IME_MODEL_PATH does not exist: " + raw;
    return false;
  }
  std::string ext = path.extension().string();
  std::transform(ext.begin(), ext.end(), ext.begin(),
                 [](unsigned char c) { return static_cast<char>(std::tolower(c)); });
  if (ext != ".gguf") {
    skip_reason = "LLM_IME_MODEL_PATH is not a .gguf file: " + raw;
    return false;
  }

  // Isolated temp data dir (never the live %LOCALAPPDATA% data dir).
  char temp[MAX_PATH] = {};
  GetTempPathA(MAX_PATH, temp);
  const fs::path data_dir =
      fs::path(temp) / ("llm-ime-replay-gate-" + std::to_string(GetCurrentProcessId()));
  fs::create_directories(data_dir);

  // SelectDevice before llama_backend_init (device env must be set first), and the
  // Backend (KV/model lifetime) must die before llama_backend_free. Device follows
  // LLM_IME_DEVICE like main.cpp (auto picks the energy-efficient default).
  const DeviceInfo device = SelectDevice(ResolveDevicePreference());
  llama_backend_init();
  {
    Backend backend;
    backend.set_user_words_path((data_dir / "user-words.json").string());
    if (!backend.init(raw, device, assets_dir, 4096, 1)) {
      llama_backend_free();
      std::error_code ec;
      fs::remove_all(data_dir, ec);
      skip_reason = "backend init failed for " + raw;
      return false;
    }
    std::printf("model-level mode: %s (device=%s, data_dir=%s)\n", raw.c_str(),
                DeviceKindName(device.kind), data_dir.string().c_str());

    for (const auto& c : cases) {
      Settings st;  // backend Settings defaults; only profile flags differ
      st.fuzzy = c.profile == "fuzzy";
      st.shuangpin = c.profile == "shuangpin";
      const char* no_apply = std::getenv("LLM_IME_REPLAY_APPLY");
      if (no_apply == nullptr || std::string(no_apply) != "0") backend.apply_settings(st);
      std::fprintf(stderr, "model case %s (profile=%s)\n", c.id.c_str(), c.profile.c_str());
      // Per-case isolation stays on the default session: reset restores the
      // prompt-only KV and clears the committed tail transactionally (no KV
      // snapshot / session switch — P1-1 crashed in that path), then commit
      // re-establishes the case context before candidates.
      const char* no_reset = std::getenv("LLM_IME_REPLAY_RESET");
      if (no_reset == nullptr || std::string(no_reset) != "0") {
        Request reset;
        reset.type = "reset";
        backend.dispatch(reset, false);
      }
      if (c.context != "-") {
        Request commit;
        commit.type = "commit";
        commit.text = c.context;
        commit.new_ = true;
        commit.learn = false;
        backend.dispatch(commit, false);
      }
      Request query;
      query.type = "candidates";
      query.keys = c.keys;
      query.format = "json";
      const MsgValue resp = backend.dispatch(query, false);
      std::vector<std::string> words;
      const MsgValue* arr = resp.Find("candidates");
      if (arr != nullptr) {
        // json-branch items are Maps; MsgString takes the leaf String value.
        for (const auto& item : arr->items) {
          if (const MsgValue* w = item.Find("word")) words.push_back(w->text);
        }
      }
      std::fprintf(stderr, "trace: parsed %zu words\n", words.size());
      words_out.push_back(std::move(words));
    }
  }
  llama_backend_free();
  std::error_code ec;
  fs::remove_all(data_dir, ec);
  return true;
}

Metrics Evaluate(const std::vector<ReplayCase>& cases,
                 const std::vector<std::vector<std::string>>& words_all,
                 const char* level) {
  Metrics metrics;
  for (std::size_t i = 0; i < cases.size(); ++i) {
    const ReplayCase& c = cases[i];
    const std::vector<std::string> window = Window(words_all[i]);
    const std::string top = JoinWindow(window);
    if (c.category == "positive") {
      ++metrics.positive;
      const bool acc1 = !window.empty() && !c.must_contain.empty() &&
                        Contains(c.must_contain, window[0]);
      bool hit5 = false;
      for (const auto& w : c.must_contain) {
        if (Contains(window, w)) hit5 = true;
      }
      metrics.acc1 += acc1 ? 1 : 0;
      metrics.hit5 += hit5 ? 1 : 0;
      std::printf("%s %-16s %-9s keys=%-32s ctx=%-12s profile=%-10s top%d=[%s] %s\n", level,
                  c.id.c_str(), c.category.c_str(), c.keys.c_str(), c.context.c_str(),
                  c.profile.c_str(), static_cast<int>(window.size()), top.c_str(),
                  acc1 ? "ACC1" : (hit5 ? "HIT5" : "MISS"));
    } else {
      ++metrics.redline_cases;
      bool fired = false;
      for (const auto& w : c.must_not_contain) {
        if (Contains(window, w)) fired = true;
      }
      metrics.redline_fires += fired ? 1 : 0;
      std::printf("%s %-16s %-9s keys=%-32s ctx=%-12s profile=%-10s top%d=[%s] %s\n", level,
                  c.id.c_str(), c.category.c_str(), c.keys.c_str(), c.context.c_str(),
                  c.profile.c_str(), static_cast<int>(window.size()), top.c_str(),
                  fired ? "FIRE" : (c.anti_corruption ? "INTACT" : "PASS"));
    }
  }
  return metrics;
}

}  // namespace

int main(int argc, char** argv) {
  bool record = false;
  std::string recorded_from = "main";
  std::vector<std::string> positional;
  for (int i = 1; i < argc; ++i) {
    const std::string arg = argv[i];
    if (arg == "--record") {
      record = true;
      if (i + 1 < argc && argv[i + 1][0] != '-') recorded_from = argv[++i];
    } else {
      positional.push_back(arg);
    }
  }
  const std::string cases_path =
      positional.size() > 0 ? positional[0] : LLM_IME_REPLAY_CASES;
  const std::string assets_dir =
      positional.size() > 1 ? positional[1] : LLM_IME_REPLAY_ASSETS;
  const std::string baseline_path =
      positional.size() > 2 ? positional[2] : LLM_IME_REPLAY_BASELINE;

  std::setvbuf(stdout, nullptr, _IONBF, 0);  // exact crash point in redirected logs

  // Pin CamelCaseEnglish off regardless of the personal settings.json: the model
  // phase's Backend consults CamelCaseEnglishEnabled() through DefaultSettingsPath,
  // which honours LLM_IME_DATA_DIR; a temp dir without settings.json yields the
  // built-in defaults (camel off). The dict phase passes explicit false as well.
  // Same path as RunModelLevel's isolated data dir (removed at model exit); the
  // scope guard cleans it on every exit path.
  char temp_root[MAX_PATH] = {};
  GetTempPathA(MAX_PATH, temp_root);
  const fs::path pinned_data_dir =
      fs::path(temp_root) / ("llm-ime-replay-gate-" + std::to_string(GetCurrentProcessId()));
  fs::create_directories(pinned_data_dir);
  SetEnvironmentVariableA("LLM_IME_DATA_DIR", pinned_data_dir.string().c_str());
  struct RemoveOnExit {
    fs::path dir;
    ~RemoveOnExit() {
      std::error_code ec;
      fs::remove_all(dir, ec);
    }
  } remove_pinned_dir{pinned_data_dir};

  std::vector<ReplayCase> cases;
  if (!LoadCases(cases_path, cases) || cases.empty()) {
    std::fprintf(stderr, "replay: no cases loaded from %s\n", cases_path.c_str());
    return 2;
  }
  for (const auto& c : cases) {
    if (c.profile != "default" && c.profile != "fuzzy" && c.profile != "shuangpin") {
      std::fprintf(stderr, "replay: case %s: unknown profile '%s'\n", c.id.c_str(),
                   c.profile.c_str());
      return 2;
    }
  }

  // LLM_IME_REPLAY_DICT=0 skips the dictionary phase (diagnostic bisect knob).
  const char* no_dict = std::getenv("LLM_IME_REPLAY_DICT");
  const bool dict_phase = no_dict == nullptr || std::string(no_dict) != "0";

  Metrics dict_metrics;
  if (dict_phase) {
    DictReplay dict_replay;
    const std::string fixture = LLM_IME_REPLAY_FIXTURE;
    if (!dict_replay.Load(assets_dir, fixture)) return 2;

    std::printf("== M31 replay gate ==\ncases=%zu assets=%s fixture=%s\n", cases.size(),
                assets_dir.c_str(), fixture.c_str());
    std::printf("-- dictionary level --\n");
    std::vector<std::vector<std::string>> dict_words;
    dict_words.reserve(cases.size());
    for (const auto& c : cases) {
      std::vector<std::string> words;
      for (const auto& cand : dict_replay.Generate(c.keys, c.context, c.profile)) {
        words.push_back(cand.word);
      }
      dict_words.push_back(std::move(words));
    }
    dict_metrics = Evaluate(cases, dict_words, "dict");
    std::printf("SUMMARY dict: positive=%zu acc1=%zu/%zu hit5=%zu/%zu redline_cases=%zu "
                "redline_fires=%zu\n",
                dict_metrics.positive, dict_metrics.acc1, dict_metrics.positive,
                dict_metrics.hit5, dict_metrics.positive, dict_metrics.redline_cases,
                dict_metrics.redline_fires);
  } else {
    std::printf("== M31 replay gate ==\ncases=%zu assets=%s\n", cases.size(),
                assets_dir.c_str());
    std::printf("-- dictionary level: skipped (LLM_IME_REPLAY_DICT=0) --\n");
  }

  // Model level: only with an existing GGUF, otherwise skipped with a message.
  Metrics model_metrics;
  bool model_ran = false;
  std::string skip_reason;
  std::vector<std::vector<std::string>> model_words;
  if (RunModelLevel(assets_dir, cases, model_words, skip_reason)) {
    model_ran = true;
    std::printf("-- model level --\n");
    model_metrics = Evaluate(cases, model_words, "model");
    std::printf("SUMMARY model: positive=%zu acc1=%zu/%zu hit5=%zu/%zu redline_cases=%zu "
                "redline_fires=%zu\n",
                model_metrics.positive, model_metrics.acc1, model_metrics.positive,
                model_metrics.hit5, model_metrics.positive, model_metrics.redline_cases,
                model_metrics.redline_fires);
  } else {
    std::printf("-- model level: skipped (%s) --\n", skip_reason.c_str());
  }

  if (record) {
    if (!WriteBaseline(baseline_path, recorded_from, dict_metrics, model_metrics, model_ran)) {
      return 2;
    }
    std::printf("baseline written: %s (recorded_from=%s)\n", baseline_path.c_str(),
                recorded_from.c_str());
    return 0;
  }

  Baseline baseline;
  if (!LoadBaseline(baseline_path, baseline)) {
    std::fprintf(stderr, "replay: baseline missing: %s (run --record to create)\n",
                 baseline_path.c_str());
    return 2;
  }
  const std::size_t base_acc1 = BaseCount(baseline, "acc1");
  const std::size_t base_fires = BaseCount(baseline, "redline_fires");
  const bool base_model = BaseValue(baseline, "model", "skipped") == "run";
  const std::size_t base_model_fires = BaseCount(baseline, "model_redline_fires");
  const std::size_t base_model_acc1 = BaseCount(baseline, "model_acc1");

  bool fail = dict_metrics.acc1 < base_acc1 || dict_metrics.redline_fires > base_fires;
  std::printf("GATE dict: acc1 %zu>=%zu? %s | redline_fires %zu<=%zu? %s\n",
              dict_metrics.acc1, base_acc1, dict_metrics.acc1 >= base_acc1 ? "ok" : "LOW",
              dict_metrics.redline_fires, base_fires,
              dict_metrics.redline_fires <= base_fires ? "ok" : "FIRED");
  if (model_ran) {
    const bool fires_ok = model_metrics.redline_fires <= (base_model ? base_model_fires : 0);
    const bool acc_ok = !base_model || model_metrics.acc1 >= base_model_acc1;
    fail = fail || !fires_ok || !acc_ok;
    std::printf("GATE model: redline_fires %zu<=%zu? %s | acc1 %zu>=%zu? %s\n",
                model_metrics.redline_fires, base_model ? base_model_fires : 0,
                fires_ok ? "ok" : "FIRED", model_metrics.acc1, base_model_acc1,
                acc_ok ? "ok" : "LOW");
  }
  std::printf("GATE %s\n", fail ? "FAIL" : "PASS");
  return fail ? 1 : 0;
}