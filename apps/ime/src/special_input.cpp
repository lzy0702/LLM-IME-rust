#include "llm_ime/special_input.h"

#include "llm_ime/symbol_table.h"

#include <algorithm>
#include <array>
#include <charconv>
#include <cmath>
#include <cstdlib>
#include <iomanip>
#include <limits>
#include <sstream>
#include <string>
#include <string_view>
#include <vector>

namespace llm_ime {
namespace {

struct TextEntry {
  const char* pattern;
  const wchar_t* word;
};

Candidate LocalCandidate(std::wstring word, std::size_t consumed,
                         bool informational = false) {
  Candidate candidate;
  candidate.word = std::move(word);
  candidate.consumed_keys = consumed;
  candidate.local = true;
  candidate.informational = informational;
  return candidate;
}

std::vector<Candidate> Hints(SpecialInputMode mode, std::size_t consumed) {
  if (mode == SpecialInputMode::Symbols) {
    return {LocalCandidate(
        L"U模式输入。支持笔画（h/横，s/竖，p/撇，n/捺，z/折）、拆分（水+水+水=>淼）、"
        L"笔画拆分混合输入，以及符号（uudw：单位，uuxh：序号，uuts：特殊，uubd：标点，"
        L"uusx：数学，uujh：几何，uuzm：字母）输入。",
        consumed, true)};
  }
  return {LocalCandidate(
      L"V模式输入。支持多种格式的数字（v123：一百二十三）、日期（v2016.8.8：2016年8月8日）、"
      L"时间（v12:34：十二时三十四分）以及公式（v1+2：3）等的输入。",
      consumed, true)};
}

std::vector<Candidate> SymbolCategoryHint(std::size_t consumed) {
  return {LocalCandidate(
      L"U模式输入。支持符号（uudw：单位，uuxh：序号，uuts：特殊，uubd：标点，uusx：数学，"
      L"uujh：几何，uuzm：字母）输入。",
      consumed, true)};
}

std::wstring AsciiWide(std::string_view value) {
  return std::wstring(value.begin(), value.end());
}

std::string Normalize(std::string_view query) {
  std::string normalized;
  normalized.reserve(query.size());
  for (const char ch : query) {
    if (ch != '\'') normalized.push_back(ch);
  }
  return normalized;
}

std::vector<Candidate> Lookup(const std::vector<TextEntry>& table,
                              std::string_view query, std::size_t consumed) {
  std::vector<Candidate> candidates;
  for (const auto& entry : table) {
    if (query == entry.pattern) {
      candidates.push_back(LocalCandidate(entry.word, consumed));
    }
  }
  return candidates;
}

const std::vector<TextEntry>& StrokeTable() {
  static const std::vector<TextEntry> table = {
      {"h", L"一"}, {"s", L"丨"}, {"p", L"丿"}, {"n", L"丶"},
      {"z", L"乙"}, {"d", L"丶"}, {"hh", L"二"}, {"hhh", L"三"},
      {"hs", L"十"}, {"hsh", L"扌"}, {"hhs", L"王"}, {"hshs", L"土"},
      {"hss", L"干"}, {"hsp", L"小"}, {"hspn", L"木"}, {"spnp", L"少"},
      {"pn", L"人"}, {"pz", L"刀"}, {"ph", L"卜"}, {"hhhp", L"川"},
      {"hspnp", L"米"}, {"hshpn", L"未"}, {"hshps", L"本"},
  };
  return table;
}

const std::vector<TextEntry>& SplitTable() {
  static const std::vector<TextEntry> table = {
      {"yuxia", L"雫"}, {"youyouyouyou", L"叕"}, {"sen", L"森"},
      {"mumu", L"林"}, {"mumumu", L"森"}, {"riyue", L"明"},
      {"koukou", L"吕"}, {"koukoukou", L"品"}, {"huohuo", L"炎"},
      {"huohuohuo", L"焱"}, {"renren", L"从"}, {"renrenren", L"众"},
      {"riri", L"昌"}, {"ririri", L"晶"}, {"yueyue", L"朋"},
      {"tutu", L"圭"}, {"tututu", L"垚"}, {"mu", L"木"},
      {"huo", L"火"}, {"shui", L"水"}, {"ren", L"人"},
      {"kou", L"口"}, {"ri", L"日"}, {"yue", L"月"},
      {"tian", L"田"}, {"tu", L"土"}, {"jin", L"金"},
      {"shui", L"水"}, {"shuishui", L"沝"}, {"shuishuishui", L"淼"},
  };
  return table;
}

const std::vector<TextEntry>& MixedTable() {
  static const std::vector<TextEntry> table = {
      {"louphpn", L"数"}, {"pnyun", L"会"}, {"pntian", L"合"},
      {"pnren", L"以"}, {"hshyun", L"运"}, {"pnyue", L"脍"},
  };
  return table;
}

bool IsStroke(char ch) {
  return ch == 'h' || ch == 's' || ch == 'p' || ch == 'n' || ch == 'z' || ch == 'd';
}

bool IsStrokeSequence(std::string_view query) {
  return !query.empty() && std::all_of(query.begin(), query.end(), IsStroke);
}

bool HasMixedSegments(std::string_view query) {
  bool strokes = false;
  bool pinyin = false;
  for (const char ch : query) {
    if (IsStroke(ch)) strokes = true;
    else pinyin = true;
  }
  return strokes && pinyin;
}

std::vector<Candidate> QueryU(std::string_view query, std::size_t consumed) {
  if (query.empty()) return Hints(SpecialInputMode::Symbols, consumed);
  if (query == "u") return SymbolCategoryHint(consumed);
  if (query.size() > 1 && query.front() == 'u') {
    const std::string_view category = query.substr(1);
    static constexpr std::string_view categories[] = {
        "dw", "xh", "ts", "bd", "sx", "jh", "zm"};
    if (std::find(std::begin(categories), std::end(categories), category) !=
        std::end(categories)) {
      return QuerySymbolCategoryCandidates(category, consumed);
    }
  }
  const std::string normalized = Normalize(query);
  if (IsStrokeSequence(normalized)) return Lookup(StrokeTable(), normalized, consumed);
  if (HasMixedSegments(normalized)) {
    auto mixed = Lookup(MixedTable(), normalized, consumed);
    if (!mixed.empty()) return mixed;
  }
  return Lookup(SplitTable(), normalized, consumed);
}

const std::array<wchar_t, 10>& FinancialDigits() {
  static const std::array<wchar_t, 10> digits = {
      L'零', L'壹', L'贰', L'叁', L'肆', L'伍', L'陆', L'柒', L'捌', L'玖'};
  return digits;
}

std::wstring FinancialTwoDigits(int value) {
  const auto& digits = FinancialDigits();
  if (value < 10) return std::wstring(1, digits[value]);
  std::wstring result;
  if (value >= 20) result.push_back(digits[value / 10]);
  result.push_back(L'拾');
  if (value % 10 != 0) result.push_back(digits[value % 10]);
  return result;
}

std::wstring FinancialThreeDigits(int value) {
  const auto& digits = FinancialDigits();
  std::wstring result(1, digits[value / 100]);
  result.push_back(L'佰');
  const int remainder = value % 100;
  if (remainder == 0) return result;
  if (remainder < 10) result.push_back(L'零');
  result += FinancialTwoDigits(remainder);
  return result;
}

std::wstring FinancialNumber(int value) {
  if (value == 0) return L"零";
  if (value == 10000) return L"壹万";
  if (value < 100) return FinancialTwoDigits(value);
  if (value < 1000) return FinancialThreeDigits(value);
  const auto& digits = FinancialDigits();
  std::wstring result(1, digits[value / 1000]);
  result.push_back(L'仟');
  const int remainder = value % 1000;
  if (remainder == 0) return result;
  if (remainder < 100) result.push_back(L'零');
  result += FinancialThreeDigits(remainder);
  return result;
}

std::wstring ColloquialNumber(int value) {
  static const std::array<wchar_t, 10> digits = {
      L'〇', L'一', L'二', L'三', L'四', L'五', L'六', L'七', L'八', L'九'};
  const std::string ascii = std::to_string(value);
  std::wstring result;
  for (const char ch : ascii) result.push_back(digits[ch - '0']);
  return result;
}

bool ParseUnsigned(std::string_view text, int* value) {
  if (text.empty()) return false;
  const auto result = std::from_chars(text.data(), text.data() + text.size(), *value);
  return result.ec == std::errc() && result.ptr == text.data() + text.size();
}

std::vector<Candidate> NumberVariants(int value, std::size_t consumed) {
  auto base = QuerySymbolCandidates(SpecialInputMode::Numbers, std::to_string(value),
                                    consumed);
  std::vector<Candidate> result;
  result.push_back(LocalCandidate(ColloquialNumber(value), consumed));
  result.push_back(LocalCandidate(FinancialNumber(value), consumed));
  std::size_t roman_index = 1;
  if (value <= 20) ++roman_index;
  if (value > 0 && roman_index < base.size()) {
    result.push_back(LocalCandidate(base[roman_index].word, consumed));
  }
  const std::size_t chinese_index = roman_index + (value > 0 ? 1 : 0);
  const std::wstring formal = chinese_index < base.size()
                                  ? base[chinese_index].word
                                  : ColloquialNumber(value);
  result.push_back(LocalCandidate(formal + L"元", consumed));
  result.push_back(LocalCandidate(FinancialNumber(value) + L"元", consumed));
  result.push_back(LocalCandidate(formal, consumed));
  if (!base.empty()) result.push_back(LocalCandidate(base.front().word, consumed));
  if (value <= 20 && base.size() > 1) {
    result.push_back(LocalCandidate(base[1].word, consumed));
  }
  if (!base.empty()) result.push_back(LocalCandidate(base.back().word, consumed));
  return result;
}

std::wstring CommonNumber(int value) {
  const auto base = QuerySymbolCandidates(SpecialInputMode::Numbers,
                                          std::to_string(value), 0);
  const std::size_t index = value > 20 ? 2 : (value > 0 ? 3 : 1);
  return index < base.size() ? base[index].word : ColloquialNumber(value);
}

std::wstring DecimalAmount(int whole, std::string_view fraction, bool financial) {
  const auto& digits = FinancialDigits();
  static const std::array<wchar_t, 10> common = {
      L'零', L'一', L'二', L'三', L'四', L'五', L'六', L'七', L'八', L'九'};
  std::wstring result = financial ? FinancialNumber(whole) : CommonNumber(whole);
  result.push_back(L'元');
  if (!fraction.empty()) {
    result.push_back(financial ? digits[fraction[0] - '0'] : common[fraction[0] - '0']);
    result.push_back(L'角');
  }
  if (fraction.size() > 1) {
    result.push_back(financial ? digits[fraction[1] - '0'] : common[fraction[1] - '0']);
    result.push_back(L'分');
  }
  if (fraction.size() > 2) {
    result.push_back(financial ? digits[fraction[2] - '0'] : common[fraction[2] - '0']);
    result.push_back(L'厘');
  }
  return result;
}

bool AllDigits(std::string_view value) {
  return !value.empty() &&
         std::all_of(value.begin(), value.end(), [](char ch) { return ch >= '0' && ch <= '9'; });
}

std::vector<Candidate> DateCandidates(std::string_view query, std::size_t consumed) {
  const std::size_t first = query.find('.');
  const std::size_t second = query.find('.', first + 1);
  const bool two_parts = second == std::string_view::npos;
  const std::string_view left = query.substr(0, first);
  const std::string_view middle = two_parts ? query.substr(first + 1)
                                            : query.substr(first + 1, second - first - 1);
  const std::string_view right = two_parts ? std::string_view() : query.substr(second + 1);
  if (!AllDigits(left) || !AllDigits(middle) || (!two_parts && !AllDigits(right)) ||
      left.size() >= 5) {
    return {};
  }
  std::vector<Candidate> result;
  int first_number = 0;
  int second_number = 0;
  if (!ParseUnsigned(left, &first_number) || !ParseUnsigned(middle, &second_number)) {
    return {};
  }
  if (two_parts) {
    const std::string fraction(middle);
    result.push_back(LocalCandidate(DecimalAmount(first_number, fraction, false), consumed));
    result.push_back(LocalCandidate(DecimalAmount(first_number, fraction, true), consumed));
    if (left.size() == 4) {
      result.push_back(LocalCandidate(AsciiWide(left) + L"年" +
                                          std::to_wstring(second_number) + L"月",
                                      consumed));
    } else {
      result.push_back(LocalCandidate(std::to_wstring(first_number) + L"月" +
                                          std::to_wstring(second_number) + L"日",
                                      consumed));
      result.push_back(LocalCandidate(std::to_wstring(first_number) + L"月" +
                                          std::to_wstring(second_number) + L"号",
                                      consumed));
    }
    return result;
  }

  if (left.size() != 2 && left.size() != 4) return {};
  int day = 0;
  if (!ParseUnsigned(right, &day)) return {};
  const std::wstring year = left.size() == 2 ? L"20" + AsciiWide(left)
                                             : AsciiWide(left);
  const std::wstring date = year + L"年" + std::to_wstring(second_number) + L"月" +
      std::to_wstring(day) + L"日";
  result.push_back(LocalCandidate(date, consumed));
  result.push_back(LocalCandidate(year + L"/" + AsciiWide(middle) + L"/" +
                                      AsciiWide(right),
                                  consumed));
  return result;
}

std::vector<Candidate> TimeCandidates(std::string_view query, std::size_t consumed) {
  const std::size_t first = query.find(':');
  if (first == std::string_view::npos) return {};
  const std::size_t second = query.find(':', first + 1);
  const auto hour = query.substr(0, first);
  const auto minute = query.substr(first + 1, second - first - 1);
  int hour_value = 0;
  int minute_value = 0;
  if (!AllDigits(hour) || !AllDigits(minute) ||
      !ParseUnsigned(hour, &hour_value) || !ParseUnsigned(minute, &minute_value)) {
    return {};
  }
  std::wstring text = CommonNumber(hour_value) + L"时" +
                      CommonNumber(minute_value) + L"分";
  if (second != std::string_view::npos) {
    const auto seconds = query.substr(second + 1);
    int second_value = 0;
    if (!AllDigits(seconds) || !ParseUnsigned(seconds, &second_value)) return {};
    text += CommonNumber(second_value) + L"秒";
  }
  return {LocalCandidate(text, consumed)};
}

class ExpressionParser final {
 public:
  explicit ExpressionParser(std::string_view input) : input_(input) {}

