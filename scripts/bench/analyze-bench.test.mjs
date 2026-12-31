import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import fs from "node:fs";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";

import {
  computeIdleDriftRatio,
  median,
  nearestRankPercentile,
  renderMarkdownReport,
  summarizeEnergyRun,
  trapezoidalEnergyJ,
} from "./analyze-bench.mjs";

const execFileAsync = promisify(execFile);
const __dirname = path.dirname(fileURLToPath(import.meta.url));

// Minimal LIM2 server-side postcard encoder/decoder helpers for the mock socket server.
class MockWriter {
  constructor() {
    this.bytes = [];
  }
  u8(v) {
    this.bytes.push(v & 0xff);
  }
  varint(v) {
    let n = BigInt(v);
    while (n >= 0x80n) {
      this.bytes.push(Number((n & 0x7fn) | 0x80n));
      n >>= 7n;
    }
    this.bytes.push(Number(n));
  }
  bool(v) {
    this.u8(v ? 1 : 0);
  }
  str(s) {
    const b = Buffer.from(s, "utf-8");
    this.varint(b.length);
    for (let i = 0; i < b.length; i++) this.bytes.push(b[i]);
  }
  frontendSettings() {
    this.u8(5); // pageSize
    this.u8(16); // fontSize
    this.bool(true); // commaPeriod
    this.bool(true); // minusEqual
    this.bool(false); // brackets
    this.bool(true); // pageUpDown
    this.bool(true); // camelCaseEnglish
    this.varint(0); // punctStyle: full
    this.varint(0); // charset: off
  }
  toFrame() {
    const payload = Buffer.from(this.bytes);
    const frame = Buffer.allocUnsafe(8 + payload.length);
    Buffer.from("LIM2", "ascii").copy(frame, 0);
    frame.writeUInt32LE(payload.length, 4);
    payload.copy(frame, 8);
    return frame;
  }
}

class MockReader {
  constructor(buf) {
    this.buf = buf;
    this.offset = 0;
  }
  u8() {
    return this.buf[this.offset++];
  }
  varint() {
    let result = 0n;
    let shift = 0n;
    while (true) {
      const b = this.u8();
      result |= BigInt(b & 0x7f) << shift;
      if ((b & 0x80) === 0) return Number(result);
      shift += 7n;
    }
  }
  bool() {
    return this.u8() !== 0;
  }
  str() {
    const len = this.varint();
    const s = this.buf.subarray(this.offset, this.offset + len).toString("utf-8");
    this.offset += len;
    return s;
  }
}

function encodeOkResponse(reqId, settingsEpoch, writeResp) {
  const w = new MockWriter();
  w.varint(0); // ServerFrame::Response
  w.varint(reqId);
  w.varint(settingsEpoch);
  w.u8(0); // Result::Ok
  writeResp(w);
  return w.toFrame();
}

