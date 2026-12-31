use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

/// Options controlling pinyin segmentation and expansion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PinyinOptions {
    pub fuzzy: bool,
    pub jianpin: bool,
    pub auto_correct: bool,
    pub shuangpin: bool,
}

impl Default for PinyinOptions {
    fn default() -> Self {
        Self {
            fuzzy: false,
            jianpin: true,
            auto_correct: false,
            shuangpin: false,
        }
    }
}

/// Classification of a returned pinyin segmentation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SegmentationKind {
    Normal,
    Corrected,
}

/// One syllable interpretation of a key span.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZiIndAndKey {
    pub ind: String,
    pub key: String,
    pub jianpin: bool,
    pub fuzzy: bool,
    pub corrected: bool,
}

/// Per-syllable groups of alternative interpretations (first entry is primary).
pub type ZiIndL = Vec<Vec<ZiIndAndKey>>;

/// A complete segmentation result for a key string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinyinSegmentation {
    pub groups: ZiIndL,
    pub kind: SegmentationKind,
    pub consumed_keys: usize,
}

/// Returns true if the whole string parses as complete pinyin syllables
/// (no partial trailing syllable, no jianpin abbreviations).
pub fn is_full_pinyin(s: &str) -> bool {
    if s.is_empty() || !s.is_ascii() {
        return false;
    }
    segment_piece(s, &ScoreCallbacks::default(), false)
        .is_some_and(|seg| !seg.partial)
}

/// Computes pinyin segmentations for `keys` under `op`.
pub fn pinyin_segmentations(keys: &str, op: &PinyinOptions) -> Vec<PinyinSegmentation> {
    pinyin_segmentations_with_scores(keys, op, &ScoreCallbacks::default(), 3)
}

/// Returns true if `s` is a valid complete pinyin syllable.
pub fn is_pinyin_syllable(s: &str) -> bool {
    !s.is_empty() && s.is_ascii() && table().set.contains(s)
}

/// Returns true if `s` is a prefix of at least one valid pinyin syllable.
pub fn is_pinyin_prefix(s: &str) -> bool {
    !s.is_empty() && s.is_ascii() && table().by_prefix.contains_key(s)
}

/// Returns the maximum character length of any pinyin syllable in the table.
pub fn max_pinyin_syllable_len() -> usize {
    table().max_len
}

/// Returns true when `piece` (2..=16 ASCII letters) can be corrected into complete pinyin
/// syllables via the 5-tier typo corrector.
pub fn is_pinyin_correctable(piece: &str) -> bool {
    if piece.len() < 2 || piece.len() > 16 || !piece.is_ascii() {
        return false;
    }
    let mode = if piece.len() <= 12 {
        CorrectionMode::Thorough
    } else {
        CorrectionMode::Shallow
    };
    let scores = ScoreCallbacks::default();
    for variant in correction_variants(piece, mode) {
        if segment_piece(&variant.text, &scores, false).is_some_and(|seg| !seg.partial) {
            return true;
        }
    }
    false
}

const REAL_PINYIN: [&str; 413] = [
    "ba","bo","bai","bei","bao","ban","ben","bang","beng","bi","bie","biao","bian","bin","bing","bu",
    "pa","po","pai","pei","pao","pou","pan","pen","pang","peng","pi","pie","piao","pian","pin","ping","pu",
    "ma","mo","mai","mei","mao","mou","man","men","mang","meng","mi","mie","miao","miu","mian","min","ming","mu",
    "fa","fo","me","fei","fou","fan","fen","fang","feng","fu",
    "da","de","dai","dei","dao","dou","dan","den","dang","deng","dong","di","dia","die","diao","diu","dian","ding","du","duo","dui","duan","dun",
    "ta","te","tai","tei","tao","tou","tan","tang","teng","tong","ti","tie","tiao","tian","ting","tu","tuo","tui","tuan","tun",
    "na","ne","nai","nei","nao","nou","nan","nen","nang","neng","nong","ni","nie","niao","niu","nian","nin","niang","ning","nu","nuo","nuan","nv","nve",
    "la","le","lai","lei","lao","lou","lan","lang","leng","long","li","lia","lie","liao","liu","lian","lin","liang","ling","lu","luo","luan","lun","lv","lve",
    "ga","ge","gai","gei","gao","gou","gan","gen","gang","geng","gong","gu","gua","guo","guai","gui","guan","gun","guang",
    "ka","ke","kai","kao","kou","kan","ken","kang","keng","kong","ku","kua","kuo","kuai","kui","kuan","kun","kuang",
    "ha","he","hai","hei","hao","hou","han","hen","hang","heng","hong","hu","hua","huo","huai","hui","huan","hun","huang",
    "ji","jia","jie","jiao","jiu","jian","jin","jiang","jing","jiong","ju","jue","juan","jun",
    "qi","qia","qie","qiao","qiu","qian","qin","qiang","qing","qiong","qu","que","quan","qun",
    "xi","xia","xie","xiao","xiu","xian","xin","xiang","xing","xiong","xu","xue","xuan","xun",
    "zha","zhe","zhi","zhai","zhei","zhao","zhou","zhan","zhen","zhang","zheng","zhong","zhu","zhua","zhuo","zhuai","zhui","zhuan","zhun","zhuang",
    "cha","che","chi","chai","chao","chou","chan","chen","chang","cheng","chong","chu","chuo","chuai","chui","chuan","chun","chuang",
    "sha","she","shi","shai","shei","shao","shou","shan","shen","shang","sheng","shu","shua","shuo","shuai","shui","shuan","shun","shuang",
    "re","ri","rao","rou","ran","ren","rang","reng","rong","ru","ruo","rui","ruan","run",
    "za","ze","zi","zai","zei","zao","zou","zan","zen","zang","zeng","zong","zu","zuo","zui","zuan","zun",
    "ca","ce","ci","cai","cao","cou","can","cen","cang","ceng","cong","cu","cuo","cui","cuan","cun",
    "sa","se","si","sai","sao","sou","san","sen","sang","seng","song","su","suo","sui","suan","sun",
    "a","o","e","er","ai","ei","ao","ou","an","en","ang","eng",
    "yi","ya","ye","yao","you","yan","yin","yang","ying","yong",
    "wu","wa","wo","wai","wei","wan","wen","wang","weng",
    "yu","yue","yuan","yun",
    "ten","len","fong","yo","lo","kei","chua",
];

