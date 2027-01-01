// 从微软拼音词表生成规范静态词库 ms_dict.tsv。
// 来源：ms_words.txt（用户词典 UDL+IH，extract-ms-dict.mjs）优先，
//       ms_lex_words.txt（系统通用词 AP + 专业词典 DM/HAP，extract-ms-lex.mjs）。
// 词频：word_freq.tsv（webdict 网络语料为主，jieba 补齐）。字频只反映“这个字常见”，
//       区分不开同音词——「反野」曾压过「翻页」、「时线」压过「实现」；真实词频才分得开
//       （翻页 1294 / 反野 无，实现 66.9 万 / 时线 无）。
// 格式：词 <TAB> 拼音（空格分隔音节，v 约定 ü→v）<TAB> 语料词频（0 表示未知）。
//   多字词/单字都写语料词频，整句 DP 按 unigram 代价切分（见 apps/server/runtime/dict.ts）。
// 用法：node scripts/gen-dict.mjs [输出目录]
import { readFileSync, writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import path from "node:path";
import { createRequire } from "node:module";
const require = createRequire(new URL("../apps/server/package.json", import.meta.url));
const { pinyin } = require("pinyin-pro");
const OpenCC = require("opencc-js");
const toSimp = OpenCC.Converter({ from: "tw", to: "cn" });

const dictDir = fileURLToPath(new URL("../apps/server/assets/dict", import.meta.url));
const outDir = process.argv[2] || dictDir;
const sources = [path.join(dictDir, "ms_words.txt"), path.join(dictDir, "ms_lex_words.txt")];

const norm = (s) => {
	// 异读/方言音归一到字典标准音：嗯 ng→en（输入约定），哼 hng→heng，
	// 挼 rua→ruo（ruó 标准，rua 方言），呣 m→mou（móu 标准）。
	if (s === "ng" || s === "n") return "en";
	if (s === "hng") return "heng";
	if (s === "rua") return "ruo";
	if (s === "m") return "mou";
	return s.replaceAll("ü", "v").replaceAll("ê", "e");
};
const isPy = (s) => /^[a-z]+$/.test(s);

// 特殊字的标准读音（据《现代汉语词典》/汉典），覆盖 pinyin-pro 的非标准输出。
// 嗯：字典标准 ng，en 为通行输入约定；育：yù（pinyin-pro 误给 yo）。
const STD_READINGS = {
	嗯: ["en"], 唔: ["wu"], 哼: ["heng"],
	呣: ["mou"], 呒: ["mou"], 嘸: ["mou"],
	挼: ["ruo"], 育: ["yu"],
	哟: ["yo"], 唷: ["yo"], 喲: ["yo"],
	欻: ["chua", "xu"], 歘: ["chua", "xu"],
	剋: ["kei", "ke"], 尅: ["kei", "ke"],
	咯: ["lo", "ge", "ka", "luo"],
};

const seen = new Set();
const words = [];
for (const src of sources) {
	let text = "";
	try {
		text = readFileSync(src, "utf-8");
	} catch {
		continue;
	}
	for (const line of text.split("\n")) {
		const w = toSimp(line.trim());
		if (!w || !/^\p{Script=Han}+$/u.test(w) || seen.has(w)) continue;
		seen.add(w);
		words.push(w);
	}
}

// 字频：统计每个字在词库中出现的词数，只用于单字候选的排列顺序（不是语料词频）。
const charFreq = new Map();
for (const w of words) {
	for (const ch of new Set(w)) charFreq.set(ch, (charFreq.get(ch) ?? 0) + 1);
}

// 语料词频（word_freq.tsv）：webdict 网络语料计数为主，jieba 词频补齐。
// 缺失的词（多为专业词/命名实体）写 0，运行时按 UNKNOWN_FREQ 的伪词频处理。
const wordFreq = new Map();
for (const line of readFileSync(path.join(dictDir, "word_freq.tsv"), "utf-8").split("\n")) {
	if (!line || line.startsWith("#")) continue;
	const [word, freqText] = line.split("\t");
	const freq = Number(freqText);
	if (word && Number.isFinite(freq) && freq > 0) wordFreq.set(word.trim(), freq);
}

// 8105.dict.yaml 分读音权重：用于按比例缩放多音字不同读音的单字语料词频。
// 主读音保持 word_freq.tsv 原值；次读音按 round(freq * (w / maxW)) 缩放（最低 1）；
// 字在 8105 中存在但该读音未收录时（如 属 zhu、助 chu、不 fou、说 yue），降权为 1。
const py8105Path = fileURLToPath(new URL("../apps/server/assets/pinyin/8105.dict.yaml", import.meta.url));
const py8105Weights = new Map();
const py8105Max = new Map();
for (const rawLine of readFileSync(py8105Path, "utf-8").split("\n")) {
	const line = rawLine.trim();
	if (!line || line.startsWith("#")) continue;
	const parts = line.split("\t");
	if (parts.length < 2) continue;
	const ch = parts[0].trim();
	const py = norm(parts[1].trim());
	if ([...ch].length !== 1 || !isPy(py)) continue;
	const parsed = parts.length >= 3 ? Number(parts[2].trim()) : 0;
	const weight = Number.isFinite(parsed) && parsed > 0 ? parsed : 0;
	let readingMap = py8105Weights.get(ch);
	if (!readingMap) {
		readingMap = new Map();
		py8105Weights.set(ch, readingMap);
	}
	const prev = readingMap.get(py) ?? 0;
	if (!readingMap.has(py) || weight > prev) {
		readingMap.set(py, weight);
	}
	const prevMax = py8105Max.get(ch) ?? 0;
	if (weight > prevMax) {
		py8105Max.set(ch, weight);
	}
}

const singleCharFreq = (ch, py) => {
	const baseFreq = wordFreq.get(ch) ?? 0;
	if (baseFreq <= 0) return 0;
	const readingMap = py8105Weights.get(ch);
	if (!readingMap) return baseFreq;
	if (!readingMap.has(py)) return 1;
	const maxW = py8105Max.get(ch) ?? 0;
	if (maxW <= 0) return baseFreq;
	const w = readingMap.get(py) ?? 0;
	if (w >= maxW) return baseFreq;
	return Math.max(1, Math.round(baseFreq * (w / maxW)));
};

const rows = [];
const cpLen = (s) => [...s].length; // 按码点计长：astral 字（代理对）算 1 个字，真正区分单字与词
// 多字词（≥2 码点）：第三列写语料词频。整句 DP 用 -log10(词频) 做代价，
// 词频才区分得开同音词（翻页 1294 / 反野 0、实现 66.9 万 / 时线 0）。
let nWords = 0;
for (const w of words) {
	const n = cpLen(w);
	if (n < 2) continue; // 单字（含 astral 扩展字）走下面的单字表
	const py = pinyin(w, { toneType: "none", type: "array" }).map(norm);
	if (!py.every(isPy)) continue;
	rows.push(`${w}\t${py.join(" ")}\t${wordFreq.get(w) ?? 0}`);
	nWords++;
}

// 单字：按字频排序（输入历史单字加权），多音字按 8105.dict.yaml 分读音比例缩放权重。
const msSingles = new Set(words.filter((w) => cpLen(w) === 1));
const chars = [];
for (let cp = 0x4e00; cp <= 0x9fff; cp++) {
	const ch = String.fromCodePoint(cp);
	const readings = STD_READINGS[ch] ?? pinyin(ch, { toneType: "none", multiple: true, type: "array" }).map(norm).filter(isPy);
	if (!readings.length) continue;
	const score = (charFreq.get(ch) ?? 0) * 2 + (msSingles.has(ch) ? 1 : 0);
	chars.push([score, cp, ch, readings]);
}
// astral 扩展区单字（词库中出现过的）也作单字兜底，权重 1，字频低自然排后。
for (const w of msSingles) {
	const cp = w.codePointAt(0);
	if (cp <= 0x9fff) continue; // BMP 已在上表覆盖
	const readings = STD_READINGS[w] ?? pinyin(w, { toneType: "none", multiple: true, type: "array" }).map(norm).filter(isPy);
	if (!readings.length) continue;
	const score = (charFreq.get(w) ?? 0) * 2 + 1;
	chars.push([score, cp, w, readings]);
}
chars.sort((a, b) => b[0] - a[0] || a[1] - b[1]);
let nChars = 0;
for (const [, , ch, readings] of chars) {
	for (const py of new Set(readings)) rows.push(`${ch}\t${py}\t${singleCharFreq(ch, py)}`);
	nChars++;
}

const header = [
	"# llm-ime static dictionary — Microsoft Pinyin user dict (UDL+IH) + system lex (AP general, DM/HAP professional) + pinyin-pro",
	"# columns: word <TAB> pinyin (space-separated syllables, v convention: ü->v) <TAB> corpus frequency (0 = unknown)",
	"# frequency: apps/server/assets/dict/word_freq.tsv (webdict CC BY-SA 3.0 + jieba MIT) + 8105.dict.yaml per-reading polyphone scaling",
	"# the runtime segments with a unigram cost model, see apps/server/runtime/dict.ts",
	"# regenerate: node scripts/extract-ms-dict.mjs && node scripts/extract-ms-lex.mjs && node scripts/gen-dict.mjs",
];
writeFileSync(path.join(outDir, "ms_dict.tsv"), header.join("\n") + "\n" + rows.join("\n") + "\n", "utf-8");
console.log(`wrote ${nWords} words + ${nChars} chars (${rows.length} entries) to ${path.join(outDir, "ms_dict.tsv")}`);
