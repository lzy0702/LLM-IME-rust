#pragma once

#include <string>
#include <string_view>

#include "llm_ime/msgpack.h"

namespace llm_ime {

// JSON <-> MsgValue so the line-JSON and LIM1/MessagePack wire formats share one
// request/response representation.
MsgValue ParseJson(std::string_view text);
std::string SerializeJson(const MsgValue& value);

}  // namespace llm_ime
