# M13 用户词库设计：提示词去重注入 + 静态词频叠加 + 外置条件 N-gram

- 状态：设计稿 **R4**（按 R3 评审 1×P1 + 1×P2 局部修正，待针对性复审；本文档只写设计，未改任何产品代码）；**M32 修订**（2026-12-18，北京时间）：持久化对静态词库去重（`freqs` 段），见下方修订记录
- 日期：2026-12-13 20:04（北京时间，UTC+8；R3 评审 20:01 送达）
- 任务：Tower M13 / 分支 `feat/m13-lexicon-design` / worktree wt-13
- 范围：仅本文档 `docs/superpowers/specs/2026-12-13-user-lexicon-design.md`
- 只读证据来源：`apps/backend-cpp/src/{backend.cpp,backend.h,candidates.cpp,candidates.h,dict.cpp,dict.h,char_index.h,mixed_candidates.cpp,mixed_candidates.h,main.cpp,http_api.cpp,json.cpp}`、`apps/backend-cpp/CMakeLists.txt`、`apps/backend-cpp/test/`、`scripts/gen-dict.mjs`、`docs/backend-cpp.md`
- R1 评审：`.tower/comms/reviews/review-feat-m13-lexicon-design-user-lexicon-design-review-r1.md`（verdict `p1-3items`，fix-then-merge，审的是 commit `973d952`）
- R2 评审：`.tower/comms/reviews/review-feat-m13-lexicon-design-user-lexicon-design-review-r2-r1.md`（verdict `p1-2items`，fix-then-merge，审的是 commit `f682772`）
- R3 评审：`.tower/comms/reviews/review-feat-m13-lexicon-design-user-lexicon-design-review-r3-r1.md`（verdict `p1-1items`，fix-then-merge，审的是 commit `f0a2f0d`）

## 修订记录（R4 → M32，2026-12-18）

Tower M32（用户原话：用户词库持续增长、大量与静态词库重复；去重只保留词频；本期为最小去重步骤，不做 engram 式存储）。只改存储形态与 Load/Persist 行为，候选侧口径（§4.3–§4.5）全部不动；分支 `feat/m32-user-lexicon-dedupe-against-static-d`。

| # | 修订 | 落点 |
|---|------|------|
| 1 | v2 文件新增可选键 `freqs`（`{"词面":count}` 对象映射，词面字节序升序）：已在静态词库（ms_dict.tsv 首列）的词持久化为**仅选择次数**（词面只作映射键，不再写 `{"word","count"}` 文本条目）；不在静态词库的词留在 `words` 段、行为不变；`freqs` 为空时整键省略（文件与 M32 前形态逐字节一致） | §4.6/§4.7、T9 |
| 2 | 去重仅受 `LLM_IME_USER_LEXICON_V2=1` 控制（与提示词过滤同一开关族；V2=0 的 persist 保持旧形态逐字节一致）；静态词库来源三级解析：`UserLexicon::SetStaticDictPath` 显式注入（测试缝）> `LLM_IME_ASSETS` 环境变量 + `/dict/ms_dict.tsv` > exe 相对 repo 默认（镜像 main.cpp）；成员集合在首次去重 Persist 时一次性惰性构建——ms_dict.tsv 实测 708,375 行 / 19.7 MB 全量解析为约 70 万词面 `unordered_set`（约 40–60 MB 堆、进程生命周期常驻，与 `contains_word` 惰性 set 同量级，§5），此后不再重建；路径不可解析/集合为空时退化为旧形态 | §4.6/§4.7 |
| 3 | 加载兼容 v1/v2/v2+freqs：`freqs` 与 `ngrams` 同用整段校验规则（类型不符或任一非法条目 → 该段整体丢弃、words 段保留）；同词同时出现在 `words` 与 `freqs` → `freqs` 覆盖；加载仍永不重写文件 | §4.6、T9 |
| 4 | 排序不变：重载后 `counts_`（词→次数）与去重前完全一致，δ/OverlayDelta 与全部候选输出逐位相同（T9 断言 reload 计数相等、OverlayDelta 相等、generate 全输出相等）；G2 的「存储不变」由 M32 修订为「count 不变、静态词词面文本条目改存 freqs」 | §1.1 G2、T9 |
| 5 | 旧二进制回退语义变化：旧 loader 只 `Find("words")` → 回退写回时丢失 **n-gram 段与 freqs 段（静态词次数）**，非静态词无损（原「只丢 n-gram 段」相应扩大，发布说明须注明） | §4.6、T5c |
| 6 | backend.cpp 零接线改动（M32 范围 = `user_lexicon.{h,cpp}` + 测试 + 本文档）：生产经默认路径解析即生效；`docs/backend-cpp.md` 用户词库段同步更新列为后续任务（M32 范围外） | §7 |

## 修订记录（R3 → R4）

| R3 finding | 级别 | 本版修订 |
|---|---|---|
| 1. 无条件提升常量 1.05 破坏 V2=0 逐位回退：旧实现 `best->score = 1.0`（`candidates.cpp:408`），关加成/平局键不会把提升值改回 1.0，任何实际触发同音提升的输出得 1.05，T5b 全输出 golden 无法同时转绿 | P1 | §4.4.3/§4.6：提升值受**同一开关**控制——V2=0 恰为旧值 **1.0**、V2=1 才为 1.05（`PromoteHomophone` 按 `overlay && overlay->v2_enabled()` 判定，V2=0 时 overlay=nullptr 自然回 1.0）；T5b 新增 ⑤ 纯中文与混输**实际提升夹具**（门控必触发），断言提升候选最终分数恰为 1.0 且最终输出**完整次序**与旧基线逐位一致 |
| 2. T6 的 count=1「精确」断言用截断常量：期望 s×1.00753=0.99241705 与公式真值 s·f=0.9924128636 差 4.186e-6 > 1e-9，正确实现失败；且 `final != s×1.01512` 与实际双加成值 s·f²=0.9998815146 差 1.17e-5，双加成实现同样满足 `!=`，检不出双加成 | P2 | §6 T6：期望改由测试内**同一全精度公式**计算（q1=log10(2)/2=0.1505149978319906，f=1+B_NG·q1=1.0075257498915995，f²=f·f=1.01510813669463），单加成期望按容差比较（\|final−s·f\| ≤ 1e-12）、**排除 f² 也按容差**（\|final−s·f²\| > 1e-9）；移除截断常量 1.00753/1.01512/0.99240/0.99989；临界名次夹具保留（结构性识别双加成，与常量精度无关） |

其余 R3 决议（混输唯一加成点、提升优先级契约、count-only 学习、字节分账）全部保持不动。

## 修订记录（R2 → R3）

| R2 finding | 级别 | 本版修订 |
|---|---|---|
| 1. 混输路径同一候选被加成两次：generate 内部 f × PlanRun f = f²（上界 ×1.1025），违反「每候选至多一次」 | P1 | §4.4.3/§4.4.4 修订：混输管线设**唯一加成点**——两个 MixedEnv lambda 只传 lexicon **不传 tail**（generate 在混输上下文不加成），`BuildMixedCandidates` 在 `DedupeAndSort` 前对最终候选向量做**单次** `ApplyNgramBoost`；结构性保证每候选恰乘一次 f（≤×1.05）。T6 增**精确分数断言**（\|final−s·f\|<1e-9）与**单加成通过、f² 必败的临界名次夹具**（0.985 vs 竞争者 0.995） |
| 2. 乘性加成与 `PromoteHomophone` 优先级未闭合：饱和加成整句 1.0395 > 提升后的固定 1.0，「promote to front」失效；混输先后有歧义 | P1 | §4.4.3 增**优先级契约**：提升常量 1.0 → **1+B_NG=1.05**（= 任一自然 ≤1.0 候选单次加成后的上界），提升候选恒不低于任何受加成竞争者；纯中文次序 = 加成→门控→排序，混输次序 = 门控（PlanRun）→单次加成 pass→排序，两路径下「提升压过单加成」性质均成立并各自成测；T6 断言受加成竞争存在时 H 的**最终名次为第 1**（纯中与混输各一） |
| 3. V2=0 缺 count-only 显式路径（跳过 ObserveCommit 则旧版 count 学习也停）；无条件平局键破坏「次序逐位一致」声明 | P2 | §4.1/§4.4.1/§4.6：`UserLexicon` 持 `v2_enabled_`（构造时读一次开关）；`ObserveCommit` **counts_ 无条件递增**（legacy 词数学习保留），n-gram 累加仅 V2=1；平局键仅 V2=1 启用、V2=0 回旧比较器 → 最终候选次序（含三键全平夹具）与旧基线**逐位一致**；T5b 断言 count 递增 golden + 最终次序全输出对比 |
| 4. 「最坏 69 B/条目」非合法输入上界（astral 4B、控制字符 `\u00xx` 6B、count 可达 10 位）；总文件 >512KB 触发线与无界 words 段混用 | P2 | §4.7 重写：合法输入最坏条目 = 骨架 30B + ctx 3×6B（控制字符）+ next 8×4B（astral）+ count 10 位 = **90B** → n-gram 段满配 ≤361KiB，验收**n-gram 段单独 ≤384KiB**（与 words 分账）；Load 裁剪触发改为**条目数 >4096**（不再看总文件字节）；T8 增最坏合法夹具（控制字符 ctx / astral next / 10 位 count） |

