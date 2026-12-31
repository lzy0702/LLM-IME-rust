// Pipe workload driver for measure-energy-hwinfo.ps1 (C++ / pipe-only backends).
// Drives the same character stream as the HTTP workload (candidates + commit) over
// the LIM1 line-JSON named-pipe protocol, for a fixed duration, then prints {chars,rounds}.
// Usage: node pipe-workload.mjs --pipe \\.\pipe\llm_ime_bench --sec 12
import net from "node:net";

const args = process.argv.slice(2);
const argVal = (n, d) => { const i = args.indexOf(n); return i >= 0 && args[i + 1] ? args[i + 1] : d; };
const PIPE = argVal("--pipe", process.env.LLM_IME_PIPE || "\\\\.\\pipe\\llm_ime");
const SEC = Number(argVal("--sec", "12"));

function call(payload) {
  return new Promise((resolve, reject) => {
    const sock = net.connect(PIPE);
    let buf = Buffer.alloc(0);
    sock.on("connect", () => sock.write(JSON.stringify(payload) + "\n"));
    sock.on("data", (d) => {
      buf = Buffer.concat([buf, d]);
      const end = buf.indexOf(0x0a);
      if (end < 0) return;
      sock.end();
      try { resolve(JSON.parse(buf.subarray(0, end).toString("utf-8"))); }
      catch (e) { reject(e); }
    });
    sock.on("error", reject);
    setTimeout(() => { sock.destroy(); reject(new Error("timeout")); }, 10000);
  });
}

const keys = ["nihao", "women", "zhongguo", "shuru", "ceshi", "pinyin"];
const session = await call({ type: "session" });
const sid = session.sessionId;
let chars = 0, rounds = 0;
const candTimes = [], commitTimes = [];
const end = Date.now() + SEC * 1000;
while (Date.now() < end) {
  const k = keys[rounds % keys.length];
  try {
    const t0 = performance.now();
    await call({ type: "candidates", sessionId: sid, keys: k });
    const t1 = performance.now();
    await call({ type: "commit", sessionId: sid, text: "\u4f60", new: true });
    const t2 = performance.now();
    candTimes.push(t1 - t0);
    commitTimes.push(t2 - t1);
    chars++;
  } catch { /* keep going; backend may be warming up */ }
  rounds++;
}
function pct(arr, p) {
  if (!arr.length) return 0;
  const s = [...arr].sort((a, b) => a - b);
  return s[Math.min(s.length - 1, Math.floor((p / 100) * s.length))];
}
const round1 = (n) => Math.round(n * 10) / 10;
console.log(JSON.stringify({
  chars,
  rounds,
  candP50: round1(pct(candTimes, 50)),
  candP95: round1(pct(candTimes, 95)),
  commitP50: round1(pct(commitTimes, 50)),
  commitP95: round1(pct(commitTimes, 95)),
}));