const SPLIT_KEY: &str = "'";
const SINGLE_LETTERS: [&str; 5] = ["a", "e", "o", "m", "n"];
const INITIALS: [&str; 23] = [
    "zh", "ch", "sh", "b", "p", "m", "f", "d", "t", "n", "l", "g", "k", "h", "j", "q", "x", "r",
    "z", "c", "s", "y", "w",
];
const UNIGRAM_WEIGHT: f64 = 0.3;
const BEAM_WIDTH: usize = 32;

struct PinyinTable {
    set: HashSet<&'static str>,
    by_prefix: HashMap<&'static str, Vec<&'static str>>,
    max_len: usize,
}

fn table() -> &'static PinyinTable {
    static TABLE: OnceLock<PinyinTable> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut all: Vec<&'static str> = REAL_PINYIN.to_vec();
        all.sort_unstable();
        let mut set = HashSet::with_capacity(all.len());
        let mut by_prefix: HashMap<&'static str, Vec<&'static str>> = HashMap::new();
        let mut max_len = 0usize;
        for py in all {
            set.insert(py);
            if py.len() > max_len {
                max_len = py.len();
            }
            for len in 1..=py.len() {
                by_prefix.entry(&py[..len]).or_default().push(py);
            }
        }
        for list in by_prefix.values_mut() {
            list.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
        }
        PinyinTable {
            set,
            by_prefix,
            max_len,
        }
    })
}

fn is_single_letter(s: &str) -> bool {
    SINGLE_LETTERS.contains(&s)
}

pub type PairScoreFn<'a> = dyn Fn(&str, &str) -> f64 + 'a;
pub type SyllableScoreFn<'a> = dyn Fn(&str) -> f64 + 'a;

#[derive(Default)]
pub struct ScoreCallbacks<'a> {
    pub syllable_pair_score: Option<&'a PairScoreFn<'a>>,
    pub syllable_score: Option<&'a SyllableScoreFn<'a>>,
}

impl ScoreCallbacks<'_> {
    fn pair_score(&self, prev: &str, syl: &str) -> f64 {
        if prev.is_empty() {
            0.0
        } else {
            self.syllable_pair_score.map_or(0.0, |f| f(prev, syl))
        }
    }

    fn syllable_score(&self, syl: &str) -> f64 {
        self.syllable_score.map_or(0.0, |f| f(syl))
    }
}

#[derive(Debug, Clone, Default)]
struct SegmentNode {
    count: usize,
    score: f64,
    lens: Vec<usize>,
    syls: Vec<String>,
    partial: bool,
    abbr_count: usize,
}

// Lower ordering is better: fewest syllables, complete before partial, fewer abbreviations,
// higher pair score, then longer leading syllables.
fn compare_segment(a: &SegmentNode, b: &SegmentNode) -> std::cmp::Ordering {
    if a.count != b.count {
        return a.count.cmp(&b.count);
    }
    if a.partial != b.partial {
        return a.partial.cmp(&b.partial);
    }
    if a.abbr_count != b.abbr_count {
        return a.abbr_count.cmp(&b.abbr_count);
    }
    if a.score != b.score {
        return b.score.total_cmp(&a.score);
    }
    let n = a.lens.len().min(b.lens.len());
    for i in 0..n {
        if a.lens[i] != b.lens[i] {
            return b.lens[i].cmp(&a.lens[i]);
        }
    }
    std::cmp::Ordering::Equal
}

fn segment_piece(piece: &str, scores: &ScoreCallbacks<'_>, jianpin: bool) -> Option<SegmentNode> {
    if piece.is_empty() || !piece.is_ascii() {
        return None;
    }
    let t = table();
    let n = piece.len();
    let mut nodes: Vec<SegmentNode> = vec![SegmentNode::default()];
    let mut best: Vec<Option<usize>> = vec![None; n + 1];
    best[0] = Some(0);

    for i in 0..n {
        let Some(cur_idx) = best[i] else {
            continue;
        };
        let cur = nodes[cur_idx].clone();
        let max_len = t.max_len.min(n - i);
        for len in 1..=max_len {
            let syl = &piece[i..i + len];
            let full = t.set.contains(syl);
            let abbr = !full && jianpin && t.by_prefix.contains_key(syl);
            if !full && !abbr {
                continue;
            }
            let prev = cur.syls.last().map_or("", String::as_str);
            let mut next = SegmentNode {
                count: cur.count + 1,
                score: cur.score + scores.pair_score(prev, syl),
                lens: Vec::with_capacity(cur.lens.len() + 1),
                syls: Vec::with_capacity(cur.syls.len() + 1),
                partial: false,
                abbr_count: cur.abbr_count + usize::from(abbr),
            };
            next.lens.extend_from_slice(&cur.lens);
            next.lens.push(len);
            next.syls.extend_from_slice(&cur.syls);
            next.syls.push(syl.to_string());

            let ci = nodes.len();
            nodes.push(next);
            let j = i + len;
            let replace = match best[j] {
                None => true,
                Some(bi) => compare_segment(&nodes[ci], &nodes[bi]).is_lt(),
            };
            if replace {
                best[j] = Some(ci);
            }
        }
    }

    let mut result = best[n];
    let min_start = n.saturating_sub(t.max_len);
    for (i, &opt_idx) in best.iter().enumerate().take(n).skip(min_start) {
        let Some(cur_idx) = opt_idx else {
            continue;
        };
        let rest = &piece[i..];
        if !t.by_prefix.contains_key(rest) {
            continue;
        }
        let cur = nodes[cur_idx].clone();
        let mut next = SegmentNode {
            count: cur.count + 1,
            score: cur.score,
            lens: Vec::with_capacity(cur.lens.len() + 1),
            syls: Vec::with_capacity(cur.syls.len() + 1),
            partial: true,
            abbr_count: cur.abbr_count,
        };
        next.lens.extend_from_slice(&cur.lens);
        next.lens.push(rest.len());
        next.syls.extend_from_slice(&cur.syls);
        next.syls.push(rest.to_string());

        let ci = nodes.len();
        nodes.push(next);
        let replace = match result {
            None => true,
            Some(ri) => compare_segment(&nodes[ci], &nodes[ri]).is_lt(),
        };
        if replace {
            result = Some(ci);
        }
    }

    result.map(|idx| nodes.swap_remove(idx))
}