## 修订记录（R1 → R2）

| R1 finding | 级别 | 本版修订 |
|---|---|---|
| 1. N-gram `max(score, ≤0.002)` 对整句（0.99−rank·0.005）与静态前缀词（0.6–0.95）分数层无效 | P1 | §4.4.3 重写为**有界乘性融合** `score×(1+B_NG·q(count))`，对整句/前缀词/模型词分数层产生实际名次变化；§6 T6 改为断言**实际名次变化**而非仅分数被设置 |
| 2. `UserLexicon` 无会话状态却要在候选层读 `committed_tail_`，数据流未闭合；学习端「1–3 字 ctx」含糊 | P1 | 新增 §4.4.4：tail 作为**显式调用参数**贯穿纯中文与混输路径，`UserLexicon` 不存会话态；§4.4.1 学习端对每次提交**分别累加全部可用的 1/2/3 字尾缀**，保留 `ci_.trans` 门禁；§6 T7 补双会话隔离、3→2→1 回退、标点尾缀、门禁测试 |
| 3. 静态叠加未覆盖全部排序消费点（lookup top-N 截断、PromoteHomophone、混输 DictSentence/fallback） | P1 | §4.3 重写为**单一口径契约**：加权代价参与 `lookup_words` 截断前排序；`DictPathMargin`/`PromoteHomophone`/混输 `DictSentence` 与候选分数同口径； nullptr 豁免点逐一列明理由；§4.8/§7 列入 `mixed_candidates.{h,cpp}`、`candidates.h`、`dict.h` |
| 4. 冷构建（惰性 705k set）与 warm 查询共用 <1ms 门槛不一致；「满配 4096 对且文件 ≤256KB」与字节现实矛盾 | P2 | §5 拆分冷/暖预算并实测 set 峰值入验收；§4.7 由序列化器实测（CJK 原样 UTF-8，live 30.6 B/条目）推导最坏 69 B/条目，满配验收改为 **≤384KB**，典型形态 ≤64KB，>512KB 载入裁剪 |
| 5. 回退行为缺 RED/GREEN 验收 | P2 | §6 T5 扩为 T5a–T5e：v1 加载不重写、V2=0 逐项等价旧版且读写不丢 n-gram、旧 reader/旧 writer 语义、坏 n-gram 段不清空 words、往返确定性 |

R1 开放选项按评审指引处理：`B_MAX=0.5/C_MAX=100` 保留为初值（§8）；本期不加 words 20,000 硬顶、不加 `/api/status.ngramCount`；句末标点不清空上下文但必须过测试（T7）。

## 1. 意图与非目标

### 1.1 用户已批准的方向（mission Context 原话为准）

| # | 方向 | 含义 |
|---|------|------|
| G1 | 静态词库重复词不再注入系统提示词 | 启动时注入提示词的「用户词库」列表只保留**词面不在静态词库**的用户词；去掉的是提示词里的重复文本，**不是**删除持久化的词面/次数 |
| G2 | 词面与选择次数仍作为键值保留，用于频率叠加 | `user-words.json` 的 `word→count` 存储不变；count 参与静态词排序（把用户选择叠加到静态词频上），且叠加在**所有影响排序的消费点**同口径生效 |
| G3 | 增加外置条件 N-gram | 从**真实已提交文本**学习「已提交尾部上下文 → 下一个词」的条件统计；限定容量、避免整句与无界膨胀；对整句/静态前缀/模型词候选产生**实际的名次变化**（R1 后明确） |
| G4 | 不做当前模型的真正 Engram | 模型结构不动，不引入模型内记忆模块 |

### 1.2 非目标

- 不改模型架构、不微调、不重训（G4）；本阶段**不做推理 benchmark**（用户明确）。
- 不新增第三方依赖（仅 C++ 标准库 + 现有资产）。
- 不改命名管道/HTTP 线的既有字段语义；`user-words.json` 只做**增量**扩展（新键），`/api/userdata` 输出保持兼容。
- 不动会话/KV/字符集转换/中英混输的切分逻辑（混输路径只增传词库对象与 tail，见 §4.4.4/§4.8）。
- 本设计文档不实现代码；实现改动面清单见 §7。

## 2. 现状证据（基线）

### 2.1 代码基线（行号为 2026-12-13 的 main，R1 已核对项不重复展开）

