// 管道协议测试：行 JSON（含 packed / 分页）与二进制帧（MessagePack）各跑一遍，
// 并对比三种格式的往返耗时。需要后端已启动（`pnpm --filter @workspace/server start`）。
// 用法: node scripts/test-pipe-protocol.mjs [--keys yiji] [--rounds 20]
import net from "node:net";

const PIPE = process.env.LLM_IME_PIPE || "\\\\.\\pipe\\llm_ime";
const FRAME_MAGIC = "LIM1";
const HEADER = 8;
const ROW = String.fromCharCode(30);
const FIELD = String.fromCharCode(31);

const args = process.argv.slice(2);
const argVal = (n, d) => { const i = args.indexOf(n); return i >= 0 && args[i + 1] ? args[i + 1] : d; };
const keys = argVal("--keys", "yiji");
const rounds = Number(argVal("--rounds", "20"));

// 最小 MessagePack 编码（只覆盖本协议用到的类型：str/int/bool/nil/array/map/float）
function enc(value, out = []) {
  const push = (b) => out.push(b & 0xff);
  const pushStr = (s) => {
    const bytes = Buffer.from(s, "utf-8");
    if (bytes.length < 32) push(0xa0 | bytes.length);
    else if (bytes.length < 0x100) { push(0xd9); push(bytes.length); }
    else { push(0xda); push(bytes.length >> 8); push(bytes.length); }
    for (const b of bytes) push(b);
  };
  if (value === null || value === undefined) push(0xc0);
  else if (typeof value === "boolean") push(value ? 0xc3 : 0xc2);
  else if (typeof value === "number") {
    if (Number.isInteger(value) && value >= 0 && value < 0x100000000) {
      if (value < 0x80) push(value);
      else if (value < 0x100) { push(0xcc); push(value); }
      else if (value < 0x10000) { push(0xcd); push(value >> 8); push(value); }
      else { push(0xce); push(value >>> 24); push(value >>> 16); push(value >>> 8); push(value); }
    } else {
      push(0xcb);
      const buf = Buffer.alloc(8);
      buf.writeDoubleBE(value);
      for (const b of buf) push(b);
    }
  } else if (typeof value === "string") pushStr(value);
  else if (Array.isArray(value)) {
    const n = value.length;
    if (n < 16) push(0x90 | n);
    else { push(0xdc); push(n >> 8); push(n); }
    for (const item of value) enc(item, out);
  } else {
    const entries = Object.entries(value);
    if (entries.length < 16) push(0x80 | entries.length);
    else { push(0xde); push(entries.length >> 8); push(entries.length & 0xff); }
    for (const [k, v] of entries) { pushStr(k); enc(v, out); }
  }
  return Buffer.from(out);
}

function dec(buf) {
  let i = 0;
  const take = (n) => {
    const v = buf.subarray(i, i + n);
    i += n;
    return v;
  };
  const read = () => {
    const p = buf[i++];
    if (p <= 0x7f) return p;
    if (p >= 0xe0) return p - 0x100;
    if ((p & 0xf0) === 0x80) return readMap(p & 0x0f);
    if ((p & 0xf0) === 0x90) return readArr(p & 0x0f);
    if ((p & 0xe0) === 0xa0) return take(p & 0x1f).toString("utf-8");
    switch (p) {
      case 0xc0: return null;
      case 0xc2: return false;
      case 0xc3: return true;
      case 0xcb: return take(8).readDoubleBE();
      case 0xcc: return buf[i++];
      case 0xcd: return (buf[i++] << 8) | buf[i++];
      case 0xce: return buf.readUInt32BE((i += 4) - 4);
      case 0xd9: return take(buf[i++]).toString("utf-8");
      case 0xda: { const n = (buf[i++] << 8) | buf[i++]; return take(n).toString("utf-8"); }
      case 0xdc: { const n = (buf[i++] << 8) | buf[i++]; return readArr(n); }
      case 0xde: { const n = (buf[i++] << 8) | buf[i++]; return readMap(n); }
      default: throw new Error(`unsupported msgpack byte 0x${p.toString(16)}`);
    }
  };
  const readArr = (n) => Array.from({ length: n }, read);
  const readMap = (n) => {
    const out = {};
    for (let k = 0; k < n; k++) out[read()] = read();
    return out;
  };
  return read();
}

