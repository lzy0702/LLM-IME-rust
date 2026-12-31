#include "protocol.h"

namespace llm_ime {
namespace {

int MsgInt(const MsgValue& v, const char* field, int fallback) {
  const MsgValue* f = v.Find(field);
  if (!f) return fallback;
  if (f->type == MsgValue::Type::UInt) return static_cast<int>(f->unsigned_value);
  if (f->type == MsgValue::Type::Int) return static_cast<int>(f->signed_value);
  if (f->type == MsgValue::Type::Double) return static_cast<int>(f->double_value);
  return fallback;
}

bool MsgBool(const MsgValue& v, const char* field, bool fallback) {
  const MsgValue* f = v.Find(field);
  if (!f || f->type != MsgValue::Type::Bool) return fallback;
  return f->boolean;
}

std::string MsgStr(const MsgValue& v, const char* field) {
  const MsgValue* f = v.Find(field);
  return (f && f->type == MsgValue::Type::String) ? f->text : std::string();
}

}  // namespace

Request RequestFromMsg(const MsgValue& v) {
  Request r;
  r.type = MsgStr(v, "type");
  r.session_id = MsgStr(v, "sessionId");
  r.keys = MsgStr(v, "keys");
  r.text = MsgStr(v, "text");
  r.format = MsgStr(v, "format");
  r.new_ = MsgBool(v, "new", true);
  r.update = MsgBool(v, "update", false);
  r.learn = MsgBool(v, "learn", true);
  r.page = MsgInt(v, "page", 1);
  r.page_size = MsgInt(v, "pageSize", 0);
  return r;
}

PackedCandidates PackCandidates(const std::vector<WireCandidate>& all, int page, int page_size) {
  PackedCandidates p;
  p.total = all.size();
  std::size_t begin = 0, end = all.size();
  if (page_size > 0) {
    int pg = page < 1 ? 1 : page;
    begin = static_cast<std::size_t>(pg - 1) * page_size;
    end = begin + page_size;
    if (begin > all.size()) begin = all.size();
    if (end > all.size()) end = all.size();
  }
  for (std::size_t i = begin; i < end; ++i) {
    p.list.push_back(all[i]);
    if (!p.cand.empty()) p.cand += '\x1e';
    p.cand += all[i].word;
    p.cand += '\x1f';
    p.cand += std::to_string(all[i].consumedkeys);
  }
  return p;
}

MsgValue MakeError(const std::string& message) {
  MsgValue m = MsgValue::Map();
  m.members.emplace_back("error", MsgValue::String(message));
  return m;
}

}  // namespace llm_ime