  bool Parse(double* output) {
    const double value = Expression();
    Skip();
    if (!valid_ || pos_ != input_.size() || !std::isfinite(value)) return false;
    *output = value;
    return true;
  }

 private:
  void Skip() {
    while (pos_ < input_.size() && input_[pos_] == ' ') ++pos_;
  }

  bool Consume(char ch) {
    Skip();
    if (pos_ >= input_.size() || input_[pos_] != ch) return false;
    ++pos_;
    return true;
  }

  double Expression() {
    double value = Term();
    for (;;) {
      if (Consume('+')) value += Term();
      else if (Consume('-')) value -= Term();
      else return value;
    }
  }

  double Term() {
    double value = Power();
    for (;;) {
      if (Consume('*')) value *= Power();
      else if (Consume('/')) {
        const double divisor = Power();
        if (divisor == 0.0) {
          valid_ = false;
          return 0.0;
        }
        value /= divisor;
      } else return value;
    }
  }

  double Power() {
    double value = Unary();
    if (Consume('^')) value = std::pow(value, Power());
    return value;
  }

  double Unary() {
    if (Consume('+')) return Unary();
    if (Consume('-')) return -Unary();
    return Postfix();
  }

  double Postfix() {
    double value = Primary();
    while (Consume('!')) {
      if (value < 0.0 || value > 20.0 || std::floor(value) != value) {
        valid_ = false;
        return 0.0;
      }
      double factorial = 1.0;
      for (int n = 2; n <= static_cast<int>(value); ++n) factorial *= n;
      value = factorial;
    }
    return value;
  }

