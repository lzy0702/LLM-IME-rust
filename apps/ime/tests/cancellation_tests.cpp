// M21 gui-tail-spike-fix cancellation regressions (ASCII only).
//
// R1 rework (review 2026-12-15, p1-4items): the backend runs as the real
// product exe (spawned, exclusive pipe + HTTP), so the test TU carries only
// ime-tree headers (no second llm_ime::Candidate layout, no in-process
// Backend/dict heap surface). Requests are driven through the pipe by hand
// (LIM1 frames) so disconnect ordering is deterministic.
//
//   TestPostIoTailBound        - mode-1 bound (unchanged): parse+merge of a
//                                superseded 340-candidate payload <= 10ms.
//   TestStaleDisconnect        - Phase A: gen1 decodes, its connection closes
//                                20ms in -> gen1 must stop early (in-flight
//                                cancel path exercised; the black-box
//                                assertions are Phase B and the reconnect).
//                                Phase B: gen1b completes on conn1b (response
//                                read, conn kept open); gen2 is sent on conn2
//                                and decodes immediately; conn1b closes
//                                ~0.5*D2 into gen2's decode -> the cancel
//                                epoch binds to conn1b's own request (gen1b's
//                                epoch < gen2's), so gen2 stays complete:
//                                packed candidate list == baseline. A stale
//                                global epoch cancels the ACTIVE gen2 (RED).
//                                Reconnect (conn3) is covered too.
//   TestHttpParallel           - a pipe candidates request is in flight and
//                                its connection closes (cancel raised); the
//                                concurrent HTTP /api/ime/candidates response
//                                must equal the reference backend's (HTTP never
//                                treats an empty eval_next as a normal result).
//   TestCommitTrimSession      - a commit (learn=true, ctx 512 so
//                                trim_context_if_needed is reachable) runs
//                                while its connection closes mid-commit;
//                                commit/trim must not see the cancel check
//                                (only the candidates completion loop is
//                                cancellable). Candidates + a session
//                                save/load round trip must then equal the
//                                reference backend.
//   TestEpochRace              - monotonic-max cancel epoch, black-box: X
//                                (old connection) and N (current connection)
//                                share a fresh session; X's response is read
//                                back (N then decodes), the CURRENT connection
//                                closes first (cancel = N), the old connection
//                                5ms later (epoch X < N; monotonic max keeps
//                                N). N's response went to its closed
//                                connection, but note_candidates records the
//                                served list in backend state: /api/inputlog's
//                                lastCandidates must differ from the
//                                reference backend's uncancelled N (RED: the
//                                old epoch overwrites N -> N completes ->
//                                lists equal).
//   TestHttpOrderTruncate      - HTTP candidates start first (mu_ held ~decode
//                                time); a NEWER pipe request queues behind them
//                                and its connection closes while the HTTP
//                                decode is in flight; the HTTP response must
//                                equal the reference backend's (scope
//                                inheritance: the inner scope arms only under
//                                a legitimate outer pipe candidates dispatch).
#ifndef _CRT_SECURE_NO_WARNINGS
#define _CRT_SECURE_NO_WARNINGS
#endif
#ifndef _WINSOCK_DEPRECATED_NO_WARNINGS
#define _WINSOCK_DEPRECATED_NO_WARNINGS
#endif
#include <winsock2.h>

#include <Windows.h>

#include <chrono>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <exception>
#include <fstream>
#include <string>
#include <thread>
#include <vector>

#include "llm_ime/msgpack.h"
#include "llm_ime/protocol.h"
#include "llm_ime/symbol_table.h"

using namespace llm_ime;
using Clock = std::chrono::steady_clock;

