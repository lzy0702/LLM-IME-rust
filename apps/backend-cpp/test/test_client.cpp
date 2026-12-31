#include <windows.h>

#include <cstdint>
#include <cstdio>
#include <string>
#include <vector>

#include "json.h"
#include "llm_ime/msgpack.h"
#include "protocol.h"

using namespace llm_ime;

namespace {

bool ReadExact(HANDLE h, void* buf, DWORD n) {
  auto* p = static_cast<std::uint8_t*>(buf);
  DWORD done = 0;
  while (done < n) {
    DWORD got = 0;
    if (!ReadFile(h, p + done, n - done, &got, nullptr) || got == 0) return false;
    done += got;
  }
  return true;
}

void PrintCandidates(const MsgValue& resp) {
  const MsgValue* err = resp.Find("error");
  if (err && err->type == MsgValue::Type::String) {
    std::printf("error: %s\n", err->text.c_str());
    return;
  }
  std::printf("total=%llu count=%llu\n",
              static_cast<unsigned long long>(MsgUnsigned(resp.Find("total"), "total")),
              static_cast<unsigned long long>(MsgUnsigned(resp.Find("count"), "count")));
  const MsgValue* cand = resp.Find("cand");
  if (cand && cand->type == MsgValue::Type::String) {
    const std::string& s = cand->text;
    std::size_t i = 0, rank = 0;
    while (i < s.size()) {
      std::size_t rec_end = s.find('\x1e', i);
      if (rec_end == std::string::npos) rec_end = s.size();
      std::size_t sep = s.find('\x1f', i);
      if (sep != std::string::npos && sep < rec_end) {
        std::string word = s.substr(i, sep - i);
        std::string consumed = s.substr(sep + 1, rec_end - sep - 1);
        std::printf("  [%zu] %s (consumed=%s)\n", rank++, word.c_str(), consumed.c_str());
      }
      i = rec_end + 1;
    }
    return;
  }
  const MsgValue* arr = resp.Find("candidates");
  if (arr && arr->type == MsgValue::Type::Array) {
    std::size_t rank = 0;
    for (const auto& item : arr->items) {
      if (item.type == MsgValue::Type::Array && item.items.size() >= 2) {
        std::printf("  [%zu] %s (consumed=%llu)\n", rank++, item.items[0].text.c_str(),
                    static_cast<unsigned long long>(item.items[1].unsigned_value));
      } else if (item.type == MsgValue::Type::Map) {
        std::printf("  [%zu] %s (consumed=%llu)\n", rank++,
                    MsgString(item.Find("word"), "word").c_str(),
                    static_cast<unsigned long long>(
                        MsgUnsigned(item.Find("consumedkeys"), "consumedkeys")));
      }
    }
  }
}

}  // namespace

