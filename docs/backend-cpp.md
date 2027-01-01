# C++ 后端（历史对照基线）

> **状态更新（2026-12-31）**：本仓库已完成全量 Rust 重写与纯 `LIM2` 切流，生产后端已迁移至 `apps/backend-rs`（`llm_ime_backend.exe`，Option A：`CPU` / `Vulkan` / `CUDA`）。本文档与 `apps/backend-cpp` 保留作为 C++ 对照参考，完整设计见 [2026-12-31-rust-rewrite-design.md](superpowers/specs/2026-12-31-rust-rewrite-design.md)。

C++ 后端位于 `apps/backend-cpp`，定义并验证了原有命名管道协议和 HTTP 管理 API。旧 node 后端已移除。

## 组成

| 模块 | 说明 |
|---|---|
| `engine.cpp` | llama.cpp 封装：模型/上下文（`n_ctx`/`n_batch`/可配 `n_seq_max` 槽数）、tokenize、全词表 next-token 概率、KV 管理、单序列状态快照 |
| `dict.cpp` / `char_index.cpp` / `model_index.cpp` | ms_dict unigram 整句 DP（K-best，词频叠加 overlay 口径）、`contains_word` 惰性词面 set、单字倒排索引、模型词表按拼音过滤 |
| `pinyin.cpp` | 全拼 DP、简拼/半拼音节格、纠错切分（autoCorrect）、模糊音（fuzzy）、自然码双拼 |
| `mixed_input.cpp` / `mixed_candidates.cpp` / `english.cpp` | 中英混输：英文词表、literal/拼音边界 DP、混合候选拼接与回退 |
| `candidates.cpp` | 词典整句/前缀词/模型词/单字候选、分层排序、去重、同音词覆盖门控、长句补全候选、用户词注入 |
| `user_lexicon.cpp` | 用户词库 v2：词面/次数存储、条件 N-gram 学习与容量淘汰、提示词过滤、词频叠加/加成纯函数、v1/v2 JSON 原子持久化 |
| `charset.cpp` | OpenCC 等价字符集转换（`assets/charset/t2s.tsv` / `s2t.tsv`） |
| `backend.cpp` | 会话（每会话 KV 快照 + 回放兜底）、用户词学习（tail_before 捕获 → `UserLexicon::ObserveCommit`）、上下文截断、输入统计 |
| `http_api.cpp` | 内嵌 HTTP 管理 API + 静态管理页（cpp-httplib） |
| `pipe_server.cpp` | `\\.\pipe\...` 行 JSON + LIM1/MessagePack 双协议 |
| `settings.cpp` | settings.json（与 node 同 schema，另含 `contextSize`/`contextSlots`）、设置校验与持久化、`backend-launch.env` 行级合并（`MergeEnvFileLines`） |

## 候选流水线

1. `pinyin_segmentations` 给出主切分、同音节数备选与纠错切分（简拼/半拼走音节格）。
2. 词典 K-best 整句按 unigram 代价排序（`0.99, 0.985, ...`），音节格里的全覆盖词也参与竞争。
3. 词典前缀词（`0.6 + 0.35·log10(1+freq)/6`）；备选切分小幅降权；纠错整句按 `0.09 + i·0.01` 降权。
4. 模型单 token 候选按条件概率归一化（含长词优先）；
   首个 token 未覆盖全部音节时贪心解码剩余音节，产出 `modelSentence` 候选（0.9）。
5. 分层排序（整句 > 多字词 > 单字）→ 按词去重（合并 modelProb）。
6. 同音词门控：仅当词典 K-best 边际 ≤ 0.5 且模型整句置信（几何平均 ≥ 0.3 / 词级倍数 ≥ 4）
   才把模型整句提到最前（`LLM_IME_USER_LEXICON_V2=1` 时 `score=1.05=1+B_NG`，恰为任一自然
   候选单次 N-gram 加成后的上界，保证提升压过受加成竞争者；`=0` 回旧值 `1.0`）。
7. 字符集转换（simplified/traditional）后按转换结果再次去重。

### 中英混输