- **存储**：`Backend::user_words_` 为 `std::unordered_map<std::string,int>`（`backend.h:133`），默认路径 `%LOCALAPPDATA%\llm-ime\user-words.json`（`main.cpp:124-133`，`LLM_IME_DYNAMIC_WORDS_PATH` 可覆盖）。
- **学习**：commit 且 `req.learn && new=true` 且有新提交文本时 `learn_user_word`（`backend.cpp:627-629`）；`NormalizeLearnedWord` 要求 2–8 字符且仅字母数字/非 ASCII（`backend.cpp:52-70`）；`ci_.trans(word).size()>1` 门禁（`backend.cpp:837-844`）。每次学习立即全量重写文件。
- **持久化**：版本 1 JSON `{version:1,words:[{word,count}]}`，词面升序；`.tmp`+`rename` 原子替换（`backend.cpp:807-835`）；读取容错跳过坏条目（`backend.cpp:775-805`）。
- **序列化器**：`EscapeString` 仅转义 `"`、`\`、控制字符与 <0x20（`json.cpp:181-203`），**CJK 按原样 UTF-8（3 B/字）写出**——字节预算的推导基础（§4.7）。
- **提示词注入**：count 降序（同 count 词面升序）取前 50、**不做静态词库过滤**拼入系统提示词（`backend.cpp:107-120`）；`LLM_IME_PROMPT_DEDUP` 双评估逻辑（`backend.cpp:124-133`）。
- **候选加权（纯中文，B2 更新）**：V2=1 且非静态词 count≥3 时 `UserWordScore=0.62+0.16·min(1,log2(count/3)/4)`（0.62–0.78，count≥48 饱和）；其余情况（V2=0、静态词、count<3）保持 legacy `0.0001·(1+min(3,log2(count+1)))` 噪声级。0.62–0.78 与词典前缀词 0.6–0.95 **有意重叠**：排序先比 tier（整句 > 多字词 > 单字），同分再比拼音长度与 V2 词面平局键，分值带只影响同 tier 内次序。用户词①额外产出低分候选②对同词面候选取 `max` 分数下限；count 不影响静态词频与 DP。
- **静态词频**：`ms_dict.tsv` 第三列语料词频（webdict+jieba，0=未知；`gen-dict.mjs:69-89`）；`WordCost(freq)=9.3−log10(1+max(freq,100))`（`dict.cpp:14-15,86-88`）；整句候选 `0.99−rank·0.005`（`candidates.cpp:156`）；前缀词 `0.6+0.35·min(1,log10(1+freq)/6)`（`candidates.cpp:172,192`）。
- **R1-3 相关消费点（本版新增证据）**：
  - `Dict::lookup_words` 按**原始** `entry.cost` 排序并截断到 limit（8/16/4；`dict.cpp:186-205`；调用 `candidates.cpp:92,184`）——只改之后的前缀分数时，原始 top-N 之外的高 count 词永远进不了候选。
  - `PromoteHomophone` 内部直接读原始 DP（`candidates.cpp:354-410`，`:371` `segment_sentence_k(syllables,4)`；`:408` 提升置 `score=1.0`）；调用点：纯中文 `candidates.cpp:339`、混输词级 `mixed_candidates.cpp:168`。
  - `DictPathMargin` 读原始 DP（`candidates.cpp:347-352`）；调用点：混输 model_run 选择 `mixed_candidates.cpp:349`。
  - 混输路径：`DictSentence` 原始 DP（`mixed_candidates.cpp:66-72`），供 `PureChineseCandidate`（score 1e-5，`:85-102,13`）与 `PlanRun.dict_word`（`:137`，covering 候选经 `DictCandidate` 固定 0.99，`:74-83`）；`DedupeAndSort` 仅按 score 排序（`:32-52`）；多 run 组合 `score *= candidate.score` 连乘（`:293`）。
  - `MixedEnv` 仅含 `dict/english/segment_candidates/segmentations` 四个成员（`mixed_candidates.h:16-25`），无词库与 tail 通道。
- **会话 tail 生命周期（R1-2 相关）**：`committed_tail_` 随会话保存（`backend.cpp:192`）、恢复/回放（`:200-234`）、`reset_context` 清空（`:172`）；`committed_tail64()` 返回尾部 ≤64 字符（`:410-416`）；commit 在 `:614` 追加文本、`:627-629` 学习——学习发生在追加**之后**，n-gram 上下文须在追加前捕获。
- **测试现状**：无 gtest；`main()`+printf+退出码的独立可执行（`test/dict_test.cpp`、`test/cand_test.cpp`），CMake 目标与 DLL staging 见 `CMakeLists.txt:112-126,133`；`test/memload/run-existing-tests.ps1` 逐跑核对退出码；候选测试可无模型跑词典路径（`cand_test.cpp:48-55`）。
- **文档现状**：`docs/backend-cpp.md:56-58` 描述版本 1 JSON 与前 50 词注入（实现时同步更新，§7）。

### 2.2 数据快照（只读复核）

- mission 快照（主会话评估时点）：383 词；276 个（72.1%）已在静态词库；前 50 高频词 **49 个静态重复**；315 个 count=1。
- R1 撰写时复核（2026-12-13 18:40 北京时间）：403 词；294 个（73.0%）词面在静态词库（`apps/server/assets/dict/ms_dict.tsv` 705,610 个唯一词面，原始词面列匹配；运行时成员判定以成功加载的 Dict 条目为准，是其子集）；前 50 中 49 个静态重复；331 个 count=1；max 8。
- R2 修订时复核（2026-12-13 19:05 北京时间）：live 文件 **440 条 / 13,445 B / 30.6 B 每条**（CJK 原样 UTF-8）——文件持续增长，容量与字节预算按 §4.7 推导值验收，不按当日条数。
- 结论：提示词注入的绝大部分 token 是静态词库已收录词（G1 过滤空间明确）；count 普遍 ≤8，叠加与 N-gram 公式须在小 count 区间就有可测的名次效果且早饱和。

## 3. 备选方案与取舍

| 方案 | 做法 | 优点 | 缺点/代价 | 结论 |
|------|------|------|-----------|------|
| A. 静态词频叠加 | count 经确定函数折算为 log10 词频增量 δ，在**全部排序消费点**同口径生效（§4.3 契约） | 改动局部（Dict 不可变，叠加在候选层查表生效）；无新存储；δ=0 时逐位等价旧行为；小 count 即有排序效果 | 只提升「已在静态库」的词；生词由既有用户词路径兜底 | **采用**（G2 主体） |
| B. 外置条件 N-gram | 进程内学习「已提交尾部 1/2/3 字尾缀 → 下一个词」计数表，容量受限、持久化；候选阶段**有界乘性加成**（§4.4.3），可实际改变整句/前缀词/模型词名次 | 捕捉搭配/续写关系（A 只看词不看上下文）；纯查表无依赖、可测试；从真实提交学习 | 需新存储段与容量治理；数据稀疏期收益有限 | **采用**（G3） |
| C. 模型 Engram | 模型内加条件记忆模块（哈希 n-gram 嵌入/记忆层），随模型推理 | 与语义概率融合最自然 | 需改架构+训练/微调+新 GGUF 算子，llama.cpp 上游支持不确定；0.3B/0.8B 现成模型无法直接加装；用户词量级（数百词）收益存疑；本阶段禁推理 benchmark 无法验证 | **不采用**（G4，留作后续模型侧议题） |
| D. 维持现状 | 仅提示词注入+噪声级分数下限 | 零改动 | 72–73% 注入词为静态重复；count 再高也不改变静态词排序 | 不采用（G1 动机） |

取舍记录：A 与 B 正交可叠加——A 改**全局词排序**，B 改**上下文条件排序**；R1 finding 1 指出现版 B 的 `max()` 下限融合对主要分数层无效，本版改为乘性融合（§4.4.3）而非收窄 G3。C 被否的核心原因是改动面（模型+训练+上游）与当前可验证性不匹配。

## 4. 设计

### 4.1 新增模块与数据结构

新文件 `apps/backend-cpp/src/user_lexicon.{h,cpp}`（无新依赖）承载全部纯函数与新存储；`Backend` 持有一个 `UserLexicon` 实例替代裸 `user_words_` map。**`UserLexicon` 不持有任何会话态**：上下文 tail 一律由调用方按次传入（§4.4.4）。

```cpp
// user_lexicon.h（设计稿，签名以实现为准）
class UserLexicon {
 public:
  explicit UserLexicon(bool v2_enabled);   // Backend 构造时读一次 LLM_IME_USER_LEXICON_V2（§4.6）
  bool v2_enabled() const { return v2_enabled_; }
  const std::unordered_map<std::string, int>& counts() const;

  // 学习入口。tail_before = handle_commit 追加新文本【之前】的 committed_tail_；
  // text = 本次提交文本。内部保留现门禁：NormalizeLearnedWord(text) 归一 +
  // ci_.trans(word).size()>1（backend.cpp:838-842）；门禁不过则 counts_ 与 ngrams_ 均不动。
  // 通过门禁后：counts_[word]+=1 ——【无条件，V2=0 亦保留 legacy 词数学习】（R2-3）；
  // 随后仅当 v2_enabled_：对 tail_before 的每个可用尾缀长度 s=1..3（尾缀字符数 ≥ s）
  // 分别 ngrams_[suffix(tail_before,s)][word]+=1（§4.4.1）；V2=0 跳过本段（count-only）。
  void ObserveCommit(const std::string& tail_before, const std::string& text,
                     const CharIndex& ci);

  // 确定性纯函数（可单测）
  static double StackDelta(int count);                    // §4.3 词频叠加量 δ（log10 单位）
  static double NgramConfidence(int count);               // §4.4.3 q ∈ [0,1]
  static std::vector<std::string> BuildPromptWords(
      const std::unordered_map<std::string, int>& counts,
      const Dict& dict, std::size_t cap,
      bool filter_static_duplicates);                     // §4.2；V2=0 传 false → 旧 top-50 未过滤

  // 查询侧（无状态；tail 由调用方传入）
  // v2_enabled_ 为 false 时无条件 no-op（V2=0 不生效，R2-3）；否则对 cands 中
  // word==next 且命中最长上下文尾缀的候选就地乘性加成（§4.4.3）；
  // tail 为空或无命中时为 no-op。纯中文与混输路径共用同一实现；每候选至多乘一次（§4.4.3 唯一所有权）。
  void ApplyNgramBoost(std::vector<Candidate>& cands, const std::string& tail) const;

  bool Load(const std::string& path);                     // 兼容版本 1/2（§4.6）
  bool Persist(const std::string& path) const;            // 原子写（§4.7）

