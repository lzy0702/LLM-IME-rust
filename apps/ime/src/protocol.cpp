#include "llm_ime/protocol.h"

#include <Windows.h>

#include "llm_ime/msgpack.h"

#include <charconv>
#include <cmath>
#include <cstdint>
#include <cstdlib>
#include <limits>
#include <stdexcept>
#include <utility>

namespace llm_ime {
namespace {

struct JsonValue {
  enum class Type { Null, Boolean, Number, String, Array, Object };

  Type type = Type::Null;
  bool boolean = false;
  std::string text;
  std::vector<JsonValue> items;
  std::vector<std::pair<std::string, JsonValue>> members;

  const JsonValue* Find(std::string_view name) const {
    for (const auto& member : members) {
      if (member.first == name) return &member.second;
    }
    return nullptr;
  }
};

class JsonParser final {
 public:
  explicit JsonParser(std::string_view input) : input_(input) {}

  JsonValue Parse() {
    JsonValue value = ParseValue(0);
    SkipWhitespace();
    if (offset_ != input_.size()) Fail("Trailing JSON data");
    return value;
  }

 private:
  [[noreturn]] void Fail(const char* message) const {
    throw std::runtime_error(std::string("Invalid backend JSON: ") + message);
  }

  void SkipWhitespace() {
    while (offset_ < input_.size()) {
      const char ch = input_[offset_];
      if (ch != ' ' && ch != '\t' && ch != '\r' && ch != '\n') break;
      ++offset_;
    }
  }

  bool Consume(char expected) {
    SkipWhitespace();
    if (offset_ < input_.size() && input_[offset_] == expected) {
      ++offset_;
      return true;
    }
    return false;
  }

  void Expect(char expected) {
    if (!Consume(expected)) Fail("Unexpected token");
  }

  JsonValue ParseValue(unsigned depth) {
    if (depth > 32) Fail("Nesting is too deep");
    SkipWhitespace();
    if (offset_ >= input_.size()) Fail("Unexpected end of input");
    const char ch = input_[offset_];
    if (ch == '{') return ParseObject(depth + 1);
    if (ch == '[') return ParseArray(depth + 1);
    if (ch == '"') {
      JsonValue value;
      value.type = JsonValue::Type::String;
      value.text = ParseString();
      return value;
    }
    if (ch == 't') return ParseLiteral("true", JsonValue::Type::Boolean, true);
    if (ch == 'f') return ParseLiteral("false", JsonValue::Type::Boolean, false);
    if (ch == 'n') return ParseLiteral("null", JsonValue::Type::Null, false);
    if (ch == '-' || (ch >= '0' && ch <= '9')) return ParseNumber();
    Fail("Unexpected token");
  }

  JsonValue ParseLiteral(std::string_view literal, JsonValue::Type type,
                         bool boolean) {
    if (input_.substr(offset_, literal.size()) != literal) Fail("Bad literal");
    offset_ += literal.size();
    JsonValue value;
    value.type = type;
    value.boolean = boolean;
    return value;
  }

  JsonValue ParseObject(unsigned depth) {
    JsonValue value;
    value.type = JsonValue::Type::Object;
    Expect('{');
    if (Consume('}')) return value;
    for (;;) {
      SkipWhitespace();
      if (offset_ >= input_.size() || input_[offset_] != '"') {
        Fail("Object key is not a string");
      }
      std::string key = ParseString();
      Expect(':');
      value.members.emplace_back(std::move(key), ParseValue(depth));
      if (value.members.size() > 8192) Fail("Too many object members");
      if (Consume('}')) return value;
      Expect(',');
    }
  }

  JsonValue ParseArray(unsigned depth) {
    JsonValue value;
    value.type = JsonValue::Type::Array;
    Expect('[');
    if (Consume(']')) return value;
    for (;;) {
      value.items.push_back(ParseValue(depth));
      if (value.items.size() > 4096) Fail("Too many array items");
      if (Consume(']')) return value;
      Expect(',');
    }
  }

  static int HexDigit(char ch) {
    if (ch >= '0' && ch <= '9') return ch - '0';
    if (ch >= 'a' && ch <= 'f') return ch - 'a' + 10;
    if (ch >= 'A' && ch <= 'F') return ch - 'A' + 10;
    return -1;
  }

