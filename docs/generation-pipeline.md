# 候选生成机制设计（部分实现）

> 状态：**思路记录，部分实现**。中英文混合输入已实现（见「已实现」一节）；其余目标管线仍待开发。
> 当前实现见文末「现状基线」。

## 目标管线

按以下顺序生成候选：

1. **模型分词 / 分字**
   用模型对输入进行分词、分字，得到音节/词/字的切分结果。
   - 需支持**中英文混合输入**（如 `wo爱ni`、`hello世界`、纯英文单词等），切分时区分中文拼音段与英文/数字段。
   - 分词由模型驱动，而非纯规则匹配，以利用语言知识处理歧义切分。

2. **字典映射**
   根据分词/分字结果映射静态字典（`apps/server/assets/dict/ms_dict.tsv` 等；词库不入库，需在本机生成，见 README「静态词库（微软拼音）」），取出每个切分单元对应的候选词/字。
   - 字典含微软拼音通用词、49 个专业词典、用户词；单字全读音兜底。
   - 映射阶段产出原始候选集合（未排序）。

3. **模型上下文排序**
   由模型结合当前上下文（已提交文本、会话语境）对候选集合打分排序。
   - 排序体现语境相关性，区分同音词（如「好像/好是」「响应/相应」）。

4. **多粒度预测输出**
   生成并呈现多个粒度的预测，供用户选择：
   - **段落**（多句连续预测）
   - **整句**（覆盖全部输入）
   - **短语**（多词组合）
   - **词**
   - **字**

## 性能

- 后端是 C++ 实现（llama.cpp + OpenVINO / CUDA，见 [backend-cpp.md](backend-cpp.md)），CPU / iGPU / NPU / dGPU 四设备统一走同一二进制。历史评测里有一部分数据是在**已移除的 node-llama-cpp 后端**上测的，下面凡是标注「node-llama-cpp」的小节都属于该基线，保留作对照。
   - 待评估：MNN 对 Qwen3.5-0.8B 的支持、量化格式、CPU/NPU/iGPU 后端延迟与内存占用对比。
   - 历史结论（需复核）：OpenVINO 的 NPU/iGPU 后端对该模型曾出现 NaN/崩溃；CPU 与 CUDA 可用。MNN 路径需重新验证。

## 已知性能问题（待修复）

**症状**（2026-11-26 输入框录屏 `PixPin_2026-11-26_19-02-19.mp4`）：候选生成相对键击延迟偏高，且**随上下文长度增加越来越慢**，对输入法不可接受。

**性能目标（硬性验收标准）**：
- 按用户最快 **10 键/秒** 计，模型对最新键击的响应须 **≤ 100ms**。
- 该预算须在**最大上下文长度**下仍然成立（上下文最长时注意力开销最大，是最坏情况）。
- 任何后端/优化方案（MNN、KV 缓存、截断等）都以此为准；超出即不可接受。
- 含义：每键只能增量解码新 token（复用前缀 KV 缓存），不得重算整段上下文；上下文须有上界并有效截断；单键模型评估次数须受限。

**可能原因（待验证）**：
- 每次键击都对增长中的上下文做模型 `controlledEvaluate`，注意力开销随上下文长度上升。
- [engine.ts](../apps/server/engine.ts) `singleCi` 的整句贪心补全对剩余每个音节串行做一次模型评估，单键触发多次推理，延迟成倍放大。
- 上下文未有效截断 / KV 缓存未复用，可能重复计算前缀。
- 默认 CPU 后端推理慢。

**修复方向（后续）**：
- 接入 MNN 等更快后端（见上「性能」）。
- KV 缓存复用 / 增量解码，避免每键重算前缀。
- 上下文窗口截断与 `tryOmitContext` 有效性核查。
- 减少单键模型评估次数（整句补全改为批量/受限步数）。
- 复用现有 150ms 防抖与异步候选机制，确保不阻塞键击。

### 上下文截断策略（设计）

基准测得的是**临界上下文** N_max（延迟恰 ≤100ms）。实际使用须留输入缓冲，不能贴着上限跑：

- **触发阈值**：在目标上下文（N_max）的 **80%–90%** 处就开始丢弃最旧 KV 单元，而非逼近 100% 才动。预留 10%–20% 给新输入，保证用户输入不越界。
- **缓冲大小动态化**：以**最近一段时间内用户最长的若干次连续输入**（未提交的连续键击 burst）为标准来定缓冲。跟踪近期 burst 长度（取最大或高分位），若近期最长 burst 超过当前缓冲，则提前触发阈值（多留缓冲）。
- **增量丢弃**：触发后只移除最旧 token 的 KV（`seq_rm` + 位置重编号），保留近期前缀缓存，不整段重填。
- 映射到现有 `tryOmitContext(buffer)`：把固定 `buffer=64` 改为「N_max 的 10%–20% 与近期最长 burst 的较大者」，阈值 = N_max − buffer。
- 会话/焦点切换时按各自上下文独立应用此策略（见会话隔离设计）。

### 会话与焦点切换（设计）

- **立即重载**：窗口/输入焦点切换应**立即**触发目标会话上下文的重载，不要等用户开始输入才切换（现状是首次候选请求才 `activateSession`，导致切窗后冷启动数秒）。前端（lua）应在焦点/会话变化时主动通知后端预热。
- **会话快照**：每个窗口/会话保存上下文快照（KV 状态或可快速恢复的表示），切换时从快照恢复，避免每次 `restoreHistory` 全量重放 commit 重新初始化。
- 单引擎共享下，快照切换需廉价（保存/恢复 KV，而非重算）；多会话各自独立上下文，互不串扰。
- 与截断策略一致：各会话快照按各自 N_max 与缓冲管理。

现状（2026-11-27）：
`resetContext` 只把上下文裁回提示词（复用提示词 KV 与概率快照，不再 `clearHistory` + 重填）；
`restoreCommits` 把历史按 `new/update` 语义折算成有效文本后**一次性**评估（不是逐条 commit），并限制回放长度（`LLM_IME_REPLAY_CHARS`，默认 800 字）。
实测切会话首键：空会话 ~30ms、10 条历史 ~30ms（空闲时），此前逐条重放为数百毫秒到数秒。

**已做：主动预热 + 会话快照（2026-11-27）**

- lua 在 `translator.init`（及 `session_reset_notifier` 存在时）主动发 `warmup`，后端收到即 `activateSession` 恢复目标会话，把重放开销从首次键击移到会话建立/焦点切换。已 active 的会话重复预热直接返回（无模型评估）。
- 每会话缓存「历史折算文本」快照（`foldCommitHistory`），commit/reset 时失效；切回会话不再遍历历史。
- 实测（800 字历史、CPU）：不预热时首键 1.15–1.24s（含恢复），预热后恢复 0.64–0.75s + 首键 0.49–0.62s，首键省下 ~0.6s。
- **未做真正的 KV 快照**：node-llama-cpp 3.22 只提供 `LlamaContext.saveStateToFile/loadStateFromFile`（整段上下文落盘，4096 上下文按模型估计数十 MB），没有内存态序列状态存取；切换需「存旧 + 载新」两次磁盘 I/O，且 `lastResult` 等 JS 侧状态仍要自己快照，代价高于一次 ~0.7s 的重放，故未采用。
- **预热时机**：前端在获取设置快照、建立首个 composition 时触发 warmup；后端收到即恢复目标会话，把重放开销从首次键击移到会话建立。

### 实测（2026-11-26，Qwen3.5-0.8B-Q4_K_M，node-llama-cpp）

`scripts/bench-context.mjs` 填充上下文至上限后测每键候选延迟（avg ms [p95]，预算 100ms）：

| 设备 | ctx | 满上下文 token | nihao | women | jintiantianqi(4音节) | womenyiqiqugongyuan(8音节) |
|---|---|---|---|---|---|---|
| CPU | 512 | 325 | 13.7[20] | 14.8[17] | 82[728] | 88[781] |
| CPU | 4096 | 3909 | 21[54] | 14[17] | **615[7054]** | **592[6789]** |

- 短输入（1–2 音节）始终 ~15ms；**中长输入在 4096 满上下文下 avg ~600ms、p95 ~7s**，远超预算。
- 分布双峰（p50 ~30ms 但 p95 数秒）：周期性 `tryOmitContext` 的 `clearHistory()` + 整段重填（~3909 token 预填）造成秒级尖峰；整句贪心补全每音节一次评估进一步放大。
- 结论：0.8B + CPU 不达标；根因是上下文重填与多次评估，而非单纯模型大小。

### 两模型 CPU 最长上下文 @100ms（增量解码，1000 样本/档，[scripts/bench-maxctx.mjs](../scripts/bench-maxctx.mjs)）

预填 N token 后「解码 1 token→擦除回退」循环 1000 次（上下文恒为 N），测优化后每键边际解码成本（含 next 概率输出）：

| 模型 | N=128 avg/p95/p99 | N=4096 avg/p95/p99 | avg≤100 | p95≤100 | p99≤100 |
|---|---|---|---|---|---|
| Qwen3.5-0.8B-Q4_K_M | 110/131/148 | 112/132/141 | **0** | **0** | **0** |
| MNN-Pocket-0.3B-Q4_1 | 31/40/45 | 38/47/51 | **≥32768** | **≥32768** | **16384** |

- **Qwen3.5-0.8B CPU：单 token 增量解码 ~110ms，且随上下文几乎不变**（128→4096 平坦）。瓶颈是模型前向 + 大词表（~15 万）softmax，而非上下文注意力。→ **任何上下文都超 100ms，CPU 不可行**（需 GPU 或更小模型）。
- **MNN-Pocket-0.3B CPU：约为 0.8B 的 1/3 耗时**。高上下文探测（6144→32768）：avg 40→79ms、p95 49→90ms、p99 54→114ms。
  - **avg≤100ms 与 p95≤100ms：≥32768**（32768 时 avg 79 / p95 90，仍有余量，真实上限更高，模型支持 40960）。
  - **p99≤100ms：16384**（p99 72ms；24576 时 p99 127.6 超标，交叉点在 16384–24576 间）。
- 含义：要在 CPU 满足 100ms 预算，0.3B 级模型（MNN-Pocket）可行且上下文裕量大（p99 口径约 1.6 万 token，avg/p95 口径 3 万+）；0.8B 需 GPU。截断策略的 N_max 按模型与判据分别取。

