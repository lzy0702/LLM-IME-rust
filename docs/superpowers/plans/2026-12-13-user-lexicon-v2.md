# M15 实现计划：user-lexicon v2（提示词去重注入 + 静态词频叠加 + 外置条件 N-gram）

- 状态：实现计划（随实现提交）
- 日期：2026-12-13 22:41（北京时间，UTC+8）
- 任务：Tower M15 / 分支 `feat/user-lexicon-v2` / worktree wt-15
- 规格：`docs/superpowers/specs/2026-12-13-user-lexicon-design.md`（R4，已评审 clean 并合并 main）——本计划逐条映射规格 §4–§7 与测试 T1–T8，不重新设计
- 方法：superpowers:executing-plans + test-driven-development（先计划文档提交 → 测试 RED → 实现 GREEN → 全量回归）
- 共享文件：backend.{h,cpp}、CMakeLists.txt、docs/backend-cpp.md 与 M14（feat/context-retention-settings）共享；merge 依赖仅排序，rebase 冲突由本 worker 解决
- 约束：不动 live 后端（`C:\Program Files\llm-ime`）；无新依赖；不做模型 Engram、不做推理 benchmark

## 0. 常量与开关（单一事实源：`user_lexicon.h`）

| 常量 | 值 | 规格落点 |
|---|---|---|
| `kStackBMax` | 0.5（log10 词频单位） | §4.3 |
| `kStackCMax` | 100（饱和点） | §4.3 |
| `kNGramBNG` | 0.05（乘性加成上界 ×1.05） | §4.4.3 |
| `kNGramMaxCtxChars` | 3 | §4.4.2 |
| `kNGramMaxPerCtx` | 8 | §4.4.2 |
| `kNGramMaxPairs` | 4096 | §4.4.2/§4.7 |

开关 `LLM_IME_USER_LEXICON_V2`：`Backend` 构造时读一次（`getenv == nullptr || != "0"` → 启用；命名沿用 `LLM_IME_PROMPT_DEDUP` 惯例，backend.cpp:128），存入 `UserLexicon::v2_enabled_`。**所有 V2 行为统一按 `overlay && overlay->v2_enabled()` 门控**（§4.6）：δ 叠加、截断前加权排序、前缀分数、门控边际、N-gram 加成、提升值 1.05、平局键、提示词过滤；V2=0 时全部回旧值/旧比较器/未过滤 top-50。

## 1. 纯函数（规格 §4.3/§4.4.3，测试 T2）

```
StackDelta(count)      = count <= 0 ? 0 : kStackBMax * min(1, log10(1+count) / log10(1+kStackCMax))
NgramConfidence(count) = min(1, log10(1+count) / 2)          // count=1 → 0.1505149978319906
f(count)               = 1 + kNGramBNG * NgramConfidence(count)
```

T2 断言：`StackDelta(0)=0`；count=1,2,3,8,100,1000 单调不减；`StackDelta(100)=0.5`（容差）；`StackDelta(1000)==StackDelta(100)`（min 饱和，精确相等）。
T6 数值断言用测试内同一全精度公式（R3-2）：`q1=log10(2)/2`、`f=1+0.05·q1`、`f2=f·f`；单加成容差 `|final−s·f|≤1e-12`，排除双加成 `|final−s·f2|>1e-9`。

## 2. 文件级改动映射（规格 §4.8/§7）

### 2.1 `src/user_lexicon.{h,cpp}`（新增）