  std::uint32_t ParseHex4() {
    if (input_.size() - offset_ < 4) Fail("Short Unicode escape");
    std::uint32_t value = 0;
    for (int index = 0; index < 4; ++index) {
      const int digit = HexDigit(input_[offset_++]);
      if (digit < 0) Fail("Bad Unicode escape");
      value = value * 16 + static_cast<unsigned>(digit);
    }
    return value;
  }

  static void AppendUtf8(std::string* output, std::uint32_t codepoint) {
    if (codepoint <= 0x7f) {
      output->push_back(static_cast<char>(codepoint));
    } else if (codepoint <= 0x7ff) {
      output->push_back(static_cast<char>(0xc0 | (codepoint >> 6)));
      output->push_back(static_cast<char>(0x80 | (codepoint & 0x3f)));
    } else if (codepoint <= 0xffff) {
      output->push_back(static_cast<char>(0xe0 | (codepoint >> 12)));
      output->push_back(static_cast<char>(0x80 | ((codepoint >> 6) & 0x3f)));
      output->push_back(static_cast<char>(0x80 | (codepoint & 0x3f)));
    } else {
      output->push_back(static_cast<char>(0xf0 | (codepoint >> 18)));
      output->push_back(static_cast<char>(0x80 | ((codepoint >> 12) & 0x3f)));
      output->push_back(static_cast<char>(0x80 | ((codepoint >> 6) & 0x3f)));
      output->push_back(static_cast<char>(0x80 | (codepoint & 0x3f)));
    }
  }

  std::string ParseString() {
    Expect('"');
    std::string value;
    while (offset_ < input_.size()) {
      const unsigned char ch = static_cast<unsigned char>(input_[offset_++]);
      if (ch == '"') return value;
      if (ch < 0x20) Fail("Unescaped control character");
      if (ch != '\\') {
        value.push_back(static_cast<char>(ch));
        continue;
      }
      if (offset_ >= input_.size()) Fail("Short escape");
      const char escape = input_[offset_++];
      switch (escape) {
        case '"': value.push_back('"'); break;
        case '\\': value.push_back('\\'); break;
        case '/': value.push_back('/'); break;
        case 'b': value.push_back('\b'); break;
        case 'f': value.push_back('\f'); break;
        case 'n': value.push_back('\n'); break;
        case 'r': value.push_back('\r'); break;
        case 't': value.push_back('\t'); break;
        case 'u': {
          std::uint32_t codepoint = ParseHex4();
          if (codepoint >= 0xd800 && codepoint <= 0xdbff) {
            if (input_.size() - offset_ < 6 || input_[offset_] != '\\' ||
                input_[offset_ + 1] != 'u') {
              Fail("Missing low surrogate");
            }
            offset_ += 2;
            const std::uint32_t low = ParseHex4();
            if (low < 0xdc00 || low > 0xdfff) Fail("Bad low surrogate");
            codepoint = 0x10000 + ((codepoint - 0xd800) << 10) + (low - 0xdc00);
          } else if (codepoint >= 0xdc00 && codepoint <= 0xdfff) {
            Fail("Unexpected low surrogate");
          }
          AppendUtf8(&value, codepoint);
          break;
        }
        default: Fail("Unknown string escape");
      }
    }
    Fail("Unterminated string");
  }

  JsonValue ParseNumber() {
    const std::size_t start = offset_;
    if (input_[offset_] == '-') ++offset_;
    if (offset_ >= input_.size()) Fail("Bad number");
    if (input_[offset_] == '0') {
      ++offset_;
    } else {
      if (input_[offset_] < '1' || input_[offset_] > '9') Fail("Bad number");
      while (offset_ < input_.size() && input_[offset_] >= '0' &&
             input_[offset_] <= '9') {
        ++offset_;
      }
    }
    if (offset_ < input_.size() && input_[offset_] == '.') {
      ++offset_;
      const std::size_t digits = offset_;
      while (offset_ < input_.size() && input_[offset_] >= '0' &&
             input_[offset_] <= '9') {
        ++offset_;
      }
      if (digits == offset_) Fail("Bad number fraction");
    }
    if (offset_ < input_.size() &&
        (input_[offset_] == 'e' || input_[offset_] == 'E')) {
      ++offset_;
      if (offset_ < input_.size() &&
          (input_[offset_] == '+' || input_[offset_] == '-')) {
        ++offset_;
      }
      const std::size_t digits = offset_;
      while (offset_ < input_.size() && input_[offset_] >= '0' &&
             input_[offset_] <= '9') {
        ++offset_;
      }
      if (digits == offset_) Fail("Bad number exponent");
    }
    JsonValue value;
    value.type = JsonValue::Type::Number;
    value.text = std::string(input_.substr(start, offset_ - start));
    return value;
  }

