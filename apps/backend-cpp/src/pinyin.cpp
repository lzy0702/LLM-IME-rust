#include "pinyin.h"

#include <algorithm>
#include <deque>
#include <unordered_map>
#include <unordered_set>

namespace llm_ime {
namespace {

const char* kRealPinyin[] = {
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
};

const std::string kSplitKey = "'";
const std::unordered_set<std::string> kSingleLetter = {"a", "e", "o", "m", "n"};

struct PinyinTable {
  std::unordered_set<std::string> set;
  std::unordered_map<std::string, std::vector<std::string>> by_prefix;
  std::size_t max_len = 0;

  PinyinTable() {
    std::vector<std::string> all;
    for (const char* s : kRealPinyin) all.emplace_back(s);
    std::sort(all.begin(), all.end());
    for (const auto& py : all) {
      set.insert(py);
      max_len = std::max(max_len, py.size());
      for (std::size_t len = 1; len <= py.size(); ++len) {
        by_prefix[py.substr(0, len)].push_back(py);
      }
    }
    for (auto& entry : by_prefix) {
      auto& list = entry.second;
      std::sort(list.begin(), list.end(),
                [](const std::string& a, const std::string& b) { return a.size() > b.size(); });
    }
  }
};

const PinyinTable& Table() {
  static PinyinTable t;
  return t;
}

struct SegmentNode {
  int count = 0;
  double score = 0;
  std::vector<std::size_t> lens;
  std::vector<std::string> syls;
  bool partial = false;
  int abbr_count = 0;
};

// Lower is better: fewest syllables, complete before partial, fewer abbreviations,
// higher word-pair score, then longer leading syllables.
int CompareSegment(const SegmentNode& a, const SegmentNode& b) {
  if (a.count != b.count) return a.count - b.count;
  if (a.partial != b.partial) return a.partial ? 1 : -1;
  if (a.abbr_count != b.abbr_count) return a.abbr_count - b.abbr_count;
  if (a.score != b.score) return a.score > b.score ? -1 : 1;
  const std::size_t n = std::min(a.lens.size(), b.lens.size());
  for (std::size_t i = 0; i < n; ++i) {
    if (a.lens[i] != b.lens[i]) return a.lens[i] > b.lens[i] ? -1 : 1;
  }
  return 0;
}

double PairScore(const PinyinOptions& op, const std::string& prev, const std::string& syl) {
  return (!prev.empty() && op.syllable_pair_score) ? op.syllable_pair_score(prev, syl) : 0.0;
}

bool SegmentPiece(const std::string& piece, const PinyinOptions& op, bool jianpin,
                  SegmentNode& out) {
  const auto& t = Table();
  const std::size_t n = piece.size();
  std::deque<SegmentNode> nodes;
  std::vector<int> best(n + 1, -1);
  nodes.push_back(SegmentNode{});
  best[0] = 0;

  for (std::size_t i = 0; i < n; ++i) {
    if (best[i] < 0) continue;
    const SegmentNode cur = nodes[best[i]];
    for (std::size_t len = 1; len <= t.max_len && i + len <= n; ++len) {
      std::string syl = piece.substr(i, len);
      bool full = t.set.count(syl) > 0;
      bool abbr = !full && jianpin && t.by_prefix.count(syl) > 0;
      if (!full && !abbr) continue;
      SegmentNode next;
      next.count = cur.count + 1;
      next.score = cur.score + PairScore(op, cur.syls.empty() ? "" : cur.syls.back(), syl);
      next.lens = cur.lens;
      next.lens.push_back(len);
      next.syls = cur.syls;
      next.syls.push_back(syl);
      next.abbr_count = cur.abbr_count + (abbr ? 1 : 0);
      nodes.push_back(std::move(next));
      int ci = static_cast<int>(nodes.size()) - 1;
      int j = static_cast<int>(i + len);
      if (best[j] < 0 || CompareSegment(nodes[best[j]], nodes[ci]) > 0) best[j] = ci;
    }
  }

  int result = best[n];
  const std::size_t min_start = n > t.max_len ? n - t.max_len : 0;
  for (std::size_t i = min_start; i < n; ++i) {
    if (best[i] < 0) continue;
    std::string rest = piece.substr(i);
    if (!t.by_prefix.count(rest)) continue;
    const SegmentNode cur = nodes[best[i]];
    SegmentNode next;
    next.count = cur.count + 1;
    next.score = cur.score;
    next.lens = cur.lens;
    next.lens.push_back(rest.size());
    next.syls = cur.syls;
    next.syls.push_back(rest);
    next.partial = true;
    next.abbr_count = cur.abbr_count;
    nodes.push_back(std::move(next));
    int ci = static_cast<int>(nodes.size()) - 1;
    if (result < 0 || CompareSegment(nodes[result], nodes[ci]) > 0) result = ci;
  }
  if (result < 0) return false;
  out = nodes[result];
  return true;
}

std::vector<SegmentNode> SegmentPieceKBest(const std::string& piece, const PinyinOptions& op,
                                           int k) {
  const auto& t = Table();
  const std::size_t n = piece.size();
  std::vector<std::vector<SegmentNode>> best(n + 1);
  best[0].push_back(SegmentNode{});
  for (std::size_t i = 0; i < n; ++i) {
    auto& nodes = best[i];
    if (nodes.empty()) continue;
    std::sort(nodes.begin(), nodes.end(),
              [](const SegmentNode& a, const SegmentNode& b) { return CompareSegment(a, b) < 0; });
    if (static_cast<int>(nodes.size()) > k) nodes.resize(k);
    for (const auto& cur : nodes) {
      for (std::size_t len = 1; len <= t.max_len && i + len <= n; ++len) {
        std::string syl = piece.substr(i, len);
        if (!t.set.count(syl)) continue;
        SegmentNode next;
        next.count = cur.count + 1;
        next.score = cur.score + PairScore(op, cur.syls.empty() ? "" : cur.syls.back(), syl);
        next.lens = cur.lens;
        next.lens.push_back(len);
        next.syls = cur.syls;
        next.syls.push_back(syl);
        next.abbr_count = cur.abbr_count;
        best[i + len].push_back(std::move(next));
      }
    }
  }
  std::vector<SegmentNode> out;
  std::unordered_set<std::string> seen;
  auto& end = best[n];
  std::sort(end.begin(), end.end(),
            [](const SegmentNode& a, const SegmentNode& b) { return CompareSegment(a, b) < 0; });
  for (const auto& node : end) {
    std::string key;
    for (auto l : node.lens) key += std::to_string(l) + ",";
    if (seen.count(key)) continue;
    seen.insert(key);
    out.push_back(node);
    if (static_cast<int>(out.size()) >= k) break;
  }
  return out;
}

// Fuzzy syllable variants (generate_fuzzy_pinyin in the node engine): swap the initial
// between the retroflex/plain pairs and the final between the nasal pairs.
std::vector<std::string> FuzzyVariants(const std::string& syl) {
  static const char* kInitials[] = {"zh", "ch", "sh", "b", "p", "m", "f", "d", "t", "n",
                                    "l",  "g",  "k",  "h", "j", "q", "x", "r", "z", "c",
                                    "s",  "y",  "w"};
  static const std::unordered_map<std::string, std::string> kInitialMap = {
      {"c", "ch"}, {"ch", "c"}, {"z", "zh"}, {"zh", "z"}, {"s", "sh"}, {"sh", "s"}};
  static const std::unordered_map<std::string, std::string> kFinalMap = {
      {"an", "ang"},  {"ang", "an"},  {"en", "eng"},  {"eng", "en"},
      {"in", "ing"},  {"ing", "in"},  {"uan", "uang"}, {"uang", "uan"}};
  std::string initial;
  for (const char* candidate : kInitials) {
    const std::string prefix(candidate);
    if (syl.rfind(prefix, 0) == 0) {
      initial = prefix;
      break;
    }
  }
  const std::string final = syl.substr(initial.size());
  std::vector<std::string> out;
  std::unordered_set<std::string> seen = {syl};
  std::vector<std::string> initials = {initial};
  auto init_swap = kInitialMap.find(initial);
  if (init_swap != kInitialMap.end()) initials.push_back(init_swap->second);
  std::vector<std::string> finals = {final};
  auto final_swap = kFinalMap.find(final);
  if (final_swap != kFinalMap.end()) finals.push_back(final_swap->second);
  for (const auto& i : initials) {
    for (const auto& j : finals) {
      if (i.empty() || j.empty()) continue;
      const std::string variant = i + j;
      if (seen.insert(variant).second) out.push_back(variant);
    }
  }
  return out;
}

std::string InitialOf(const std::string& syl) {
  static const char* kInitials[] = {"zh", "ch", "sh", "b", "p", "m", "f", "d", "t", "n",
                                    "l",  "g",  "k",  "h", "j", "q", "x", "r", "z", "c",
                                    "s",  "y",  "w"};
  for (const char* init : kInitials) {
    const std::string prefix(init);
    if (syl.rfind(prefix, 0) == 0) return prefix;
  }
  return {};
}

// 自然码 double-pinyin: two keys per syllable (the only scheme wired to settings in the
// node backend: settings.shuangpin ? "自然码" : false).
struct ShuangpinTables {
  std::unordered_map<std::string, std::string> code_to_syllable;
  std::unordered_map<std::string, std::string> raw;
};

const ShuangpinTables& Ziranma() {
  static const ShuangpinTables tables = [] {
    ShuangpinTables out;
    out.raw = {{"a", "aa"},   {"ai", "ai"}, {"an", "an"},  {"ang", "ah"},
               {"ao", "ao"},  {"e", "ee"},  {"ei", "ei"},  {"en", "en"},
               {"eng", "eg"}, {"er", "er"}, {"o", "oo"},   {"ou", "ou"}};
    const std::unordered_map<std::string, std::string> initials = {
        {"zh", "v"}, {"ch", "i"}, {"sh", "u"}};
    const std::unordered_map<std::string, std::string> finals = {
        {"iu", "q"},   {"ia", "w"},   {"ua", "w"},   {"e", "e"},    {"uan", "r"},
        {"ue", "t"},   {"ve", "t"},   {"ing", "y"},  {"uai", "y"},  {"u", "u"},
        {"i", "i"},    {"o", "o"},    {"uo", "o"},   {"un", "p"},   {"a", "a"},
        {"iong", "s"}, {"ong", "s"},  {"iang", "d"}, {"uang", "d"}, {"en", "f"},
        {"eng", "g"},  {"ang", "h"},  {"an", "j"},   {"ao", "k"},   {"ai", "l"},
        {"ei", "z"},   {"ie", "x"},   {"iao", "c"},  {"ui", "v"},   {"v", "v"},
        {"ou", "b"},   {"in", "n"},   {"ian", "m"}};
    for (const char* s : kRealPinyin) {
      const std::string syl(s);
      auto raw = out.raw.find(syl);
      if (raw != out.raw.end()) {
        out.code_to_syllable.emplace(raw->second, syl);
        continue;
      }
      const std::string initial = InitialOf(syl);
      const std::string final = syl.substr(initial.size());
      auto si = initials.find(initial);
      auto fi = finals.find(final);
      const std::string ds = si != initials.end() ? si->second : initial;
      const std::string dy = fi != finals.end() ? fi->second : final;
      if (ds.size() + dy.size() != 2) continue;
      out.code_to_syllable.emplace(ds + dy, syl);
    }
    return out;
  }();
  return tables;
}

std::vector<ZiIndAndKey> ShuangpinGroup(const std::string& key, const std::string& syl,
                                        bool fuzzy) {
  std::vector<ZiIndAndKey> group;
  group.push_back({syl, key, syl});
  if (fuzzy) {
    for (const auto& variant : FuzzyVariants(syl)) {
      if (variant == syl) continue;
      group.push_back({variant, key, variant});
    }
  }
  return group;
}

std::vector<PinyinSegmentation> ShuangpinSegmentations(const std::string& keys,
                                                       const PinyinOptions& op) {
  const auto& tables = Ziranma();
  ZiIndL groups;
  std::size_t pos = 0;
  const std::size_t n = keys.size();
  int guard = 0;
  while (pos < n && guard++ < static_cast<int>(n) * 3) {
    if (keys[pos] == '\'') {
      groups.push_back({{"*", "'", "*"}});
      ++pos;
      continue;
    }
    if (pos + 2 <= n) {
      auto it = tables.code_to_syllable.find(keys.substr(pos, 2));
      if (it != tables.code_to_syllable.end()) {
        groups.push_back(ShuangpinGroup(keys.substr(pos, 2), it->second, op.fuzzy));
        pos += 2;
        continue;
      }
    }
    const std::string one = keys.substr(pos, 1);
    if (kSingleLetter.count(one)) {
      std::vector<ZiIndAndKey> group = ShuangpinGroup(one, one, false);
      auto it = Table().by_prefix.find(one);
      if (it != Table().by_prefix.end()) {
        for (const auto& py : it->second) {
          bool duplicate = false;
          for (const auto& item : group) {
            if (item.ind == py) {
              duplicate = true;
              break;
            }
          }
          if (!duplicate) group.push_back({py, one, one});
        }
      }
      groups.push_back(std::move(group));
      ++pos;
      continue;
    }
    // Half-typed tail: expand the remaining prefix as a partial syllable.
    const std::string rest = keys.substr(pos);
    std::vector<ZiIndAndKey> group;
    auto it = Table().by_prefix.find(rest);
    if (it != Table().by_prefix.end()) {
      for (const auto& py : it->second) group.push_back({py, rest, rest});
    }
    if (group.empty()) group.push_back({rest, rest, rest});
    groups.push_back(std::move(group));
    pos = n;
  }
  std::vector<PinyinSegmentation> out;
  if (!groups.empty()) {
    out.push_back({std::move(groups), SegmentationKind::Primary, keys.size()});
  }
  return out;
}

std::vector<ZiIndAndKey> SegmentExpansions(const std::string& piece, const SegmentNode& seg,
                                           std::size_t idx, const PinyinOptions& op) {
  const auto& t = Table();
  const std::string& syl = seg.syls[idx];
  std::size_t pos = 0;
  for (std::size_t i = 0; i < idx; ++i) pos += seg.lens[i];
  std::string key = piece.substr(pos, seg.lens[idx]);
  bool is_tail = idx == seg.syls.size() - 1;
  std::vector<ZiIndAndKey> ll;
  if ((is_tail && seg.partial) || !t.set.count(syl)) {
    auto it = t.by_prefix.find(syl);
    if (it != t.by_prefix.end()) {
      for (const auto& py : it->second) ll.push_back({py, key, syl});
    }
    return ll;
  }
  ll.push_back({syl, key, syl});
  if (op.fuzzy) {
    for (const auto& py : FuzzyVariants(syl)) {
      if (py == syl) continue;
      bool duplicate = false;
      for (const auto& item : ll) {
        if (item.ind == py) {
          duplicate = true;
          break;
        }
      }
      if (!duplicate) ll.push_back({py, key, py});
    }
  }
  if (kSingleLetter.count(syl)) {
    auto it = t.by_prefix.find(syl);
    if (it != t.by_prefix.end()) {
      for (const auto& py : it->second) ll.push_back({py, key, syl});
    }
  }
  return ll;
}

ZiIndL BuildSegmentGroups(const std::string& piece, const SegmentNode& seg,
                          const PinyinOptions& op) {
  ZiIndL groups;
  for (std::size_t idx = 0; idx < seg.syls.size(); ++idx) {
    groups.push_back(SegmentExpansions(piece, seg, idx, op));
  }
  return groups;
}

const double kUnigramWeight = 0.3;

std::vector<std::vector<std::string>> ExpansionPaths(const ZiIndL& expansions,
                                                     const PinyinOptions& op, int limit) {
  const int beam_width = 32;
  struct State {
    std::vector<std::string> syls;
    std::string last;
    double score = 0;
  };
  std::vector<State> states(1);
  for (const auto& items : expansions) {
    std::unordered_map<std::string, State> next;
    for (const auto& st : states) {
      for (const auto& item : items) {
        const std::string& syl = item.ind;
        double score = st.score +
                       kUnigramWeight * (op.syllable_score ? op.syllable_score(syl) : 0.0) +
                       PairScore(op, st.last, syl);
        std::string key;
        for (const auto& s : st.syls) key += s + " ";
        key += syl;
        auto it = next.find(key);
        if (it == next.end() || score > it->second.score) {
          State ns;
          ns.syls = st.syls;
          ns.syls.push_back(syl);
          ns.last = syl;
          ns.score = score;
          next[key] = std::move(ns);
        }
      }
    }
    states.clear();
    for (auto& entry : next) states.push_back(std::move(entry.second));
    std::sort(states.begin(), states.end(),
              [](const State& a, const State& b) { return a.score > b.score; });
    if (static_cast<int>(states.size()) > beam_width) states.resize(beam_width);
    if (states.empty()) return {};
  }
  std::vector<std::vector<std::string>> out;
  for (std::size_t i = 0; i < states.size() && static_cast<int>(i) < limit; ++i) {
    out.push_back(states[i].syls);
  }
  return out;
}

ZiIndL ComboGroups(const std::string& piece, const SegmentNode& seg,
                   const std::vector<std::string>& combo) {
  const auto& t = Table();
  std::size_t pos = 0;
  ZiIndL groups;
  for (std::size_t idx = 0; idx < combo.size(); ++idx) {
    std::string key = piece.substr(pos, seg.lens[idx]);
    pos += seg.lens[idx];
    const std::string& typed = seg.syls[idx];
    groups.push_back({{combo[idx], key, t.set.count(typed) ? combo[idx] : typed}});
  }
  return groups;
}

struct GroupsWithCombos {
  ZiIndL groups;
  std::vector<std::vector<std::string>> combos;
};

GroupsWithCombos BuildGroupsWithCombos(const std::string& piece, const SegmentNode& seg,
                                       const PinyinOptions& op, int combo_limit) {
  ZiIndL expansions;
  for (std::size_t idx = 0; idx < seg.syls.size(); ++idx) {
    expansions.push_back(SegmentExpansions(piece, seg, idx, op));
  }
  if (combo_limit <= 0 || !(seg.partial || seg.abbr_count > 0)) {
    return {expansions, {}};
  }
  auto paths = ExpansionPaths(expansions, op, combo_limit + 1);
  std::vector<std::string> primary = paths.empty() ? seg.syls : paths[0];
  ZiIndL groups;
  for (std::size_t idx = 0; idx < expansions.size(); ++idx) {
    auto items = expansions[idx];
    if (idx < primary.size()) {
      auto at = std::find_if(items.begin(), items.end(),
                             [&](const ZiIndAndKey& v) { return v.ind == primary[idx]; });
      if (at != items.end() && at != items.begin()) {
        ZiIndAndKey moved = *at;
        items.erase(at);
        items.insert(items.begin(), moved);
      }
    }
    groups.push_back(std::move(items));
  }
  std::vector<std::vector<std::string>> combos;
  for (std::size_t i = 1; i < paths.size(); ++i) combos.push_back(paths[i]);
  return {groups, combos};
}

// Typos: normalize iou/uei/uen, then (depending on mode) adjacent swaps, doubled letters,
// inserted/dropped letters — correctedSegmentations() in keys_to_pinyin.ts.
struct CorrectionVariant {
  std::string text;
  int priority = 0;
};

std::vector<CorrectionVariant> CorrectionVariants(const std::string& piece,
                                                  const std::string& mode) {
  std::unordered_map<std::string, int> found;
  const auto push = [&](const std::string& text, int priority) {
    if (text.empty() || text == piece) return;
    auto it = found.find(text);
    if (it == found.end() || priority < it->second) found[text] = priority;
  };
  static const std::pair<const char*, const char*> kNormalizations[] = {
      {"iou", "iu"}, {"uei", "ui"}, {"uen", "un"}};
  for (const auto& [from, to] : kNormalizations) {
    const std::string f(from), t(to);
    for (std::size_t i = 0; i + f.size() <= piece.size(); ++i) {
      if (piece.compare(i, f.size(), f) != 0) continue;
      push(piece.substr(0, i) + t + piece.substr(i + f.size()), 0);
    }
  }
  const auto sorted = [&]() {
    std::vector<CorrectionVariant> out;
    out.reserve(found.size());
    for (const auto& entry : found) out.push_back({entry.first, entry.second});
    std::sort(out.begin(), out.end(), [](const CorrectionVariant& a, const CorrectionVariant& b) {
      if (a.priority != b.priority) return a.priority < b.priority;
      return a.text.size() < b.text.size();
    });
    return out;
  };
  if (mode == "normalize") return sorted();
  for (std::size_t i = 0; i + 1 < piece.size(); ++i) {
    if (piece[i] == piece[i + 1]) continue;
    std::string copy = piece;
    std::swap(copy[i], copy[i + 1]);
    push(copy, 1);
  }
  for (std::size_t i = 0; i + 1 < piece.size(); ++i) {
    if (piece[i] != piece[i + 1]) continue;
    push(piece.substr(0, i) + piece.substr(i + 1), 2);
  }
  if (mode == "shallow") return sorted();
  static const char* kInsertable = "aeioungh";
  for (std::size_t i = 0; i <= piece.size(); ++i) {
    for (const char* c = kInsertable; *c != '\0'; ++c) {
      push(piece.substr(0, i) + *c + piece.substr(i), 3);
    }
  }
  for (std::size_t i = 0; i < piece.size(); ++i) {
    push(piece.substr(0, i) + piece.substr(i + 1), 4);
  }
  return sorted();
}

// At most one corrected segmentation, and never with more syllables than the base reading.
std::vector<PinyinSegmentation> CorrectedSegmentations(const std::string& piece,
                                                       const PinyinOptions& op,
                                                       const SegmentNode* base_seg) {
  if (piece.size() > 16) return {};
  const std::string mode =
      base_seg != nullptr ? "normalize" : (piece.size() <= 12 ? "thorough" : "shallow");
  std::vector<PinyinSegmentation> out;
  std::unordered_set<std::string> seen;
  for (const auto& variant : CorrectionVariants(piece, mode)) {
    SegmentNode seg;
    if (!SegmentPiece(variant.text, op, false, seg) || seg.partial) continue;
    if (base_seg != nullptr && seg.count > base_seg->count) continue;
    std::string key;
    for (const auto& syl : seg.syls) key += syl + "'";
    if (!seen.insert(key).second) continue;
    out.push_back({BuildSegmentGroups(variant.text, seg, op), SegmentationKind::Corrected,
                   piece.size()});
    break;
  }
  return out;
}

std::vector<PinyinSegmentation> SinglePieceSegmentations(const std::string& piece,
                                                         const PinyinOptions& op) {
  const int max_seg = std::max(1, op.max_segmentations);
  const bool jianpin = op.jianpin;
  SegmentNode full_seg;
  bool has_full = !piece.empty() && SegmentPiece(piece, op, false, full_seg);
  SegmentNode jp_seg;
  bool has_jp = !piece.empty() && jianpin && !has_full && SegmentPiece(piece, op, true, jp_seg);

  std::vector<PinyinSegmentation> out;
  if (has_full && !full_seg.partial) {
    out.push_back({BuildSegmentGroups(piece, full_seg, op), SegmentationKind::Primary, piece.size()});
    if (max_seg > 1) {
      std::unordered_set<std::string> seen;
      std::string fk;
      for (auto l : full_seg.lens) fk += std::to_string(l) + ",";
      seen.insert(fk);
      for (const auto& alt : SegmentPieceKBest(piece, op, max_seg + 1)) {
        if (alt.count != full_seg.count || alt.partial) continue;
        std::string key;
        for (auto l : alt.lens) key += std::to_string(l) + ",";
        if (seen.count(key)) continue;
        seen.insert(key);
        out.push_back({BuildSegmentGroups(piece, alt, op), SegmentationKind::Alternative, piece.size()});
        if (static_cast<int>(out.size()) >= max_seg) break;
      }
    }
  } else if (has_full) {
    int combo_limit = full_seg.syls.size() == 1 ? 8 : 4;
    auto gc = BuildGroupsWithCombos(piece, full_seg, op, combo_limit);
    out.push_back({gc.groups, SegmentationKind::Primary, piece.size()});
    for (const auto& combo : gc.combos) {
      out.push_back({ComboGroups(piece, full_seg, combo), SegmentationKind::Alternative, piece.size()});
    }
  } else if (has_jp) {
    int combo_limit = jp_seg.syls.size() == 1 ? 8 : 4;
    auto gc = BuildGroupsWithCombos(piece, jp_seg, op, combo_limit);
    out.push_back({gc.groups, SegmentationKind::Primary, piece.size()});
    for (const auto& combo : gc.combos) {
      out.push_back({ComboGroups(piece, jp_seg, combo), SegmentationKind::Alternative, piece.size()});
    }
  }

  if (op.auto_correct && !piece.empty() && !(has_full && full_seg.partial)) {
    auto corrections =
        CorrectedSegmentations(piece, op, has_full && !full_seg.partial ? &full_seg : nullptr);
    if (!corrections.empty()) {
      if (out.empty()) return corrections;
      // A jianpin reading with more syllables than the correction is usually noise
      // (jign -> j+i+g+n); prefer the correction outright.
      if (has_jp && corrections[0].groups.size() < jp_seg.syls.size()) return corrections;
      for (auto& correction : corrections) out.push_back(std::move(correction));
    }
  }
  return out;
}

std::vector<std::string> SplitPieces(const std::string& keys) {
  std::vector<std::string> pieces;
  std::size_t start = 0;
  while (true) {
    std::size_t pos = keys.find(kSplitKey, start);
    if (pos == std::string::npos) {
      pieces.push_back(keys.substr(start));
      break;
    }
    pieces.push_back(keys.substr(start, pos - start));
    start = pos + 1;
  }
  return pieces;
}

ZiIndL KeysToPinyinDp(const std::string& keys, const PinyinOptions& op, bool& ok) {
  ZiIndL groups;
  auto pieces = SplitPieces(keys);
  for (std::size_t idx = 0; idx < pieces.size(); ++idx) {
    const std::string& piece = pieces[idx];
    bool is_last = idx == pieces.size() - 1;
    if (piece.empty()) {
      if (!is_last) groups.push_back({{"*", kSplitKey, "*"}});
      continue;
    }
    SegmentNode seg;
    if (!SegmentPiece(piece, op, op.jianpin, seg)) {
      ok = false;
      return {};
    }
    ZiIndL seg_groups = BuildSegmentGroups(piece, seg, op);
    if (!is_last && !seg_groups.empty()) {
      for (auto& item : seg_groups.back()) item.key += kSplitKey;
    }
    for (auto& g : seg_groups) groups.push_back(std::move(g));
  }
  ok = true;
  return groups;
}

}  // namespace

std::vector<PinyinSegmentation> PinyinSegmentations(const std::string& keys,
                                                    const PinyinOptions& op) {
  if (!keys.empty() && keys[0] == '\'') return {};
  if (op.shuangpin) return ShuangpinSegmentations(keys, op);
  auto pieces = SplitPieces(keys);
  if (pieces.size() == 1) return SinglePieceSegmentations(keys, op);
  bool ok = false;
  ZiIndL groups = KeysToPinyinDp(keys, op, ok);
  if (!ok) return {};
  return {{groups, SegmentationKind::Primary, keys.size()}};
}

ZiIndL KeysToPinyin(const std::string& keys, const PinyinOptions& op) {
  auto segs = PinyinSegmentations(keys, op);
  return segs.empty() ? ZiIndL{} : segs[0].groups;
}

bool IsPinyinSyllable(const std::string& s) { return Table().set.count(s) > 0; }
bool IsPinyinPrefix(const std::string& s) { return Table().by_prefix.count(s) > 0; }

std::size_t MaxPinyinSyllableLen() { return Table().max_len; }

bool IsFullPinyin(const std::string& piece) {
  if (piece.empty()) return false;
  PinyinOptions op;
  SegmentNode seg;
  return SegmentPiece(piece, op, false, seg) && !seg.partial;
}

bool IsPinyinCorrectable(const std::string& piece) {
  if (piece.size() < 2 || piece.size() > 16) return false;
  static std::unordered_map<std::string, bool> cache;
  auto it = cache.find(piece);
  if (it != cache.end()) return it->second;
  const std::string mode = piece.size() <= 12 ? "thorough" : "shallow";
  bool result = false;
  PinyinOptions op;
  for (const auto& variant : CorrectionVariants(piece, mode)) {
    SegmentNode seg;
    if (SegmentPiece(variant.text, op, false, seg) && !seg.partial) {
      result = true;
      break;
    }
  }
  if (cache.size() >= 4096) cache.clear();
  cache[piece] = result;
  return result;
}

}  // namespace llm_ime