- `class UserLexicon`（§4.1 签名，签名以实现为准处按规格补全）：
  - 成员：`bool v2_enabled_`、`counts_`（词面→次数）、`ngrams_`（ctx→(next→count)）；不持会话态（tail 一律调用参数，§4.4.4）。
  - `ObserveCommit(tail_before, text, ci)` → 返回 `bool`（是否过门禁）：`NormalizeLearnedWord` 归一 + `ci.trans(word).size()>1` 门禁；过门禁 `counts_[word]+=1`（**无条件**，R2-3）；仅 `v2_enabled_` 时对 tail_before 的 s=1..3 尾缀（UTF-8 边界、含标点原样）各 `ngrams_[suffix][word]+=1`，每次插入后执行容量淘汰（§4.4.2：每 ctx ≤8，全局 ≤4096；淘汰 = count 最小、平局按 `ctx\x01next` 字节序）。
  - `ApplyNgramBoost(cands, tail) const`：`!v2_enabled_` 或 tail 空 → no-op；取 tail 末尾 3/2/1 字符（UTF-8 感知）**最长命中单选**，命中 ctx 下 `word==next && count>0` 的候选各 `score *= f(count)` 一次。
  - `BuildPromptWords(counts, dict, cap, filter_static_duplicates)`：既有规则排序（count 降序、词面升序）→ filter 时滤除 `dict.contains_word` → 截断 cap。
  - `Load(path)`：v1/v2 兼容（§4.6）——words 段沿用旧容错（归一化、坏条目跳过、解析异常→空表+stderr）；ngrams 段可选：类型不符→该段空；条目非法（ctx >3 字符 / next 非法 / count<0）→跳过该条；**加载不重写文件**（T5a）；条目数 >4096 才裁剪（count 降序、键升序裁回 4096，§4.7）。
  - `Persist(path)`：版本 2 JSON `{version:2,words:[...],ngrams:[...]}`；words 词面升序、ngrams 按 (ctx,next) 字节序升序（确定性）；`.tmp`+`rename` 原子替换；V2=0 仍写 v2 且保留已载入 ngrams（§4.6 存储不关）。
  - `NormalizeLearnedWord` 从 backend.cpp 匿名空间迁出为本模块导出自由函数（backend 学习/加载路径全部改走 UserLexicon 后 backend.cpp 不再使用）。
  - 静态帮助 `OverlayDelta(overlay, word)`：`overlay && v2_enabled ? StackDelta(count(word)) : 0`——dict/candidates 消费点统一口径。
- 线程安全：不加锁，全部读写在 `Backend::mu_` 内（§4.7）。

### 2.2 `src/dict.{h,cpp}`

- `contains_word(word) const`：惰性 `mutable unordered_set<string>`（沿用 pair_cache_ 先例，锁内使用），首查构建 ~705k 词面（§5 冷构建 ≤300ms、RSS ≤64MB）。
- `segment_sentence_k(syll, k, lattice, const UserLexicon* overlay=nullptr)`：DP 边代价改 `entry.cost − OverlayDelta(overlay, word)`；`best[]` 剪枝同口径（自然随之）；返回路径 cost 为加权口径（供门控边际/提升同口径）。
- `lookup_words(syll, limit, lattice, const UserLexicon* overlay=nullptr)`：按 `cost − δ` 排序后截断（截断前加权，§4.3）；平局键不变（长音节优先）。
- 豁免点保持：`backend.cpp short_key_has_strong_chinese_word`（阈值门）、`dict_test.cpp` 基线口径——overlay=nullptr 自然豁免。

### 2.3 `src/candidates.{h,cpp}`

- `generate(keys, op, last_result, completer, const UserLexicon* lexicon=nullptr, const std::string* tail=nullptr)`（替换 `user_words` 参数）。
- 用户词块：候选注入与 `max(score, UserWordScore)` 下限改用 `lexicon->counts()`（公式不动，§4.3 豁免行）。
- 叠加生效点：`lookup_words`（16/8/4 三处）、两处 `segment_sentence_k` 传 overlay；前缀分数 `(log10(1+freq)+δ)/6`（两处）。
- N-gram 加成（纯中文唯一所有权）：下限块后、首次 `sort_tiered` 前 `lexicon->ApplyNgramBoost(c, *tail)`（lexicon/tail 判空）。
- `sort_tiered` 平局键（仅 V2=1）：(tier, score, pinyin.size) 后追加词面字节序；V2=0 回旧三键比较器。
- `DictPathMargin(dict, syllables, overlay=nullptr)`、`PromoteHomophone(..., overlay=nullptr)`：内部 DP 传 overlay（`best_cost`、`path->cost` 加权口径）。
- 提升值开关化（R3-1）：`best->score = (overlay && overlay->v2_enabled()) ? 1.0 + kNGramBNG : 1.0`。
- 纯中文次序：下限 → 加成 → sort_tiered → 去重 → 门控（提升值按开关）→ 重排。

### 2.4 `src/mixed_candidates.{h,cpp}`

- `MixedEnv` 增员 `const UserLexicon* lexicon = nullptr; const std::string* tail = nullptr;`。
- `DictSentence`/`PureChineseCandidate` 增 overlay 参数（DP 加权口径）；`PlanRun` 的 `DictSentence`、`PromoteHomophone`（allow_word_level=true）传 `env.lexicon`；`DictPathMargin`（model_run 选择）传 `env.lexicon`。
- 出口唯一加成 pass（R2-1）：`BuildMixedCandidates` 两个返回分支（Literal 早退、主分支）在 `DedupeAndSort` 前对最终向量各调一次 `ApplyNgramBoost(candidates, *env.tail)`（lexicon/tail 判空）；generate 在混输上下文收 tail=nullptr 不加成 → 每候选结构性至多一次 f。
- `DedupeAndSort` 平局键（仅 V2=1）：score 降序后追加词面字节序；V2=0 回旧仅 score 比较器。
- PlanRun covering 排序与多 run 选择窗口用未加成次序（已知有界取舍，§4.4.3）。

