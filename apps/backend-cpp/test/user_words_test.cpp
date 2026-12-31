// User lexicon v2 tests (spec docs/superpowers/specs/2026-12-13-user-lexicon-design.md R4).
// Standalone main + assertions + non-zero exit code, mirroring dict_test/cand_test.
// Usage: ime_user_words_test <assets dir> [--dump-golden]
#define NOMINMAX
#include <windows.h>

#include <psapi.h>

#include <algorithm>
#include <atomic>
#include <chrono>
#include <cmath>
#include <condition_variable>
#include <cstdio>
#include <cstdlib>
#include <filesystem>
#include <fstream>
#include <memory>
#include <mutex>
#include <sstream>
#include <string>
#include <thread>
#include <unordered_set>
#include <utility>
#include <vector>

#include "backend.h"
#include "candidates.h"
#include "char_index.h"
#include "dict.h"
#include "english.h"
#include "json.h"
#include "mixed_candidates.h"
#include "mixed_input.h"
#include "pinyin.h"
#include "user_lexicon.h"
#include "utf8.h"

using namespace llm_ime;

namespace llm_ime {

// White-box access for the persistence/backoff tests (backend.h declares and
// friends this struct; context_test.cpp defines its own for other members).
struct BackendTestAccess {
  static void LearnWord(Backend& b, const std::string& word, int count) {
    std::lock_guard<std::mutex> guard(b.mu_);
    b.user_lexicon_.counts_mut()[word] = count;
  }
  static void MarkDirty(Backend& b) { b.MarkUserWordsDirty(); }
  static void SetPath(Backend& b, const std::string& path) {
    std::lock_guard<std::mutex> guard(b.mu_);
    b.user_words_path_ = path;
  }
  static void SetFlushTimeout(Backend& b, std::chrono::milliseconds timeout) {
    (void)b;
    SetUserWordsFlushTimeoutForTest(timeout);
  }
  static bool WaitFailure(Backend& b, std::chrono::milliseconds timeout) {
    return WaitFailures(b, 1, timeout);
  }
  static bool WaitFailures(Backend& b, int failures, std::chrono::milliseconds timeout) {
    std::unique_lock<std::mutex> lock(b.persist_mu_);
    return b.persist_cv_.wait_for(lock, timeout,
                                 [&] { return b.persist_failures_ >= failures; });
  }
  // Waits until the writer is neither busy nor holding unsaved state (a
  // successful write leaves both false); the caller then reads the file.
  static bool WaitPersisted(Backend& b, std::chrono::milliseconds timeout) {
    std::unique_lock<std::mutex> lock(b.persist_mu_);
    return b.persist_cv_.wait_for(lock, timeout,
                                 [&] { return !b.persist_dirty_ && !b.persist_busy_; });
  }
  // True when another thread holds persist_write_mu_ (try_lock fails). The
  // mutex is non-recursive, so this must run on a different thread than the
  // writer - the G5 hook hands the probe over to the test thread.
  static bool WriteMuHeldByWriter(Backend& b) {
    std::unique_lock<std::mutex> probe(b.persist_write_mu_, std::try_to_lock);
    return !probe.owns_lock();
  }
  struct PersistState {
    int failures = 0;
    bool dirty = false;
  };
  static PersistState State(Backend& b) {
    std::lock_guard<std::mutex> guard(b.persist_mu_);
    return {b.persist_failures_, b.persist_dirty_};
  }
  // True when a writer waiting on mu_ already holds persist_write_mu_: probes
  // the required lock order (persist_write_mu_ -> mu_) from a try_lock.
  static bool WriteHoldsWriteLockWhileWaitingForMu(Backend& b) {
    std::unique_lock<std::mutex> mu_hold(b.mu_);
    std::atomic<bool> started{false};
    std::thread writer([&] {
      started = true;
      b.WriteUserWords();
    });
    while (!started) std::this_thread::yield();
    bool blocked = false;
    for (int i = 0; i < 200 && !blocked; ++i) {
      std::unique_lock<std::mutex> probe(b.persist_write_mu_, std::try_to_lock);
      blocked = !probe.owns_lock();
      if (!blocked) std::this_thread::sleep_for(std::chrono::milliseconds(10));
    }
    mu_hold.unlock();
    writer.join();
    return blocked;
  }
  // Blocks the writer on persist_write_mu_, then checks Flush gives up at its
  // timeout instead of waiting forever. Flush runs on a helper thread with a
  // watchdog: a Flush that degenerates to an unbounded wait FAILS the test
  // instead of hanging the whole process. Releasing the held lock afterwards
  // lets a stuck Flush finish so the helper can be joined.
  static bool FlushTimesOutWhileWriterBlocked(Backend& b) {
    std::unique_lock<std::mutex> hold(b.persist_write_mu_);
    b.MarkUserWordsDirty();
    {
      std::unique_lock<std::mutex> lock(b.persist_mu_);
      if (!b.persist_cv_.wait_for(lock, std::chrono::seconds(2), [&] { return b.persist_busy_; })) {
        return false;
      }
    }
    SetUserWordsFlushTimeoutForTest(std::chrono::milliseconds(100));
    std::atomic<bool> finished{false};
    std::atomic<bool> result{true};
    std::thread flush([&] {
      result = b.FlushUserWords();
      finished = true;
    });
    bool bounded = false;
    for (int i = 0; i < 500 && !bounded; ++i) {  // watchdog: up to 5 s
      bounded = finished;
      if (!bounded) std::this_thread::sleep_for(std::chrono::milliseconds(10));
    }
    hold.unlock();
    flush.join();
    return bounded && !result;
  }
};

}  // namespace llm_ime