  double Primary() {
    Skip();
    if (Consume('(')) {
      const double value = Expression();
      if (!Consume(')')) valid_ = false;
      return value;
    }
    if (pos_ < input_.size() && input_[pos_] >= 'a' && input_[pos_] <= 'z') {
      const std::size_t start = pos_;
      while (pos_ < input_.size() && input_[pos_] >= 'a' && input_[pos_] <= 'z') ++pos_;
      const std::string function(input_.substr(start, pos_ - start));
      if (!Consume('(')) {
        valid_ = false;
        return 0.0;
      }
      const double value = Expression();
      if (!Consume(')')) {
        valid_ = false;
        return 0.0;
      }
      if (function == "sin") return std::sin(value);
      if (function == "cos") return std::cos(value);
      if (function == "tan") return std::tan(value);
      if (function == "sqrt") {
        if (value < 0.0) {
          valid_ = false;
          return 0.0;
        }
        return std::sqrt(value);
      }
      if (function == "abs") return std::abs(value);
      if (function == "exp") return std::exp(value);
      if (function == "log") {
        if (value <= 0.0) {
          valid_ = false;
          return 0.0;
        }
        return std::log(value);
      }
      valid_ = false;
      return 0.0;
    }
    const std::size_t start = pos_;
    bool dot = false;
    while (pos_ < input_.size() &&
           ((input_[pos_] >= '0' && input_[pos_] <= '9') || input_[pos_] == '.')) {
      if (input_[pos_] == '.') {
        if (dot) {
          valid_ = false;
          return 0.0;
        }
        dot = true;
      }
      ++pos_;
    }
    if (start == pos_) {
      valid_ = false;
      return 0.0;
    }
    const std::string number(input_.substr(start, pos_ - start));
    char* end = nullptr;
    const long double value = std::strtold(number.c_str(), &end);
    if (end != number.c_str() + number.size()) {
      valid_ = false;
      return 0.0;
    }
    return static_cast<double>(value);
  }