  std::string_view input_;
  std::size_t offset_ = 0;
};

void ThrowResponseError(const JsonValue& root) {
  if (root.type != JsonValue::Type::Object) {
    throw std::runtime_error("Backend response is not a JSON object");
  }
  const JsonValue* error = root.Find("error");
  if (error != nullptr && error->type == JsonValue::Type::String &&
      !error->text.empty()) {
    throw std::runtime_error("Backend error: " + error->text);
  }
}

double ParseScore(const JsonValue* value) {
  if (value == nullptr) return 0.0;
  if (value->type != JsonValue::Type::Number) {
    throw std::runtime_error("Candidate score is not a number");
  }
  char* end = nullptr;
  const double score = std::strtod(value->text.c_str(), &end);
  if (end != value->text.c_str() + value->text.size() || !std::isfinite(score)) {
    throw std::runtime_error("Candidate score is not finite");
  }
  return score;
}

std::size_t ParseConsumedKeys(const JsonValue* value) {
  if (value == nullptr || value->type != JsonValue::Type::Number ||
      value->text.empty() || value->text.front() == '-') {
    throw std::runtime_error("Candidate consumedkeys is not an unsigned integer");
  }
  std::size_t parsed = 0;
  const auto result =
      std::from_chars(value->text.data(), value->text.data() + value->text.size(), parsed);
  if (result.ec != std::errc() || result.ptr != value->text.data() + value->text.size()) {
    throw std::runtime_error("Candidate consumedkeys is not an unsigned integer");
  }
  return parsed;
}

int CheckedSize(std::size_t size) {
  if (size > static_cast<std::size_t>(std::numeric_limits<int>::max())) {
    throw std::runtime_error("String is too large for Windows conversion");
  }
  return static_cast<int>(size);
}

}  // namespace

std::string Utf8FromWide(std::wstring_view value) {
  if (value.empty()) return {};
  const int length = CheckedSize(value.size());
  const int bytes = WideCharToMultiByte(CP_UTF8, WC_ERR_INVALID_CHARS, value.data(),
                                        length, nullptr, 0, nullptr, nullptr);
  if (bytes <= 0) throw std::runtime_error("UTF-16 to UTF-8 conversion failed");
  std::string result(static_cast<std::size_t>(bytes), '\0');
  if (WideCharToMultiByte(CP_UTF8, WC_ERR_INVALID_CHARS, value.data(), length,
                          result.data(), bytes, nullptr, nullptr) != bytes) {
    throw std::runtime_error("UTF-16 to UTF-8 conversion failed");
  }
  return result;
}

std::wstring WideFromUtf8(std::string_view value) {
  if (value.empty()) return {};
  const int length = CheckedSize(value.size());
  const int chars = MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, value.data(),
                                        length, nullptr, 0);
  if (chars <= 0) throw std::runtime_error("UTF-8 to UTF-16 conversion failed");
  std::wstring result(static_cast<std::size_t>(chars), L'\0');
  if (MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, value.data(), length,
                          result.data(), chars) != chars) {
    throw std::runtime_error("UTF-8 to UTF-16 conversion failed");
  }
  return result;
}

