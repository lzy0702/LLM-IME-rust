// 从微软拼音系统词库提取词条（C:\Windows\InputMethod\CHS）：
//   ChsWubiNew.lex       —— imscwubi 格式，通用汉语词库（约 52 万词，主力来源）
//   ChsPinyinAP.lex      —— mschxudp 格式，通用词典
//   ChsPinyinDM01..49.lex / ChsPinyinHAP.lex —— IMDX 格式，专业词典
// 输出纯文本词表（每行一词）。拼音由 gen-dict.mjs 用 pinyin-pro 补注。
// 用法：node scripts/extract-ms-lex.mjs [CHS目录] [输出词表]
import { readFileSync, writeFileSync, readdirSync, mkdirSync } from "node:fs";
import { fileURLToPath } from "node:url";
import path from "node:path";

const chsDir = process.argv[2] || "C:/Windows/InputMethod/CHS";
const out = process.argv[3] || fileURLToPath(new URL("../apps/server/assets/dict/ms_lex_words.txt", import.meta.url));

const isHan = (s) => /^\p{Script=Han}+$/u.test(s);

// 读 UTF-16LE 字符串直到 0x0000（偶数对齐）
function utf16z(buf, off) {
	let e = off;
	while (e + 1 < buf.length && buf.readUInt16LE(e) !== 0) e += 2;
	return buf.toString("utf16le", off, e);
}

// mschxudp：头部 +0x14 词数据起点，+0x1c 词数；0x40 起为累计偏移表（uint32）。
// 词条：+2 uint16 为词在记录内的偏移，词为 UTF-16LE 以 00 00 结束。
function parseMschxudp(buf) {
	if (buf.length < 0x44 || buf.toString("latin1", 0, 8) !== "mschxudp") return null;
	const base = buf.readUInt32LE(0x14);
	const count = buf.readUInt32LE(0x1c);
	const words = [];
	for (let i = 0; i < count; i++) {
		const o = buf.readUInt32LE(0x40 + 4 * i);
		const rec = base + o;
		if (rec + 4 > buf.length) break;
		const woff = buf.readUInt16LE(rec + 2);
		const w = utf16z(buf, rec + woff);
		if (isHan(w)) words.push(w);
	}
	return words;
}

// IMDX：词条记录 `00 00 00 [0x40|字数] [UTF-16LE 词]`，字数 = 标志低 4 位。
function parseIMDX(buf) {
	if (buf.length < 0x100 || buf.toString("latin1", 0, 4) !== "IMDX") return null;
	const words = [];
	for (let off = 3; off + 1 < buf.length; off++) {
		if (buf[off - 3] !== 0 || buf[off - 2] !== 0 || buf[off - 1] !== 0) continue;
		const flag = buf[off];
		if ((flag & 0xf0) !== 0x40) continue;
		const len = flag & 0x0f;
		if (len < 1 || off + 1 + len * 2 > buf.length) continue;
		const w = buf.toString("utf16le", off + 1, off + 1 + len * 2);
		if (isHan(w)) {
			words.push(w);
			off += len * 2;
		}
	}
	return words;
}

// imscwubi（ChsWubiNew.lex）：通用汉语词库，词条为 UTF-16LE 词紧跟 00 00，
// 其后是五笔码（忽略）。按「汉字串 + 00 00」扫描提取词。
function parseImscWubi(buf) {
	if (buf.length < 0x40 || buf.toString("latin1", 0, 8) !== "imscwubi") return null;
	const words = [];
	let i = 0;
	while (i < buf.length - 1) {
		const cp = buf.readUInt16LE(i);
		if (cp >= 0x4e00 && cp <= 0x9fff) {
			let j = i;
			while (j < buf.length - 1) {
				const c = buf.readUInt16LE(j);
				if (c >= 0x4e00 && c <= 0x9fff) j += 2;
				else break;
			}
			if (j + 2 <= buf.length && buf[j] === 0 && buf[j + 1] === 0) {
				words.push(buf.toString("utf16le", i, j));
			}
			i = j;
		} else {
			i += 2;
		}
	}
	return words;
}

const seen = new Set();
const all = [];
const files = ["ChsWubiNew.lex", "ChsPinyinAP.lex", "ChsPinyinHAP.lex", ...readdirSync(chsDir).filter((f) => /^ChsPinyinDM\d+\.lex$/.test(f)).sort()];
for (const f of files) {
	let words = null;
	try {
		const buf = readFileSync(path.join(chsDir, f));
		words = parseImscWubi(buf) ?? parseMschxudp(buf) ?? parseIMDX(buf);
	} catch {
		// 文件缺失时跳过
	}
	if (!words) {
		console.log(`skip ${f}: not found or unrecognized`);
		continue;
	}
	let added = 0;
	for (const w of words) {
		if (seen.has(w)) continue;
		seen.add(w);
		all.push(w);
		added++;
	}
	console.log(`${f}: ${words.length} words, ${added} new`);
}
mkdirSync(path.dirname(out), { recursive: true });
writeFileSync(out, all.join("\n") + "\n", "utf-8");
console.log("wrote", all.length, "words to", out);