 private:
  bool v2_enabled_;
  std::unordered_map<std::string, int> counts_;           // 词面→次数
  std::unordered_map<std::string, std::unordered_map<std::string, int>> ngrams_;  // ctx→(next→count)
};
```

签名改造（全部为「加参数、默认 nullptr/空」的增量式改动）：

- `Dict::contains_word(const std::string&) const`：惰性 `mutable unordered_set<std::string>`（沿用 `dict.cpp` `pair_cache_` 的 const+mutable+锁内使用先例，`dict.h:45-46`）；705k 词面 set 估算 30–40MB，仅首次查询（存在用户词时）构建，冷/暖预算见 §5。
- `Dict::segment_sentence_k(syll, k, lattice, const UserLexicon* overlay=nullptr)`、`Dict::lookup_words(syll, limit, lattice, const UserLexicon* overlay=nullptr)`：overlay 非空时生效代价 = 原始代价 − δ（§4.3）。
- `CandidateEngine::generate(keys, op, last_result, completer, const UserLexicon* lexicon=nullptr, const std::string* tail=nullptr)`（替换现 `user_words` 参数，`candidates.h:48-51`）。
- `DictPathMargin(dict, syllables, const UserLexicon* overlay=nullptr)`、`PromoteHomophone(dict, syllables, dict_word, candidates, allow_word_level, const UserLexicon* overlay=nullptr)`（`candidates.h:60-66`）。
- `MixedEnv` 增员 `const UserLexicon* lexicon = nullptr; const std::string* tail = nullptr;`（`mixed_candidates.h:16-25`）。

### 4.2 G1：提示词注入过滤（投影 ≠ 存储）

`Backend::init`（`backend.cpp:107-120`）改为调用 `UserLexicon::BuildPromptWords(counts_, dict_, 50, user_lexicon_.v2_enabled())`：按既有规则排序（count 降序、词面升序）→（`filter_static_duplicates=true` 时）**滤除** `dict_.contains_word(word)` 为真的词面 → 截断 50；全滤除时提示词无「用户词库」段（既有空列表分支支持）。V2=0 传 `false` → 旧规则 top-50 原样（§4.6）。

**明确区分**：过滤只作用于提示词投影；`counts_` 与 JSON 持久化**不删不改**任何词面/次数。提示词变短 → `build_prompt` token 数下降；`LLM_IME_PROMPT_DEDUP` 双评估逻辑不动。（M32 修订：「持久化不删不改」仅对 `counts_` 与提示词投影继续成立；V2=1 的持久化把静态词的 `{"word","count"}` 文本条目改存 `freqs` 段——count 保留、词面只作键，见 §4.6。）

### 4.3 G2：静态词频叠加——单一口径契约

叠加量纯函数（count≥1，否则 δ=0；R1 决议：常量为待实测初值）：

```
δ(count) = B_MAX · min(1, log10(1+count) / log10(1+C_MAX))
B_MAX = 0.5（log10 词频单位），C_MAX = 100（饱和点）
参考值：count=1→0.075、3→0.150、8→0.238、100→0.5（δ 等价词频 ×10^δ，最大 ≈3.16×）
```

**契约**：同一次 `generate()` / `BuildMixedCandidates()` 调用内，所有影响排序的代价、边际与分数必须使用**同一个 overlay 指针**（由 `Backend` 贯穿传入），不允许「候选分数带叠加、门控边际不带」的混用。消费点全表：

| 消费点 | 位置 | 现状 | 修订后 |
|---|---|---|---|
| 整句 DP（主/备切分） | `candidates.cpp:100,138` → `dict.cpp:126-184` | 原始 `WordCost(freq)` | 展开代价 `WordCost(freq) − δ(word)`；`best[]` 剪枝同口径 |
| 词典词查找**截断前排序** | `candidates.cpp:92`（limit 8/16）、`:184`（limit 4）→ `dict.cpp:199-203` | 按原始 cost 排序截断 | 按 `cost − δ` 排序后截断——加权代价参与**截断前**比较，原始 top-N 之外的高 count 词可进入候选 |
| 前缀词分数 | `candidates.cpp:172,192` | `log10(1+freq)` | `(log10(1+freq) + δ(word))/6` |
| 同音词门控边际 | `DictPathMargin` `candidates.cpp:347-352`；调用 `mixed_candidates.cpp:349` | 原始 DP | overlay 口径 |
| 同音词提升 | `PromoteHomophone` `candidates.cpp:354-410`（内部 `:371` DP）；调用 `candidates.cpp:339`、`mixed_candidates.cpp:168` | 原始 DP | overlay 口径（`best_cost`、`path->cost` 与候选分数同口径） |
| 混输整句/纯中 fallback | `DictSentence` `mixed_candidates.cpp:66-72`（调用 `:91,:137`） | 原始 DP | overlay 口径 |
| 用户词下限 | `candidates.cpp:302-307` | `max(score, UserWordScore)` | **不变**（叠加之外的最小保证；`UserWordScore` 后为 V2 门控曲线 0.62–0.78，见 docs/backend-cpp.md「OOV 分数曲线」） |

**豁免点**（保持原始口径，overlay=nullptr，理由如下）：

- `backend.cpp:527` `short_key_has_strong_chinese_word`：读 `hits[0].freq ≥ 200000` 作中英边界**阈值门**，不是排序分；叠加会扰动阈值语义。
- `test/dict_test.cpp:49,56`：基线测试口径。
- 混输 `LiteralCandidate`/`RawLiteralCandidate`/`LeadingLiteral`（`mixed_candidates.cpp:104-122,371-379`）：英文原串，非中文词面排序对象（若词面恰命中 next 仍按 §4.4.3 统一规则处理，见下）。

**兼容性**：overlay 为空（或 `LLM_IME_USER_LEXICON_V2=0`，§4.6）时 δ≡0：所有分数、截断成员与次序（含旧三键比较器——平局键仅 V2=1 启用，§4.5）同旧版基线逐位一致。

### 4.4 G3：外置条件 N-gram

#### 4.4.1 学习（真实已提交文本；全部可用尾缀；保留门禁）

触发点与用户词学习相同：`handle_commit` 中 `req.learn && new=true` 且实际产生新提交文本（`backend.cpp:627-629` 调用点改传参数）。**上下文捕获**：在 `committed_tail_ += new_text`（`backend.cpp:614`）**之前**保存 `tail_before = committed_tail_`，与 `new_text` 一起传入 `ObserveCommit`（现学习发生在追加之后，必须先捕获）。

每次提交（在 `backend.cpp:627-629` 处、`mu_` 锁内）：

1. `word = NormalizeLearnedWord(text)`；`ci_.trans(word).size() > 1` 门禁保留（`backend.cpp:838-842` 同款）；不过门禁 → counts_ 与 ngrams_ 均不动。
2. `counts_[word] += 1`（现行为；**无条件执行**——V2=0 时 legacy 词数学习与逐提交持久化照旧，R2-3 count-only 路径）。
3. **仅当 `v2_enabled_`（V2=1）**：对 tail_before 的每个可用尾缀长度 s ∈ {1,2,3}（尾缀字符数 ≥ s，UTF-8 字符边界、含标点原样）分别 `ngrams_[suffix_s][word] += 1`——一次观测最多产生 3 个 (ctx,next) 对；这使查询端 3→2→1 最长命中回退在每个长度上都有数据（R1 finding 2）。容量上限按对计（§4.4.2）。V2=0 跳过本段（不学习 n-gram，§4.6）。

#### 4.4.2 容量与淘汰（有界、确定性）

| 约束 | 值 | 说明 |
|------|-----|------|
| ctx 长度 | ≤3 字符 | 学习时截断；排除整句作键 |
| next 长度 | 2–8 字符 | 复用 `NormalizeLearnedWord`；排除整句作值 |
| 每 ctx 的 next 数 | ≤8 | 超出淘汰 count 最小者（平局按 next 字节序升序） |
| 全局 (ctx,next) 对数 | ≤4096 | 每次插入后超限即淘汰：count 最小者，平局按 `ctx\x01next` 字节序升序；载入裁剪同规则 |

内存估算：4096 对 × ~64B ≈ 260KB，加 map 开销 <1MB。淘汰不用时钟/随机数，纯 (count, 键序)。

#### 4.4.3 有界融合（R1 finding 1 重写：对目标分数层产生实际名次变化）

```
q(count)    = min(1, log10(1+count) / 2)            ∈ [0,1]，count≈99 饱和
f(count)    = 1 + B_NG · q(count)                    B_NG = 0.05（初值），上界 ×1.05
加成规则    ：命中候选 score ×= f(count)
```

- **命中判定**：取 tail 末尾 3/2/1 字符（UTF-8 边界感知），**最长命中单选**——s=3 的尾缀在 `ngrams_` 中有键则只用它，否则退 s=2、再退 s=1、无命中 no-op（不回退叠加、不跨长度求和）。该 ctx 下 `word == next` 且 count>0 的候选各乘一次 f；每候选至多加成一次。
- **为什么乘性而非加性**：目标分数层量级差异大——整句层 `0.99−rank·0.005`（间距 0.005，`candidates.cpp:156`）、前缀词层 0.6–0.95、模型词层 = model_prob。单一加性常数无法同时重排两层；乘性单一常数即对各层按分数比例生效、保持未加成候选对的相对次序、有界 ×1.05、不触碰 model_prob。
- **名次变化算例**（T6 钉死；数值为约略示例，测试断言按全精度公式计算，R3-2，见 §6）：整句层 rank-2（0.985）命中 count=1（q=0.1505，f=1.0075）→ 0.9924 > 0.99，升至 rank-1；前缀词 0.75 对邻位 0.78 需 f>1.04，即 q≥0.8 → count≥39 时反超。小 count 即有界内效果、高 count 饱和，符合 live 分布（count≤8 常见）。
- **施加时机与唯一所有权**（R2-1：同一候选端到端恰乘一次 f，混输不得出现 f²）：
  - 纯中文（唯一所有权 = `CandidateEngine::generate` 内部）：用户词下限块（`candidates.cpp:302-307`）之后、首次 `sort_tiered`（`:319`）之前调 `lexicon->ApplyNgramBoost(c, *tail)`；该路径无第二加成点。
  - 混输（唯一所有权 = `BuildMixedCandidates` 出口单次 pass）：两个 `MixedEnv` lambda **只传 lexicon、不传 tail**（§4.4.4），故 `PlanRun` 消费的 `env.segment_candidates(...)` 返回值（`mixed_candidates.cpp:148-165`）**未加成**到达；`PlanRun` 与 `generate` 在混输上下文均不加成。`BuildMixedCandidates` 在局部 `candidates` 向量进入 `DedupeAndSort` 之前对其整体调一次 `ApplyNgramBoost(candidates, *env.tail)`——两个返回分支（Literal 早退 `:321-325` 与主分支 `:383`）互斥，单次调用恰经一次 pass；covering/partial 拼接产物（`SingleRunCandidates :199-225` 拷贝分数、`MultiRunCandidates :298-307` 连乘）、纯中 fallback、leading/raw literal 全部在同一次 pass 中按各自最终词面判定，**每候选结构性地至多乘一次 f**。
  - 已知且有界的取舍：`PlanRun` 的 covering 排序（`:170-171`）与多 run 组合选择窗口（每 run 前 3，`:257`）使用未加成次序——饱和加成（≤5%）极少跨越 3 名窗口，v1 接受；若后续需要加成参与选择，可把该唯一 pass 前移到组合选择之前，仍保持单点不变式。
  - 连乘语义：多 run 组合分数 = 各段 covering 分数之积（`:293`），段内因子为未加成值；组合候选的最终词面在唯一 pass 中至多乘一次 f。
- **与 `PromoteHomophone` 的优先级契约**（R2-2 统一性质；R3-1 提升值受开关控制）：
  - **提升值（受开关控制，R3-1）**：`candidates.cpp:408` 的 `best->score`——**V2=1 时 `1 + B_NG = 1.05`；V2=0 时恰为旧值 `1.0`**。`PromoteHomophone` 按与加成相同的开关判定：`overlay && overlay->v2_enabled()`（V2=0 时 overlay=nullptr，回退 1.0 是指针语义的自然结果，无需额外状态）。1.05 的依据（V2=1）：自然分数 ≤1.0 的候选（model_prob ≤1、整句 ≤0.99、`DictCandidate` 0.99）单次加成后 ≤1.05，故提升值恒**不低于**任何受加成竞争者；提升候选自身若再命中加成可 >1.05（只会更强）；R2 finding 2 的反例（饱和整句 D=0.99×1.05=1.0395 > 提升后 1.0）随之消除：H=1.05 > D=1.0395。1.0 的依据（V2=0）：无加成无新平局键时提升值必须与旧实现相同，否则 §4.6 的全输出逐位回退被破坏（R3 finding 1）。
  - **纯中文次序**：下限 → 加成 → `sort_tiered` → 去重 → 门控（提升值按上述开关规则）→ 重排（既有结构，`candidates.cpp:319,321-333,338-342`，仅插入加成与开关化提升值）。
  - **混输次序**：covering 组装 → 门控（`PlanRun :167-169`，提升值按开关规则，其判定基于 model_prob 与路径代价、不读 score，`candidates.cpp:359-406`）→ 唯一加成 pass → `DedupeAndSort`。两路径次序结构不同（纯中文门控在 generate 内、混输门控在 PlanRun 内，系既有管线位置），但**统一性质相同（按开关档位）**：V2=1——提升候选（1.05，自身命中加成则更高）恒排在任何单次加成竞争者（≤1.05）之上或持平，平局按 §4.5 平局键确定；V2=0——提升值 1.0=旧值、无加成、无新平局键，行为与旧版逐项一致。
  - 理由：门控证据强度（模型 ratio ≥4 或几何平均 ≥0.3，且词典边际 ≤0.5，`candidates.cpp:393-399`）高于单次上下文命中；`docs/backend-cpp.md:29-30` 与 node parity 口径均为 promote-to-front，V2=1 的提升值 1.05 是保留该语义的最小改动（实现 PR 同步更新文档，§7），V2=0 保留 1.0 保证逐位回退。
  - 生成后既有管线（`append_english_tail`/`refine_english_first`，`backend.cpp:470-511`）物理移动候选并设分数，属门控/加成之后的既有步骤，不受本契约影响（现状保持）。
- **边界语义**：既有用户词 `max` 下限先施加，乘性加成作用于下限后的分数；不做 clamp：命中候选 score 最高可至原值 ×1.05。噪声带候选（混输 fallback 1e-5/2e-5、raw literal）比例变化不可感知、保持尾部——**G3 的重排目标是整句/前缀词/模型词等有意义的分数层**，不承诺把噪声带候选抬离底部（R1 finding 1 的「收窄」选项未采用，改为覆盖目标层）。
- tier 归属不变（由覆盖结构决定，`candidates.cpp:48-51`）；加成只改层内次序，不改候选集合与 modelProb。

#### 4.4.4 会话上下文数据流闭合（R1 finding 2）

- **不变式**：`UserLexicon` 只存跨会话持久数据（counts_/ngrams_）；**tail 永远是调用参数**，不存入学习器（`committed_tail_` 随会话保存/恢复/清空，`backend.cpp:172,192,224-230`，存进学习器就会串会话）。
- **纯中文路径**：`Backend::generate_pure`（`backend.cpp:435-445`）取 `committed_tail64()`（`:410-416`）为局部 `tail`，`ce_->generate(keys, op_, &last_result_, &completer, &user_lexicon_, &tail)`。
- **混输路径**：`Backend::generate_mixed`（`:447-468`）同样取 tail，构造 `MixedEnv{..., lexicon=&user_lexicon_, tail=&tail}`；env 的两个 lambda（`:450-461`）把 **lexicon 透传给 `ce_->generate` 但 tail 传 nullptr**——叠加/用户词下限照常生效，N-gram 加成不在 generate 内发生（§4.4.3 唯一所有权）；`BuildMixedCandidates` 内部消费 `env.lexicon`（DictSentence/PromoteHomophone/DictPathMargin，§4.3）与 `env.tail`（出口唯一加成 pass，§4.4.3）。
- **会话正确性来源**：`committed_tail_` 在 `mu_` 锁内始终属于 `active_session_`；按次传实参即天然隔离，无需快照或复制。
- **reset 语义**：`reset_context` 清空 tail（`backend.cpp:172`）后查询端空尾缀无命中、无加成，直到下次 commit 重建上下文——与「上下文重置」直觉一致，无需特判。

#### 4.4.5 与模型 Engram 的边界

本设计全部在候选层查表，模型、KV、提示词评估均不因 N-gram 改变；后续若做真 Engram（方案 C），`ngrams_` 数据可直接作为其训练/初始化语料，存储结构不必废弃。

### 4.5 确定性融合规则（汇总）

对同一 keys + 同一持久化状态 + 同一资产 + 同一会话 tail，输出候选列表**逐位一致**：

1. 所有加成均为纯函数：δ(count)、q(count)、`max`/乘法组合；无时钟、无随机、无容器迭代序参与**分数**。
2. 排序平局键（**仅 V2=1 启用**）：`sort_tiered`（`candidates.cpp:311-317`）在 (tier, score, pinyin.size) 后追加**词面字节序升序**；`DedupeAndSort`（`mixed_candidates.cpp:33-34`，现仅按 score）同样追加——消除 `unordered_map` 迭代序 + 非稳定 `std::sort` 的隐性不定。**V2=0 时两处回旧比较器**（旧三键/仅 score），保证最终候选次序与旧版基线逐位一致（§4.3/§4.6，T5b）；旧版三键全平时次序由容器迭代序决定，golden 夹具经旧路径生成后固化。
3. 淘汰/裁剪平局一律按字节序（§4.4.2）；提示词列表排序规则不变（`backend.cpp:110-113`）。
4. 跨设备：加成只依赖整数 count 与 double `log10`，无设备分支；预期不放大现有 cpu/igpu/dgpu ≤0.04 模型概率数值差（`docs/backend-cpp.md:143-158`）。

### 4.6 旧 JSON 兼容、迁移与回退

**版本 2 schema（增量扩展）**：

```json
{
  "version": 2,
  "words": [{ "word": "…", "count": 3 }],
  "freqs": { "…2–8字符…": 3 },
  "ngrams": [{ "ctx": "…≤3字符…", "next": "…2–8字符…", "count": 2 }]
}
```

- `words` 段格式、排序（词面升序）、容错与版本 1 完全一致；`ngrams` 为新增可选键，`(ctx,next)` 字节序升序，序列化确定。
- **M32 `freqs` 段**：静态词库（ms_dict.tsv 首列）已收录词的**仅次数**条目——词面作对象映射键（合法 learned-word 形态 2–8 字符，持久化前已归一化）、字节序升序、`{"词面":count}` 无 `word/count` 包装；空时整键省略（文件与 M32 前形态逐字节一致）。加载与 `ngrams` 同规则：类型不符或任一非法条目（键非法/非整数/负数）→ 该段整体丢弃、words 保留；与 `words` 段同词冲突时 `freqs` 覆盖。去重仅 V2=1 生效（V2=0 存储不关、形态不变）；静态词库来源 = `SetStaticDictPath` 注入 > `LLM_IME_ASSETS` > exe 相对默认，成员集合首次去重 Persist 惰性构建。
- **新读旧（迁移）**：版本 1（或缺 `ngrams`/`freqs`）→ words 照常、缺失段为空；**加载本身不重写文件**，直到下一次学习事件才落盘版本 2（T5a 钉死；M32 后旧文件中的重叠条目照常加载，首次学习事件落盘时才去重）。
- **旧读新（回退）**：旧 loader 只 `Find("words")`、忽略未知键（`backend.cpp:783`），版本 2 文件可被旧二进制读取；旧 writer 下次持久化写回版本 1，**丢 n-gram 段与 freqs 段（静态词次数）**，非静态词词面/次数无损（M32 修订，原「只丢 n-gram 段」）——发布说明须注明。
- **开关** `LLM_IME_USER_LEXICON_V2`（`Backend` 构造时读一次，存入 `UserLexicon::v2_enabled_`，§4.1）：未设或 `=1` 启用全部新行为；`=0` 时——
  - **count-only 学习**（R2-3）：`ObserveCommit` 仍按旧门禁递增 `counts_[word]` 并逐提交持久化（legacy 词数行为不变），n-gram 累加跳过；
  - 查询端：`ApplyNgramBoost` no-op、δ≡0（DP/截断/前缀/门控逐位回旧版）、**同音提升值回旧值 1.0**（`PromoteHomophone` 受同一开关控制，R3-1）、提示词按旧规则 top-50 未过滤、平局键回旧比较器 → **最终候选输出（分数、截断成员、次序，含三键全平与实际触发提升的夹具）与旧版基线逐位一致**（T5b 全输出对比，而非仅 DP/前缀分数）；
  - **存储不关**：文件仍按版本 2 读写，Persist 保留已载入的 ngrams 段（切回 V2=1 不丢数据）。
  命名沿用 `LLM_IME_PROMPT_DEDUP` 惯例（`backend.cpp:128`）。
- 损坏文件：沿用现容错（解析异常 → 空表 + stderr，`backend.cpp:801-804`）；`ngrams` 段类型不符或条目非法 → 该段按空处理，**不清空有效 words**（T5d）。

### 4.7 容量、原子持久化与线程安全

- **words 段（B2 更新）**：内存 `counts_` 上限 `kMaxWordCount=16384`，淘汰优先级 count 升序 → LRU 降序 → 词面字节序；学习新词先腾位再插入（满库且存量 count≥2 时新词不会被立即淘汰），Load 后同样裁剪到上限。`last_use_` 仅会话内、不持久化，重启后 LRU 退化为字节序。首音节倒排索引随 `counts_` 变更标脏、下次查询重建（增量学习/淘汰直接维护）。总文件字节仍不作为容量触发线（R2-4），words 与 n-gram 预算分账。
- **freqs 段（M32）**：与 words 分账、同样不裁剪；最坏条目 = 词面键（8 astral 字符 32B + 引号 2B）+ `:` + count 10 位 + 分隔符 ≈ 45B，对比 words 段最坏条目 90B（§4.7 n-gram 推导同法）——每个静态词条目省 ≥45B（典型 CJK 词省 ≈15–18B，即 `{"word":"","count":}` 骨架减去映射分隔符）。合成 10k 词实测（T9）：去重后文件小于旧形态，量级与每条节省一致。成员集合的一次性代价（R1 P2-1）：首次 V2=1 去重 Persist 时全量解析 ms_dict.tsv（实测 708,375 行 / 19.7 MB）构建约 70 万词面的 `unordered_set`，约 40–60 MB 堆、进程生命周期常驻（一次性，与 `contains_word` 惰性 set 同量级，§5）。
- **n-gram 段**：硬顶 4096 对（§4.4.2）；一次提交最多 +3 对，4096 对 ≈ 千次级有效提交的观测量。
- **n-gram 段字节预算（合法输入最坏上界推导，替代 R2 的 69B CJK 近似）**：
  - ctx：提交尾文本的原始字符（≤3 字符，可含引号/反斜杠/控制字符）；`EscapeString`（`json.cpp:181-203`）把 `"`/`\` 扩为 2B、`\n\r\t\b\f` 扩为 2B、其余 <0x20 扩为 `\u00xx` 6B → 最坏 3×6 = **18B**；
  - next：`NormalizeLearnedWord`（`backend.cpp:51-69`）接受任意 cp≥0x80，**含 4 字节 astral 字符**（如 U+20BB7）；EscapeString 不转义 ≥0x20 → 最坏 8×4 = **32B**；
  - count：int 上限 2147483647 → **10 位**（设计不显式限位，按 int 上界计预算）；
  - JSON 骨架 `{"ctx":"","next":"","count":},` 30B → **最坏条目 = 30+18+32+10 = 90B**；满配 4096 对 ≈ 360KiB，加段骨架 → **n-gram 段最坏 ≤361KiB**。
  - （对照：R2 引用的 CJK 夹具条目 69B 只是常见形态，不是合法上界；live 实测 30.6B/条目为典型值。）