`split_mixed_input` 按「拼音字母 1.0/字母、英文整词 +3、前缀 +0.3、未知英文 -1.2、每次跨界 -1.5、
英文段偷走拼音首字母 -2.0」的动态规划把输入切成 literal 与拼音段（完整拼音串优先走纯拼音）。
混合候选把拼音段的候选与英文段直接拼接：单拼音段逐候选拼接（保留 remainkeys 半截候选），
多拼音段只给一段跑模型（优先词典边际小的段）并做 ≤12 组笛卡尔积；另出开头的英文段前缀、
整串英文与整串按简拼解释的纯中文回退。上下文以英文结尾时，`appendEnglishTail` 补的英文原串
会被提到首选（模型首音节概率 ≥2% 时否决）。旗舰串：
`powershellmingling→powershell命令`、`renleigpushejidejixianbuzainvidia→人类gpu设计的极限不在nvidia`、
`typescriptkaifa→typescript开发`、`minglingok→命令ok`、`fanyegpu→翻页gpu`。

### 双拼

`settings.shuangpin=true` 时按键位两键一音节解码（自然码，与 node 的 settings 接线一致），
输出单一主切分后复用同一候选管线；双拼下中英混输关闭（与 node 相同）。

## 会话与上下文

- 每个 `sessionId` 保存 `context_tokens`、commit 偏移、`lastResult`、已提交文本与 KV 快照
  （`llama_state_seq_get_data`）。切换会话时恢复快照（毫秒级），快照被淘汰时回退为
  「重放提示词 + 已提交文本」。
- 最多保留 4 份非活跃会话快照；更早的会话保留文本、丢弃 KV。
- 上下文达到窗口 90% 时重建为「完整系统提示词 + 最近已提交用户 token」：保留总量目标为
  `max(生成预算/4, prompt+512)`（生成预算 = n_ctx − 64），再封顶到触发线以下一个滞回余量
  `max(128, 生成预算/5)`，使 trim 后不会在下一次提交立刻再次触发；提示词本身已越过该上限的
  退化窗口保留 `room/2`（room = 生成预算 − prompt），此时每次提交仍可能再次 trim（系统提示词
  永不截断）（`ComputeRetainedUserTokens`，test/context_test.cpp 覆盖 1024/4096/8192 与长短
  提示词夹具）；不做语义压缩。
- 用户词：提交 `new=true && learn!=false` 的 2–8 字词 → `user-words.json`（版本 2：`words`
  段格式与版本 1 完全一致，新增可选 `ngrams` 段；旧二进制只读 `words`、回写版本 1 只丢
  n-gram 段）。候选阶段给同词分数下限并按读音注入候选；启动时把 count 最高的 50 个词写进
  系统提示词（`用户词库（这些是用户常用词，应优先作为候选）：…`），与 node 的
  `setPromptUserWords` 一致。