namespace {

void Require(bool condition, const char* message) {
  if (!condition) throw std::runtime_error(message);
}

double ElapsedMs(const Clock::time_point& first) {
  return std::chrono::duration<double, std::milli>(Clock::now() - first).count();
}

std::wstring PipePath(const wchar_t* name) {
  return L"\\\\.\\pipe\\llm_ime_cancel_" + std::wstring(name);
}

std::string ToAnsi(const std::wstring& text) {
  std::string out;
  out.reserve(text.size());
  for (const wchar_t c : text) out.push_back(static_cast<char>(c));
  return out;
}

// ---------------------------------------------------------------------------
// Backend process harness
// ---------------------------------------------------------------------------

struct BackendProc {
  std::wstring pipe;
  int port = 0;
  std::string data_dir;
  std::string stdout_path;
  PROCESS_INFORMATION pi{};
};

std::string EnvOr(const char* name, const std::string& fallback) {
  const char* value = std::getenv(name);
  return (value != nullptr && value[0] != '\0') ? value : fallback;
}

std::string TestModelPath() {
  const char* env = std::getenv("LLM_IME_TEST_MODEL");
  if (env != nullptr && std::ifstream(env).good()) return env;
  return {};
}

std::string TestBackendExe() {
  return EnvOr("LLM_IME_TEST_BACKEND_EXE", "");
}

std::string TempDir(const std::string& tag) {
  char temp[MAX_PATH] = {};
  GetTempPathA(MAX_PATH, temp);
  std::string dir = std::string(temp) + "llm_ime_cancel_" + tag + "_" +
                    std::to_string(GetCurrentProcessId());
  CreateDirectoryA(dir.c_str(), nullptr);
  return dir;
}

BackendProc SpawnBackend(const std::string& tag, int port, const std::string& ctx) {
  BackendProc proc;
  // Pipe names and ports are unique per test process: a leftover backend from
  // an earlier run would otherwise own the exclusive pipe instance (and the
  // port), making this run's backend exit at FIRST_PIPE_INSTANCE.
  const std::wstring suffix =
      L"_" + std::to_wstring(GetCurrentProcessId());
  proc.pipe =
      PipePath((L"m21_" + std::wstring(tag.begin(), tag.end()) + suffix).c_str());
  proc.port = port + (GetCurrentProcessId() % 400);
  proc.data_dir = TempDir(tag);
  proc.stdout_path = proc.data_dir + "/backend-stdout.log";
  const std::string model = TestModelPath();
  const std::string assets =
      EnvOr("LLM_IME_TEST_ASSETS", "C:/Program Files/llm-ime/backend/assets");
  const std::string device = EnvOr("LLM_IME_TEST_DEVICE", "cpu");
  // Model/assets go through env (cmd `set` values keep spaces; quoted argv
  // segments get mangled by cmd /c quote stripping). Every `set` is quoted:
  // unquoted `set X=v & ...` swallows the space before `&` into the value.
  std::string env_block =
      "set \"LLM_IME_PIPE=" + ToAnsi(proc.pipe) + "\" & set \"PORT=" +
      std::to_string(proc.port) + "\" & set \"LLM_IME_DATA_DIR=" + proc.data_dir +
      "\" & set \"LLM_IME_MODEL=" + model + "\" & set \"LLM_IME_ASSETS=" +
      assets + "\" & set \"LLM_IME_DEVICE=" + device +
      "\" & set \"LLM_IME_CTX=" + ctx + "\" & set \"LLM_IME_PROMPT_DEDUP=1\"";
  // cmd-level redirection: handle inheritance through cmd proved unreliable
  // (backend stdout log stayed empty while the backend ran fine).
  const std::string full = "cmd /c " + env_block + " & " + TestBackendExe() +
                           " > \"" + proc.stdout_path + "\" 2>&1";
  std::printf("cancel: spawn port=%d cmd=%s\n", proc.port, full.c_str());
  HANDLE stdout_file = CreateFileA(proc.stdout_path.c_str(), GENERIC_WRITE, 0, nullptr,
                                   CREATE_ALWAYS, 0, nullptr);
  Require(stdout_file != INVALID_HANDLE_VALUE, "stdout log create failed");
  STARTUPINFOA startup{};
  startup.cb = sizeof(startup);
  startup.dwFlags = STARTF_USESTDHANDLES;
  startup.hStdOutput = stdout_file;
  startup.hStdError = stdout_file;
  PROCESS_INFORMATION info{};
  char cmd_buf[4096];
  Require(full.size() < sizeof(cmd_buf), "backend command line too long");
  std::memcpy(cmd_buf, full.c_str(), full.size() + 1);
  Require(CreateProcessA(nullptr, cmd_buf, nullptr, nullptr, TRUE, 0, nullptr, nullptr,
                         &startup, &info),
          "backend spawn failed");
  CloseHandle(stdout_file);
  proc.pi = info;
  return proc;
}

void WaitBackendReady(BackendProc& proc) {
  // The pipe instance exists before the first client; discovery + HTTP bind
  // follow. Retry the pipe open, then require runtime/server.json.
  for (int attempt = 0; attempt < 600; ++attempt) {
    HANDLE h = CreateFileW(proc.pipe.c_str(), GENERIC_READ | GENERIC_WRITE, 0, nullptr,
                           OPEN_EXISTING, 0, nullptr);
    if (h != INVALID_HANDLE_VALUE) {
      CloseHandle(h);
      break;
    }
    std::this_thread::sleep_for(std::chrono::milliseconds(100));
  }
  for (int attempt = 0; attempt < 600; ++attempt) {
    const std::string discovery = proc.data_dir + "/runtime/server.json";
    if (std::ifstream(discovery).good()) return;
    std::this_thread::sleep_for(std::chrono::milliseconds(100));
  }
  throw std::runtime_error("backend ready timeout (discovery)");
}

void StopBackend(BackendProc& proc) {
  // TerminateProcess on the cmd host leaves the backend exe (cmd's child)
  // running; the survivor keeps inherited stdout handles (under CTest: the
  // capture pipe) alive and stalls completion. Kill the whole tree instead.
  char tree_kill[96];
  std::snprintf(tree_kill, sizeof(tree_kill),
                "taskkill /F /T /PID %lu >nul 2>&1",
                static_cast<unsigned long>(GetProcessId(proc.pi.hProcess)));
  std::system(tree_kill);
  TerminateProcess(proc.pi.hProcess, 0);
  WaitForSingleObject(proc.pi.hProcess, 10000);
  CloseHandle(proc.pi.hProcess);
  CloseHandle(proc.pi.hThread);
}

// ---------------------------------------------------------------------------
// Pipe client (LIM1 frames, one connection per request)
// ---------------------------------------------------------------------------

struct PipeConn {
  HANDLE h = INVALID_HANDLE_VALUE;
};

PipeConn OpenPipe(const std::wstring& path) {
  PipeConn conn;
  for (int attempt = 0; attempt < 200 && conn.h == INVALID_HANDLE_VALUE; ++attempt) {
    conn.h = CreateFileW(path.c_str(), GENERIC_READ | GENERIC_WRITE, 0, nullptr,
                         OPEN_EXISTING, 0, nullptr);
    if (conn.h == INVALID_HANDLE_VALUE) {
      std::this_thread::sleep_for(std::chrono::milliseconds(50));
    }
  }
  Require(conn.h != INVALID_HANDLE_VALUE, "pipe connect failed");
  DWORD mode = PIPE_READMODE_BYTE;
  SetNamedPipeHandleState(conn.h, &mode, nullptr, nullptr);
  return conn;
}

bool ReadExact(HANDLE h, void* buffer, std::size_t size) {
  auto* bytes = static_cast<unsigned char*>(buffer);
  std::size_t got = 0;
  while (got < size) {
    DWORD read = 0;
    if (!ReadFile(h, bytes + got, static_cast<DWORD>(size - got), &read, nullptr) ||
        read == 0) {
      return false;
    }
    got += read;
  }
  return true;
}

MsgValue ReadFrame(PipeConn& conn) {
  std::uint8_t header[8];
  Require(ReadExact(conn.h, header, sizeof(header)), "response header read failed");
  Require(header[0] == 'L' && header[1] == 'I' && header[2] == 'M' && header[3] == '1',
          "response is not a LIM1 frame");
  const std::uint32_t length =
      (static_cast<std::uint32_t>(header[4]) << 24) |
      (static_cast<std::uint32_t>(header[5]) << 16) |
      (static_cast<std::uint32_t>(header[6]) << 8) | header[7];
  // DecodeLim1Frame expects the whole frame (header + payload).
  std::vector<std::uint8_t> frame(static_cast<std::size_t>(8) + length);
  std::memcpy(frame.data(), header, sizeof(header));
  Require(ReadExact(conn.h, frame.data() + 8, length), "response payload read failed");
  return DecodeLim1Frame(frame);
}

void SendRequest(PipeConn& conn, MsgValue request) {
  auto frame = EncodeLim1Frame(request);
  DWORD written = 0;
  Require(WriteFile(conn.h, frame.data(), static_cast<DWORD>(frame.size()), &written,
                    nullptr) &&
              written == frame.size(),
          "request write failed");
}

void SendCandidates(PipeConn& conn, const std::string& session, const std::string& keys) {
  MsgValue request = MsgValue::Map();
  request.members.emplace_back("type", MsgValue::String("candidates"));
  request.members.emplace_back("sessionId", MsgValue::String(session));
  request.members.emplace_back("keys", MsgValue::String(keys));
  SendRequest(conn, request);
}

void SendCommit(PipeConn& conn, const std::string& session, const std::string& text) {
  MsgValue request = MsgValue::Map();
  request.members.emplace_back("type", MsgValue::String("commit"));
  request.members.emplace_back("sessionId", MsgValue::String(session));
  request.members.emplace_back("text", MsgValue::String(text));
  request.members.emplace_back("new", MsgValue::Bool(true));
  request.members.emplace_back("update", MsgValue::Bool(false));
  request.members.emplace_back("learn", MsgValue::Bool(true));
  SendRequest(conn, request);
}

struct CandidatesReadout {
  std::string packed;
  long long count = -1;
};

CandidatesReadout ReadCandidates(PipeConn& conn) {
  MsgValue response = ReadFrame(conn);
  const MsgValue* error = response.Find("error");
  Require(error == nullptr, error != nullptr ? error->text.c_str() : "error");
  const MsgValue* cand = response.Find("cand");
  Require(cand != nullptr, "candidates response has no cand field");
  CandidatesReadout out;
  out.packed = cand->text;
  const MsgValue* count = response.Find("count");
  if (count != nullptr && count->type == MsgValue::Type::UInt) {
    out.count = static_cast<long long>(count->unsigned_value);
  }
  return out;
}

MsgValue RequireFrameOk(PipeConn& conn, const char* message) {
  MsgValue response = ReadFrame(conn);
  const MsgValue* error = response.Find("error");
  Require(error == nullptr, error != nullptr ? error->text.c_str() : message);
  return response;
}

void RequirePackedEqual(const CandidatesReadout& actual, const CandidatesReadout& expected,
                        const char* message) {
  if (actual.packed == expected.packed) return;
  const std::string actual_head = actual.packed.substr(0, 120);
  const std::string expected_head = expected.packed.substr(0, 120);
  std::fprintf(stderr, "cancel: %s\n  actual   n=%lld head=[%s]\n  expected n=%lld head=[%s]\n",
               message, actual.count, actual_head.c_str(), expected.count,
               expected_head.c_str());
  throw std::runtime_error(message);
}

// ---------------------------------------------------------------------------
// HTTP client (WinHttp)
// ---------------------------------------------------------------------------

// Raw Winsock HTTP/1.1 exchange (Connection: close): deterministic body read,
// no WinHttp session quirks. The response body is compared across backends.
std::string HttpRaw(int port, const std::string& method, const std::string& path,
                    const std::string& body) {
  SOCKET sock = socket(AF_INET, SOCK_STREAM, IPPROTO_TCP);
  Require(sock != INVALID_SOCKET, "HTTP socket failed");
  sockaddr_in addr{};
  addr.sin_family = AF_INET;
  addr.sin_port = htons(static_cast<unsigned short>(port));
  addr.sin_addr.s_addr = inet_addr("127.0.0.1");
  const bool connected = connect(sock, reinterpret_cast<sockaddr*>(&addr), sizeof(addr)) == 0;
  if (!connected) {
    std::fprintf(stderr, "cancel: HTTP connect %s:%d failed wsa=%ld\n",
                 "127.0.0.1", port, static_cast<long>(WSAGetLastError()));
  }
  Require(connected, "HTTP connect failed");
  std::string request = method + " " + path +
                        " HTTP/1.1\r\nHost: 127.0.0.1:" + std::to_string(port) +
                        "\r\nContent-Type: application/json"
                        "\r\nContent-Length: " +
                        std::to_string(body.size()) + "\r\nConnection: close\r\n\r\n" + body;
  send(sock, request.data(), static_cast<int>(request.size()), 0);
  std::string response;
  char chunk[4096];
  for (;;) {
    const int got = recv(sock, chunk, sizeof(chunk), 0);
    if (got <= 0) break;
    response.append(chunk, static_cast<std::size_t>(got));
  }
  closesocket(sock);
  // Fail loudly on non-2xx instead of letting a guard error body (e.g. a 403
  // from the Host/DNS-rebinding guard) flow into cross-backend comparisons.
  const std::size_t status_pos = response.find(' ');
  const long status =
      status_pos == std::string::npos ? 0 : std::strtol(response.c_str() + status_pos + 1, nullptr, 10);
  if (status < 200 || status >= 300) {
    std::fprintf(stderr, "cancel: HTTP %s -> status %ld, raw=[%.300s]\n", path.c_str(), status,
                 response.c_str());
  }
  Require(status >= 200 && status < 300, "HTTP returned non-2xx status");
  const std::size_t header_end = response.find("\r\n\r\n");
  Require(header_end != std::string::npos, "HTTP response lacks header terminator");
  const std::string out = response.substr(header_end + 4);
  if (out.empty()) {
    std::fprintf(stderr, "cancel: HTTP %s returned empty body\n", path.c_str());
  }
  Require(!out.empty(), "HTTP response empty");
  return out;
}

std::string HttpPostJson(int port, const std::string& path, const std::string& body) {
  return HttpRaw(port, "POST", path, body);
}

std::string HttpGetRaw(int port, const std::string& path) {
  return HttpRaw(port, "GET", path, "{}");
}

// ---------------------------------------------------------------------------
// mode-1 bound (unchanged from R0)
// ---------------------------------------------------------------------------

MsgValue CandidatesPayload(int count) {
  std::string packed;
  for (int i = 0; i < count; ++i) {
    if (i) packed += '\x1e';
    packed += "word" + std::to_string(i);
    packed += '\x1f';
    packed += std::to_string(2 + i % 5);
  }
  MsgValue response = MsgValue::Map();
  response.members.emplace_back("punctStyle", MsgValue::String("full"));
  response.members.emplace_back("total", MsgValue::UInt(static_cast<std::uint64_t>(count)));
  response.members.emplace_back("count", MsgValue::UInt(static_cast<std::uint64_t>(count)));
  response.members.emplace_back("cand", MsgValue::String(packed));
  return response;
}

void TestPostIoTailBound() {
  const MsgValue payload = CandidatesPayload(340);
  const auto frame = EncodeLim1Frame(payload);
  const std::string packed(reinterpret_cast<const char*>(frame.data()), frame.size());
  Require(!packed.empty(), "payload builder produced no candidates");
  const Clock::time_point started = Clock::now();
  for (int round = 0; round < 5; ++round) {
    const auto parsed = ParseCandidatesResponseEx(packed);
    Require(parsed.candidates.size() == 340, "packed payload parse mismatch");
    const auto merged = MergeInlineSymbolCandidates("jintiantianqi", parsed.candidates);
    Require(!merged.empty(), "merge produced no candidates");
  }
  const double per_round_ms = ElapsedMs(started) / 5.0;
  std::printf("cancellation: post-IO tail (parse+merge, 340 candidates) "
              "%.3f ms/round\n",
              per_round_ms);
  Require(per_round_ms <= 10.0,
          "post-IO tail exceeds 10ms: superseded-request CPU tail is large");
}

// ---------------------------------------------------------------------------
// Shared state for the real-stack tests
// ---------------------------------------------------------------------------

const char* kLongKey = "jintiantianqihenhaoaoshengdegaoxuqidu";
const char* kSession = "m21r";
std::string g_big_text;
int g_failures = 0;
int g_matched_steps = 0;
std::string g_only;

bool StepSelected(const char* name) {
  return g_only.empty() || std::string(name).find(g_only) != std::string::npos;
}

// ---------------------------------------------------------------------------
// stale-disconnect binding (gen2 must survive conn1's late disconnect)
// ---------------------------------------------------------------------------

long long CtxTokens(const BackendProc& proc) {
  const std::string status = HttpGetRaw(proc.port, "/api/status");
  const std::string marker = "\"contextTokenCount\":";
  const std::size_t at = status.find(marker);
  return at == std::string::npos ? -1
                                 : std::atoll(status.c_str() + at + marker.size());
}

// Words of the "lastCandidates":{"candidates":[...]} array in an /api/inputlog
// body: note_candidates records the served list of every candidates dispatch,
// including one whose pipe write went to a closed connection.
std::vector<std::string> LastCandidatesWords(const std::string& body) {
  std::vector<std::string> words;
  const std::size_t key = body.find("\"lastCandidates\"");
  if (key == std::string::npos) return words;
  const std::size_t open = body.find("\"candidates\":[", key);
  if (open == std::string::npos) return words;
  std::size_t pos = open + 14;  // skip "candidates":[
  if (pos < body.size() && body[pos] == ']') return words;
  while (pos < body.size()) {
    const std::size_t quote = body.find('"', pos);
    if (quote == std::string::npos) break;
    const std::size_t close = body.find('"', quote + 1);
    if (close == std::string::npos) break;
    words.push_back(body.substr(quote + 1, close - quote - 1));
    pos = close + 1;
    // Stop at the array close (the words are quote-free UTF-8).
    std::size_t scan = close + 1;
    while (scan < body.size() && (body[scan] == ',' || body[scan] == ' ')) ++scan;
    if (scan < body.size() && body[scan] == ']') break;
  }
  return words;
}

void TestStaleDisconnect(BackendProc& primary, BackendProc& reference) {
  std::printf("cancellation: ctx_ready=%lld\n", CtxTokens(primary));
  PipeConn base = OpenPipe(primary.pipe);
  const Clock::time_point base_started = Clock::now();
  SendCandidates(base, kSession, kLongKey);
  const CandidatesReadout baseline = ReadCandidates(base);
  Require(baseline.count > 0, "baseline candidates empty");
  const double baseline_ms = ElapsedMs(base_started);
  CloseHandle(base.h);
  std::printf("cancellation: ctx_after_baseline=%lld\n", CtxTokens(primary));
  // Warm probe: the baseline above carries first-request warmup and overstates
  // the steady-state decode cost D2 that gen2 will pay. Phase B closes conn1b
  // ~0.5*D2_warm into gen2's decode; using the cold baseline would land the
  // close after gen2 finished (no cancel window at all).
  PipeConn base2 = OpenPipe(primary.pipe);
  const Clock::time_point warm_started = Clock::now();
  SendCandidates(base2, kSession, kLongKey);
  ReadCandidates(base2);
  const double warm_ms = ElapsedMs(warm_started);
  CloseHandle(base2.h);

  PipeConn ref_base = OpenPipe(reference.pipe);
  SendCandidates(ref_base, kSession, kLongKey);
  const CandidatesReadout ref_baseline = ReadCandidates(ref_base);
  RequirePackedEqual(ref_baseline, baseline, "reference baseline diverged");
  CloseHandle(ref_base.h);

  // Phase A: in-flight cancellation. gen1 decodes; its connection closes 20ms
  // in, so the cancel epoch binds to gen1 (its own served request) and gen1
  // stops early. Black-box coverage of the in-flight path is Phase B (gen2
  // must survive conn1's late disconnect) plus the reconnect below.
  PipeConn conn1 = OpenPipe(primary.pipe);
  SendCandidates(conn1, kSession, kLongKey);
  std::this_thread::sleep_for(std::chrono::milliseconds(20));
  CloseHandle(conn1.h);
  std::this_thread::sleep_for(std::chrono::milliseconds(250));

  // Phase B: late disconnect. gen1b runs to completion on conn1 (its response
  // is read, so gen1b is definitely done); gen2 is then sent on conn2 and
  // starts decoding immediately (serial handler). conn1b closes ~0.5*D2 into
  // gen2's decode: the stale global epoch (old code) cancels the ACTIVE gen2
  // (mid-eval truncation -> list != baseline, RED); per-connection binding
  // (new code) targets gen1b's older epoch and gen2 survives complete.
  PipeConn conn1b = OpenPipe(primary.pipe);
  SendCandidates(conn1b, kSession, kLongKey);
  ReadCandidates(conn1b);  // gen1b done; conn1b stays open
  PipeConn conn2 = OpenPipe(primary.pipe);
  SendCandidates(conn2, kSession, kLongKey);
  // gen2 decodes immediately (serial handler, gen1b done). Close conn1b
  // ~0.5*D2 into gen2's decode: the stale global epoch (old code) then
  // cancels the ACTIVE gen2 (mid-eval truncation -> list != baseline, RED);
  // per-connection binding (new code) targets gen1b's older epoch.
  const int close_after_ms =
      static_cast<int>(warm_ms > 1.0 ? warm_ms * 0.5 : 150.0);
  std::this_thread::sleep_for(std::chrono::milliseconds(close_after_ms));
  CloseHandle(conn1b.h);  // late disconnect: gen1b done, gen2 in flight
  const CandidatesReadout gen2 = ReadCandidates(conn2);
  CloseHandle(conn2.h);
  RequirePackedEqual(gen2, baseline,
                     "stale-disconnect: gen2 candidate list diverged (late disconnect "
                     "cancelled the active request)");
  std::printf("cancellation: stale-disconnect gen2 count=%lld matches baseline "
              "(baseline_ms=%.1f warm_ms=%.1f close_after_ms=%d)\n",
              gen2.count, baseline_ms, warm_ms, close_after_ms);

  // Reconnect: a fresh connection serves cleanly.
  PipeConn conn3 = OpenPipe(primary.pipe);
  SendCandidates(conn3, kSession, kLongKey);
  const CandidatesReadout gen3 = ReadCandidates(conn3);
  CloseHandle(conn3.h);
  RequirePackedEqual(gen3, baseline, "reconnect: gen3 candidate list diverged");

  // Reference runs the same dispatch sequence (no disconnects) to stay aligned.
  for (int round = 0; round < 4; ++round) {
    PipeConn conn = OpenPipe(reference.pipe);
    SendCandidates(conn, kSession, kLongKey);
    ReadCandidates(conn);
    CloseHandle(conn.h);
  }
}

// ---------------------------------------------------------------------------
// HTTP parallel immunity
// ---------------------------------------------------------------------------

void TestHttpParallel(BackendProc& primary, BackendProc& reference) {
  // Pipe candidates in flight on primary; its connection closes (cancel
  // raised); the HTTP candidates request must be unaffected.
  PipeConn conn = OpenPipe(primary.pipe);
  SendCandidates(conn, kSession, kLongKey);
  std::this_thread::sleep_for(std::chrono::milliseconds(20));
  CloseHandle(conn.h);
  // Long key: the HTTP candidates path must run complete_sentence (model
  // decode), so a leaked cancel epoch would truncate the candidate list.
  const std::string body =
      std::string("{\"sessionId\":\"") + kSession + "\",\"keys\":\"" + kLongKey + "\"}";
  const std::string primary_http = HttpPostJson(primary.port, "/api/ime/candidates", body);

  PipeConn ref_conn = OpenPipe(reference.pipe);
  SendCandidates(ref_conn, kSession, kLongKey);
  ReadCandidates(ref_conn);
  CloseHandle(ref_conn.h);
  const std::string ref_http = HttpPostJson(reference.port, "/api/ime/candidates", body);

  Require(primary_http == ref_http,
          "HTTP candidates during pipe cancel window diverged from reference");
  std::printf("cancellation: HTTP parallel immune (%zu bytes equal)\n",
              primary_http.size());
}

// ---------------------------------------------------------------------------
// commit/trim/session consistency
// ---------------------------------------------------------------------------

void TestCommitTrimSession(BackendProc& primary, BackendProc& reference) {
  // Commit with learn=true while its connection closes mid-commit; ctx 512
  // makes trim_context_if_needed reachable inside handle_commit.
  // Close immediately after sending: the cancel epoch must already be set
  // when the commit's batch eval_next enters (a single entry check), so the
  // old code cancels the commit itself (KV/last_result divergence vs the
  // reference); a 50ms-delayed close lands mid-eval and changes nothing.
  PipeConn conn = OpenPipe(primary.pipe);
  SendCommit(conn, kSession, g_big_text);
  CloseHandle(conn.h);
  std::this_thread::sleep_for(std::chrono::milliseconds(300));

  PipeConn conn2 = OpenPipe(primary.pipe);
  SendCandidates(conn2, kSession, kLongKey);
  const CandidatesReadout after = ReadCandidates(conn2);
  CloseHandle(conn2.h);
  {
    // Probe: context right after commit+trim (before the session round trip).
    const std::string probe = HttpGetRaw(primary.port, "/api/status");
    const std::size_t at = probe.find("\"contextTokenCount\":");
    std::printf("cancellation: ctx_after_commit=%s\n",
                at != std::string::npos ? probe.c_str() + at + 21 : "missing");
  }

  PipeConn ref_conn = OpenPipe(reference.pipe);
  SendCommit(ref_conn, kSession, g_big_text);
  const MsgValue ref_commit = RequireFrameOk(ref_conn, "reference commit failed");
  CloseHandle(ref_conn.h);
  const MsgValue* committed = ref_commit.Find("committedText");
  Require(committed != nullptr && committed->type == MsgValue::Type::String &&
              committed->text == g_big_text,
          "reference commit did not carry committedText");
  PipeConn ref_conn2 = OpenPipe(reference.pipe);
  SendCandidates(ref_conn2, kSession, kLongKey);
  const CandidatesReadout ref_after = ReadCandidates(ref_conn2);
  CloseHandle(ref_conn2.h);
  RequirePackedEqual(after, ref_after,
                     "commit/trim with mid-commit disconnect diverged from reference");

  // Session save/load round trip over HTTP: activate s2, back to the main
  // session (KV snapshot load), then candidates must match the reference.
  const std::string body_s2 = "{\"sessionId\":\"m21-s2\"}";
  const std::string body_back = "{\"sessionId\":\"" + std::string(kSession) + "\"}";
  const std::string body_cand =
      "{\"sessionId\":\"" + std::string(kSession) + "\",\"keys\":\"nihao\"}";
  HttpPostJson(primary.port, "/api/ime/session", body_s2);
  HttpPostJson(primary.port, "/api/ime/session", body_back);
  const std::string primary_session =
      HttpPostJson(primary.port, "/api/ime/candidates", body_cand);
  HttpPostJson(reference.port, "/api/ime/session", body_s2);
  HttpPostJson(reference.port, "/api/ime/session", body_back);
  const std::string ref_session = HttpPostJson(reference.port, "/api/ime/candidates", body_cand);
  Require(primary_session == ref_session,
          "session save/load round trip diverged after disconnected commit");

  // Trim must actually have fired on the primary (coverage guard). The
  // backend's "context trimmed" printf carries no fflush (buffered stdout),
  // so judge by state instead: after trim the context is prompt+tail (~448
  // tokens at ctx 512), untrimmed it is ~563.
  const std::string status = HttpGetRaw(primary.port, "/api/status");
  const std::string marker = "\"contextTokenCount\":";
  const std::size_t at = status.find(marker);
  Require(at != std::string::npos, "status lacks contextTokenCount");
  const long long ctx_tokens = std::atoll(status.c_str() + at + marker.size());
  const std::string ref_status = HttpGetRaw(reference.port, "/api/status");
  const std::size_t ref_at = ref_status.find(marker);
  const long long ref_ctx =
      ref_at != std::string::npos ? std::atoll(ref_status.c_str() + ref_at + marker.size()) : -1;
  // Trim fired <=> post-trim context = prompt + retained tail (~628 at
  // ctx 1024); untrimmed it is ~1140. (Session replay rebuilds prompt +
  // committed tail, so this read is post-round-trip on both sides.)
  Require(ctx_tokens >= 600 && ctx_tokens <= 660 && ref_ctx == ctx_tokens,
          ("trim did not fire at ctx 1024 (commit text too short?): primary ctx=" +
           std::to_string(ctx_tokens) + " reference ctx=" + std::to_string(ref_ctx))
              .c_str());
  std::printf("cancellation: commit/trim/session consistent (trim fired, ctx=%lld)\n",
              ctx_tokens);
}

// ---------------------------------------------------------------------------
// R2 P1: session-replay fallback vs immediate disconnect. A candidates
// dispatch on a session without a KV snapshot runs replay_session (prompt +
// committed tail eval_next) BEFORE complete_sentence; with the cancel gate
// armed over the whole dispatch (R1) those replay evals return empty and
// context_tokens_/commit_offset_/session metadata diverge from the Engine's
// n_past_. New-session case + snapshot-eviction case; both compare the
// post-disconnect candidates against the reference backend.
// ---------------------------------------------------------------------------
void TestReplayDisconnect(BackendProc& primary, BackendProc& reference) {
  // New session: first candidates dispatch runs replay fallback; close right
  // after send (cancel hits the replay evals in R1).
  const std::string new_session = "m21-r2-new";
  {
    PipeConn conn = OpenPipe(primary.pipe);
    SendCandidates(conn, new_session, kLongKey);
    CloseHandle(conn.h);
  }
  std::this_thread::sleep_for(std::chrono::milliseconds(300));
  PipeConn ref_conn = OpenPipe(reference.pipe);
  SendCandidates(ref_conn, new_session, kLongKey);
  ReadCandidates(ref_conn);
  CloseHandle(ref_conn.h);
  // Post-disconnect candidates on the new session must match the reference.
  CandidatesReadout primary_after{};
  CandidatesReadout ref_after{};
  {
    PipeConn conn = OpenPipe(primary.pipe);
    SendCandidates(conn, new_session, kLongKey);
    primary_after = ReadCandidates(conn);
    CloseHandle(conn.h);
  }
  {
    PipeConn conn = OpenPipe(reference.pipe);
    SendCandidates(conn, new_session, kLongKey);
    ref_after = ReadCandidates(conn);
    CloseHandle(conn.h);
  }
  RequirePackedEqual(primary_after, ref_after,
                     "replay fallback: new-session candidates diverged after "
                     "immediate disconnect");
  std::printf("cancellation: replay new-session consistent\n");

  // Snapshot eviction: commit text on the new session, switch away across 5
  // sessions (kMaxSnapshots=4 evicts it), then replay-fallback candidates
  // with an immediate disconnect; compare again.
  {
    PipeConn conn = OpenPipe(primary.pipe);
    SendCommit(conn, new_session, "M21-R2-EVICT-TEXT-今天天气很好。");
    RequireFrameOk(conn, "evict commit failed");
    CloseHandle(conn.h);
    PipeConn ref_commit = OpenPipe(reference.pipe);
    SendCommit(ref_commit, new_session, "M21-R2-EVICT-TEXT-今天天气很好。");
    RequireFrameOk(ref_commit, "evict commit failed");
    CloseHandle(ref_commit.h);
  }
  const std::string body_s = "{\"sessionId\":\"%s\"}";
  for (const char* s : {"m21-r2-e0", "m21-r2-e1", "m21-r2-e2", "m21-r2-e3",
                        "m21-r2-e4"}) {
    char buf[128];
    std::snprintf(buf, sizeof(buf), body_s.c_str(), s);
    HttpPostJson(primary.port, "/api/ime/session", buf);
    HttpPostJson(reference.port, "/api/ime/session", buf);
  }
  {
    PipeConn conn = OpenPipe(primary.pipe);
    SendCandidates(conn, new_session, kLongKey);
    CloseHandle(conn.h);
  }
  std::this_thread::sleep_for(std::chrono::milliseconds(300));
  CandidatesReadout primary_evict{};
  CandidatesReadout ref_evict{};
  {
    PipeConn conn = OpenPipe(primary.pipe);
    SendCandidates(conn, new_session, kLongKey);
    primary_evict = ReadCandidates(conn);
    CloseHandle(conn.h);
  }
  {
    PipeConn conn = OpenPipe(reference.pipe);
    SendCandidates(conn, new_session, kLongKey);
    ref_evict = ReadCandidates(conn);
    CloseHandle(conn.h);
  }
  RequirePackedEqual(primary_evict, ref_evict,
                     "replay fallback: evicted-session candidates diverged after "
                     "immediate disconnect");
  std::printf("cancellation: replay evicted-session consistent\n");
}

// ---------------------------------------------------------------------------
// R2 P2: epoch race, black-box. X (old connection) in flight; N (current
// connection) queued behind it; the current connection closes first (cancel =
// N), the old connection 5ms later (served epoch X < N; monotonic max keeps
// N). N's response went to its closed connection, but note_candidates records
// the served list in backend state: /api/inputlog's lastCandidates on the
// primary must differ from the reference backend's uncancelled N. RED: a
// plain store lets the old epoch overwrite N -> N completes -> lists equal.
// ---------------------------------------------------------------------------
void TestEpochRace(BackendProc& primary, BackendProc& reference) {
  const std::string race_session = "m21-race";
  PipeConn conn_old = OpenPipe(primary.pipe);
  SendCandidates(conn_old, race_session, kLongKey);
  PipeConn conn_keep = OpenPipe(primary.pipe);
  SendCandidates(conn_keep, race_session, kLongKey);
  // Reading X's response back proves X's handler ended (serial handler: N's
  // dispatch then starts decoding). The 15ms pause lets N's handler stamp
  // its served epoch and enter the decode loop before the disconnect.
  const CandidatesReadout x = ReadCandidates(conn_old);
  Require(x.count > 0, "epoch race: X candidates empty");
  CloseHandle(conn_keep.h);  // current disconnects first: cancel = N
  std::this_thread::sleep_for(std::chrono::milliseconds(5));
  CloseHandle(conn_old.h);  // old disconnects after: epoch X < N, max keeps N
  std::this_thread::sleep_for(std::chrono::milliseconds(500));

  // Reference runs the same lineage without disconnects (N completes).
  PipeConn ref_old = OpenPipe(reference.pipe);
  SendCandidates(ref_old, race_session, kLongKey);
  ReadCandidates(ref_old);
  CloseHandle(ref_old.h);
  PipeConn ref_keep = OpenPipe(reference.pipe);
  SendCandidates(ref_keep, race_session, kLongKey);
  ReadCandidates(ref_keep);
  CloseHandle(ref_keep.h);

  const std::vector<std::string> primary_last =
      LastCandidatesWords(HttpGetRaw(primary.port, "/api/inputlog"));
  const std::vector<std::string> ref_last =
      LastCandidatesWords(HttpGetRaw(reference.port, "/api/inputlog"));
  Require(!primary_last.empty() && !ref_last.empty(),
          "epoch race: /api/inputlog lastCandidates empty");
  Require(primary_last != ref_last,
          ("epoch race: old-connection overwrite lost the cancel (N never "
           "truncated: inputlog lastCandidates equal, n=" +
           std::to_string(primary_last.size()) + ")")
              .c_str());
  std::printf("cancellation: epoch race OK (inputlog lastCandidates primary "
              "n=%zu reference n=%zu)\n",
              primary_last.size(), ref_last.size());
}

// ---------------------------------------------------------------------------
// R3 P1: reverse interleaving. HTTP candidates start first (mu_ held ~decode
// time); a NEWER pipe request queues behind them and its connection closes
// while the HTTP decode is in flight. R2 arms the HTTP-thread inner scope at
// its own (older) epoch, so cancel(N_pipe) >= N_http truncates the HTTP
// response (5/5 review). With scope inheritance (inner arms only under a
// legitimate outer pipe candidates dispatch) the HTTP response equals the
// reference; the pipe request itself is still cancelled (trace hits >= 1).
// ---------------------------------------------------------------------------
void TestHttpOrderTruncate(BackendProc& primary, BackendProc& reference) {
  const std::string body =
      std::string("{\"sessionId\":\"") + kSession + "\",\"keys\":\"" + kLongKey + "\"}";
  std::string primary_http;
  std::thread http_thread([&]() {
    primary_http = HttpPostJson(primary.port, "/api/ime/candidates", body);
  });
  std::this_thread::sleep_for(std::chrono::milliseconds(10));  // HTTP decoding
  PipeConn conn = OpenPipe(primary.pipe);
  SendCandidates(conn, kSession, kLongKey);
  CloseHandle(conn.h);  // newer pipe queues, then disconnects
  http_thread.join();
  const std::string ref_http = HttpPostJson(reference.port, "/api/ime/candidates", body);
  Require(primary_http == ref_http,
          ("HTTP candidates truncated by newer pipe disconnect: primary=" +
           std::to_string(primary_http.size()) + " reference=" +
           std::to_string(ref_http.size()))
              .c_str());
  std::printf("cancellation: HTTP order-truncate OK (%zu bytes equal)\n",
              primary_http.size());
}

// ---------------------------------------------------------------------------

void RunRealStackTests() {
  const std::string model = TestModelPath();
  if (model.empty()) {
    std::printf("cancellation: backend-tail tests skipped (LLM_IME_TEST_MODEL unset)\n");
    return;
  }
  if (!std::ifstream(TestBackendExe()).good()) {
    std::printf("cancellation: backend-tail tests skipped (backend exe missing: %s)\n",
                TestBackendExe().c_str());
    return;
  }
  // Fixed CJK text sized to trigger trim at ctx 512 (~330 chars).
  g_big_text.assign(
      "\xe4\xbb\x8a\xe5\xa4\xa9\xe5\xa4\xa9\xe6\xb0\x94\xe5\xbe\x88\xe5\xa5\xbd"
      "\xe6\x88\x91\xe4\xbb\xac\xe5\x8e\xbb\xe5\x8c\x97\xe4\xba\xac\xe6\x97\x85"
      "\xe6\xb8\xb8\xe7\x9c\x8b\xe7\x9c\x8b\xe5\x9b\xbd\xe5\xae\x9d\xe5\x8d\x9a"
      "\xe7\x89\xa9\xe9\xa6\x86\xe5\x92\x8c\xe9\x95\xbf\xe5\x9f\x8e\xe8\xbf\x98"
      "\xe6\x9c\x89\xe5\x90\x83\xe7\x82\xb8\xe9\x85\xb1\xe5\x90\x83\xe7\x83\xa4"
      "\xe4\xb8\xb2\xe5\x86\x8d\xe5\x8e\xbb\xe5\x90\x8e\xe6\xb5\xb7\xe5\x90\x83"
      "\xe6\xb5\xb7\xe9\xb2\x9c\xe8\xbf\x98\xe6\x9c\x89\xe5\x87\xba\xe7\xa7\x9f"
      "\xe8\xbd\xa6\xe5\x92\x8c\xe9\xab\x98\xe9\x93\x81\xe7\xa5\xa8\xe9\x83\xbd"
      "\xe8\xa6\x81\xe6\x8f\x90\xe5\x89\x8d\xe4\xb9\xb0\xe5\xa5\xbd\xe9\x85\x92"
      "\xe5\xba\x97\xe4\xb9\x9f\xe8\xa6\x81\xe6\x8f\x90\xe5\x89\x8d\xe9\xa2\x84"
      "\xe5\xae\x9a\xe5\x87\xba\xe8\xa1\x8c\xe5\x89\x8d\xe6\x9f\xa5\xe5\xa4\xa9"
      "\xe6\xb0\x94\xe9\xa2\x84\xe6\x8a\xa5\xe5\xb8\xa6\xe9\x9b\xa8\xe8\xa1\xa3"
      "\xe9\x98\xb2\xe6\x99\x92\xe9\x9c\x9c\xe5\xb8\x98\xe5\x92\x8c\xe9\x98\xb2"
      "\xe6\x99\x92\xe8\xa1\xa3\xe9\x83\xbd\xe8\xa6\x81\xe5\xb8\xa6\xe4\xb8\x8a"
      "\xe7\xbb\x99\xe5\xad\xa9\xe5\xad\x90\xe5\xb8\xa6\xe6\xb0\xb4\xe5\xb8\xa6"
      "\xe9\x9b\xb6\xe5\x92\x8c\xe9\x9b\xb6\xe5\xb7\xbe\xe8\xae\xb0\xe5\xbe\x97"
      "\xe5\xb8\xa6\xe4\xb8\x8a\xe8\xba\xab\xe4\xbb\xbd\xe8\xaf\x81\xe5\x92\x8c"
      "\xe5\x85\x85\xe5\x80\xbc\xe5\x8d\xa1\xe6\x89\x8b\xe6\x9c\xba\xe5\x85\x85"
      "\xe7\x94\xb5\xe5\x99\xa8\xe7\xa7\xbb\xe5\x8a\xa8\xe7\x94\xb5\xe8\xaf\x9d"
      "\xe5\x85\x85\xe7\x94\xb5\xe5\xae\x9d\xe7\x85\xa7\xe7\x89\x87\xe7\xa7\xbb"
      "\xe5\x8a\xa8\xe7\xa1\xac\xe7\x9b\x98\xe7\xa7\xbb\xe5\x8a\xa8\xe7\xa1\xac"
      "\xe7\x9b\x98\xe5\x8a\x9e\xe5\x85\xac\xe5\x8c\x85\xe7\xac\x94\xe8\xae\xb0"
      "\xe6\x9c\xac\xe6\xb0\xb4\xe6\x9d\xaf\xe6\x8b\xbf\xe5\x8c\x85\xe9\x9b\xa8"
      "\xe4\xbc\x9e\xe9\x9b\xa8\xe9\x9e\xb4\xe5\xa4\x87\xe7\x94\xa8\xe9\x9b\xa8"
      "\xe8\xa1\xa3\xe5\x92\x8c\xe9\x9b\xa8\xe9\x9e\xb4\xe5\xa4\x87\xe7\x94\xa8"
      "\xe9\x9e\xb3\xe8\x86\x8f\xe9\x98\xb2\xe6\x99\x92\xe9\x9c\x9c\xe6\x9b\x9d"
      "\xe5\x92\x8c\xe9\x98\xb2\xe6\x99\x92\xe6\x9c\x8d\xe9\x83\xbd\xe8\xa6\x81"
      "\xe5\xb8\xa6\xe4\xb8\x8a\xe8\xbf\x99\xe4\xba\x9b\xe4\xb8\x9c\xe8\xa5\xbf"
      "\xe5\x90\xa6\xe5\x88\x99\xe5\xbe\x88\xe9\xba\xbb\xe7\x83\x82");
  // ~16x the base block (~600 tokens): the commit must push context past the
  // ctx-512 trim trigger (0.9*(512-64)=403) so trim_context_if_needed runs
  // (post-trim context = prompt + retained tail ~448).
  // settings clamps context_size to [1024,8192]: LLM_IME_CTX=512 -> 1024,
  // trim trigger = 0.9*(1024-64) = 864. 32x (~1024 commit tokens -> context
  // ~1140) exceeds it; post-trim context = prompt + retained tail ~628.
  for (int rep = 0; rep < 5; ++rep) g_big_text += g_big_text;  // 32x ~10.6KB
  BackendProc primary = SpawnBackend("primary", 41711, "512");
  BackendProc reference = SpawnBackend("reference", 41712, "512");
  WaitBackendReady(primary);
  WaitBackendReady(reference);
  const auto step = [&](const char* name, auto&& body) {
    try {
      std::printf("cancellation: %s begin\n", name);
      body();
      std::printf("cancellation %s: PASS\n", name);
    } catch (const std::exception& error) {
      std::printf("cancellation %s: FAIL: %s\n", name, error.what());
      ++g_failures;
    }
  };
  const auto step_if = [&](const char* name, auto&& body) {
    if (!StepSelected(name)) return;
    ++g_matched_steps;
    step(name, body);
  };
  // Shared-state ordering: disconnect binding -> HTTP window -> commit/trim
  // -> HTTP reverse order -> replay -> epoch race.
  step_if("stale-disconnect", [&]() { TestStaleDisconnect(primary, reference); });
  step_if("http-parallel", [&]() { TestHttpParallel(primary, reference); });
  step_if("commit-trim-session",
          [&]() { TestCommitTrimSession(primary, reference); });
  step_if("http-order-truncate",
          [&]() { TestHttpOrderTruncate(primary, reference); });
  step_if("replay-disconnect", [&]() { TestReplayDisconnect(primary, reference); });
  step_if("epoch-race", [&]() { TestEpochRace(primary, reference); });
  StopBackend(primary);
  StopBackend(reference);
}

}  // namespace