fn segment_piece_k_best(piece: &str, scores: &ScoreCallbacks<'_>, k: usize) -> Vec<SegmentNode> {
    if piece.is_empty() || !piece.is_ascii() || k == 0 {
        return Vec::new();
    }
    let t = table();
    let n = piece.len();
    let mut best: Vec<Vec<SegmentNode>> = vec![Vec::new(); n + 1];
    best[0].push(SegmentNode::default());

    for i in 0..n {
        if best[i].is_empty() {
            continue;
        }
        let mut nodes = std::mem::take(&mut best[i]);
        nodes.sort_by(compare_segment);
        nodes.truncate(k);
        for cur in &nodes {
            let max_len = t.max_len.min(n - i);
            for len in 1..=max_len {
                let syl = &piece[i..i + len];
                if !t.set.contains(syl) {
                    continue;
                }
                let prev = cur.syls.last().map_or("", String::as_str);
                let mut next = SegmentNode {
                    count: cur.count + 1,
                    score: cur.score + scores.pair_score(prev, syl),
                    lens: Vec::with_capacity(cur.lens.len() + 1),
                    syls: Vec::with_capacity(cur.syls.len() + 1),
                    partial: false,
                    abbr_count: cur.abbr_count,
                };
                next.lens.extend_from_slice(&cur.lens);
                next.lens.push(len);
                next.syls.extend_from_slice(&cur.syls);
                next.syls.push(syl.to_string());
                best[i + len].push(next);
            }
        }
        best[i] = nodes;
    }

    let mut end = std::mem::take(&mut best[n]);
    end.sort_by(compare_segment);
    let mut seen: HashSet<Vec<usize>> = HashSet::new();
    let mut out = Vec::new();
    for node in end {
        if seen.insert(node.lens.clone()) {
            out.push(node);
            if out.len() >= k {
                break;
            }
        }
    }
    out
}

fn initial_of(syl: &str) -> &'static str {
    for &init in &INITIALS {
        if syl.starts_with(init) {
            return init;
        }
    }
    ""
}

fn fuzzy_initial_swap(init: &str) -> Option<&'static str> {
    match init {
        "c" => Some("ch"),
        "ch" => Some("c"),
        "z" => Some("zh"),
        "zh" => Some("z"),
        "s" => Some("sh"),
        "sh" => Some("s"),
        _ => None,
    }
}

fn fuzzy_final_swap(fin: &str) -> Option<&'static str> {
    match fin {
        "an" => Some("ang"),
        "ang" => Some("an"),
        "en" => Some("eng"),
        "eng" => Some("en"),
        "in" => Some("ing"),
        "ing" => Some("in"),
        "uan" => Some("uang"),
        "uang" => Some("uan"),
        _ => None,
    }
}

fn fuzzy_variants(syl: &str) -> Vec<String> {
    let initial = initial_of(syl);
    let fin = &syl[initial.len()..];
    let mut initials = vec![initial];
    if let Some(swap) = fuzzy_initial_swap(initial) {
        initials.push(swap);
    }
    let mut finals = vec![fin];
    if let Some(swap) = fuzzy_final_swap(fin) {
        finals.push(swap);
    }
    let mut seen: HashSet<String> = HashSet::new();
    seen.insert(syl.to_string());
    let mut out = Vec::new();
    for i in &initials {
        for j in &finals {
            if i.is_empty() || j.is_empty() {
                continue;
            }
            let variant = format!("{i}{j}");
            if seen.insert(variant.clone()) {
                out.push(variant);
            }
        }
    }
    out
}

struct ShuangpinTables {
    code_to_syllable: HashMap<String, &'static str>,
}

fn ziranma() -> &'static ShuangpinTables {
    static TABLES: OnceLock<ShuangpinTables> = OnceLock::new();
    TABLES.get_or_init(|| {
        let raw: HashMap<&str, &str> = [
            ("a", "aa"),
            ("ai", "ai"),
            ("an", "an"),
            ("ang", "ah"),
            ("ao", "ao"),
            ("e", "ee"),
            ("ei", "ei"),
            ("en", "en"),
            ("eng", "eg"),
            ("er", "er"),
            ("o", "oo"),
            ("ou", "ou"),
        ]
        .into_iter()
        .collect();

        let initials: HashMap<&str, &str> = [("zh", "v"), ("ch", "i"), ("sh", "u")]
            .into_iter()
            .collect();

        let finals: HashMap<&str, &str> = [
            ("iu", "q"),
            ("ia", "w"),
            ("ua", "w"),
            ("e", "e"),
            ("uan", "r"),
            ("ue", "t"),
            ("ve", "t"),
            ("ing", "y"),
            ("uai", "y"),
            ("u", "u"),
            ("i", "i"),
            ("o", "o"),
            ("uo", "o"),
            ("un", "p"),
            ("a", "a"),
            ("iong", "s"),
            ("ong", "s"),
            ("iang", "d"),
            ("uang", "d"),
            ("en", "f"),
            ("eng", "g"),
            ("ang", "h"),
            ("an", "j"),
            ("ao", "k"),
            ("ai", "l"),
            ("ei", "z"),
            ("ie", "x"),
            ("iao", "c"),
            ("ui", "v"),
            ("v", "v"),
            ("ou", "b"),
            ("in", "n"),
            ("ian", "m"),
        ]
        .into_iter()
        .collect();

        let mut code_to_syllable: HashMap<String, &'static str> = HashMap::new();
        for &syl in &REAL_PINYIN {
            if let Some(&code) = raw.get(syl) {
                code_to_syllable.entry(code.to_string()).or_insert(syl);
                continue;
            }
            let init = initial_of(syl);
            let fin = &syl[init.len()..];
            let ds = initials.get(init).copied().unwrap_or(init);
            let dy = finals.get(fin).copied().unwrap_or(fin);
            if ds.len() + dy.len() != 2 {
                continue;
            }
            let code = format!("{ds}{dy}");
            code_to_syllable.entry(code).or_insert(syl);
        }
        ShuangpinTables { code_to_syllable }
    })
}