- 用户词库 v2（`LLM_IME_USER_LEXICON_V2`，未设或 `=1` 启用；设计见
  `docs/superpowers/specs/2026-12-13-user-lexicon-design.md`）：
  - **提示词去重注入**：注入列表滤除词面已在静态词库（`Dict::contains_word` 惰性 set）的词，
    只影响提示词投影，词面/次数持久化不删不改；全滤除时无用户词库段。
  - **静态词频叠加**：`δ(count)=0.5·min(1, log10(1+count)/log10(101))` 在同一次调用的全部
    排序消费点统一生效——整句 DP 代价、`lookup_words` 截断前排序、前缀词分数、
    `DictPathMargin`/`PromoteHomophone` 边际、混输 `DictSentence`；用户词分数下限公式不变。
  - **外置条件 N-gram**：每次过门禁的提交按已提交尾部（追加前捕获）1/2/3 字尾缀各累加一条
    `ctx→next` 计数（每 ctx ≤8、全局 ≤4096，count 最小+字节序淘汰）；候选阶段取 tail 末尾
    3/2/1 字最长命中，对命中候选做**有界乘性加成** `score×(1+0.05·q(count))`（q 上限 1），
    纯中文在 `generate` 内、混输在 `BuildMixedCandidates` 出口单次 pass（每候选至多一次）。
  - **OOV 分数曲线（V2 门控）**：V2=1 且非静态词 count≥3 时 `0.62+0.16·min(1,log2(count/3)/4)`
    （0.62–0.78，count≥48 饱和）；V2=0、静态词或 count<3 保持旧噪声公式
    `0.0001·(1+min(3,log2(count+1)))`。该带与词典前缀词 0.6–0.95 **有意重叠**：分层排序先比
    tier（整句 > 多字词 > 单字），同分再比拼音长度与 V2 词面平局键，因此分值带只影响同 tier 内
    的相对次序。
  - **容量与首音节索引**：`counts_` 上限 16384，淘汰 count 升序 → LRU 降序 → 词面字节序；
    学习新词先腾位再插入（满库且存量 count≥2 时新词不会被立即淘汰）。LRU 时钟不持久化，
    重启后按字节序平局。首音节倒排索引在 `counts_` 变更时标脏、下次查询重建，增量学习/淘汰
    直接维护；`WordMeta::order` 只是建索引时刻的稳定平局快照，不承诺等于 rehash 后的实际迭代序。
  - **异步落盘**：提交只在 `mu_` 内更新内存并置 dirty，后台写线程落盘。写线程与
    `FlushUserWords` 都先取 `persist_write_mu_` 再取 `mu_` 做快照（锁序固定
    `persist_write_mu_ → mu_`），且 `persist_write_mu_` 持有覆盖快照、排序/JSON 与 `.tmp`
    写入+rename 全程——快照顺序 == 写入顺序，两个写者不会在 `.tmp` 上交错、旧快照不会
    rename 覆盖新快照；`mu_` 只在快照拷贝（与首次惰性词面 set 构建）时持有。写失败按
    1/2/4/…/60 s 指数退避，连续 8 次失败后放弃并记 stderr（下一次学习词重置失败计数并唤醒
    写线程）；`FlushUserWords` 最多等 10 s，超时或已放弃返回 false，不永久挂起；
    `~Backend` 停止并 join 写线程后最多补写一次。
  - **退出残余风险**：`/api/backend/restart` 与 `/api/quit-for-update` 走 `ExitProcess`（不跑
    析构）。即时写后覆盖 500 ms 交接窗口，但极端抢占/调度延迟下仍可能丢最后几个学习词，
    不保证。
  - **回退**：`=0` 时 count 学习照旧（count-only），叠加/加成/提示词过滤/新平局键全部关闭，
    同音提升回 `1.0`，最终候选输出与旧版逐位一致；文件仍按版本 2 读写（n-gram 段不丢）。
  - **性能门（T8）**：最坏夹具 Persist+Load 往返 P95 <30ms——2026-12-16 用户决定由原 <10ms
    放宽（Defender 对新 rename 对象首读单项 ~10–16ms，2026-12-15 同机实测 22.611ms；
    证据与 A/B 见 M15 计划 §6 与 `3d98d89`）。

## HTTP API

路由集合（原 node 后端定义的同一套）：`/api/status`、`/api/devices`、`/api/settings`(GET/POST)、
`/api/backend/restart`、`/api/quit-for-update`、`/api/{candidates,commit,context,userdata,inputlog,learntext}`、
`/api/ime/{session,warmup,candidates,commit,reset,health}`，静态管理页从 `apps/web/dist`
（打包版 `backend/web`）读取。`LLM_IME_SHARED_SECRET` 对 `/api/ime/*` 生效。
settings 补丁按 zod 语义校验，类型/范围不符返回 400（含 `contextSize` 1024–8192、`contextSlots` 1–8）。

## 进程生命周期

- **端口独占**：Windows 下 `SO_REUSEADDR` 允许第二个 socket 绑定已在监听的端口，httplib 改用
  `SO_EXCLUSIVEADDRUSE`；起始端口被占用时不会共享监听，`http_api.cpp` 在 `起始端口..+100` 内逐个尝试，
  每个候选端口使用全新的 `httplib::Server`（`bind_to_port` 失败会 decommission 该实例，复用会让扫描全部失败）。
  实际端口写入 discovery 并由 `/api/status` 的 `port` 返回。
- **管道独占**：`\\.\pipe\llm_ime*` 用 `FILE_FLAG_FIRST_PIPE_INSTANCE` 创建，另一个后端同名管道创建失败
  （`ERROR_ACCESS_DENIED`）后记日志并以退出码 1 结束，不再加入别人的管道；管道 DACL 显式授予
  「当前进程用户 SID + SYSTEM」`GENERIC_ALL`，与创建者是否提权无关。
- **重启交接**：`/api/backend/restart` 与 `/api/quit-for-update`（默认 spawn）把旧进程 pid 写入子进程环境
  `LLM_IME_WAIT_PID`，经 `wscript → VBS → cmd/pwsh → start.ps1` 透传；新进程在初始化早期
  `OpenProcess(SYNCHRONIZE)` + `WaitForSingleObject`（最多 20s，pid 已不存在视为已退出）之后才绑定端口、
  创建管道，因此不会出现新旧后端同时服务。
- **就绪后发布**：`runtime/server.json` 只在 HTTP 已绑定且管道已创建后写入；`/api/status` 同时返回
  `pid` / `instanceId`（与 discovery 同值）。