### 2.5 `src/backend.{h,cpp}`

- `Backend` 增显式构造函数：`user_lexicon_(读一次开关)`；成员 `unordered_map user_words_` → `UserLexicon user_lexicon_`。
- `init` 提示词：`BuildPromptWords(counts, dict_, 50, v2_enabled())`；空列表 → 无「用户词库」段（既有空列表分支）。
- `handle_commit`：追加前捕获 `tail_before = committed_tail_`（在 `committed_tail_ += new_text` 之前，§4.4.1）；学习点 `learn_user_word(new_text)` → `user_lexicon_.ObserveCommit(tail_before, new_text, ci_)`，返回 true 时 `user_lexicon_.Persist(user_words_path_)`（逐提交持久化照旧）。
- `load_user_words`/`persist_user_words`/`learn_user_word` 删除，改 `user_lexicon_.Load/Persist`；`set_user_words_path`、`init` 调用点同步。
- `generate_pure`：局部 `tail = committed_tail64()`，`ce_->generate(..., &user_lexicon_, &tail)`。
- `generate_mixed`：局部 tail；`MixedEnv{..., &user_lexicon_, &tail}`；两个 lambda 只传 `&user_lexicon_`、tail 传 nullptr（§4.4.4）。
- `user_word_count()`/`status().userWordCount`/`user_data_locked()` 改读 `user_lexicon_.counts()`（wire 字段语义不变）。

### 2.6 `CMakeLists.txt`

- `ime_core` 源列表加 `src/user_lexicon.cpp`；新增 `ime_user_words_test`（link `ime_core` + `psapi`，内存测量用 GetProcessMemoryInfo，先例 mem_load）；staging foreach 列表加该目标。

### 2.7 `test/user_words_test.cpp`（新增，§6 全部）

- 惯例：独立 main + 断言 + 非零退出码；argv[1]=assets 目录（ms_dict.tsv + 两个拼音 yaml，无模型）；夹具内嵌字符串常量 + 临时目录文件。
- RED 先行：对尚不存在的 API 编译失败即 RED 记录；GREEN 逐步转绿。
- 夹具策略：动态从 live 词典派生（在库词/非在库词按 contains_word 实测选定），断言前提成立；V2=0 golden 经旧路径（V2=0 门控 = 旧代码路径）生成后固化为测试内期望串（`--dump-golden` 模式捕获）。
- T1–T8 逐项映射见 §3。

### 2.8 `docs/backend-cpp.md`

- 用户词段落（:56-58）：v2 行为（提示词过滤、词频叠加、条件 N-gram、V2 开关回退）。
- 模块表：加 `user_lexicon.cpp` 行；candidates/mixed_candidates/backend 行补口径。
- 同音词门控 score 口径（:29-30）：V2=1 → `1.05`（=1+B_NG），V2=0 → 旧值 1.0。

## 3. 测试矩阵（T1–T8 → 断言）

