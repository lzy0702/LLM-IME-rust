#include "json.h"

#include <cmath>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <stdexcept>

#include "utf8.h"

namespace llm_ime {
namespace {

class Parser {
 public:
  explicit Parser(std::string_view text) : s_(text) {}

  MsgValue Parse() {
    SkipWs();
    MsgValue v = ParseValue();
    SkipWs();
    return v;
  }

 private:
  std::string_view s_;
  std::size_t i_ = 0;

  [[noreturn]] void Fail(const char* msg) { throw std::runtime_error(msg); }

  void SkipWs() {
    while (i_ < s_.size() && (s_[i_] == ' ' || s_[i_] == '\t' || s_[i_] == '\n' || s_[i_] == '\r'))
      ++i_;
  }

  char Peek() {
    if (i_ >= s_.size()) Fail("unexpected end of JSON");
    return s_[i_];
  }

  MsgValue ParseValue() {
    SkipWs();
    char c = Peek();
    if (c == '{') return ParseObject();
    if (c == '[') return ParseArray();
    if (c == '"') return MsgValue::String(ParseString());
    if (c == 't') { Expect("true"); return MsgValue::Bool(true); }
    if (c == 'f') { Expect("false"); return MsgValue::Bool(false); }
    if (c == 'n') { Expect("null"); return MsgValue::Nil(); }
    return ParseNumber();
  }

  void Expect(const char* lit) {
    std::size_t n = std::strlen(lit);
    if (s_.substr(i_, n) != lit) Fail("invalid JSON literal");
    i_ += n;
  }

  MsgValue ParseObject() {
    ++i_;  // {
    MsgValue obj = MsgValue::Map();
    SkipWs();
    if (Peek() == '}') { ++i_; return obj; }
    while (true) {
      SkipWs();
      if (Peek() != '"') Fail("expected object key");
      std::string key = ParseString();
      SkipWs();
      if (Peek() != ':') Fail("expected ':'");
      ++i_;
      MsgValue val = ParseValue();
      obj.members.emplace_back(std::move(key), std::move(val));
      SkipWs();
      char c = Peek();
      if (c == ',') { ++i_; continue; }
      if (c == '}') { ++i_; break; }
      Fail("expected ',' or '}'");
    }
    return obj;
  }

  MsgValue ParseArray() {
    ++i_;  // [
    MsgValue arr = MsgValue::Array();
    SkipWs();
    if (Peek() == ']') { ++i_; return arr; }
    while (true) {
      arr.items.push_back(ParseValue());
      SkipWs();
      char c = Peek();
      if (c == ',') { ++i_; continue; }
      if (c == ']') { ++i_; break; }
      Fail("expected ',' or ']'");
    }
    return arr;
  }

  void AppendUtf8(std::string& out, char32_t cp) {
    std::u32string one(1, cp);
    out += Utf32ToUtf8(one);
  }

  unsigned ParseHex4() {
    if (i_ + 4 > s_.size()) Fail("bad \\u escape");
    unsigned v = 0;
    for (int k = 0; k < 4; ++k) {
      char c = s_[i_++];
      v <<= 4;
      if (c >= '0' && c <= '9') v |= c - '0';
      else if (c >= 'a' && c <= 'f') v |= c - 'a' + 10;
      else if (c >= 'A' && c <= 'F') v |= c - 'A' + 10;
      else Fail("bad hex digit");
    }
    return v;
  }

