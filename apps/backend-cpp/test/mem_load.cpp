// Repeatable memory/latency load for the dependency-upgrade A/B comparison.
//
//   mem_load pipe <pipe-path> <data-dir> <out.csv>
//   mem_load engine <model.gguf> [cpu|igpu|npu|dgpu] [ctx] <out.csv>
//
// pipe mode drives an isolated backend instance over the named pipe (the live
// pipe is never touched) and records per-request latency, top candidate and
// the backend's context token count (HTTP /api/status). Phases:
//   A  fixed short candidate requests (memory should plateau; no commits)
//   B  growing sessions: rotating session ids exercise KV snapshot save/load,
//      the 4-snapshot cap and replay fallback; every round commits text
//   C  trim: one session commits past the 90%-of-context trigger
//   D  idle (30 s, the sampler keeps recording)
//   E  reset + fixed requests again (post-idle check)
// engine mode runs the llama.cpp engine in-process (no pipe) with periodic
// save/load of the sequence KV state, sampling its own private bytes.
//
// ASCII only: Windows PowerShell reads non-BOM UTF-8 as GBK; the CSV stays
// ASCII except for candidate words (UTF-8 bytes passed through as-is).
// httplib.h pulls in winsock2.h; include it before windows.h (WIN32_LEAN_AND_MEAN)
// exactly like src/http_api.cpp, otherwise winsock.h redefines sockaddr/fd_set.
#include "httplib.h"

#define WIN32_LEAN_AND_MEAN
#include <windows.h>

#include <psapi.h>

#include <algorithm>
#include <chrono>
#include <cmath>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <ctime>
#include <filesystem>
#include <fstream>
#include <sstream>
#include <string>
#include <vector>

#include "device.h"
#include "engine.h"
#include "json.h"
#include "llm_ime/msgpack.h"

using namespace llm_ime;