function call(payload, binary = false) {
  return new Promise((resolve, reject) => {
    const t0 = performance.now();
    const sock = net.connect(PIPE);
    let buf = Buffer.alloc(0);
    sock.on("connect", () => {
      if (!binary) sock.write(JSON.stringify(payload) + "\n");
      else {
        const body = enc(payload);
        const frame = Buffer.alloc(HEADER + body.length);
        frame.write(FRAME_MAGIC, 0, "ascii");
        frame.writeUInt32BE(body.length, 4);
        body.copy(frame, HEADER);
        sock.write(frame);
      }
    });
    sock.on("data", (d) => {
      buf = Buffer.concat([buf, d]);
      if (!binary) {
        const end = buf.indexOf(0x0a);
        if (end < 0) return;
        const ms = performance.now() - t0;
        sock.end();
        resolve({ ms, resp: JSON.parse(buf.subarray(0, end).toString("utf-8")) });
        return;
      }
      if (buf.length < HEADER) return;
      if (buf.subarray(0, 4).toString("ascii") !== FRAME_MAGIC) {
        reject(new Error(`bad magic: ${buf.subarray(0, 4).toString("hex")}`));
        return;
      }
      const len = buf.readUInt32BE(4);
      if (buf.length < HEADER + len) return;
      const ms = performance.now() - t0;
      sock.end();
      resolve({ ms, resp: dec(buf.subarray(HEADER, HEADER + len)) });
    });
    sock.on("error", reject);
    setTimeout(() => { sock.destroy(); reject(new Error("timeout")); }, 20000);
  });
}

const pct = (a, p) => { const s = [...a].sort((x, y) => x - y); return s[Math.min(s.length - 1, Math.floor((p / 100) * s.length))]; };

const session = await call({ type: "session" });
const sid = session.resp.sessionId;
console.log(`session: ${sid}`);

const json = await call({ type: "candidates", sessionId: sid, keys });
const packed = await call({ type: "candidates", sessionId: sid, keys, format: "packed" });
const paged = await call({ type: "candidates", sessionId: sid, keys, format: "packed", page: 1, pageSize: 9 });
const binary = await call({ type: "candidates", sessionId: sid, keys }, true);

const wordsOfPacked = (s) => (s ? s.split(ROW).map((row) => row.split(FIELD)[0]) : []);
const jsonWords = (json.resp.candidates || []).map((c) => c.word);
const packedWords = wordsOfPacked(packed.resp.cand);
console.log(`JSON   候选 ${jsonWords.length} 条，前 5：${jsonWords.slice(0, 5).join(",")}`);
console.log(`packed 候选 ${packedWords.length} 条，前 5：${packedWords.slice(0, 5).join(",")}`);
console.log(`分页   共 ${paged.resp.total} 条，本页 ${paged.resp.count} 条`);
// 二进制帧默认回打包串（format="packed"）；显式 format="json" 时回二维数组
const binaryWords = typeof binary.resp.cand === "string"
  ? wordsOfPacked(binary.resp.cand)
  : (binary.resp.candidates || []).map((c) => (Array.isArray(c) ? c[0] : c.word));
console.log(`二进制 候选 ${binaryWords.length} 条，前 5：${binaryWords.slice(0, 5).join(",")}`);
const same = JSON.stringify(jsonWords) === JSON.stringify(packedWords) &&
  JSON.stringify(jsonWords) === JSON.stringify(binaryWords);
console.log(`一致性：JSON / packed / 二进制 候选序列${same ? "相同" : "不同！"}`);
if (!same) process.exitCode = 1;

// 往返耗时（同一进程、同一会话，交替调用）
const stats = { json: [], packed: [], binary: [] };
for (let i = 0; i < rounds; i++) {
  stats.json.push((await call({ type: "candidates", sessionId: sid, keys })).ms);
  stats.packed.push((await call({ type: "candidates", sessionId: sid, keys, format: "packed" })).ms);
  stats.binary.push((await call({ type: "candidates", sessionId: sid, keys }, true)).ms);
}
for (const [name, arr] of Object.entries(stats)) {
  console.log(`${name.padEnd(7)} avg=${(arr.reduce((a, b) => a + b, 0) / arr.length).toFixed(2)}ms p50=${pct(arr, 50).toFixed(2)}ms p95=${pct(arr, 95).toFixed(2)}ms`);
}
const bytes = { json: JSON.stringify(json.resp).length, packed: Buffer.byteLength(JSON.stringify(packed.resp)) };
console.log(`响应体积：JSON ${bytes.json} 字节 / packed ${bytes.packed} 字节（含 punctStyle/total 包络）`);