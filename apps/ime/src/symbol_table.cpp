#include "llm_ime/symbol_table.h"

#include <algorithm>
#include <array>
#include <charconv>
#include <string>
#include <string_view>

namespace llm_ime {
namespace {

struct SymbolNameEntry {
  const char* name;
  const char* aliases;
  const wchar_t* word;
};

const std::vector<SymbolNameEntry>& NameTable() {
  static const std::vector<SymbolNameEntry> table = {
      {"alpha", "aerfa", L"α"}, {"alpha", "aerfa", L"Α"},
      {"beta", "beita", L"β"}, {"beta", "beita", L"Β"},
      {"gamma", "gama", L"γ"}, {"gamma", "gama", L"Γ"},
      {"delta", "deerta", L"δ"}, {"delta", "deerta", L"Δ"},
      {"epsilon", "epsilon", L"ε"}, {"epsilon", "epsilon", L"Ε"},
      {"zeta", "zeta", L"ζ"}, {"zeta", "zeta", L"Ζ"},
      {"eta", "eta", L"η"}, {"eta", "eta", L"Η"},
      {"theta", "xita", L"θ"}, {"theta", "xita", L"Θ"},
      {"iota", "iota", L"ι"}, {"iota", "iota", L"Ι"},
      {"kappa", "kappa", L"κ"}, {"kappa", "kappa", L"Κ"},
      {"lambda", "lamuda", L"λ"}, {"lambda", "lamuda", L"Λ"},
      {"mu", "miu", L"μ"}, {"mu", "miu", L"Μ"},
      {"nu", "nu", L"ν"}, {"nu", "nu", L"Ν"},
      {"xi", "xi", L"ξ"}, {"xi", "xi", L"Ξ"},
      {"omicron", "omicron", L"ο"}, {"omicron", "omicron", L"Ο"},
      {"pi", "pai", L"π"}, {"pi", "pai", L"Π"},
      {"rho", "rho", L"ρ"}, {"rho", "rho", L"Ρ"},
      {"sigma", "xigema", L"σ"}, {"sigma", "xigema", L"Σ"},
      {"sigmaf", "finalsigma", L"ς"},
      {"tau", "tau", L"τ"}, {"tau", "tau", L"Τ"},
      {"upsilon", "upsilon", L"υ"}, {"upsilon", "upsilon", L"Υ"},
      {"phi", "phi", L"φ"}, {"phi", "phi", L"Φ"},
      {"chi", "chi", L"χ"}, {"chi", "chi", L"Χ"},
      {"psi", "psi", L"ψ"}, {"psi", "psi", L"Ψ"},
      {"omega", "oumijia", L"ω"}, {"omega", "oumijia", L"Ω"},
      {"cheng", "times multiply", L"×"},
      {"chu", "divide", L"÷"},
      {"jia", "plus add", L"＋"},
      {"jian", "minus subtract", L"－"},
      {"dengyu", "equal", L"＝"},
      {"budengyu", "notequal", L"≠"},
      {"dayu", "greater", L"＞"},
      {"xiaoyu", "less", L"＜"},
      {"yuedengyu", "approximately", L"≈"},
      {"zhengfu", "plusminus", L"±"},
      {"wuqiong", "infinity", L"∞"},
      {"du", "degree", L"°"},
      {"pingfang", "square", L"²"},
      {"lifang", "cube", L"³"},
      {"kaifang", "sqrt radical", L"√"},
      {"sheshi", "celsius", L"℃"},
      {"huashi", "fahrenheit", L"℉"},
      {"baifen", "percent", L"%"},
      {"qianfen", "permille", L"‰"},
      {"aite", "at", L"@"},
      {"jing", "hash", L"#"},
      {"meiyuan", "dollar", L"$"},
      {"ouyuan", "euro", L"€"},
      {"renminbi", "rmb yuan", L"¥"},
      {"bang", "pound", L"£"},
      {"and", "ampersand", L"&"},
      {"xiegang", "slash", L"/"},
      {"fanxiegang", "backslash", L"\\"},
      {"shuxian", "bar pipe", L"|"},
      {"zuojian", "leftarrow", L"←"},
      {"youjian", "rightarrow", L"→"},
      {"shuangxiang", "leftrightarrow", L"↔"},
      {"yi", "one", L"一"},
      {"er", "two", L"二"},
      {"san", "three", L"三"},
      {"si", "four", L"四"},
      {"wu", "five", L"五"},
      {"liu", "six", L"六"},
      {"qi", "seven", L"七"},
      {"ba", "eight", L"八"},
      {"jiu", "nine", L"九"},
      {"shi", "ten", L"十"},
      {"bai", "hundred", L"百"},
      {"qian", "thousand", L"千"},
      {"wan", "tenthousand", L"万"},
      {"mi", "meter", L"m"},
      {"gongjin", "kilogram", L"kg"},
      {"gongli", "kilometer", L"km"},
      {"miao", "second", L"s"},
      {"fen", "minute", L"min"},
      {"xiaoshi", "hour", L"h"},
      {"jiao", "angle", L"∠"},
      {"pingxing", "parallel", L"∥"},
      {"chuizhi", "perpendicular", L"⊥"},
      {"sanjiao", "triangle", L"△"},
      {"yuan", "circle", L"○"},
      {"zhengfang", "square", L"□"},
      {"lingxing", "diamond", L"◇"},
      {"dunhao", "enumeration", L"、"},
      {"juhao", "period", L"。"},
      {"douhao", "comma", L"，"},
      {"wenhao", "question", L"？"},
      {"gantan", "exclamation", L"！"},
      {"maohao", "colon", L"："},
      {"fenhao", "semicolon", L"；"},
      {"shuangyin", "leftdoublequote", L"“"},
      {"shuangyin", "rightdoublequote", L"”"},
      {"danyin", "leftsinglequote", L"‘"},
      {"danyin", "rightsinglequote", L"’"},
      {"shu", "leftbooktitle", L"《"},
      {"shu", "rightbooktitle", L"》"},
      {"kuohao", "leftparen", L"（"},
      {"kuohao", "rightparen", L"）"},
      {"fangkuo", "leftbracket", L"【"},
      {"fangkuo", "rightbracket", L"】"},
      {"shenglue", "ellipsis", L"……"},
      {"pozhe", "emdash", L"——"},
  };
  return table;
}

bool HasPrefix(std::string_view value, std::string_view prefix) {
  return value.size() >= prefix.size() && value.substr(0, prefix.size()) == prefix;
}

bool Matches(const SymbolNameEntry& entry, std::string_view query) {
  if (HasPrefix(entry.name, query)) return true;
  std::string_view aliases(entry.aliases);
  while (!aliases.empty()) {
    const std::size_t space = aliases.find(' ');
    const std::string_view alias = aliases.substr(0, space);
    if (HasPrefix(alias, query)) return true;
    if (space == std::string_view::npos) break;
    aliases.remove_prefix(space + 1);
  }
  return false;
}

bool ExactMatches(const SymbolNameEntry& entry, std::string_view query) {
  if (entry.name == query) return true;
  std::string_view aliases(entry.aliases);
  while (!aliases.empty()) {
    const std::size_t space = aliases.find(' ');
    if (aliases.substr(0, space) == query) return true;
    if (space == std::string_view::npos) break;
    aliases.remove_prefix(space + 1);
  }
  return false;
}

const std::array<wchar_t, 10>& ChineseDigits() {
  static const std::array<wchar_t, 10> digits = {
      L'零', L'一', L'二', L'三', L'四', L'五', L'六', L'七', L'八', L'九'};
  return digits;
}

std::wstring ChineseTwoDigits(int value) {
  const auto& digits = ChineseDigits();
  if (value < 10) return std::wstring(1, digits[value]);
  std::wstring result;
  if (value >= 20) result.push_back(digits[value / 10]);
  result.push_back(L'十');
  if (value % 10 != 0) result.push_back(digits[value % 10]);
  return result;
}

std::wstring ChineseThreeDigits(int value) {
  const auto& digits = ChineseDigits();
  std::wstring result(1, digits[value / 100]);
  result.push_back(L'百');
  const int remainder = value % 100;
  if (remainder == 0) return result;
  if (remainder < 10) result.push_back(L'零');
  result += ChineseTwoDigits(remainder);
  return result;
}

std::wstring ChineseNumber(int value) {
  if (value == 0) return L"零";
  if (value == 10000) return L"一万";
  if (value < 100) return ChineseTwoDigits(value);
  if (value < 1000) return ChineseThreeDigits(value);
  const auto& digits = ChineseDigits();
  std::wstring result(1, digits[value / 1000]);
  result.push_back(L'千');
  const int remainder = value % 1000;
  if (remainder == 0) return result;
  if (remainder < 100) result.push_back(L'零');
  result += ChineseThreeDigits(remainder);
  return result;
}

std::wstring FullWidthNumber(int value) {
  const std::string ascii = std::to_string(value);
  std::wstring result;
  result.reserve(ascii.size());
  for (const char ch : ascii) result.push_back(static_cast<wchar_t>(ch - '0' + 0xff10));
  return result;
}

std::wstring RomanNumber(int value) {
  static const std::array<const wchar_t*, 12> precomposed = {
      L"Ⅰ", L"Ⅱ", L"Ⅲ", L"Ⅳ", L"Ⅴ", L"Ⅵ",
      L"Ⅶ", L"Ⅷ", L"Ⅸ", L"Ⅹ", L"Ⅺ", L"Ⅻ"};
  if (value <= 12) return precomposed[value - 1];
  struct RomanValue {
    int value;
    const wchar_t* text;
  };
  static const RomanValue values[] = {
      {1000, L"Ⅿ"}, {900, L"ⅭⅯ"}, {500, L"Ⅾ"}, {400, L"ⅭⅮ"},
      {100, L"Ⅽ"}, {90, L"ⅩⅭ"}, {50, L"Ⅼ"}, {40, L"ⅩⅬ"},
      {10, L"Ⅹ"}, {9, L"ⅠⅩ"}, {5, L"Ⅴ"}, {4, L"ⅠⅤ"}, {1, L"Ⅰ"},
  };
  std::wstring result;
  for (const auto& entry : values) {
    while (value >= entry.value) {
      result += entry.text;
      value -= entry.value;
    }
  }
  return result;
}

const std::array<const wchar_t*, 21>& CircledNumbers() {
  static const std::array<const wchar_t*, 21> numbers = {
      L"⓪", L"①", L"②", L"③", L"④", L"⑤", L"⑥", L"⑦", L"⑧", L"⑨", L"⑩",
      L"⑪", L"⑫", L"⑬", L"⑭", L"⑮", L"⑯", L"⑰", L"⑱", L"⑲", L"⑳"};
  return numbers;
}

std::vector<Candidate> NumberCandidates(int value, std::size_t consumed_keys) {
  std::vector<Candidate> candidates;
  candidates.push_back({std::to_wstring(value), consumed_keys});
  if (value <= 20) candidates.push_back({CircledNumbers()[value], consumed_keys});
  if (value > 0) candidates.push_back({RomanNumber(value), consumed_keys});
  candidates.push_back({ChineseNumber(value), consumed_keys});
  candidates.push_back({FullWidthNumber(value), consumed_keys});
  return candidates;
}

bool IsOneOf(std::string_view name, std::initializer_list<std::string_view> values) {
  return std::find(values.begin(), values.end(), name) != values.end();
}

std::string_view CategoryForEntry(const SymbolNameEntry& entry) {
  if (IsOneOf(entry.name, {"alpha", "beta", "gamma", "delta", "epsilon", "zeta",
                           "eta", "theta", "iota", "kappa", "lambda", "mu", "nu",
                           "xi", "omicron", "pi", "rho", "sigma", "sigmaf", "tau",
                           "upsilon", "phi", "chi", "psi", "omega"})) {
    return "zm";
  }
  if (IsOneOf(entry.name, {"jiao", "pingxing", "chuizhi", "sanjiao", "yuan",
                           "zhengfang", "lingxing", "du"})) {
    return "jh";
  }
  if (IsOneOf(entry.name, {"cheng", "chu", "jia", "jian", "dengyu", "budengyu",
                           "dayu", "xiaoyu", "yuedengyu", "zhengfu", "wuqiong",
                           "pingfang", "lifang", "kaifang"})) {
    return "sx";
  }
  if (IsOneOf(entry.name, {"sheshi", "huashi", "baifen", "qianfen", "mi", "gongjin",
                           "gongli", "miao", "fen", "xiaoshi"})) {
    return "dw";
  }
  if (IsOneOf(entry.name, {"yi", "er", "san", "si", "wu", "liu", "qi", "ba", "jiu",
                           "shi", "bai", "qian", "wan"})) {
    return "xh";
  }
  if (IsOneOf(entry.name, {"dunhao", "juhao", "douhao", "wenhao", "gantan", "maohao",
                           "fenhao", "shuangyin", "danyin", "shu", "kuohao", "fangkuo",
                           "shenglue", "pozhe"})) {
    return "bd";
  }
  return "ts";
}

int NumberNameValue(std::string_view name) {
  struct NumberName {
    std::string_view name;
    int value;
  };
  static const NumberName names[] = {
      {"yi", 1}, {"er", 2}, {"san", 3}, {"si", 4}, {"wu", 5},
      {"liu", 6}, {"qi", 7}, {"ba", 8}, {"jiu", 9}, {"shi", 10},
      {"shiyi", 11}, {"shier", 12}, {"ershi", 20}, {"sanshi", 30},
      {"sishi", 40}, {"wushi", 50}, {"liushi", 60}, {"qishi", 70},
      {"bashi", 80}, {"jiushi", 90}, {"bai", 100}, {"qian", 1000},
      {"wan", 10000},
  };
  for (const auto& entry : names) {
    if (entry.name == name) return entry.value;
  }
  return -1;
}

}  // namespace

std::vector<Candidate> QuerySymbolCandidates(SpecialInputMode mode,
                                             std::string_view query,
                                             std::size_t consumed_keys) {
  std::vector<Candidate> candidates;
  if (mode == SpecialInputMode::Numbers) {
    if (query.empty()) return NumberCandidates(1, consumed_keys);
    int value = 0;
    const auto result = std::from_chars(query.data(), query.data() + query.size(), value);
    if (result.ec != std::errc() || result.ptr != query.data() + query.size() ||
        value > 10000) {
      return candidates;
    }
    return NumberCandidates(value, consumed_keys);
  }
  if (mode != SpecialInputMode::Symbols) return candidates;

  if (query.empty()) {
    static const std::string_view defaults[] = {
        "alpha", "beta", "gamma", "delta", "pi", "cheng", "chu", "zhengfu", "wuqiong"};
    for (const auto& entry : NameTable()) {
      if (std::find(std::begin(defaults), std::end(defaults), entry.name) !=
          std::end(defaults)) {
        candidates.push_back({entry.word, consumed_keys});
      }
    }
    return candidates;
  }
  for (const auto& entry : NameTable()) {
    if (Matches(entry, query)) candidates.push_back({entry.word, consumed_keys});
  }
  return candidates;
}

std::vector<Candidate> QuerySymbolCategoryCandidates(std::string_view category,
                                                      std::size_t consumed_keys) {
  std::vector<Candidate> candidates;
  if (category == "xh") {
    for (int value = 1; value <= 10; ++value) {
      auto variants = NumberCandidates(value, consumed_keys);
      candidates.insert(candidates.end(), variants.begin(), variants.end());
    }
  }
  for (const auto& entry : NameTable()) {
    if (CategoryForEntry(entry) == category) {
      candidates.push_back({entry.word, consumed_keys});
    }
  }
  if (category == "zm") {
    static const std::array<const wchar_t*, 37> bopomofo = {
        L"ㄅ", L"ㄆ", L"ㄇ", L"ㄈ", L"ㄉ", L"ㄊ", L"ㄋ", L"ㄌ", L"ㄍ", L"ㄎ",
        L"ㄏ", L"ㄐ", L"ㄑ", L"ㄒ", L"ㄓ", L"ㄔ", L"ㄕ", L"ㄖ", L"ㄗ", L"ㄘ",
        L"ㄙ", L"ㄚ", L"ㄛ", L"ㄜ", L"ㄝ", L"ㄞ", L"ㄟ", L"ㄠ", L"ㄡ", L"ㄢ",
        L"ㄣ", L"ㄤ", L"ㄥ", L"ㄦ", L"ㄧ", L"ㄨ", L"ㄩ"};
    for (const wchar_t* symbol : bopomofo) {
      candidates.push_back({symbol, consumed_keys});
    }
  }
  return candidates;
}

std::vector<Candidate> MergeInlineSymbolCandidates(
    std::string_view raw_keys, std::vector<Candidate> backend_candidates,
    bool enabled) {
  if (!enabled || raw_keys.empty()) return backend_candidates;
  std::vector<Candidate> result = std::move(backend_candidates);
  std::vector<Candidate> variants;
  const int number = NumberNameValue(raw_keys);
  if (number > 0) {
    variants.push_back({ChineseNumber(number), raw_keys.size()});
    if (number <= 20) variants.push_back({CircledNumbers()[number], raw_keys.size()});
    variants.push_back({RomanNumber(number), raw_keys.size()});
    variants.push_back({std::to_wstring(number), raw_keys.size()});
    variants.push_back({FullWidthNumber(number), raw_keys.size()});
  } else {
    for (const auto& entry : NameTable()) {
      if (ExactMatches(entry, raw_keys)) {
        variants.push_back({entry.word, raw_keys.size()});
      }
    }
  }

  const auto insert = [&result](std::size_t position, Candidate candidate) {
    const auto duplicate = std::find_if(
        result.begin(), result.end(), [&](const Candidate& existing) {
          return existing.word == candidate.word;
        });
    if (duplicate != result.end()) return;
    candidate.local = true;
    result.insert(result.begin() + std::min(position, result.size()),
                  std::move(candidate));
  };
  if (number > 0) {
    static const std::size_t positions[] = {2, 4, 5, 7, 9};
    for (std::size_t index = 0; index < variants.size(); ++index) {
      insert(positions[index], std::move(variants[index]));
    }
  } else {
    for (std::size_t index = 0; index < variants.size(); ++index) {
      insert(2 + index, std::move(variants[index]));
    }
  }
  return result;
}

}  // namespace llm_ime