  std::string ParseString() {
    ++i_;  // opening quote
    std::string out;
    while (true) {
      if (i_ >= s_.size()) Fail("unterminated string");
      char c = s_[i_++];
      if (c == '"') break;
      if (c == '\\') {
        if (i_ >= s_.size()) Fail("unterminated escape");
        char e = s_[i_++];
        switch (e) {
          case '"': out += '"'; break;
          case '\\': out += '\\'; break;
          case '/': out += '/'; break;
          case 'b': out += '\b'; break;
          case 'f': out += '\f'; break;
          case 'n': out += '\n'; break;
          case 'r': out += '\r'; break;
          case 't': out += '\t'; break;
          case 'u': {
            unsigned cp = ParseHex4();
            if (cp >= 0xD800 && cp <= 0xDBFF && i_ + 1 < s_.size() && s_[i_] == '\\' &&
                s_[i_ + 1] == 'u') {
              i_ += 2;
              unsigned lo = ParseHex4();
              if (lo >= 0xDC00 && lo <= 0xDFFF) {
                cp = 0x10000 + ((cp - 0xD800) << 10) + (lo - 0xDC00);
              } else {
                AppendUtf8(out, cp);
                cp = lo;
              }
            }
            AppendUtf8(out, cp);
            break;
          }
          default: Fail("bad escape");
        }
      } else {
        out += c;
      }
    }
    return out;
  }

  MsgValue ParseNumber() {
    std::size_t start = i_;
    if (Peek() == '-') ++i_;
    bool is_float = false;
    while (i_ < s_.size()) {
      char c = s_[i_];
      if (c >= '0' && c <= '9') { ++i_; }
      else if (c == '.' || c == 'e' || c == 'E' || c == '+' || c == '-') { is_float = true; ++i_; }
      else break;
    }
    std::string num(s_.substr(start, i_ - start));
    if (num.empty() || num == "-") Fail("invalid number");
    if (!is_float) {
      long long v = std::strtoll(num.c_str(), nullptr, 10);
      return MsgValue::Int(static_cast<std::int64_t>(v));
    }
    return MsgValue::Double(std::strtod(num.c_str(), nullptr));
  }
};

void EscapeString(std::string& out, const std::string& s) {
  out += '"';
  for (unsigned char c : s) {
    switch (c) {
      case '"': out += "\\\""; break;
      case '\\': out += "\\\\"; break;
      case '\b': out += "\\b"; break;
      case '\f': out += "\\f"; break;
      case '\n': out += "\\n"; break;
      case '\r': out += "\\r"; break;
      case '\t': out += "\\t"; break;
      default:
        if (c < 0x20) {
          char buf[8];
          std::snprintf(buf, sizeof(buf), "\\u%04x", c);
          out += buf;
        } else {
          out += static_cast<char>(c);
        }
    }
  }
  out += '"';
}

void Serialize(std::string& out, const MsgValue& v) {
  using Type = MsgValue::Type;
  switch (v.type) {
    case Type::Nil: out += "null"; break;
    case Type::Bool: out += v.boolean ? "true" : "false"; break;
    case Type::UInt: out += std::to_string(v.unsigned_value); break;
    case Type::Int: out += std::to_string(v.signed_value); break;
    case Type::Double: {
      char buf[40];
      if (std::isfinite(v.double_value) && v.double_value == std::floor(v.double_value) &&
          std::abs(v.double_value) < 1e15) {
        std::snprintf(buf, sizeof(buf), "%lld", static_cast<long long>(v.double_value));
      } else {
        // Shortest representation that round-trips, like JSON.stringify in the node server.
        for (int precision = 15; precision <= 17; ++precision) {
          std::snprintf(buf, sizeof(buf), "%.*g", precision, v.double_value);
          if (std::strtod(buf, nullptr) == v.double_value) break;
        }
      }
      out += buf;
      break;
    }
    case Type::String:
    case Type::Binary:
      EscapeString(out, v.text);
      break;
    case Type::Array: {
      out += '[';
      for (std::size_t i = 0; i < v.items.size(); ++i) {
        if (i) out += ',';
        Serialize(out, v.items[i]);
      }
      out += ']';
      break;
    }
    case Type::Map: {
      out += '{';
      for (std::size_t i = 0; i < v.members.size(); ++i) {
        if (i) out += ',';
        EscapeString(out, v.members[i].first);
        out += ':';
        Serialize(out, v.members[i].second);
      }
      out += '}';
      break;
    }
  }
}

}  // namespace

MsgValue ParseJson(std::string_view text) {
  Parser p(text);
  return p.Parse();
}

std::string SerializeJson(const MsgValue& value) {
  std::string out;
  Serialize(out, value);
  return out;
}

}  // namespace llm_ime