namespace {

int g_failures = 0;

void Expect(bool ok, const std::string& what) {
  if (!ok) {
    ++g_failures;
    std::printf("FAIL: %s\n", what.c_str());
  }
}

void ExpectNear(double actual, double expected, double eps, const std::string& what) {
  if (std::fabs(actual - expected) > eps) {
    ++g_failures;
    std::printf("FAIL: %s (actual=%.17g expected=%.17g eps=%g)\n", what.c_str(), actual, expected,
                eps);
  }
}

double NowMs() {
  return std::chrono::duration<double, std::milli>(
             std::chrono::steady_clock::now().time_since_epoch())
      .count();
}

double P95(std::vector<double> samples) {
  std::sort(samples.begin(), samples.end());
  if (samples.empty()) return 0;
  const std::size_t idx = static_cast<std::size_t>(std::ceil(0.95 * samples.size())) - 1;
  return samples[std::min(idx, samples.size() - 1)];
}

std::string ReadText(const std::string& path) {
  std::ifstream in(path, std::ios::binary);
  std::stringstream buffer;
  buffer << in.rdbuf();
  return buffer.str();
}

void WriteText(const std::string& path, const std::string& text) {
  std::ofstream out(path, std::ios::binary | std::ios::trunc);
  out << text;
}

std::string JoinWords(const SegmentedPath& path) {
  std::string out;
  for (const auto& w : path.words) out += w;
  return out;
}

std::vector<std::string> PrimarySyllables(const std::vector<PinyinSegmentation>& segs) {
  std::vector<std::string> out;
  if (segs.empty()) return out;
  for (const auto& group : segs[0].groups) {
    if (group.empty() || group[0].ind.empty()) return {};
    out.push_back(group[0].ind);
  }
  return out;
}

std::string DumpCandidates(const std::vector<Candidate>& cands) {
  std::ostringstream out;
  for (const auto& c : cands) {
    char buf[64];
    std::snprintf(buf, sizeof(buf), "%.17g", c.score);
    out << c.word << "|" << buf << "\n";
  }
  return out.str();
}

const Candidate* FindCand(const std::vector<Candidate>& cands, const std::string& word) {
  for (const auto& c : cands) {
    if (c.word == word) return &c;
  }
  return nullptr;
}

std::size_t IndexOf(const std::vector<Candidate>& cands, const std::string& word) {
  for (std::size_t i = 0; i < cands.size(); ++i) {
    if (cands[i].word == word) return i;
  }
  return static_cast<std::size_t>(-1);
}

std::size_t PairCount(const UserLexicon& lex) {
  std::size_t total = 0;
  for (const auto& entry : lex.ngrams()) total += entry.second.size();
  return total;
}

// Full-precision constants (spec R3-2): q1=log10(2)/2, f=1+B_NG*q1, f2=f*f.
const double kQ1 = std::log10(2.0) / 2.0;
const double kF1 = 1.0 + UserLexicon::kNGramBNG * kQ1;
const double kF2 = kF1 * kF1;

// ---------------------------------------------------------------------------
// Shared fixtures (derived from the live assets; premises asserted at runtime).
// ---------------------------------------------------------------------------

struct Suite {
  std::string assets;
  std::string tmp;
  Dict dict;
  CharIndex ci;
  EnglishLexicon english;
  PinyinOptions op;
  std::unique_ptr<CandidateEngine> engine;
  std::vector<std::string> homophone_syllables;
  std::string homophone_keys;     // input producing homophone_syllables
  std::string dict_word;          // best dict sentence for the probed key
  std::string homophone_word;     // within-margin 0.5 alternative reading
  std::string in_dict_word;       // word surface present in the dict
  std::string out_dict_word;      // valid learned-word shape absent from the dict
  std::string unknown_char_word;  // word whose reading gate fails (unknown char)
};

void LoadSuite(Suite& s, const std::string& assets) {
  s.assets = assets;
  s.tmp = (std::filesystem::temp_directory_path() / "ime_user_words_test").string();
  std::filesystem::remove_all(s.tmp);
  std::filesystem::create_directories(s.tmp);
  if (!s.dict.load(assets + "/dict/ms_dict.tsv")) {
    std::printf("dict load failed\n");
    std::exit(1);
  }
  if (!s.ci.load(assets + "/pinyin/8105.dict.yaml", assets + "/pinyin/41448.dict.yaml", s.dict)) {
    std::printf("char index load failed\n");
    std::exit(1);
  }
  s.op.syllable_pair_score = [&](const std::string& a, const std::string& b) {
    return s.dict.syllable_pair_score(a, b);
  };
  s.op.syllable_score = [&](const std::string& x) { return s.dict.syllable_score(x); };
  s.engine = std::make_unique<CandidateEngine>(s.dict, s.ci, nullptr);
}

std::string TempPath(const Suite& s, const std::string& name) { return s.tmp + "/" + name; }

// M32 fixtures: learned-word shape absent from the dict that also passes the
// ObserveCommit trans gate (trans(...).size() > 1).
std::string NonStaticGateWord(const Suite& s) {
  for (const auto& word : {std::string("龘龘"), std::string("赑赑"), std::string("㙞垚"),
                           std::string("𠻗𠻗"), std::string("犇甦"), std::string("囍囍")}) {
    if (!s.dict.contains_word(word) && s.ci.trans(word).size() > 1) return word;
  }
  return {};
}

void SetupDerived(Suite& s) {
  // Homophone pair probe: a key with >=2 dict paths whose runner-up is within 0.5.
  const std::vector<std::string> probe_keys = {
      "shijian", "nihao",  "zhongwen", "gongzuo", "yanjiu", "dianao",  "fangan",
      "yingjian", "jianmo", "zhizao",  "guanli",  "feiji",  "huoche",  "dianshi",
      "yinle",  "shufang", "cesuo",   "fanshu",   "gonglve", "zhongguo"};
  for (const auto& keys : probe_keys) {
    const auto syll = PrimarySyllables(PinyinSegmentations(keys, s.op));
    if (syll.size() < 2) continue;
    auto paths = s.dict.segment_sentence_k(syll, 4);
    if (paths.size() < 2) continue;
    const std::string best = JoinWords(paths[0]);
    for (std::size_t i = 1; i < paths.size(); ++i) {
      const std::string word = JoinWords(paths[i]);
      if (word != best && paths[i].cost - paths[0].cost <= 0.5 && Utf8Length(word) >= 2) {
        s.homophone_syllables = syll;
        s.homophone_keys = keys;
        s.dict_word = best;
        s.homophone_word = word;
        break;
      }
    }
    if (!s.homophone_word.empty()) break;
  }
  Expect(!s.homophone_word.empty(), "homophone probe: within-margin alternative found");
  // In-dict / out-of-dict / gate-failing word surfaces.
  for (const auto& word : {std::string("你好"), std::string("工作"), std::string("网络")}) {
    if (s.dict.contains_word(word)) {
      s.in_dict_word = word;
      break;
    }
  }
  Expect(!s.in_dict_word.empty(), "in-dict word probe");
  for (const auto& word :
       {std::string("龘龘"), std::string("赑赑"), std::string("㙞垚"), std::string("𠻗𠻗"),
        std::string("犇甦"), std::string("囍囍")}) {
    if (!s.dict.contains_word(word)) {
      s.out_dict_word = word;
      break;
    }
  }
  Expect(!s.out_dict_word.empty(), "out-of-dict word probe");
  for (const auto& word : {std::string("𻁉好"), std::string("龏你"), std::string("龘你")}) {
    if (s.ci.trans(word).empty()) {
      s.unknown_char_word = word;
      break;
    }
  }
  Expect(!s.unknown_char_word.empty(), "unknown-char word probe");
  Expect(s.ci.trans("你好").size() > 1, "gate premise: trans(你好) > 1");
}

// ---------------------------------------------------------------------------
// Mixed-fixture builders shared by T5b/T6.
// ---------------------------------------------------------------------------

MixedSplit MakeMixedSplit(const std::string& pinyin_text,
                          const std::vector<std::string>& syllables) {
  MixedSplit split;
  split.kind = MixedSplit::Kind::Mixed;
  split.keys = "ok" + pinyin_text;
  MixedSegment literal;
  literal.kind = MixedSegment::Kind::Literal;
  literal.text = "ok";
  literal.start = 0;
  literal.end = 2;
  MixedSegment pinyin;
  pinyin.kind = MixedSegment::Kind::Pinyin;
  pinyin.text = pinyin_text;
  pinyin.start = 2;
  pinyin.end = split.keys.size();
  pinyin.syllables = syllables;
  split.segments = {literal, pinyin};
  return split;
}

Candidate MakeCand(const std::string& word, double score,
                   const std::vector<std::string>& syllables, double model_prob) {
  Candidate cand;
  cand.word = word;
  cand.score = score;
  cand.pinyin = syllables;
  cand.consumed_keys = 5;
  cand.model_prob = model_prob;
  return cand;
}

// covering: dict sentence 0.99 + target 0.985 + competitor 0.995; tail "ok" hits the
// target with count 1 (critical rank: 0.985*f < 0.995 < 0.985*f^2).
std::vector<Candidate> BuildCriticalMixed(Suite& s, bool v2) {
  UserLexicon lex(v2);
  lex.AddNgram("ok", "ok拟好");
  const std::string tail = "ok";
  const auto split = MakeMixedSplit("nihao", {"ni", "hao"});
  const auto syll = s.homophone_syllables;
  MixedEnv env{s.dict,
               s.english,
               [syll](const std::string& keys, bool) {
                 if (keys != "nihao") return std::vector<Candidate>{};
                 return std::vector<Candidate>{MakeCand("拟好", 0.985, syll, -1),
                                               MakeCand("妮好", 0.995, syll, -1)};
               },
               [&s](const std::string& keys, bool no_correct) {
                 PinyinOptions op = s.op;
                 if (no_correct) op.auto_correct = false;
                 return PinyinSegmentations(keys, op);
               },
               &lex, &tail};
  return BuildMixedCandidates(split.keys, split, env);
}

// Homophone H (model_sentence, prob 0.9) vs saturated dict sentence 0.99*1.05. The
// pinyin run uses the probed key so PlanRun syllables/dict_word match the probe pair.
std::vector<Candidate> BuildPromotionMixed(Suite& s, bool v2) {
  UserLexicon lex(v2);
  for (int i = 0; i < 99; ++i) lex.AddNgram("ok", "ok" + s.dict_word);
  const std::string tail = "ok";
  const auto split = MakeMixedSplit(s.homophone_keys, s.homophone_syllables);
  const auto syll = s.homophone_syllables;
  MixedEnv env{s.dict,
               s.english,
               [&s, syll](const std::string& keys, bool) {
                 if (keys != s.homophone_keys) return std::vector<Candidate>{};
                 Candidate h = MakeCand(s.homophone_word, 0.9, syll, 0.9);
                 h.model_sentence = true;
                 return std::vector<Candidate>{h};
               },
               [&s](const std::string& keys, bool no_correct) {
                 PinyinOptions op = s.op;
                 if (no_correct) op.auto_correct = false;
                 return PinyinSegmentations(keys, op);
               },
               &lex, &tail};
  return BuildMixedCandidates(split.keys, split, env);
}

// Pure-path promotion with extra candidates (user-shaped, non-covering): full final
// order after promote + re-sort. R1 P1-3 requires full-output evidence, not just the
// promoted score.
std::string BuildPromotionPureDump(Suite& s, bool v2) {
  UserLexicon lex(v2);
  const auto& syll = s.homophone_syllables;
  std::vector<Candidate> cands;
  cands.push_back(MakeCand(s.dict_word, 0.99, syll, -1));
  Candidate h = MakeCand(s.homophone_word, 0.9, syll, 0.9);
  h.model_sentence = true;
  cands.push_back(h);
  cands.push_back(MakeCand(s.in_dict_word, 0.0002, {"ni"}, 0));
  PromoteHomophone(s.dict, syll, s.dict_word, cands, true, &lex);
  std::sort(cands.begin(), cands.end(),
            [](const Candidate& a, const Candidate& b) { return a.score > b.score; });
  return DumpCandidates(cands);
}

// Two equal-score covering candidates (neither is the dict word, so dedupe cannot
// mask the tie): DedupeAndSort tie -> word byte order (V2=1).
std::vector<Candidate> BuildTieMixed(Suite& s, bool v2) {
  UserLexicon lex(v2);
  const std::string tail = "ok";
  const auto split = MakeMixedSplit("nihao", {"ni", "hao"});
  const auto syll = s.homophone_syllables;
  MixedEnv env{s.dict,
               s.english,
               [syll](const std::string& keys, bool) {
                 if (keys != "nihao") return std::vector<Candidate>{};
                 return std::vector<Candidate>{MakeCand("拟好", 0.9, syll, -1),
                                               MakeCand("妮好", 0.9, syll, -1)};
               },
               [&s](const std::string& keys, bool no_correct) {
                 PinyinOptions op = s.op;
                 if (no_correct) op.auto_correct = false;
                 return PinyinSegmentations(keys, op);
               },
               &lex, &tail};
  return BuildMixedCandidates(split.keys, split, env);
}

// ---------------------------------------------------------------------------
// Goldens (captured from the V2=0 legacy path; --dump-golden prints them).
// ---------------------------------------------------------------------------

// Captured from the V2=0 legacy path (old code path by gating); --dump-golden prints them.
std::string kGoldenA = R"GOLDEN(你好|0.98999999999999999
泥嚎|0.59999999999999998
拟好|0.59999999999999998
你号|0.59999999999999998
你|0.00014778093583751276
呢|0.00014479647546838384
拟|0.00014216908614418113
尼|0.00014154265308300766
逆|0.00014013083339257628
妮|0.00013863158164829483
倪|0.00013862831664259771
疑|0.0001385490619721074
泥|0.00013825468554251594
腻|0.00013646404162357903
霓|0.00013458333029833005
祢|0.00013420860204268838
匿|0.00013384696952463673
溺|0.00013377108022369884
昵|0.00013214205905105479
铌|0.00013186241835436326
旎|0.00013168597375297103
坭|0.00013090314876150119
鲵|0.00012910222131843038
睨|0.00012883156217294406
猊|0.0001282020593673588
伲|0.00012695678267313386
麑|0.00012620210584860951
怩|0.00012333493393021562
)GOLDEN";
std::string kGoldenB = R"GOLDEN(你好啊|0.98999999999999999
你好|0.86442701125375554
泥嚎|0.59999999999999998
拟好|0.59999999999999998
你号|0.59999999999999998
你|0.00014778093583751276
呢|0.00014479647546838384
拟|0.00014216908614418113
尼|0.00014154265308300766
逆|0.00014013083339257628
妮|0.00013863158164829483
倪|0.00013862831664259771
疑|0.0001385490619721074
泥|0.00013825468554251594
腻|0.00013646404162357903
霓|0.00013458333029833005
祢|0.00013420860204268838
匿|0.00013384696952463673
溺|0.00013377108022369884
昵|0.00013214205905105479
铌|0.00013186241835436326
旎|0.00013168597375297103
坭|0.00013090314876150119
鲵|0.00012910222131843038
睨|0.00012883156217294406
猊|0.0001282020593673588
伲|0.00012695678267313386
麑|0.00012620210584860951
怩|0.00012333493393021562
)GOLDEN";
std::string kGoldenC = R"GOLDEN(ok妮好|0.995
ok你好|0.98999999999999999
ok拟好|0.98499999999999999
ok|0.5
oknihao|2.0000000000000002e-05
欧卡你好|1.0000000000000001e-05
)GOLDEN";
std::string kGoldenD = R"GOLDEN(ok你好|0.98999999999999999
ok拟好|0.90000000000000002
ok妮好|0.90000000000000002
ok|0.5
oknihao|2.0000000000000002e-05
欧卡你好|1.0000000000000001e-05
)GOLDEN";
std::string kGoldenE = R"GOLDEN(年回家|0.98999999999999999
年会见|0.98499999999999999
南海郡|0.97999999999999998
你好几|0.97499999999999998
女孩均|0.96999999999999997
女孩|0.88955649277574023
南海|0.88093773791400731
男孩|0.86851865029872566
你好|0.86442701125375554
年会|0.86050581417405292
您好|0.85624065560681384
农行|0.85495199338805861
农户|0.85452757626841758
内涵|0.8544120847538822
浓厚|0.84543905490202775
南航|0.84016061812619791
能耗|0.83749207614035015
年化|0.82782550164705582
脑海|0.82434439060242903
怒火|0.82212987540423743
年货|0.81914597826147351
难还|0.58999999999999997
泥嚎|0.58499999999999996
拟好|0.58499999999999996
你号|0.58499999999999996
捻回|0.57999999999999996
伱好|0.00020000000000000001
狃好|0.00020000000000000001
年|0.00014942495350253851
能|0.00014770821498488677
内|0.00014620039527936464
那|0.00014556904000932806
难|0.00014446993135705752
南|0.00014328561643991536
男|0.00014265820425388357
哪|0.00014221491656651365
宁|0.00014218057853037684
念|0.0001412805446256307
弄|0.00014089817546034683
奶|0.0001403533282440499
鸟|0.000139862520415019
乃|0.00013984290287411352
脑|0.00013954220057459707
农|0.00013953289540160756
闹|0.0001394136585519552
暖|0.00013924436501436206
尿|0.00013912507622893471
耐|0.00013897201690934942
浓|0.00013875409754051974
楠|0.00013874191877658626
粘|0.00013810791432076152
奈|0.00013774368719390843
娘|0.00013752286093946745
凝|0.00013635048282081348
拧|0.00013630666604838167
酿|0.00013615447425461202
黏|0.00013593999122993026
囊|0.00013585830401724187
挠|0.00013504634147362498
碾|0.00013457225352253962
恼|0.00013453030781348607
脓|0.00013427754555651747
瑙|0.00013415377445351781
侬|0.00013408865902592035
溺|0.00013377108022369884
狞|0.00013376651830458838
柠|0.00013375965439245066
喃|0.00013328138416886218
捻|0.00013318871959407496
撵|0.00013285900318919707
拈|0.00013252818865127261
脲|0.0001325215134663583
馕|0.00013149103387446681
孬|0.00013146369060316204
鼐|0.00013143992948814049
萘|0.00013132908289922651
淖|0.00013117939728675941
曩|0.00013115633302551507
泞|0.00013100154156925312
氖|0.00013062242783825934
垴|0.00013041322405715319
囡|0.00013038533945972919
佞|0.00013026193577496951
袅|0.00013013780564953244
甯|0.00013010543505857338
腩|0.00013002195640116261
馁|0.00012959162615626627
嬢|0.00012935075823404903
茑|0.00012905975722417217
哝|0.00012815609994425118
赧|0.00012749223440145516
秾|0.00012716613367686735
瀼|0.0001267208645317157
攮|0.00012575324006066659
囔|0.00012516051421138254
齉|0.00012477404293845788
𬪩|0.00012
內|6.7703635070440828e-05
鳥|6.3259021920708845e-05
孃|5.9503502618059602e-05
釀|5.9387135849301249e-05
煖|5.9237154446278841e-05
嬲|5.8156099944251189e-05
餒|5.6865971391405558e-05
憹|5.5040391110238639e-05
螚|5.4463111507820965e-05
奻|5.4089610754739965e-05
煗|5.3870385658536902e-05
渜|5.3334933930215621e-05
醸|5.3334933930215621e-05
腇|5.3334933930215621e-05
湪|5.2995585732868658e-05
脮|5.2044805377369984e-05
餪|5.1290128552845633e-05
㲌|5.0000000000000002e-05
䏻|5.0000000000000002e-05
䘅|5.0000000000000002e-05
𨃳|5.0000000000000002e-05
䖆|5.0000000000000002e-05
𪓃|5.0000000000000002e-05
䙇|5.0000000000000002e-05
㴰|5.0000000000000002e-05
𨶙|5.0000000000000002e-05
)GOLDEN";
std::string kGoldenF = R"GOLDEN(事件|1
时间|0.98999999999999999
你好|0.00020000000000000001
)GOLDEN";
std::string kGoldenG = R"GOLDEN(ok事件|1
ok时间|0.98999999999999999
ok|0.5
okshijian|2.0000000000000002e-05
欧凯时间|1.0000000000000001e-05
)GOLDEN";

void InitGoldens(Suite& s) {
  {
    UserLexicon lex(false);
    lex.counts_mut()["你好"] = 3;
    const std::string tail = "很好";
    kGoldenA = DumpCandidates(s.engine->generate("nihao", s.op, nullptr, nullptr, &lex, &tail));
  }
  {
    UserLexicon lex(false);
    lex.counts_mut()["你好"] = 1;
    lex.counts_mut()["拟好"] = 1;
    lex.counts_mut()["你好"] = 1;
    const std::string tail;
    kGoldenB = DumpCandidates(s.engine->generate("nihaoa", s.op, nullptr, nullptr, &lex, &tail));
  }
  kGoldenC = DumpCandidates(BuildCriticalMixed(s, false));
  kGoldenD = DumpCandidates(BuildTieMixed(s, false));
  {
    UserLexicon lex(false);
    for (const auto& w : {std::string("你好"), std::string("拟好"), std::string("你好"),
                          std::string("泥嚎"), std::string("你号"), std::string("伱好"),
                          std::string("狃好")}) {
      if (!s.ci.trans(w).empty()) lex.counts_mut()[w] = 1;
    }
    kGoldenE = DumpCandidates(s.engine->generate("nhj", s.op, nullptr, nullptr, &lex, nullptr));
  }
  kGoldenF = BuildPromotionPureDump(s, false);
  kGoldenG = DumpCandidates(BuildPromotionMixed(s, false));
}

// ---------------------------------------------------------------------------
// T1: prompt injection filter.
// ---------------------------------------------------------------------------

void TestT1(Suite& s) {
  std::unordered_map<std::string, int> counts;
  for (int i = 0; i < 60; ++i) {
    char name[8];
    std::snprintf(name, sizeof(name), "w%02d", i);
    counts[name] = 1 + (i % 3);
  }
  counts["w60"] = 5;
  auto top = UserLexicon::BuildPromptWords(counts, s.dict, 50, false);
  Expect(top.size() == 50, "T1 cap 50");
  Expect(!top.empty() && top[0] == "w60", "T1 count desc first");
  bool sorted = true;
  for (std::size_t i = 1; i < top.size(); ++i) {
    if (counts[top[i - 1]] < counts[top[i]] ||
        (counts[top[i - 1]] == counts[top[i]] && top[i - 1] > top[i])) {
      sorted = false;
    }
  }
  Expect(sorted, "T1 count desc / word asc order");
  // Distinct keys (q1x/q2x are ASCII, never in dict) — no overwrite with in_dict_word.
  std::unordered_map<std::string, int> mixed;
  mixed[s.in_dict_word] = 3;
  mixed[s.out_dict_word] = 2;
  mixed["q1x"] = 1;
  mixed["q2x"] = 1;
  auto filtered = UserLexicon::BuildPromptWords(mixed, s.dict, 50, true);
  const bool in_kept = std::find(filtered.begin(), filtered.end(), s.out_dict_word) != filtered.end();
  const bool dup_absent = std::find(filtered.begin(), filtered.end(), s.in_dict_word) == filtered.end();
  Expect(in_kept && dup_absent && filtered.size() == 3,
         "T1 filter keeps non-dict, drops static duplicates");
  auto unfiltered = UserLexicon::BuildPromptWords(mixed, s.dict, 50, false);
  Expect(unfiltered.size() == 4 && unfiltered[0] == s.in_dict_word,
         "T1 V2=0 unfiltered top-50 (old rule)");
  std::unordered_map<std::string, int> all_dup;
  all_dup[s.in_dict_word] = 9;
  all_dup["你好"] = 8;
  Expect(UserLexicon::BuildPromptWords(all_dup, s.dict, 50, true).empty(),
         "T1 all duplicates -> empty list");
}