- **提权与降权**：打包安装器 `install.ps1` 通过临时计划任务（当前用户、`RunLevel=Limited`）运行
  `start-backend-hidden.vbs`，后端以普通用户令牌启动；任务注册/运行失败时回退旧的直接启动（管道 DACL 兜底）。
  `scripts/quit-for-update.ps1 -RestartHolders` 与 `apps/ime/scripts/register.ps1 -RestartHolders` 用
  Restart Manager 对 `LlmIme.dll` 的占用进程执行 `RmShutdown` + `RmRestart` 使其加载新 DLL；默认只报告。

## 设备

| kind | 运行时 | 选择值 |
|---|---|---|
| `cpu` | ggml-cpu | - |
| `igpu` | OpenVINO | `GPU.0` |
| `npu` | OpenVINO | `NPU` |
| `dgpu` | ggml-cuda | CUDA 设备 |

四种设备可编进同一个二进制（`build.ps1 -Variant all`）；`-Variant openvino` 只含 cpu/igpu/npu。
包内通过 `backend-launch.env` 的 `LLM_IME_DEVICE` 选择，管理页可改并重启生效。

## 上下文长度与槽数设置

- `contextSize`（默认 4096，1024–8192）为 KV 窗口；`contextSlots`（默认 1，1–8）接
  `llama_context_params.n_seq_max`——解码与 KV 快照仍在 sequence 0，**不宣称新增并发推理**。
  两项均**重启生效**（引擎参数只在 `Backend::init` 读取）。
- 来源与优先级同其它设置：`LLM_IME_CTX`（兼容旧别名 `LLM_IME_CONTEXT_SIZE`）/ `LLM_IME_SLOTS`
  env 打底，`settings.json` 的 `contextSize`/`contextSlots` 覆盖；越界设置层夹取、
  `POST /api/settings` 校验层 400。
- 补丁含这两个字段时响应带 `contextSync` 块（与 `deviceSync` 同形：
  `path/written/changed/restartRequired`，`restartRequired = 文件变更 || 与运行值不一致`）；
  `LLM_IME_CTX`/`LLM_IME_SLOTS` 经 `MergeEnvFileLines` 行级合并进会话数据目录的
  `backend-launch.env`（保留 `LLM_IME_MODEL`、`LLM_IME_PROMPT_DEDUP` 等既有行与注释），
  重启时 VBS 注入进程 env。链路详见 [deployment/context-settings.md](deployment/context-settings.md)。

## Parity（Suzu 长难句 370 题，cpu，ctx 4096）

模型口径：以下 parity 与能效数据全部使用 **MNN-Pocket-0.3B-Instruct-Q4_1**（eval 与能效脚本的默认模型）。

| 变体 | C++ top-1 | C++ top-3 | node top-1 | node top-3 |
|---|---|---|---|---|
| 简拼（2 字母） | **18.6%**（69/370） | 27.0% | 18.6%（69/370） | 27.0% |
| 全拼 | **74.9%**（277/370） | 96.5% | 74.9%（277/370） | 96.5% |

逐题对比：370 题 × 2 变体中 **node 对而 C++ 错 0 条、C++ 对而 node 错 0 条**——top-1 完全一致。
（miss 数 102 vs 103 的差别只出现在两边都不对、但候选列表长度不同的题上。）
复现：`node scripts/suzu-long-ime-eval.mjs --backend cpp`（隔离实例，不碰 live）。

> 注：上表测于**双份提示词默认**时代（MNN-0.3B、ctx 4096）。B3（2026-12-20）后默认已反转为
> 单份（`LLM_IME_PROMPT_DEDUP=0` 才双份），本轮 suzu 双模式复测因环境受限未跑，见
> [generation-pipeline.md](generation-pipeline.md) 的 C12 行。

### node 差异根因（本轮已修）

此前 C++ 全拼 272/370（-1.4pt）、简拼 66/370。逐题定位出三个**逻辑缺口**（均非浮点噪声），修复后
top-1 与 node 完全一致：

1. **提示词评估次数**：node 启动时 `createImeEngine()` 与 `setPromptUserWords()` 各调用一次
   `initCtx()`，在未设 `LLM_IME_PROMPT_DEDUP=1` 时两次都把提示词追加进 KV，实际上下文是
   **124 token 提示词 ×2 = 248 token**；C++ 只有一份（/api/context 实测 node 248、C++ 124，
   且 node 前后两半 token 完全相同）。当时的修复：C++ 默认同样评估两次（`LLM_IME_PROMPT_DEDUP=1`
   可关）。影响面：全拼 272→273。**B3（2026-12-20）已反转该默认**：默认单份注入，
   `LLM_IME_PROMPT_DEDUP=0` 才恢复历史双份。