fn shuangpin_group(key: &str, syl: &str, fuzzy: bool) -> Vec<ZiIndAndKey> {
    let mut group = vec![ZiIndAndKey {
        ind: syl.to_string(),
        key: key.to_string(),
        jianpin: false,
        fuzzy: false,
        corrected: false,
    }];
    if fuzzy {
        for variant in fuzzy_variants(syl) {
            if variant == syl {
                continue;
            }
            group.push(ZiIndAndKey {
                ind: variant,
                key: key.to_string(),
                jianpin: false,
                fuzzy: true,
                corrected: false,
            });
        }
    }
    group
}

fn shuangpin_segmentations(keys: &str, op: &PinyinOptions) -> Vec<PinyinSegmentation> {
    if !keys.is_ascii() {
        return Vec::new();
    }
    let tables = ziranma();
    let t = table();
    let mut groups: ZiIndL = Vec::new();
    let mut pos = 0usize;
    let n = keys.len();
    let max_iters = n.saturating_mul(3);
    let mut guard = 0usize;

    while pos < n && guard < max_iters {
        guard += 1;
        if keys.as_bytes()[pos] == b'\'' {
            groups.push(vec![ZiIndAndKey {
                ind: "*".to_string(),
                key: SPLIT_KEY.to_string(),
                jianpin: false,
                fuzzy: false,
                corrected: false,
            }]);
            pos += 1;
            continue;
        }
        if pos + 2 <= n {
            let code = &keys[pos..pos + 2];
            if let Some(&syl) = tables.code_to_syllable.get(code) {
                groups.push(shuangpin_group(code, syl, op.fuzzy));
                pos += 2;
                continue;
            }
        }
        let one = &keys[pos..pos + 1];
        if is_single_letter(one) {
            let mut group = shuangpin_group(one, one, false);
            if let Some(list) = t.by_prefix.get(one) {
                for &py in list {
                    if !group.iter().any(|item| item.ind == py) {
                        group.push(ZiIndAndKey {
                            ind: py.to_string(),
                            key: one.to_string(),
                            jianpin: true,
                            fuzzy: false,
                            corrected: false,
                        });
                    }
                }
            }
            groups.push(group);
            pos += 1;
            continue;
        }
        // Half-typed tail: expand the remaining prefix as a partial syllable.
        let rest = &keys[pos..];
        let mut group = Vec::new();
        if let Some(list) = t.by_prefix.get(rest) {
            for &py in list {
                group.push(ZiIndAndKey {
                    ind: py.to_string(),
                    key: rest.to_string(),
                    jianpin: true,
                    fuzzy: false,
                    corrected: false,
                });
            }
        }
        if group.is_empty() {
            group.push(ZiIndAndKey {
                ind: rest.to_string(),
                key: rest.to_string(),
                jianpin: false,
                fuzzy: false,
                corrected: false,
            });
        }
        groups.push(group);
        pos = n;
    }

    if groups.is_empty() {
        Vec::new()
    } else {
        vec![PinyinSegmentation {
            groups,
            kind: SegmentationKind::Normal,
            consumed_keys: keys.len(),
        }]
    }
}

fn segment_expansions(
    piece: &str,
    seg: &SegmentNode,
    idx: usize,
    op: &PinyinOptions,
    corrected: bool,
) -> Vec<ZiIndAndKey> {
    let t = table();
    let syl = &seg.syls[idx];
    let pos: usize = seg.lens[..idx].iter().sum();
    let key = &piece[pos..pos + seg.lens[idx]];
    let is_tail = idx + 1 == seg.syls.len();
    let mut ll = Vec::new();

    if (is_tail && seg.partial) || !t.set.contains(syl.as_str()) {
        if let Some(list) = t.by_prefix.get(syl.as_str()) {
            for &py in list {
                ll.push(ZiIndAndKey {
                    ind: py.to_string(),
                    key: key.to_string(),
                    jianpin: true,
                    fuzzy: false,
                    corrected,
                });
            }
        }
        return ll;
    }

    ll.push(ZiIndAndKey {
        ind: syl.clone(),
        key: key.to_string(),
        jianpin: false,
        fuzzy: false,
        corrected,
    });
    if op.fuzzy {
        for py in fuzzy_variants(syl) {
            if py == *syl {
                continue;
            }
            if !ll.iter().any(|item| item.ind == py) {
                ll.push(ZiIndAndKey {
                    ind: py,
                    key: key.to_string(),
                    jianpin: false,
                    fuzzy: true,
                    corrected,
                });
            }
        }
    }
    if is_single_letter(syl) {
        let list = t.by_prefix.get(syl.as_str()).map_or(&[][..], Vec::as_slice);
        for &py in list {
            if !ll.iter().any(|item| item.ind == py) {
                ll.push(ZiIndAndKey {
                    ind: py.to_string(),
                    key: key.to_string(),
                    jianpin: true,
                    fuzzy: false,
                    corrected,
                });
            }
        }
    }
    ll
}

fn build_segment_groups(
    piece: &str,
    seg: &SegmentNode,
    op: &PinyinOptions,
    corrected: bool,
) -> ZiIndL {
    (0..seg.syls.len())
        .map(|idx| segment_expansions(piece, seg, idx, op, corrected))
        .collect()
}

