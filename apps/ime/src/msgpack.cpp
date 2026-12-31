#include "llm_ime/msgpack.h"

#include <cmath>
#include <cstring>
#include <limits>
#include <stdexcept>

namespace llm_ime {
namespace {

constexpr std::size_t kMaxPayload = 4 * 1024 * 1024;

class Writer final {
 public:
  std::vector<std::uint8_t> bytes;

  void Byte(std::uint8_t value) { bytes.push_back(value); }
  void U16(std::uint16_t value) {
    Byte(static_cast<std::uint8_t>(value >> 8));
    Byte(static_cast<std::uint8_t>(value));
  }
  void U32(std::uint32_t value) {
    Byte(static_cast<std::uint8_t>(value >> 24));
    Byte(static_cast<std::uint8_t>(value >> 16));
    Byte(static_cast<std::uint8_t>(value >> 8));
    Byte(static_cast<std::uint8_t>(value));
  }
  void U64(std::uint64_t value) {
    for (int shift = 56; shift >= 0; shift -= 8) {
      Byte(static_cast<std::uint8_t>(value >> shift));
    }
  }
  void Append(std::string_view value) {
    bytes.insert(bytes.end(), value.begin(), value.end());
  }
};

void WriteString(Writer* writer, std::string_view value) {
  const std::size_t size = value.size();
  if (size < 32) {
    writer->Byte(static_cast<std::uint8_t>(0xa0 | size));
  } else if (size <= 0xff) {
    writer->Byte(0xd9);
    writer->Byte(static_cast<std::uint8_t>(size));
  } else if (size <= 0xffff) {
    writer->Byte(0xda);
    writer->U16(static_cast<std::uint16_t>(size));
  } else if (size <= 0xffffffffULL) {
    writer->Byte(0xdb);
    writer->U32(static_cast<std::uint32_t>(size));
  } else {
    throw std::runtime_error("MessagePack string is too large");
  }
  writer->Append(value);
}

void WriteValue(Writer* writer, const MsgValue& value, unsigned depth) {
  if (depth > 32) throw std::runtime_error("MessagePack nesting is too deep");
  switch (value.type) {
    case MsgValue::Type::Nil:
      writer->Byte(0xc0);
      return;
    case MsgValue::Type::Bool:
      writer->Byte(value.boolean ? 0xc3 : 0xc2);
      return;
    case MsgValue::Type::UInt: {
      const std::uint64_t number = value.unsigned_value;
      if (number < 0x80) {
        writer->Byte(static_cast<std::uint8_t>(number));
      } else if (number <= 0xff) {
        writer->Byte(0xcc);
        writer->Byte(static_cast<std::uint8_t>(number));
      } else if (number <= 0xffff) {
        writer->Byte(0xcd);
        writer->U16(static_cast<std::uint16_t>(number));
      } else if (number <= 0xffffffffULL) {
        writer->Byte(0xce);
        writer->U32(static_cast<std::uint32_t>(number));
      } else {
        writer->Byte(0xcf);
        writer->U64(number);
      }
      return;
    }
    case MsgValue::Type::Int: {
      const std::int64_t number = value.signed_value;
      if (number >= 0) {
        WriteValue(writer, MsgValue::UInt(static_cast<std::uint64_t>(number)), depth);
      } else if (number >= -32) {
        writer->Byte(static_cast<std::uint8_t>(number));
      } else if (number >= -128) {
        writer->Byte(0xd0);
        writer->Byte(static_cast<std::uint8_t>(number));
      } else if (number >= -32768) {
        writer->Byte(0xd1);
        writer->U16(static_cast<std::uint16_t>(number));
      } else if (number >= std::numeric_limits<std::int32_t>::min()) {
        writer->Byte(0xd2);
        writer->U32(static_cast<std::uint32_t>(number));
      } else {
        writer->Byte(0xd3);
        writer->U64(static_cast<std::uint64_t>(number));
      }
      return;
    }
    case MsgValue::Type::Double: {
      writer->Byte(0xcb);
      std::uint64_t bits = 0;
      static_assert(sizeof(bits) == sizeof(value.double_value));
      std::memcpy(&bits, &value.double_value, sizeof(bits));
      writer->U64(bits);
      return;
    }
    case MsgValue::Type::String:
      WriteString(writer, value.text);
      return;
    case MsgValue::Type::Binary: {
      const std::size_t size = value.text.size();
      if (size <= 0xff) {
        writer->Byte(0xc4);
        writer->Byte(static_cast<std::uint8_t>(size));
      } else if (size <= 0xffff) {
        writer->Byte(0xc5);
        writer->U16(static_cast<std::uint16_t>(size));
      } else if (size <= 0xffffffffULL) {
        writer->Byte(0xc6);
        writer->U32(static_cast<std::uint32_t>(size));
      } else {
        throw std::runtime_error("MessagePack binary is too large");
      }
      writer->Append(value.text);
      return;
    }
    case MsgValue::Type::Array: {
      const std::size_t size = value.items.size();
      if (size < 16) {
        writer->Byte(static_cast<std::uint8_t>(0x90 | size));
      } else if (size <= 0xffff) {
        writer->Byte(0xdc);
        writer->U16(static_cast<std::uint16_t>(size));
      } else if (size <= 0xffffffffULL) {
        writer->Byte(0xdd);
        writer->U32(static_cast<std::uint32_t>(size));
      } else {
        throw std::runtime_error("MessagePack array is too large");
      }
      for (const auto& item : value.items) WriteValue(writer, item, depth + 1);
      return;
    }
    case MsgValue::Type::Map: {
      const std::size_t size = value.members.size();
      if (size < 16) {
        writer->Byte(static_cast<std::uint8_t>(0x80 | size));
      } else if (size <= 0xffff) {
        writer->Byte(0xde);
        writer->U16(static_cast<std::uint16_t>(size));
      } else if (size <= 0xffffffffULL) {
        writer->Byte(0xdf);
        writer->U32(static_cast<std::uint32_t>(size));
      } else {
        throw std::runtime_error("MessagePack map is too large");
      }
      for (const auto& member : value.members) {
        WriteString(writer, member.first);
        WriteValue(writer, member.second, depth + 1);
      }
      return;
    }
  }
}

class Reader final {
 public:
  explicit Reader(std::span<const std::uint8_t> input) : input_(input) {}

