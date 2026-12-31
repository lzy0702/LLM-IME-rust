// Generates the OpenCC conversion tables the C++ backend loads at runtime:
//   apps/server/assets/charset/t2s.tsv  (traditional -> simplified, tw->cn)
//   apps/server/assets/charset/s2t.tsv  (simplified -> traditional, cn->tw)
//
// One "from<TAB>to" line per mapping. Character mappings cover the CJK ranges;
// phrase mappings cover every dictionary word whose conversion differs from the
// character-by-character composition, so s2t stays correct for words like 头发/頭髮.
//
// Usage: node scripts/gen-charset-map.mjs
import { createRequire } from "node:module";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const repoRoot = path.resolve(__dirname, "..");
const require = createRequire(path.join(repoRoot, "apps/server/package.json"));
const OpenCC = require("opencc-js");

const t2s = OpenCC.Converter({ from: "tw", to: "cn" });
const s2t = OpenCC.Converter({ from: "cn", to: "tw" });

const outDir = path.join(repoRoot, "apps/server/assets/charset");
mkdirSync(outDir, { recursive: true });

function* cjkCodepoints() {
  const ranges = [
    [0x3400, 0x4dbf],
    [0x4e00, 0x9fff],
    [0xf900, 0xfaff],
    [0x20000, 0x2a6df],
  ];
  for (const [start, end] of ranges) {
    for (let cp = start; cp <= end; cp++) {
      const ch = String.fromCodePoint(cp);
      // Skip unassigned code points: converting them would still return the char.
      if (/\p{Script=Han}/u.test(ch)) yield ch;
    }
  }
}

const t2sMap = new Map();
const s2tMap = new Map();

let chars = 0;
for (const ch of cjkCodepoints()) {
  chars++;
  const s = t2s(ch);
  if (s !== ch) t2sMap.set(ch, s);
  const t = s2t(ch);
  if (t !== ch) s2tMap.set(ch, t);
  if (chars % 5000 === 0) process.stdout.write(`\rchars ${chars}`);
}
process.stdout.write(`\rchars ${chars}\n`);

function charLevel(text, map) {
  let out = "";
  for (const ch of text) out += map.get(ch) ?? ch;
  return out;
}

const dictPath = path.join(repoRoot, "apps/server/assets/dict/ms_dict.tsv");
const words = new Set();
for (const line of readFileSync(dictPath, "utf-8").split("\n")) {
  if (!line || line.startsWith("#")) continue;
  const word = line.split("\t")[0];
  if (word && [...word].length >= 2) words.add(word);
}
console.log(`dict words: ${words.size}`);

let t2sPhrases = 0;
let s2tPhrases = 0;
for (const word of words) {
  const s = t2s(word);
  // Store the phrase mapping whenever it differs from char-by-char composition, including
  // identity mappings: 么 maps to 幺 per character, but 怎么 must stay 怎么.
  if (s !== charLevel(word, t2sMap)) {
    t2sMap.set(word, s);
    t2sPhrases++;
  }
  const t = s2t(word);
  if (t !== charLevel(word, s2tMap)) {
    s2tMap.set(word, t);
    s2tPhrases++;
  }
}

function writeMap(file, map) {
  const lines = [...map].map(([from, to]) => `${from}\t${to}`).join("\n") + "\n";
  writeFileSync(path.join(outDir, file), lines, "utf-8");
  console.log(`${file}: ${map.size} mappings`);
}

writeMap("t2s.tsv", t2sMap);
writeMap("s2t.tsv", s2tMap);
console.log(`phrases: t2s ${t2sPhrases}, s2t ${s2tPhrases}`);