namespace {

long long EpochMs() {
  return std::chrono::duration_cast<std::chrono::milliseconds>(
             std::chrono::system_clock::now().time_since_epoch())
      .count();
}

double SteadyMs() {
  return std::chrono::duration<double, std::milli>(
             std::chrono::steady_clock::now().time_since_epoch())
      .count();
}

// Beijing (UTC+8) wall clock from epoch milliseconds.
std::string BeijingStamp(long long epoch_ms) {
  std::time_t t = static_cast<std::time_t>(epoch_ms / 1000) + 8 * 3600;
  std::tm tm;
  gmtime_s(&tm, &t);
  char buf[40];
  std::snprintf(buf, sizeof(buf), "%04d-%02d-%02d %02d:%02d:%02d.%03d",
                tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday, tm.tm_hour,
                tm.tm_min, tm.tm_sec, static_cast<int>(epoch_ms % 1000));
  return buf;
}

bool ReadExact(HANDLE h, void* buf, std::size_t n) {
  auto* p = static_cast<std::uint8_t*>(buf);
  std::size_t done = 0;
  while (done < n) {
    DWORD got = 0;
    if (!ReadFile(h, p + done, static_cast<DWORD>(n - done), &got, nullptr) ||
        got == 0) {
      return false;
    }
    done += got;
  }
  return true;
}

MsgValue CandidatesReq(const std::string& session, const std::string& keys) {
  MsgValue req = MsgValue::Map();
  req.members.emplace_back("type", MsgValue::String("candidates"));
  req.members.emplace_back("sessionId", MsgValue::String(session));
  req.members.emplace_back("keys", MsgValue::String(keys));
  req.members.emplace_back("new", MsgValue::Bool(true));
  req.members.emplace_back("page", MsgValue::UInt(1));
  req.members.emplace_back("pageSize", MsgValue::UInt(9));
  return req;
}

MsgValue CommitReq(const std::string& session, const std::string& text) {
  MsgValue req = MsgValue::Map();
  req.members.emplace_back("type", MsgValue::String("commit"));
  req.members.emplace_back("sessionId", MsgValue::String(session));
  req.members.emplace_back("text", MsgValue::String(text));
  req.members.emplace_back("new", MsgValue::Bool(true));
  req.members.emplace_back("learn", MsgValue::Bool(false));
  return req;
}

MsgValue SimpleReq(const char* type, const std::string& session) {
  MsgValue req = MsgValue::Map();
  req.members.emplace_back("type", MsgValue::String(type));
  req.members.emplace_back("sessionId", MsgValue::String(session));
  return req;
}

// First candidate word of a response, or empty.
std::string TopCandidate(const MsgValue& resp) {
  const MsgValue* cand = resp.Find("cand");
  if (cand && cand->type == MsgValue::Type::String) {
    const std::string& s = cand->text;
    std::size_t sep = s.find('\x1f');
    if (sep != std::string::npos) return s.substr(0, sep);
    if (!s.empty()) return s.substr(0, s.find('\x1e'));
    return {};
  }
  const MsgValue* arr = resp.Find("candidates");
  if (arr && arr->type == MsgValue::Type::Array && !arr->items.empty()) {
    const MsgValue& first = arr->items.front();
    if (first.type == MsgValue::Type::Map) {
      const MsgValue* word = first.Find("word");
      if (word) return MsgString(word, "word");
    }
    if (first.type == MsgValue::Type::Array && first.items.size() >= 2) {
      return first.items[0].text;
    }
  }
  return {};
}

struct CsvLine {
  std::string epoch, beijing, phase;
  int seq = 0;
  std::string req_type, session;
  int keys_len = 0, text_len = 0;
  double latency_ms = -1;
  long long count = -1;
  std::string top1;
  int err = 0;
  long long ctx_tokens = -1;
};

void WriteCsvRow(std::ostream& out, const CsvLine& l) {
  out << l.epoch << ',' << l.beijing << ',' << l.phase << ',' << l.seq << ','
      << l.req_type << ',' << l.session << ',' << l.keys_len << ','
      << l.text_len << ',';
  if (l.latency_ms >= 0) {
    out << static_cast<long long>(std::llround(l.latency_ms * 1000.0)) / 1000.0;
  }
  out << ',' << l.count << ',';
  // Quote the top candidate only when it contains a comma or quote.
  if (l.top1.find_first_of(",\"") != std::string::npos) {
    std::string q = "\"";
    for (char c : l.top1) {
      if (c == '"') q += '"';
      q += c;
    }
    out << q;
  } else {
    out << l.top1;
  }
  out << ',' << l.err << ',' << l.ctx_tokens << '\n';
  out.flush();
}

struct PhaseStats {
  int n = 0, errs = 0;
  std::vector<double> latencies;
};

void Percentiles(const PhaseStats& s, double& p50, double& p95, double& max) {
  if (s.latencies.empty()) {
    p50 = p95 = max = 0;
    return;
  }
  std::vector<double> v = s.latencies;
  std::sort(v.begin(), v.end());
  p50 = v[v.size() / 2];
  p95 = v[std::min(v.size() - 1, static_cast<std::size_t>(v.size() * 0.95))];
  max = v.back();
}

const std::vector<std::string>& FixedKeys() {
  static const std::vector<std::string> keys = {
      "nihao",             "shangwu",          "jintiantianqi",
      "fangan",            "women",            "bj",
      "d",                 "powershellmingling"};
  return keys;
}

const std::vector<std::string>& CommitSentences() {
  static const std::vector<std::string> sentences = {
      "今天天气很好，我们出去散步吧。",
      "这个项目需要在下周之前完成测试报告。",
      "人工智能技术正在快速发展，越来越多人开始关注它。",
      "他每天早上都去公园跑步，坚持已经很多年了。",
      "会议纪要已经发到群里，请大家及时查看并回复。",
      "这个问题困扰了我们很久，终于在今天找到了原因。",
      "希望明天的会议能够顺利进行的，不要出现技术故障。",
      "数据分析和机器学习在工业领域的应用越来越广泛。",
      "他写了一封很长很长的信，讲述自己过去一年的经历。",
      "城市的交通状况在高峰期总是让人非常烦恼不已。",
      "老师耐心地给同学们讲解了一道又一道复杂的数学题。",
      "这家餐厅的菜品味道不错，价格也比较合理实惠。",
      "编译器优化pass的顺序会显著影响最终生成代码的质量。",
      "打开配置文件修改端口号然后重新启动后端服务即可。",
      "单元测试覆盖率要达到百分之九十以上才算合格线。",
      "分布式系统的容错设计需要考虑网络分区的情况。",
      "他把整个下午都花在调试一个非常隐蔽的内存泄漏上。",
      "新版本的用户界面相比旧版有了非常明显的改进之处。",
      "数据库索引失效的原因可能是统计信息过期了所致。",
      "这段代码的时间复杂度是线性的，完全可以接受。",
      "团队决定采用增量更新的方式来避免全量同步开销。",
      "深夜的实验室里只剩下键盘敲击的声音还在继续响着。",
      "论文的第二章需要补充更多的实验对比数据来说明。",
      "系统监控显示内存使用曲线呈现持续缓慢上升的趋势。"};
  return sentences;
}

// ---------------------------------------------------------------------------
// pipe mode
// ---------------------------------------------------------------------------

struct Discovery {
  bool ok = false;
  std::string url;
  int port = 0;
  long long pid = 0;
};

Discovery ReadDiscovery(const std::string& data_dir) {
  Discovery d;
  std::ifstream in(std::filesystem::path(data_dir) / "runtime" / "server.json");
  if (!in) return d;
  std::stringstream buffer;
  buffer << in.rdbuf();
  MsgValue root = ParseJson(buffer.str());
  const MsgValue* url = root.Find("url");
  const MsgValue* port = root.Find("port");
  const MsgValue* pid = root.Find("pid");
  if (url && url->type == MsgValue::Type::String) d.url = url->text;
  // json.cpp's parser represents every JSON integer as Type::Int; accept both.
  if (port && port->type == MsgValue::Type::UInt) {
    d.port = static_cast<int>(port->unsigned_value);
  } else if (port && port->type == MsgValue::Type::Int) {
    d.port = static_cast<int>(port->signed_value);
  }
  if (pid && pid->type == MsgValue::Type::UInt) {
    d.pid = static_cast<long long>(pid->unsigned_value);
  } else if (pid && pid->type == MsgValue::Type::Int) {
    d.pid = static_cast<long long>(pid->signed_value);
  }
  d.ok = d.port > 0;
  return d;
}

long long PollContextTokens(const std::string& host, int port) {
  httplib::Client cli(host, port);
  cli.set_connection_timeout(2, 0);
  cli.set_read_timeout(2, 0);
  auto res = cli.Get("/api/status");
  if (!res || res->status != 200) return -1;
  MsgValue v = ParseJson(res->body);
  const MsgValue* c = v.Find("contextTokenCount");
  if (c && c->type == MsgValue::Type::UInt) {
    return static_cast<long long>(c->unsigned_value);
  }
  if (c && c->type == MsgValue::Type::Int) {
    return static_cast<long long>(c->signed_value);
  }
  return -1;
}

int RunPipeMode(const std::string& pipe_path_arg, const std::string& data_dir,
                const std::string& out_csv) {
  // The named-pipe path starts with "\\\\.\" which does not survive PowerShell ->
  // CreateProcess argument quoting intact; prefer the environment variable the
  // orchestrator sets (env vars bypass CRT argument parsing).
  std::string pipe_path = pipe_path_arg;
  if (const char* env = std::getenv("LLM_IME_MEMLOAD_PIPE"); env && env[0]) {
    pipe_path = env;
  }
  // Wait for the discovery file the backend publishes once the pipe listens.
  Discovery disc;
  const long long started = EpochMs();
  // Cold OpenVINO graph compilation at ctx 4096 can take several minutes on
  // first launch (empty GGML_OPENVINO cache), so allow a long wait.
  while (!disc.ok && EpochMs() - started < 900000) {
    disc = ReadDiscovery(data_dir);
    if (!disc.ok) Sleep(500);
  }
  if (!disc.ok) {
    std::fprintf(stderr, "mem_load: no discovery file under %s after 900s\n",
                 data_dir.c_str());
    return 2;
  }
  std::string host = "127.0.0.1";
  {
    std::string u = disc.url;
    const std::size_t scheme = u.find("://");
    if (scheme != std::string::npos) u = u.substr(scheme + 3);
    const std::size_t slash = u.find('/');
    if (slash != std::string::npos) u = u.substr(0, slash);
    const std::size_t colon = u.find(':');
    if (colon != std::string::npos) u = u.substr(0, colon);
    if (!u.empty()) host = u;
  }
  std::printf("mem_load: discovery %s pid=%lld ctx-poll host=%s port=%d\n",
              disc.url.c_str(), disc.pid, host.c_str(), disc.port);

  HANDLE h = INVALID_HANDLE_VALUE;
  for (int attempt = 0; attempt < 20 && h == INVALID_HANDLE_VALUE; ++attempt) {
    h = CreateFileA(pipe_path.c_str(), GENERIC_READ | GENERIC_WRITE, 0, nullptr,
                    OPEN_EXISTING, 0, nullptr);
    if (h == INVALID_HANDLE_VALUE) Sleep(500);
  }
  if (h == INVALID_HANDLE_VALUE) {
    std::fprintf(stderr, "mem_load: connect %s failed: %lu\n", pipe_path.c_str(),
                 GetLastError());
    return 2;
  }
  DWORD pipe_mode = PIPE_READMODE_BYTE;
  SetNamedPipeHandleState(h, &pipe_mode, nullptr, nullptr);

  std::ofstream out(out_csv, std::ios::binary);
  out << "epoch_ms,beijing,phase,seq,req_type,session,keys_len,text_len,"
         "latency_ms,count,top1,err,ctx_tokens\n";

  std::vector<PhaseStats> stats(5);  // A B C D E
  int seq = 0;
  int errors = 0;
  long long last_ctx = -1;
  int since_status = 0;

  auto send_recv = [&](const MsgValue& req, MsgValue& resp) -> bool {
    auto frame = EncodeLim1Frame(req);
    DWORD written = 0;
    if (!WriteFile(h, frame.data(), static_cast<DWORD>(frame.size()), &written,
                   nullptr)) {
      return false;
    }
    std::uint8_t header[8];
    if (!ReadExact(h, header, 8)) return false;
    if (header[0] != 'L' || header[1] != 'I' || header[2] != 'M' ||
        header[3] != '1') {
      return false;
    }
    std::uint32_t len = (static_cast<std::uint32_t>(header[4]) << 24) |
                        (static_cast<std::uint32_t>(header[5]) << 16) |
                        (static_cast<std::uint32_t>(header[6]) << 8) |
                        header[7];
    std::vector<std::uint8_t> payload(len + 8);
    std::memcpy(payload.data(), header, 8);
    if (!ReadExact(h, payload.data() + 8, len)) return false;
    resp = DecodeLim1Frame(payload);
    return true;
  };

  auto record = [&](const std::string& phase, const std::string& req_type,
                    const std::string& session, int keys_len, int text_len,
                    double latency_ms, const MsgValue* resp) {
    CsvLine line;
    line.epoch = std::to_string(EpochMs());
    line.beijing = BeijingStamp(std::stoll(line.epoch));
    line.phase = phase;
    line.seq = ++seq;
    line.req_type = req_type;
    line.session = session;
    line.keys_len = keys_len;
    line.text_len = text_len;
    line.latency_ms = latency_ms;
    line.ctx_tokens = last_ctx;
    int err = 0;
    if (resp) {
      const MsgValue* e = resp->Find("error");
      if (e && e->type == MsgValue::Type::String) {
        err = 1;
        std::fprintf(stderr, "mem_load: seq %d error: %s\n", line.seq,
                     e->text.c_str());
      }
      // commit/session/reset responses carry no "count"/"cand" fields; MsgUnsigned
      // and MsgString throw on a missing field, so guard every access.
      const MsgValue* count = resp->Find("count");
      if (count) {
        line.count = static_cast<long long>(MsgUnsigned(count, "count"));
      }
      line.top1 = TopCandidate(*resp);
      if (req_type == "candidates" && (count == nullptr || line.count <= 0)) err = 1;
    } else {
      err = 1;
    }
    line.err = err;
    errors += err;
    WriteCsvRow(out, line);
    const char* phase_idx = phase.c_str();
    int idx = phase_idx[0] >= 'A' && phase_idx[0] <= 'E' ? phase_idx[0] - 'A' : 1;
    stats[idx].n++;
    if (err) stats[idx].errs++;
    if (latency_ms >= 0) stats[idx].latencies.push_back(latency_ms);
  };

  auto maybe_status = [&](void) {
    if (++since_status < 10) return;
    since_status = 0;
    last_ctx = PollContextTokens(host, disc.port);
  };

  // Phase A: fixed short requests, no commits.
  const std::vector<std::string>& keys = FixedKeys();
  for (int i = 0; i < 240; ++i) {
    const std::string& k = keys[i % keys.size()];
    MsgValue resp;
    double t0 = SteadyMs();
    bool ok = send_recv(CandidatesReq("memload-a", k), resp);
    double lat = SteadyMs() - t0;
    if (!ok) {
      CsvLine line;
      line.epoch = std::to_string(EpochMs());
      line.beijing = BeijingStamp(std::stoll(line.epoch));
      line.phase = "A";
      line.seq = ++seq;
      line.req_type = "candidates";
      line.session = "memload-a";
      line.keys_len = static_cast<int>(k.size());
      line.err = 1;
      WriteCsvRow(out, line);
      errors++;
      stats[0].n++;
      stats[0].errs++;
      continue;
    }
    record("A", "candidates", "memload-a", static_cast<int>(k.size()), 0, lat,
           &resp);
    maybe_status();
  }

  // Phase B: growing sessions with rotating session ids and commits.
  const std::vector<std::string>& sentences = CommitSentences();
  std::string session = "memload-b1";
  for (int round = 0; round < 48; ++round) {
    if (round > 0 && round % 4 == 0) {
      int n = (round / 4) % 6 + 1;
      session = "memload-b" + std::to_string(n);
      MsgValue resp;
      double t0 = SteadyMs();
      if (send_recv(SimpleReq("session", session), resp)) {
        record("B", "session", session, 0, 0, SteadyMs() - t0, &resp);
      }
    }
    for (int j = 0; j < 3; ++j) {
      const std::string& k = keys[(round * 3 + j) % keys.size()];
      MsgValue resp;
      double t0 = SteadyMs();
      bool ok = send_recv(CandidatesReq(session, k), resp);
      double lat = SteadyMs() - t0;
      if (ok) record("B", "candidates", session, static_cast<int>(k.size()), 0,
                     lat, &resp);
      maybe_status();
    }
    const std::string& text = sentences[round % sentences.size()];
    MsgValue resp;
    double t0 = SteadyMs();
    bool ok = send_recv(CommitReq(session, text), resp);
    double lat = SteadyMs() - t0;
    if (ok) record("B", "commit", session, 0, static_cast<int>(text.size()),
                   lat, &resp);
    maybe_status();
    if (round == 24) {
      MsgValue rresp;
      double t0 = SteadyMs();
      if (send_recv(SimpleReq("reset", session), rresp)) {
        record("B", "reset", session, 0, 0, SteadyMs() - t0, &rresp);
      }
    }
  }

  // Phase C: one session commits past the 90% trim trigger.
  session = "memload-trim";
  {
    MsgValue resp;
    double t0 = SteadyMs();
    if (send_recv(SimpleReq("session", session), resp)) {
      record("C", "session", session, 0, 0, SteadyMs() - t0, &resp);
    }
  }
  for (int chunk = 0; chunk < 120; ++chunk) {
    std::string text;
    for (int rep = 0; rep < 4; ++rep) {
      text += sentences[(chunk * 4 + rep) % sentences.size()];
    }
    MsgValue resp;
    double t0 = SteadyMs();
    bool ok = send_recv(CommitReq(session, text), resp);
    double lat = SteadyMs() - t0;
    if (ok) record("C", "commit", session, 0, static_cast<int>(text.size()),
                   lat, &resp);
    maybe_status();
    if (chunk % 10 == 9) {
      const std::string& k = keys[chunk % keys.size()];
      MsgValue cresp;
      double c0 = SteadyMs();
      bool cok = send_recv(CandidatesReq(session, k), cresp);
      if (cok) {
        record("C", "candidates", session, static_cast<int>(k.size()), 0,
               SteadyMs() - c0, &cresp);
      }
    }
  }

  // Phase D: idle.
  std::printf("mem_load: phase D idle 30s (seq %d)\n", seq);
  Sleep(30000);
  {
    CsvLine line;
    line.epoch = std::to_string(EpochMs());
    line.beijing = BeijingStamp(std::stoll(line.epoch));
    line.phase = "D";
    line.seq = ++seq;
    line.req_type = "idle-end";
    line.session = session;
    line.ctx_tokens = PollContextTokens(host, disc.port);
    last_ctx = line.ctx_tokens;
    WriteCsvRow(out, line);
    stats[3].n++;
  }

  // Phase E: reset + fixed requests.
  {
    MsgValue resp;
    double t0 = SteadyMs();
    if (send_recv(SimpleReq("reset", session), resp)) {
      record("E", "reset", session, 0, 0, SteadyMs() - t0, &resp);
    }
  }
  for (int i = 0; i < 20; ++i) {
    const std::string& k = keys[i % keys.size()];
    MsgValue resp;
    double t0 = SteadyMs();
    bool ok = send_recv(CandidatesReq(session, k), resp);
    double lat = SteadyMs() - t0;
    if (ok) record("E", "candidates", session, static_cast<int>(k.size()), 0,
                   lat, &resp);
    maybe_status();
  }

  CloseHandle(h);
  for (int i = 0; i < 5; ++i) {
    char name = static_cast<char>('A' + i);
    double p50, p95, max;
    Percentiles(stats[i], p50, p95, max);
    std::printf(
        "phase %c: n=%d errs=%d latency p50=%.1f p95=%.1f max=%.1f ms\n", name,
        stats[i].n, stats[i].errs, p50, p95, max);
  }
  std::printf("mem_load: total seq=%d errors=%d csv=%s\n", seq, errors,
              out_csv.c_str());
  return errors > 0 ? 1 : 0;
}

// ---------------------------------------------------------------------------
// engine mode
// ---------------------------------------------------------------------------

int RunEngineMode(const std::string& model, const std::string& device_arg,
                  int ctx, const std::string& out_csv) {
  DeviceKind kind = DeviceKind::IGpu;
  if (device_arg == "cpu") kind = DeviceKind::Cpu;
  else if (device_arg == "npu") kind = DeviceKind::Npu;
  else if (device_arg == "dgpu") kind = DeviceKind::DGpu;
  DeviceInfo device = SelectDevice(kind);
  llama_backend_init();
  std::printf("mem_load engine: device=%s model=%s ctx=%d\n",
              DeviceKindName(device.kind), model.c_str(), ctx);

  Engine engine;
  EngineOptions opt;
  opt.model_path = model;
  opt.device = device;
  opt.context_size = static_cast<std::uint32_t>(ctx);
  if (!engine.load(opt)) {
    std::fprintf(stderr, "mem_load: engine load failed\n");
    llama_backend_free();
    return 2;
  }

  std::ofstream out(out_csv, std::ios::binary);
  out << "epoch_ms,beijing,iter,op,private_bytes,working_set_bytes,n_past,"
         "latency_ms\n";

  // PROCESS_MEMORY_COUNTERS_EX adds PrivateUsage (the base struct has no
  // private-bytes member); WorkingSetSize comes from the base part.
  PROCESS_MEMORY_COUNTERS_EX pmc;
  pmc.cb = sizeof(pmc);
  auto sample = [&]() -> std::pair<long long, long long> {
    // The psapi prototype takes the base struct; with cb=sizeof(_EX) the API
    // fills the extended fields as well.
    GetProcessMemoryInfo(GetCurrentProcess(),
                         reinterpret_cast<PROCESS_MEMORY_COUNTERS*>(&pmc),
                         sizeof(pmc));
    return std::make_pair(static_cast<long long>(pmc.PrivateUsage),
                          static_cast<long long>(pmc.WorkingSetSize));
  };

  const std::vector<llama_token> prompt =
      engine.tokenize("今天天气很好我们出去散步吧明天见你好世界测试输入法", true, false);
  std::vector<float> probs = engine.eval_next(prompt);
  if (probs.empty()) {
    std::fprintf(stderr, "mem_load: prompt eval failed\n");
    return 2;
  }
  const std::vector<llama_token> feed =
      engine.tokenize("系统监控显示内存使用曲线呈现持续缓慢上升的趋势需要排查", false, false);
  std::printf("mem_load: prompt=%zu feed=%zu n_past=%d\n", prompt.size(),
              feed.size(), engine.n_past());

  int errors = 0;
  for (int iter = 0; iter < 400; ++iter) {
    double t0 = SteadyMs();
    const std::string op =
        (iter % 100 == 99) ? "seq_rm" : ((iter % 25 == 24) ? "seq_state" : "eval");
    if (op == "seq_rm") {
      engine.seq_rm(static_cast<llama_pos>(prompt.size()), -1);
      probs = engine.eval_next(prompt);
      if (probs.empty()) errors++;
    } else if (op == "seq_state") {
      std::vector<std::uint8_t> state = engine.save_seq_state();
      // load_seq_state resets n_past to 0 by contract (the snapshot carries no
      // token count); restore the saved position or the next eval would write
      // at position 0 on top of the snapshot's tokens, corrupting KV semantics
      // and the n_past column measured here.
      const llama_pos saved_pos = engine.n_past();
      bool ok = engine.load_seq_state(state);
      if (ok) engine.set_n_past(saved_pos);
      if (!ok || state.empty()) errors++;
    } else {
      probs = engine.eval_next({feed[iter % feed.size()]});
      if (probs.empty()) errors++;
    }
    double lat = SteadyMs() - t0;
    auto [private_bytes, working_set] = sample();
    long long epoch = EpochMs();
    out << epoch << ',' << BeijingStamp(epoch) << ',' << iter << ',' << op
        << ',' << private_bytes << ',' << working_set << ','
        << engine.n_past() << ',' << static_cast<long long>(std::llround(lat * 1000.0)) / 1000.0
        << '\n';
    out.flush();
    if (iter % 50 == 0) {
      std::printf("iter %d op=%s private=%lld MB n_past=%d lat=%.1f ms\n", iter,
                  op.c_str(), private_bytes / (1024 * 1024), engine.n_past(),
                  lat);
    }
  }

  engine.unload();
  llama_backend_free();
  std::printf("mem_load engine: done errors=%d csv=%s\n", errors,
              out_csv.c_str());
  return errors > 0 ? 1 : 0;
}

}  // namespace

int main(int argc, char** argv) {
  if (argc >= 4 && std::string(argv[1]) == "pipe") {
    return RunPipeMode(argv[2], argv[3], argc >= 5 ? argv[4] : "mem_load.csv");
  }
  if (argc >= 4 && std::string(argv[1]) == "engine") {
    // argv: exe engine <model> [device] [ctx] [out.csv]
    const std::string device = argc >= 4 ? argv[3] : "igpu";
    const int ctx = argc >= 5 ? std::atoi(argv[4]) : 4096;
    return RunEngineMode(argv[2], device, ctx,
                         argc >= 6 ? argv[5] : "mem_load_engine.csv");
  }
  std::fprintf(stderr,
               "usage:\n"
               "  mem_load pipe <pipe-path> <data-dir> <out.csv>\n"
               "  mem_load engine <model.gguf> [cpu|igpu|npu|dgpu] [ctx] "
               "<out.csv>\n");
  return 2;
}