namespace {

PunctStyle ParsePunctStyleText(std::string_view value) {
  if (value == "full") return PunctStyle::Full;
  if (value == "half") return PunctStyle::Half;
  if (value == "auto") return PunctStyle::Auto;
  throw std::runtime_error("Unknown backend punctStyle");
}

void ReadJsonMetadata(const JsonValue& root, CandidatesResponse* response) {
  if (const JsonValue* style = root.Find("punctStyle")) {
    if (style->type != JsonValue::Type::String) {
      throw std::runtime_error("Backend punctStyle is not a string");
    }
    response->punct_style = ParsePunctStyleText(style->text);
    response->has_punct_style = true;
  }
  if (const JsonValue* total = root.Find("total")) {
    response->total_count = ParseConsumedKeys(total);
  }
}

CandidatesResponse ParseJsonCandidates(std::string_view json) {
  const JsonValue root = JsonParser(json).Parse();
  ThrowResponseError(root);
  const JsonValue* list = root.Find("candidates");
  if (list == nullptr || list->type != JsonValue::Type::Array) {
    throw std::runtime_error("Backend response has no candidates array");
  }

  CandidatesResponse response;
  ReadJsonMetadata(root, &response);
  response.total_count = response.total_count == 0 ? list->items.size()
                                                   : response.total_count;
  response.candidates.reserve(list->items.size());
  for (const JsonValue& item : list->items) {
    if (item.type != JsonValue::Type::Object) {
      throw std::runtime_error("Candidate is not a JSON object");
    }
    const JsonValue* word = item.Find("word");
    if (word == nullptr || word->type != JsonValue::Type::String) {
      throw std::runtime_error("Candidate word is not a string");
    }
    Candidate candidate;
    candidate.word = WideFromUtf8(word->text);
    candidate.consumed_keys = ParseConsumedKeys(item.Find("consumedkeys"));
    candidate.score = ParseScore(item.Find("score"));
    response.candidates.push_back(std::move(candidate));
  }
  return response;
}

void ReadMsgMetadata(const MsgValue& root, CandidatesResponse* response) {
  if (const MsgValue* error = root.Find("error")) {
    const std::string message = MsgString(error, "error");
    if (!message.empty()) throw std::runtime_error("Backend error: " + message);
  }
  if (const MsgValue* style = root.Find("punctStyle")) {
    response->punct_style = ParsePunctStyleText(MsgString(style, "punctStyle"));
    response->has_punct_style = true;
  }
  if (const MsgValue* total = root.Find("total")) {
    response->total_count = MsgUnsigned(total, "total");
  }
}

std::vector<Candidate> ParsePackedCandidates(std::string_view packed) {
  std::vector<Candidate> candidates;
  if (packed.empty()) return candidates;
  std::size_t offset = 0;
  while (offset < packed.size()) {
    const std::size_t row_end = packed.find('\x1e', offset);
    const std::string_view row = packed.substr(
        offset, row_end == std::string_view::npos ? packed.size() - offset
                                                  : row_end - offset);
    const std::size_t field = row.find('\x1f');
    if (field == std::string_view::npos || field == 0 ||
        row.find('\x1f', field + 1) != std::string_view::npos) {
      throw std::runtime_error("Invalid packed candidate row");
    }
    Candidate candidate;
    candidate.word = WideFromUtf8(row.substr(0, field));
    const std::string_view consumed = row.substr(field + 1);
    const auto result = std::from_chars(consumed.data(),
                                        consumed.data() + consumed.size(),
                                        candidate.consumed_keys);
    if (result.ec != std::errc() || result.ptr != consumed.data() + consumed.size()) {
      throw std::runtime_error("Invalid packed consumedkeys");
    }
    candidates.push_back(std::move(candidate));
    if (candidates.size() > 4096) throw std::runtime_error("Too many packed candidates");
    if (row_end == std::string_view::npos) break;
    offset = row_end + 1;
  }
  return candidates;
}

CandidatesResponse ParseMsgCandidates(std::span<const std::uint8_t> frame) {
  const MsgValue root = DecodeLim1Frame(frame);
  if (root.type != MsgValue::Type::Map) {
    throw std::runtime_error("LIM1 response is not a map");
  }
  CandidatesResponse response;
  ReadMsgMetadata(root, &response);
  if (const MsgValue* packed = root.Find("cand")) {
    response.candidates = ParsePackedCandidates(MsgString(packed, "cand"));
  } else if (const MsgValue* list = root.Find("candidates")) {
    if (list->type != MsgValue::Type::Array) {
      throw std::runtime_error("LIM1 candidates is not an array");
    }
    response.candidates.reserve(list->items.size());
    for (const MsgValue& item : list->items) {
      Candidate candidate;
      if (item.type == MsgValue::Type::Array && item.items.size() >= 2) {
        candidate.word = WideFromUtf8(MsgString(&item.items[0], "word"));
        candidate.consumed_keys = MsgUnsigned(&item.items[1], "consumedkeys");
        if (item.items.size() >= 3 && item.items[2].type == MsgValue::Type::Double) {
          candidate.score = item.items[2].double_value;
        }
      } else if (item.type == MsgValue::Type::Map) {
        candidate.word = WideFromUtf8(MsgString(item.Find("word"), "word"));
        candidate.consumed_keys = MsgUnsigned(item.Find("consumedkeys"), "consumedkeys");
      } else {
        throw std::runtime_error("Invalid LIM1 candidate item");
      }
      response.candidates.push_back(std::move(candidate));
    }
  } else {
    throw std::runtime_error("LIM1 response has no candidates");
  }
  if (response.total_count == 0) response.total_count = response.candidates.size();
  return response;
}

}  // namespace

