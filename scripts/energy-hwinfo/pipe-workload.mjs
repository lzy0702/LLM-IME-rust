// Pipe workload driver for measure-energy-hwinfo.ps1 (LIM2 binary pipe backend).
// Drives the same character stream as the HTTP workload (candidates + commit) over
// a single persistent LIM2 duplex named-pipe connection, for a fixed duration, then
// prints {chars,rounds,candP50,candP95,commitP50,commitP95}.
// Usage: node pipe-workload.mjs --pipe \\.\pipe\llm_ime_bench --sec 12
import { Lim2Client } from "../lib/lim2-client.mjs";

const args = process.argv.slice(2);
const argVal = (n, d) => {
  const i = args.indexOf(n);
  return i >= 0 && args[i + 1] ? args[i + 1] : d;
};
const PIPE = argVal("--pipe", process.env.LLM_IME_PIPE || "\\\\.\\pipe\\llm_ime");
const SEC = Number(argVal("--sec", "12"));

const keys = ["nihao", "women", "zhongguo", "shuru", "ceshi", "pinyin"];
const client = new Lim2Client();
await client.connect(PIPE);

let chars = 0;
let rounds = 0;
let generation = 1;
const candTimes = [];
const commitTimes = [];

try {
  const welcome = await client.hello({ sessionId: "", warmup: true });
  const sid = welcome.ok.sessionId;
  const end = Date.now() + SEC * 1000;
  while (Date.now() < end) {
    const k = keys[rounds % keys.length];
    try {
      const t0 = performance.now();
      await client.queryCandidates({
        sessionId: sid,
        generation: generation++,
        rawKeys: k,
        limit: 512,
      });
      const t1 = performance.now();
      await client.commit({
        sessionId: sid,
        text: "\u4f60",
        isNew: true,
        update: true,
        learn: true,
      });
      const t2 = performance.now();
      candTimes.push(t1 - t0);
      commitTimes.push(t2 - t1);
      chars++;
    } catch {
      /* keep going; backend may be warming up */
    }
    rounds++;
  }
} finally {
  client.close();
}

function pct(arr, p) {
  if (!arr.length) return 0;
  const s = [...arr].sort((a, b) => a - b);
  return s[Math.min(s.length - 1, Math.floor((p / 100) * s.length))];
}
const round1 = (n) => Math.round(n * 10) / 10;
console.log(
  JSON.stringify({
    chars,
    rounds,
    candP50: round1(pct(candTimes, 50)),
    candP95: round1(pct(candTimes, 95)),
    commitP50: round1(pct(commitTimes, 50)),
    commitP95: round1(pct(commitTimes, 95)),
  }),
);