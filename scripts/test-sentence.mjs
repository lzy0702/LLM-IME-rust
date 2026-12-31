// 长句/整段测试：生成中文文本 -> 转拼音 -> 送后端整句预测 -> 模拟选字。
// 用独立的 bench 会话，并以 learn:false 提交：只推进上下文，不把测试句学成真实用户词
// （以前走 /api/commit 把整段测试句写进了 user-words.json）。
// 用法: node scripts/test-sentence.mjs [port]
import { createRequire } from "node:module";
const require = createRequire(new URL("../apps/server/package.json", import.meta.url));
const { pinyin } = require("pinyin-pro");

const PORT = process.argv[2] || "40001";
const BASE = `http://127.0.0.1:${PORT}`;
const SESSION_ID = process.env.LLM_IME_BENCH_SESSION || "bench-sentence";

const SENTENCES = [
	"当前输入法的候选词应当符合现代汉语习惯",
	"他长长的头发重新长出来了",
	"银行行长走在人行道上",
	"这个重量很重要需要重新测量",
	"他得了一个得奖的作品跑得很快",
	"我们都喜欢首都北京",
	"今天天气很好我们一起去公园散步吧",
	"人工智能正在改变我们的生活方式和工作方式",
	"请你把这段文字准确地转换成拼音再转换回来",
	"春华秋实岁月如梭我们要珍惜时间努力学习",
];

async function post(path, body) {
	const r = await fetch(`${BASE}${path}`, {
		method: "POST",
		headers: { "Content-Type": "application/json" },
		body: JSON.stringify(body),
		signal: AbortSignal.timeout(60000),
	});
	return r.json();
}

async function candidates(keys) {
	const t0 = performance.now();
	const d = await post("/api/ime/candidates", { sessionId: SESSION_ID, keys });
	return { ms: +(performance.now() - t0).toFixed(0), cands: d.candidates || [] };
}
async function commit(text) {
	await post("/api/ime/commit", { sessionId: SESSION_ID, text, new: true, learn: false });
}

await post("/api/ime/session", { sessionId: SESSION_ID });

let top1 = 0, in9 = 0;
for (const text of SENTENCES) {
	const keys = pinyin(text, { toneType: "none", type: "array" }).join("");
	const { ms, cands } = await candidates(keys);
	const words = cands.map((c) => c.word);
	const isTop1 = words[0] === text;
	const isIn9 = words.slice(0, 9).includes(text);
	if (isTop1) top1++;
	if (isIn9) in9++;
	// 模拟选字：提交目标整句（learn:false，不污染用户词库）
	await commit(text);
	console.log(`[${isTop1 ? "TOP1" : isIn9 ? "in9" : "MISS"}] ${ms}ms ${text}`);
	console.log(`   keys=${keys}`);
	console.log(`   top=${words.slice(0, 3).join(" | ")}`);
}
console.log(`\nSUMMARY top1=${top1}/${SENTENCES.length} in9=${in9}/${SENTENCES.length}`);