// ---------------------------------------------------------------------------
// T2: StackDelta / NgramConfidence pure functions.
// ---------------------------------------------------------------------------

void TestT2() {
  ExpectNear(UserLexicon::StackDelta(0), 0.0, 1e-15, "T2 StackDelta(0)==0");
  ExpectNear(UserLexicon::StackDelta(-5), 0.0, 1e-15, "T2 StackDelta(neg)==0");
  double prev = 0.0;
  for (const int count : {1, 2, 3, 8, 100, 1000}) {
    const double delta = UserLexicon::StackDelta(count);
    Expect(delta >= prev - 1e-15, "T2 StackDelta monotonic");
    prev = delta;
  }
  ExpectNear(UserLexicon::StackDelta(100), 0.5, 1e-12, "T2 StackDelta(100)==0.5 bound");
  Expect(UserLexicon::StackDelta(1000) == UserLexicon::StackDelta(100),
         "T2 StackDelta(1000)==StackDelta(100) saturation");
  ExpectNear(UserLexicon::NgramConfidence(1), kQ1, 1e-15, "T2 q(1)==log10(2)/2");
  ExpectNear(UserLexicon::NgramConfidence(99), 1.0, 1e-15, "T2 q(99)==1 saturation");
  Expect(UserLexicon::NgramConfidence(1) <= UserLexicon::NgramConfidence(99), "T2 q monotonic");
}

// ---------------------------------------------------------------------------
// T3: n-gram learning (all available suffixes, gates, exclusions).
// ---------------------------------------------------------------------------

void TestT3(Suite& s) {
  {
    UserLexicon lex(true);
    Expect(lex.ObserveCommit("很好。", "你好", s.ci), "T3 gate passes for 你好");
    Expect(lex.counts().at("你好") == 1, "T3 counts_ incremented");
    Expect(lex.ngrams().size() == 3, "T3 three ctx keys");
    // s=3 suffix of a 3-char tail is the whole tail ("很好。"), never a 2-char key.
    Expect(lex.ngrams().at("。").count("你好") == 1, "T3 ctx-1 suffix");
    Expect(lex.ngrams().at("好。").count("你好") == 1, "T3 ctx-2 suffix");
    Expect(lex.ngrams().at("很好。").count("你好") == 1, "T3 ctx-3 suffix");
  }
  {
    UserLexicon lex(true);
    lex.ObserveCommit("很好", "你好", s.ci);
    Expect(lex.ngrams().size() == 2 && lex.ngrams().count("好") && lex.ngrams().count("很好"),
           "T3 2-char tail accumulates s=1,2 only");
  }
  {
    UserLexicon lex(true);
    lex.ObserveCommit("好", "你好", s.ci);
    Expect(lex.ngrams().size() == 1 && lex.ngrams().count("好"), "T3 1-char tail s=1 only");
  }
  {
    UserLexicon lex(true);
    lex.ObserveCommit("", "你好", s.ci);
    Expect(lex.counts().count("你好") == 1 && lex.ngrams().empty(), "T3 empty tail no n-grams");
  }
  {
    UserLexicon lex(true);
    Expect(!lex.ObserveCommit("很好", "你好呀你好呀你好呀", s.ci), "T3 9-char sentence rejected");
    Expect(!lex.ObserveCommit("很好", "你 好", s.ci), "T3 whitespace rejected");
    Expect(lex.counts().empty() && lex.ngrams().empty(), "T3 rejected leaves tables untouched");
  }
  {
    UserLexicon lex(true);
    Expect(!lex.ObserveCommit("很好。", s.unknown_char_word, s.ci), "T3 unknown-char gate fails");
    Expect(lex.counts().empty() && lex.ngrams().empty(), "T3 gate failure leaves both tables");
  }
  {
    UserLexicon lex(false);
    Expect(lex.ObserveCommit("很好。", "你好", s.ci), "T3 V2=0 gate passes");
    Expect(lex.counts().at("你好") == 1 && lex.ngrams().empty(), "T3 V2=0 count-only learning");
  }
}

// ---------------------------------------------------------------------------
// T4: capacity eviction and load trimming.
// ---------------------------------------------------------------------------

void TestT4(Suite& s) {
  {
    UserLexicon lex(true);
    for (char c = '1'; c <= '9'; ++c) lex.AddNgram("c", std::string(1, c));
    Expect(lex.ngrams().at("c").size() == 8, "T4 per-ctx cap 8");
    Expect(!lex.ngrams().at("c").count("1"), "T4 per-ctx evicts byte-min on tie");
    Expect(lex.ngrams().at("c").count("2") && lex.ngrams().at("c").count("9"),
           "T4 per-ctx keeps higher keys on tie");
    // State {2..9} all count 1. Bump "2" to 2 (no eviction), then overflow with a
    // fresh key "A" (> "9"): the smallest count (1) with byte-min key among {3..9}
    // is "3".
    lex.AddNgram("c", "2");
    Expect(lex.ngrams().at("c").size() == 8 && lex.ngrams().at("c").at("2") == 2,
           "T4 per-ctx bump without eviction");
    lex.AddNgram("c", "A");
    Expect(lex.ngrams().at("c").size() == 8 && !lex.ngrams().at("c").count("3") &&
               lex.ngrams().at("c").at("2") == 2 && lex.ngrams().at("c").count("9"),
           "T4 per-ctx evicts smallest count first");
  }
  {
    UserLexicon lex(true);
    for (int i = 0; i < 4095; ++i) lex.AddNgram(std::to_string(i), "n" + std::to_string(i));
    Expect(PairCount(lex) == 4095, "T4 pre-fill 4095");
    lex.AddNgram("z", "nz");
    Expect(PairCount(lex) == 4096, "T4 at cap no eviction");
    lex.AddNgram("y", "ny");
    Expect(PairCount(lex) == 4096, "T4 global cap 4096");
    Expect(!lex.ngrams().count("0") || !lex.ngrams().at("0").count("n0"),
           "T4 global evicts byte-min key");
    Expect(lex.ngrams().count("y") && lex.ngrams().at("y").count("ny"),
           "T4 global keeps just-inserted key");
    // R1 P1-2: eviction must not leave empty outer ctx keys (bounded outer memory,
    // and the longest-ctx query must not be shadowed by an empty key).
    Expect(lex.ngrams().size() == PairCount(lex), "T4 no empty outer ctx after eviction");
  }
  {
    // R1 P2-4: Load enforces the per-ctx cap deterministically (smallest count,
    // ties by next byte order): ctx "k" with 9 valid nexts loads as 8.
    std::string json = "{\"version\":2,\"words\":[],\"ngrams\":[";
    for (char c = '1'; c <= '9'; ++c) {
      json += "{\"ctx\":\"k\",\"next\":\"n";
      json += c;
      json += "\",\"count\":1},";
    }
    json += "{\"ctx\":\"z\",\"next\":\"nz\",\"count\":1}]}";
    const std::string path = TempPath(s, "t4_perctx_load.json");
    WriteText(path, json);
    UserLexicon lex(true);
    Expect(lex.Load(path), "T4 per-ctx load");
    Expect(lex.ngrams().at("k").size() == 8 && !lex.ngrams().at("k").count("n1") &&
               lex.ngrams().at("k").count("n2") && lex.ngrams().at("z").count("nz"),
           "T4 load per-ctx cap 8");
  }
  {
    // R1 P1-2 query side: an empty longest ctx is a miss and falls back to shorter.
    UserLexicon lex(true);
    lex.ngrams_mut()["zzq"] = {};
    lex.AddNgram("zq", "你好");
    std::vector<Candidate> hit = {MakeCand("你好", 0.5, {"ni", "hao"}, -1)};
    lex.ApplyNgramBoost(hit, "zzq");  // s=3 "zzq" empty -> miss; s=2 "zq" hit (count 1)
    ExpectNear(hit[0].score, 0.5 * kF1, 1e-12, "T4 empty-ctx fallback to shorter");
    std::vector<Candidate> miss = {MakeCand("你好", 0.5, {"ni", "hao"}, -1)};
    lex.ApplyNgramBoost(miss, "zzz");  // no keys at any length
    ExpectNear(miss[0].score, 0.5, 1e-15, "T4 all-miss no-op");
  }
  // 3-char ctx (load validates ctx length <= 3 UTF-8 chars), mixed radix.
  const auto ctx3 = [](int i) {
    std::string c;
    c += static_cast<char>('a' + i % 26);
    c += static_cast<char>('a' + (i / 26) % 26);
    c += static_cast<char>('a' + (i / 676) % 26);
    return c;
  };
  {
    // 4097 valid entries: trim keeps (count desc, key asc) top 4096.
    std::string json = "{\"version\":2,\"words\":[],\"ngrams\":[";
    for (int i = 0; i < 4096; ++i) {
      if (i) json += ",";
      json += "{\"ctx\":\"" + ctx3(i) + "\",\"next\":\"n" + std::to_string(i) + "\",\"count\":1}";
    }
    json += ",{\"ctx\":\"7aa\",\"next\":\"n7aa\",\"count\":5}";
    json += "]}";
    const std::string path = TempPath(s, "t4_trim.json");
    WriteText(path, json);
    UserLexicon lex(true);
    Expect(lex.Load(path), "T4 load 4097-entry file");
    Expect(PairCount(lex) == 4096, "T4 load trims to 4096");
    Expect(lex.ngrams().at("7aa").at("n7aa") == 5, "T4 trim keeps count-desc winner");
    // Byte-max count-1 key: i=4055 -> ctx "zzg" (first/second 'z', third max 'g').
    Expect(!lex.ngrams().count(ctx3(4055)) || !lex.ngrams().at(ctx3(4055)).count("n4055"),
           "T4 trim drops byte-max count-1 key");
    Expect(lex.ngrams().at(ctx3(4054)).at("n4054") == 1, "T4 trim keeps runner-up");
  }
  {
    std::string json = "{\"version\":2,\"words\":[],\"ngrams\":[";
    for (int i = 0; i < 4096; ++i) {
      if (i) json += ",";
      json += "{\"ctx\":\"" + ctx3(i) + "\",\"next\":\"n" + std::to_string(i) +
              "\",\"count\":2147483647}";
    }
    json += "]}";
    const std::string path = TempPath(s, "t4_bigbytes.json");
    WriteText(path, json);
    UserLexicon lex(true);
    Expect(lex.Load(path), "T4 load big-byte file");
    Expect(PairCount(lex) == 4096, "T4 no trim at 4096 entries");
    Expect(lex.ngrams().at(ctx3(0)).at("n0") == 2147483647, "T4 10-digit count preserved");
  }
}

// ---------------------------------------------------------------------------
// T5: v1/v2 compatibility, fallback, determinism.
// ---------------------------------------------------------------------------

void TestT5(Suite& s) {
  const std::string v1_path = TempPath(s, "t5a_v1.json");
  const std::string v1_text =
      "{\"version\":1,\"words\":[{\"word\":\"你好\",\"count\":2},"
      "{\"word\":\"工作\",\"count\":1}]}";
  WriteText(v1_path, v1_text);
  {  // T5a
    UserLexicon lex(true);
    Expect(lex.Load(v1_path), "T5a load v1");
    Expect(lex.counts().at("你好") == 2 && lex.counts().at("工作") == 1, "T5a words intact");
    Expect(lex.ngrams().empty(), "T5a n-grams empty");
    Expect(ReadText(v1_path) == v1_text, "T5a load does not rewrite the file");
  }
  {  // T5b①②
    UserLexicon lex(false);
    Expect(lex.ObserveCommit("很好。", "你好", s.ci), "T5b gate");
    Expect(lex.counts().at("你好") == 1 && lex.ngrams().empty(), "T5b counts golden increment");
    const std::string path = TempPath(s, "t5b_v2.json");
    Expect(lex.Persist(path), "T5b persist");
    const std::string text = ReadText(path);
    Expect(text.find("\"version\":2") != std::string::npos, "T5b persist writes version 2");
    Expect(text.find("\"freqs\"") == std::string::npos, "T5b V2=0 storage keeps pre-M32 shape");
    MsgValue words_array = MsgValue::Array();
    MsgValue item = MsgValue::Map();
    item.members.emplace_back("word", MsgValue::String("你好"));
    item.members.emplace_back("count", MsgValue::UInt(1));
    words_array.items.push_back(std::move(item));
    Expect(text.find(SerializeJson(words_array)) != std::string::npos,
           "T5b words section byte-identical to legacy golden");
  }
  {  // T5b④
    UserLexicon lex(true);
    lex.AddNgram("很好", "你好");
    const std::string src = TempPath(s, "t5b_src.json");
    Expect(lex.Persist(src), "T5b src persist");
    UserLexicon legacy(false);
    Expect(legacy.Load(src), "T5b V2=0 loads v2 file");
    Expect(legacy.ngrams().count("很好") && legacy.ngrams().at("很好").at("你好") == 1,
           "T5b V2=0 keeps n-grams in memory");
    const std::string dst = TempPath(s, "t5b_dst.json");
    Expect(legacy.Persist(dst), "T5b V2=0 persist");
    const std::string text = ReadText(dst);
    Expect(text.find("\"ngrams\":") != std::string::npos &&
               text.find("\"next\":\"你好\"") != std::string::npos,
           "T5b V2=0 persist preserves n-gram section");
  }
  {  // T5c (M32): dedupe split — the old reader (Find("words") only) now sees only
    // the non-static words; static counts ride in "freqs" and are dropped by an
    // old-binary rollback; the new loader (any V2 setting) merges both sections.
    const std::string nonstatic = NonStaticGateWord(s);
    Expect(!nonstatic.empty(), "T5c non-static gate word probe");
    UserLexicon lex(true);
    Expect(lex.ObserveCommit("很好", "你好", s.ci), "T5c observe static");
    Expect(lex.ObserveCommit("很好", nonstatic, s.ci), "T5c observe non-static");
    const std::string v2_path = TempPath(s, "t5c_v2.json");
    Expect(lex.Persist(v2_path, &s.dict), "T5c persist v2");
    const MsgValue root = ParseJson(ReadText(v2_path));
    const MsgValue* words = root.Find("words");
    Expect(words != nullptr && words->type == MsgValue::Type::Array, "T5c old reader finds words");
    const MsgValue* count = words->items.empty() ? nullptr : words->items[0].Find("count");
    Expect(words->items.size() == 1 && words->items[0].Find("word")->text == nonstatic &&
               count != nullptr &&
               (count->type == MsgValue::Type::UInt ? count->unsigned_value
                                                    : static_cast<std::uint64_t>(count->signed_value)) == 1,
           "T5c old reader sees only the non-static word");
    const MsgValue* freqs = root.Find("freqs");
    Expect(freqs != nullptr && freqs->type == MsgValue::Type::Map &&
               freqs->members.size() == 1 && freqs->members[0].first == "你好" &&
               freqs->members[0].second.type == MsgValue::Type::Int &&
               freqs->members[0].second.signed_value == 1,
           "T5c static count rides in freqs");
    MsgValue legacy_root = MsgValue::Map();
    legacy_root.members.emplace_back("version", MsgValue::UInt(1));
    legacy_root.members.emplace_back("words", *words);
    const std::string legacy_path = TempPath(s, "t5c_v1.json");
    WriteText(legacy_path, SerializeJson(legacy_root) + "\n");
    UserLexicon rolled(false);
    Expect(rolled.Load(legacy_path), "T5c old binary loads v2-written file");
    Expect(rolled.counts().count("你好") == 0 && rolled.counts().at(nonstatic) == 1,
           "T5c old writer drops n-grams and the freqs section");
    UserLexicon v0(false);
    Expect(v0.Load(v2_path), "T5c V2=0 loads the deduped file");
    Expect(v0.counts().at("你好") == 1 && v0.counts().at(nonstatic) == 1,
           "T5c new loader merges words+freqs regardless of V2");
  }
  {  // T5d
    const std::string path = TempPath(s, "t5d_bad.json");
    WriteText(path,
              "{\"version\":2,\"words\":[{\"word\":\"你好\",\"count\":2}],"
              "\"ngrams\":\"oops\"}");
    UserLexicon lex(true);
    Expect(lex.Load(path), "T5d load bad section");
    Expect(lex.counts().at("你好") == 2 && lex.ngrams().empty(), "T5d type mismatch -> empty");
    WriteText(path,
              "{\"version\":2,\"words\":[{\"word\":\"你好\",\"count\":2}],"
              "\"ngrams\":[{\"ctx\":\"很\",\"next\":\"x\",\"count\":1},"
              "{\"ctx\":\"\",\"next\":\"好\",\"count\":2},42,"
              "{\"ctx\":\"很好\",\"next\":\"你好\",\"count\":-1},"
              "{\"ctx\":\"很好\",\"next\":\"你好\",\"count\":3}]}");
    UserLexicon lex2(true);
    Expect(lex2.Load(path), "T5d load illegal entries");
    Expect(lex2.counts().at("你好") == 2, "T5d words preserved");
    // R1 P2-4 / spec §4.6: any illegal entry drops the WHOLE n-gram section.
    Expect(lex2.ngrams().empty(), "T5d illegal entry -> whole section empty");
  }
  {  // T5e
    UserLexicon lex(true);
    lex.AddNgram("很好", "你好");
    lex.AddNgram("好。", "工作");
    const std::string p1 = TempPath(s, "t5e_1.json");
    const std::string p2 = TempPath(s, "t5e_2.json");
    Expect(lex.Persist(p1), "T5e persist 1");
    UserLexicon reloaded(true);
    Expect(reloaded.Load(p1), "T5e reload");
    Expect(reloaded.Persist(p2), "T5e persist 2");
    Expect(ReadText(p1) == ReadText(p2), "T5e round trip byte-identical");
  }
}