#include <dbghelp.h>
#include <psapi.h>

namespace {
// Crash backtrace (no cdb on this machine): print the faulting thread's stack
// with resolved module+offset pairs.
LONG WINAPI CrashBacktrace(EXCEPTION_POINTERS* ep) {
  void* stack[48];
  const USHORT frames = RtlCaptureStackBackTrace(0, 48, stack, nullptr);
  std::printf("crash exception=0x%08lX frames=%u\n",
              static_cast<unsigned long>(ep->ExceptionRecord->ExceptionCode),
              static_cast<unsigned>(frames));
  for (USHORT i = 0; i < frames; ++i) {
    DWORD64 addr = reinterpret_cast<DWORD64>(stack[i]);
    DWORD64 mod_base = 0;
    HMODULE mod = nullptr;
    GetModuleHandleExA(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS |
                           GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                       reinterpret_cast<LPCSTR>(stack[i]), &mod);
    if (mod != nullptr) {
      MODULEINFO mi{};
      if (GetModuleInformation(GetCurrentProcess(), mod, &mi, sizeof(mi))) {
        mod_base = reinterpret_cast<DWORD64>(mi.lpBaseOfDll);
      }
    }
    char mod_name[MAX_PATH] = {};
    if (mod != nullptr) GetModuleFileNameA(mod, mod_name, MAX_PATH);
    std::printf("  [%u] %s+0x%llX (addr=0x%llX)\n", static_cast<unsigned>(i),
                mod_name, static_cast<unsigned long long>(addr - mod_base),
                static_cast<unsigned long long>(addr));
  }
  return EXCEPTION_CONTINUE_SEARCH;
}
}  // namespace