- **验收门槛**：最坏合法夹具（4096 对：控制字符 ctx / astral next / 10 位 count）Persist 后 **n-gram 段 ≤384KiB**（独立于 words 段度量）；典型 live 形态（数百词 + 数百 CJK n-gram）**总文件 ≤64KB**；**Load 裁剪触发 = n-gram 条目数 >4096**（按 (count 降序、键升序) 裁回 4096 对；≤4096 对的文件无论字节大小都不裁剪——R2 的「>512KB 总文件」触发线废止）。
- **原子持久化**：沿用 `.tmp` + `std::filesystem::rename` 同目录替换（`backend.cpp:822-831`）；写失败保留旧文件；不做 fsync（与现状一致，崩溃窗口只可能丢最后一次学习）。
- **异步落盘（B2）**：提交只在 `Backend::mu_` 内更新内存并置 dirty，后台写线程负责落盘。写线程与 `FlushUserWords` 都**先取 `persist_write_mu_` 再取 `mu_`** 做快照（锁序固定 `persist_write_mu_ → mu_`），且 `persist_write_mu_` 持有覆盖快照、排序/JSON 与 `.tmp` 写入+rename 全程——快照顺序 == 写入顺序，两个写者不会在 `.tmp` 上交错、旧快照不会 rename 覆盖新快照；`mu_` 只在快照拷贝时持有。写失败按 1/2/4/…/60 s 指数退避（不空转），连续 8 次失败后放弃并记 stderr；`FlushUserWords` 最多等 10 s，超时或写线程已放弃时返回 false，不永久挂起；`~Backend` 停止并 join 写线程后最多补写一次。
- **退出残余风险（B2）**：`/api/backend/restart` 与 `/api/quit-for-update` 走 `ExitProcess`（不跑析构）。即时写后能覆盖 500 ms 交接窗口，但极端抢占/调度延迟下仍可能丢失最后几个学习词——不保证，属已知残余风险。
- **线程安全（B2 更新）**：不变式——`counts_`/`ngrams_` 读写全部在 `Backend::mu_` 锁内（dispatch 全程持锁 `backend.cpp:636`；学习在 `handle_commit` 内、tail 捕获也在锁内完成；候选生成在 `handle_candidates`/`candidates_full` 内）；`UserLexicon` 自身不加锁（与 `user_words_` 现状相同）；tail 为调用参数非共享状态（§4.4.4）；`Dict::contains_word` 惰性缓存的首次构建仍在 `mu_` 内由写线程触发一次，之后写线程在锁外只读查表（集合不再变更），其余 `pair_cache_` 先例不变（锁内使用）。