void TestT5bGolden(Suite& s) {
  {  // Golden A + V2=1 divergence (boost changes at least one score).
    UserLexicon lex(false);
    lex.counts_mut()["你好"] = 3;
    const std::string tail = "很好";
    const auto cands = s.engine->generate("nihao", s.op, nullptr, nullptr, &lex, &tail);
    Expect(DumpCandidates(cands) == kGoldenA, "T5b3 V2=0 generate golden (A)");
    UserLexicon lex2(true);
    lex2.counts_mut()["你好"] = 3;
    lex2.AddNgram("很好", "你好");
    const auto cands2 = s.engine->generate("nihao", s.op, nullptr, nullptr, &lex2, &tail);
    bool differs = cands.size() != cands2.size();
    if (!differs) {
      for (std::size_t i = 0; i < cands.size(); ++i) {
        if (cands[i].word != cands2[i].word || cands[i].score != cands2[i].score) differs = true;
      }
    }
    Expect(differs, "T5b V2=1 boost changes output vs V2=0");
  }
  {  // Golden B + genuine sort_tiered tie fixture (jianpin lattice keeps several
    // user-word candidates alive at UserWordScore(1), identical tier/pinyin size).
    UserLexicon lex(false);
    lex.counts_mut()["你好"] = 1;
    lex.counts_mut()["拟好"] = 1;
    lex.counts_mut()["你好"] = 1;
    const std::string tail;
    const auto cands = s.engine->generate("nihaoa", s.op, nullptr, nullptr, &lex, &tail);
    Expect(DumpCandidates(cands) == kGoldenB, "T5b3 V2=0 generate golden (B)");
    std::vector<std::string> tie_words;
    for (const auto& w : {std::string("你好"), std::string("拟好"), std::string("你好"),
                          std::string("泥嚎"), std::string("你号"), std::string("伱好"),
                          std::string("狃好")}) {
      if (!s.ci.trans(w).empty()) tie_words.push_back(w);
    }
    const double user_score = 0.0001 * (1.0 + std::min(3.0, std::log2(2.0)));
    UserLexicon lex2(true);
    for (const auto& w : tie_words) lex2.counts_mut()[w] = 1;
    const auto out2 = s.engine->generate("nhj", s.op, nullptr, nullptr, &lex2, nullptr);
    std::vector<std::string> tied;
    for (const auto& c : out2) {
      if (std::fabs(c.score - user_score) < 1e-12) tied.push_back(c.word);
    }
    Expect(tied.size() >= 2, "T6 sort_tiered tie fixture: >=2 user-score candidates");
    std::vector<std::string> by_word = tied;
    std::sort(by_word.begin(), by_word.end());
    Expect(by_word == tied, "T6 sort_tiered tie -> word byte order (V2=1)");
    UserLexicon lex0(false);
    for (const auto& w : tie_words) lex0.counts_mut()[w] = 1;
    const auto out0 = s.engine->generate("nhj", s.op, nullptr, nullptr, &lex0, nullptr);
    Expect(DumpCandidates(out0) == kGoldenE, "T5b3 V2=0 tie golden (E)");
  }
  {  // Golden C
    Expect(DumpCandidates(BuildCriticalMixed(s, false)) == kGoldenC, "T5b3 V2=0 mixed golden (C)");
  }
  {  // T5b⑤: promotion fixtures, gate guaranteed (pure path).
    const auto& syll = s.homophone_syllables;
    for (const bool v2 : {true, false}) {
      UserLexicon lex(v2);
      std::vector<Candidate> cands;
      Candidate d = MakeCand(s.dict_word, 0.99, syll, -1);
      Candidate h = MakeCand(s.homophone_word, 0.9, syll, 0.9);
      h.model_sentence = true;
      cands.push_back(d);
      cands.push_back(h);
      Expect(PromoteHomophone(s.dict, syll, s.dict_word, cands, true, &lex),
             "T5b5 promotion gate fires");
      ExpectNear(cands[1].score, v2 ? 1.05 : 1.0, 1e-15,
                 v2 ? "T5b5/T6 V2=1 promoted score == 1.05"
                    : "T5b5 V2=0 promoted score == 1.0 (legacy)");
      if (!v2) {
        // R1 P1-3: full-output evidence against the frozen legacy baseline.
        Expect(BuildPromotionPureDump(s, false) == kGoldenF, "T5b5 V2=0 pure golden (F)");
      }
      // Saturated dict sentence 0.99*1.05=1.0395 must not beat the promoted word (V2=1).
      if (v2) {
        for (int i = 0; i < 99; ++i) lex.AddNgram("n", s.dict_word);
        std::vector<Candidate> boosted = cands;
        lex.ApplyNgramBoost(boosted, "时jian");  // ctx-1 "n" hit, count 99 -> x1.05
        ExpectNear(boosted[0].score, 0.99 * (1.0 + UserLexicon::kNGramBNG), 1e-12,
                   "T6 saturated sentence 0.99*1.05");
        std::sort(boosted.begin(), boosted.end(),
                  [](const Candidate& a, const Candidate& b) { return a.score > b.score; });
        Expect(boosted[0].word == s.homophone_word,
               "T6 promoted word stays above boosted sentence");
      }
    }
  }
}

// ---------------------------------------------------------------------------
// T6: ranking fusion.
// ---------------------------------------------------------------------------

