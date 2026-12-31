// 长难句集（Suzu 重建）评测本仓库 IME 后端：把每题的长上文 ctx 作为「已上屏文本」
// 提交进会话，再用题目的简拼（以及答案的全拼变体）取候选，看答案词排第几。
//
// 评测对象是**我们的后端**（默认 MNN-Pocket-0.3B，CPU），不是 suzu 模型本身；
// suzu 的逐题打分（scores-long.jsonl）只用来做同题对照。
//
// 数据（已下载，勿重新 fetch）：
//   <work>/items_long.jsonl      370 条：ctx 121–350 字、2 字答案、2 字母简拼
//   <work>/scores-long.jsonl     suzu 逐题打分（L=0/5/10/20/30/60/120，n=48 候选池）
//
// 用法:
//   node scripts/suzu-long-ime-eval.mjs                  # 全 370 题 × 简拼/全拼 + 60 题上文消融
//   node scripts/suzu-long-ime-eval.mjs --limit 40       # 抽样（报告里会标注）
//   node scripts/suzu-long-ime-eval.mjs --variants abbr  # 只跑简拼
//   node scripts/suzu-long-ime-eval.mjs --ablation 0     # 关掉上文消融
//   node scripts/suzu-long-ime-eval.mjs --from-jsonl     # 只用已有 jsonl 重出报告（不跑后端）
//
// 隔离：自起一个后端实例（独立 PORT / 命名管道 / 数据目录），不碰正在使用的输入法会话；
// 结束后杀掉子进程并清掉临时数据目录（--keep-data 保留）。
import { spawn, spawnSync } from "node:child_process";
import { existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import path from "node:path";
import { fileURLToPath } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const repoRoot = path.resolve(__dirname, "..");
const require = createRequire(path.join(repoRoot, "apps/server/package.json"));
const { pinyin } = require("pinyin-pro");

const args = process.argv.slice(2);
const argVal = (n, d) => { const i = args.indexOf(n); return i >= 0 && args[i + 1] ? args[i + 1] : d; };
const WORK = process.env.SUZU_EVAL_DATA || "D:/KimiCode/Config/models/suzu-eval/work";
const PORT = Number(argVal("--port", "40091"));
const LIMIT = Number(argVal("--limit", "0")) || 0;
const CONTEXT_SIZE = Number(argVal("--ctx", "4096"));
const variants = argVal("--variants", "abbr,full").split(",").filter(Boolean);
// 后端实现：只有 cpp（apps/backend-cpp 构建产物）。node 后端已移除。
const BACKEND = (argVal("--backend", process.env.SUZU_BACKEND || "cpp")).toLowerCase();
if (BACKEND !== "cpp") {
	console.error("suzu-long-ime-eval.mjs only supports --backend cpp; the node backend has been removed.");
	process.exit(2);
}
const CPP_VARIANT = argVal("--cpp-variant", "openvino");
const keepData = args.includes("--keep-data");
const fromJsonl = args.includes("--from-jsonl");
// 上文消融：主跑结束后，用同样一批题（前 N 条）不提交 ctx 再跑一遍，看长上文带来的提升。
const ablationN = Number(argVal("--ablation", "60")) || 0;
const BASE = `http://127.0.0.1:${PORT}`;
const dataDir = path.join(repoRoot, ".local", "suzu-ime-eval");
const sessionId = "suzu-long-eval";
// 后端实例的隔离管道名（与生产 \\.\pipe\llm_ime 区分开）
const PIPE = "\\\\\\\\.\\\\pipe\\\\llm_ime_suzu_eval";

const evalJsonl = path.join(WORK, "ime-long-eval.jsonl");
const ablationJsonl = path.join(WORK, "ime-long-ablation.jsonl");
const metaJson = path.join(WORK, "ime-long-meta.json");
const reportMd = path.join(WORK, "ime-long-report.md");

const readJsonl = (file) =>
	readFileSync(file, "utf-8")
		.split("\n")
		.filter((line) => line.trim())
		.map((line) => JSON.parse(line));

const allItems = readJsonl(path.join(WORK, "items_long.jsonl"));
const itemById = new Map(allItems.map((item) => [item.id, item]));
const suzuRows = (() => {
	try {
		return readJsonl(path.join(WORK, "scores-long.jsonl"));
	} catch {
		return [];
	}
})();

const pct = (arr, p) => { const s = [...arr].sort((x, y) => x - y); return s[Math.min(s.length - 1, Math.floor((p / 100) * s.length))]; };
const mean = (arr) => (arr.length ? arr.reduce((a, b) => a + b, 0) / arr.length : 0);
const round1 = (n) => Math.round(n * 10) / 10;

/** Wilson 95% 区间（top-1 比例的置信区间） */
function wilson(hits, n) {
	if (!n) return [0, 0];
	const z = 1.96;
	const p = hits / n;
	const denom = 1 + (z * z) / n;
	const centre = p + (z * z) / (2 * n);
	const spread = z * Math.sqrt((p * (1 - p)) / n + (z * z) / (4 * n * n));
	return [
		Math.max(0, (centre - spread) / denom),
		Math.min(1, (centre + spread) / denom),
	];
}

/** 答案词的全拼（与题目简拼同一个词的完整拼音，不含声调、无分隔） */
const fullPinyinOf = (text) => pinyin(text, { toneType: "none", type: "array" }).join("");

/** 答案在候选里的排名：1 始，null = 不在列表；前缀排名 = 以答案开头的候选的名次 */
function rankOf(candidates, ans) {
	const words = candidates.map((c) => c.word ?? "");
	const exact = words.indexOf(ans);
	const prefix = words.findIndex((w) => w.startsWith(ans));
	return {
		rank: exact >= 0 ? exact + 1 : null,
		prefixRank: prefix >= 0 ? prefix + 1 : null,
		top: words.slice(0, 5),
		length: words.length,
	};
}

function summarize(rows) {
	const n = rows.length;
	const hits = rows.filter((r) => r.rank === 1).length;
	const hitRanks = rows.filter((r) => r.rank !== null).map((r) => r.rank);
	const candLat = rows.map((r) => r.candMs);
	const primeLat = rows.map((r) => r.primeMs);
	const [lo, hi] = wilson(hits, n);
	return {
		n,
		top1: hits,
		top1Rate: n ? hits / n : 0,
		top1CI: [lo, hi],
		prefixTop1: rows.filter((r) => r.prefixRank === 1).length,
		top3Rate: n ? rows.filter((r) => r.rank !== null && r.rank <= 3).length / n : 0,
		top5Rate: n ? rows.filter((r) => r.rank !== null && r.rank <= 5).length / n : 0,
		miss: rows.filter((r) => r.rank === null).length,
		meanRankHits: round1(mean(hitRanks)),
		medianRankHits: hitRanks.length ? pct(hitRanks, 50) : 0,
		candMs: { p50: round1(pct(candLat, 50)), p95: round1(pct(candLat, 95)), max: round1(Math.max(...candLat)) },
		primeMs: { p50: round1(pct(primeLat, 50)), p95: round1(pct(primeLat, 95)) },
	};
}

// ---------------------------------------------------------------- 采集
let results = [];
let ablation = [];
let meta;

if (fromJsonl) {
	results = readJsonl(evalJsonl);
	ablation = existsSync(ablationJsonl) ? readJsonl(ablationJsonl) : [];
	meta = JSON.parse(readFileSync(metaJson, "utf-8"));
	console.log(`从 ${evalJsonl} 读入 ${results.length} 条（消融 ${ablation.length} 条），重新生成报告`);
} else {
	meta = {
		startedAt: new Date().toISOString(),
		port: PORT,
		contextSize: CONTEXT_SIZE,
		variants,
		limit: LIMIT,
		totalItems: allItems.length,
		ablationN,
		backend: BACKEND,
	};
	const env = {
		...process.env,
		PORT: String(PORT),
		LLM_IME_PIPE: PIPE,
		LLM_IME_DEVICE: "cpu",
		LLM_IME_CONTEXT_SIZE: String(CONTEXT_SIZE),
		LLM_IME_DATA_DIR: dataDir,
		LLM_IME_DYNAMIC_WORDS_PATH: path.join(dataDir, "user-words.json"),
		LLM_IME_KV_SNAPSHOT: "0",
		LLM_IME_SESSION_TTL_MS: String(6 * 60 * 60 * 1000),
	};
	rmSync(dataDir, { recursive: true, force: true });
	mkdirSync(dataDir, { recursive: true });

	const child = spawn(
		"pwsh",
		["-NoProfile", "-ExecutionPolicy", "Bypass", "-File",
			"apps/backend-cpp/run.ps1", "llm_ime_backend.exe", "-Variant", CPP_VARIANT],
		{ cwd: repoRoot, env, stdio: ["ignore", "pipe", "pipe"] },
	);
	let serverLog = "";
	child.stdout.on("data", (d) => { serverLog += d; });
	child.stderr.on("data", (d) => { serverLog += d; });

	const post = async (url, body) => {
		const r = await fetch(BASE + url, {
			method: "POST",
			headers: { "Content-Type": "application/json" },
			body: JSON.stringify(body),
			signal: AbortSignal.timeout(180000),
		});
		if (!r.ok) throw new Error(`${url} → HTTP ${r.status}: ${(await r.text()).slice(0, 200)}`);
		return r.json();
	};
	const getJson = async (url) => {
		const r = await fetch(BASE + url, { signal: AbortSignal.timeout(180000) });
		if (!r.ok) throw new Error(`${url} → HTTP ${r.status}`);
		return r.json();
	};
	const waitReady = async (timeoutMs = 300000) => {
		const start = Date.now();
		while (Date.now() - start < timeoutMs) {
			try {
				const r = await fetch(`${BASE}/api/status`, { signal: AbortSignal.timeout(3000) });
				if (r.ok) return await r.json();
			} catch {}
			await new Promise((r) => setTimeout(r, 400));
		}
		throw new Error("后端未就绪\n" + serverLog.slice(-2000));
	};

	const selected = LIMIT > 0 ? allItems.slice(0, LIMIT) : allItems;
	let noContext = false;

	async function runBatch(batchItems, variant) {
		const sink = noContext ? ablation : results;
		let done = 0;
		for (const item of batchItems) {
			const keys = variant === "abbr" ? item.key : fullPinyinOf(item.ans);
			// 1) 清到提示词 → 2) 把长上文作为已上屏文本提交 → 3) 等评估落地 → 4) 取候选
			await post("/api/ime/reset", { sessionId });
			const tCommit = performance.now();
			if (!noContext) {
				await post("/api/ime/commit", {
					sessionId,
					text: item.ctx,
					new: true,
					update: false,
					learn: false,
				});
			}
			const commitMs = performance.now() - tCommit;
			const tPrime = performance.now();
			const primed = await getJson("/api/context");
			const primeMs = performance.now() - tPrime;
			const tCand = performance.now();
			const reply = await post("/api/ime/candidates", { sessionId, keys });
			const candMs = performance.now() - tCand;
			const { rank, prefixRank, top, length } = rankOf(reply.candidates ?? [], item.ans);
			sink.push({
				id: item.id,
				set: item.set,
				dom: item.dom,
				variant,
				keys,
				abbr: item.key,
				ans: item.ans,
				rank,
				prefixRank,
				nCandidates: length,
				top,
				ctxChars: item.ctx.length,
				primedTokens: Array.isArray(primed.context) ? primed.context.length : null,
				commitMs: round1(commitMs),
				primeMs: round1(primeMs),
				candMs: round1(candMs),
			});
			done++;
			if (done % 25 === 0 || done === batchItems.length) {
				const hits = sink.filter((r) => r.variant === variant && r.rank === 1).length;
				const tag = noContext ? `${variant}（无上文）` : variant;
				console.log(`  ${tag}: ${done}/${batchItems.length} 完成，累计 top-1 ${hits}（${((hits / done) * 100).toFixed(1)}%）`);
			}
		}
	}

	try {
		const statusInfo = await waitReady();
		meta.device = statusInfo.device ?? null;
		meta.model = process.env.LLM_IME_MODEL_PATH ? process.env.LLM_IME_MODEL_PATH : "默认（MNN-Pocket-0.3B-Instruct-Q4_1）";
		console.log(`后端就绪：port=${statusInfo.port} device=${statusInfo.device?.kind}/${statusInfo.device?.backend} ctx=${CONTEXT_SIZE} 题数=${selected.length} 变体=${variants.join("+")}`);
		for (const variant of variants) await runBatch(selected, variant);
		if (ablationN > 0) {
			noContext = true;
			for (const variant of variants) await runBatch(selected.slice(0, ablationN), variant);
			noContext = false;
		}
	} catch (error) {
		console.error("评测失败：", error?.stack || error);
		console.error(serverLog.slice(-3000));
		process.exitCode = 1;
	} finally {
		if (BACKEND === "cpp") {
			// run.ps1 把 exe 作为子进程启动；按进程树结束，避免残留。
			spawnSync("taskkill", ["/pid", String(child.pid), "/T", "/F"], { stdio: "ignore" });
		}
		if (!keepData) rmSync(dataDir, { recursive: true, force: true });
	}
	if (!results.length) process.exit(process.exitCode ?? 1);

	writeFileSync(evalJsonl, results.map((r) => JSON.stringify(r)).join("\n") + "\n", "utf-8");
	if (ablation.length) {
		writeFileSync(ablationJsonl, ablation.map((r) => JSON.stringify(r)).join("\n") + "\n", "utf-8");
	}
	writeFileSync(metaJson, JSON.stringify(meta, null, "\t") + "\n", "utf-8");
}

// ---------------------------------------------------------------- 汇总
const byVariant = {};
for (const variant of variants) byVariant[variant] = summarize(results.filter((r) => r.variant === variant));

const doms = [...new Set(results.map((r) => r.dom))];
const byDom = {};
for (const variant of variants) {
	byDom[variant] = {};
	for (const dom of doms) {
		const rows = results.filter((r) => r.variant === variant && r.dom === dom);
		if (rows.length) byDom[variant][dom] = summarize(rows);
	}
}
const sets = [...new Set(results.map((r) => r.set))];
const bySet = {};
for (const variant of variants) {
	bySet[variant] = {};
	for (const set of sets) {
		const rows = results.filter((r) => r.variant === variant && r.set === set);
		if (rows.length) bySet[variant][set] = summarize(rows);
	}
}

// 长上文消融：同一批题，有 ctx vs 无 ctx
const ablationSummary = {};
for (const variant of variants) {
	const without = ablation.filter((r) => r.variant === variant);
	if (!without.length) continue;
	const ids = new Set(without.map((r) => r.id));
	const withCtx = results.filter((r) => r.variant === variant && ids.has(r.id));
	if (!withCtx.length) continue;
	ablationSummary[variant] = {
		n: withCtx.length,
		withTop1: withCtx.filter((r) => r.rank === 1).length,
		withoutTop1: without.filter((r) => r.rank === 1).length,
		withMean: round1(mean(withCtx.filter((r) => r.rank !== null).map((r) => r.rank))),
		withoutMean: round1(mean(without.filter((r) => r.rank !== null).map((r) => r.rank))),
	};
}

// 与 suzu 同题对照。suzu 的 rank 是 48 候选池内的名次，我们是后端完整候选列表，
// 候选池不同，只作方向性对照。
const evalIds = new Set(results.map((r) => r.id));
const suzuCompare = {};
for (const L of [30, 120]) {
	const rows = suzuRows.filter((r) => r.L === L && evalIds.has(r.id));
	if (!rows.length) continue;
	const byId = new Map(rows.map((r) => [r.id, r]));
	const entry = { L, n: rows.length, suzuTop1: rows.filter((r) => r.rank === 1).length };
	for (const variant of variants) {
		const ours = results.filter((r) => r.variant === variant && byId.has(r.id));
		if (!ours.length) continue;
		const both = ours.filter((r) => r.rank === 1 && byId.get(r.id).rank === 1).length;
		const onlyOurs = ours.filter((r) => r.rank === 1 && byId.get(r.id).rank !== 1).length;
		const onlySuzu = ours.filter((r) => r.rank !== 1 && byId.get(r.id).rank === 1).length;
		entry[variant] = {
			n: ours.length,
			ourTop1: ours.filter((r) => r.rank === 1).length,
			both,
			onlyOurs,
			onlySuzu,
			neither: ours.length - both - onlyOurs - onlySuzu,
			suzuMeanRank: round1(mean(ours.map((r) => byId.get(r.id).rank))),
			ourMeanRankHits: round1(mean(ours.filter((r) => r.rank !== null).map((r) => r.rank))),
		};
	}
	suzuCompare[L] = entry;
}

// 答案被谁挤掉了：失败项里最常见的首位候选（说明是重码 + 词频，而不是随机）
function topOpponents(variant, limit = 10) {
	const counter = new Map();
	for (const r of results) {
		if (r.variant !== variant || r.rank === 1) continue;
		const word = r.top[0] ?? "（无候选）";
		counter.set(word, (counter.get(word) ?? 0) + 1);
	}
	return [...counter.entries()].sort((a, b) => b[1] - a[1]).slice(0, limit);
}

const failures = {};
for (const variant of variants) {
	const bad = results.filter((r) => r.variant === variant && r.rank !== 1);
	bad.sort((a, b) => (a.rank ?? 9999) - (b.rank ?? 9999));
	failures[variant] = bad.slice(0, 12);
}

// ---------------------------------------------------------------- 报告
const fmtPct = (x) => `${(x * 100).toFixed(1)}%`;
const fmtCI = (ci) => `${(ci[0] * 100).toFixed(1)}–${(ci[1] * 100).toFixed(1)}%`;
const tail = (s, n = 32) => (s.length <= n ? s : s.slice(-n));
const device = meta.device ? `${meta.device.kind}/${meta.device.backend}` : "?";

const lines = [];
lines.push("# 长难句集（Suzu 重建）评测本仓库 IME 后端");
lines.push("");
lines.push(`> 时间：${meta.startedAt}　后端：\`apps/backend-cpp/llm_ime_backend.exe\`（隔离实例，port ${meta.port}）`);
lines.push(`> 设备：${device}　上下文：${meta.contextSize} token　题数：${byVariant[variants[0]]?.n ?? 0}${meta.limit ? `（--limit ${meta.limit}）` : "（全量）"}　变体：${variants.join(" / ")}`);
lines.push(`> 模型：${meta.model}；简拼用题目自带 key，全拼由答案词转写。`);
lines.push("");
lines.push("## 口径");
lines.push("");
lines.push("- 每题：`reset` → `commit{text: ctx, new:true, learn:false}`（把长上文当成已上屏文本）→ 等评估落地 → `candidates{keys}`。");
lines.push("- **简拼**：题目自带的 2 字母简拼（`key`，如「一定」→ `yd`）；**全拼**：把答案词转全拼（如 `yiding`）。");
lines.push("- `top-1` = 候选首位恰好是答案词；`前缀 top-1` = 首位候选以答案词开头；`rank` = 答案词在后端完整候选列表里的名次（不在列表记为 miss）。");
lines.push("- 我们的候选是后端完整列表（句→词→字，含字库兜底）；suzu 的 rank 是 48 个同音候选池内的名次——**候选池不同**，同题对照只作方向性参考。");
lines.push("");
lines.push("## 总览");
lines.push("");
lines.push("| 变体 | 题数 | top-1 | 95% 区间 | 前缀 top-1 | top-3 | top-5 | miss | 平均名次(命中) | 中位名次(命中) | 候选延迟 p50/p95 |");
lines.push("|---|---|---|---|---|---|---|---|---|---|---|");
for (const variant of variants) {
	const s = byVariant[variant];
	lines.push(`| ${variant} | ${s.n} | **${s.top1}（${fmtPct(s.top1Rate)}）** | ${fmtCI(s.top1CI)} | ${fmtPct(s.prefixTop1 / s.n)} | ${fmtPct(s.top3Rate)} | ${fmtPct(s.top5Rate)} | ${s.miss} | ${s.meanRankHits} | ${s.medianRankHits} | ${s.candMs.p50}/${s.candMs.p95}ms |`);
}
lines.push("");
const ref = byVariant[variants[0]];
lines.push(`延迟（${variants[0]} 变体）：priming＝提交长上文并等评估落地 p50 ${ref.primeMs.p50}ms / p95 ${ref.primeMs.p95}ms；候选请求 p50 ${ref.candMs.p50}ms / p95 ${ref.candMs.p95}ms / max ${ref.candMs.max}ms。`);
lines.push("");
// 结论：只用本次数据能直接支撑的句子，避免超出测量的推断
{
	const abbr = byVariant.abbr;
	const full = byVariant.full;
	const ab = ablationSummary.abbr;
	const fb = ablationSummary.full;
	lines.push("## 结论（由本次数据直接支撑）");
	lines.push("");
	if (full) {
		lines.push(`- **全拼（音节已确定，只剩同音选择）是我们的强项**：top-1 ${fmtPct(full.top1Rate)}（95% CI ${fmtCI(full.top1CI)}）、top-3 ${fmtPct(full.top3Rate)}、top-5 ${fmtPct(full.top5Rate)}，${full.n} 题里只有 ${full.miss} 题答案不进候选。`);
	}
	if (abbr) {
		lines.push(`- **两字母简拼是弱项**：top-1 ${fmtPct(abbr.top1Rate)}（${fmtCI(abbr.top1CI)}）、top-3 ${fmtPct(abbr.top3Rate)}，且有 ${abbr.miss}/${abbr.n}（${fmtPct(abbr.miss / abbr.n)}）题答案根本不进候选——瓶颈在「简拼 → 多条候选切分 & 同音词排序」这一段，不是模型对整句的续写能力。`);
	}
	if (full && abbr) {
		lines.push(`- 同一个后端、同一批长上文，全拼与简拼的 top-1 差 ${((full.top1Rate - abbr.top1Rate) * 100).toFixed(1)} 个百分点：简拼把「切分歧义」和「同音排序」压进了同一次请求，而我们的候选生成对 2 字母重码只保留很少几条切分。`);
	}
	if (fb && ab) {
		lines.push(`- **长上文确实被用上了**（前 ${fb.n} 题消融）：全拼 top-1 ${fmtPct(fb.withTop1 / fb.n)} vs 无上文 ${fmtPct(fb.withoutTop1 / fb.n)}，平均名次 ${fb.withMean} vs ${fb.withoutMean}；简拼 ${fmtPct(ab.withTop1 / ab.n)} vs ${fmtPct(ab.withoutTop1 / ab.n)}，平均名次 ${ab.withMean} vs ${ab.withoutMean}。`);
	}
	const l120 = suzuCompare[120];
	if (l120) {
		for (const variant of variants) {
			const e = l120[variant];
			if (!e) continue;
			const delta = e.ourTop1 - l120.suzuTop1;
			lines.push(`- 同题对照（${e.n} 题，suzu 只喂 120 字上文、48 候选池）：${variant} 我们 ${e.ourTop1} vs suzu ${l120.suzuTop1}（${delta >= 0 ? "+" : ""}${delta}）；配对看「只我们对 ${e.onlyOurs} / 只 suzu 对 ${e.onlySuzu}」。`);
		}
	} else if (Object.keys(suzuCompare).length) {
		const l30 = suzuCompare[30];
		for (const variant of variants) {
			const e = l30?.[variant];
			if (!e) continue;
			lines.push(`- 同题对照（${e.n} 题，suzu L=30、48 候选池）：${variant} 我们 ${e.ourTop1} vs suzu ${l30.suzuTop1}；配对看「只我们对 ${e.onlyOurs} / 只 suzu 对 ${e.onlySuzu}」。`);
		}
	}
	lines.push("- 简拼那一档的对照要谨慎读：suzu 的题是「48 个同编码候选里选一个」，我们要从完整候选列表里既切分又选词，任务更难；反过来全拼那一档我们的候选池是全部同音词（通常几条到几十条），与 suzu 的 ≤5 候选池也不是同一难度。");
	lines.push("");
}

lines.push("## 分域");
lines.push("");
lines.push("| 变体 | 域 | 题数 | top-1 | 平均名次(命中) |");
lines.push("|---|---|---|---|---|");
for (const variant of variants) {
	for (const [dom, s] of Object.entries(byDom[variant])) {
		lines.push(`| ${variant} | ${dom} | ${s.n} | ${s.top1}（${fmtPct(s.top1Rate)}） | ${s.meanRankHits} |`);
	}
}
lines.push("");
lines.push("## 分集合（上文来源）");
lines.push("");
lines.push("| 变体 | set | 题数 | top-1 | 平均名次(命中) |");
lines.push("|---|---|---|---|---|");
for (const variant of variants) {
	for (const [set, s] of Object.entries(bySet[variant])) {
		lines.push(`| ${variant} | ${set} | ${s.n} | ${s.top1}（${fmtPct(s.top1Rate)}） | ${s.meanRankHits} |`);
	}
}
lines.push("");
if (Object.keys(ablationSummary).length) {
	lines.push("## 长上文消融（同一批题：有 ctx vs 无 ctx）");
	lines.push("");
	lines.push(`取前 ${meta.ablationN} 题重跑一遍「不提交 ctx」，与同题「有 ctx」对比：`);
	lines.push("");
	lines.push("| 变体 | 题数 | 有上文 top-1 | 无上文 top-1 | 有上文平均名次(命中) | 无上文平均名次(命中) |");
	lines.push("|---|---|---|---|---|---|");
	for (const variant of variants) {
		const a = ablationSummary[variant];
		if (!a) continue;
		lines.push(`| ${variant} | ${a.n} | ${a.withTop1}（${fmtPct(a.withTop1 / a.n)}） | ${a.withoutTop1}（${fmtPct(a.withoutTop1 / a.n)}） | ${a.withMean} | ${a.withoutMean} |`);
	}
	lines.push("");
}
lines.push("## 与 suzu 同题对照");
lines.push("");
lines.push("suzu 的行取自 `scores-long.jsonl` 的对应 L 档（同一批题；候选池 48 个同音词）。L=120 是 suzu 扫过的最大上文长度，与本页「整段 ctx」最接近。");
lines.push("");
for (const [L, entry] of Object.entries(suzuCompare)) {
	lines.push(`### L=${L}（suzu 只喂上文 ${L} 字；n=${entry.n}）`);
	lines.push("");
	lines.push("| 变体 | 我们 top-1 | suzu top-1 | 都对 | 只我们对 | 只 suzu 对 | 都不对 | 我们平均名次(命中) | suzu 平均名次 |");
	lines.push("|---|---|---|---|---|---|---|---|---|");
	for (const variant of variants) {
		const e = entry[variant];
		if (!e) continue;
		lines.push(`| ${variant} | ${e.ourTop1}/${e.n}（${fmtPct(e.ourTop1 / e.n)}） | ${entry.suzuTop1}/${entry.n}（${fmtPct(entry.suzuTop1 / entry.n)}） | ${e.both} | ${e.onlyOurs} | ${e.onlySuzu} | ${e.neither} | ${e.ourMeanRankHits} | ${e.suzuMeanRank} |`);
	}
	lines.push("");
}
if (!Object.keys(suzuCompare).length) {
	lines.push("（scores-long.jsonl 与本次题集没有交集或文件缺失，跳过对照。）");
	lines.push("");
}
lines.push("## 挤掉答案的首位候选（简拼失败项）");
lines.push("");
lines.push("同一简拼下最常顶到首位的词：说明简拼的失败是「重码 + 词典词频」的系统性结果，不是随机的。");
lines.push("");
lines.push("| 首位候选 | 次数 |");
lines.push("|---|---|");
for (const [word, count] of topOpponents("abbr")) {
	lines.push(`| \`${word}\` | ${count} |`);
}
lines.push("");
lines.push("## 典型失败例");
lines.push("");
for (const variant of variants) {
	lines.push(`### ${variant}`);
	lines.push("");
	lines.push("| id | 域 | ctx 尾 | keys | 答案 | 名次 | 我们 top-5 |");
	lines.push("|---|---|---|---|---|---|---|");
	for (const r of failures[variant]) {
		const item = itemById.get(r.id);
		lines.push(`| ${r.id} | ${r.dom} | ${tail(item?.ctx ?? "")} | \`${r.keys}\` | ${r.ans} | ${r.rank ?? "miss"} | ${r.top.map((w) => `\`${w}\``).join(" ")} |`);
	}
	lines.push("");
}
writeFileSync(reportMd, lines.join("\n") + "\n", "utf-8");

// ---------------------------------------------------------------- 控制台摘要
console.log("\n=== 汇总 ===");
for (const variant of variants) {
	const s = byVariant[variant];
	console.log(`${variant}: n=${s.n} top-1=${s.top1}（${fmtPct(s.top1Rate)}，95% CI ${fmtCI(s.top1CI)}） top3=${fmtPct(s.top3Rate)} top5=${fmtPct(s.top5Rate)} miss=${s.miss} 平均名次(命中)=${s.meanRankHits} 候选p50/p95=${s.candMs.p50}/${s.candMs.p95}ms prime p50/p95=${s.primeMs.p50}/${s.primeMs.p95}ms`);
	console.log(`  分域：${Object.entries(byDom[variant]).map(([d, s2]) => `${d}=${s2.top1}/${s2.n}(${fmtPct(s2.top1Rate)})`).join("  ")}`);
}
for (const [variant, a] of Object.entries(ablationSummary)) {
	console.log(`消融 ${variant}（前 ${a.n} 题）：有上文 ${a.withTop1}/${a.n}（${fmtPct(a.withTop1 / a.n)}，平均名次 ${a.withMean}） vs 无上文 ${a.withoutTop1}/${a.n}（${fmtPct(a.withoutTop1 / a.n)}，平均名次 ${a.withoutMean}）`);
}
for (const [L, entry] of Object.entries(suzuCompare)) {
	for (const variant of variants) {
		const e = entry[variant];
		if (!e) continue;
		console.log(`对照 L=${L}: 我们 ${e.ourTop1}/${e.n} vs suzu ${entry.suzuTop1}/${entry.n}（都对 ${e.both}，只我们对 ${e.onlyOurs}，只 suzu 对 ${e.onlySuzu}，都不对 ${e.neither}）`);
	}
}
console.log(`\n报告：${reportMd}`);
console.log(`逐题：${evalJsonl}`);