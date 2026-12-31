// 满上下文逐键延迟探针：填到接近上限后连续请求候选，打印每次耗时与服务端日志里的
// 截断/重建/GC 标记，用于定位 p95 尖峰来源。
// 用法: node scripts/probe-latency.mjs --external [--port 40040] [--keys jintiantianqi]
//        [--requests 40] [--fill 3800] [--model qwen|mnn]
// 只支持 --external：探针自己不再拉起后端，必须连一个已在运行的实例（C++ 后端由
// scripts/energy-hwinfo/measure-latency.ps1 启动后再调用本脚本）。
import path from "node:path";
import { fileURLToPath } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const repoRoot = path.resolve(__dirname, "..");
const args = process.argv.slice(2);
const argVal = (n, d) => { const i = args.indexOf(n); return i >= 0 && args[i + 1] ? args[i + 1] : d; };
const PORT = Number(argVal("--port", "40040"));
const keys = argVal("--keys", "jintiantianqi");
const requests = Number(argVal("--requests", "40"));
const fillTo = Number(argVal("--fill", "3800"));
const which = argVal("--model", "qwen");
const base = `http://127.0.0.1:${PORT}`;
const external = args.includes("--external");
if (!external) {
	console.error("probe-latency.mjs only supports --external: start a backend yourself and pass --port.");
	process.exit(2);
}
const lines = [];
const FILL = "人工智能正在改变我们的生活方式和工作方式。今天天气很好，我们一起去公园散步吧。银行行长走在人行道上，当前输入法的候选词应当符合现代汉语习惯。请你把这段文字准确地转换成拼音再转换回来。春华秋实，岁月如梭，我们要珍惜时间，努力学习。";
const commitRequests = Number(argVal("--commit-requests", "20"));
const post = async (url, body) => (await fetch(base + url, { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(body), signal: AbortSignal.timeout(600000) })).json();
const status = async () => (await fetch(`${base}/api/status`, { signal: AbortSignal.timeout(120000) })).json();
try {
	for (let i = 0; i < 400; i++) {
		try { if ((await fetch(`${base}/api/status`, { signal: AbortSignal.timeout(3000) })).ok) break; } catch {}
		await new Promise((r) => setTimeout(r, 300));
	}
	let tokens = 0;
	const chunk = FILL.repeat(6);
	// Cap iterations and stop on plateau: the backend trims context near its limit (e.g. C++
	// trims at ~90% of ctx), so a fillTo above the trim point would otherwise loop forever.
	let prev = -1, plateau = 0;
	for (let i = 0; i < 80 && tokens < fillTo; i++) {
		await post("/api/learntext", { text: chunk });
		tokens = (await status()).contextTokenCount;
		if (tokens === 0) break;
		if (tokens === prev) { if (++plateau >= 3) break; } else { plateau = 0; }
		prev = tokens;
	}
	console.log(`filled tokens=${tokens}`);
	lines.length = 0;
	const times = [];
	let first = "";
	for (let i = 0; i < requests; i++) {
		const t0 = performance.now();
		const reply = await post("/api/ime/candidates", { sessionId: "web-default", keys });
		const dt = performance.now() - t0;
		times.push(dt);
		if (!first) first = reply.candidates?.[0]?.word ?? "";
		if (dt > 150) console.log(`  #${i} slow ${dt.toFixed(0)}ms cands=${reply.candidates?.length}`);
		await new Promise((r) => setTimeout(r, 30));
	}
	const sorted = [...times].sort((a, b) => a - b);
	const q = (p) => sorted[Math.min(sorted.length - 1, Math.floor(p / 100 * sorted.length))].toFixed(1);
	console.log(`${which} keys=${keys} n=${requests} first=${JSON.stringify(first)} avg=${(times.reduce((a, b) => a + b, 0) / times.length).toFixed(1)} p50=${q(50)} p95=${q(95)} p99=${q(99)} max=${sorted.at(-1).toFixed(1)}`);
	const cTimes = [];
	for (let i = 0; i < commitRequests; i++) {
		const t0 = performance.now();
		await post("/api/ime/commit", { sessionId: "web-default", text: "你", new: true });
		cTimes.push(performance.now() - t0);
		await new Promise((r) => setTimeout(r, 20));
	}
	const cSorted = [...cTimes].sort((a, b) => a - b);
	const cq = (p) => cSorted[Math.min(cSorted.length - 1, Math.floor(p / 100 * cSorted.length))].toFixed(1);
	console.log(`${which} commit n=${commitRequests} avg=${(cTimes.reduce((a, b) => a + b, 0) / cTimes.length).toFixed(1)} p50=${cq(50)} p95=${cq(95)} p99=${cq(99)}`);
	console.log("--- server log (tail) ---");
	for (const l of lines.filter((l) => /截断|重建|优化上下文|缓存|error|Error|warn|trace|恢复|warmup|加载完成/.test(l)).slice(-200)) console.log(l);
	const after = await status();
	console.log("tokens after:", after.contextTokenCount);
} catch (e) {
	console.error("FAILED", e?.stack || e);
	console.error(lines.slice(-2000).join("\n"));
	process.exitCode = 1;
}