#!/usr/bin/env node
// 生成 macOS 打包用的规范静态词库 ms_dict.tsv（仅写入外部暂存目录，不改动仓库内 apps/server/assets）。
// 来源：已提交的 apps/server/assets/dict/word_freq.tsv（语料词频 + 词表）。
// 规则：与 scripts/gen-dict.mjs 保持相同的 norm / isPy / STD_READINGS / toSimp 逻辑。
// 用法：node scripts/mac/gen-dict-mac.mjs <staged_dict_dir>
import { mkdirSync, readFileSync, renameSync, writeFileSync } from "node:fs";
import path from "node:path";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";

const require = createRequire(new URL("../../apps/server/package.json", import.meta.url));
const { pinyin } = require("pinyin-pro");
const OpenCC = require("opencc-js");
const toSimp = OpenCC.Converter({ from: "tw", to: "cn" });

const repoRoot = path.resolve(fileURLToPath(new URL("../..", import.meta.url)));
const assetsDir = path.resolve(repoRoot, "apps/server/assets");
const dictSrcDir = path.join(assetsDir, "dict");
const wordFreqPath = path.join(dictSrcDir, "word_freq.tsv");

const rawOutDir = process.argv[2];
if (!rawOutDir || !rawOutDir.trim()) {
  console.error("usage: node scripts/mac/gen-dict-mac.mjs <staged_dict_dir>");
  process.exit(1);
}

const outDir = path.resolve(process.cwd(), rawOutDir);
const relToAssets = path.relative(assetsDir, outDir);
if (relToAssets === "" || (!relToAssets.startsWith("..") && !path.isAbsolute(relToAssets))) {
  console.error(
    `refusing to write ms_dict.tsv inside tracked apps/server/assets: ${outDir}`,
  );
  process.exit(1);
}

const norm = (s) => {
  if (s === "ng" || s === "n") return "en";
  if (s === "hng") return "heng";
  if (s === "rua") return "ruo";
  if (s === "m") return "mou";
  return s.replaceAll("ü", "v").replaceAll("ê", "e");
};
const isPy = (s) => /^[a-z]+$/.test(s);

const STD_READINGS = {
  嗯: ["en"], 唔: ["wu"], 哼: ["heng"],
  呣: ["mou"], 呒: ["mou"], 嘸: ["mou"],
  挼: ["ruo"], 育: ["yu"],
  哟: ["yo"], 唷: ["yo"], 喲: ["yo"],
  欻: ["chua", "xu"], 歘: ["chua", "xu"],
  剋: ["kei", "ke"], 尅: ["kei", "ke"],
  咯: ["lo", "ge", "ka", "luo"],
};

const cpLen = (s) => [...s].length;

const seen = new Set();
const words = [];
const wordFreq = new Map();

for (const line of readFileSync(wordFreqPath, "utf-8").split("\n")) {
  if (!line || line.startsWith("#")) continue;
  const [rawWord, freqText] = line.split("\t");
  if (!rawWord) continue;
  const w = toSimp(rawWord.trim());
  if (!w || !/^\p{Script=Han}+$/u.test(w)) continue;
  const freq = Number(freqText);
  if (Number.isFinite(freq) && freq > 0) {
    const prev = wordFreq.get(w) ?? 0;
    if (freq > prev) wordFreq.set(w, freq);
  }
  if (!seen.has(w)) {
    seen.add(w);
    words.push(w);
  }
}

const charFreq = new Map();
for (const w of words) {
  for (const ch of new Set(w)) {
    charFreq.set(ch, (charFreq.get(ch) ?? 0) + 1);
  }
}

// 8105.dict.yaml 分读音权重：用于按比例缩放多音字不同读音的单字语料词频。
const py8105Path = path.join(assetsDir, "pinyin/8105.dict.yaml");
const py8105Weights = new Map();
const py8105Max = new Map();
for (const rawLine of readFileSync(py8105Path, "utf-8").split("\n")) {
  const line = rawLine.trim();
  if (!line || line.startsWith("#")) continue;
  const parts = line.split("\t");
  if (parts.length < 2) continue;
  const ch = parts[0].trim();
  const py = norm(parts[1].trim());
  if (cpLen(ch) !== 1 || !isPy(py)) continue;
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
let nWords = 0;
for (const w of words) {
  if (cpLen(w) < 2) continue;
  const py = pinyin(w, { toneType: "none", type: "array" }).map(norm);
  if (!py.every(isPy)) continue;
  rows.push(`${w}\t${py.join(" ")}\t${wordFreq.get(w) ?? 0}`);
  nWords++;
}

const msSingles = new Set(words.filter((w) => cpLen(w) === 1));
const chars = [];
for (let cp = 0x4e00; cp <= 0x9fff; cp++) {
  const ch = String.fromCodePoint(cp);
  const readings =
    STD_READINGS[ch] ??
    pinyin(ch, { toneType: "none", multiple: true, type: "array" })
      .map(norm)
      .filter(isPy);
  if (!readings.length) continue;
  const score = (charFreq.get(ch) ?? 0) * 2 + (msSingles.has(ch) ? 1 : 0);
  chars.push([score, cp, ch, readings]);
}
for (const w of msSingles) {
  const cp = w.codePointAt(0);
  if (cp <= 0x9fff) continue;
  const readings =
    STD_READINGS[w] ??
    pinyin(w, { toneType: "none", multiple: true, type: "array" })
      .map(norm)
      .filter(isPy);
  if (!readings.length) continue;
  const score = (charFreq.get(w) ?? 0) * 2 + 1;
  chars.push([score, cp, w, readings]);
}
chars.sort((a, b) => b[0] - a[0] || a[1] - b[1]);

let nChars = 0;
for (const [, , ch, readings] of chars) {
  for (const py of new Set(readings)) {
    rows.push(`${ch}\t${py}\t${singleCharFreq(ch, py)}`);
  }
  nChars++;
}

const header = [
  "# llm-ime static dictionary (macOS staged build from committed word_freq.tsv + pinyin-pro)",
  "# columns: word <TAB> pinyin (space-separated syllables, v convention: ü->v) <TAB> corpus frequency (0 = unknown)",
  "# frequency: apps/server/assets/dict/word_freq.tsv (webdict CC BY-SA 3.0 + jieba MIT) + 8105.dict.yaml per-reading polyphone scaling",
  "# regenerate: node scripts/mac/gen-dict-mac.mjs <staged_dict_dir>",
];

const totalLines = header.length + rows.length;
if (totalLines <= 200000) {
  console.error(`generated ms_dict.tsv too small: ${totalLines} lines (expected > 200000)`);
  process.exit(1);
}

mkdirSync(outDir, { recursive: true });
const outPath = path.join(outDir, "ms_dict.tsv");
const tmpPath = `${outPath}.tmp`;
writeFileSync(tmpPath, `${header.join("\n")}\n${rows.join("\n")}\n`, "utf-8");
renameSync(tmpPath, outPath);
console.log(`wrote ${nWords} words + ${nChars} chars (${totalLines} lines) to ${outPath}`);