### 备选模型：Suzu（若 0.xB 仍不达标）

[Suzu](https://github.com/1zumiii/Suzu) 是输入法专用**候选排序**小模型（给同一拼音的候选按上文打分），特性高度契合本延迟问题：
- **Suzu-UER6-PG200**：6 层 GPT-2、768 维、词表 5142 字、~47M 参数、Q8_0 52.8MB（默认）；**UER12-PG100** ~90M、98.2MB（准确率更高、耗时约 2 倍）。
- **上下文只取光标前 ≤30 字** → 延迟与总上下文长度无关，直接消除「随上下文变慢」。
- 手机（Zenfone 10）打分+候选生成 **P99 ~20ms（PG200）/ ~40ms（PG100）**，常驻 ~150MiB；桌面应轻松满足 100ms。
- 准确率：两字母简拼首选 61.9%/63.7%（高于 Qwen3.5-4B-Base 60%），全拼同音词 93.4%/93.5%。
- 字符级 GGUF（gpt2 架构）+ 独立 `*.vocab.txt`（行号即编号），**不用 llama.cpp 分词器**，推理端自行映射字符→编号；打分 = BOS + 上文≤30字 + 候选字 的各字对数概率之和。
- 集成参考 suzu-ime；首位门控 `top_gate`（UER 系列 1.5）避免误改首位；上文 <2 字不参与排序。
- 许可：代码 GPL-3.0；Suzu-2.x 权重 CC BY-SA 4.0；**Suzu-UER 系列权重许可未明**（基于 UER 预训练，需核实）。
- 定位：Suzu 是**排序器**而非整句生成器，契合「分词→字典映射→模型排序」管线中的排序步；整句/段落生成仍需另行设计。

#### 实测与接入（2026-11-26，已验证可运行）

- **加载障碍与修复**：node-llama-cpp@3.22.4 预built llama.cpp 直接加载原始 GGUF 会原生崩溃（`tokenizer.ggml.model="llama"` 却是字符级词表，按 SPM 解析失败）。用 [scripts/patch-suzu-gguf.py](../scripts/patch-suzu-gguf.py) 把该字段改为 `gpt2` 并补空 `tokenizer.ggml.merges`（字符级无合并规则），即可在 node-llama-cpp 加载。张量数据无损（76 张量校验一致）。词表相关警告可忽略——推理端按 `vocab.txt` 行号自行映射字符→编号，不用 llama.cpp 分词器。
- **打分正确**：`今天天气` 下「很好」logp=-2.93 ≫「很号」-16.5、「恨好」-14.8。
- **CPU 延迟**（单候选全量重解码，[scripts/suzu-probe.mjs](../scripts/suzu-probe.mjs)）：上文 0字 7ms / 10字 8ms / **30字 12ms** / 60字 18ms / 120字 29ms / **240字 54ms**。远低于 100ms 预算；实际用 KV 缓存复用（前缀解码一次、候选共享，见 suzu-ime `suzu_model.cpp` 的 `seq_cp`）会更低。
- **上下文上限 1024**（`gpt2.context_length`），可尝试 >30 字上文以提升准确率（实验见下）。
- 模型与补丁副本：`models/Suzu-UER6-PG200/`（`suzu-gpt2.gguf` 为可加载副本）；权重许可未明（UER），分发前需核实。

#### 上下文长度 vs 准确率（[scripts/suzu-accuracy.mjs](../scripts/suzu-accuracy.mjs)，CPU）

从 20 句构造 44 道同音消歧题（常见同音词作干扰），测不同上文长度首选准确率：

| 上文字数 | 2 | 5 | 10 | 30 | 60 | 120 | 240 |
|---|---|---|---|---|---|---|---|
| 准确率 | 97.1% | 97.1% | 100% | 100% | 100% | 100% | 100% |
| 每题耗时 | 35ms | 36ms | 38ms | 38ms | 42ms | 40ms | 38ms |

- 延迟：即使 240 字上文、每题多候选，仍 ~38ms（CPU），远低于 100ms 预算。
- **准确率在 ~10 字即饱和（100%），30→240 字无提升**——但本题集偏易（全拼同音、候选可区分度高），出现天花板，**不足以判定「长上下文是否优于 30 字」**。
- 要真正回答长上下文收益，需用 Suzu 官方难题集（两字母简拼、48 候选、真实口语上文）；官方题集未公开，已按官方方法重建并分层测试，见下节。
- 以下小节结论：**收益主要来自前 5 字；30 字以后不稳定（60 字 +5.5 点，120 字回到基线），长上下文不是这个模型的增益方向**。

#### 官方风格难题集：上下文长度是否带来收益（2026-11-26，重建题集，[scripts/suzu-official-eval.mjs](../scripts/suzu-official-eval.mjs)）

**官方题集未公开**。[Suzu](https://github.com/1zumiii/Suzu) 的 `tools/frost_eval.py`、`tools/t_abbrev.py` 读的是作者本机 `DISTILL_DATA` 下的 `cache_student.json`、`items_eval.jsonl` 与 devclean 2400 题；仓库里只有代码、`tests/holdout`（真实口语句）与 `tests/domain`（教师合成句），无 release/tag/数据分支；HF `IzumiThe3rd/Suzu-UER6-PG200` 只有 GGUF + 词表，无 dataset；`suzu-ime` 的 `tests/` 是 Lua 集成测试；`rime-suzu` 只发词库包。因此按官方方法**重建题集**（下称重建集），**不是官方原题**。

重建口径（尽量与官方对齐）：

- **上文**：`tests/holdout/{anime,chat,tech}.txt` 的真实口语句，去掉 `【词】` 标记后按标记位置取前缀作上文；长上文题把同域句子按文件顺序串成 121–350 字的段落（保留标点，同官方长上文题的取法）。
- **候选池**：rime-frost（白霜，`cn_dicts/base+ext.dict.yaml`，commit `c34bbd8`，与 Suzu 训练/评测同源）中与输入同编码的词。简拼题取「答案 + 权重前 24 + 伪随机 23」共 48 个（官方训练题配方，见 Suzu `DATA.md`；devclean 的取样规则未公开）；全拼题取「答案 + 同音词权重前 4」共 ≤5 个（与官方全拼回归同规模）。答案字不在 5142 字表内则弃题。
- **打分**：`[BOS=2] + 上文最后 L 字 + 候选各字`，候选分 = 各字 log P(字｜前缀) 之和；**只用模型分排序**（不加词频先验），同分按词库权重。L=30 对齐官方推理口径（suzu-ime `EngineConfig::context_chars = 30`）。前缀只解码一次，候选按 trie 共享分支、每个内部节点解码 1 个 token 后擦除（等价 `seq_rm`）；与逐候选全量重解码**逐位一致**（`selftest` 校验 `max|Δ|=0`）。
- **规模**：简拼 737 题（anime 248 / chat 258 / tech 231；上文 2–3 字 288、4–9 字 360、10–19 字 89），全拼 578 题，长上文扫描 252 题。词库里同简拼的两字词中位数 392 个，截断到 48 个。

**简拼 48 候选（L=30）**

| 分组 | 题数 | 首选 | 95% 区间 | 前 5 |
|---|---:|---:|---|---:|
| 全部 | 737 | **59.6%** | 56.2–63.2 | 86.2% |
| anime | 248 | 52.8% | 46.6–59.3 | 82.3% |
| chat | 258 | 79.5% | 74.7–84.1 | 95.7% |
| tech | 231 | 44.6% | 38.5–51.1 | 79.7% |
| 上文 2–3 字 | 288 | 50.0% | 44.4–55.9 | 81.9% |
| 上文 4–9 字 | 360 | 65.3% | 60.0–70.2 | 88.3% |
| 上文 10–19 字 | 89 | 67.4% | 57.3–77.5 | 91.0% |

官方 Suzu-UER6-PG200 对照（devclean 2400 题，PyTorch 全精度）：全部 **61.9%**、上文 2～3 字 54.5%、10 字以上 67.8%。重建集整体低 2.3 个点，两个长度分层（50.0% vs 54.5%、67.4% vs 67.8%）与官方同向同量级——**说明重建集难度与官方可比**，而不是另一套题。分域差异大（chat 79.5% vs tech 44.6%），官方的分来源差异（树洞 67.0 / 天涯 57.1 / 知乎 61.6）也是同类现象。

**全拼同音词（≤5 候选，L=30）**：578 题首选 **95.8%**（94.2–97.4，前 5 100%），官方 1293 题为 93.43%。分层 2–3 字 94.4%（233 题）、4–9 字 96.4%（275）、10–19 字 98.6%（70）。本题集候选只有 2–5 个（官方同音题含单字与多字，最多 5 个），难度略低，方向一致。

**长上文扫描（同一批题、同一候选池，只改喂进去的上文字数 L）**

| 上文 L | 题数 | 首选 | 95% 区间 | 前 5 | P50 耗时 |
|---|---:|---:|---|---:|---:|
| 0（无上文） | 110 | 10.0% | 5.5–16.0 | 36.4% | 159ms |
| 5 | 110 | 60.9% | 52.7–69.1 | 83.6% | 159ms |
| 10 | 110 | 62.7% | 55.4–71.3 | 89.1% | 161ms |
| 20 | 110 | 63.6% | 56.3–72.3 | 88.2% | 163ms |
| 30（官方口径） | 109 | 61.5% | 53.6–69.7 | 88.1% | 170ms |
| 60 | 109 | **67.0%** | 58.7–75.9 | 87.2% | 176ms |
| 120 | 109 | 60.6% | 52.3–69.6 | 85.3% | 192ms |

配对差（同题同池，按段落聚类自助法，相对 L30）：

| 对比 | 题数 | Δ首选 | 95% 区间 | 判读 |
|---|---:|---:|---|---|
| L0 − L30 | 109 | −51.4 | −60.4 – −41.3 | 无上文时纯靠先验，必然差 |
| L5 − L30 | 109 | +0.0 | −6.6 – +6.4 | 5 字已拿到大部分收益 |
| L10 − L30 | 109 | +1.8 | −2.8 – +6.4 | 与 30 字等价 |
| L20 − L30 | 109 | +2.8 | 0.0 – +6.3 | 与 30 字等价 |
| L60 − L30 | 109 | **+5.5** | +1.8 – +9.4 | 小幅显著收益 |
| L120 − L30 | 109 | −0.9 | −6.3 – +4.5 | 无收益 |

**结论**

1. **上文的收益集中在 0→5 字**（+51 个点），5 字以后进入平台：5 / 10 / 20 / 30 字之间的差异都在 ±3 个点内，与 30 字口径无显著差别。
2. **超过 30 字：不构成可靠收益**。60 字比 30 字高 5.5 个点（区间 +1.8 – +9.4，勉强显著），但 120 字又回到基线（−0.9，区间 −6.3 – +4.5，n=109）。也就是说「把上限从 30 放宽到 60」可能值几个点，「放到 120 以上」没有依据。
3. 与训练口径一致：预训练窗口是 32–64 字，推理上限 30 字；60 字仍在窗口内，120 字超出。模型卡也写明长上文是 Suzu 相对 4B 教师的短板（10 字以上低约 6 个点），所以**长上下文不是这个模型的增益方向**——要提升上限需换模型，而不是加长上文。
4. 对集成策略的直接含义：**保持 30 字上限即可**（延迟也最低：本题集 48 候选一题 159ms@0 字 → 192ms@120 字，CPU）；若愿意用 60 字，需自己再验证是否稳定（本实验只有一次采样，109 题）。

**局限**

- 重建集不是官方原题：上文更短更干净（中位 5 字、最长 16 字，无 20 字以上分层），来源是留出句而非论坛长贴，绝对首选率会与官方有偏差（实测差 2.3 个点）。
- 长上文扫描只完成 109 题（anime 92 / chat 17；tech 未跑——机器被并行基准占满，评测中断，结果按已完成的题统计）；差值的 95% 区间约 ±6 个点。
- 简拼候选池的「前 24 + 随机 23」是从官方训练题文档推断的，devclean 的真实取样规则未公开；整池（不截断，中位 392 个候选）的敏感性检查未跑（机器负载所致）。
- 单模型、Q8_0/node-llama-cpp（官方 61.9% 为 PyTorch 全精度；官方量化复测为 61.21%），单种子；两字词有多种读音时取第一条读音（占两字词的 0.5%）。
- 全拼题只取两字词（官方含单字与多字），候选多为 2–3 个。

**复现**

```bash
node scripts/suzu-official-eval.mjs fetch          # 词库(17MB)+句库 → D:/KimiCode/Config/models/suzu-eval
node scripts/suzu-official-eval.mjs build --pool mix48,all
node scripts/suzu-official-eval.mjs selftest       # 校验 trie 分支 == 逐候选全量重解码
node scripts/suzu-official-eval.mjs score --sets abbr,full --device cpu
node scripts/suzu-official-eval.mjs score --sets long --lsweep 0,5,10,20,30,60,120
node scripts/suzu-official-eval.mjs report         # → work/report.md
```

词库、句库、题目与分数都落在 `D:/KimiCode/Config/models/suzu-eval/work/`（不入库）；模型/词表路径可用 `SUZU_MODEL`、`SUZU_VOCAB` 覆盖，数据目录用 `SUZU_EVAL_DATA`。空载 CPU 上简拼 737 题约 2 分钟、长上文 252×7 ≈ 5 分钟。

> 与「目标管线」一并留待后续开发，本轮仅记录。

## 已实现：中英文混合输入（2026-11-27）

目标：`powershellmingling` → `powershell命令`，同时不破坏纯拼音/纯英文输入。
实现分两层：

1. **边界判定**（[mixed_input.ts](../apps/server/key_map/pinyin/mixed_input.ts)）
   - 整串能切成完整拼音音节 → 纯拼音，直接走旧管线（零回归）。
   - 整串是某个英文长词（≥6）的前缀（`powershel`）→ 整串英文，避免 DP 拆成
     `power + 拼音片段`。
   - 否则做 DP：在「完整拼音音节」与「英文 literal」之间求最优路径。
     - 拼音 1.0/字母；相邻两音节成词时加 `0.4 × log10(1+词频)`
       （`ren+lei=人类` 压过 `ren+le+igpu` 的碎片切分）；末尾半个音节 0.6/字母；
     - 英文词表整词 +3.0、半途前缀 +0.3、未知但像英文的词 -1.2/段；英文按 0.45/字母；
       2 字母缩写非末尾 +1.0、末尾 +2.5（`sh` 不拆 `she`，`ok` 仍能压过半拼尾巴）；
     - 每跨一次中英边界扣 1.5；英文段首字母能补全前一个拼音音节时再扣 2.0
       （`renle|igpu` 的 `i` 能补成 `lei`，这是长串误切的直接原因）；
     - 英文段本身必须是「非完整拼音」；查不到词表时要求 ≥4 字母、含元音、
       没有 ≥5 的连续辅音、且不是拼音笔误（`jign`/`zhogguo` 会被 `is_pinyin_correctable` 挡下）。
   - 防碎片规则（实测必需）：
     - 末尾英文段 ≥2 字母；非末尾的已知词 ≥3 字母（`gpu`/`api`/`npm`），未知碎片 ≥4
       字母（否则 `power+she+llm`、`he+ll+o` 会拼过 `powershell`/`hello`；旧的
       「非末尾一律 ≥4」会把 `gpu` 挡住，长串只能切成 `renle+igpu`）；
     - 夹在两个英文段之间的拼音段 ≥4 字母且不能从输入开头开始（否则 `power+蛇+llm` 成立）。
   - 拼音段只认完整音节，末尾允许半个（`powershellm` 的 `m`）。
2. **候选拼接**（[mixed_candidates.ts](../apps/server/runtime/mixed_candidates.ts)）
   - 英文段原样透传，中文段复用 `singleCi`（词典整句/前缀词/模型/单字），
     并按前缀/后缀拼成 `powershell命令` / `命令powershell`，保留「句 > 词 > 字」顺序。
   - 额外候选：英文前缀本身（`powershell`，可先上屏英文）、整串英文 literal
     （`powershellmingling`）、整串按简拼解释的纯中文回退（词典整句，不跑模型）。
   - 词典整句直接由 `segmentSentenceK` 生成，不依赖模型状态；模型候选是补充，
     但词典自己也拿不准时会经门控提到词典整句之前（见「同音词由模型决定」）。
   - 多拼音段（英文-中文-英文交替）也对每个拼音段复用 `singleCi`，覆盖整段的候选
     做小规模笛卡尔积，模型因此能参与含英文实体的整句。
   - 纯英文输入（`hello`/`kubernetes`）不进入模型，毫秒级返回 literal。
3. **词表**（[en_words.txt](../apps/server/assets/dict/en_words.txt)）：Google Web
   Trillion 常见 10k（经 first20hours/google-10000-english，源自 Peter Norvig
   count_1w）+ 开发/技术常用词补充（powershell、typescript、kubernetes、npm 等）。

### 实测（CPU，MNN-Pocket-0.3B，HTTP /api/candidates，warm，10 次）

| 输入 | 首选 | avg | p95 |
|---|---|---|---|
| powershellmingling | powershell命令 | 20.8ms | 30.0ms |
| minglingpowershell | 命令powershell | 17.7ms | 30.6ms |
| powershell | powershell | 15.2ms | 17.8ms |
| hello | hello | 15.6ms | 17.5ms |
| fangan（回归） | 方案 | 22.4ms | 46.0ms |
| jintiantianqihenhao（回归） | 今天天气很好 | 23.6ms | 37.3ms |
| rengongzhineng（回归） | 人工智能 | 16.4ms | 24.8ms |
| renleigpushejidejixianbuzainvidia（2026-11-28） | 人类gpu设计的极限不在nvidia | 29.9ms | 36.2ms |

命名管道（实际生产路径）实测：powershellmingling 28ms、minglingpowershell 13.5ms、
powershell 6.6ms、hello 2.9ms。冷启动首次请求多 20–60ms（词库已挪到启动期预热）。

回归：`rengongzhineng`/`fanye`/`fangan`/`jintiantianqihenhao`/`women` 首选不变；
`jign` 仍纠错为「经」；`bj`/`zhg` 简拼不变；纯英文 `hello`/`kubernetes` 首选即英文。

### 长串边界修复（2026-11-28）

`renleigpushejidejixianbuzainvidia` 旧结果 `人了igpu设计的极限不再nvidia`：

- **根因 1**：非末尾英文段「一律 ≥4 字母」的反碎片规则把已知词 `gpu`（3 字母）挡住，
  DP 只能把 `lei` 的 `i` 并进英文段成 `igpu`（4 字母未知碎片），`renlei` 于是被切成
  `renle`（人了）。短输入 `renleigpu` 因为 `gpu` 在末尾（允许 3 字母）所以正确。
- **根因 2**：未知碎片的 -0.6 惩罚低于拼音字母收益，且没有「补全拼音音节」的代价。
- **修复**：
  - 非末尾已知词允许 3 字母（`gpu`/`api`/`npm`），未知碎片仍要 4 字母；
  - 未知碎片惩罚 0.6 → 1.2；英文段首字母能补全前一个拼音音节时再扣 2.0；
  - 相邻音节成词分注入 DP（0.4 × 词频对数），`ren+lei=人类` 压过 `ren+le`；
  - 2 字母缩写非末尾只给 1.0，避免 `sh+e` 拆掉 `she`；末尾仍给 2.5，保住 `minglingok`。
- **结果**：`人类gpu设计的极限不在nvidia`（首选，33 键全消费）。
- **不在 / 不再**：词库 unigram 里「不再」147k vs「不在」52，纯拼音 `buzai` 仍选「不再」。
  混合候选里拼音段直接接英文名词时（`…极限不在nvidia`），过去有一版「bu+zai 取 K-best
  优先不在」的局部启发式，已删除（91076b2）——同音词交给后端模型按上下文判断，见
  「旗舰串的同音词：由模型决定」。

### 简拼候选覆盖与英文短词门控（2026-11-29）

两字母简拼（`yd` → 一定、`js` → 角色）用 suzu 长难句集（370 题、121–350 字上文、
答案 2 字、key 为 2 字母简拼）量化过，有两个硬伤，已修：

| 指标（370 题，MNN-Pocket-0.3B，4096 上下文） | 修复前 | 修复后 |
|---|---|---|
| 简拼 top-1 | 10.3%（38） | **18.6%（69）**，95% CI 15.0–22.9 |
| 简拼 top-3 / top-5 | 21.4% / 22.7% | **27.0% / 28.4%** |
| 简拼 miss（答案不进候选） | 187 | **103** |
| 首位是原始英文 key（`js`/`sl`/`xl`/`sh`…） | 150 | **0** |
| 全拼 top-1 / top-3（不得回退） | 74.9% / 96.5% | 74.9% / 96.5% |
| 简拼候选延迟 p50 / p95 | 14.9 / 49.1ms | 22.5 / 53.8ms |
| 全拼候选延迟 p50 / p95 | 19.0 / 44.7ms | 19.5 / 43.8ms |

两个子集分别看：修复前被英文劫持的 150 题 top-1 是 0，现在 **26（17.3%）**；
其余 220 题从 38（17.3%）到 **43（19.5%）**——也就是说劫持修复贡献 +26 题，
音节格覆盖贡献 +5 题 top-1、但把 miss 从 187 降到 103（198 题答案已在候选里、
只是没排第一）。

1. **音节格查词**（[dict.ts](../apps/server/runtime/dict.ts) `lookupWords(syll, limit, lattice)` /
   `segmentSentenceK(…, lattice)`）：简拼时每个按键组有十几到几十个候选音节
   （`yd` 的 y 组 15 个、d 组 23 个），旧代码把每组塌缩到第一个音节当整句与前缀词
   （yang+dang），答案的切分（yi+ding）根本进不了候选。现在把每组做成音节集合做格查找：
   一次扫描既给出**全覆盖的单词**（→ 0.99 的整句候选，如 一定/技术/中国/北京，比
   「首音节拼出来的那句」更可靠），也给出其余前缀词（limit 8→16）。
   扫描成本实测（146 个不同简拼 key）：p50 2.9ms / p95 4.9ms / max 8.8ms，不物化全词表。
2. **英文短词门控**（[mixed_input.ts](../apps/server/key_map/pinyin/mixed_input.ts) `englishContext`）：
   `js/sl/xl/sh/gr/jd` 等 65 个两字母 key 都在 [en_words.txt](../apps/server/assets/dict/en_words.txt) 里，
   命中混合输入的「终端两字母英文加分 +2.5」（为 `minglingok` 设计的）后整串被当成英文，
   原始 key 顶到候选第一。现在**只有上文是英文语境**（最近提交以 ASCII 字母结尾，
   复用 `endsWithEnglishText`）时，「整串就是一个两字母英文词」才按英文处理；
   否则走拼音/简拼管线，英文原串由 `appendEnglishTail` 补在候选末尾（两字母也补）。
   混合串里的终端短词不受影响：`minglingok` → 命令ok，`powershellmingling` →
   powershell命令，旗舰串 `renlei…nvidia` 不变。
   收窄（同日）：这条门控一开始过宽，`on` 单独输入也变成「区年」（bench-boundary 24/25）。
   现在整串两字母时**只有高频英文词**（`on/in/it/to/ok/my/by/pc/id/ui/tv/am/as/at/…`，
   见 `SHORT_ENGLISH_WORDS`）保留英文优先；其中若简拼能拼出一个**很常用**的中文词
   （`my`→没有 2.6M、`by`→不要 274k，阈值 20 万）就走中文，`on`(欧诺 0)/`pc`(赔偿 130k) 仍按英文。

#### 整句候选按 unigram 代价排序（2026-11-29 回归修复）

实机反馈：全拼 `muqianganjue` 首选「幕墙按脚」（mu+qiang+an+jue），正确「目前感觉」
（mu+qian+gan+jue）第 2。根因不是音节格（该输入每组只有一个音节，格代码不跑）：
`pinyin_segmentations` 只把 mu+qiang+an+jue 当**主切分**、mu+qian+gan+jue 当 alternative，
而整句候选一直给主切分固定 0.99、给 alternative 固定 0.985 惩罚 → 更自然的切分永远压不过
主切分。用 `fda78de`（简拼改动之前的构建）复测同一输入，同样是 幕墙按脚 0.99 / 目前感觉 0.985，
**说明这是长期存在的策略问题，不是 0c28f0f 引入的回归**（0c28f0f 里格整句 blanket 0.99
是同类问题的另一处，一并修了）。

现在：主切分、同音节数的其它切分、格里的全覆盖词**一起按 unigram 代价排序**
（代价 = Σ(−log10 P)，概率意义上可比），依次给 0.99、0.985、0.98…，同词只留代价最低一条；
`homophone_override` 门控的词典整句也取排序后的第一名。

| 输入 | 修复前 | 修复后 |
|---|---|---|
| `muqianganjue` | 幕墙按脚 0.99 / 目前感觉 0.985 | **目前感觉 0.99** / 幕墙按脚 0.985 |
| 抽样 24 条全拼歧义句（xianzai/fangan/fanye/mingling/kanzhe/shenme/meiyou/zhege/xihuan/tianqi/anquan/zaijian/suoyou/nihaoma/dangqian/shurufa/qianzai/xiangzhao/youyi/henjiu/zhebu/dewo/yande/jixianbuzai） | — | 与修复前**逐条一致**（A/B 实测） |

代价排序没解决的：`zaijian` → 在建（词库词频里在建 > 再见）、`henjiu` → 很就、`dewo` → 的我
这类是词典词频/同音选择问题，与本次改动无关（修复前后一致）。

**仍存在的天花板：重排序。** 格查找给的是「同编码里词频最高的词」，198/370 题的答案
已经在候选里但排在第 2 名之后（如 `js` → 技术 压过 角色）。要让模型按上文改判，
需要放开 `homophone_override` 的词级提升门槛；实测把 `allowWordLevel` 打开后 370 题
**一题都没变**——模型给同音词的词级概率过不了「模型 ≥ 词典 4 倍」的门控，
留作下一步单独调阈值（要重跑本页与 46 场景回归）。

复现：

```bash
node scripts/suzu-long-ime-eval.mjs --backend cpp            # 370 题 × 简拼/全拼，写 work/ime-long-report.md
node scripts/suzu-long-ime-eval.mjs --backend cpp --variants abbr --ablation 0
```

> 简拼格（lattice）的单元测试位于 `apps/server/key_map/pinyin/test/`，已随 node 后端移除；
> 对应逻辑现由 `apps/backend-cpp/src/pinyin.cpp` + `candidates.cpp` 实现。
### 限制与取舍（拼音优先）

- **两字母英文词（ok/js/sl/xl/sh…）在中文语境下默认按中文**：只有上文是英文时才按英文
  首选（见「简拼候选覆盖与英文短词门控」），英文原串仍补在候选末尾。
- **本身是合法拼音的英文词默认按中文**：`women`（我们）、`name`（那么）、`time`、`line`、
  `page`、`size`、`open`、`cache`、`api`、`one`。整串能完整切拼音就按纯拼音走；
  这类词默认只在候选末尾补一条英文原串。**上文以英文结尾时**（`hello ` 后的 `women`、
  `clear the ` 后的 `cache`）英文原串会被提到首选，中文解释紧随其后，见下节
  「中英边界：上下文消歧」。混合串里同理：`apipowershell` → `阿皮powershell`
  （`api` 被当拼音，暂不做混合串内部重切分）。
- **英文 + 简拼不支持**：拼音段只认完整音节，`powershellml`（想打「powershell命令」的
  简拼）会被当成整串英文 literal，纯中文回退仍在最后一页。需要简拼时请打全拼。
- **双拼下关闭混合**：双拼按键是两键一音节，字母串不能按全拼音节切。
- **`'` 不参与混合**：`powershell'mingling` 仍走旧的拼音隔音逻辑（可读性差但不会误判）。
- **一律小写**：前端只收小写字母，英文段不做大小写还原（`PowerShell` 输出为
  `powershell`）。
- **未知英文词可能被拆碎**：不在词表、又包含完整拼音片段的词（如 `foobarbaz` 里的
  `fo`/`o`/`ba`）可能被 DP 切成中文+英文；词表内的词（kubernetes 等）不受影响。
- **输入过程中的短暂抖动**：`powe`/`pow` 这类前缀在 DP 里仍有拼音解释（`po+we`），
  会短暂显示中文；`power`/`powers` 起稳定为英文，最终混合输入结果正确。
- **多段交替每键只喂一个拼音段给模型**：英文-中文-英文（`renlei|"gpu"|shejide…|"nvidia"`）
  的候选是各段覆盖候选的笛卡尔积（每段最多 3 条、总计 12 条）。`singleCi` 的长句缓存
  只有一份，两段交替调用会互相清缓存、每键从头重算（实测 180ms/键），所以每键只对
  「词典拿不准」的段（其次最后一段）跑模型，其余段只出词典整句与词典词；被跳过的那段
  没有模型词/字候选。

复现：

```bash
node scripts/suzu-long-ime-eval.mjs --backend cpp --variants abbr --ablation 0 --limit 40
```

> 中英边界 DP 的实现在 `apps/backend-cpp/src/mixed_input.cpp`；原 `mixed.node.test.ts` 已随
> node 后端移除。

问题：英文词表 10232 个词里有 565 个同时是完整拼音（`is_full_pinyin`），如
`women`/`name`/`cache`/`api`/`one`/`time`/`size`/`page`/`open`/`data`/`delete`。
旧行为一律拼音优先，所以 `hello women` 里的 `women` 只能翻到最后一页。

设计（[boundary_context.ts](../apps/server/runtime/boundary_context.ts)、
[context_tail.ts](../apps/server/runtime/context_tail.ts)）：

- **快路径不变**：明确纯拼音、纯英文、`powershellmingling` 这类混合串仍走原管线，
  不进入精修，零回归。
- **触发条件**：纯拼音路径里，整串同时满足「完整拼音 + 英文词表整词 + ≥3 字母」。
  只有整词命中才精修；`wome`/`power` 这类半途前缀不触发，避免逐键抖动。
- **上文信号**：引擎在 `commit` 时维护最近提交文本的尾部（64 字符）。剥掉结尾空白与
  中英文标点后，最后一个字符是 ASCII 字母 → 英文上文；否则中文默认。
- **模型否决票（零额外前向）**：复用 `singleCi` 已经读过的 `lastResult`，累加中文首音节
  对应 token 的概率质量；≥ 2% 认为模型强烈期待中文，即使上文是英文也不改首选。
- **动作**：把 `appendEnglishTail` 补在候选末尾的英文原串提到首位（score=1），
  中文解释（我们/那么/拆车…）紧随其后，用户仍可用数字键选回中文。
- **缓存**：判定按（输入 + 上文尾 16 字符 + 模型票桶）缓存在 256 条 Map 中；
  判定本身实测 ~3µs/键（一次 `is_full_pinyin`、64 个 token 概率求和、一次 Map 查找），
  对每键 100ms 预算可忽略。

#### 为什么不启用一次 LLM 前向（实测，CPU，MNN-Pocket-0.3B-Instruct-Q4_1）

| 方案 | 准确率 | 单次开销 | 结论 |
|---|---|---|---|
| prompt 分类器（~128 token 固定前缀 + few-shot，读「英文/拼音」token 概率） | 7/16；中文上文 8 例全判成英文 | 4096 上下文 113–128ms（avg 118.8ms）；空上下文整段预填 250–437ms | 不可用：超 40ms 精修预算，也超整键 100ms |
| 复用 commit 后的 next-token 分布（women vs 我们） | 方向不稳定 | 0 | 只作否决票 |
| 上文正交特征 + 模型否决票（本实现） | 25/25 场景 | ~3µs | 采用 |

prompt 分类器用的是：

```text
判断输入串是英文单词还是拼音。只回答「英文」或「拼音」。
上文：hello 输入：women 答：英文
上文：（无） 输入：women 答：拼音
…
上文：<ctx> 输入：<word> 答：
```

失败原因是模型根本不看 few-shot 里的中文用例：16 个用例里 8 个「拼音」全答成「英文」，
说明 0.3B 只学到了「回答英文/拼音」的表面格式，没有形成边界判断。

next-token 分布同样不可用：这是 instruct 模型，`commit「hello 」` 后 top1 是「你好」
94–98%（不同提示词/用户词下；它在生成助手回复，而不是续写文本）；实测 `P(women)=7.3e-11`、
`P(我们)=1.5e-9`，比值 0.05 会判成中文（错）；换成 `I want to check the ` 上文则比值
720（判成英文）。方向随上文抖动，不能作为边界分类器，只能拿「中文首音节概率」做否决票：
实测英文上文（hello/my/clear the/using the/the/click）各首音节 ≤ 0.05%，中文上文
「今天天气很好，」的 `wo` 为 87%、「他的名字是」的 `li` 为 7.3%、`请帮我` 的 `ti` 为 0.54%。

#### 上下文消歧实测（CPU，`scripts/bench-boundary.mjs`，25 场景 × 30 次）

| 场景 | 首选 |
|---|---|
| `women` 单独 | 我们 |
| `hello ` + `women` | women |
| `hello`（无空格）+ `women` | women |
| `hello `（preedit 前缀提交）+ `women` | women |
| `今天天气很好，` + `women` | 我们 |
| `name` 单独 / `my ` + `name` | 那么 / name |
| `cache` 单独 / `clear the ` + `cache` | 拆车 / cache |
| `open` 单独 / `the ` + `open` | 哦喷 / open |
| `api` 单独 / `using the ` + `api` | 啊被 / api |
| `hello ` + `one`/`time`/`size`/`page` | 对应英文词 |
| `on` 单独 | on（本来就走 literal） |

延迟：常规上下文 25 场景 p50 17.8–38.9ms；干净运行时各场景 p95 ≤46ms。偶发单次尖峰
（0.1–1.8s）来自 GC/上下文维护/与正在使用的后端争 CPU，会把个别场景的 p95 推高
（如 `jintiantianqihenhao` 150–200ms，改动前空载 baseline 也有 120–160ms 的同类尖峰）；
本次精修是 ~3µs 的纯字符串/Map 操作，不触发模型评估，不是尖峰来源。`--full` 填充到
3968 token 后：中文尾 / 英文尾的 `women` p50 22.5/22.6ms、p95 23.9ms（n=4，预热 1 次）。
判定本身 ~3µs/键。

回归：25/25 场景通过；`powershellmingling` → powershell命令、`hello` → hello、
`rengongzhineng` → 人工智能、`fangan` → 方案、`jintiantianqihenhao` → 今天天气很好、
`jign` → 经、`bj` → 北京 均不变。判定单元测试见
[runtime/test/boundary_context.node.test.ts](../apps/server/runtime/test/boundary_context.node.test.ts)。

#### 限制

- **只精修整词**：`wome`/`cach` 这类半途输入仍是中文，敲完最后一个字母才切英文；
  这是为了避免逐键抖动，与混合输入的 `powe` → `power` 过渡一致。
- **不重切混合串内部**：`apipowershell` 仍是 `阿皮powershell`（`api` 被当拼音）；
  需要上下文感知的 DP 重切分才能解决。
- **中文句尾英文词会进入英文上文**：`使用 cache` 后输入 `name` 会首选 name（上文末字符
  是 `e`）。这是「最近一个词是英文」的合理近似，用户可用数字键选「那么」。
- **模型否决票很少触发**：英文上文下中文首音节概率 ≤0.05%，远低于 2% 阈值；
  它是安全网（单元测试覆盖），不是主信号。真正的主信号是上文正交特征。
- **双拼下关闭**；英文一律小写、不加尾随空格；`on` 这类 2 字母词本来就不走纯拼音路径。
  上下文只保留最近 64 字符，不维护长期语言模式。

复现（历史脚本 `bench-boundary.mjs` 已随 node 后端移除；现存的中英边界回归手段是长难句评测与手工场景）：

```bash
node scripts/suzu-long-ime-eval.mjs --backend cpp --variants abbr --ablation 0 --limit 40
```

> 边界判定的实现在 `apps/backend-cpp/src/mixed_input.cpp`，上下文尾部特征在
> `apps/backend-cpp/src/mixed_candidates.cpp`。

## 系统提示词与英文语义（2026-11-28）

提示词从「纯中文输入法」改为「中英混合输入法」：英文单词既可能是输入的 literal，也可能是
上文的语义线索，模型要据此选中文同音词。新提示词是 [engine.ts](../apps/server/engine.ts)
的 `basePrompt` 默认值，仍可用 `LLM_IME_PROMPT` 覆盖：

```text
你是中英文输入法引擎。把上下文的最后一段文字当作用户正在写的半句话，直接续写最可能出现的下一两个字或词，不要回答、不要解释。英文单词、品牌名和技术术语（如 nvidia、gpu、powershell）是句子里的实体：先理解它们的含义，再选择合适的中文同音词，例如「极限不在nvidia」用「不在」（位置或存在），不用「不再」（动作停止或重复）。中文候选应当符合现代汉语习惯，英文部分原样保留。
```

设计取舍：

- **「续写而不是回答」**：MNN-Pocket 是 instruct 模型，旧提示词下它在生成助手回复而不是
  续写文本（上文 `hello ` 后 top1 是「你好」94–98%，见上节）。明确「把上下文末尾当半句话、
  不要回答」后，英文上文的续写倾向明显增强，这是英文同音词能生效的前提。
- **只给一组例子（不在/不再）**：0.3B 的指令不宜多。更短的改写（把「例如」换成冒号、
  「下一两个字或词」压成「下一个词」）实测会让**无上下文**的 `buzai` 首选从「不再」翻成
  「不在」（score 0.9996），属于回归，故保留现在这版措辞。
- 英文词列 nvidia/gpu/powershell 与词表里的技术词一致，兼作「输入里可能夹英文」的提示。

### 英文如何进入模型上下文

- **已提交文本（含英文）**：`commit` 把文本 tokenize 后直接评估进 KV，`singleCi` 的
  `lastResult` 就是这段上下文之后的 next-token 分布；`/api/status` 的
  `contextTokenCount` 能看到英文 token 计入上下文。英文上文的语义因此能影响后续
  pinyin 候选的排序（见下表）。
- **当前 preedit 里的英文 literal 不进模型**：混合输入由 `mixed_input` 切出英文段，
  在 `mixed_candidates` 拼接候选时才加回，模型只看到拼音段。
- **因果解码的硬限制**：`…极限bu zai nvidia` 里 `nvidia` 在 `bu zai` **之后**，
  模型生成 `bu zai` 时不可能看到它。要用尾随英文消歧，只能对整句候选做前向重打分
  （每个候选一遍，0.3B CPU 数百 ms），超出 100ms/键预算。

### 实测（CPU，MNN-Pocket-0.3B-Instruct-Q4_1，4096 上下文）

干净数据目录；上文用 `/api/learntext` 提交（只推进上下文，不把测试句学成用户词），
提示词注入路径与线上一致。`scripts/bench-prompt.mjs --legacy` 复现旧提示词。

英文上文后输入 `buzai`（词典整句是「不再」；只有模型归一化概率超过 0.99 才能翻到首选）：

| 上文                                                       | 旧提示词 | 新提示词           |
| ---------------------------------------------------------- | -------- | ------------------ |
| `the limit of gpu design is not in nvidia, so it is`       | 不再     | **不在**（0.9973） |
| `the limit of human gpu design is not in nvidia, so it is` | 不再     | **不在**（0.9955） |
| `nvidia is a company, the limit is not in it, it is`       | 不再     | **不在**（0.9977） |
| `this gpu is not from nvidia, it is`                       | 不再     | 不再               |
| `the performance limit does not lie in nvidia, it is`      | 不再     | 不再               |
| `nvidia gpu`                                               | 不再     | 不再               |
| `I will not do it again, so I`（该用「不再」）             | 不再     | 不再               |
| `他答应以后`（中文上文）                                   | 不再     | 不再               |
| （无上下文）                                               | 不再     | 不再               |

回归（`scripts/bench-prompt.mjs` 共 46 个场景，其中 13 个是英文上文场景；除它们之外的
33 个纯中文/混合/边界/长句场景新旧逐条比对）：

- **0 个首选变化**：`rengongzhineng`→人工智能、`fanye`→翻页、`fangan`→方案、
  `jintiantianqihenhao`→今天天气很好、`jign`→经、`bj`→北京、`zhg`→中国、
  `powershellmingling`→powershell命令、`typescriptkaifa`→typescript开发、
  `gpusheji`→gpu设计、`nvidiagpu`→nvidiagpu、`women`→我们、`hello `/`nvidia ` + `women`→women、
  `clear the `+cache、`using the `+api、`the `+open、`my `+name、hello、kubernetes，
  以及 10 个纯中文长句（含「他的了一个的将…」这类已知错例，新旧一致）。
- 旗舰串 `renleigpushejidejixianbuzainvidia` 新旧都是
  「人类gpu设计的极限不再nvidia」，原因见下。

### 旗舰串的同音词：由模型决定（2026-11-28）

切分仍是 `renlei | "gpu" | shejidejixianbuzai | "nvidia"`（4 段、2 个拼音段）。旧行为只对
「一个英文段 + 一个拼音段」的两段式调 `singleCi`，多段交替只出词典整句（`dict.ts` 按
unigram 选「不再」），模型完全不参与。现在：

- **多段交替跑模型**（[mixed_candidates.ts](../apps/server/runtime/mixed_candidates.ts)）：
  每个拼音段复用 `singleCi`（词典整句/词典词/模型/单字），覆盖整段的候选做小规模
  笛卡尔积（每段最多 3 条、总计 12 条），分数为各段分数之积。模型整句因此能拼成
  `人类gpu设计的极限不在nvidia`。
- **每键只喂一个拼音段**：见「限制与取舍」里的缓存说明。旗舰串只对
  `shejidejixianbuzai` 跑模型，`renlei` 只出词典整句。
- **同音词覆盖门控**（[homophone_override.ts](../apps/server/runtime/homophone_override.ts)）：
  词典整句仍先排（0.99），模型整句（0.9）只有同时满足下面两条才提到最前（1.0）：
  1. **词典边际小**：模型词必须在词典 K-best（k=4）里，且与最优路径的代价差 ≤ 0.5
     （≈3.2 倍）。词典自己也拿不准才让模型说话。
  2. **模型置信**：模型整句按音节几何平均概率 ≥ 0.3；短拼音段的单 token 词候选
     （`buzainvidia` 的「不在」）要求模型概率 ≥ 词典词的 4 倍。
  另外只认覆盖整个拼音段的候选；半截候选（remainkeys 非空）不参与覆盖。纯中文路径
  只认模型整句候选（词级候选留给混合输入，避免无上下文的 `buzai` 被 0.3B 先验翻掉）。

模型概率来自 `singleCi` 已有的计算（整句为逐 token 归一化概率连乘，词/字为单 token
概率），不做额外前向；同词候选去重时把模型概率并到分数更高的那条上（词典词常把模型
那条挤掉）。`modelProb`/`modelSentence` 只在内部类型（`mixed_candidates.ts` 的
`MixedCandidate`）里传递，不进公共 API 类型。

实测（CPU，MNN-Pocket-0.3B，干净数据目录，无上文）：

| 输入 | 词典 | 模型 | 结果 |
| --- | --- | --- | --- |
| `renleigpushejidejixianbuzainvidia` | 人类gpu设计的极限**不再**nvidia | 整句 0.1826（几何平均 0.78） | **人类gpu设计的极限不在nvidia** |
| `buzainvidia` | 不再nvidia 0.99 | 不在 0.1162 vs 不再 0.0024（48×） | **不在nvidia** |
| `jixianbuzainvidia` | 极限不再nvidia | 整句 0.9996 | **极限不在nvidia** |
| `jixianbuzai`（纯中文） | 极限不再（边际 0.215） | 整句 0.9996 | **极限不在** |
| `fanyegpu` | 翻页gpu（边际 1.0） | 凡夜 0.48 | 翻页gpu（不覆盖） |
| `fanye`（纯中文） | 翻页（边际 0.81） | 凡夜 0.48 | 翻页 |
| `buzai`（纯中文） | 不再 | 不在 0.1162（token，词级不参与纯中文门控） | 不再 |
| `mingling` / `powershellmingling` | 命令 | 命灵 0.9954（词库无「命灵」，边际 ∞） | 命令 / powershell命令 |
| `xianzai` | 现在（边际 2.53） | 限在 0.99 | 现在（不覆盖） |

延迟（本机 CPU，模型已加载，模拟逐键键入；测量时机器上还有别的构建在跑，数字有噪声）：

| 输入 | avg | p95 | 说明 |
| --- | --- | --- | --- |
| 旗舰串（33 键） | 36.7ms | 87ms | 只对歧义段跑模型，长句缓存逐键复用 |
| powershellmingling（18 键） | 25.6ms | 82.8ms | 单拼音段，与原路径一致 |
| jintiantianqihenhao（19 键） | 49.6ms | 95.8ms | 纯中文，未改 |
| buzainvidia（11 键） | 35.9ms | 93.6ms | 词级门控 |

冷启动：某个拼音段第一次出现（长句缓存为空）时一次完整请求约 180–300ms；连续键入时
只多 1 个 token 的前向。`bench-prompt.mjs` 的 avg 含冷启动（每场景只请求 2–4 次），
所以比逐键口径高。

回归：`scripts/bench-prompt.mjs` 46 场景（37 条有断言）35/37，唯二失败仍是既有的 0.3B
局限（`not from nvidia`、`does not lie in nvidia` 两种英文上文没把 `buzai` 翻成「不在」）。
33 个纯中文/混合/边界/长句场景与改动前逐条比对 **0 个首选变化**（含 10 个纯中文长句，
「他的了一个的将…」这类已知错例也一致）。

复现（`bench-prompt.mjs` 已随 node 后端移除）：
现存手段是用 `scripts/suzu-long-ime-eval.mjs --backend cpp` 跑同一批场景，
或直接用管理页/管道请求 `/api/ime/candidates` 比对首选。

### 0.3B 的能力边界

- **只在措辞接近时生效**：5 个 not-in-nvidia 变体里 3 个把首选从「不再」翻成「不在」，
  `not from nvidia`、`does not lie in nvidia` 不变。更像「英文里出现 not/in 时加强
  『在』的续写先验」，而不是稳定的英文语义理解。
- **模型对 `buzai` 的 token 概率**：无上下文时拼音过滤后「不在」0.1162、「不再」0.0024
  （48 倍），但两者都远低于「不」0.8671——模型更倾向把 `bu` 当单字。英文上文（`not in
  nvidia`）会把整句改成「不+在」两个 token，几何平均够 0.3 才翻转；换个说法就回到「不再」。
- **提示词措辞敏感**：更短的同义版本会把无上下文 `buzai` 翻成「不在」（见上），
  小模型不具备「同义改写等价」的稳健性。
- **整句偏词要靠词典边际兜底**：`fanye`→凡夜（0.48）、`xianzai`→限在（0.99）、
  `mingling`→命灵（0.9954）都是模型的高置信错答；门控靠「词典边际 ≤0.5」挡住它们。
  如果某个偏词恰好是词典的次优路径（边际 ≤0.5），仍可能被模型覆盖——这是本设计的
  已知风险，不做更多启发式。

### 性能

- 提示词 token：43 → 124（单次评估）。线上 `EngineService.create` 在 `createImeEngine`
  已评估提示词之后又调 `setPromptUserWords(...)` → `initCtx` 评估一遍，上下文里提示词
  实际出现 **2 次**：86 → 248 token（探针见「顺带发现」）。
- 启动 prefill：一次 `initCtx` 167ms → 416ms（+249ms，仅后端启动/重建提示词时一次）。
- 每键：46 场景新旧 avg 在噪声内（本机单次运行，例如旗舰串 23.6/28.6ms、
  `powershellmingling` 48.5/52.4ms、`jixianbuzainvidia` 52/53.7ms、纯中文长句
  147/155ms；`women` 两次运行方向相反）。提示词只是常量前缀，增加的注意力开销
  相对 4096 上下文可忽略，没有观察到 100ms 预算恶化。

### 顺带发现（未修）

`setPromptUserWords` 调用的 `initCtx` 不会先清历史，导致系统提示词在上下文里出现两次
（`43→86`、`124→248` token；`contextHead` 可见 `system … assistant\nsystem …`）。
它让提示词效果和上下文占用都翻倍。是否去掉重复评估需单独验证（会改变所有提示词的
强度），本次测量按现状（两份）进行。

复现：

```bash
node scripts/bench-prompt.mjs --requests 4
node scripts/bench-prompt.mjs --legacy --label legacy --requests 4
```

## 后端推理优化（不换模型，MNN-Pocket-0.3B）

> **2026-11-28 已实施，见下一节「实施结果」**。下面是原始清单（保留作对照）。

当前 `engine.ts` 的 `createContext` 只设 `contextSize`，线程/batch/flash/KV 量化均默认；概率计算 `generateNext.probabilities` 用 `topK: Infinity`（全词表）。不换模型仍可优化：

1. **KV 缓存量化**（长上下文收益最大）：`createContext` 设 `cacheTypeK/cacheTypeV` 为 q8_0（或 q4_0），降低注意力内存带宽，上下文越长收益越大。需验证精度损失可接受。
2. **线程调优**：`n_threads` 钉到物理核数（避超线程争用），`n_threads_batch` 预填线程；实测找最优。
3. **Flash Attention**：`flashAttention: true`（CPU 支持时）降注意力开销。
4. **减少每键评估次数**：整句贪心补全（`longSentenceCache` 逐音节 addToken）每键多次前向；改为受限步数/批量，或整句交词典 DP、模型只做排序，砍掉冗余前向。
5. **概率计算瘦身**：只需候选 token 的概率，`topK: Infinity` 返回全词表分布；评估限制 topK 或选择性 logits 的可行性（llama.cpp 仍算全 logits，但可减返回/后处理）。
6. **上下文截断**：80–90% 触发增量截断（见截断策略），缩短有效上下文降注意力成本。
7. **提示词去重**：`setPromptUserWords→initCtx` 不清历史致系统提示词重复两份（见上「顺带发现」），去重可省预填与上下文占用。
8. **预填缓存**：系统提示词前缀 KV 缓存复用（initCtx 已部分做），冷启动/切会话避免重填。

优先级建议：先 KV 量化 + 线程调优 + flash（运行时参数，低风险）→ 减少每键评估次数（架构）→ 提示词去重。各项需 `bench-maxctx.mjs`/`bench-boundary.mjs` 实测对比（avg/p95/p99、精度回归）。模型推理是延迟大头，这些比 IPC 优化收益更大。

### 实施结果（2026-11-28，CPU Intel Core Ultra 9 185H，16 物理核 / 22 逻辑核）

**最重要的发现：110ms/键的瓶颈不是模型前向，而是「全词表概率 Map」。**
`generateNext.probabilities` 会把 151936（Qwen）/ 65536（MNN）个 token 的概率搬进 JS 的
`Map`，仅这一步就 ~70ms/25ms；模型前向本身只有 18ms/12ms。把概率改成「只取需要的
token」（选择性 logits + `includeTop`）后，0.8B 也能进 100ms 预算。

#### 每次评估的成本拆解（[scripts/bench-probs.mjs](../scripts/bench-probs.mjs)，4096 上下文，200 样本）

| 取概率方式 | Qwen3.5-0.8B | MNN-Pocket-0.3B | 说明 |
|---|---|---|---|
| 不解码概率（纯前向） | 18.1ms | 11.7ms | 模型前向下限 |
| `confidence`（top-1） | 42.0ms | 18.0ms | 仍走全词表 softmax |
| `probabilities`（topK=40） | 108.3ms | 32.6ms | **旧引擎口径**（topK 不影响返回量） |
| `probabilities` + `topK: Infinity` | 112.5ms | 37.2ms | 旧引擎实际用的 |
| `logits` 过滤 300 个 token | 33.9ms | 8.7ms | **新引擎口径**（长句补全步） |
| `logits` 过滤 90 个 token | — | 13.7ms | 单音节组中位数（Qwen 90 个/音节） |
| `logits` 过滤 10000 / 50000 个 | 139.6 / 570.5ms | — | 过滤是 O(词表 × 请求数)：**候选集必须小** |

结论：候选集 ≤ 几百个时，选择性 logits 的额外开销只有 2–16ms；而 `probabilities` 无论
topK 多少都要建全词表 Map。Qwen 的 110ms 里有 ~70ms 是 JS 侧 Map 构建。

#### 各措施实施情况

| 措施 | 状态 | 数据 / 说明 |
|---|---|---|
| A1 KV 缓存量化 q8_0 | **不采用** | CPU 上反而更慢：解码 12.1→15.3–15.7ms，预填 7.5s→16.0–16.6s（4096 token）。反量化没有向量化收益。 |
| A2 线程 | 采用（显式钉住） | 6/8/12/16 核：12.1/15.3/12.6/12.1ms，预填 10.8/9.5/8.4/7.5s → 物理核数 16 最优（node-llama-cpp 默认即 `cpuMathCores`）。`n_threads_batch` 未在 node-llama-cpp 暴露。 |
| A3 Flash Attention | 采用（`auto`） | `true` 与 auto 同速；关掉预填 7.5→10.5s。 |
| A4 batch | 保持默认 512 | 512/1024/2048 对逐键解码无差别，预填也无差别（`n_ubatch` 固定 512，`batchSize` 只映射 `n_batch`）。 |
| A5 mmap/mlock | 保持默认 | mmap 默认开；190MB 模型已热，mlock 无实测收益。 |
| A6 CPU ISA | 已启用（无需改） | `llama.systemInfo`：AVX2 / AVX_VNNI / F16C / FMA / BMI2 / REPACK 全 1，无 AVX512（Meteor Lake 客户端没有）。预编译包按运行时 CPU 分派。 |
| B9 增量解码 | 已实现（核查通过） | `controlledEvaluate` 追加 token 即增量（KV 前缀复用）；`eraseContextTokenRanges` 擦尾部只重算被擦的 token。每键不重算整段。 |
| C11 增量截断 | 采用 | 90% 触发、擦「提示词之后、上次提交之前」的最旧一段（MNN 目标 75%，循环结构模型 50%）。实测 **2ms**（3974→3024 token），旧实现是 detokenize+clearHistory+整段重填（4096 token ≈ 6–7s）。提示词完全放不下时（极小的上下文配置）退回旧的重建路径，但保留 `lastResult`——清掉它会让模型整层候选消失（实测会翻掉 `jixianbuzainvidia`）。 |
| C12 提示词去重 | **B3 起默认做**（`LLM_IME_PROMPT_DEDUP=0` 恢复双份） | 原决策已被 **B3（2026-12-20）取代**：去重把提示词 248→124 token，但提示词强度减半，实测把 4 个同音词场景的首选翻掉（同一模型/输入：双份「不在」0.9973/「不再」0.0017，单份 0.9136/0.0381）。B3 的 suzu 370 题双模式复测**受阻未跑**（本机无 node，且 suzu 数据目录缺失），精度证据仍缺；目前只有 replay gate 28 例通过（只门禁 acc1/redline）。 |
| C14 会话快照/焦点预加载 | 采用（真正 KV 快照） | 2000 token：`saveStateToFile` 21/50ms（MNN/Qwen，27/43MB）、`loadStateFromFile` 21/26ms，而文本回放预填 3.1s。切会话 warmup 16–18ms（快照，`restoredFromSnapshot=true`），对比文本回放 0.5–0.9s（500 token 级）。 |
| D1 提示词前缀 KV 复用 | 已实现（核查通过） | `resetContext` 裁到 `promptTokens` + 直接复用 `promptResult` 分布，零评估。 |
| D2 候选/切分结果缓存 | 部分：词典侧 | `segmentSentenceK`/`lookupWords` 加 512 条 LRU（纯函数，按音节串+k 缓存）；单键词典开销约 11ms→2ms。整条候选结果不缓存：同输入重复请求本来就被长句缓存吃掉评估，缓存候选还会引入失效风险。 |
| D3 K-best 词典路径缓存 | 已实现（核查通过） | `homophone_override.dictPaths` 已有 512 条缓存。 |
| D4 字索引预建 | 采用 | `CharPinyinIndex` 启动时预建（`prewarmIndex`），不再落在第一次单字候选上。 |
| E1 topK 限制返回 | 采用（更彻底） | 见上表：改用选择性 logits，不再返回全词表分布。 |
| E2 词典词频+模型概率融合 | 已实现（核查通过，不改） | 词典词频进 DP 代价与候选分（`0.6 + 0.35·log10(1+freq)/6`），模型概率经 `homophone_override` 门控（词典边际 ≤0.5 + 模型置信 ≥0.3 几何平均 / ≥4 倍）融合。盲目线性混合会破坏已调好的「词典优先」口径。 |
| E3 同音词置信门控 | 已实现（核查通过） | `runtime/homophone_override.ts`；本次改动后 46 场景回归与改动前一致（35/37，两个已知弱例不变）。 |
| F1 打包候选（lua 侧） | 采用 | 响应加 `format="packed"`：`cand` 用 `\x1f`/`\x1e` 打包，lua 用 `gmatch`/`find` 切，不建候选表、不跑整表 JSON 解码。`yi` 780 条：23742→12811 字节（-46%），`yiji` 33 条 1056→599 字节。 |
| F2 二进制协议 | 后端已实现（前端待接） | 管道同一 socket 双协议：首字节 `{` 走行 JSON，`LIM1` 走「magic+长度+MessagePack」。[msgpack.cpp](../apps/backend-cpp/src/msgpack.cpp) 自实现（无第三方依赖），协议回归见 `scripts/test-pipe-protocol.mjs`。 |
| F3 按需分页 | 已实现 | 请求可带 `page`/`pageSize`，响应带 `total`；前端据此本地翻页。 |
| F4 持久管道 | 后端支持（lua 侧不做） | 管道服务天然支持长连接多帧请求；lua 的 `io.open` 每键开关一次（~0.1ms，且没有超时机制，长连接反而会在后端卡住时冻住输入法）。 |
| F5 共享内存候选缓冲 | **只做设计** | 需要原生扩展或 mmap 绑定，Node 侧无干净方案；候选量（≤780 条 / 13KB 打包串）用管道足够，留给新前端按需引入。 |
| G1 按键不等推理 | 前端职责 + 后端早退 | 后端在长句补全循环里检查「请求已被更新的键击取代」（`isStale`）提前收手，并把陈旧请求的候选置空；前端按请求代次丢弃旧响应。 |
| G2 防抖/合并 | **不做**（审计结论） | 代码里没有 150ms 防抖（只有 10s 的截断防抖）；给输入法加 150ms 防抖等于给每个键加延迟，与预算冲突。合并靠「代次丢弃」实现。 |
| H 构建优化（LTO/native） | **不采用** | 预编译包运行时按 CPU 分派，本机已用 AVX2+AVX_VNNI；重编无法新增指令集（无 AVX512）。0.8B Q4 的逐 token 解码是内存带宽受限，LTO 收益远小于一次原生构建的维护成本。 |

#### 复测：Qwen3.5-0.8B 与 MNN-Pocket-0.3B（CPU，4096 上下文）

`scripts/bench-maxctx.mjs`（1000 样本/档，N token 上下文恒定的增量解码，含 next 概率输出）：

| 模型 | N | 优化前 avg/p95/p99（`--probs full`） | 优化后 avg/p95/p99（`--probs engine`） | ≤100ms |
|---|---|---|---|---|
| Qwen3.5-0.8B-Q4_K_M | 512 | **109.5 / 129.3 / 145.1**（全不达标） | **46.9 / 55.2 / 74.1** | avg/p95/p99 全达标 |
| Qwen3.5-0.8B-Q4_K_M | 4096 | **116.7 / 135.8 / 175.6**（全不达标） | **49.0 / 56.9 / 67.9** | 全达标 |
| MNN-Pocket-0.3B-Q4_1 | 512 | 34.1 / 44.6 / 84.1 | **14.4 / 17.8 / 24.2** | 全达标 |
| MNN-Pocket-0.3B-Q4_1 | 4096 | 38.0 / 47.7 / 58.2 | **19.7 / 26.6 / 36.9** | 全达标 |

（两列都是同一台机器、同一脚本、1000 样本/档：`--probs full` 复现旧口径
`probabilities: true`（默认 topK=40，仍返回全词表 Map）；`--probs engine` 复现**每键路径**
——每键增量解码 1 token 并取 300 个候选的分布，与 `singleCi` 的长句补全步一致。
提交时的 next 分布仍是全词表 probabilities（见「实现要点」），不在这一档里。
`engine` 还是保守口径：真实按键大多命中长句缓存、不产生新前向。）

端到端 `scripts/bench-context.mjs`（填满上下文后连续请求候选，20 次/键，avg [p95]）：

| 键击 | Qwen 0.8B @4096（优化前 615/592ms 档） | MNN 0.3B @4096 |
|---|---|---|
| `nihao` | **12.6 [16.7]** | **15.4 [47.4]** |
| `women` | **10.9 [17.7]** | **11.5 [16.2]** |
| `jintiantianqi` | **17.1 [84.2]** | **16.2 [80.2]** |
| `womenyiqiqugongyuan` | 177.2 [3264]（一次截断） | **14.0 [81.4]** |
| `dangqianshurufadehouxuanci` | **23.2 [226.2]** | **14.5 [16.7]** |

`womenyiqiqugongyuan` 的 3264ms 是 Qwen 上**一次**截断：循环结构模型擦前缀要重算保留部分
（4096 上下文约 3s）。它是 10s 空闲防抖触发的一次性事件，真实打字时落在空闲期；连续压测
（本基准每键间隔 30ms）才会砸到某一次按键上。MNN（前缀可复用）同场景每次截断只 2ms。

单键探针（`scripts/probe-latency.mjs`，上下文填到 ~3800 token，25–30 次/键）：
Qwen `nihao` 19.3/24.1（avg/p95）、`jintiantianqi` 25.9/26.7、`dangqianshurufadehouxuanci` 32.7/30.2；
MNN 对应 21.7/22.6、22.4/28.6、23.0/26.5。p95 全部进 100ms；残余 p99 尖峰（Qwen 单次 272ms）
来自首键/GC，不是每键常态。

**Qwen3.5-0.8B 结论**：CPU 下 100ms 预算**可达标**（前提是概率只取候选集）。
旧的「0.8B CPU 不可行」结论是被全词表概率 Map 误导了——模型前向只要 18ms。

另一条影响 Qwen 的硬约束：**Qwen3.5 是循环/混合结构**（`sequence.needsCheckpoints === true`）。
它的 KV 状态不能分段复用，任何擦除都要从开头重算：擦 3000 token 里的 1 个 token 要 4.6s
（MNN 只要 0.1ms）。因此 Qwen 上：
- 每键路径只做「增量解码 + 选择性 logits」，不擦中间上下文；
- 截断一次多让（目标 50%），代价是重算保留部分（4096 上下文约 1.5–3s，每 ~2000 token 输入一次，
  常态由 10s 空闲防抖吸收）；
- 会话切换用 KV 状态文件（`saveStateToFile`/`loadStateFromFile`），不走擦除；
- 提交时的 next 分布用全词表 probabilities（110ms，异步）——和旧实现一致，不额外增加按键等待。

#### 实现要点（代码位置）

- 概率：[engine.ts](../apps/server/engine.ts) `evalNextProbs`（长句补全步：按音节组取 logits）/
  `evalSeed`（提交与提示词的 next 分布，**默认仍是全词表 probabilities**，见下）/
  `evalNextTopN`（可选 top-N 档）/ `probsFromEval`（`exp(logit - max) / totalLogitWeight`
  还原绝对概率，与全词表 `probabilities` 逐位一致，实测 max|Δ| = 7.4e-9）。
- **提交时的分布为什么不瘦身**：`filterByPinyin` 在「该音节的全部同音 token」上归一化，
  而提交时不知道下一个键是哪个音节。实测（真实用户词库 + 128 词提示词）
  改成全局 top-4096 会让 `jixianbuzainvidia` 的模型整句概率从 0.10 掉到 0.0006、
  首选从「极限不在」变成词典的「极限不再」。所以这一档保留旧口径（MNN 38ms / Qwen 110ms，
  异步、不在按键等待里），只在长句补全（每键多次评估的那部分）用选择性 logits。
  需要时可 `LLM_IME_SEED_TOP_N=4096` 切换，但要重跑 46 场景回归。
- 截断：`tryOmitContext`（阈值 90%、目标 75%/50%，擦 `[promptLen, promptLen+chunk)`）。
- 会话快照：`engine.ts` `saveStateSnapshot`/`loadStateSnapshot` + [ime_session_manager.ts](../apps/server/runtime/ime_session_manager.ts)
  （按 token 序列与提示词长度校验，不符就回退文本回放；快照目录启动时清空）。
- IPC：[ime_pipe.ts](../apps/server/runtime/ime_pipe.ts)（packed/分页/二进制帧）、
  [ipc_frames.ts](../apps/server/runtime/ipc_frames.ts)、[msgpack.ts](../apps/server/runtime/msgpack.ts)。
- 缓存：[dict.ts](../apps/server/runtime/dict.ts) 的 `segmentSentenceK`/`lookupWords` LRU、`engine.prewarmIndex`。

#### 顺带发现：真实环境的 `LLM_IME_CONTEXT_SIZE=512` 太小

本机 `.env` 设了 `LLM_IME_CONTEXT_SIZE=512`（NPU 部署建议值），而系统提示词（基础提示 +
50 个用户词）已经 435 token：留给正文的只有几十个 token，每次提交都会触发截断，模型上下文
一直在「提示词 + 一点点正文」之间反复重建。症状是同一输入在不同会话里首选会跳
（实测 `jixianbuzainvidia` 在旧实现上也是这一轮「极限不在」、下一轮「极限不再」）。
**CPU 部署建议改成 4096**（本页所有基准都是 4096 口径）；512 只适合「提示词更短 + NPU」的场景。

#### 回归与复现

> 本节及上文所有标注「node-llama-cpp / `bench-*.mjs` / `suzu-*.mjs`」的实测数据都来自
> **已移除的 node 后端与其基准脚本**，作为历史基线保留，不能在此仓库直接复跑。
> 现存的复现手段是 C++ 后端的探针：
> `scripts/test-pipe-protocol.mjs`（行 JSON / packed / 二进制帧协议回归）、
> `scripts/probe-latency.mjs --external`（满上下文逐键延迟）、
> `scripts/suzu-long-ime-eval.mjs --backend cpp`（长难句简拼/全拼评测）、
> `scripts/energy-hwinfo/measure-energy-hwinfo.ps1`（能效 J/字）。

```bash
node scripts/test-pipe-protocol.mjs --keys yi      # 行 JSON / packed / 二进制帧
node scripts/probe-latency.mjs --external --port 40040 --keys jintiantianqi --requests 40 --fill 3800
```
## 待决问题（开发时明确）

- 中英文混合输入：已有「完整拼音 + 英文 literal」DP 与整词上下文消歧（见上）。剩余限制是
  混合串内部的歧义段（`apipowershell` 的 `api`）与「英文+简拼不支持」；要彻底解决需要
  上下文感知的重切分或专门的边界分类模型。
- 混合输入的同音词归属：已由模型按上下文决定（词典边际 + 模型置信门控，见「旗舰串的
  同音词：由模型决定」）。遗留：K-best 只取 4 条（模型词不在其中就不覆盖）；每键只喂
  一个拼音段给模型，被跳过的段没有模型候选；模型词与词典词的概率口径不完全一致，
  用几何平均/倍数做近似。
- `setPromptUserWords` 的重复 `initCtx`：**已被 B3（2026-12-20）取代**。原决策是默认保留双份
  （去重实测把 4 个同音词场景首选翻掉，见「实施结果」C12 行）；B3 改为默认单份、
  `LLM_IME_PROMPT_DEDUP=0` 恢复双份。B3 的双模式 suzu 复测受阻（本机无 node、数据目录缺失），
  精度证据仍缺，仅 replay gate 28 例通过；重调提示词后仍需重跑 46 场景再评估。
- 「段落」级预测的触发条件与上下文长度管理（避免长上下文拖慢延迟）。
- 模型分词与字典映射的接口：模型输出切分 → 字典查词的协调方式。
- 多粒度候选的排序与分页呈现（当前已有「句→词→字」分层，需扩展段落/短语层）。
- MNN 与现有 node-llama-cpp 后端的取舍/共存，设备自动检测如何适配。

## 现状基线（已实现，供对比）

- 拼音切分：规则式 [keys_to_pinyin.ts](../apps/server/key_map/pinyin/keys_to_pinyin.ts)（含模糊拼音、双拼硬开关；全拼为**最少音节数 DP**，同音节数按词库词频定序），非模型驱动。
- 整句分词：词典 DP [dict.ts](../apps/server/runtime/dict.ts) `segmentSentenceK`（unigram 代价 `-log10(1 + 语料词频)` + 每词惩罚，词频来自 `word_freq.tsv`），`lookupWords` 提供前缀词候选。
- 模型整句：[engine.ts](../apps/server/engine.ts) `singleCi` 贪心补全（`longSentenceCache`），按拼音约束过滤 token。
- 排序：候选按「整句 → 多字词 → 单字」分层，层内按分数；**词典整句优先于模型整句**（0.3B 模型整句排序不可靠），同名候选去重。
- 单字候选：[char_index.ts](../apps/server/runtime/char_index.ts) 按字音字典（8105 + 41448）建「读音→字」倒排索引，按 `ms_dict.tsv` 单字语料字频排序、通用规范汉字表优先；完整单音节输入全量给出（`ce` 50 字、`yi` 821 字），多音节/半拼输入只取最常用的若干个作兜底。
- 字符集：[charset.ts](../apps/server/runtime/charset.ts) 在分层排序之后按 `charset` 设置（关闭/简体/繁体）对所有候选的 `word` 做 OpenCC 转换，再按转换后的词去重（保留排序最前的一条），不改变「句 → 词 → 字」的层次。
- 后端：node-llama-cpp，设备 cpu/npu/igpu/dgpu 自动检测；默认 CPU。
- 差距：尚无模型驱动分词、段落/短语粒度预测；MNN 未接入。中英文混合输入已实现
  （完整拼音音节 + 英文 literal 的 DP，见上）。
