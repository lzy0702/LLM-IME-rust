// LIM2 管道协议测试：验证持久双工连接握手、QueryCandidates、带内 CancelGeneration、Commit
// 以及往返耗时（P50/P95）与帧字节体积。
// 用法: node scripts/test-pipe-protocol.mjs [--keys yiji] [--rounds 20]
import { Lim2Client } from "./lib/lim2-client.mjs";

const PIPE = process.env.LLM_IME_PIPE || "\\\\.\\pipe\\llm_ime";
const args = process.argv.slice(2);
const argVal = (n, d) => {
  const i = args.indexOf(n);
  return i >= 0 && args[i + 1] ? args[i + 1] : d;
};
const keys = argVal("--keys", "yiji");
const rounds = Number(argVal("--rounds", "20"));

const pct = (a, p) => {
  if (!a.length) return 0;
  const s = [...a].sort((x, y) => x - y);
  return s[Math.min(s.length - 1, Math.floor((p / 100) * s.length))];
};

const client = new Lim2Client();
await client.connect(PIPE);

try {
  // 1. Handshake
  const tHello = performance.now();
  const welcome = await client.hello({ sessionId: "", warmup: true });
  const helloMs = performance.now() - tHello;
  const sid = welcome.ok.sessionId;
  console.log(
    `LIM2 Welcome: session=${sid} protoVer=${welcome.ok.protoVer} epoch=${welcome.settingsEpoch} rtt=${helloMs.toFixed(2)}ms req=${welcome.reqBytes}B resp=${welcome.respBytes}B`,
  );

  // 2. QueryCandidates
  let gen = 1;
  const first = await client.queryCandidates({
    sessionId: sid,
    generation: gen++,
    rawKeys: keys,
    limit: 512,
  });
  const items = first.ok.items || [];
  console.log(
    `QueryCandidates(${keys}): total=${first.ok.total} count=${items.length} punct=${first.ok.punctStyle} req=${first.reqBytes}B resp=${first.respBytes}B 前 5：${items
      .slice(0, 5)
      .map((c) => c.word)
      .join(",")}`,
  );

  // 3. In-band CancelGeneration (without disconnecting)
  const cancelRes = await client.cancelGeneration({
    sessionId: sid,
    upToGeneration: gen - 1,
  });
  console.log(
    `CancelGeneration(upTo=${gen - 1}): resp=${cancelRes.ok.type} req=${cancelRes.reqBytes}B resp=${cancelRes.respBytes}B`,
  );

  // 4. Commit
  const commitRes = await client.commit({
    sessionId: sid,
    text: items[0]?.word || "你好",
    isNew: true,
    update: true,
    learn: false,
  });
  console.log(
    `Commit: resp=${commitRes.ok.type} committedText=${JSON.stringify(commitRes.ok.committedText)} punct=${commitRes.ok.punctStyle} req=${commitRes.reqBytes}B resp=${commitRes.respBytes}B`,
  );

  // 5. Persistent RTT benchmark
  const rtts = [];
  let totalReqBytes = 0;
  let totalRespBytes = 0;
  for (let i = 0; i < rounds; i++) {
    const t0 = performance.now();
    const res = await client.queryCandidates({
      sessionId: sid,
      generation: gen++,
      rawKeys: keys,
      limit: 512,
    });
    rtts.push(performance.now() - t0);
    totalReqBytes += res.reqBytes;
    totalRespBytes += res.respBytes;
  }
  const avg = rtts.reduce((a, b) => a + b, 0) / rtts.length;
  console.log(
    `LIM2 QueryCandidates x${rounds}: avg=${avg.toFixed(2)}ms p50=${pct(rtts, 50).toFixed(2)}ms p95=${pct(rtts, 95).toFixed(2)}ms`,
  );
  console.log(
    `帧体积均值：req=${(totalReqBytes / rounds).toFixed(1)}B resp=${(totalRespBytes / rounds).toFixed(1)}B`,
  );
} finally {
  client.close();
}