void TestT6(Suite& s) {
  // Sentence layer: rank-2 candidate with count=1 + tail hit rises to rank 1.
  // Deterministic scan: first input whose base output holds >=2 distinct full-coverage
  // words at sentence-tier scores (0.99-rank*0.005 >= 0.985).
  {
    bool found = false;
    for (char c1 = 'a'; c1 <= 'j' && !found; ++c1) {
      for (char c2 = 'a'; c2 <= 'j' && !found; ++c2) {
        const std::string keys = std::string(1, c1) + c2;
        const auto base = s.engine->generate(keys, s.op, nullptr, nullptr, nullptr, nullptr);
        const std::size_t n = PrimarySyllables(PinyinSegmentations(keys, s.op)).size();
        if (n < 2) continue;
        std::vector<std::string> sentence_words;
        std::unordered_set<std::string> seen;
        for (const auto& c : base) {
          if (c.remainkeys.empty() && c.pinyin.size() == n && c.score >= 0.985 &&
              seen.insert(c.word).second) {
            sentence_words.push_back(c.word);
          }
        }
        if (sentence_words.size() < 2) continue;
        const std::string second = sentence_words[1];
        // (a) n-gram boost: count=1 + tail hit lifts rank-2 above rank-1.
        UserLexicon lex(true);
        Expect(lex.ObserveCommit("很好。", second, s.ci), "T6 sentence fixture gate");
        const std::string tail = "很好。";
        auto cands = s.engine->generate(keys, s.op, nullptr, nullptr, &lex, &tail);
        const bool ngram_rise = !cands.empty() && cands[0].word == second;
        Expect(ngram_rise, "T6 rank-2 rises to rank 1");
        const auto* hit = FindCand(cands, second);
        if (hit) {
          ExpectNear(hit->score, 0.985 * kF1, 1e-12, "T6 exact boosted score 0.985*f(1)");
          Expect(std::fabs(hit->score - 0.985 * kF2) > 1e-9, "T6 double-boost excluded");
        }
        // (b) static delta flip (R1 P1-1): lattice/alt sentence costs must be weighted,
        // so count=100 on rank-2 alone reorders the sentence tier.
        UserLexicon lex2(true);
        lex2.counts_mut()[second] = 100;
        auto cands2 = s.engine->generate(keys, s.op, nullptr, nullptr, &lex2, nullptr);
        const bool delta_flip = !cands2.empty() && cands2[0].word == second;
        Expect(delta_flip, "T6 sentence static-delta flip (weighted sentence costs)");
        if (ngram_rise && delta_flip) {
          std::printf("  sentence fixture: keys=%s second=%s\n", keys.c_str(), second.c_str());
          found = true;
        }
      }
    }
    Expect(found, "T6 sentence fixture: >=2 sentence candidates found");
  }
  // Prefix layer: count=100 (saturated delta) flips a higher-scored near neighbor.
  {
    const std::vector<std::string> keys_list = {"bjx", "faj", "gzk", "nihaoa", "shij"};
    bool flipped = false;
    for (const auto& keys : keys_list) {
      const auto segs = PinyinSegmentations(keys, s.op);
      const auto syll = PrimarySyllables(segs);
      if (syll.size() < 2) continue;
      auto base = s.engine->generate(keys, s.op, nullptr, nullptr, nullptr, nullptr);
      std::vector<const Candidate*> prefixes;
      for (const auto& c : base) {
        if (!c.remainkeys.empty() && c.pinyin.size() >= 2 && c.pinyin.size() < syll.size() &&
            c.score > 0.6 && c.score < 0.95) {
          prefixes.push_back(&c);
        }
      }
      const double lift = 0.35 * (UserLexicon::StackDelta(100) / 6.0);
      for (std::size_t i = 0; i < prefixes.size() && !flipped; ++i) {
        for (std::size_t j = 0; j < prefixes.size(); ++j) {
          if (i == j) continue;
          const double gap = prefixes[j]->score - prefixes[i]->score;
          if (gap <= 0 || gap >= lift) continue;
          // R1 P2-5a: real n-gram hit on top of the saturated delta (count >= 39).
          UserLexicon lex(true);
          lex.counts_mut()[prefixes[i]->word] = 100;
          lex.AddNgram("aaa", prefixes[i]->word);
          const std::string tail = "aaa";
          auto cands = s.engine->generate(keys, s.op, nullptr, nullptr, &lex, &tail);
          if (IndexOf(cands, prefixes[i]->word) < IndexOf(cands, prefixes[j]->word)) {
            flipped = true;
          }
          break;
        }
      }
      if (flipped) break;
    }
    Expect(flipped, "T6 prefix flip fixture found");
  }
  // Lookup truncation: weighted cost participates before the cut.
  {
    const auto segs = PinyinSegmentations("bj", s.op);
    std::vector<std::string> base;
    SyllableLattice lattice;
    bool has_alt = false;
    for (const auto& group : segs[0].groups) {
      if (group.empty()) continue;
      base.push_back(group[0].ind);
      std::unordered_set<std::string> set;
      for (const auto& v : group) set.insert(v.ind);
      if (set.size() > 1) has_alt = true;
      lattice.push_back(std::move(set));
    }
    const SyllableLattice* lat = has_alt ? &lattice : nullptr;
    auto raw = s.dict.lookup_words(base, 64, lat);
    Expect(raw.size() >= 9, "T6 lookup fixture: >=9 raw hits");
    bool entered = false;
    for (std::size_t rank = 8; rank < raw.size() && !entered; ++rank) {
      if (raw[rank].cost - raw[7].cost > UserLexicon::StackDelta(100)) continue;
      UserLexicon lex(true);
      lex.counts_mut()[raw[rank].word] = 100;
      auto top = s.dict.lookup_words(base, 8, lat, &lex);
      entered = std::find_if(top.begin(), top.end(),
                             [&](const DictEntry& e) { return e.word == raw[rank].word; }) !=
                top.end();
    }
    Expect(entered, "T6 out-of-top-N word enters via stack delta");
  }
  // R1 P1-1: alternative-segmentation prefix lookup (limit 4) must also be weighted —
  // a high-count word outside the raw top-4 enters after the overlay.
  {
    const std::vector<std::string> probe_keys = {"bj", "xj", "sj", "gj", "fj", "nj", "ws",
                                                 "dq", "gq", "jq", "xq", "tq", "pq"};
    bool found = false;
    for (const auto& keys : probe_keys) {
      const auto segs = PinyinSegmentations(keys, s.op);
      for (std::size_t si = 1; si < segs.size() && !found; ++si) {
        if (segs[si].kind == SegmentationKind::Corrected) continue;
        const auto alt = PrimarySyllables({segs[si]});
        if (alt.size() < 2) continue;
        auto raw = s.dict.lookup_words(alt, 64);
        if (raw.size() < 5) continue;
        for (std::size_t rank = 4; rank < raw.size() && !found; ++rank) {
          if (raw[rank].cost - raw[3].cost > UserLexicon::StackDelta(100)) continue;
          UserLexicon lex(true);
          lex.counts_mut()[raw[rank].word] = 100;
          auto top = s.dict.lookup_words(alt, 4, nullptr, &lex);
          found = std::find_if(top.begin(), top.end(),
                               [&](const DictEntry& e) { return e.word == raw[rank].word; }) !=
                  top.end();
          if (found) {
            std::printf("  alt top-N fixture: keys=%s si=%zu word=%s\n", keys.c_str(), si,
                        raw[rank].word.c_str());
          }
        }
      }
    }
    Expect(found, "T6 alt-seg top-4 weighted entry");
  }
  // Mixed single boost + critical rank.
  {
    const auto out = BuildCriticalMixed(s, true);
    const auto* w = FindCand(out, "ok拟好");
    const auto* c = FindCand(out, "ok妮好");
    const auto* d = FindCand(out, "ok你好");
    Expect(w && c && d, "T6 mixed fixture candidates present");
    if (w) {
      ExpectNear(w->score, 0.985 * kF1, 1e-12, "T6 mixed |final - s*f| <= 1e-12");
      Expect(std::fabs(w->score - 0.985 * kF2) > 1e-9, "T6 mixed f^2 excluded");
    }
    if (w && c) {
      Expect(IndexOf(out, "ok拟好") > IndexOf(out, "ok妮好"),
             "T6 critical rank: 0.985*f stays below 0.995 competitor");
    }
    if (w && d) {
      Expect(IndexOf(out, "ok拟好") < IndexOf(out, "ok你好"),
             "T6 boosted target above unboosted dict sentence");
    }
    const auto* raw_lit = FindCand(out, "oknihao");
    if (raw_lit) {
      Expect(raw_lit->score <= 0.00002 * (1.0 + UserLexicon::kNGramBNG) + 1e-12,
             "T6 noise band raw literal stays tiny");
      bool below_meaningful = true;
      for (const auto& cand : out) {
        if (cand.word != "oknihao" && cand.score >= 0.5 &&
            IndexOf(out, "oknihao") < IndexOf(out, cand.word)) {
          below_meaningful = false;
        }
      }
      Expect(below_meaningful, "T6 noise band stays below meaningful layers");
    }
  }
  {  // Mixed V2=0: boost no-op.
    const auto out = BuildCriticalMixed(s, false);
    const auto* w = FindCand(out, "ok拟好");
    Expect(w && w->score == 0.985, "T6 mixed V2=0 boost no-op");
  }
  // Homophone priority in mixed (V2=1: 1.05 vs 0.99*1.05; V2=0: 1.0 vs 0.99).
  {
    for (const bool v2 : {true, false}) {
      const auto out = BuildPromotionMixed(s, v2);
      const std::string h_word = "ok" + s.homophone_word;
      const auto* h = FindCand(out, h_word);
      Expect(h != nullptr, "T6 mixed promotion fixture present");
      if (h) {
        ExpectNear(h->score, v2 ? 1.05 : 1.0, 1e-15, "T6 mixed promoted score");
        Expect(IndexOf(out, h_word) == 0, "T6 mixed promoted word ranks first");
      }
      if (!v2) {
        // R1 P1-3: full-output evidence against the frozen legacy baseline.
        Expect(DumpCandidates(out) == kGoldenG, "T5b5 V2=0 mixed promotion golden (G)");
      }
    }
  }
  // DictPathMargin flips across the 0.5 gate under overlay. Deterministic dict scan:
  // seed syllables from dict word readings; raw margin in (0.5, 1.0] flips down when
  // the runner-up words get count=100 (delta 0.5 each); raw margin in (0, 0.5] flips
  // up when the best-path words get count=100.
  {
    bool found_down = false, found_up = false;
    std::ifstream in(s.assets + "/dict/ms_dict.tsv", std::ios::binary);
    std::string line;
    std::size_t scanned = 0;
    while (std::getline(in, line) && !(found_down && found_up) && scanned < 20000) {
      const std::size_t tab = line.find('\t');
      if (tab == std::string::npos) continue;
      const std::string word = line.substr(0, tab);
      auto paths = s.dict.segment_sentence_k(
          [&] {
            std::vector<std::string> syll;
            for (const auto& ch : Utf8Chars(word)) {
              const auto readings = s.ci.trans(ch);
              if (readings.empty()) return std::vector<std::string>{};
              syll.push_back(readings[0][0]);
            }
            return syll;
          }(),
          4);
      ++scanned;
      if (paths.size() < 2) continue;
      const double margin_raw = paths[1].cost - paths[0].cost;
      if (margin_raw <= 0) continue;
      if (!found_down && margin_raw > 0.5 && margin_raw <= 1.0) {
        UserLexicon lex_down(true);
        for (std::size_t i = 1; i < paths.size(); ++i) {
          for (const auto& w : paths[i].words) lex_down.counts_mut()[w] = 100;
        }
        const double margin_down = DictPathMargin(s.dict, [&] {
          std::vector<std::string> syll;
          for (const auto& ch : Utf8Chars(word)) syll.push_back(s.ci.trans(ch)[0][0]);
          return syll;
        }(), &lex_down);
        std::printf("  margin down seed=%s raw=%.3f down=%.3f\n", word.c_str(), margin_raw,
                    margin_down);
        if (margin_down <= 0.5) found_down = true;
      }
      if (!found_up && margin_raw <= 0.5) {
        UserLexicon lex_up(true);
        for (const auto& w : paths[0].words) lex_up.counts_mut()[w] = 100;
        const double margin_up = DictPathMargin(s.dict, [&] {
          std::vector<std::string> syll;
          for (const auto& ch : Utf8Chars(word)) syll.push_back(s.ci.trans(ch)[0][0]);
          return syll;
        }(), &lex_up);
        std::printf("  margin up seed=%s raw=%.3f up=%.3f\n", word.c_str(), margin_raw,
                    margin_up);
        if (margin_up > 0.5) found_up = true;
      }
    }
    Expect(found_down, "T6 margin flip down (raw >0.5 -> weighted <=0.5)");
    Expect(found_up, "T6 margin flip up (raw <=0.5 -> weighted >0.5)");
  }
  // DedupeAndSort tie key (mixed, V2=1): 妮好 (U+59AE) < 拟好 (U+62DF).
  {
    const auto out = BuildTieMixed(s, true);
    const auto i_a = IndexOf(out, "ok妮好");
    const auto i_b = IndexOf(out, "ok拟好");
    Expect(i_a != static_cast<std::size_t>(-1) && i_b != static_cast<std::size_t>(-1),
           "T6 tie fixture present");
    Expect(i_a < i_b, "T6 DedupeAndSort tie -> word byte order (V2=1)");
    Expect(DumpCandidates(BuildTieMixed(s, false)) == kGoldenD, "T5b3 V2=0 tie golden (D)");
  }
}

// ---------------------------------------------------------------------------
// T7: session isolation and context fallback.
// ---------------------------------------------------------------------------

void TestT7(Suite& s) {
  UserLexicon lex(true);
  // ctx keys are exactly s chars: ctx-3 of tail "很好。" is the whole tail.
  for (int i = 0; i < 50; ++i) lex.AddNgram("很好。", "你好");
  for (int i = 0; i < 99; ++i) lex.AddNgram("好。", "你好");
  lex.AddNgram("。", "你好");
  const auto f = [](int count) {
    return 1.0 + UserLexicon::kNGramBNG * UserLexicon::NgramConfidence(count);
  };
  {
    std::vector<Candidate> cands = {MakeCand("你好", 0.5, {"ni", "hao"}, -1)};
    lex.ApplyNgramBoost(cands, "很好。");
    ExpectNear(cands[0].score, 0.5 * f(50), 1e-12, "T7 ctx-3 longest hit wins");
  }
  {
    std::vector<Candidate> cands = {MakeCand("你好", 0.5, {"ni", "hao"}, -1)};
    lex.ApplyNgramBoost(cands, "好。");
    ExpectNear(cands[0].score, 0.5 * f(99), 1e-12, "T7 ctx-2 fallback");
  }
  {
    std::vector<Candidate> cands = {MakeCand("你好", 0.5, {"ni", "hao"}, -1)};
    lex.ApplyNgramBoost(cands, "。");
    ExpectNear(cands[0].score, 0.5 * f(1), 1e-12, "T7 ctx-1 fallback, punctuation ctx");
  }
  {
    std::vector<Candidate> cands = {MakeCand("你好", 0.5, {"ni", "hao"}, -1)};
    lex.ApplyNgramBoost(cands, "");
    ExpectNear(cands[0].score, 0.5, 1e-15, "T7 empty tail no-op");
    std::vector<Candidate> cands2 = {MakeCand("你好", 0.5, {"ni", "hao"}, -1)};
    lex.ApplyNgramBoost(cands2, "其它");
    ExpectNear(cands2[0].score, 0.5, 1e-15, "T7 miss no-op");
  }
  {
    UserLexicon lex2(true);
    lex2.ObserveCommit("工作", "你好", s.ci);
    std::vector<Candidate> a = {MakeCand("你好", 1.0, {"ni", "hao"}, -1)};
    std::vector<Candidate> b = {MakeCand("你好", 1.0, {"ni", "hao"}, -1)};
    lex2.ApplyNgramBoost(a, "工作");
    lex2.ApplyNgramBoost(b, "很好。");
    ExpectNear(a[0].score, kF1, 1e-12, "T7 tail A boost");
    ExpectNear(b[0].score, 1.0, 1e-15, "T7 tail B unaffected (session isolation)");
  }
  {
    UserLexicon lex0(false);
    for (int i = 0; i < 50; ++i) lex0.AddNgram("很好。", "你好");
    std::vector<Candidate> cands = {MakeCand("你好", 0.5, {"ni", "hao"}, -1)};
    lex0.ApplyNgramBoost(cands, "很好。");
    ExpectNear(cands[0].score, 0.5, 1e-15, "T7 V2=0 boost no-op");
  }
}

// ---------------------------------------------------------------------------
// T8: performance gates.
// ---------------------------------------------------------------------------

std::string WorstCaseNgramJson() {
  // 4096 legal worst-case pairs: control-char ctx (6B escaped each), astral next
  // (4B each), 10-digit count (spec §4.7 -> 90B/entry, 360KiB section).
  std::string json = "{\"version\":2,\"words\":[],\"ngrams\":[";
  std::u32string next_base;
  for (int k = 0; k < 7; ++k) next_base += static_cast<char32_t>(0x20BB7);
  for (int i = 0; i < 4096; ++i) {
    if (i) json += ",";
    const int ctx_index = i / 8;
    std::u32string next = next_base;
    next += static_cast<char32_t>(0x20380 + (i % 8));
    json += "{\"ctx\":\"";
    for (int c = 0; c < 3; ++c) {
      // Distinct 3-char ctx per ctx_index (mixed-radix, injective below 31^3).
      const int digit = (ctx_index / (c == 0 ? 1 : (c == 1 ? 31 : 961))) % 31;
      const char32_t ch = static_cast<char32_t>(0x01 + digit);
      char buf[8];
      std::snprintf(buf, sizeof(buf), "\\u%04x", static_cast<unsigned>(ch));
      json += buf;
    }
    json += "\",\"next\":\"";
    json += Utf32ToUtf8(next);
    json += "\",\"count\":2147483647}";
  }
  json += "]}";
  return json;
}

std::size_t NgramSectionBytes(const std::string& file_text) {
  const std::string marker = "\"ngrams\":";
  const std::size_t pos = file_text.find(marker);
  if (pos == std::string::npos) return 0;
  const std::size_t end = file_text.rfind(']');
  if (end == std::string::npos) return 0;
  return end - pos + 1;
}

double WorkingSetMB() {
  PROCESS_MEMORY_COUNTERS pmc{};
  if (!GetProcessMemoryInfo(GetCurrentProcess(), &pmc, sizeof(pmc))) return -1;
  return static_cast<double>(pmc.WorkingSetSize) / (1024.0 * 1024.0);
}