  std::size_t remaining() const { return input_.size() - offset_; }
  std::uint8_t Byte() {
    if (offset_ >= input_.size()) throw std::runtime_error("MessagePack is truncated");
    return input_[offset_++];
  }
  std::span<const std::uint8_t> Take(std::size_t size) {
    if (size > remaining()) throw std::runtime_error("MessagePack is truncated");
    const auto result = input_.subspan(offset_, size);
    offset_ += size;
    return result;
  }
  std::uint16_t U16() {
    return static_cast<std::uint16_t>((static_cast<unsigned>(Byte()) << 8) | Byte());
  }
  std::uint32_t U32() {
    return (static_cast<std::uint32_t>(Byte()) << 24) |
           (static_cast<std::uint32_t>(Byte()) << 16) |
           (static_cast<std::uint32_t>(Byte()) << 8) | Byte();
  }
  std::uint64_t U64() {
    std::uint64_t value = 0;
    for (int index = 0; index < 8; ++index) value = (value << 8) | Byte();
    return value;
  }

 private:
  std::span<const std::uint8_t> input_;
  std::size_t offset_ = 0;
};

std::string ReadString(Reader* reader, std::size_t size) {
  const auto bytes = reader->Take(size);
  return std::string(reinterpret_cast<const char*>(bytes.data()), bytes.size());
}

MsgValue ReadValue(Reader* reader, unsigned depth);

MsgValue ReadArray(Reader* reader, std::size_t size, unsigned depth) {
  if (size > 4096) throw std::runtime_error("MessagePack array is too large");
  MsgValue value = MsgValue::Array();
  value.items.reserve(size);
  for (std::size_t index = 0; index < size; ++index) {
    value.items.push_back(ReadValue(reader, depth + 1));
  }
  return value;
}

MsgValue ReadMap(Reader* reader, std::size_t size, unsigned depth) {
  if (size > 8192) throw std::runtime_error("MessagePack map is too large");
  MsgValue value = MsgValue::Map();
  value.members.reserve(size);
  for (std::size_t index = 0; index < size; ++index) {
    MsgValue key = ReadValue(reader, depth + 1);
    if (key.type != MsgValue::Type::String) {
      throw std::runtime_error("MessagePack map key is not a string");
    }
    value.members.emplace_back(std::move(key.text), ReadValue(reader, depth + 1));
  }
  return value;
}

MsgValue ReadValue(Reader* reader, unsigned depth) {
  if (depth > 32) throw std::runtime_error("MessagePack nesting is too deep");
  const std::uint8_t prefix = reader->Byte();
  if (prefix <= 0x7f) return MsgValue::UInt(prefix);
  if (prefix >= 0xe0) return MsgValue::Int(static_cast<std::int8_t>(prefix));
  if ((prefix & 0xf0) == 0x80) return ReadMap(reader, prefix & 0x0f, depth);
  if ((prefix & 0xf0) == 0x90) return ReadArray(reader, prefix & 0x0f, depth);
  if ((prefix & 0xe0) == 0xa0) return MsgValue::String(ReadString(reader, prefix & 0x1f));
  switch (prefix) {
    case 0xc0: return MsgValue::Nil();
    case 0xc2: return MsgValue::Bool(false);
    case 0xc3: return MsgValue::Bool(true);
    case 0xc4: {
      MsgValue value;
      value.type = MsgValue::Type::Binary;
      value.text = ReadString(reader, reader->Byte());
      return value;
    }
    case 0xc5: {
      MsgValue value;
      value.type = MsgValue::Type::Binary;
      value.text = ReadString(reader, reader->U16());
      return value;
    }
    case 0xc6: {
      MsgValue value;
      value.type = MsgValue::Type::Binary;
      value.text = ReadString(reader, reader->U32());
      return value;
    }
    case 0xca: {
      const std::uint32_t bits = reader->U32();
      float number = 0.0f;
      std::memcpy(&number, &bits, sizeof(number));
      return MsgValue::Double(number);
    }
    case 0xcb: {
      const std::uint64_t bits = reader->U64();
      double number = 0.0;
      std::memcpy(&number, &bits, sizeof(number));
      return MsgValue::Double(number);
    }
    case 0xcc: return MsgValue::UInt(reader->Byte());
    case 0xcd: return MsgValue::UInt(reader->U16());
    case 0xce: return MsgValue::UInt(reader->U32());
    case 0xcf: return MsgValue::UInt(reader->U64());
    case 0xd0: return MsgValue::Int(static_cast<std::int8_t>(reader->Byte()));
    case 0xd1: return MsgValue::Int(static_cast<std::int16_t>(reader->U16()));
    case 0xd2: return MsgValue::Int(static_cast<std::int32_t>(reader->U32()));
    case 0xd3: {
      const std::uint64_t bits = reader->U64();
      std::int64_t number = 0;
      std::memcpy(&number, &bits, sizeof(number));
      return MsgValue::Int(number);
    }
    case 0xd9: return MsgValue::String(ReadString(reader, reader->Byte()));
    case 0xda: return MsgValue::String(ReadString(reader, reader->U16()));
    case 0xdb: return MsgValue::String(ReadString(reader, reader->U32()));
    case 0xdc: return ReadArray(reader, reader->U16(), depth);
    case 0xdd: return ReadArray(reader, reader->U32(), depth);
    case 0xde: return ReadMap(reader, reader->U16(), depth);
    case 0xdf: return ReadMap(reader, reader->U32(), depth);
    default:
      throw std::runtime_error("Unsupported MessagePack prefix " +
                               std::to_string(prefix));
  }
}

}  // namespace

MsgValue MsgValue::Nil() { return {}; }
MsgValue MsgValue::Bool(bool value) {
  MsgValue result;
  result.type = Type::Bool;
  result.boolean = value;
  return result;
}
MsgValue MsgValue::UInt(std::uint64_t value) {
  MsgValue result;
  result.type = Type::UInt;
  result.unsigned_value = value;
  return result;
}
MsgValue MsgValue::Int(std::int64_t value) {
  MsgValue result;
  result.type = Type::Int;
  result.signed_value = value;
  return result;
}
MsgValue MsgValue::Double(double value) {
  MsgValue result;
  result.type = Type::Double;
  result.double_value = value;
  return result;
}
MsgValue MsgValue::String(std::string value) {
  MsgValue result;
  result.type = Type::String;
  result.text = std::move(value);
  return result;
}
MsgValue MsgValue::Array() {
  MsgValue result;
  result.type = Type::Array;
  return result;
}
MsgValue MsgValue::Map() {
  MsgValue result;
  result.type = Type::Map;
  return result;
}

const MsgValue* MsgValue::Find(std::string_view name) const {
  for (const auto& member : members) {
    if (member.first == name) return &member.second;
  }
  return nullptr;
}

std::vector<std::uint8_t> EncodeMessagePack(const MsgValue& value) {
  Writer writer;
  WriteValue(&writer, value, 0);
  return std::move(writer.bytes);
}

MsgValue DecodeMessagePack(std::span<const std::uint8_t> payload) {
  if (payload.size() > kMaxPayload) throw std::runtime_error("MessagePack payload is too large");
  Reader reader(payload);
  MsgValue value = ReadValue(&reader, 0);
  if (reader.remaining() != 0) throw std::runtime_error("MessagePack has trailing bytes");
  return value;
}

std::vector<std::uint8_t> EncodeLim1Frame(const MsgValue& value) {
  const auto payload = EncodeMessagePack(value);
  if (payload.size() > 0xffffffffULL) throw std::runtime_error("LIM1 payload is too large");
  std::vector<std::uint8_t> frame = {'L', 'I', 'M', '1', 0, 0, 0, 0};
  const std::uint32_t size = static_cast<std::uint32_t>(payload.size());
  frame[4] = static_cast<std::uint8_t>(size >> 24);
  frame[5] = static_cast<std::uint8_t>(size >> 16);
  frame[6] = static_cast<std::uint8_t>(size >> 8);
  frame[7] = static_cast<std::uint8_t>(size);
  frame.insert(frame.end(), payload.begin(), payload.end());
  return frame;
}

MsgValue DecodeLim1Frame(std::span<const std::uint8_t> frame) {
  if (frame.size() < 8 || frame[0] != 'L' || frame[1] != 'I' || frame[2] != 'M' ||
      frame[3] != '1') {
    throw std::runtime_error("Invalid LIM1 frame header");
  }
  const std::uint32_t size = (static_cast<std::uint32_t>(frame[4]) << 24) |
                             (static_cast<std::uint32_t>(frame[5]) << 16) |
                             (static_cast<std::uint32_t>(frame[6]) << 8) | frame[7];
  if (size != frame.size() - 8) throw std::runtime_error("LIM1 frame length mismatch");
  return DecodeMessagePack(frame.subspan(8));
}

std::size_t MsgUnsigned(const MsgValue* value, const char* field) {
  if (value == nullptr) throw std::runtime_error(std::string("Missing numeric field ") + field);
  if (value->type == MsgValue::Type::UInt) {
    if (value->unsigned_value > std::numeric_limits<std::size_t>::max()) {
      throw std::runtime_error("MessagePack number exceeds size_t");
    }
    return static_cast<std::size_t>(value->unsigned_value);
  }
  if (value->type == MsgValue::Type::Int && value->signed_value >= 0) {
    return static_cast<std::size_t>(value->signed_value);
  }
  if (value->type == MsgValue::Type::Double && value->double_value >= 0 &&
      std::isfinite(value->double_value) && std::floor(value->double_value) == value->double_value &&
      value->double_value <= static_cast<double>(std::numeric_limits<std::size_t>::max())) {
    return static_cast<std::size_t>(value->double_value);
  }
  throw std::runtime_error(std::string("Invalid unsigned field ") + field);
}

std::string MsgString(const MsgValue* value, const char* field) {
  if (value == nullptr || value->type != MsgValue::Type::String) {
    throw std::runtime_error(std::string("Invalid string field ") + field);
  }
  return value->text;
}

}  // namespace llm_ime
