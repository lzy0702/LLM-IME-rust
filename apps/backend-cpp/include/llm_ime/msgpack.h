#pragma once

#include <cstddef>
#include <cstdint>
#include <span>
#include <string>
#include <string_view>
#include <utility>
#include <vector>

namespace llm_ime {

struct MsgValue {
  enum class Type { Nil, Bool, UInt, Int, Double, String, Binary, Array, Map };

  Type type = Type::Nil;
  bool boolean = false;
  std::uint64_t unsigned_value = 0;
  std::int64_t signed_value = 0;
  double double_value = 0.0;
  std::string text;
  std::vector<MsgValue> items;
  std::vector<std::pair<std::string, MsgValue>> members;

  static MsgValue Nil();
  static MsgValue Bool(bool value);
  static MsgValue UInt(std::uint64_t value);
  static MsgValue Int(std::int64_t value);
  static MsgValue Double(double value);
  static MsgValue String(std::string value);
  static MsgValue Array();
  static MsgValue Map();

  const MsgValue* Find(std::string_view name) const;
};

std::vector<std::uint8_t> EncodeMessagePack(const MsgValue& value);
MsgValue DecodeMessagePack(std::span<const std::uint8_t> payload);
std::vector<std::uint8_t> EncodeLim1Frame(const MsgValue& value);
MsgValue DecodeLim1Frame(std::span<const std::uint8_t> frame);
std::size_t MsgUnsigned(const MsgValue* value, const char* field);
std::string MsgString(const MsgValue* value, const char* field);

}  // namespace llm_ime