function startMockLim2Server({ queryDelayMs = 0 } = {}) {
  const socketPath = path.join(
    os.tmpdir(),
    `lim2-bench-mock-${process.pid}-${Date.now()}-${Math.random().toString(16).slice(2)}.sock`,
  );
  const stats = {
    connections: 0,
    hellos: 0,
    queries: 0,
    cancels: 0,
    commits: 0,
    rawKeys: [],
  };

  const server = net.createServer((sock) => {
    stats.connections++;
    let recv = Buffer.alloc(0);
    let cancelledUpTo = 0;
    const timers = new Set();

    sock.on("close", () => {
      for (const t of timers) clearTimeout(t);
      timers.clear();
    });

    sock.on("data", (chunk) => {
      recv = recv.length === 0 ? chunk : Buffer.concat([recv, chunk]);
      while (recv.length >= 8) {
        const magic = recv.subarray(0, 4).toString("ascii");
        assert.equal(magic, "LIM2");
        const len = recv.readUInt32LE(4);
        if (recv.length < 8 + len) return;
        const payload = recv.subarray(8, 8 + len);
        recv = recv.length === 8 + len ? Buffer.alloc(0) : Buffer.from(recv.subarray(8 + len));

        const r = new MockReader(payload);
        const reqId = r.varint();
        const tag = r.varint();

        if (tag === 0) {
          // Hello
          stats.hellos++;
          const frame = encodeOkResponse(reqId, 1, (w) => {
            w.varint(0); // Welcome
            w.varint(1); // protoVer
            w.str("mock-session-1");
            w.frontendSettings();
          });
          sock.write(frame);
        } else if (tag === 1) {
          // QueryCandidates
          stats.queries++;
          r.str(); // sessionId
          const generation = r.varint();
          const rawKeys = r.str();
          r.varint(); // limit
          stats.rawKeys.push(rawKeys);

          const respond = () => {
            if (sock.destroyed) return;
            if (generation <= cancelledUpTo) {
              sock.write(
                encodeOkResponse(reqId, 1, (w) => {
                  w.varint(2); // Cancelled
                  w.varint(generation);
                }),
              );
              return;
            }
            sock.write(
              encodeOkResponse(reqId, 1, (w) => {
                w.varint(1); // Candidates
                w.varint(generation);
                w.varint(1); // total
                w.varint(1); // items.len
                w.str("\u4f60\u597d");
                w.varint(rawKeys.length);
                w.varint(0); // punctStyle: full
              }),
            );
          };

          if (queryDelayMs > 0) {
            const t = setTimeout(() => {
              timers.delete(t);
              respond();
            }, queryDelayMs);
            timers.add(t);
          } else {
            respond();
          }
        } else if (tag === 2) {
          // CancelGeneration
          stats.cancels++;
          r.str(); // sessionId
          const upTo = r.varint();
          if (upTo > cancelledUpTo) cancelledUpTo = upTo;
          sock.write(
            encodeOkResponse(reqId, 1, (w) => {
              w.varint(5); // Ack
            }),
          );
        } else if (tag === 3) {
          // Commit
          stats.commits++;
          r.str(); // sessionId
          const text = r.str();
          r.bool(); // isNew
          r.bool(); // update
          r.bool(); // learn
          sock.write(
            encodeOkResponse(reqId, 1, (w) => {
              w.varint(3); // Committed
              w.u8(1); // Some
              w.str(text);
              w.varint(0); // punctStyle
            }),
          );
        } else if (tag === 7) {
          // Ping
          sock.write(
            encodeOkResponse(reqId, 1, (w) => {
              w.varint(5); // Ack
            }),
          );
        }
      }
    });
  });

  return new Promise((resolve) => {
    server.listen(socketPath, () => {
      resolve({
        socketPath,
        stats,
        close: () =>
          new Promise((res) => {
            server.close(() => {
              try {
                fs.unlinkSync(socketPath);
              } catch {
                // ignore
              }
              res();
            });
          }),
      });
    });
  });
}

test("nearestRankPercentile handles empty, single, and 20-sample P50/P95/P99", () => {
  assert.equal(nearestRankPercentile([], 50), 0);
  assert.equal(nearestRankPercentile([], 95), 0);
  assert.equal(nearestRankPercentile([42], 50), 42);
  assert.equal(nearestRankPercentile([42], 99), 42);

  const twenty = Array.from({ length: 20 }, (_, i) => 20 - i); // unsorted 20..1
  assert.equal(nearestRankPercentile(twenty, 50), 10);
  assert.equal(nearestRankPercentile(twenty, 95), 19);
  assert.equal(nearestRankPercentile(twenty, 99), 20);
  assert.equal(nearestRankPercentile(twenty, 100), 20);
});

test("trapezoidalEnergyJ integrates constant and ramp power with non-uniform/out-of-order 50ms intervals", () => {
  // Constant 10 W over 200 ms (4 * 50 ms) = 2.0 J
  const constant = [
    { tMs: 0, watts: 10 },
    { tMs: 50, watts: 10 },
    { tMs: 100, watts: 10 },
    { tMs: 150, watts: 10 },
    { tMs: 200, watts: 10 },
  ];
  assert.ok(Math.abs(trapezoidalEnergyJ(constant) - 2.0) < 1e-9);

  // Linear ramp from 10 W at 0 ms to 20 W at 200 ms, out-of-order and non-uniform.
  // Exact integral = avg(10, 20) * 0.2 s = 3.0 J.
  const rampOutOfOrder = [
    { tMs: 200, watts: 20 },
    { tMs: 0, watts: 10 },
    { tMs: 130, watts: 16.5 },
    { tMs: 50, watts: 12.5 },
  ];
  assert.ok(Math.abs(trapezoidalEnergyJ(rampOutOfOrder) - 3.0) < 1e-9);
});