### 4.8 波及面（实现时须同步）

- `user_lexicon.{h,cpp}`（新增）、`dict.{h,cpp}`（contains_word、两个查询函数 overlay 参数）、`candidates.{h,cpp}`（generate/DictPathMargin/PromoteHomophone 签名、叠加生效点、N-gram 加成、平局键）、`mixed_candidates.{h,cpp}`（MixedEnv 增员、DictSentence/PlanRun/PureChinese/DedupeAndSort 口径）、`backend.{h,cpp}`（成员替换、init 提示词、tail 捕获与传参、开关）、`CMakeLists.txt`、`test/user_words_test.cpp`（新增）、`docs/backend-cpp.md`（实现 PR 内更新 `:56-58` 与模块表）。

## 5. 性能验收（无推理 benchmark；冷/暖分账）

| 项 | 方法 | 门槛 |
|----|------|------|
| **冷构建**（一次性） | 首次 `contains_word`/`BuildPromptWords` 触发惰性 ~705k 词面 `unordered_set` 构建；首次可能发生在 `Backend::init`（用户词文件非空时）、`FlushUserWords` 的直接写、V2=1 候选生成，或写线程的快照路径（不限于首个 V2 Persist） | 构建 ≤300ms；set 峰值 RSS ≤64MB；init 总时长相对基线劣化 ≤300ms（实测记录，不套用 warm 门槛） |
| **暖查询** | `BuildPromptWords`（440 词 live 形态）重复调用 | P95 ≤1ms |
| 学习写入 | `ObserveCommit` 满配 4096 对下插入+淘汰 | P95 <1ms |
| 候选延迟 | 20 固定 keys × 100 次 `generate`：空词库 vs 满配（440 词 + 4096 对 + tail 命中 + 叠加生效） | 满配 P95 ≤ 空词库 P95 + 0.5ms；无逐键 >2ms 尖峰 |
| 持久化 | 最坏合法夹具（4096 对：控制字符 ctx / astral next / 10 位 count，§4.7）Persist+Load ×100 | 往返 P95 <10ms；**n-gram 段 ≤384KiB**（与 words 段分账度量） |
| 内存 | n-gram 满配 + 惰性 set 峰值 | n-gram <1MB；set ≤64MB |
| 既有门禁 | `ime_dict_test`/`ime_cand_test` 退出码 0 | 不劣化 |

