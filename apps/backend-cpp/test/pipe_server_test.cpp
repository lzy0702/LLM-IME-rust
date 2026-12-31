// Pipe-server hardening test (B5): protocol robustness and connection lifetime.
//
//   - a normal small LIM1 request round-trips,
//   - an oversized LIM1 length header (0xFFFFFFFF) closes ONLY that connection
//     (the server must not allocate the announced payload or die),
//   - the server keeps serving afterwards: a reconnect + normal request works,
//   - a frame exactly at the 4 MiB cap is not dropped by the length guard; the
//     garbage payload gets an error response and the connection stays usable,
//   - a JSON line request still round-trips on the same server,
//   - a disconnect during a running handler still raises on_disconnect,
//   - a client that simply disconnects leaves the server alive.
//
// The server under test runs in-process on a unique pipe name (never the live
// 40001 backend) with a stub handler that echoes the request. The process exits
// through std::_Exit because the accept loop runs forever.
//
// Wired into CTest in both trees (C1): the backend tree builds and registers it
// directly; the ime tree builds it through LlmImeCancellationTests dependencies.
// exit 0 = pass, 1 = failure.
// usage: ime_pipe_server_test

#include <windows.h>

#include <atomic>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <stdexcept>
#include <string>
#include <thread>
#include <vector>

#include "llm_ime/msgpack.h"
#include "pipe_server.h"
#include "protocol.h"

using namespace llm_ime;

namespace {

int g_failures = 0;

// Signaled by on_disconnect when a client disappears while a handler runs.
HANDLE g_disconnect_event = nullptr;

void Check(bool ok, const char* what) {
  if (!ok) {
    ++g_failures;
    std::printf("FAIL: %s\n", what);
  }
}

std::string UniquePipeName() {
  char name[128];
  std::snprintf(name, sizeof(name), "\\\\.\\pipe\\llm_ime_pipe_test_%lu_%llu",
                static_cast<unsigned long>(GetCurrentProcessId()),
                static_cast<unsigned long long>(GetTickCount64()));
  return name;
}

// The stub replaces the engine: echo the request fields the test inspects. A
// "block" key simulates a long decode so a client can disappear mid-handler.
MsgValue EchoHandler(const MsgValue& req, bool binary, PipeConnState&) {
  MsgValue resp = MsgValue::Map();
  resp.members.emplace_back("type", MsgValue::String("echo"));
  resp.members.emplace_back("binary", MsgValue::Bool(binary));
  const MsgValue* keys = req.Find("keys");
  const std::string key_text =
      keys != nullptr && keys->type == MsgValue::Type::String ? keys->text : std::string();
  if (key_text == "block") Sleep(1500);
  resp.members.emplace_back("keys", MsgValue::String(key_text));
  return resp;
}

HANDLE ConnectClient(const std::string& pipe, DWORD timeout_ms) {
  const ULONGLONG deadline = GetTickCount64() + timeout_ms;
  while (GetTickCount64() < deadline) {
    HANDLE h = CreateFileA(pipe.c_str(), GENERIC_READ | GENERIC_WRITE, 0, nullptr,
                           OPEN_EXISTING, 0, nullptr);
    if (h != INVALID_HANDLE_VALUE) return h;
    if (GetLastError() != ERROR_PIPE_BUSY) return INVALID_HANDLE_VALUE;
    WaitNamedPipeA(pipe.c_str(), 50);
  }
  return INVALID_HANDLE_VALUE;
}

// Wait until the pipe has bytes to read (or is gone, so ReadFile reports it).
bool WaitReadable(HANDLE h, DWORD timeout_ms) {
  const ULONGLONG deadline = GetTickCount64() + timeout_ms;
  while (GetTickCount64() < deadline) {
    DWORD available = 0;
    if (!PeekNamedPipe(h, nullptr, 0, nullptr, &available, nullptr)) return true;
    if (available > 0) return true;
    Sleep(5);
  }
  return false;
}

bool ReadExact(HANDLE h, void* data, DWORD size, DWORD timeout_ms) {
  auto* p = static_cast<char*>(data);
  DWORD done = 0;
  while (done < size) {
    if (!WaitReadable(h, timeout_ms)) return false;
    DWORD got = 0;
    if (!ReadFile(h, p + done, size - done, &got, nullptr) || got == 0) return false;
    done += got;
  }
  return true;
}

bool WriteAll(HANDLE h, const void* data, DWORD size) {
  auto* p = static_cast<const char*>(data);
  DWORD done = 0;
  while (done < size) {
    DWORD written = 0;
    if (!WriteFile(h, p + done, size - done, &written, nullptr) || written == 0) return false;
    done += written;
  }
  return true;
}

MsgValue ReadLim1Response(HANDLE h) {
  std::uint8_t header[8] = {};
  if (!ReadExact(h, header, sizeof(header), 5000)) throw std::runtime_error("no response header");
  if (std::memcmp(header, "LIM1", 4) != 0) throw std::runtime_error("bad response magic");
  const std::uint32_t length = (static_cast<std::uint32_t>(header[4]) << 24) |
                               (static_cast<std::uint32_t>(header[5]) << 16) |
                               (static_cast<std::uint32_t>(header[6]) << 8) | header[7];
  std::vector<std::uint8_t> payload(length);
  if (!ReadExact(h, payload.data(), length, 5000)) throw std::runtime_error("short payload");
  return DecodeMessagePack(payload);
}

std::string ReadJsonLine(HANDLE h) {
  std::string line;
  char c = 0;
  while (ReadExact(h, &c, 1, 5000)) {
    if (c == '\n') return line;
    line += c;
  }
  return line;
}

MsgValue MakeRequest() {
  MsgValue req = MsgValue::Map();
  req.members.emplace_back("type", MsgValue::String("candidates"));
  req.members.emplace_back("sessionId", MsgValue::String("b5-test"));
  req.members.emplace_back("keys", MsgValue::String("nihao"));
  return req;
}

bool RoundTripBinary(const std::string& pipe, const char* what) {
  HANDLE h = ConnectClient(pipe, 2000);
  if (h == INVALID_HANDLE_VALUE) {
    Check(false, what);
    return false;
  }
  const auto frame = EncodeLim1Frame(MakeRequest());
  bool ok = WriteAll(h, frame.data(), static_cast<DWORD>(frame.size()));
  if (ok) {
    try {
      const MsgValue resp = ReadLim1Response(h);
      const MsgValue* keys = resp.Find("keys");
      ok = keys != nullptr && keys->type == MsgValue::Type::String && keys->text == "nihao";
    } catch (const std::exception&) {
      ok = false;
    }
  }
  CloseHandle(h);
  Check(ok, what);
  return ok;
}

// The server is expected to close this connection; a read must then return
// 0 bytes or fail, and Peek must report the pipe gone. Never wait for a payload.
bool ExpectServerDrop(HANDLE h, const char* what) {
  const ULONGLONG deadline = GetTickCount64() + 5000;
  while (GetTickCount64() < deadline) {
    DWORD available = 0;
    if (!PeekNamedPipe(h, nullptr, 0, nullptr, &available, nullptr)) {
      Check(true, what);
      return true;
    }
    if (available > 0) {
      // A response would mean the server tried to answer the bogus frame.
      char byte = 0;
      DWORD got = 0;
      ReadFile(h, &byte, 1, &got, nullptr);
      break;
    }
    Sleep(5);
  }
  Check(false, what);
  return false;
}

}  // namespace