int main() {
  std::setvbuf(stdout, nullptr, _IONBF, 0);
  SetUnhandledExceptionFilter(CrashBacktrace);
  WSADATA wsa{};
  WSAStartup(MAKEWORD(2, 2), &wsa);
  std::printf("cancellation: main enter\n");
  int failures = 0;
  const char* only = std::getenv("LLM_IME_CANCEL_ONLY");
  if (only != nullptr) g_only = only;
  if (StepSelected("post-io-tail-bound")) {
    ++g_matched_steps;
    try {
      std::printf("cancellation: post-io-tail-bound begin\n");
      TestPostIoTailBound();
      std::printf("cancellation post-io-tail-bound: PASS\n");
    } catch (const std::exception& error) {
      std::printf("cancellation post-io-tail-bound: FAIL: %s\n", error.what());
      ++failures;
    }
  }
  try {
    RunRealStackTests();
    failures += g_failures;
  } catch (const std::exception& error) {
    std::printf("cancellation real-stack: FAIL: %s\n", error.what());
    ++failures;
  }
  // R3 P2: an unknown selector must not vacuously pass.
  if (g_matched_steps == 0) {
    std::printf("cancellation: no step matched selector '%s'\n",
                g_only.c_str());
    ++failures;
  }
  std::printf("llm_ime_cancellation_tests: %s (%d failures)\n",
              failures == 0 ? "PASS" : "FAIL", failures);
  std::printf("cancellation: pre-exit\n");
  std::fflush(stdout);
  return failures == 0 ? 0 : 1;
}