void TestT8(Suite& s) {
  double cold_set_ms = 0;
  {  // Cold build: lazy ~705k word set on first contains_word.
    Dict fresh;
    Expect(fresh.load(s.assets + "/dict/ms_dict.tsv"), "T8 fresh dict load");
    const double rss_before = WorkingSetMB();
    const double t0 = NowMs();
    Expect(fresh.contains_word("你好"), "T8 cold contains_word");
    cold_set_ms = NowMs() - t0;
    const double rss_delta = WorkingSetMB() - rss_before;
    std::printf("T8 cold set build: %.1f ms, RSS +%.1f MB\n", cold_set_ms, rss_delta);
    Expect(cold_set_ms <= 300.0, "T8 cold build <=300ms");
    Expect(rss_delta <= 64.0, "T8 cold set RSS <=64MB");
  }
  std::unordered_map<std::string, int> counts440;
  {
    std::ifstream in(s.assets + "/dict/ms_dict.tsv", std::ios::binary);
    std::string line;
    while (std::getline(in, line) && counts440.size() < 440) {
      const std::size_t tab = line.find('\t');
      if (tab == std::string::npos) continue;
      const std::string word = line.substr(0, tab);
      if (word.size() >= 6 && Utf8Length(word) >= 2) counts440[word] = 1;
    }
    counts440["你好"] = 2;
  }
  Expect(counts440.size() >= 400, "T8 counts fixture >=400 words");
  double prompt_ms = 0;
  {  // Warm BuildPromptWords P95 <= 1ms.
    std::vector<double> samples;
    for (int i = 0; i < 100; ++i) {
      const double t0 = NowMs();
      UserLexicon::BuildPromptWords(counts440, s.dict, 50, true);
      samples.push_back(NowMs() - t0);
    }
    const double p95 = P95(samples);
    std::printf("T8 warm BuildPromptWords P95: %.3f ms\n", p95);
    Expect(p95 <= 1.0, "T8 warm prompt P95 <=1ms");
    // Init A-B (spec §5): v2 init degradation vs baseline = lazy set build + prompt
    // filter, both outside the legacy init path.
    const double t0 = NowMs();
    UserLexicon::BuildPromptWords(counts440, s.dict, 50, true);
    prompt_ms = NowMs() - t0;
  }
  UserLexicon full(true);
  {  // Full capacity: 4096 pairs + counts.
    const double rss_before = WorkingSetMB();
    for (int i = 0; i < 4096; ++i) {
      std::string ctx;
      for (int c = 0; c < 3; ++c) ctx += static_cast<char>('a' + (i / (1 + c * 26)) % 26);
      full.AddNgram(ctx, "n" + std::to_string(i));
    }
    for (const auto& entry : counts440) full.counts_mut()[entry.first] = entry.second;
    const double rss_delta = WorkingSetMB() - rss_before;
    std::printf("T8 n-gram full RSS +%.1f MB\n", rss_delta);
    Expect(PairCount(full) == 4096, "T8 full lexicon 4096 pairs");
    Expect(rss_delta < 1.0, "T8 n-gram table <1MB (spec §5)");
  }
  {  // Learning write at full capacity.
    std::vector<double> samples;
    for (int i = 0; i < 100; ++i) {
      const double t0 = NowMs();
      full.ObserveCommit("很好。", "你好", s.ci);
      samples.push_back(NowMs() - t0);
    }
    const double p95 = P95(samples);
    std::printf("T8 ObserveCommit full P95: %.3f ms\n", p95);
    Expect(p95 < 1.0, "T8 learn P95 <1ms");
  }
  {  // Candidate latency: empty vs full.
    const std::vector<std::string> keys_list = {
        "nihao",  "women", "shijian", "zhongguo", "gongzuo", "fangan", "yanjiu", "dianao",
        "yinwei", "jianmo", "fenzhi", "bj", "zhg", "faj", "gzk", "d", "ni",  "wo", "de", "shi"};
    const std::string tail = "aaa";
    std::vector<double> empty_samples, full_samples;
    double max_key_delta = 0;
    for (const auto& keys : keys_list) {
      for (int i = 0; i < 100; ++i) {
        const double t0 = NowMs();
        s.engine->generate(keys, s.op, nullptr, nullptr, nullptr, nullptr);
        const double e = NowMs() - t0;
        const double t1 = NowMs();
        s.engine->generate(keys, s.op, nullptr, nullptr, &full, &tail);
        const double f = NowMs() - t1;
        empty_samples.push_back(e);
        full_samples.push_back(f);
        max_key_delta = std::max(max_key_delta, f - e);
      }
    }
    const double empty_p95 = P95(empty_samples);
    const double full_p95 = P95(full_samples);
    std::printf("T8 generate P95 empty=%.3f full=%.3f (delta %.3f ms, max key spike %.3f ms)\n",
                empty_p95, full_p95, full_p95 - empty_p95, max_key_delta);
    Expect(full_p95 - empty_p95 <= 0.5, "T8 full P95 <= empty P95 + 0.5ms");
    Expect(max_key_delta <= 2.0, "T8 no per-key >2ms spike");
  }
  {  // Persistence worst case.
    const std::string fixture = TempPath(s, "t8_worst.json");
    WriteText(fixture, WorstCaseNgramJson());
    UserLexicon worst(true);
    Expect(worst.Load(fixture), "T8 worst fixture load");
    Expect(PairCount(worst) == 4096, "T8 worst fixture 4096 pairs");
    const std::string out = TempPath(s, "t8_worst_out.json");
    Expect(worst.Persist(out), "T8 worst persist");
    const std::size_t section = NgramSectionBytes(ReadText(out));
    std::printf("T8 worst n-gram section: %zu bytes (limit %d)\n", section, 384 * 1024);
    Expect(section <= 384u * 1024u, "T8 n-gram section <=384KiB");
    // R1 P2-5b: content varies per iteration so every Persist goes through the
    // real WriteFile+rename path (the old identical-content skip was removed).
    std::vector<double> samples, persist_samples, load_samples, read1_samples, read2_samples;
    for (int i = 0; i < 100; ++i) {
      worst.counts_mut()["w0"] = i;
      const double t0 = NowMs();
      worst.Persist(out);
      const double t1 = NowMs();
      (void)ReadText(out);
      const double t2 = NowMs();
      (void)ReadText(out);
      const double t3 = NowMs();
      UserLexicon reloaded(true);
      reloaded.Load(out);
      const double t4 = NowMs();
      samples.push_back(t4 - t0);
      persist_samples.push_back(t1 - t0);
      read1_samples.push_back(t2 - t1);
      read2_samples.push_back(t3 - t2);
      load_samples.push_back(t4 - t3);
    }
    const double p95 = P95(samples);
    std::printf("T8 persist+load P95: %.3f ms (persist %.3f / read1 %.3f / read2 %.3f / load %.3f)\n",
                p95, P95(persist_samples), P95(read1_samples), P95(read2_samples),
                P95(load_samples));
    // User decision 2026-12-16 (M22): gate relaxed 10 -> 30 ms. The original
    // <10 ms needs scan <= ~2 ms; Defender's first read of each freshly renamed
    // object alone costs read1 ~10-16 ms (A/B evidence in 3d98d89), measured
    // round-trip P95 22.611 ms on 2026-12-15 with all other T8 gates green.
    Expect(p95 < 30.0, "T8 persist round trip P95 <30ms");
  }
  {  // Init A-B degradation (spec §5): lazy set build + prompt filter <= 300ms.
    std::printf("T8 init degradation: cold %.1f ms + prompt %.3f ms\n", cold_set_ms, prompt_ms);
    Expect(cold_set_ms + prompt_ms <= 300.0, "T8 init degradation <=300ms");
  }
}

// ---------------------------------------------------------------------------
// T9 (M32): static-dictionary dedupe on persist ("freqs" section).
// ---------------------------------------------------------------------------

void TestT9(Suite& s) {
  const std::string nonstatic = NonStaticGateWord(s);
  Expect(!nonstatic.empty(), "T9 non-static gate word probe");
  {  // Legacy v1 file with overlapping (static + non-static) entries loads intact;
    // loading never rewrites the file.
    const std::string path = TempPath(s, "t9_legacy.json");
    const std::string text = "{\"version\":1,\"words\":[{\"word\":\"你好\",\"count\":2},"
                             "{\"word\":\"工作\",\"count\":3},{\"word\":\"" +
                             nonstatic + "\",\"count\":1}]}";
    WriteText(path, text);
    UserLexicon lex(true);
    Expect(lex.Load(path), "T9 legacy load");
    Expect(lex.counts().size() == 3 && lex.counts().at("你好") == 2 &&
               lex.counts().at("工作") == 3 && lex.counts().at(nonstatic) == 1,
           "T9 legacy overlapping entries intact");
    Expect(lex.ngrams().empty(), "T9 legacy n-grams empty");
    Expect(ReadText(path) == text, "T9 load does not rewrite the file");
  }
  {  // Dedupe persist: static words -> count-only freqs entries, non-static words
    // keep their words entries; reload reproduces counts and ranking exactly and
    // the n-gram section survives the round trip.
    UserLexicon lex(true);
    lex.counts_mut()["你好"] = 3;  // static
    lex.counts_mut()["工作"] = 1;  // static
    lex.counts_mut()[nonstatic] = 2;
    lex.AddNgram("很好", "你好");
    const std::string path = TempPath(s, "t9_dedup.json");
    Expect(lex.Persist(path, &s.dict), "T9 dedupe persist");
    const std::string text = ReadText(path);
    const MsgValue root = ParseJson(text);
    const MsgValue* words = root.Find("words");
    Expect(words != nullptr && words->type == MsgValue::Type::Array &&
               words->items.size() == 1 && words->items[0].Find("word") != nullptr &&
               words->items[0].Find("word")->text == nonstatic,
           "T9 non-static word keeps its words entry");
    const MsgValue* freqs = root.Find("freqs");
    Expect(freqs != nullptr && freqs->type == MsgValue::Type::Map &&
               freqs->members.size() == 2 && freqs->members[0].first == "你好" &&
               freqs->members[1].first == "工作" &&
               freqs->members[0].second.type == MsgValue::Type::Int &&
               freqs->members[0].second.signed_value == 3 &&
               freqs->members[1].second.type == MsgValue::Type::Int &&
               freqs->members[1].second.signed_value == 1,
           "T9 static words persist count-only in freqs (word asc)");
    UserLexicon reloaded(true);
    Expect(reloaded.Load(path), "T9 dedupe reload");
    Expect(reloaded.counts() == lex.counts(), "T9 reload reproduces every count");
    Expect(reloaded.ngrams().count("很好") && reloaded.ngrams().at("很好").at("你好") == 1,
           "T9 n-gram section survives the round trip");
    for (const std::string& word : {std::string("你好"), std::string("工作"), nonstatic}) {
      Expect(UserLexicon::OverlayDelta(&reloaded, word) == UserLexicon::OverlayDelta(&lex, word),
             "T9 OverlayDelta identical after dedupe round trip");
    }
    const std::string tail = "很好";
    const std::string gold =
        DumpCandidates(s.engine->generate("nihao", s.op, nullptr, nullptr, &lex, &tail));
    const std::string re_gold =
        DumpCandidates(s.engine->generate("nihao", s.op, nullptr, nullptr, &reloaded, &tail));
    Expect(!gold.empty() && gold == re_gold, "T9 ranking identical after dedupe round trip");
    std::vector<Candidate> boost_mem = {MakeCand("你好", 0.9, {"ni", "hao"}, -1)};
    std::vector<Candidate> boost_file = boost_mem;
    lex.ApplyNgramBoost(boost_mem, tail);
    reloaded.ApplyNgramBoost(boost_file, tail);
    Expect(boost_mem[0].score == boost_file[0].score, "T9 n-gram boost parity");
  }
  {  // V2=0 with static words present: no dedupe, no freqs key, even with the dict.
    UserLexicon lex(false);
    lex.counts_mut()["你好"] = 2;
    lex.counts_mut()[nonstatic] = 1;
    const std::string path = TempPath(s, "t9_v0.json");
    Expect(lex.Persist(path, &s.dict), "T9 V2=0 persist");
    const MsgValue root = ParseJson(ReadText(path));
    const MsgValue* words = root.Find("words");
    Expect(root.Find("freqs") == nullptr && words != nullptr && words->items.size() == 2,
           "T9 V2=0 skips dedupe (words only, no freqs)");
  }
  {  // freqs load validation mirrors the n-gram whole-section rules.
    const std::string base =
        "{\"version\":2,\"words\":[{\"word\":\"你好\",\"count\":2}],\"freqs\":";
    {
      const std::string path = TempPath(s, "t9_freqs_type.json");
      WriteText(path, base + "[]}");
      UserLexicon lex(true);
      Expect(lex.Load(path), "T9 freqs type mismatch loads");
      Expect(lex.counts().size() == 1 && lex.counts().at("你好") == 2,
             "T9 freqs non-map -> section dropped, words survive");
    }
    {
      const std::string path = TempPath(s, "t9_freqs_bad.json");
      WriteText(path, base +
                         "{\"\":1,\"工作\":1.5,\"龘龘龘龘龘龘龘龘\":2,\"工作2\":-1,\"正常词\":3}}");
      UserLexicon lex(true);
      Expect(lex.Load(path), "T9 freqs illegal entries load");
      Expect(lex.counts().size() == 1 && lex.counts().at("你好") == 2,
             "T9 any illegal freqs entry -> whole section dropped");
    }
    {
      const std::string path = TempPath(s, "t9_freqs_merge.json");
      WriteText(path,
                "{\"version\":2,\"words\":[{\"word\":\"你好\",\"count\":2},"
                "{\"word\":\"工作\",\"count\":1}],\"freqs\":{\"你好\":7}}");
      UserLexicon lex(true);
      Expect(lex.Load(path), "T9 freqs merge load");
      Expect(lex.counts().at("你好") == 7 && lex.counts().at("工作") == 1,
             "T9 word in both sections -> freqs wins");
    }
  }
  {  // Synthetic 10k-word storage report: static half sampled from ms_dict.tsv,
    // non-static half synthetic; before = today's shape (dedupe off), after =
    // deduped. Reload must reproduce all 10k counts.
    std::vector<std::string> static_words;
    std::unordered_set<std::string> seen;
    {
      std::ifstream in(s.assets + "/dict/ms_dict.tsv", std::ios::binary);
      std::string line;
      while (std::getline(in, line) && static_words.size() < 5000) {
        if (!line.empty() && line.back() == '\r') line.pop_back();
        if (line.empty() || line[0] == '#') continue;
        const std::size_t tab = line.find('\t');
        const std::string word = (tab == std::string::npos) ? line : line.substr(0, tab);
        if (word.size() < 6 || word.size() > 24 || !seen.insert(word).second) continue;
        static_words.push_back(word);
      }
    }
    Expect(static_words.size() == 5000, "T9 static fixture 5000 dict words");
    UserLexicon lex(true);
    for (std::size_t i = 0; i < static_words.size(); ++i) {
      const int count = 1 + static_cast<int>(i % 10);
      lex.counts_mut()[static_words[i]] = count;
      char buf[16];
      std::snprintf(buf, sizeof(buf), "zq%06zu", i);
      lex.counts_mut()[buf] = count;
    }
    Expect(lex.counts().size() == 10000, "T9 synthetic 10k words");
    const std::string after_path = TempPath(s, "t9_synth_after.json");
    Expect(lex.Persist(after_path, &s.dict), "T9 synth dedupe persist");
    const std::string before_path = TempPath(s, "t9_synth_before.json");
    Expect(lex.Persist(before_path, nullptr), "T9 synth legacy persist");
    const std::size_t before_bytes = ReadText(before_path).size();
    const std::size_t after_bytes = ReadText(after_path).size();
    std::printf("T9 synthetic 10k storage: before=%zu B (%.1f B/word), after=%zu B "
                "(%.1f B/word), saved %zu B (%.1f%%)\n",
                before_bytes, static_cast<double>(before_bytes) / 10000.0, after_bytes,
                static_cast<double>(after_bytes) / 10000.0, before_bytes - after_bytes,
                100.0 * static_cast<double>(before_bytes - after_bytes) /
                    static_cast<double>(before_bytes));
    Expect(after_bytes < before_bytes, "T9 dedupe shrinks storage");
    const MsgValue root = ParseJson(ReadText(after_path));
    const MsgValue* words = root.Find("words");
    const MsgValue* freqs = root.Find("freqs");
    Expect(words != nullptr && words->items.size() == 5000 && freqs != nullptr &&
               freqs->members.size() == 5000,
           "T9 synth split 5000 words / 5000 freqs");
    UserLexicon reloaded(true);
    Expect(reloaded.Load(after_path), "T9 synth reload");
    Expect(reloaded.counts() == lex.counts(), "T9 synth reload reproduces 10k counts");
  }
}

