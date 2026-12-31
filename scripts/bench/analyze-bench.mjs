// Pure statistical and reporting helpers for the 3-layer LLM-IME benchmark suite.
// CLI usage:
//   node scripts/bench/analyze-bench.mjs <run1.json> [run2.json ...] [--out report.md]
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

export const IDLE_DRIFT_THRESHOLD = 0.15;

/**
 * Nearest-rank percentile for q in [0, 100]. Returns 0 for empty/invalid input.
 */
export function nearestRankPercentile(values, q) {
  if (!Array.isArray(values) || values.length === 0) return 0;
  const clean = values.filter((v) => typeof v === "number" && Number.isFinite(v));
  if (clean.length === 0) return 0;
  clean.sort((a, b) => a - b);
  const clampedQ = Math.min(100, Math.max(0, Number(q) || 0));
  if (clampedQ === 0) return clean[0];
  const rank = Math.ceil((clampedQ / 100) * clean.length) - 1;
  return clean[Math.min(clean.length - 1, Math.max(0, rank))];
}

/**
 * Median of numeric values. Returns 0 for empty/invalid input.
 */
export function median(values) {
  if (!Array.isArray(values) || values.length === 0) return 0;
  const clean = values.filter((v) => typeof v === "number" && Number.isFinite(v));
  if (clean.length === 0) return 0;
  clean.sort((a, b) => a - b);
  const mid = Math.floor(clean.length / 2);
  if (clean.length % 2 === 1) return clean[mid];
  return (clean[mid - 1] + clean[mid]) / 2;
}

/**
 * Trapezoidal numerical integration of power samples (Watts vs time) returning Joules.
 * Sorts samples ascending by timestamp to safely handle out-of-order and non-uniform intervals.
 * Supported sample shapes: { tMs, watts } | { tSec, watts } | { t, p } | { tMs, powerW }.
 */
export function trapezoidalEnergyJ(samples) {
  if (!Array.isArray(samples) || samples.length < 2) return 0;
  const normalized = [];
  for (const s of samples) {
    if (!s || typeof s !== "object") continue;
    let tSec;
    if (typeof s.tSec === "number" && Number.isFinite(s.tSec)) {
      tSec = s.tSec;
    } else if (typeof s.tMs === "number" && Number.isFinite(s.tMs)) {
      tSec = s.tMs / 1000;
    } else if (typeof s.t === "number" && Number.isFinite(s.t)) {
      tSec = s.t;
    } else {
      continue;
    }
    let watts;
    if (typeof s.watts === "number" && Number.isFinite(s.watts)) {
      watts = s.watts;
    } else if (typeof s.powerW === "number" && Number.isFinite(s.powerW)) {
      watts = s.powerW;
    } else if (typeof s.w === "number" && Number.isFinite(s.w)) {
      watts = s.w;
    } else if (typeof s.p === "number" && Number.isFinite(s.p)) {
      watts = s.p;
    } else {
      continue;
    }
    normalized.push({ tSec, watts });
  }
  if (normalized.length < 2) return 0;
  normalized.sort((a, b) => a.tSec - b.tSec);
  let totalJ = 0;
  for (let i = 0; i < normalized.length - 1; i++) {
    const dt = normalized[i + 1].tSec - normalized[i].tSec;
    if (dt > 0) {
      totalJ += ((normalized[i].watts + normalized[i + 1].watts) / 2) * dt;
    }
  }
  return totalJ;
}

/**
 * Relative drift between pre-idle and post-idle median power (Watts):
 *   |post - pre| / max((pre + post) / 2, 1.0)
 */
export function computeIdleDriftRatio(preMedian, postMedian) {
  const pre = Number.isFinite(preMedian) ? preMedian : 0;
  const post = Number.isFinite(postMedian) ? postMedian : 0;
  const idleMean = (pre + post) / 2;
  const denom = Math.max(idleMean, 1.0);
  return Math.abs(post - pre) / denom;
}

function sampleWatts(s) {
  if (typeof s === "number") return s;
  if (!s || typeof s !== "object") return NaN;
  if (typeof s.watts === "number") return s.watts;
  if (typeof s.powerW === "number") return s.powerW;
  if (typeof s.w === "number") return s.w;
  if (typeof s.p === "number") return s.p;
  return NaN;
}

function filterWindowSamples(samples, tStartMs, tEndMs) {
  if (!Array.isArray(samples)) return [];
  const hasStart = typeof tStartMs === "number" && Number.isFinite(tStartMs);
  const hasEnd = typeof tEndMs === "number" && Number.isFinite(tEndMs);
  if (!hasStart && !hasEnd) return samples;
  return samples.filter((s) => {
    if (!s || typeof s !== "object") return false;
    const tMs =
      typeof s.tMs === "number"
        ? s.tMs
        : typeof s.tSec === "number"
          ? s.tSec * 1000
          : NaN;
    if (!Number.isFinite(tMs)) return false;
    if (hasStart && tMs < tStartMs) return false;
    if (hasEnd && tMs > tEndMs) return false;
    return true;
  });
}