| # | 规格 | 断言要点 |
|---|---|---|
| T1 | 提示词过滤 | 静态重复被滤、非收录保留、count 降序/词面升序、cap=50、全重复→空；V2=0（filter=false）= 旧 top-50 未过滤 |
| T2 | StackDelta | §1 全部数值断言 |
| T3 | N-gram 学习 | tail 3 字 → s=1,2,3 三 ctx 各 +1；tail 2/1 字只累加可用长度；>8 字整句/含空白不产生；门禁不过 counts_ 与 ngrams_ 均不动 |
| T4 | 容量淘汰 | 4097 对→恰 4096、淘 count 最小且平局字节序；每 ctx >8 next 同理；Load 裁剪按条目数（4097→4096；≤4096 大字节文件不裁） |
| T5a | v1 迁移 | words 完整、ngrams 空、**文件字节不变** |
| T5b | V2=0 全回退 | ①旧 top-50 未过滤 ②counts_ legacy golden 递增、ngrams_ 不变 ③最终候选输出对固化 golden 逐位一致（含三键全平完整次序）④Persist 仍 v2 且 ngrams 保留 ⑤纯中/混输提升夹具最终分数**恰 1.0**、完整次序与 golden 一致 |
| T5c | 旧 reader/writer | 旧语义（只 Find("words")）读 v2 → words 完整；旧 writer 回写只丢 ngrams |
| T5d | 坏 n-gram 段 | 类型不符/条目非法 → words 完整、ngrams 空、不抛 |
| T5e | 往返确定性 | Persist→Load→Persist 逐字节一致 |
| T6 | 排序融合 | 整句 rank-2 命中升第 1；前缀词 count≥39 反超；原始 top-N 外经 δ 进入（lookup_words 截断口径）；混输单加成 `\|final−s·f\|≤1e-12` 且 `\|final−s·f2\|>1e-9`；临界名次夹具（0.985·f<0.995<0.985·f2）识别双加成；同音提升：纯中 D 饱和 1.0395 时 H=1.05 第 1、混输 PlanRun 与出口后 H 居前；DictPathMargin 叠加翻转（>0.5→≤0.5 及反向）；纯中 fallback 噪声带保持尾部；V2=1 三键全平按词面字节序（sort_tiered 与 DedupeAndSort） |
| T7 | 会话隔离/上下文 | 双会话 tail 隔离（tail 为参数）；3→2→1 回退、空 tail no-op；标点尾缀原样入 ctx（「好。」命中） |
| T8 | 性能 | 冷构建 ≤300ms/RSS ≤64MB；暖 BuildPromptWords P95 ≤1ms；满配 ObserveCommit P95 <1ms；20 keys×100 generate 空 vs 满配 P95 差 ≤0.5ms、无逐键 >2ms；最坏夹具 Persist×100 P95 <30ms（2026-12-16 用户决定放宽，原 <10ms，见 §6）且 n-gram 段 ≤384KiB（与 words 分账）；既有 dict/cand 测试退出码 0 |

## 4. 实施顺序（GREEN 门控，规格 §6）

1. 计划文档提交（本文档）。
2. `user_lexicon.{h,cpp}` + 测试骨架（T2/T3/T4/T5 RED→GREEN）。
3. `dict` contains_word/overlay + `BuildPromptWords` 接线（T1、T6 截断项）。
4. `candidates` 签名/叠加/加成/提升值/平局键（T6）。
5. `mixed_candidates` 增员/口径/出口 pass/平局键（T6 混输项）。
6. `backend` tail 捕获/传参/开关全路径（T5b/T7）。
7. CMake + `ime_user_words_test` 全绿；`ime_dict_test`/`ime_cand_test` 回归退出码 0；T8 实测记录。
8. `docs/backend-cpp.md` 同步；全量构建（build.ps1 -Variant openvino）；提交。

## 5. 构建与验证命令

- 构建：`LLM_IME_TOOLS_ROOT=E:/temp/llm-ime/llm-ime/.tools pwsh -File apps/backend-cpp/build.ps1 -Variant openvino`（worktree 内；ninja/MSVC 经 scripts/npu-env.ps1）。
- 测试资产：`E:/temp/llm-ime/llm-ime/apps/server/assets`。
- 回归：`ime_dict_test <assets>`、`ime_cand_test <assets>` 退出码 0；`ime_user_words_test <assets>`。
- 时间口径：北京时间（UTC+8）。

## 6. 假设与偏差记录

- 规格允许「签名以实现为准」处的实现选择：`ObserveCommit` 返回 bool（持久化时机与旧版一致：过门禁才落盘）；`ngrams()` 只读访问器（测试断言用）；`OverlayDelta` 静态帮助函数。
- 最坏合法夹具（T8/T5）：控制字符 ctx（`\u00xx` 6B）、astral next（U+20BB7 类 4B）、count 10 位（2147483647），4096 对。
- M14/M16 分支尚无提交（2026-12-13 22:41 核对），共享文件冲突面留待 rebase。
- **T8 Persist+Load 阈值放宽（2026-12-16，用户明确决定，M22 恢复轮执行）**：原 <10ms 需单次扫描 ≤~2ms，而 Defender 对每个新 rename 对象的首读（read1）单项即 ~10–16ms（3d98d89 内 A/B 证据：交替内容 10.24 / NO_BUFFERING 10.27 / 4KB 分块 10.43 均不动 read1；稳定文件 ~1ms）；2026-12-15 同机实测往返 P95 22.611ms（persist 3.498 / read1 15.961 / read2 1.196 / load 2.928），其余 T8 子门全绿。新阈值 <30ms（约 25% 余量），不删 T8、不加 Defender 排除、不改其它子门。