// 从微软拼音用户词库提取词条，输出纯文本词表（每行一词）。
// 来源：%APPDATA%/Microsoft/InputMethod/Chs/ChsPinyinUDL.dat（用户词典）
//       %APPDATA%/Microsoft/InputMethod/Chs/ChsPinyinIH.dat（输入历史）
// 用法：node scripts/extract-ms-dict.mjs [Chs目录] [输出词表]
import { readFileSync, writeFileSync, mkdirSync } from "node:fs";
import { fileURLToPath } from "node:url";
import path from "node:path";

const chsDir = process.argv[2] || path.join(process.env.APPDATA ?? "", "Microsoft", "InputMethod", "Chs");
const out = process.argv[3] || fileURLToPath(new URL("../apps/server/assets/dict/ms_words.txt", import.meta.url));

const isHan = (s) => /^\p{Script=Han}+$/u.test(s);
const wordAt = (buf, off, len) => buf.toString("utf16le", off, off + len * 2);

// UDL：定长记录 60 字节。+0 哈希，+4 拼音首字母缩写（ASCII），
// +10 字数（1 字节），+11 标记 0x5a，+12 起 UTF-16LE 词。记录数在头部 +12（uint32）。
function parseUDL(buf) {
	if (buf.length < 0x2400 || buf.readUInt32LE(0) !== 0x8188aa55) return null;
	const valid = (off) => {
		if (off + 60 > buf.length) return false;
		const len = buf[off + 10];
		return len >= 1 && len <= 24 && buf[off + 11] === 0x5a && isHan(wordAt(buf, off + 12, len));
	};
	let base = -1;
	for (let off = 0x400; off + 120 <= buf.length; off += 4) {
		if (valid(off) && valid(off + 60)) { base = off; break; }
	}
	if (base < 0) return null;
	const count = buf.readUInt32LE(12);
	const words = [];
	for (let i = 0; i < count; i++) {
		const off = base + i * 60;
		if (!valid(off)) continue;
		words.push(wordAt(buf, off + 12, buf[off + 10]));
	}
	return words;
}

// IH：变长记录。+0 字数（uint32），+4 哈希，+8 标志，+12 起 UTF-16LE 词。
// 记录起点不固定，按模式扫描；词条数应与头部 +12 的容量接近。
function parseIH(buf) {
	if (buf.length < 0x1400 || buf.readUInt32LE(0) !== 0x8088aa55) return null;
	const words = [];
	let off = 0x400;
	while (off + 16 <= buf.length) {
		const len = buf.readUInt32LE(off);
		if (len >= 1 && len <= 24 && off + 12 + len * 2 <= buf.length) {
			const w = wordAt(buf, off + 12, len);
			if (isHan(w)) {
				words.push(w);
				off += 12 + len * 2;
				continue;
			}
		}
		off += 2;
	}
	return words;
}

const seen = new Set();
const all = [];
for (const [file, parse] of [["ChsPinyinUDL.dat", parseUDL], ["ChsPinyinIH.dat", parseIH]]) {
	let words = null;
	try {
		words = parse(readFileSync(path.join(chsDir, file)));
	} catch {
		// 文件不存在（未用过微软拼音）时跳过
	}
	if (!words) {
		console.log(`skip ${file}: not found or unrecognized`);
		continue;
	}
	let added = 0;
	for (const w of words) {
		if (seen.has(w)) continue;
		seen.add(w);
		all.push(w);
		added++;
	}
	console.log(`${file}: ${words.length} words, ${added} new`);
}
mkdirSync(path.dirname(out), { recursive: true });
writeFileSync(out, all.join("\n") + "\n", "utf-8");
console.log("wrote", all.length, "words to", out);