test("median handles empty, odd, and even arrays", () => {
  assert.equal(median([]), 0);
  assert.equal(median([7, 1, 9]), 7);
  assert.equal(median([10, 2, 4, 8]), 6);
});

test("computeIdleDriftRatio and summarizeEnergyRun enforce 15% noisy guard and exclude warmup/cooldown", () => {
  assert.ok(Math.abs(computeIdleDriftRatio(10, 11) - 1 / 10.5) < 1e-9);
  assert.ok(Math.abs(computeIdleDriftRatio(0.4, 0.5) - 0.1) < 1e-9); // denominator clamped to 1.0 W

  const clean = summarizeEnergyRun({
    label: "rust-cpu-clean",
    protocol: "lim2",
    device: "cpu",
    scope: "backend-pipe",
    scenario: "paced-150ms",
    sensorSource: "hwinfo-sm2",
    tStartMs: 13000,
    tEndMs: 14000,
    physicalKeys: 10,
    completedKeys: 8,
    cancelledKeys: 2,
    commits: 2,
    chars: 4,
    preIdleSamples: [
      { tMs: 0, watts: 10 },
      { tMs: 50, watts: 10 },
      { tMs: 100, watts: 10 },
    ],
    // Includes warmup (t=12000, huge spike) and cooldown (t=15000, huge spike)
    // which MUST be excluded from [13000, 14000].
    activeSamples: [
      { tMs: 12000, watts: 99 },
      { tMs: 13000, watts: 20 },
      { tMs: 13500, watts: 20 },
      { tMs: 14000, watts: 20 },
      { tMs: 15000, watts: 99 },
    ],
    postIdleSamples: [
      { tMs: 18000, watts: 11 },
      { tMs: 18050, watts: 11 },
      { tMs: 18100, watts: 11 },
    ],
  });

  // idleBaseline = (10 + 11) / 2 = 10.5 W; drift = 1 / 10.5 = 0.0952 <= 0.15
  assert.equal(clean.noisy, false);
  assert.ok(clean.idleDriftRatio <= 0.15);
  // activeEnergy = 20 W * 1.0 s = 20 J; netEnergy = 20 - 10.5 * 1.0 = 9.5 J
  assert.ok(Math.abs(clean.netEnergyJ - 9.5) < 1e-9);
  assert.ok(Math.abs(clean.mjPerPhysicalKey - 950) < 1e-6);
  assert.ok(Math.abs(clean.mjPerCompletedKey - 1187.5) < 1e-6);
  assert.ok(Math.abs(clean.jPerChar - 2.375) < 1e-9);

  const noisy = summarizeEnergyRun({
    label: "rust-dgpu-noisy",
    protocol: "lim2",
    device: "dgpu",
    scope: "backend-pipe",
    scenario: "burst-70ms",
    sensorSource: "nvidia-smi",
    tStartMs: 0,
    tEndMs: 1000,
    physicalKeys: 5,
    completedKeys: 5,
    chars: 2,
    domains: {
      pkg: {
        preIdleMedianW: 10,
        postIdleMedianW: 13, // drift 3 / 11.5 = 26% > 15%
        activeSamples: [
          { tMs: 0, watts: 15 },
          { tMs: 1000, watts: 15 },
        ],
      },
      dgpu: {
        preIdleMedianW: 5,
        postIdleMedianW: 5,
        activeSamples: [
          { tMs: 0, watts: 15 },
          { tMs: 1000, watts: 15 },
        ],
      },
    },
  });

  assert.equal(noisy.noisy, true);
  assert.ok(noisy.idleDriftRatio > 0.15);
  // pkg net = 15 - 11.5 = 3.5 J; dgpu net = 15 - 5 = 10 J; total = 13.5 J
  assert.ok(Math.abs(noisy.netEnergyJ - 13.5) < 1e-9);

  const md = renderMarkdownReport([clean, noisy]);
  assert.match(md, /rust-cpu-clean/);
  assert.match(md, /rust-dgpu-noisy/);
  assert.match(md, /mJ\/physical_key/);
  assert.match(md, /mJ\/completed_key/);
  assert.match(md, /J\/char/);
  assert.match(md, /NOISY/);
});