fn expansion_paths(
    expansions: &ZiIndL,
    scores: &ScoreCallbacks<'_>,
    limit: usize,
) -> Vec<Vec<String>> {
    #[derive(Clone)]
    struct State {
        syls: Vec<String>,
        last: String,
        score: f64,
    }

    let mut states = vec![State {
        syls: Vec::new(),
        last: String::new(),
        score: 0.0,
    }];

    for items in expansions {
        let mut next: HashMap<String, State> = HashMap::new();
        for st in &states {
            for item in items {
                let syl = item.ind.as_str();
                let score = st.score
                    + UNIGRAM_WEIGHT * scores.syllable_score(syl)
                    + scores.pair_score(&st.last, syl);
                let mut key = String::with_capacity(
                    st.syls.iter().map(|s| s.len() + 1).sum::<usize>() + syl.len(),
                );
                for s in &st.syls {
                    key.push_str(s);
                    key.push(' ');
                }
                key.push_str(syl);

                let replace = next
                    .get(&key)
                    .is_none_or(|existing| score > existing.score);
                if replace {
                    let mut syls = Vec::with_capacity(st.syls.len() + 1);
                    syls.extend_from_slice(&st.syls);
                    syls.push(syl.to_string());
                    next.insert(
                        key,
                        State {
                            syls,
                            last: syl.to_string(),
                            score,
                        },
                    );
                }
            }
        }
        states = next.into_values().collect();
        states.sort_by(|a, b| b.score.total_cmp(&a.score));
        states.truncate(BEAM_WIDTH);
        if states.is_empty() {
            return Vec::new();
        }
    }

    states.into_iter().take(limit).map(|st| st.syls).collect()
}

fn combo_groups(piece: &str, seg: &SegmentNode, combo: &[String]) -> ZiIndL {
    let t = table();
    let mut pos = 0usize;
    let mut groups = Vec::with_capacity(combo.len());
    for (idx, chosen) in combo.iter().enumerate() {
        let key = &piece[pos..pos + seg.lens[idx]];
        pos += seg.lens[idx];
        let typed = &seg.syls[idx];
        let is_jianpin = !t.set.contains(typed.as_str()) || chosen != typed;
        groups.push(vec![ZiIndAndKey {
            ind: chosen.clone(),
            key: key.to_string(),
            jianpin: is_jianpin,
            fuzzy: false,
            corrected: false,
        }]);
    }
    groups
}

struct GroupsWithCombos {
    groups: ZiIndL,
    combos: Vec<Vec<String>>,
}