模型口径 parity/能效复跑（Suzu 370、cross-device、energy-hwinfo）**推迟到实现验收**，本阶段不做（用户指示）。

## 6. 测试设计（RED → GREEN）

沿用仓库惯例：独立可执行 `test/user_words_test.cpp` + CMake 目标 `ime_user_words_test`（加入 `CMakeLists.txt:112-126` 与 `:133` staging 列表），`main()`+断言+非零退出码；只需 `ms_dict.tsv` + 两个拼音 yaml（同 `dict_test.cpp`），无需模型。夹具用内嵌字符串常量（小型 TSV/JSON），不依赖 live 数据目录；T7 需要可构造多会话/可切换 tail 的 Backend 级夹具或等价的纯函数级入口（以实现为准，测试语义不变）。

**RED**（先写测试，对着尚不存在/未接线的 API 失败，逐 T 记录失败输出）：

- **T1 提示词过滤**：`BuildPromptWords` 输入含静态重复与非收录词 → 重复被滤、非收录保留、count 排序与 50 上限正确；全重复 → 空列表。
- **T2 叠加纯函数**：`StackDelta(0)=0`；count=1,2,3,8,100,1000 单调不减、`StackDelta(100)=0.5` 上界、`StackDelta(1000)==StackDelta(100)`。
- **T3 N-gram 学习**：tail 3 字符 + 合规词提交 → **s=1,2,3 三个 ctx 各 +1**（全尾缀累加）；tail 2/1 字符 → 只累加可用长度；>8 字符整句/含空白提交不产生条目；**门禁**：`ci_.trans` 含未知字的词 → counts_ 与 ngrams_ 均不动。
- **T4 容量淘汰**：灌入 4097 对 → 恰 4096、被淘者为 count 最小且平局按字节序；每 ctx >8 next 同理；**Load 裁剪按条目数触发**：4097 对文件裁回 4096（与文件字节无关），≤4096 对的文件（即使字节较大）不裁剪。
- **T5 兼容与回退**（R1 finding 5 扩展，R2 finding 3 补全）：
  - T5a v1 夹具加载 → words 完整、ngrams 空、**文件字节不变**（学习前不重写）；
  - T5b `LLM_IME_USER_LEXICON_V2=0`（count-only + 全输出等价）：① 提示词列表 = 旧规则 top-50 未过滤；② 合规提交过门禁 → **counts_ 按 legacy golden 递增**（词面/count/持久化 words 段与旧基线逐字节一致），ngrams_ 不变；③ `ApplyNgramBoost` no-op、δ≡0、平局键回旧比较器 → **最终候选输出对旧基线 golden 逐位一致**（含三键全平夹具的完整次序，不止 DP/前缀分数）；④ Persist 仍写版本 2 且 ngrams 段保留（读写不丢）；⑤ **实际同音提升夹具（R3-1）**：纯中文与混输各一、门控必触发（模型 ratio ≥4 或几何平均 ≥0.3、边际 ≤0.5）→ 提升候选最终分数**恰为 1.0**（旧值，非 1.05），且最终输出**完整次序**（含提升候选位置）与旧基线逐位一致；同一夹具在 V2=1 下提升 1.05 居前（由 T6 同音项覆盖）；
  - T5c 旧 reader 语义（只 `Find("words")`）读 v2 → words 完整；旧 writer 回写 v1 → 只丢 ngrams，words/counts 无损；
  - T5d 坏 n-gram 段（类型不符/条目非法）→ words 段完整保留、ngrams 空、不抛异常；
  - T5e 序列化往返逐字节一致（确定性）。
- **T6 排序融合**（R1/R2 findings：断言**实际名次与精确分数**，不只分数被设置、不只「次序变化」）：
  - 整句层：两个整句候选 0.99/0.985，rank-2 词面 count=2 且 tail 命中 → 断言输出**次序**中该词升至第 1；
  - 前缀词层：count≥39 的命中前缀词反超更高分邻位（断言次序）；
  - 原始 top-N 之外：夹具使目标词原始 cost 排超出 limit（8/16），高 count 叠加后进入输出（断言词面出现且次序符合 δ 口径）；
  - **混输单次加成（R2-1；R3-2 数值修正）**：covering 候选基线分数 s、tail 命中 count=1 → 期望值由测试内**同一全精度公式计算，不用截断常量**：q1=log10(2)/2（=0.1505149978319906）、f=1+B_NG·q1（=1.0075257498915995）、f2=f·f（=1.01510813669463）；断言 **|final − s·f| ≤ 1e-12**（单加成期望，容差比较）**且 |final − s·f2| > 1e-9**（排除 f² 同按容差——双加成实现 final=s·f2，两断言同时失败；s=0.985 时两期望相差 s·(f2−f)≈0.00747，容差带清晰分离，旧截断常量 1.00753/1.01512 废止）；**临界名次夹具**：竞争者 0.995、目标 s=0.985 命中 count=1——s·f=0.9924128636<0.995 保持下位、s·f2=0.9998815146>0.995 会反超 → 断言最终名次在竞争者之下（结构性识别双加成，与常量精度无关）；
  - **同音提升优先级（R2-2；V2=1 前提，提升值 1.05——V2=0 回退 1.0 由 T5b⑤ 覆盖）**：纯中文——整句 D=0.99 饱和命中（count≥99 → 1.0395），模型同音 H 过门控（ratio≥4）→ 断言 H 提升后**最终名次第 1**（1.05>1.0395；提升值 1.0 的实现下 D 居前，RED 必失败）；混输——covering 内 H 提升 1.05 对受加成竞争者（≤1.05），断言 `PlanRun` 排序与出口 pass 后 `DedupeAndSort` 中 H 均居前；
  - 混输：`PromoteHomophone` 门控在叠加口径下翻转（构造原始边际 >0.5、叠加后 ≤0.5 触发提升的夹具，及反向不触发夹具）；纯中 fallback 噪声带候选保持尾部；
  - 确定性：V2=1 三键全平候选按词面字节序（`sort_tiered` 与 `DedupeAndSort` 两处）；V2=0 旧比较器行为由 T5b③ 覆盖。
- **T7 会话隔离与上下文**（R1 finding 2）：
  - 双会话：会话 A commit 产生 n-gram → 切 B → B 的 generate 不带 A 的 tail 加成；切回 A 恢复；
  - 3→2→1 回退：tail 仅 2 字符用 ctx-2 命中、仅 1 字符用 ctx-1、空 tail / `reset_context` 后无加成；
  - 标点尾缀：tail 以「。」结尾时标点原样进入 ctx（不清空），3 字尾缀（含标点）命中有效。