// usage: ime_test_client [keys] [binary|json] [pipe-path] [commit-text]
int main(int argc, char** argv) {
  std::string keys = argc >= 2 ? argv[1] : "nihao";
  std::string mode = argc >= 3 ? argv[2] : "binary";
  std::string pipe = argc >= 4 ? argv[3] : "\\\\.\\pipe\\llm_ime_cpp";
  std::string commit_text = argc >= 5 ? argv[4] : "";
  // ASCII token maps to a built-in UTF-8 context (argv arrives in the ANSI codepage).
  if (commit_text == "ctx1") commit_text = "今天天气很";
  bool binary = mode != "json";

  HANDLE h = CreateFileA(pipe.c_str(), GENERIC_READ | GENERIC_WRITE, 0, nullptr, OPEN_EXISTING, 0,
                         nullptr);
  if (h == INVALID_HANDLE_VALUE) {
    std::fprintf(stderr, "connect %s failed: %lu\n", pipe.c_str(), GetLastError());
    return 1;
  }
  DWORD pipe_mode = PIPE_READMODE_BYTE;
  SetNamedPipeHandleState(h, &pipe_mode, nullptr, nullptr);

  if (!commit_text.empty()) {
    MsgValue creq = MsgValue::Map();
    creq.members.emplace_back("type", MsgValue::String("commit"));
    creq.members.emplace_back("sessionId", MsgValue::String("test"));
    creq.members.emplace_back("text", MsgValue::String(commit_text));
    creq.members.emplace_back("new", MsgValue::Bool(true));
    DWORD cw = 0;
    bool cok = false;
    if (binary) {
      auto frame = EncodeLim1Frame(creq);
      cok = WriteFile(h, frame.data(), static_cast<DWORD>(frame.size()), &cw, nullptr) != 0;
    } else {
      std::string line = SerializeJson(creq) + "\n";
      cok = WriteFile(h, line.data(), static_cast<DWORD>(line.size()), &cw, nullptr) != 0;
    }
    if (!cok) {
      std::fprintf(stderr, "commit write failed: %lu\n", GetLastError());
      CloseHandle(h);
      return 1;
    }
    if (binary) {
      std::uint8_t header[8];
      if (!ReadExact(h, header, 8)) {
        std::fprintf(stderr, "commit response header read failed\n");
        CloseHandle(h);
        return 1;
      }
      std::uint32_t len = (static_cast<std::uint32_t>(header[4]) << 24) |
                          (static_cast<std::uint32_t>(header[5]) << 16) |
                          (static_cast<std::uint32_t>(header[6]) << 8) | header[7];
      std::vector<std::uint8_t> payload(len);
      if (!ReadExact(h, payload.data(), len)) {
        std::fprintf(stderr, "commit response payload read failed\n");
        CloseHandle(h);
        return 1;
      }
      DecodeMessagePack(payload);
    } else {
      std::string line;
      char c = 0;
      DWORD got = 0;
      while (ReadFile(h, &c, 1, &got, nullptr) && got == 1 && c != '\n') line += c;
    }
    std::printf("committed: %s\n", commit_text.c_str());
  }

  MsgValue req = MsgValue::Map();
  req.members.emplace_back("type", MsgValue::String("candidates"));
  req.members.emplace_back("sessionId", MsgValue::String("test"));
  req.members.emplace_back("keys", MsgValue::String(keys));
  req.members.emplace_back("new", MsgValue::Bool(true));
  req.members.emplace_back("page", MsgValue::UInt(1));
  req.members.emplace_back("pageSize", MsgValue::UInt(10));

  DWORD written = 0;
  bool ok = false;
  if (binary) {
    auto frame = EncodeLim1Frame(req);
    ok = WriteFile(h, frame.data(), static_cast<DWORD>(frame.size()), &written, nullptr) != 0;
  } else {
    std::string line = SerializeJson(req) + "\n";
    ok = WriteFile(h, line.data(), static_cast<DWORD>(line.size()), &written, nullptr) != 0;
  }
  if (!ok) {
    std::fprintf(stderr, "write failed: %lu\n", GetLastError());
    CloseHandle(h);
    return 1;
  }

  MsgValue resp;
  if (binary) {
    std::uint8_t header[8];
    if (!ReadExact(h, header, 8) || header[0] != 'L' || header[1] != 'I' || header[2] != 'M' ||
        header[3] != '1') {
      std::fprintf(stderr, "bad frame header\n");
      CloseHandle(h);
      return 1;
    }
    std::uint32_t len = (static_cast<std::uint32_t>(header[4]) << 24) |
                        (static_cast<std::uint32_t>(header[5]) << 16) |
                        (static_cast<std::uint32_t>(header[6]) << 8) | header[7];
    std::vector<std::uint8_t> payload(len);
    if (!ReadExact(h, payload.data(), len)) {
      std::fprintf(stderr, "short frame payload\n");
      CloseHandle(h);
      return 1;
    }
    resp = DecodeMessagePack(payload);
  } else {
    std::string line;
    char c = 0;
    DWORD got = 0;
    while (ReadFile(h, &c, 1, &got, nullptr) && got == 1 && c != '\n') line += c;
    resp = ParseJson(line);
  }
  CloseHandle(h);

  PrintCandidates(resp);
  return 0;
}