fn build_groups_with_combos(
    piece: &str,
    seg: &SegmentNode,
    op: &PinyinOptions,
    scores: &ScoreCallbacks<'_>,
    combo_limit: usize,
) -> GroupsWithCombos {
    let expansions = build_segment_groups(piece, seg, op, false);
    if combo_limit == 0 || !(seg.partial || seg.abbr_count > 0) {
        return GroupsWithCombos {
            groups: expansions,
            combos: Vec::new(),
        };
    }
    let paths = expansion_paths(&expansions, scores, combo_limit + 1);
    let primary: &[String] = paths.first().map_or(seg.syls.as_slice(), Vec::as_slice);
    let mut groups = Vec::with_capacity(expansions.len());
    for (idx, mut items) in expansions.into_iter().enumerate() {
        if let Some(at) = primary
            .get(idx)
            .and_then(|p| items.iter().position(|v| v.ind == *p))
            .filter(|&at| at > 0)
        {
            let moved = items.remove(at);
            items.insert(0, moved);
        }
        groups.push(items);
    }
    let combos = if paths.len() > 1 {
        paths[1..].to_vec()
    } else {
        Vec::new()
    };
    GroupsWithCombos { groups, combos }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CorrectionMode {
    Normalize,
    Shallow,
    Thorough,
}

#[derive(Debug, Clone)]
struct CorrectionVariant {
    text: String,
    priority: u8,
}

fn correction_variants(piece: &str, mode: CorrectionMode) -> Vec<CorrectionVariant> {
    let mut found: HashMap<String, u8> = HashMap::new();
    let mut push = |text: String, priority: u8| {
        if text.is_empty() || text == piece {
            return;
        }
        let entry = found.entry(text).or_insert(priority);
        if priority < *entry {
            *entry = priority;
        }
    };

    // Tier 0: normalize iou/uei/uen -> iu/ui/un.
    const NORMALIZATIONS: [(&str, &str); 3] = [("iou", "iu"), ("uei", "ui"), ("uen", "un")];
    for (from, to) in NORMALIZATIONS {
        if piece.len() >= from.len() {
            for i in 0..=piece.len() - from.len() {
                if piece[i..i + from.len()] == *from {
                    let mut text = String::with_capacity(piece.len() - from.len() + to.len());
                    text.push_str(&piece[..i]);
                    text.push_str(to);
                    text.push_str(&piece[i + from.len()..]);
                    push(text, 0);
                }
            }
        }
    }

    if mode != CorrectionMode::Normalize {
        let bytes = piece.as_bytes();
        // Tier 1: adjacent swaps.
        for i in 0..bytes.len().saturating_sub(1) {
            if bytes[i] == bytes[i + 1] {
                continue;
            }
            let mut copy = bytes.to_vec();
            copy.swap(i, i + 1);
            if let Ok(s) = String::from_utf8(copy) {
                push(s, 1);
            }
        }
        // Tier 2: double-letter deduplication.
        for i in 0..bytes.len().saturating_sub(1) {
            if bytes[i] != bytes[i + 1] {
                continue;
            }
            let mut text = String::with_capacity(piece.len() - 1);
            text.push_str(&piece[..i]);
            text.push_str(&piece[i + 1..]);
            push(text, 2);
        }
    }

    if mode == CorrectionMode::Thorough {
        // Tier 3: insert one of "aeioungh".
        for i in 0..=piece.len() {
            for c in b"aeioungh" {
                let mut text = String::with_capacity(piece.len() + 1);
                text.push_str(&piece[..i]);
                text.push(*c as char);
                text.push_str(&piece[i..]);
                push(text, 3);
            }
        }
        // Tier 4: delete one letter.
        for i in 0..piece.len() {
            let mut text = String::with_capacity(piece.len() - 1);
            text.push_str(&piece[..i]);
            text.push_str(&piece[i + 1..]);
            push(text, 4);
        }
    }

    let mut out: Vec<CorrectionVariant> = found
        .into_iter()
        .map(|(text, priority)| CorrectionVariant { text, priority })
        .collect();
    out.sort_by(|a, b| {
        a.priority
            .cmp(&b.priority)
            .then_with(|| a.text.len().cmp(&b.text.len()))
            .then_with(|| a.text.cmp(&b.text))
    });
    out
}

fn corrected_segmentations(
    piece: &str,
    op: &PinyinOptions,
    scores: &ScoreCallbacks<'_>,
    base_seg: Option<&SegmentNode>,
) -> Vec<PinyinSegmentation> {
    if piece.len() > 16 || !piece.is_ascii() {
        return Vec::new();
    }
    let mode = if base_seg.is_some() {
        CorrectionMode::Normalize
    } else if piece.len() <= 12 {
        CorrectionMode::Thorough
    } else {
        CorrectionMode::Shallow
    };

    for variant in correction_variants(piece, mode) {
        let Some(seg) = segment_piece(&variant.text, scores, false) else {
            continue;
        };
        if seg.partial {
            continue;
        }
        if base_seg.is_some_and(|base| seg.count > base.count) {
            continue;
        }
        return vec![PinyinSegmentation {
            groups: build_segment_groups(&variant.text, &seg, op, true),
            kind: SegmentationKind::Corrected,
            consumed_keys: piece.len(),
        }];
    }
    Vec::new()
}

fn single_piece_segmentations(
    piece: &str,
    op: &PinyinOptions,
    scores: &ScoreCallbacks<'_>,
    max_segmentations: usize,
) -> Vec<PinyinSegmentation> {
    if piece.is_empty() || !piece.is_ascii() {
        return Vec::new();
    }
    let max_seg = max_segmentations.max(1);
    let full_seg = segment_piece(piece, scores, false);
    let jp_seg = if op.jianpin && full_seg.is_none() {
        segment_piece(piece, scores, true)
    } else {
        None
    };

    let mut out = Vec::new();
    let has_full_complete = full_seg.as_ref().is_some_and(|s| !s.partial);
    let has_full_partial = full_seg.as_ref().is_some_and(|s| s.partial);
    let jp_count = jp_seg.as_ref().map(|s| s.syls.len());

    if let Some(ref seg) = full_seg {
        if !seg.partial {
            out.push(PinyinSegmentation {
                groups: build_segment_groups(piece, seg, op, false),
                kind: SegmentationKind::Normal,
                consumed_keys: piece.len(),
            });
            if max_seg > 1 {
                let mut seen: HashSet<Vec<usize>> = HashSet::new();
                seen.insert(seg.lens.clone());
                for alt in segment_piece_k_best(piece, scores, max_seg + 1) {
                    if alt.count != seg.count || alt.partial {
                        continue;
                    }
                    if !seen.insert(alt.lens.clone()) {
                        continue;
                    }
                    out.push(PinyinSegmentation {
                        groups: build_segment_groups(piece, &alt, op, false),
                        kind: SegmentationKind::Normal,
                        consumed_keys: piece.len(),
                    });
                    if out.len() >= max_seg {
                        break;
                    }
                }
            }
        } else {
            let combo_limit = if seg.syls.len() == 1 { 8 } else { 4 };
            let gc = build_groups_with_combos(piece, seg, op, scores, combo_limit);
            out.push(PinyinSegmentation {
                groups: gc.groups,
                kind: SegmentationKind::Normal,
                consumed_keys: piece.len(),
            });
            for combo in gc.combos {
                out.push(PinyinSegmentation {
                    groups: combo_groups(piece, seg, &combo),
                    kind: SegmentationKind::Normal,
                    consumed_keys: piece.len(),
                });
            }
        }
    } else if let Some(ref seg) = jp_seg {
        let combo_limit = if seg.syls.len() == 1 { 8 } else { 4 };
        let gc = build_groups_with_combos(piece, seg, op, scores, combo_limit);
        out.push(PinyinSegmentation {
            groups: gc.groups,
            kind: SegmentationKind::Normal,
            consumed_keys: piece.len(),
        });
        for combo in gc.combos {
            out.push(PinyinSegmentation {
                groups: combo_groups(piece, seg, &combo),
                kind: SegmentationKind::Normal,
                consumed_keys: piece.len(),
            });
        }
    }

    if op.auto_correct && !has_full_partial {
        let base_ref = if has_full_complete {
            full_seg.as_ref()
        } else {
            None
        };
        let corrections = corrected_segmentations(piece, op, scores, base_ref);
        if !corrections.is_empty() {
            if out.is_empty() {
                return corrections;
            }
            // A jianpin reading with more syllables than the correction is usually noise
            // (e.g. jign -> j+i+g+n); prefer the correction outright.
            if jp_count.is_some_and(|jc| corrections[0].groups.len() < jc) {
                return corrections;
            }
            out.extend(corrections);
        }
    }
    out
}

fn keys_to_pinyin_dp(keys: &str, op: &PinyinOptions, scores: &ScoreCallbacks<'_>) -> Option<ZiIndL> {
    let mut groups: ZiIndL = Vec::new();
    let pieces: Vec<&str> = keys.split(SPLIT_KEY).collect();
    for (idx, &piece) in pieces.iter().enumerate() {
        let is_last = idx + 1 == pieces.len();
        if piece.is_empty() {
            if !is_last {
                groups.push(vec![ZiIndAndKey {
                    ind: "*".to_string(),
                    key: SPLIT_KEY.to_string(),
                    jianpin: false,
                    fuzzy: false,
                    corrected: false,
                }]);
            }
            continue;
        }
        let seg = segment_piece(piece, scores, op.jianpin)?;
        let mut seg_groups = build_segment_groups(piece, &seg, op, false);
        if let Some(last_group) = seg_groups.last_mut().filter(|_| !is_last) {
            for item in last_group {
                item.key.push_str(SPLIT_KEY);
            }
        }
        groups.extend(seg_groups);
    }
    Some(groups)
}

pub fn pinyin_segmentations_with_scores(
    keys: &str,
    op: &PinyinOptions,
    scores: &ScoreCallbacks<'_>,
    max_segmentations: usize,
) -> Vec<PinyinSegmentation> {
    if keys.is_empty() || keys.starts_with('\'') || !keys.is_ascii() {
        return Vec::new();
    }
    if op.shuangpin {
        return shuangpin_segmentations(keys, op);
    }
    if !keys.contains('\'') {
        return single_piece_segmentations(keys, op, scores, max_segmentations);
    }
    match keys_to_pinyin_dp(keys, op, scores) {
        Some(groups) => vec![PinyinSegmentation {
            groups,
            kind: SegmentationKind::Normal,
            consumed_keys: keys.len(),
        }],
        None => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn primary_syls(seg: &PinyinSegmentation) -> Vec<&str> {
        seg.groups.iter().map(|g| g[0].ind.as_str()).collect()
    }

    #[test]
    fn all_413_syllables_and_apostrophe_separator() {
        assert_eq!(REAL_PINYIN.len(), 413);
        let unique: HashSet<&str> = REAL_PINYIN.into_iter().collect();
        assert_eq!(unique.len(), 413, "REAL_PINYIN must contain 413 unique syllables");

        for &syl in &REAL_PINYIN {
            assert!(is_full_pinyin(syl), "expected full pinyin: {syl}");
        }
        for s in ["wang", "ten", "len", "fong", "yo", "lo", "kei", "chua", "a", "e", "o"] {
            assert!(is_full_pinyin(s), "expected special syllable: {s}");
        }
        assert!(SINGLE_LETTERS.contains(&"m"));
        assert!(SINGLE_LETTERS.contains(&"n"));
        assert!(!is_full_pinyin(""));
        assert!(!is_full_pinyin("xyz"));
        assert!(!is_full_pinyin("中文"));

        let op = PinyinOptions::default();
        let xian = pinyin_segmentations("xian", &op);
        assert!(!xian.is_empty());
        assert_eq!(primary_syls(&xian[0]), vec!["xian"]);

        let xi_an = pinyin_segmentations("xi'an", &op);
        assert_eq!(xi_an.len(), 1);
        assert_eq!(primary_syls(&xi_an[0]), vec!["xi", "an"]);
        assert_eq!(xi_an[0].groups[0][0].key, "xi'");
        assert_eq!(xi_an[0].consumed_keys, 5);

        assert!(pinyin_segmentations("'xian", &op).is_empty());
    }

    #[test]
    fn k_best_dp_priority_and_beam_32_lattice() {
        // Tie-breaking by syllable_pair_score for equal syllable counts.
        let pair_fn = |prev: &str, next: &str| -> f64 {
            if prev == "fan" && next == "gan" {
                10.0
            } else {
                0.0
            }
        };
        let scores = ScoreCallbacks {
            syllable_pair_score: Some(&pair_fn),
            syllable_score: None,
        };
        let op = PinyinOptions::default();
        let segs = pinyin_segmentations_with_scores("fangan", &op, &scores, 3);
        assert!(segs.len() >= 2);
        assert_eq!(primary_syls(&segs[0]), vec!["fan", "gan"]);
        assert_eq!(primary_syls(&segs[1]), vec!["fang", "an"]);

        // Without pair score, longer leading syllable wins: fang + an before fan + gan.
        let default_segs = pinyin_segmentations("fangan", &op);
        assert!(default_segs.len() >= 2);
        assert_eq!(primary_syls(&default_segs[0]), vec!["fang", "an"]);
        assert_eq!(primary_syls(&default_segs[1]), vec!["fan", "gan"]);

        // Complete before partial, fewest syllables first.
        let xian_seg = segment_piece("xian", &ScoreCallbacks::default(), false).unwrap();
        assert_eq!(xian_seg.count, 1);
        assert!(!xian_seg.partial);

        // Single partial syllable: combo_limit = 8 -> up to 9 total segmentations (1 primary + 8 alts).
        let single_partial = pinyin_segmentations("b", &op);
        assert_eq!(single_partial.len(), 9);
        assert_eq!(single_partial[0].kind, SegmentationKind::Normal);

        // Multi-syllable jianpin: combo_limit = 4 -> up to 5 total segmentations (1 primary + 4 alts).
        let multi_jp = pinyin_segmentations("bj", &op);
        assert_eq!(multi_jp.len(), 5);

        // Verify beam-32 formula: 0.3 * syllable_score + pair_score.
        let uni = |s: &str| match s {
            "bai" => 100.0,
            "ban" => 50.0,
            _ => 0.0,
        };
        let pair = |p: &str, n: &str| if p == "ban" && n == "jin" { 20.0 } else { 0.0 };
        let lattice_scores = ScoreCallbacks {
            syllable_pair_score: Some(&pair),
            syllable_score: Some(&uni),
        };
        let expansions: ZiIndL = vec![
            vec![
                ZiIndAndKey { ind: "bai".into(), key: "b".into(), jianpin: true, fuzzy: false, corrected: false },
                ZiIndAndKey { ind: "ban".into(), key: "b".into(), jianpin: true, fuzzy: false, corrected: false },
            ],
            vec![ZiIndAndKey { ind: "jin".into(), key: "j".into(), jianpin: true, fuzzy: false, corrected: false }],
        ];
        // ban+jin = 0.3*50 + 20 = 35.0; bai+jin = 0.3*100 + 0 = 30.0
        let paths = expansion_paths(&expansions, &lattice_scores, 2);
        assert_eq!(paths[0], vec!["ban", "jin"]);
        assert_eq!(paths[1], vec!["bai", "jin"]);
    }

    #[test]
    fn bidirectional_fuzzy_rules() {
        let op = PinyinOptions {
            fuzzy: true,
            jianpin: true,
            auto_correct: false,
            shuangpin: false,
        };
        let zishi = pinyin_segmentations("zishi", &op);
        assert!(!zishi.is_empty());
        assert_eq!(zishi[0].groups.len(), 2);
        assert!(zishi[0].groups[0].iter().any(|x| x.ind == "zhi" && x.fuzzy));
        assert!(zishi[0].groups[1].iter().any(|x| x.ind == "shi" && !x.fuzzy));
        assert!(zishi[0].groups[1].iter().any(|x| x.ind == "si" && x.fuzzy));

        let zhishi = pinyin_segmentations("zhishi", &op);
        assert!(zhishi[0].groups[0].iter().any(|x| x.ind == "zi" && x.fuzzy));
        assert!(zhishi[0].groups[1].iter().any(|x| x.ind == "si" && x.fuzzy));

        let pingguo = pinyin_segmentations("pingguo", &op);
        assert!(!pingguo.is_empty());
        assert!(pingguo[0].groups[0].iter().any(|x| x.ind == "pin" && x.fuzzy));

        let c_ch = fuzzy_variants("can");
        assert!(c_ch.contains(&"chan".to_string()));
        assert!(c_ch.contains(&"cang".to_string()));
        assert!(c_ch.contains(&"chang".to_string()));

        let uan_uang = fuzzy_variants("guan");
        assert!(uan_uang.contains(&"guang".to_string()));
        let uang_uan = fuzzy_variants("guang");
        assert!(uang_uan.contains(&"guan".to_string()));
    }

    #[test]
    fn ziranma_shuangpin_mapping() {
        let op = PinyinOptions {
            fuzzy: false,
            jianpin: true,
            auto_correct: false,
            shuangpin: true,
        };
        let xche = pinyin_segmentations("xche", &op);
        assert_eq!(xche.len(), 1);
        assert_eq!(primary_syls(&xche[0]), vec!["xiao", "he"]);
        assert_eq!(xche[0].consumed_keys, 4);

        let zirjma = pinyin_segmentations("zirjma", &op);
        assert_eq!(zirjma.len(), 1);
        assert_eq!(primary_syls(&zirjma[0]), vec!["zi", "ran", "ma"]);

        // zh -> v, ch -> i, sh -> u
        let v_i_u = pinyin_segmentations("viiiui", &op);
        assert_eq!(v_i_u.len(), 1);
        assert_eq!(primary_syls(&v_i_u[0]), vec!["zhi", "chi", "shi"]);

        // Zero-initial mappings
        let zero = pinyin_segmentations("aaeeooah", &op);
        assert_eq!(zero.len(), 1);
        assert_eq!(primary_syls(&zero[0]), vec!["a", "e", "o", "ang"]);

        // Apostrophe inside shuangpin
        let split = pinyin_segmentations("zi'rj", &op);
        assert_eq!(split.len(), 1);
        assert_eq!(primary_syls(&split[0]), vec!["zi", "*", "ran"]);
    }

    #[test]
    fn five_tier_auto_correction() {
        let op = PinyinOptions {
            fuzzy: false,
            jianpin: true,
            auto_correct: true,
            shuangpin: false,
        };

        // Tier 0: iou/uei/uen normalization
        let iou = pinyin_segmentations("liou", &op);
        let corr_iou = iou.iter().find(|s| s.kind == SegmentationKind::Corrected);
        assert!(corr_iou.is_some());
        assert_eq!(primary_syls(corr_iou.unwrap()), vec!["liu"]);
        assert!(corr_iou.unwrap().groups[0][0].corrected);

        let uei = pinyin_segmentations("duei", &op);
        assert!(uei.iter().any(|s| s.kind == SegmentationKind::Corrected && primary_syls(s) == vec!["dui"]));

        let uen = pinyin_segmentations("tuen", &op);
        assert!(uen.iter().any(|s| s.kind == SegmentationKind::Corrected && primary_syls(s) == vec!["tun"]));

        // Tier 1: adjacent swap shaung -> shuang
        let shaung = pinyin_segmentations("shaung", &op);
        assert_eq!(shaung[0].kind, SegmentationKind::Corrected);
        assert_eq!(primary_syls(&shaung[0]), vec!["shuang"]);

        // Tier 1 replacing primary jianpin when fewer syllables: jign (j+i+g+n = 4) -> jing (1)
        let jign = pinyin_segmentations("jign", &op);
        assert_eq!(jign.len(), 1);
        assert_eq!(jign[0].kind, SegmentationKind::Corrected);
        assert_eq!(primary_syls(&jign[0]), vec!["jing"]);

        // Tier 2: double-letter deduplication
        let dup = pinyin_segmentations("hhao", &op);
        assert!(dup.iter().any(|s| s.kind == SegmentationKind::Corrected && primary_syls(s) == vec!["hao"]));

        // Tier 3 (len <= 12): insert from "aeioungh"
        let ins = correction_variants("shng", CorrectionMode::Thorough);
        assert!(ins.iter().any(|v| v.priority == 3 && v.text == "shang"));
        let shng = pinyin_segmentations("shng", &op);
        assert!(shng.iter().any(|s| s.kind == SegmentationKind::Corrected && primary_syls(s) == vec!["shang"]));

        // Tier 4 (len <= 12): delete letter
        let del = correction_variants("shzang", CorrectionMode::Thorough);
        assert!(del.iter().any(|v| v.priority == 4 && v.text == "shang"));

        // Length > 12 uses shallow mode (no insert/delete)
        let shallow = correction_variants("abcdefghijklm", CorrectionMode::Shallow);
        assert!(shallow.iter().all(|v| v.priority <= 2));

        // Total length > 16 skips correction
        assert!(corrected_segmentations("abcdefghijklmnopq", &op, &ScoreCallbacks::default(), None).is_empty());
    }
}