- **T8 性能**：§5 冷/暖/学习/候选/持久化各行门槛断言；持久化行使用**最坏合法夹具**（控制字符 ctx / astral next / 10 位 count，§4.7 推导），断言 n-gram 段 ≤384KiB 且与 words 段分账。
- **T9 M32 去重**（`user_words_test.cpp` 新增）：① v1 legacy 文件含重叠条目（静态词 + 非静态词）→ 加载完整、计数无损、文件不被重写；② V2=1 Persist 分账——非静态词留 `words` 段（格式不变）、静态词入 `freqs`（词面字节序升序、仅次数）；重载复现全部计数、`OverlayDelta` 逐一相等、`generate` 全输出逐位一致、n-gram 段往返存活且加成一致；③ V2=0 Persist 保持旧形态（无 `freqs` 键）；④ `freqs` 整段校验（非 Map / 非法键 / 非整数 / 负值 → 该段丢弃、words 保留；`words`/`freqs` 同词冲突 → freqs 覆盖）；⑤ 合成 10k 词（5000 个取自 ms_dict.tsv + 5000 个合成非词库词）before/after 存储字节对比并打印，去重后必须更小，重载复现 10k 计数。

**GREEN**（实现顺序，每步以对应测试转绿为验收）：

1. `user_lexicon.{h,cpp}` 纯函数 + 存储 + `v2_enabled_` count-only 分支 + Load/Persist（T2/T3/T4/T5 转绿）；
2. `Dict::contains_word` + `segment_sentence_k`/`lookup_words` overlay 参数 + `BuildPromptWords`（含过滤开关参数）接线 `Backend::init`（T1、T6 截断项转绿）;
3. `candidates.{h,cpp}`：generate 签名、叠加生效点、`ApplyNgramBoost` 纯中文接线、提升值开关化（V2=0→1.0 / V2=1→1.05，R3-1）、平局键（仅 V2=1）（T6 转绿）；
4. `mixed_candidates.{h,cpp}`：MixedEnv 增员、lambda 只传 lexicon 不传 tail、DictSentence/PromoteHomophone/DictPathMargin 口径、出口唯一加成 pass 与 `DedupeAndSort` 平局键（T6 混输项转绿）；
5. `handle_commit` tail 捕获 + `ObserveCommit` 接线 + tail 传参 + `LLM_IME_USER_LEXICON_V2` 开关全路径（T5b/T7 转绿）；
6. 全量回归：`ime_user_words_test` + `ime_dict_test`/`ime_cand_test` 退出码 0 + T8（全部转绿后提交）。

## 7. 实现改动面清单（供后续实现任务）

| 文件 | 改动 |
|------|------|
| `apps/backend-cpp/src/user_lexicon.{h,cpp}` | 新增：UserLexicon（`v2_enabled_`、count-only `ObserveCommit`、`ApplyNgramBoost`、`BuildPromptWords` 过滤参数、Load/Persist）、纯函数、v2 读写；**M32：`freqs` 去重写（仅 V2=1）+ `freqs` 加载 + `SetStaticDictPath` 静态词库来源（注入 > `LLM_IME_ASSETS` > exe 相对默认）** |
| `apps/backend-cpp/src/dict.{h,cpp}` | `contains_word` + 惰性 set；`segment_sentence_k`/`lookup_words` 增 overlay 参数（截断前加权排序） |
| `apps/backend-cpp/src/candidates.{h,cpp}` | `generate`/`DictPathMargin`/`PromoteHomophone` 签名；叠加生效点（DP 代价、前缀分数）；`ApplyNgramBoost` 纯中文接线；**提升值受开关控制（V2=0→1.0 旧值 / V2=1→1+B_NG，R3-1）**；`sort_tiered` 平局键（仅 V2=1） |
| `apps/backend-cpp/src/mixed_candidates.{h,cpp}` | `MixedEnv` 增 `lexicon`/`tail`；lambda 只传 lexicon 不传 tail；`DictSentence`/`PlanRun` 口径；**出口唯一加成 pass**；`DedupeAndSort` 平局键（仅 V2=1） |
| `apps/backend-cpp/src/backend.{h,cpp}` | `user_words_`→`UserLexicon`（构造读开关）；init 提示词；`handle_commit` tail_before 捕获；`generate_pure`/`generate_mixed` tail 传参 |
| `apps/backend-cpp/CMakeLists.txt` | 新源文件 + `ime_user_words_test` 目标 + staging 列表 |
| `apps/backend-cpp/test/user_words_test.cpp` | 新增测试（§6） |
| `docs/backend-cpp.md` | 用户词段落（`:56-58`）、模块表、同音词门控 score 口径（`:29-30`，V2=1 下 1.0→1+B_NG）更新（实现 PR 内） |

## 8. 评审决议记录（R1/R2/R3）

### R1

| 事项 | 决议 | 落点 |
|------|------|------|
| `B_MAX=0.5 / C_MAX=100` | 保留为待实测初值（评审指引允许） | §4.3 |
| `NG_B_MAX`（R1 称融合语义修正后再评） | 本版改乘性后记为 `B_NG=0.05` 初值；测试只钉单调/有界/饱和，数值实现期可调但须重跑 T2/T6 | §4.4.3 |
| words 20,000 淘汰硬顶 | 本期不做（评审指引） | §4.7 |
| `/api/status.ngramCount` | 本期不做（评审指引） | §4.6 |
| 句末标点 | 不强制清空上下文，标点原样入 ctx；尾缀行为必须过测试 | §4.4.1、T7 |
| R1 finding 1 的「收窄 G3」选项 | 未采用收窄，改为有界乘性融合覆盖整句/前缀词/模型词层；噪声带候选保持尾部为已知语义 | §3、§4.4.3 |

### R2

| 事项 | 决议 | 落点 |
|------|------|------|
| R2-1 混输双加成 | 唯一所有权：混输 lambda 只传 lexicon 不传 tail，`BuildMixedCandidates` 出口对最终向量单次 pass；评审建议的「PlanRun 统一加成」变体未采用——拼接/连乘产物会在后段获得第二个因子，破坏每候选恰一次的严格上界；PlanRun covering 排序与多 run 选择窗口用未加成次序为已知有界取舍 | §4.4.3/§4.4.4、T6 |
| R2-2 提升优先级 | 保留「promote to front」语义：提升常量 1.0→1.05（=1+B_NG，单次加成上界）；纯中文 加成→门控→排序、混输 门控→单次加成 pass→排序，统一性质 = 提升候选恒不低于任何受加成竞争者 | §4.4.3、T6 |
| R2-3 V2=0 | count-only 学习（counts_ 无条件、n-gram 受开关）；平局键仅 V2=1 → 最终次序逐位等价旧基线（含全平夹具） | §4.1/§4.4.1/§4.5/§4.6、T5b |
| R2-4 字节预算 | 合法最坏条目 90B（控制字符 ctx 18B + astral next 32B + count 10 位 + 骨架 30B）；n-gram 段 ≤384KiB 与 words 分账；Load 裁剪按条目数触发，总文件字节不设触发线 | §4.7/§5、T8 |

### R3

| 事项 | 决议 | 落点 |
|------|------|------|
| R3-1 提升值开关化 | `PromoteHomophone` 提升值受与加成相同的开关控制：V2=0 → 恰为旧值 1.0（`candidates.cpp:408` 原样，`overlay && overlay->v2_enabled()` 判定，V2=0 时 overlay=nullptr 自然回退）；V2=1 → 1+B_NG=1.05（R2-2 的 promote-to-front 语义不变）；T5b⑤ 新增纯中文/混输实际提升夹具（门控必触发），断言提升候选最终分数恰为 1.0 且完整次序与旧基线逐位一致 | §4.4.3/§4.6/§7、T5b⑤ |
| R3-2 T6 数值断言 | 期望由测试内同一全精度公式计算（q1=log10(2)/2=0.1505149978319906、f=1.0075257498915995、f²=f·f=1.01510813669463）：单加成期望容差比较 \|final−s·f\|≤1e-12，排除 f² 按容差 \|final−s·f2\|>1e-9（双加成实现两断言同时失败）；废止截断常量 1.00753/1.01512/0.99240/0.99989（旧期望与公式真值差 4.186e-6 超 1e-9 容差；旧 `!=` 常量与实际 f² 差 1.17e-5 检不出双加成）；临界名次夹具保留（结构性识别双加成）；§4.4.3 算例注明为约略示例 | §6 T6、§4.4.3 |