// ---------------------------------------------------------------------------
// T10 (B2): first-syllable index, capped counts, caller-supplied dedupe source.
// ---------------------------------------------------------------------------

// Legacy per-position matcher (pre-B2 candidates.cpp): every character's
// reading list must intersect the input group at its position.
bool ReadingsMatch(const ZiIndL& primary, const std::vector<std::vector<std::string>>& readings) {
  if (readings.empty() || readings.size() > primary.size()) return false;
  for (std::size_t i = 0; i < readings.size(); ++i) {
    bool found = false;
    for (const auto& reading : readings[i]) {
      for (const auto& x : primary[i]) {
        if (x.ind == reading) {
          found = true;
          break;
        }
      }
      if (found) break;
    }
    if (!found) return false;
  }
  return true;
}

// Legacy per-position full scan over counts_ (the pre-B2 lookup), and the
// indexed lookup filtered the same way: the two must agree as a list (set and
// order) before and after incremental index maintenance.
std::vector<std::string> LegacyFirstSyllableWords(const UserLexicon& lex, const CharIndex& ci,
                                                 const ZiIndL& primary) {
  std::vector<std::string> out;
  for (const auto& entry : lex.counts()) {
    if (ReadingsMatch(primary, ci.trans(entry.first))) out.push_back(entry.first);
  }
  return out;
}

std::vector<std::string> IndexedFirstSyllableWords(const UserLexicon& lex, const CharIndex& ci,
                                                  const ZiIndL& primary) {
  std::vector<std::string> out;
  if (primary.empty()) return out;
  std::vector<std::string> first;
  for (const auto& v : primary[0]) first.push_back(v.ind);
  for (const auto& hit : lex.LookupByFirstSyllable(ci, first)) {
    if (ReadingsMatch(primary, *hit.readings)) out.push_back(*hit.word);
  }
  return out;
}

// T10h (G5) probe: WriteLockProbeHook runs on the writing thread while it
// holds persist_write_mu_. It parks there until the test thread has try_locked
// the same mutex; that try_lock must fail, proving the lock still covers the
// serialize -> WriteAtomic span.
std::mutex g_write_probe_mu;
std::condition_variable g_write_probe_cv;
bool g_write_probe_armed = false;
bool g_write_probe_entered = false;
bool g_write_probe_done = false;

void WriteLockProbeHook() {
  std::unique_lock<std::mutex> lock(g_write_probe_mu);
  if (!g_write_probe_armed) return;
  g_write_probe_entered = true;
  g_write_probe_cv.notify_all();
  g_write_probe_cv.wait_for(lock, std::chrono::seconds(5), [] { return g_write_probe_done; });
}

bool ProbeWriterHoldsWriteMu(Backend& b, std::chrono::milliseconds timeout) {
  std::unique_lock<std::mutex> lock(g_write_probe_mu);
  if (!g_write_probe_cv.wait_for(lock, timeout, [] { return g_write_probe_entered; })) {
    g_write_probe_armed = false;
    return false;
  }
  g_write_probe_armed = false;
  lock.unlock();
  const bool held = BackendTestAccess::WriteMuHeldByWriter(b);
  lock.lock();
  g_write_probe_done = true;
  g_write_probe_cv.notify_all();
  return held;
}