2. **字符集短语表缺 identity 映射**：opencc-js 逐字把 `么→幺`，但短语 `怎么/这么/什么` 是
   identity；生成脚本此前跳过「转换结果等于原词」的短语，导致 C++ 把 `怎么→怎幺`（`幺` 不在
   词库，答案直接消失）。修复：凡与逐字组合不同即写入短语表（t2s +2352 条）。影响：`怎么`
   相关 2 条全拼 + 2 条简拼。
3. **拼音音节表缺 `wang`**：node `all_pinyin.ts` 有效音节 413 个，C++ `kRealPinyin` 只有 412
   （漏 `wang`），`wangluo` 无法切成 `wang+luo`，词典整句取不到「网络」，只剩模型碎片候选
   （万国罗…）。修复后 `wangluo→网络`（modelProb 0.987）。影响：`网络` 相关 4 条全拼 + 4 条简拼。

证据：修复前 node-only = 4 个唯一题（网络，全拼 4 行/简拼 4 行）与 2 个（怎么，字符集）；
cpp-only = 1（千万，候选次序 node 第 2/C++ 第 1）；修复后 node-only = cpp-only = 0。

**不是浮点噪声**：同一设备（cpu）两个独立进程跑同一 137 条输入，top-1 77/77、top-3 次序 77/77
完全一致，同一候选的 score 最大差 **0.0000**；简拼此前的 66↔70 波动对应的是上述构建/数据差异。

## 跨设备一致性（build-all 单二进制，同输入集）

输入：Suzu 前 60 题（简拼 + 全拼，带各自长上文）+ 5 条旗舰混输串 + bj/zhg/muqianganjue +
ni/wo/de/shi + nihao/women/zhongguo/shurufa/rengongzhineng，共 77 条，比较前 12 个候选的词序与分数。

| 设备对 | top-1 一致 | top-12 次序一致 | 同词分数最大差 |
|---|---|---|---|
| cpu ↔ igpu | 77/77 | 77/77 | 0.018 |
| cpu ↔ dgpu | 77/77 | 77/77 | 0.021 |
| igpu ↔ dgpu | 77/77 | 77/77 | 0.039 |
| cpu ↔ npu | 76/77 | 74/77 | 0.053 |
| igpu ↔ npu | 76/77 | 74/77 | 0.035 |
| dgpu ↔ npu | 76/77 | 74/77 | 0.074 |

- **cpu / igpu（OpenVINO GPU）/ dgpu（CUDA）三者 top-1 与完整次序 100% 一致**，只有模型概率派生的
  score 有 ≤0.04 的数值差（如 muqianganjue 的「幕墙」0.8458/0.8638/0.8249；长句 友谊
  0.9870/0.9842/0.9858），不足以改变排序。
- **NPU 是唯一分歧源**（3/77 次序差、1/77 top-1 差），全部出现在模型整句/同音词门控的平局附近：
  - `renleigpushejidejixianbuzainvidia`：cpu/igpu/dgpu 首选「…极限**不在**nvidia」(0.99)，
    NPU 首选「…极限**不再**nvidia」(0.9801) 且第 2 名是「人类gpu设计**得既显**不在nvidia」(0.8910)；
  - `jiadian`（long-anime-1-187）：NPU 多出模型整句「架电」(0.9) 插到第 2；
  - long-anime-5-169：NPU 的模型词是「信做」而不是「信作」。
  这些差异来自 OpenVINO NPU 插件与 ggml/CPU/CUDA 的注意力/浮点实现不同（NPU 甚至生成了
  不自然的长句 token），属于设备端数值精度差异，不是候选逻辑差异；NPU 选项在上游也标注了
  「概率输出依赖 OpenVINO 注意力支持，部分模型/平台可能无效」。

复现：`node scripts/cross-device-candidates.mjs --devices cpu,igpu,npu,dgpu --limit 60` 后
`--compare`（隔离管道/端口/数据目录，结束自动结束进程）。

## Qwen3.5-0.8B 在 OpenVINO（igpu/npu）上的限制（实测矩阵）