function summarizeDomain(domainSpec, tStartMs, tEndMs, durationSec) {
  const preMedianW =
    typeof domainSpec.preIdleMedianW === "number"
      ? domainSpec.preIdleMedianW
      : median((domainSpec.preIdleSamples || []).map(sampleWatts));
  const postMedianW =
    typeof domainSpec.postIdleMedianW === "number"
      ? domainSpec.postIdleMedianW
      : median((domainSpec.postIdleSamples || []).map(sampleWatts));
  const idleBaselineW = (preMedianW + postMedianW) / 2;
  const idleDriftRatio = computeIdleDriftRatio(preMedianW, postMedianW);
  const activeFiltered = filterWindowSamples(domainSpec.activeSamples || [], tStartMs, tEndMs);
  const activeEnergyJ = trapezoidalEnergyJ(activeFiltered);
  let effDurationSec = durationSec > 0 ? durationSec : 0;
  if (effDurationSec === 0 && activeFiltered.length >= 2) {
    const timesSec = activeFiltered
      .map((s) =>
        typeof s.tSec === "number" && Number.isFinite(s.tSec)
          ? s.tSec
          : typeof s.tMs === "number" && Number.isFinite(s.tMs)
            ? s.tMs / 1000
            : NaN,
      )
      .filter((t) => Number.isFinite(t))
      .sort((a, b) => a - b);
    if (timesSec.length >= 2) {
      effDurationSec = Math.max(0, timesSec[timesSec.length - 1] - timesSec[0]);
    }
  }
  const netEnergyJ = Math.max(0, activeEnergyJ - idleBaselineW * effDurationSec);
  return {
    preIdleMedianW: preMedianW,
    postIdleMedianW: postMedianW,
    idleBaselineW,
    idleDriftRatio,
    activeEnergyJ,
    netEnergyJ,
    sampleCount: activeFiltered.length,
    durationSec: effDurationSec,
  };
}

/**
 * Summarizes a single energy run using Option A non-overlapping power domains:
 *   - cpu / igpu: pkg domain only (gt/igpu recorded separately as cross-check)
 *   - dgpu: pkg + dgpu domains
 */
export function summarizeEnergyRun(run) {
  const r = run || {};
  const device = String(r.device || "cpu").toLowerCase();
  const tStartMs = r.tStartMs ?? r.windowStartMs;
  const tEndMs = r.tEndMs ?? r.windowEndMs;
  const durationSec =
    typeof r.durationSec === "number" && r.durationSec > 0
      ? r.durationSec
      : typeof tStartMs === "number" && typeof tEndMs === "number" && tEndMs > tStartMs
        ? (tEndMs - tStartMs) / 1000
        : 0;

  let domainSummaries = {};
  let primaryDomains = [];

  if (r.domains && typeof r.domains === "object") {
    for (const [name, spec] of Object.entries(r.domains)) {
      domainSummaries[name] = summarizeDomain(spec, tStartMs, tEndMs, durationSec);
    }
    if (device === "dgpu") {
      primaryDomains = ["pkg", "dgpu"].filter((d) => domainSummaries[d]);
    } else {
      primaryDomains = ["pkg"].filter((d) => domainSummaries[d]);
    }
    if (primaryDomains.length === 0) {
      primaryDomains = Object.keys(domainSummaries);
    }
  } else {
    const pkgSummary = summarizeDomain(
      {
        preIdleMedianW: r.preIdleMedianW,
        postIdleMedianW: r.postIdleMedianW,
        preIdleSamples: r.preIdleSamples,
        postIdleSamples: r.postIdleSamples,
        activeSamples: r.activeSamples,
      },
      tStartMs,
      tEndMs,
      durationSec,
    );
    domainSummaries.pkg = pkgSummary;
    primaryDomains = ["pkg"];
  }

  let activeEnergyJ = 0;
  let netEnergyJ = 0;
  let idleBaselineW = 0;
  let maxDriftRatio = 0;
  for (const name of primaryDomains) {
    const d = domainSummaries[name];
    activeEnergyJ += d.activeEnergyJ;
    netEnergyJ += d.netEnergyJ;
    idleBaselineW += d.idleBaselineW;
    if (d.idleDriftRatio > maxDriftRatio) maxDriftRatio = d.idleDriftRatio;
  }

  const effDurationSec =
    durationSec > 0 ? durationSec : domainSummaries[primaryDomains[0]]?.durationSec || 0;
  const physicalKeys = Number(r.physicalKeys || 0);
  const completedKeys = Number(r.completedKeys || 0);
  const cancelledKeys = Number(r.cancelledKeys || 0);
  const commits = Number(r.commits || 0);
  const chars = Number(r.chars || 0);
  const noisy = Boolean(r.noisy) || maxDriftRatio > IDLE_DRIFT_THRESHOLD;

  return {
    label: r.label || `${r.protocol || "lim2"}-${device}-${r.scenario || "run"}`,
    protocol: r.protocol || "lim2",
    device,
    scope: r.scope || "backend-pipe",
    scenario: r.scenario || "paced-150ms",
    sensorSource: r.sensorSource || "unknown",
    durationSec: effDurationSec,
    physicalKeys,
    completedKeys,
    cancelledKeys,
    commits,
    chars,
    idleBaselineW,
    idleDriftRatio: maxDriftRatio,
    noisy,
    activeEnergyJ,
    netEnergyJ,
    mjPerPhysicalKey: physicalKeys > 0 ? (1000 * netEnergyJ) / physicalKeys : 0,
    mjPerCompletedKey: completedKeys > 0 ? (1000 * netEnergyJ) / completedKeys : 0,
    jPerChar: chars > 0 ? netEnergyJ / chars : 0,
    primaryDomains,
    domains: domainSummaries,
    candP50: r.candP50 ?? nearestRankPercentile(r.candLatenciesMs, 50),
    candP95: r.candP95 ?? nearestRankPercentile(r.candLatenciesMs, 95),
    candP99: r.candP99 ?? nearestRankPercentile(r.candLatenciesMs, 99),
    burstTailP95: r.burstTailP95 ?? nearestRankPercentile(r.burstTailLatenciesMs, 95),
    powerPlan: r.powerPlan || "",
    acPower: r.acPower ?? null,
    maxTempC: r.maxTempC ?? null,
  };
}