void TestT10(Suite& s) {
  {  // T10a: the inverted index reproduces the legacy full scan (set and order).
    UserLexicon lex(true);
    std::vector<std::string> words;
    {
      std::ifstream in(s.assets + "/dict/ms_dict.tsv", std::ios::binary);
      std::string line;
      std::unordered_set<std::string> seen;
      while (std::getline(in, line) && words.size() < 400) {
        if (!line.empty() && line.back() == '\r') line.pop_back();
        const std::size_t tab = line.find('\t');
        if (tab == std::string::npos) continue;
        const std::string word = line.substr(0, tab);
        if (Utf8Length(word) < 2 || Utf8Length(word) > 8) continue;
        if (!s.ci.trans(word).empty() && seen.insert(word).second) words.push_back(word);
      }
    }
    Expect(words.size() >= 200, "T10a fixture words >=200");
    for (std::size_t i = 0; i < words.size(); ++i) {
      lex.counts_mut()[words[i]] = 1 + static_cast<int>(i % 4);
    }
    lex.counts_mut()["你好"] = 3;
    lex.counts_mut()["拟好"] = 2;
    const auto legacy = [&](const ZiIndL& primary) {
      return LegacyFirstSyllableWords(lex, s.ci, primary);
    };
    const auto check_equiv = [&](const std::string& keys) {
      const auto segs = PinyinSegmentations(keys, s.op);
      if (segs.empty() || segs[0].groups.empty()) return;
      const ZiIndL& primary = segs[0].groups;
      Expect(IndexedFirstSyllableWords(lex, s.ci, primary) == legacy(primary),
             "T10a index == legacy scan (" + keys + ")");
    };
    const std::vector<std::string> probe_keys = {"nihao", "shijian", "zhongguo", "women",
                                                 "gongzuo", "bj", "zhg", "d", "ni"};
    for (const auto& keys : probe_keys) check_equiv(keys);
    {  // Report-only latency evidence (no assertion): same vocabulary, one key.
      const auto segs = PinyinSegmentations("nihao", s.op);
      const ZiIndL& primary = segs[0].groups;
      std::vector<std::string> first;
      for (const auto& v : primary[0]) first.push_back(v.ind);
      const double t0 = NowMs();
      for (int i = 0; i < 100; ++i) (void)legacy(primary);
      const double t1 = NowMs();
      for (int i = 0; i < 100; ++i) (void)lex.LookupByFirstSyllable(s.ci, first);
      const double t2 = NowMs();
      std::printf("T10 index speedup (%zu words, key nihao): legacy %.3f ms, indexed %.3f ms\n",
                  lex.counts().size(), (t1 - t0) / 100.0, (t2 - t1) / 100.0);
    }
  }
  {  // T10a (G1): incremental index maintenance on a controlled full store.
     // The old case learned 你好, already present, so LearnWord only bumped its
     // count and the index-add branch never ran; the evicted word was arbitrary.
     // Here a genuinely new word is learned at the cap: LearnWord must evict the
     // chosen victim and incrementally add the new word to the first-syllable
     // index (a regressed add leaves the lookup miss).
    UserLexicon lex(true);
    const std::string victim = "你好";
    const std::string learned = "妮好";
    const auto victim_readings = s.ci.trans(victim);
    const auto learned_readings = s.ci.trans(learned);
    Expect(victim_readings.size() > 1 && learned_readings.size() > 1,
           "T10a incremental fixture readings");
    // Fill to the cap: every placeholder has count 2 and a recent LRU stamp,
    // the victim has the same count but the oldest stamp, so it is the unique
    // eviction victim (count tie -> LRU).
    for (std::size_t i = 0; i + 1 < UserLexicon::kMaxWordCount; ++i) {
      char buf[24];
      std::snprintf(buf, sizeof(buf), "w%05zu", i);
      lex.counts_mut()[buf] = 2;
      lex.last_use_mut()[buf] = 1000 + i;
    }
    lex.counts_mut()[victim] = 2;
    lex.last_use_mut()[victim] = 1;
    Expect(lex.counts().size() == UserLexicon::kMaxWordCount, "T10a controlled full store");
    const auto& victim_first = victim_readings.front();
    const auto& learned_first = learned_readings.front();
    // Build the index first: the learn below must maintain it incrementally.
    const auto lookup_has = [&](const std::string& word, const std::vector<std::string>& first) {
      for (const auto& hit : lex.LookupByFirstSyllable(s.ci, first)) {
        if (*hit.word == word) return true;
      }
      return false;
    };
    Expect(!lookup_has(learned, learned_first), "T10a new word absent before learn");
    Expect(lookup_has(victim, victim_first), "T10a victim indexed before learn");
    Expect(lex.ObserveCommit("", learned, s.ci), "T10a learn a genuinely new word at cap");
    Expect(lex.counts().size() == UserLexicon::kMaxWordCount, "T10a cap after learn");
    Expect(lex.counts().count(victim) == 0, "T10a chosen victim evicted");
    Expect(lex.counts().count(learned) == 1, "T10a new word stored");
    Expect(lookup_has(learned, learned_first), "T10a index add is incremental");
    Expect(!lookup_has(victim, victim_first), "T10a index removal drops the victim");
    for (const std::string& keys : {"nihao", "zhongguo", "ni"}) {
      const auto segs = PinyinSegmentations(keys, s.op);
      if (segs.empty() || segs[0].groups.empty()) continue;
      Expect(IndexedFirstSyllableWords(lex, s.ci, segs[0].groups) ==
                 LegacyFirstSyllableWords(lex, s.ci, segs[0].groups),
             "T10a full-store index == legacy scan (" + keys + ")");
    }
  }
  {  // T10b: the per-ctx cap trims only the touched context.
    UserLexicon lex(true);
    for (char c = '1'; c <= '9'; ++c) lex.AddNgram("a", std::string(1, c));
    Expect(lex.ngrams().at("a").size() == 8, "T10b per-ctx cap 8");
    for (char c = '1'; c <= '9'; ++c) lex.ngrams_mut()["b"][std::string(1, c)] = 1;
    lex.AddNgram("c", "n1");
    Expect(lex.ngrams().at("b").size() == 9, "T10b other ctx not re-trimmed");
    Expect(lex.ngrams().at("a").size() == 8, "T10b capped ctx unchanged");
    Expect(lex.ngrams().at("c").count("n1") == 1, "T10b inserted ctx kept");
    // An empty outer ctx (test seam) must not break the global eviction scan.
    UserLexicon full(true);
    full.ngrams_mut()["empty-ctx"];
    for (int i = 0; i < 4096; ++i) {
      full.AddNgram("g" + std::to_string(i / 8), "n" + std::to_string(i));
    }
    Expect(PairCount(full) == 4096, "T10b prefilled 4096 pairs");
    full.AddNgram("overflow", "n");
    Expect(PairCount(full) == 4096, "T10b global cap with empty ctx present");
  }
  {  // T10c: counts_ cap (lowest count -> LRU -> byte order), Load included.
    UserLexicon lex(true);
    for (std::size_t i = 0; i < UserLexicon::kMaxWordCount; ++i) {
      char buf[24];
      std::snprintf(buf, sizeof(buf), "w%05zu", i);
      lex.counts_mut()[buf] = 1;
    }
    lex.counts_mut()["w00000"] = 9;  // highest count must survive
    Expect(lex.ObserveCommit("", "你好", s.ci), "T10c learn at cap");
    Expect(lex.counts().size() == UserLexicon::kMaxWordCount, "T10c cap enforced");
    Expect(lex.counts().count("w00000") == 1 && lex.counts().at("w00000") == 9,
           "T10c highest count kept");
    Expect(lex.counts().count("w00001") == 0, "T10c lowest count + oldest evicted");
    Expect(lex.counts().count("你好") == 1, "T10c just-learned word kept");
    std::string json = "{\"version\":2,\"words\":[";
    for (std::size_t i = 0; i < UserLexicon::kMaxWordCount + 10; ++i) {
      if (i) json += ',';
      char buf[24];
      std::snprintf(buf, sizeof(buf), "w%05zu", i);
      json += "{\"word\":\"";
      json += buf;
      json += "\",\"count\":1}";
    }
    json += "]}";
    const std::string path = TempPath(s, "t10_cap_load.json");
    WriteText(path, json);
    UserLexicon loaded(true);
    Expect(loaded.Load(path), "T10c load over-cap file");
    Expect(loaded.counts().size() == UserLexicon::kMaxWordCount, "T10c load trims to cap");
    Expect(loaded.counts().count("w00000") == 0 && loaded.counts().count("w00009") == 0 &&
               loaded.counts().count("w00010") == 1,
           "T10c load keeps byte-max words on tie");
    const std::string out = TempPath(s, "t10_cap_out.json");
    Expect(loaded.Persist(out), "T10c persist capped");
    UserLexicon reloaded(true);
    Expect(reloaded.Load(out), "T10c reload capped");
    Expect(reloaded.counts() == loaded.counts(), "T10c capped JSON round trip");
  }
  {  // T10c: LRU tie-break with a populated last_use_ (the trim path that used to
     // read a freed key string after counts_.erase).
    UserLexicon lex(true);
    const std::size_t total = UserLexicon::kMaxWordCount + 3;
    for (std::size_t i = 0; i < total; ++i) {
      char buf[24];
      std::snprintf(buf, sizeof(buf), "w%05zu", i);
      lex.counts_mut()[buf] = 1;
      lex.last_use_mut()[buf] = 1000 + i;  // recent by default
    }
    // These three are byte-large but least recently used: LRU must win.
    lex.last_use_mut()["w10000"] = 1;
    lex.last_use_mut()["w10001"] = 2;
    lex.last_use_mut()["w10002"] = 3;
    lex.TrimToCapForTest();
    Expect(lex.counts().size() == UserLexicon::kMaxWordCount, "T10c trim to cap");
    Expect(lex.counts().count("w10000") == 0 && lex.counts().count("w10001") == 0 &&
               lex.counts().count("w10002") == 0,
           "T10c LRU evicts least recently used, not byte order");
    Expect(lex.counts().count("w00000") == 1, "T10c byte-smaller but recently used survives");
    Expect(lex.last_use().count("w10000") == 0 && lex.last_use().count("w10001") == 0 &&
               lex.last_use().count("w10002") == 0,
           "T10c evicted keys leave last_use_");
  }
  {  // T10c: a full store whose entries all have count >= 2 must still accept a
     // fresh count-1 word (evict first, then insert).
    UserLexicon lex(true);
    for (std::size_t i = 0; i < UserLexicon::kMaxWordCount; ++i) {
      char buf[24];
      std::snprintf(buf, sizeof(buf), "w%05zu", i);
      lex.counts_mut()[buf] = 2;
    }
    Expect(lex.ObserveCommit("", "你好", s.ci), "T10c learn into count>=2 store");
    Expect(lex.counts().size() == UserLexicon::kMaxWordCount, "T10c cap after learn");
    Expect(lex.counts().count("你好") == 1, "T10c new count-1 word survives the round");
    Expect(lex.counts().count("w00000") == 0, "T10c evicted lowest count-2 byte-smallest");
  }
  {  // T10d: Persist dedupes against the caller-passed dict; nullptr disables it.
    const std::string nonstatic = NonStaticGateWord(s);
    Expect(!nonstatic.empty(), "T10d non-static gate word probe");
    UserLexicon lex(true);
    lex.counts_mut()["你好"] = 2;
    lex.counts_mut()[nonstatic] = 3;
    const std::string with_path = TempPath(s, "t10_dict_with.json");
    Expect(lex.Persist(with_path, &s.dict), "T10d persist with dict");
    const MsgValue root = ParseJson(ReadText(with_path));
    const MsgValue* words = root.Find("words");
    const MsgValue* freqs = root.Find("freqs");
    Expect(words != nullptr && words->items.size() == 1 &&
               words->items[0].Find("word")->text == nonstatic,
           "T10d non-static word stays in words");
    Expect(freqs != nullptr && freqs->members.size() == 1 && freqs->members[0].first == "你好",
           "T10d static word goes to freqs");
    const std::string without_path = TempPath(s, "t10_dict_without.json");
    Expect(lex.Persist(without_path, nullptr), "T10d persist without dict");
    const MsgValue root2 = ParseJson(ReadText(without_path));
    Expect(root2.Find("freqs") == nullptr && root2.Find("words") != nullptr &&
               root2.Find("words")->items.size() == 2,
           "T10d nullptr disables dedupe");
    {  // Snapshot serialization is independent of later mutation and matches Serialize.
      UserLexicon snap_lex(false);
      snap_lex.counts_mut()["你好"] = 2;
      snap_lex.counts_mut()[nonstatic] = 1;
      snap_lex.AddNgram("ctx", "next");
      const std::string before = snap_lex.Serialize(nullptr);
      const UserLexicon::PersistSnapshot snap = snap_lex.TakeSnapshot();
      snap_lex.counts_mut()["zz"] = 9;
      snap_lex.AddNgram("ctx2", "next2");
      Expect(UserLexicon::SerializeSnapshot(snap) == before,
             "T10d snapshot is independent of later mutation");
    }
    {  // Snapshot + externally filled static_words equals Serialize(dict).
      UserLexicon snap_lex(true);
      snap_lex.counts_mut()["你好"] = 2;
      snap_lex.counts_mut()[nonstatic] = 3;
      UserLexicon::PersistSnapshot snap = snap_lex.TakeSnapshot();
      for (const auto& entry : snap.counts) {
        if (s.dict.contains_word(entry.first)) snap.static_words.insert(entry.first);
      }
      Expect(UserLexicon::SerializeSnapshot(snap) == snap_lex.Serialize(&s.dict),
             "T10d snapshot serialize matches Serialize(dict)");
    }
  }
  {  // T10e: async writer lifecycle (no model needed): flush writes, destructor joins.
    const std::string path = TempPath(s, "t10_async/user-words.json");
    Backend backend;
    backend.set_user_words_path(path);
    Expect(backend.FlushUserWords(), "T10e flush");
    Expect(std::filesystem::exists(path), "T10e flush wrote the file");
    const MsgValue root = ParseJson(ReadText(path));
    Expect(root.Find("words") != nullptr && root.Find("ngrams") != nullptr,
           "T10e flushed file is valid v2 JSON");
  }
  {  // T10e: ~Backend writes dirty state without an explicit flush.
    const std::string path = TempPath(s, "t10_async_dtor/user-words.json");
    {
      Backend backend;
      backend.set_user_words_path(path);
      BackendTestAccess::LearnWord(backend, "你好", 2);
      BackendTestAccess::MarkDirty(backend);
    }
    Expect(std::filesystem::exists(path), "T10e destructor wrote the dirty file");
    const MsgValue root = ParseJson(ReadText(path));
    bool found = false;
    const MsgValue* words = root.Find("words");
    if (words != nullptr) {
      for (const auto& item : words->items) {
        const MsgValue* w = item.Find("word");
        if (w != nullptr && w->text == "你好") found = true;
      }
    }
    Expect(found, "T10e destructor wrote the learned word");
  }
  {  // T10f: OOV score curve - count 1 stays noise, count >= 3 enters 0.62-0.78
    // smoothly under V2; static words and V2=0 keep the legacy floor.
    const auto legacy_score = [](int count) {
      return 0.0001 * (1.0 + std::min(3.0, std::log2(static_cast<double>(count) + 1.0)));
    };
    ExpectNear(UserWordScore(64, false, false), legacy_score(64), 1e-15,
               "T10f V2=0 keeps legacy noise");
    ExpectNear(UserWordScore(64, true, true), legacy_score(64), 1e-15,
               "T10f static word count>=3 keeps legacy floor");
    Expect(UserWordScore(3, false, true) >= 0.62 - 1e-12,
           "T10f V2=1 OOV count 3 enters the band");
    std::string word;
    std::string keys;
    for (const auto& w : {std::string("伱好"), std::string("狃好"), std::string("你号"),
                          std::string("泥嚎")}) {
      const auto readings = s.ci.trans(w);
      if (readings.size() != 2) continue;
      if (s.dict.contains_word(w)) continue;
      std::string k;
      for (const auto& r : readings) k += r[0];
      const auto base = s.engine->generate(k, s.op, nullptr, nullptr, nullptr, nullptr);
      bool present = false;
      for (const auto& c : base) present = present || c.word == w;
      if (present) continue;
      word = w;
      keys = k;
      break;
    }
    Expect(!word.empty(), "T10f OOV probe word");
    if (!word.empty()) {
      const auto score_at = [&](int count) {
        UserLexicon lex(true);
        lex.counts_mut()[word] = count;
        for (const auto& c : s.engine->generate(keys, s.op, nullptr, nullptr, &lex, nullptr)) {
          if (c.word == word) return c.score;
        }
        return -1.0;
      };
      const double s1 = score_at(1);
      const double s3 = score_at(3);
      const double s12 = score_at(12);
      const double s64 = score_at(64);
      Expect(s1 > 0 && s1 < 0.001, "T10f count 1 stays noise");
      Expect(s3 >= 0.62 - 1e-12 && s3 <= 0.78 + 1e-12, "T10f count 3 enters 0.62-0.78");
      Expect(s3 > s1 && s12 >= s3 && s64 >= s12, "T10f smooth monotonic");
      Expect(s64 <= 0.78 + 1e-12, "T10f saturates at 0.78");
      UserLexicon lex_v0(false);
      lex_v0.counts_mut()[word] = 64;
      double v0_score = -1.0;
      for (const auto& c : s.engine->generate(keys, s.op, nullptr, nullptr, &lex_v0, nullptr)) {
        if (c.word == word) v0_score = c.score;
      }
      ExpectNear(v0_score, legacy_score(64), 1e-15,
                 "T10f V2=0 generated user-word score is legacy noise");
    }
  }
  {  // T10g: failed writes back off instead of spinning; Flush is bounded; a
     // given-up writer stays down until a learned word re-arms it (G2/G4).
    // '?' is an invalid Windows filename character: WriteAtomic's CreateFile
    // fails without touching the filesystem (and without a stderr message).
    Backend backend;
    backend.set_user_words_path(TempPath(s, "t10_fail?.json"));
    BackendTestAccess::LearnWord(backend, "你好", 1);
    BackendTestAccess::MarkDirty(backend);
    Expect(BackendTestAccess::WaitFailure(backend, std::chrono::seconds(5)),
           "T10g write failure observed");
    const auto state = BackendTestAccess::State(backend);
    Expect(state.failures == 1, "T10g one failure recorded");
    Expect(state.dirty, "T10g state stays dirty after failure");
    // G3: sample the counter instead of sleeping a fixed 300 ms, and stop
    // asserting before the 1 s backoff can end so a loaded machine cannot flake.
    {
      const auto start = std::chrono::steady_clock::now();
      bool retried = false;
      for (int i = 0; i < 5; ++i) {
        std::this_thread::sleep_for(std::chrono::milliseconds(50));
        if (std::chrono::steady_clock::now() - start >= std::chrono::milliseconds(400)) break;
        retried = retried || BackendTestAccess::State(backend).failures != 1;
      }
      Expect(!retried, "T10g no busy retry inside the 1 s backoff window");
    }
    BackendTestAccess::SetFlushTimeout(backend, std::chrono::milliseconds(100));
    Expect(!backend.FlushUserWords(), "T10g flush is bounded while a retry is pending");

    // Shorten the remaining backoff so the give-up path runs in milliseconds.
    SetUserWordsPersistMaxFailuresForTest(3);
    SetUserWordsPersistBackoffForTest(std::chrono::milliseconds(20));
    Expect(BackendTestAccess::WaitFailures(backend, 3, std::chrono::seconds(5)),
           "T10g writer gives up after the failure limit");
    const std::string good = TempPath(s, "t10_fail_ok/user-words.json");
    BackendTestAccess::SetPath(backend, good);
    BackendTestAccess::SetFlushTimeout(backend, std::chrono::seconds(5));
    // G4: after giving up Flush returns false immediately even though the path
    // is writable again - it must not paper over the dead writer with its own
    // direct write.
    const auto flush_start = std::chrono::steady_clock::now();
    Expect(!backend.FlushUserWords(), "T10g flush returns false after give-up");
    Expect(std::chrono::steady_clock::now() - flush_start < std::chrono::seconds(1),
           "T10g flush after give-up returns promptly");
    std::this_thread::sleep_for(std::chrono::milliseconds(150));
    Expect(BackendTestAccess::State(backend).failures >= 3,
           "T10g given-up writer does not retry on its own");
    // G2: the production re-arm path is MarkUserWordsDirty (what a learned
    // commit calls). The writer itself, not Flush, must persist the word.
    BackendTestAccess::LearnWord(backend, "世界", 2);
    BackendTestAccess::MarkDirty(backend);
    Expect(BackendTestAccess::WaitPersisted(backend, std::chrono::seconds(5)),
           "T10g writer drains after the re-arm");
    Expect(BackendTestAccess::State(backend).failures == 0, "T10g re-arm resets failures");
    Expect(ReadText(good).find("世界") != std::string::npos,
           "T10g re-armed writer wrote the learned word");
    SetUserWordsPersistMaxFailuresForTest(0);
    SetUserWordsPersistBackoffForTest(std::chrono::milliseconds(0));
  }
  {  // T10h: WriteUserWords takes persist_write_mu_ before mu_ (snapshot order ==
     // write order); Flush gives up at its timeout while a writer is blocked.
    const std::string path = TempPath(s, "t10_lock_order/user-words.json");
    Backend backend;
    backend.set_user_words_path(path);
    Expect(BackendTestAccess::WriteHoldsWriteLockWhileWaitingForMu(backend),
           "T10h write lock precedes mu_");
    Expect(BackendTestAccess::FlushTimesOutWhileWriterBlocked(backend),
           "T10h flush times out while the writer is blocked");
    BackendTestAccess::SetFlushTimeout(backend, std::chrono::seconds(5));
    BackendTestAccess::LearnWord(backend, "世界", 2);
    BackendTestAccess::MarkDirty(backend);
    Expect(backend.FlushUserWords(), "T10h flush drains afterwards");
    Expect(ReadText(path).find("世界") != std::string::npos,
           "T10h final file holds the latest snapshot");
  }
  {  // T10h (G5): persist_write_mu_ still covers the serialize -> WriteAtomic
     // span. The hook parks the writer after SerializeSnapshot; a try_lock from
     // this thread must fail. On the pre-P2 code (lock released before
     // WriteAtomic) the probe would acquire it, so the content assertion above
     // alone cannot distinguish the two.
    const std::string path = TempPath(s, "t10_write_lock_scope/user-words.json");
    Backend backend;
    backend.set_user_words_path(path);
    {
      std::lock_guard<std::mutex> lock(g_write_probe_mu);
      g_write_probe_armed = true;
      g_write_probe_entered = false;
      g_write_probe_done = false;
    }
    SetUserWordsWriteTestHookForTest(&WriteLockProbeHook);
    BackendTestAccess::LearnWord(backend, "世界", 2);
    BackendTestAccess::MarkDirty(backend);
    const bool held = ProbeWriterHoldsWriteMu(backend, std::chrono::seconds(5));
    SetUserWordsWriteTestHookForTest(nullptr);
    Expect(held, "T10h persist_write_mu_ held until WriteAtomic");
    Expect(BackendTestAccess::WaitPersisted(backend, std::chrono::seconds(5)),
           "T10h probed write completes");
    Expect(ReadText(path).find("世界") != std::string::npos,
           "T10h probed file holds the learned word");
  }
}

}  // namespace

int main(int argc, char** argv) {
  if (argc < 2) {
    std::fprintf(stderr, "usage: ime_user_words_test <assets dir> [--dump-golden]\n");
    return 2;
  }
  const std::string assets = argv[1];
  const bool dump_golden = argc >= 3 && std::string(argv[2]) == "--dump-golden";
  std::setvbuf(stdout, nullptr, _IONBF, 0);  // crash-safe diagnostics when piped
  Suite s;
  LoadSuite(s, assets);
  SetupDerived(s);
  if (dump_golden) {
    // R1 P1-3: goldens are frozen literals in normal mode; InitGoldens (current
    // implementation's V2=0 outputs) runs only for explicit capture.
    InitGoldens(s);
    std::printf("===GOLDEN-A===\n%s===END===\n", kGoldenA.c_str());
    std::printf("===GOLDEN-B===\n%s===END===\n", kGoldenB.c_str());
    std::printf("===GOLDEN-C===\n%s===END===\n", kGoldenC.c_str());
    std::printf("===GOLDEN-D===\n%s===END===\n", kGoldenD.c_str());
    std::printf("===GOLDEN-E===\n%s===END===\n", kGoldenE.c_str());
    std::printf("===GOLDEN-F===\n%s===END===\n", kGoldenF.c_str());
    std::printf("===GOLDEN-G===\n%s===END===\n", kGoldenG.c_str());
    return g_failures == 0 ? 0 : 1;
  }
  TestT1(s);
  TestT2();
  TestT3(s);
  TestT4(s);
  TestT5(s);
  TestT5bGolden(s);
  TestT6(s);
  TestT7(s);
  TestT8(s);
  TestT9(s);
  TestT10(s);
  std::printf("%s (%d failures)\n", g_failures == 0 ? "user_words_test: PASS" : "FAIL",
              g_failures);
  return g_failures == 0 ? 0 : 1;
}