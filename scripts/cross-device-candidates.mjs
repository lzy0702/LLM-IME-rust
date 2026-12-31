// Cross-device candidate consistency check for the C++ backend (build-all binary).
//
// For each device (cpu/igpu/npu/dgpu) it starts an isolated backend (own pipe/port/data
// dir), replays the first N Suzu long-context items (abbr + full pinyin) plus a fixed
// extra set (flagship mixed strings, jianpin keys, single chars, words), and records the
// top candidates with scores/modelProb.
//
// Usage:
//   node scripts/cross-device-candidates.mjs --run                 # run all four devices
//   node scripts/cross-device-candidates.mjs --devices cpu,igpu    # subset
//   node scripts/cross-device-candidates.mjs --compare             # compare saved runs
//   --exe apps/backend-cpp/build-all2/llm_ime_backend.exe --limit 60
import { spawn, spawnSync } from "node:child_process";
import { existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const repoRoot = path.resolve(__dirname, "..");
const args = process.argv.slice(2);
const argVal = (n, d) => {
	const i = args.indexOf(n);
	return i >= 0 && args[i + 1] ? args[i + 1] : d;
};
const DEVICES = argVal("--devices", "cpu,igpu,npu,dgpu").split(",").map((s) => s.trim()).filter(Boolean);
const EXE = argVal("--exe", "apps/backend-cpp/build-all2/llm_ime_backend.exe");
const LIMIT = Number(argVal("--limit", "60")) || 60;
const WORK = process.env.SUZU_EVAL_DATA || "D:/KimiCode/Config/models/suzu-eval/work";
const OUT = path.join(repoRoot, ".local", "cross-device");
const TOP = 12;
const PORT_BASE = 40130;

const EXTRA_INPUTS = [
	// flagship mixed strings
	"powershellmingling",
	"renleigpushejidejixianbuzainvidia",
	"typescriptkaifa",
	"minglingok",
	"fanyegpu",
	// jianpin
	"bj",
	"zhg",
	"muqianganjue",
	// single syllables / half pinyin
	"ni",
	"wo",
	"de",
	"shi",
	// words
	"nihao",
	"women",
	"zhongguo",
	"shurufa",
	"rengongzhineng",
];

const RUNNER_PS = `param([string]$Device,[string]$Pipe,[string]$Port,[string]$Data,[string]$Exe)
$ErrorActionPreference='Stop'
Set-Location 'D:/KimiCode/Config/llm-ime'
. ./scripts/npu-env.ps1
. ./scripts/cuda-env.ps1
$env:LLM_IME_DEVICE=$Device
$env:LLM_IME_PIPE=$Pipe
$env:PORT=$Port
$env:LLM_IME_CTX='4096'
$env:LLM_IME_CONTEXT_SIZE='4096'
$env:LLM_IME_DATA_DIR=$Data
$env:GGML_OPENVINO_CACHE_DIR='D:/KimiCode/Config/llm-ime/.local/ov-cache'
New-Item -ItemType Directory -Path $Data -Force | Out-Null
$p = Start-Process -FilePath $Exe -PassThru -WindowStyle Hidden -RedirectStandardOutput (Join-Path $Data 'stdout.log') -RedirectStandardError (Join-Path $Data 'stderr.log')
Write-Output $p.Id
`;

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

function readJsonl(file) {
	return readFileSync(file, "utf-8").split("\n").filter((l) => l.trim()).map((l) => JSON.parse(l));
}

async function post(base, url, body, timeoutMs = 180000) {
	const r = await fetch(base + url, {
		method: "POST",
		headers: { "Content-Type": "application/json" },
		body: JSON.stringify(body),
		signal: AbortSignal.timeout(timeoutMs),
	});
	if (!r.ok) throw new Error(`${url} -> HTTP ${r.status}: ${(await r.text()).slice(0, 200)}`);
	return r.json();
}

function slim(reply) {
	return (reply.candidates ?? []).slice(0, TOP).map((c) => ({
		word: c.word ?? "",
		score: c.score ?? null,
		modelProb: c.modelProb ?? null,
	}));
}

async function runDevice(device, index, items) {
	const port = PORT_BASE + index;
	const base = `http://127.0.0.1:${port}`;
	const pipe = `llm_ime_xdev_${device}`;
	const dataDir = path.join(OUT, `data-${device}`);
	rmSync(dataDir, { recursive: true, force: true });
	mkdirSync(dataDir, { recursive: true });
	const runner = path.join(OUT, "xdev-run.ps1");
	writeFileSync(runner, RUNNER_PS, "utf-8");
	const exe = path.isAbsolute(EXE) ? EXE : path.join(repoRoot, EXE);
	const child = spawn(
		"pwsh",
		["-NoProfile", "-ExecutionPolicy", "Bypass", "-File", runner,
			"-Device", device, "-Pipe", pipe, "-Port", String(port), "-Data", dataDir, "-Exe", exe],
		{ stdio: ["ignore", "pipe", "pipe"] },
	);
	let log = "";
	child.stdout.on("data", (d) => { log += d; });
	child.stderr.on("data", (d) => { log += d; });

	try {
		let ready = false;
		for (let i = 0; i < 240; i++) {
			try {
				const r = await fetch(`${base}/api/status`, { signal: AbortSignal.timeout(3000) });
				if (r.ok) {
					const status = await r.json();
					console.log(`[${device}] ready: ${JSON.stringify(status.device)}`);
					ready = true;
					break;
				}
			} catch {}
			await sleep(500);
		}
		if (!ready) throw new Error(`${device}: backend not ready\n${log.slice(-2000)}`);

		const session = "xdev";
		const results = [];
		let done = 0;
		for (const item of items) {
			await post(base, "/api/ime/reset", { sessionId: session });
			await post(base, "/api/ime/commit", {
				sessionId: session,
				text: item.ctx,
				new: true,
				update: false,
				learn: false,
			});
			for (const [variant, keys] of [["abbr", item.key], ["full", item.full]]) {
				const reply = await post(base, "/api/ime/candidates", { sessionId: session, keys });
				results.push({ id: item.id, variant, keys, ctx: true, ...{ cands: slim(reply) } });
			}
			done++;
			if (done % 20 === 0) console.log(`[${device}] ${done}/${items.length}`);
		}

		await post(base, "/api/ime/reset", { sessionId: session });
		for (const keys of EXTRA_INPUTS) {
			const reply = await post(base, "/api/ime/candidates", { sessionId: session, keys });
			results.push({ id: `extra:${keys}`, variant: "extra", keys, ctx: false, cands: slim(reply) });
		}

		writeFileSync(path.join(OUT, `result-${device}.json`), JSON.stringify({ device, results }) + "\n", "utf-8");
		console.log(`[${device}] saved ${results.length} entries`);
	} finally {
		const discovery = path.join(dataDir, "runtime", "server.json");
		if (existsSync(discovery)) {
			try {
				const info = JSON.parse(readFileSync(discovery, "utf-8"));
				if (info.pid) spawnSync("taskkill", ["/pid", String(info.pid), "/T", "/F"], { stdio: "ignore" });
			} catch {}
		}
		spawnSync("taskkill", ["/pid", String(child.pid), "/T", "/F"], { stdio: "ignore" });
		child.kill("SIGKILL");
	}
}

function compare() {
	const devices = DEVICES.filter((d) => existsSync(path.join(OUT, `result-${d}.json`)));
	if (devices.length < 2) {
		console.log(`need >=2 device results, found: ${devices.join(",")}`);
		return;
	}
	const data = new Map(devices.map((d) => [d, new Map(JSON.parse(readFileSync(path.join(OUT, `result-${d}.json`), "utf-8")).results.map((r) => [r.id, r]))]));
	const ids = [...data.get(devices[0]).keys()];
	let top1Same = 0, orderSame = 0, total = 0;
	const top1Diff = [];
	const scoreDiffs = [];
	for (const id of ids) {
		const rows = devices.map((d) => data.get(d).get(id)).filter(Boolean);
		if (rows.length !== devices.length) continue;
		if (rows.some((r) => !r.cands.length)) continue;
		total++;
		const tops = rows.map((r) => r.cands[0]?.word ?? "");
		const orders = rows.map((r) => r.cands.map((c) => c.word).join("|"));
		if (new Set(tops).size === 1) top1Same++;
		else top1Diff.push({ id, tops, rows });
		if (new Set(orders).size === 1) orderSame++;
		// Max score spread per candidate index (same word order assumed only when equal).
		for (let i = 0; i < Math.min(...rows.map((r) => r.cands.length)); i++) {
			const scores = rows.map((r) => r.cands[i].score).filter((s) => typeof s === "number");
			if (scores.length === devices.length) {
				scoreDiffs.push(Math.max(...scores) - Math.min(...scores));
			}
		}
	}
	scoreDiffs.sort((a, b) => a - b);
	const pct = (n) => ((n / total) * 100).toFixed(1);
	const lines = [
		`devices: ${devices.join(", ")}`,
		`inputs compared: ${total}`,
		`top-1 identical: ${top1Same} (${pct(top1Same)}%)`,
		`full top-${TOP} order identical: ${orderSame} (${pct(orderSame)}%)`,
		`score spread at same index: p50=${scoreDiffs[Math.floor(scoreDiffs.length * 0.5)]?.toExponential(3)}, p95=${scoreDiffs[Math.floor(scoreDiffs.length * 0.95)]?.toExponential(3)}, max=${scoreDiffs.at(-1)?.toExponential(3)}`,
	];
	console.log(lines.join("\n"));
	const sample = top1Diff.slice(0, 15).map((d) => {
		const per = devices.map((dev, i) => {
			const r = d.rows[i];
			return `${dev}: ${r.cands.slice(0, 3).map((c) => `${c.word}(${c.score?.toFixed(4)})`).join(", ")}`;
		});
		return `- ${d.id}\n  ${per.join("\n  ")}`;
	});
	console.log("\ntop-1 divergence samples:\n" + (sample.join("\n") || "(none)"));
	writeFileSync(path.join(OUT, "summary.txt"), lines.join("\n") + "\n\n" + sample.join("\n") + "\n", "utf-8");
}

if (args.includes("--compare")) {
	compare();
} else {
	const items = readJsonl(path.join(WORK, "items_long.jsonl")).slice(0, LIMIT);
	const { createRequire } = await import("node:module");
	const require = createRequire(path.join(repoRoot, "apps/server/package.json"));
	const { pinyin } = require("pinyin-pro");
	for (const item of items) {
		item.full = pinyin(item.ans, { toneType: "none", type: "array" }).join("");
	}
	const run = args.includes("--run") || true;
	if (run) {
		mkdirSync(OUT, { recursive: true });
		for (const [i, device] of DEVICES.entries()) {
			await runDevice(device, i, items);
		}
	}
}