std::vector<Candidate> ParseCandidatesResponse(std::string_view response) {
  return ParseCandidatesResponseEx(response).candidates;
}

CandidatesResponse ParseCandidatesResponseEx(std::string_view response) {
  const auto* bytes = reinterpret_cast<const std::uint8_t*>(response.data());
  if (response.size() >= 4 && response.starts_with("LIM1")) {
    return ParseMsgCandidates(std::span<const std::uint8_t>(bytes, response.size()));
  }
  return ParseJsonCandidates(response);
}

FrontendSettings ParseFrontendSettings(std::string_view json) {
  const JsonValue root = JsonParser(json).Parse();
  ThrowResponseError(root);
  const JsonValue* object = root.Find("settings");
  if (object == nullptr) object = &root;
  if (object->type != JsonValue::Type::Object) {
    throw std::runtime_error("Backend settings is not a JSON object");
  }

  FrontendSettings settings;
  const auto read_size = [object](const char* name, std::size_t fallback,
                                  std::size_t minimum, std::size_t maximum) {
    const JsonValue* value = object->Find(name);
    if (value == nullptr) return fallback;
    const std::size_t parsed = ParseConsumedKeys(value);
    if (parsed < minimum || parsed > maximum) {
      throw std::runtime_error("Backend numeric setting is out of range");
    }
    return parsed;
  };
  settings.page_size = read_size("pageSize", settings.page_size, 1, 9);
  settings.font_size = read_size("fontSize", settings.font_size, 8, 32);

  const JsonValue* page_keys = object->Find("pageKeys");
  if (page_keys != nullptr) {
    if (page_keys->type != JsonValue::Type::Object) {
      throw std::runtime_error("Backend pageKeys is not an object");
    }
    const auto read_bool = [page_keys](const char* name, bool fallback) {
      const JsonValue* value = page_keys->Find(name);
      if (value == nullptr) return fallback;
      if (value->type != JsonValue::Type::Boolean) {
        throw std::runtime_error("Backend page key setting is not boolean");
      }
      return value->boolean;
    };
    settings.page_up_down = read_bool("pageUpDown", settings.page_up_down);
    settings.minus_equal = read_bool("minusEqual", settings.minus_equal);
    settings.comma_period = read_bool("commaPeriod", settings.comma_period);
    settings.brackets = read_bool("brackets", settings.brackets);
  }
  if (const JsonValue* camel = object->Find("camelCaseEnglish")) {
    if (camel->type == JsonValue::Type::Boolean) {
      settings.camel_case_english = camel->boolean;
    } else if (camel->type != JsonValue::Type::Null) {
      throw std::runtime_error("Backend camelCaseEnglish is not boolean");
    }
  }
  if (const JsonValue* style = object->Find("punctStyle")) {
    if (style->type != JsonValue::Type::String) {
      throw std::runtime_error("Backend punctStyle is not a string");
    }
    settings.punct_style = ParsePunctStyleText(style->text);
  }
  if (const JsonValue* charset = object->Find("charset")) {
    if (charset->type != JsonValue::Type::String) {
      throw std::runtime_error("Backend charset is not a string");
    }
    if (charset->text == "off") {
      settings.charset = CharsetMode::Off;
    } else if (charset->text == "simplified") {
      settings.charset = CharsetMode::Simplified;
    } else if (charset->text == "traditional") {
      settings.charset = CharsetMode::Traditional;
    } else {
      throw std::runtime_error("Unknown backend charset");
    }
  }
  return settings;
}

void ValidateBackendResponse(std::string_view response) {
  const auto* bytes = reinterpret_cast<const std::uint8_t*>(response.data());
  if (response.size() >= 4 && response.starts_with("LIM1")) {
    const MsgValue root = DecodeLim1Frame(std::span<const std::uint8_t>(bytes, response.size()));
    if (root.type != MsgValue::Type::Map) {
      throw std::runtime_error("LIM1 response is not a map");
    }
    if (const MsgValue* error = root.Find("error")) {
      const std::string message = MsgString(error, "error");
      if (!message.empty()) throw std::runtime_error("Backend error: " + message);
    }
    return;
  }
  const JsonValue root = JsonParser(response).Parse();
  ThrowResponseError(root);
}

}  // namespace llm_ime
