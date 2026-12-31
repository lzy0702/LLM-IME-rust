#pragma once

#include <cstddef>
#include <string>
#include <vector>

#include "llm_ime/msgpack.h"

namespace llm_ime {

struct Request {
  std::string type;
  std::string session_id;
  std::string keys;
  std::string text;
  std::string format;  // "json" | "packed"
  bool new_ = true;
  bool update = false;
  bool learn = true;
  int page = 1;
  int page_size = 0;
};

Request RequestFromMsg(const MsgValue& v);

struct WireCandidate {
  std::string word;
  std::size_t consumedkeys = 0;
};

struct PackedCandidates {
  std::size_t total = 0;
  std::string cand;  // "word\x1fconsumed\x1eword\x1fconsumed..."
  std::vector<WireCandidate> list;
};

// Slice by page/pageSize and build the packed string the lua/C++ frontends read.
PackedCandidates PackCandidates(const std::vector<WireCandidate>& all, int page, int page_size);

MsgValue MakeError(const std::string& message);

}  // namespace llm_ime
