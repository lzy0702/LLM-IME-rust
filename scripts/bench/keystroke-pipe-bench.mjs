// Layer 2 incremental keystroke pipe benchmark driver.
// Reuses a single persistent connection over LIM2 (via scripts/lib/lim2-client.mjs)
// or legacy LIM1 JSON-line mode (for A/B comparison against apps/backend-cpp).
//
// Usage:
//   node scripts/bench/keystroke-pipe-bench.mjs --pipe \\.\pipe\llm_ime --protocol lim2 \
//     --corpus scripts/bench/corpus-keystrokes.json --scenario burst-70ms --rounds 3
import fs from "node:fs";
import net from "node:net";
import path from "node:path";
import readline from "node:readline";
import { fileURLToPath } from "node:url";

import { Lim2Client } from "../lib/lim2-client.mjs";
import { nearestRankPercentile } from "./analyze-bench.mjs";

const __dirname = path.dirname(fileURLToPath(import.meta.url));

function parseArgs(argv) {
  const opts = {
    pipe: process.env.LLM_IME_PIPE || "\\\\.\\pipe\\llm_ime",
    protocol: "lim2",
    corpus: path.join(__dirname, "corpus-keystrokes.json"),
    scenario: "paced-150ms",
    slices: null,
    ctxDepth: "ctx-warm-512",
    rounds: 0,
    sec: 0,
    limit: 512,
    windowStartMs: null,
    windowEndMs: null,
    stdinControl: false,
    out: "",
  };
  for (let i = 0; i < argv.length; i++) {
    const k = argv[i];
    const next = () => argv[++i];
    if (k === "--pipe") opts.pipe = next();
    else if (k === "--protocol") opts.protocol = String(next()).toLowerCase();
    else if (k === "--corpus") opts.corpus = next();
    else if (k === "--scenario") opts.scenario = next();
    else if (k === "--slices") opts.slices = next().split(",").map((s) => s.trim()).filter(Boolean);
    else if (k === "--ctx-depth") opts.ctxDepth = next();
    else if (k === "--rounds") opts.rounds = Number(next());
    else if (k === "--sec") opts.sec = Number(next());
    else if (k === "--limit") opts.limit = Number(next());
    else if (k === "--window-start-ms") opts.windowStartMs = Number(next());
    else if (k === "--window-end-ms") opts.windowEndMs = Number(next());
    else if (k === "--stdin-control") opts.stdinControl = true;
    else if (k === "--out") opts.out = next();
  }
  return opts;
}

const sleep = (ms) => (ms > 0 ? new Promise((r) => setTimeout(r, ms)) : Promise.resolve());

// Minimal persistent newline-delimited JSON client for legacy C++ backend compatibility.
class Lim1JsonLineClient {
  constructor() {
    this.sock = null;
    this.recv = "";
    this.queue = [];
  }

  connect(pipePath) {
    return new Promise((resolve, reject) => {
      const sock = net.connect(pipePath);
      this.sock = sock;
      sock.on("connect", () => resolve(this));
      sock.on("error", reject);
      sock.on("data", (chunk) => {
        this.recv += chunk.toString("utf-8");
        let idx;
        while ((idx = this.recv.indexOf("\n")) >= 0) {
          const line = this.recv.slice(0, idx).trim();
          this.recv = this.recv.slice(idx + 1);
          const pending = this.queue.shift();
          if (pending) {
            try {
              pending.resolve(JSON.parse(line));
            } catch (err) {
              pending.reject(err);
            }
          }
        }
      });
      sock.on("close", () => {
        while (this.queue.length > 0) {
          this.queue.shift().reject(new Error("LIM1 connection closed"));
        }
      });
    });
  }

  request(obj) {
    return new Promise((resolve, reject) => {
      this.queue.push({ resolve, reject });
      this.sock.write(JSON.stringify(obj) + "\n", (err) => {
        if (err) {
          const idx = this.queue.findIndex((p) => p.reject === reject);
          if (idx >= 0) this.queue.splice(idx, 1);
          reject(err);
        }
      });
    });
  }

  close() {
    if (this.sock) {
      this.sock.destroy();
      this.sock = null;
    }
  }
}

function round2(n) {
  return Math.round(n * 100) / 100;
}

function countChars(text) {
  return text ? [...text].length : 0;
}