test("keystroke-pipe-bench.mjs drives persistent LIM2 mock socket with incremental prefixes and burst-70ms CancelGeneration", async () => {
  const mock = await startMockLim2Server({ queryDelayMs: 140 });
  const scriptPath = path.join(__dirname, "keystroke-pipe-bench.mjs");
  const corpusPath = path.join(__dirname, "corpus-keystrokes.json");

  try {
    const { stdout } = await execFileAsync(process.execPath, [
      scriptPath,
      "--pipe",
      mock.socketPath,
      "--protocol",
      "lim2",
      "--corpus",
      corpusPath,
      "--scenario",
      "burst-70ms",
      "--slices",
      "jianpin",
      "--rounds",
      "1",
    ]);

    const result = JSON.parse(stdout.trim());
    assert.equal(result.protocol, "lim2");
    assert.equal(result.scenario, "burst-70ms");
    assert.equal(result.rounds, 1);
    assert.equal(mock.stats.connections, 1, "must reuse a single persistent connection");
    assert.equal(mock.stats.hellos, 1);
    assert.ok(result.physicalKeys > 0);
    assert.ok(result.completedKeys > 0);
    assert.ok(result.cancelledKeys > 0, "burst-70ms must trigger in-band CancelGeneration");
    assert.equal(
      result.completedKeys + result.cancelledKeys,
      result.physicalKeys,
      "all in-flight burst queries must drain before commit/exit",
    );
    assert.ok(mock.stats.cancels > 0, "mock server must receive CancelGeneration frames");
    assert.ok(result.chars > 0);
    assert.ok(Array.isArray(result.candLatenciesMs));
    assert.ok(Array.isArray(result.burstTailLatenciesMs));
    assert.equal(typeof result.candP50, "number");
    assert.equal(typeof result.candP95, "number");
    assert.equal(typeof result.candP99, "number");
    assert.ok(mock.stats.rawKeys.some((k) => k.length === 1), "must send incremental 1-char prefix");
  } finally {
    await mock.close();
  }
});

test("keystroke-pipe-bench.mjs --stdin-control excludes warmup keystrokes before START", async () => {
  const mock = await startMockLim2Server({ queryDelayMs: 5 });
  const scriptPath = path.join(__dirname, "keystroke-pipe-bench.mjs");
  const corpusPath = path.join(__dirname, "corpus-keystrokes.json");

  try {
    const child = spawn(
      process.execPath,
      [
        scriptPath,
        "--pipe",
        mock.socketPath,
        "--protocol",
        "lim2",
        "--corpus",
        corpusPath,
        "--scenario",
        "max-throughput",
        "--slices",
        "jianpin",
        "--stdin-control",
      ],
      { stdio: ["pipe", "pipe", "pipe"] },
    );

    let stdout = "";
    let stderr = "";
    child.stdout.on("data", (d) => (stdout += d.toString("utf-8")));
    child.stderr.on("data", (d) => (stderr += d.toString("utf-8")));

    // Let warmup run without sending START (poll deterministically instead of a fixed sleep).
    const warmupDeadline = Date.now() + 3000;
    while (mock.stats.queries === 0 && Date.now() < warmupDeadline) {
      await new Promise((r) => setTimeout(r, 20));
    }
    const warmupQueries = mock.stats.queries;
    assert.ok(warmupQueries > 0, "mock server should receive warmup traffic before START");

    // Immediately stop before any START arrives: all warmup work must be excluded.
    child.stdin.write("STOP\n");
    child.stdin.end();

    const code = await new Promise((resolve) => child.on("close", resolve));
    assert.equal(code, 0, `expected exit 0, got ${code}, stderr=${stderr}`);
    const result = JSON.parse(stdout.trim());
    assert.equal(result.physicalKeys, 0, "warmup keystrokes before START must not be counted");
    assert.equal(result.completedKeys, 0, "warmup completions before START must not be counted");
    assert.equal(result.commits, 0, "warmup commits before START must not be counted");
    assert.equal(result.chars, 0, "warmup chars before START must not be counted");
  } finally {
    await mock.close();
  }
});