  std::string_view input_;
  std::size_t pos_ = 0;
  bool valid_ = true;
};

std::wstring FormatResult(double value) {
  if (value == 0.0) return L"0";
  std::ostringstream output;
  output << std::setprecision(12) << value;
  std::string text = output.str();
  if (text.find('.') != std::string::npos) {
    while (!text.empty() && text.back() == '0') text.pop_back();
    if (!text.empty() && text.back() == '.') text.pop_back();
  }
  return std::wstring(text.begin(), text.end());
}

bool HasMathSyntax(std::string_view query) {
  return query.find_first_of("+-*/^!()") != std::string_view::npos ||
         std::any_of(query.begin(), query.end(), [](char ch) {
           return ch >= 'a' && ch <= 'z';
         });
}

std::vector<Candidate> MathCandidates(std::string_view query, std::size_t consumed) {
  double value = 0.0;
  ExpressionParser parser(query);
  if (!parser.Parse(&value)) return {};
  return {LocalCandidate(FormatResult(value), consumed)};
}

bool ParseHex(std::string_view text, unsigned* value) {
  if (text.empty() || text.size() > 6) return false;
  const auto result = std::from_chars(text.data(), text.data() + text.size(), *value, 16);
  return result.ec == std::errc() && result.ptr == text.data() + text.size();
}

std::vector<Candidate> EncodingCandidates(std::string_view query, std::size_t consumed) {
  if (query.size() <= 2) return {};
  const std::string_view kind = query.substr(0, 2);
  const std::string_view hex = query.substr(2);
  if (kind == "uc") {
    unsigned codepoint = 0;
    if (!ParseHex(hex, &codepoint) || codepoint > 0x10ffff ||
        (codepoint >= 0xd800 && codepoint <= 0xdfff)) {
      return {};
    }
    std::wstring text;
    if (codepoint <= 0xffff) {
      text.push_back(static_cast<wchar_t>(codepoint));
    } else {
      codepoint -= 0x10000;
      text.push_back(static_cast<wchar_t>(0xd800 + (codepoint >> 10)));
      text.push_back(static_cast<wchar_t>(0xdc00 + (codepoint & 0x3ff)));
    }
    return {LocalCandidate(text, consumed)};
  }
  if (kind == "gb") {
    if (hex.size() % 2 != 0) return {};
    std::string bytes;
    for (std::size_t index = 0; index < hex.size(); index += 2) {
      unsigned byte = 0;
      if (!ParseHex(hex.substr(index, 2), &byte)) return {};
      bytes.push_back(static_cast<char>(byte));
    }
    wchar_t buffer[16] = {};
    constexpr UINT code_page = 936;
    const int count = MultiByteToWideChar(code_page, MB_ERR_INVALID_CHARS, bytes.data(),
                                          static_cast<int>(bytes.size()), buffer,
                                          static_cast<int>(std::size(buffer)));
    if (count <= 0) return {};
    return {LocalCandidate(std::wstring(buffer, count), consumed)};
  }
  return {};
}

}  // namespace

std::vector<Candidate> QueryAdvancedSpecialCandidates(SpecialInputMode mode,
                                                      std::string_view query,
                                                      std::size_t consumed_keys) {
  if (mode == SpecialInputMode::Symbols) return QueryU(query, consumed_keys);
  if (mode != SpecialInputMode::Numbers) return {};
  if (query.empty()) return Hints(mode, consumed_keys);
  if (auto encoded = EncodingCandidates(query, consumed_keys); !encoded.empty()) {
    return encoded;
  }
  if (query.find('.') != std::string_view::npos) {
    return DateCandidates(query, consumed_keys);
  }
  if (query.find(':') != std::string_view::npos) {
    return TimeCandidates(query, consumed_keys);
  }
  if (HasMathSyntax(query)) {
    if (auto calculated = MathCandidates(query, consumed_keys); !calculated.empty()) {
      return calculated;
    }
  }
  int value = 0;
  if (ParseUnsigned(query, &value) && value <= 10000) {
    return NumberVariants(value, consumed_keys);
  }
  return {};
}

}  // namespace llm_ime