function fmt(n, digits = 2) {
  return Number.isFinite(n) ? n.toFixed(digits) : "-";
}

/**
 * Renders a Markdown comparison table across summarized energy/latency runs.
 */
export function renderMarkdownReport(runs) {
  const summaries = (runs || []).map((r) =>
    typeof r.mjPerPhysicalKey === "number" && typeof r.idleDriftRatio === "number"
      ? r
      : summarizeEnergyRun(r),
  );

  const lines = [
    "# LLM-IME Benchmark Comparison Report",
    "",
    "| Label | Proto | Device | Scope | Scenario | Sensor | mJ/physical_key | mJ/completed_key | J/char | Drift | Status | P50/P95/P99 (ms) |",
    "| --- | --- | --- | --- | --- | --- | ---: | ---: | ---: | ---: | --- | --- |",
  ];

  for (const s of summaries) {
    const status = s.noisy ? "NOISY" : "OK";
    const driftPct = `${fmt(s.idleDriftRatio * 100, 1)}%`;
    const lat =
      s.candP50 || s.candP95 || s.candP99
        ? `${fmt(s.candP50, 1)} / ${fmt(s.candP95, 1)} / ${fmt(s.candP99, 1)}`
        : "-";
    lines.push(
      `| ${s.label} | ${s.protocol} | ${s.device} | ${s.scope} | ${s.scenario} | ${s.sensorSource} | ${fmt(s.mjPerPhysicalKey, 2)} | ${fmt(s.mjPerCompletedKey, 2)} | ${fmt(s.jPerChar, 4)} | ${driftPct} | ${status} | ${lat} |`,
    );
  }

  const noisyCount = summaries.filter((s) => s.noisy).length;
  lines.push("");
  if (noisyCount > 0) {
    lines.push(
      `> Note: ${noisyCount} run(s) exceeded the ${IDLE_DRIFT_THRESHOLD * 100}% idle drift guard and are marked \`NOISY\`. Re-run those configurations on an idle machine.`,
    );
  } else {
    lines.push(
      `> All ${summaries.length} run(s) passed the ${IDLE_DRIFT_THRESHOLD * 100}% idle drift guard.`,
    );
  }
  return lines.join("\n") + "\n";
}

function isMainModule() {
  if (!process.argv[1]) return false;
  return path.resolve(fileURLToPath(import.meta.url)) === path.resolve(process.argv[1]);
}

if (isMainModule()) {
  const args = process.argv.slice(2);
  let outPath = "";
  const inputFiles = [];
  for (let i = 0; i < args.length; i++) {
    if (args[i] === "--out" && args[i + 1]) {
      outPath = args[++i];
    } else if (!args[i].startsWith("--")) {
      inputFiles.push(args[i]);
    }
  }
  if (inputFiles.length === 0) {
    process.stderr.write(
      "Usage: node scripts/bench/analyze-bench.mjs <run1.json> [run2.json ...] [--out report.md]\n",
    );
    process.exit(2);
  }
  const runs = [];
  for (const file of inputFiles) {
    const parsed = JSON.parse(fs.readFileSync(file, "utf-8"));
    if (Array.isArray(parsed)) {
      runs.push(...parsed);
    } else {
      runs.push(parsed);
    }
  }
  const md = renderMarkdownReport(runs);
  if (outPath) {
    fs.writeFileSync(outPath, md, "utf-8");
  }
  process.stdout.write(md);
}