int main() {
  const std::string pipe = UniquePipeName();
  g_disconnect_event = CreateEventW(nullptr, TRUE, FALSE, nullptr);
  if (g_disconnect_event == nullptr) {
    std::printf("FAIL: CreateEvent\n");
    return 1;
  }
  std::atomic<bool> listening{false};
  std::thread server([&]() {
    RunPipeServer(pipe, EchoHandler, [&]() { listening.store(true); },
                  [](const PipeConnState&) { SetEvent(g_disconnect_event); });
  });
  server.detach();

  for (int i = 0; i < 300 && !listening.load(); ++i) Sleep(10);
  Check(listening.load(), "server starts listening");
  std::printf("pipe_server_test: pipe %s\n", pipe.c_str());

  RoundTripBinary(pipe, "normal LIM1 request round-trips");

  // Malicious length: 0xFFFFFFFF would wrap kHeaderSize + length and, before the
  // fix, made the server wait for/allocate ~4 GiB. It must drop this connection.
  {
    HANDLE h = ConnectClient(pipe, 2000);
    Check(h != INVALID_HANDLE_VALUE, "malicious client connects");
    if (h != INVALID_HANDLE_VALUE) {
      const std::uint8_t header[8] = {'L', 'I', 'M', '1', 0xff, 0xff, 0xff, 0xff};
      Check(WriteAll(h, header, sizeof(header)), "oversized header written");
      ExpectServerDrop(h, "oversized frame drops only that connection");
      CloseHandle(h);
    }
  }

  // Server must still be alive and serving after the bogus frame.
  RoundTripBinary(pipe, "server still serves after the oversized frame");

  // Boundary: a frame exactly at the cap (4 MiB == kMaxFrameBytes in
  // pipe_server.cpp) is NOT dropped by the length guard. The payload is garbage,
  // so the server answers with an error frame and the connection stays usable.
  {
    HANDLE h = ConnectClient(pipe, 2000);
    Check(h != INVALID_HANDLE_VALUE, "boundary client connects");
    if (h != INVALID_HANDLE_VALUE) {
      const std::uint32_t cap = 4 * 1024 * 1024;
      std::vector<std::uint8_t> frame = {
          'L', 'I', 'M', '1', static_cast<std::uint8_t>(cap >> 24),
          static_cast<std::uint8_t>(cap >> 16), static_cast<std::uint8_t>(cap >> 8),
          static_cast<std::uint8_t>(cap)};
      frame.resize(8 + cap, 0);  // zeroed garbage payload
      Check(WriteAll(h, frame.data(), static_cast<DWORD>(frame.size())),
            "at-cap frame written");
      try {
        const MsgValue resp = ReadLim1Response(h);
        Check(resp.Find("error") != nullptr, "at-cap frame answered with an error, not dropped");
      } catch (const std::exception&) {
        Check(false, "at-cap frame answered with an error, not dropped");
      }
      const auto follow_up = EncodeLim1Frame(MakeRequest());
      Check(WriteAll(h, follow_up.data(), static_cast<DWORD>(follow_up.size())),
            "follow-up frame written");
      try {
        const MsgValue resp = ReadLim1Response(h);
        const MsgValue* keys = resp.Find("keys");
        Check(keys != nullptr && keys->text == "nihao",
              "same connection still serves after the at-cap frame");
      } catch (const std::exception&) {
        Check(false, "same connection still serves after the at-cap frame");
      }
      CloseHandle(h);
    }
  }

  // JSON line path unchanged.
  {
    HANDLE h = ConnectClient(pipe, 2000);
    Check(h != INVALID_HANDLE_VALUE, "json client connects");
    if (h != INVALID_HANDLE_VALUE) {
      const std::string line = "{\"type\":\"candidates\",\"sessionId\":\"b5-test\",\"keys\":\"nihao\"}\n";
      Check(WriteAll(h, line.data(), static_cast<DWORD>(line.size())), "json line written");
      const std::string resp = ReadJsonLine(h);
      Check(resp.find("\"echo\"") != std::string::npos && resp.find("nihao") != std::string::npos,
            "json request round-trips");
      CloseHandle(h);
    }
  }

  // A disconnect while the handler is running still raises on_disconnect: the
  // watcher now polls only during the handler (with backoff), not while idle.
  {
    ResetEvent(g_disconnect_event);
    HANDLE h = ConnectClient(pipe, 2000);
    Check(h != INVALID_HANDLE_VALUE, "blocking client connects");
    if (h != INVALID_HANDLE_VALUE) {
      MsgValue req = MsgValue::Map();
      req.members.emplace_back("type", MsgValue::String("candidates"));
      req.members.emplace_back("sessionId", MsgValue::String("b5-test"));
      req.members.emplace_back("keys", MsgValue::String("block"));
      const auto frame = EncodeLim1Frame(req);
      Check(WriteAll(h, frame.data(), static_cast<DWORD>(frame.size())),
            "blocking frame written");
      CloseHandle(h);  // disappear while the handler is still running
      Check(WaitForSingleObject(g_disconnect_event, 5000) == WAIT_OBJECT_0,
            "mid-handler disconnect raises on_disconnect");
    }
  }
  RoundTripBinary(pipe, "server still serves after a mid-handler disconnect");

  // A plain disconnect must not take the server down.
  {
    HANDLE h = ConnectClient(pipe, 2000);
    Check(h != INVALID_HANDLE_VALUE, "disconnect client connects");
    if (h != INVALID_HANDLE_VALUE) CloseHandle(h);
  }
  RoundTripBinary(pipe, "server still serves after a client disconnect");

  std::printf(g_failures == 0 ? "pipe_server_test: OK\n" : "pipe_server_test: %d failure(s)\n",
              g_failures);
  std::fflush(stdout);
  // The accept loop runs forever; skip static destructors that could race it.
  std::_Exit(g_failures == 0 ? 0 : 1);
}