模型：`Qwen_Qwen3.5-0.8B-Q4_K_M.gguf`（`qwen3next` 混合架构：24 层，每 4 层一个全注意力层
（l3/7/11/15/19/23 有 KV cache），其余为 GDN（gated delta net）层，带 `d_conv=4` 的卷积状态
（conv_channels=6144，r 状态 18432、s 状态 262144/层））。cpu 与 dgpu(CUDA) 正常；igpu/npu
在 b80ec40 + OpenVINO 2026.4.1 上失败，**与量化格式无关**：

| 格式 | igpu（OpenVINO GPU.0） | npu（OpenVINO NPU） | cpu / dgpu |
|---|---|---|---|
| Q4_K_M | 失败：decode 图 Concat shape 推断 | 失败：`ZE_RESULT_ERROR_DEVICE_LOST` | 正常 |
| Q4_0 | 同上（同一节点/形状） | 同上（device lost） | 未测/预期正常 |
| Q8_0 | 同上 | 未测（同构，预期 device lost） | 未测/预期正常 |
| F16 | 同上 | 未测（同构，预期 device lost） | 未测/预期正常 |
| 对照 Qwen3-0.6B Q4_K_M/Q4_0 | **正常**（二次 eval 有概率） | **正常**（二次 eval 有概率） | 正常 |

igpu 根因（逐层证据）：prefill（单 token）成功；**第二次 infer（decode）**在
`build_conv_state` 的 `ggml_concat(conv_states_reshaped[3,6144,n_seqs], qkv_mixed^T[1,6144,1,1])`
处被 OpenVINO 拒绝：

```
While validating node 'opset1::Concat concat:Concat_1818_conv_input-0#n19':
Shape inference input shapes {[1,2,6144,3],[1,1,6144,1]}
```

即卷积状态视图在 decode 图里取到了 recurrent gather 的**全部行**（2 个 slot）而不是活跃前缀
（1 个 seq）。ggml-openvino 本有「活跃 slot 前缀」特判（`ggml-decoder.cpp` 中
`s_copy_active_slot_len` → VIEW op_case 4，及 CPY 写回检测 1340-1410 行），但该 decode 图的
VIEW 没有走到这条路，视图维度按 gather 行数展开。同日志伴随 36 条
`dynamic dim value mismatch for VIEW node 'conv_input-N (view)'`。

npu 根因不同：图能编译（decode KV window 512 约 10s），首轮执行即 **NPU 设备挂死**
（`L0 zeFenceHostSynchronize ... ZE_RESULT_ERROR_DEVICE_LOST`），Q4_K_M 与 Q4_0 相同；
Qwen3-0.6B 在 NPU 正常，所以是 Qwen3.5 GDN 图在 NPU 插件上的执行问题，不是形状/量化问题。

**llama.cpp 更新无效**：`b80ec40` 之后 master（`9a278b02`，2026-11-30）只多 10 个提交
（webgpu/cuda/hip/server/minicpm5/fp8-convert/httplib），**ggml-openvino、llama-graph、
models/qwen3next、delta-net-base 均无改动**（GitHub compare API 文件清单核对），因此重编
不会改变上述结果；本轮未改 llama 运行时。

**已尝试且无效的运行时开关**（igpu，结果相同）：
`GGML_OPENVINO_KV_SLICE=0`、`GGML_OPENVINO_ENABLE_FALLBACK=1`、
`GGML_OPENVINO_DISABLE_SHAPE_FROM_MASK=1`、`GGML_OPENVINO_STATEFUL_EXECUTION=1`、
`GGML_OPENVINO_FORCE_STATIC=1`。

**结论/推荐**：Qwen3.5-0.8B 继续用 cpu 或 dgpu(CUDA)；igpu/npu 需上游修
`ggml-decoder.cpp` 的 conv-state VIEW 活跃前缀（decode 图）与 NPU 插件对该图的执行。
替代路线（本轮未验证）：等 OpenVINO/ggml-openvino 上游修复，或用 optimum-intel 转 OpenVINO IR
（需确认其对 qwen3.5 混合 GDN 的转换支持；本机未安装 optimum/nncf）。

复现要点：`apps/backend-cpp/test/probe.cpp`（`ime_probe <model> igpu|npu 512`）；
日志开关 `GGML_OPENVINO_DIAG_GRAPH_IO=1`、`GGML_OPENVINO_DEBUG_DYNAMIC_DIMS=1`、
`GGML_OPENVINO_DEBUG_INPUT=1`。为产出 Q4_0/Q8_0/F16 变体，用 master 源码单独编译
`llama-quantize`（该工具在 MSVC 14.5x 下需把 `get_ftype` 的 double 字面量改成 float，
见 [patches/llama-quantize-msvc-float-literals.patch](../apps/backend-cpp/patches/llama-quantize-msvc-float-literals.patch)）；
转换命令 `llama-quantize --allow-requantize Q4_K_M.gguf F16.gguf F16`，再由 F16 转 Q8_0/Q4_0。