async function run() {
  const opts = parseArgs(process.argv.slice(2));
  const corpus = JSON.parse(fs.readFileSync(opts.corpus, "utf-8"));
  const scenarioCfg = corpus.scenarios?.[opts.scenario];
  if (!scenarioCfg) {
    throw new Error(`Unknown scenario: ${opts.scenario}`);
  }
  const delayMs = Number(scenarioCfg.delayMs ?? 150);
  const cancelInFlight = Boolean(scenarioCfg.cancelInFlight) && opts.protocol === "lim2";

  const entries = (corpus.entries || []).filter((e) =>
    opts.slices && opts.slices.length > 0 ? opts.slices.includes(e.slice) : true,
  );
  if (entries.length === 0) {
    throw new Error("Corpus filter matched zero entries");
  }

  let windowStartMs = opts.windowStartMs;
  let windowEndMs = opts.windowEndMs;
  let stopRequested = false;

  if (opts.stdinControl) {
    const rl = readline.createInterface({ input: process.stdin });
    rl.on("line", (line) => {
      const cmd = line.trim().toUpperCase();
      if (cmd === "START" && windowStartMs === null) {
        windowStartMs = Date.now();
      } else if (cmd === "STOP") {
        if (windowEndMs === null) windowEndMs = Date.now();
        stopRequested = true;
        rl.close();
      }
    });
  }

  const inWindow = (tsMs) => {
    if (windowStartMs !== null && tsMs < windowStartMs) return false;
    if (windowEndMs !== null && tsMs > windowEndMs) return false;
    return true;
  };

  let physicalKeys = 0;
  let completedKeys = 0;
  let cancelledKeys = 0;
  let commits = 0;
  let chars = 0;
  let rounds = 0;
  const candLatenciesMs = [];
  const commitLatenciesMs = [];
  const burstTailLatenciesMs = [];

  const runStartMs = Date.now();
  const maxEndMs = opts.sec > 0 ? runStartMs + opts.sec * 1000 : Infinity;

  if (opts.protocol === "lim2") {
    const client = new Lim2Client();
    await client.connect(opts.pipe);
    try {
      const welcome = await client.hello({ sessionId: "", warmup: true });
      const sid = welcome.ok.sessionId;
      let gen = 1;

      while (!stopRequested) {
        if (opts.rounds > 0 && rounds >= opts.rounds) break;
        if (Date.now() >= maxEndMs) break;

        for (const entry of entries) {
          if (stopRequested || Date.now() >= maxEndMs) break;
          const raw = entry.rawKeys;
          const inFlight = [];
          let lastQueryPromise = null;
          let lastQuerySentPerf = 0;

          for (let i = 1; i <= raw.length; i++) {
            if (stopRequested || Date.now() >= maxEndMs) break;
            const prefix = raw.slice(0, i);
            const curGen = gen++;

            if (cancelInFlight && inFlight.length > 0) {
              const prev = inFlight[inFlight.length - 1];
              if (!prev.done) {
                // Send in-band CancelGeneration without disconnecting.
                client
                  .cancelGeneration({ sessionId: sid, upToGeneration: prev.gen })
                  .catch(() => {});
              }
            }

            const sendWallMs = Date.now();
            const sendPerf = performance.now();
            if (inWindow(sendWallMs)) {
              physicalKeys++;
            }

            const tracker = { gen: curGen, done: false };
            inFlight.push(tracker);

            const p = client
              .queryCandidates({
                sessionId: sid,
                generation: curGen,
                rawKeys: prefix,
                limit: opts.limit,
              })
              .then((res) => {
                tracker.done = true;
                const doneWallMs = Date.now();
                const dt = performance.now() - sendPerf;
                if (res.ok.type === "Cancelled") {
                  if (inWindow(doneWallMs)) cancelledKeys++;
                } else if (res.ok.type === "Candidates") {
                  if (inWindow(doneWallMs)) {
                    completedKeys++;
                    candLatenciesMs.push(dt);
                  }
                }
                return { res, doneWallMs, dt };
              })
              .catch(() => {
                tracker.done = true;
                return null;
              });

            lastQueryPromise = p;
            lastQuerySentPerf = sendPerf;

            if (cancelInFlight) {
              if (i < raw.length && delayMs > 0) {
                await sleep(delayMs);
              }
            } else {
              await p;
              if (i < raw.length && delayMs > 0) {
                await sleep(delayMs);
              }
            }
          }

          if (cancelInFlight && inFlight.length > 0) {
            const settled = await Promise.all(inFlight.map(() => lastQueryPromise));
            const last = settled[0];
            if (last && last.res?.ok?.type === "Candidates" && inWindow(last.doneWallMs)) {
              burstTailLatenciesMs.push(performance.now() - lastQuerySentPerf);
            }
            // Wait briefly for cancelled generations to drain cleanly before committing.
            await sleep(5);
          } else if (lastQueryPromise) {
            const last = await lastQueryPromise;
            if (last && last.res?.ok?.type === "Candidates" && inWindow(last.doneWallMs)) {
              burstTailLatenciesMs.push(last.dt);
            }
          }

          const cStartPerf = performance.now();
          try {
            const cRes = await client.commit({
              sessionId: sid,
              text: entry.commitText,
              isNew: entry.isNew !== false,
              update: true,
              learn: true,
            });
            const cEndWallMs = Date.now();
            if (inWindow(cEndWallMs)) {
              commits++;
              commitLatenciesMs.push(performance.now() - cStartPerf);
              chars += countChars(cRes.ok.committedText || entry.commitText);
            }
          } catch {
            // Keep driving remaining corpus entries.
          }
        }
        rounds++;
      }
    } finally {
      client.close();
    }
  } else if (opts.protocol === "lim1") {
    const client = new Lim1JsonLineClient();
    await client.connect(opts.pipe);
    try {
      const sid = `bench-lim1-${process.pid}`;
      while (!stopRequested) {
        if (opts.rounds > 0 && rounds >= opts.rounds) break;
        if (Date.now() >= maxEndMs) break;

        for (const entry of entries) {
          if (stopRequested || Date.now() >= maxEndMs) break;
          const raw = entry.rawKeys;
          let lastDt = 0;
          let lastDoneWall = 0;

          for (let i = 1; i <= raw.length; i++) {
            if (stopRequested || Date.now() >= maxEndMs) break;
            const prefix = raw.slice(0, i);
            const sendWallMs = Date.now();
            const sendPerf = performance.now();
            if (inWindow(sendWallMs)) physicalKeys++;

            try {
              await client.request({
                type: "candidates",
                sessionId: sid,
                keys: prefix,
                format: "json",
              });
              const doneWallMs = Date.now();
              lastDt = performance.now() - sendPerf;
              lastDoneWall = doneWallMs;
              if (inWindow(doneWallMs)) {
                completedKeys++;
                candLatenciesMs.push(lastDt);
              }
            } catch {
              // continue
            }
            if (i < raw.length && delayMs > 0) await sleep(delayMs);
          }

          if (lastDoneWall > 0 && inWindow(lastDoneWall)) {
            burstTailLatenciesMs.push(lastDt);
          }

          const cStartPerf = performance.now();
          try {
            await client.request({
              type: "commit",
              sessionId: sid,
              text: entry.commitText,
              new: entry.isNew !== false,
              update: true,
              learn: true,
            });
            const cEndWallMs = Date.now();
            if (inWindow(cEndWallMs)) {
              commits++;
              commitLatenciesMs.push(performance.now() - cStartPerf);
              chars += countChars(entry.commitText);
            }
          } catch {
            // continue
          }
        }
        rounds++;
      }
    } finally {
      client.close();
    }
  } else {
    throw new Error(`Unsupported protocol: ${opts.protocol} (expected lim2 or lim1)`);
  }

  const effStartMs = windowStartMs ?? runStartMs;
  const effEndMs = windowEndMs ?? Date.now();
  const output = {
    protocol: opts.protocol,
    pipe: opts.pipe,
    scenario: opts.scenario,
    ctxDepth: opts.ctxDepth,
    windowStartMs: effStartMs,
    windowEndMs: effEndMs,
    durationSec: round2(Math.max(0, (effEndMs - effStartMs) / 1000)),
    physicalKeys,
    completedKeys,
    cancelledKeys,
    commits,
    chars,
    rounds,
    candLatenciesMs: candLatenciesMs.map(round2),
    commitLatenciesMs: commitLatenciesMs.map(round2),
    burstTailLatenciesMs: burstTailLatenciesMs.map(round2),
    candP50: round2(nearestRankPercentile(candLatenciesMs, 50)),
    candP95: round2(nearestRankPercentile(candLatenciesMs, 95)),
    candP99: round2(nearestRankPercentile(candLatenciesMs, 99)),
    candMax: round2(nearestRankPercentile(candLatenciesMs, 100)),
    commitP50: round2(nearestRankPercentile(commitLatenciesMs, 50)),
    commitP95: round2(nearestRankPercentile(commitLatenciesMs, 95)),
    commitP99: round2(nearestRankPercentile(commitLatenciesMs, 99)),
    commitMax: round2(nearestRankPercentile(commitLatenciesMs, 100)),
    burstTailP50: round2(nearestRankPercentile(burstTailLatenciesMs, 50)),
    burstTailP95: round2(nearestRankPercentile(burstTailLatenciesMs, 95)),
    burstTailP99: round2(nearestRankPercentile(burstTailLatenciesMs, 99)),
    burstTailMax: round2(nearestRankPercentile(burstTailLatenciesMs, 100)),
  };

  const jsonText = JSON.stringify(output);
  if (opts.out) {
    fs.writeFileSync(opts.out, jsonText + "\n", "utf-8");
  }
  process.stdout.write(jsonText + "\n");
}

run().catch((err) => {
  process.stderr.write(`${err?.stack || err}\n`);
  process.exit(1);
});