## OpenVINO 图缓存与预编译

启动器（`scripts/start-backend-hidden.vbs`、打包版 VBS）负责两件事：

1. **OpenVINO 运行库上 PATH**：按 `INTEL_OPENVINO_DIR`、部署根 `.tools/openvino*`、包内
   `backend/openvino` 的顺序定位，预置 `runtime/bin/intel64/Release` 与
   `runtime/3rdparty/tbb/bin`。没有它，exe 加载 `ggml-openvino.dll` 失败会静默退出
   （管理页切 igpu/npu 后重启失败即此原因）。
2. **持久编译缓存**：`LLM_IME_OV_CACHE`（默认 `<数据目录>/ov-cache`）导出为
   `GGML_OPENVINO_CACHE_DIR`（插件缓存）与 `GGML_OPENVINO_COMPILED_MODEL_CACHE_DIR`
   （`<cache>/models`，前端 blob + manifest）。

预编译一次（安装时已由 `install.ps1` 对 igpu/npu 各跑一次）：

```powershell
pwsh -File apps/backend-cpp/start.ps1 -Device igpu -Precompile   # 或 npu
```

`-Precompile` 设 `LLM_IME_PRECOMPILE=1`，后端加载模型、评估提示词、提交一个 token 并取一次
候选后退出，把 prefill 与 decode 的 `CompiledModel` 导出到缓存。

实测（MNN-Pocket-0.3B，ctx 512，含模型加载）：

| 设备 | 冷启动（无缓存） | 缓存命中 |
|---|---|---|
| igpu | 18.2s（WROTE prefill） | 9.2s（HIT prefill） |
| npu | 26.4s（WROTE prefill+decode） | 9.0s（HIT prefill+decode，weightless bank） |

正常启动 + 首次候选（igpu，缓存命中）：就绪 9.6s、首候选 0.26s，`nihao→你好`
`modelProb=0.927`；live 经管理页 `device=igpu`/`npu` 重启均成功（npu 下 `nihao→你好`
`modelProb=0.914`）。

**驱动/编译器更新失效**：blob manifest 校验 `ov_version`（OpenVINO buildNumber）+ 图拓扑 +
权重指纹 + 端口表；`import_model` 失败会被捕获并回退到重新编译、随后重写 blob（源码
`utils.cpp` 的 “model cache import failed” 分支）。OpenVINO 插件自身缓存（`CACHE_DIR`）
还会在插件内部按设备/驱动信息做兼容检查。因此驱动更新后第一次启动会自动 miss 并重编一次，
无需手动清缓存；旧 blob 无害，可保留。

## 能效（HWiNFO，净 J/字）

数据：`.tools/energy-hwinfo/energy-hwinfo-20261130-101126.txt` 与 `-101636`（igpu 复测）。
口径：`cpu/igpu/npu = net(CPU Package)`，`dgpu = net(CPU Package) + net(GPU Power)`；
工作负载为 candidates+commit 字符流（`-Ctx 4096`，20s；igpu 40s）。

| 设备 | chars/时间 | net W | J/char | 候选 P50/P95 (ms) | commit P50 (ms) |
|---|---|---|---|---|---|
| cpu | 772 / 20s | 46.0（pkg） | 1.19 | 15.4 / 19.6 | 15.3 |
| igpu | 932 / 40s | 0（pkg）/ 3.0（GT） | 0.00（pkg，低于 idle 噪声）/ ≈0.13（GT 口径） | 25.2 / 28.3 | 25.1 |
| npu | 288 / 20s | 7.0（pkg） | 0.49 | 43.9 / 47.2 | 43.9 |
| dgpu | 4029 / 20s | 56.0（pkg 4 + gpu 52） | 0.28 | 3.0 / 4.1 | 2.9 |

注：本机 iGPU 推理时 IA 功耗下降（CPU park）导致 package 净值被 `Max(0, …)` 截为 0，
GT 域净增 3W，故 iGPU 采用 GT 边际值；NPU 无独立瓦特传感器，按封装口径计入。

### Qwen3.5-0.8B（Q4_K_M，2026-11-30）

模型 `Qwen_Qwen3.5-0.8B-Q4_K_M.gguf`（553 MiB），build-all 单二进制，隔离实例。
数据：`.tools/energy-hwinfo/qwen0p8b-summary.json`（能效 `-Ctx 4096 -WorkSec 20`；
延迟填到 ~3114 token，`scripts/energy-hwinfo/measure-latency.ps1` + `probe-latency.mjs --external`）。

**设备兼容性（重要）**：Qwen3.5-0.8B 仅在 **cpu / dgpu(CUDA)** 上真正推理；
**igpu / npu（OpenVINO）图计算失败**（`ggml_backend_sched_graph_compute_async failed -1` /
`llama_process rc=-3`，`dynamic dim value mismatch`）。igpu 此时候选退化为纯词典（无 `modelProb`，
GT 净增仅 ~1W），其能效读数（0.009 J/字）**不是真实推理**，不予采用；npu 后端无法就绪。
0.3B（MNN-Pocket）在四设备均可用，0.8B 的 OpenVINO 路径需上游修复 Qwen3.5 图支持。

能效（净 J/字，小上下文字符流；commit new=true 重置上下文）：

| 设备 | 状态 | chars/时间 | 吞吐 | net W | J/char |
|---|---|---|---|---|---|
| cpu | OK | 3998 / 20s | 200/s | 16（pkg） | 0.080 |
| dgpu | OK | 8033 / 20s | 402/s | 28（pkg 8 + gpu 20） | 0.070 |
| igpu | 失败 | — | — | — | OpenVINO 图计算失败，词典退化 |
| npu | 失败 | — | — | — | OpenVINO 图计算失败，无法就绪 |

满上下文延迟（~3114 token，keys=jintiantianqi，n=30；commit n=15）：

| 设备 | 首载 (ms) | 候选 P50/P95 (ms) | 候选 P99/max (ms) | commit P50 (ms) |
|---|---|---|---|---|
| cpu | 4733 | 19.8 / 21.0 | 797.5（截断尖峰） | 17.5 |
| dgpu | 4708 | 20.0 / 22.3 | 111.3 | 17.6 |

正确性抽查（cpu）：nihao→你好、wangluo→网络、powershellmingling→powershell命令，均正确（混输正常）。

**vs MNN-Pocket-0.3B**（0.3B 数据见上表）：

| 设备 | 0.3B J/字 | 0.8B J/字 | 0.3B 候选 P50 | 0.8B 候选 P50 | 0.3B 吞吐 | 0.8B 吞吐 |
|---|---|---|---|---|---|---|
| cpu | 1.19 | 0.080 | 15.4 | 19.8 | 38.6/s | 200/s |
| dgpu | 0.28 | 0.070 | 3.0 | 20.0 | 201/s | 402/s |
| igpu | ≈0.13 | 失败 | 25.2 | — | — | — |
| npu | 0.49 | 失败 | 43.9 | — | — | — |

结论与口径说明：
- 0.8B 在 cpu/dgpu 的**字符流能效与吞吐显著优于 0.3B**（J/字约 1/15~1/4，吞吐 2~5×），
  但**满上下文单键延迟略高于 0.3B**（cpu 19.8 vs 15.4ms）。两者口径不同：能效 workload 在
  小上下文（每次 commit 重置），延迟在 ~3114 满上下文；0.3B 基线为先前记录 run，绝对值受
  当时 idle/占空比影响，对比看趋势而非精确倍数。
- dgpu 满上下文单 token 延迟与 cpu 相近（~20ms）：小批量选择性 logits 解码的 GPU 每次调用
  开销占主导；dgpu 的优势体现在吞吐（2× cpu）与能效，而非单键延迟。
- 精度权衡：0.8B 候选质量更高（modelProb 区分度好），代价是满上下文延迟略增；cpu/dgpu 可用，
  igpu/npu 暂不可用（OpenVINO 图支持缺口）。

## 打包与启动

- 开发：`apps/backend-cpp/build.ps1 -Variant <openvino|cuda|all>`、`start.ps1 -Device ...`
- 打包：`apps/packaging/build-full-package.ps1 -StageOnly`（布局验证）/ 默认生成 7z；
  `backend/` 含 exe、llama/ggml/OpenVINO/CUDA DLL、`assets/`、`web/`、`model/`、`openvino/`。
- 启动：`scripts/start-backend-hidden.vbs`（仓库）与 `apps/packaging/start-backend-hidden.vbs`
  （打包）默认启动 C++；`LLM_IME_BACKEND=node` 仅保留作 parity 基线。