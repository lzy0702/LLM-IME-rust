# llm-ime

基于本地 GGUF 大语言模型的中文拼音输入法引擎，提供 Web Dashboard 用于打字练习、输入统计和引擎管理。

![llm-ime 截图](docs/screenshot.webp)

## 项目背景

> ⚠️ **实验性项目**：目前以 **Web Dashboard** 与**原生 Windows TSF 前端**两条路径验证真实输入法场景下的候选同步、上下文管理和会话隔离。

本项目受到 [lime](https://github.com/xushengfeng/lime) 的启发，探索一种新的输入法思路：**利用本地大语言模型的语言理解能力来驱动候选词排序**，而非依赖传统的 N-gram 统计词库。

### 核心思路

传统输入法的候选词来自预先统计的词频库，缺乏真正的语境理解。LLM 则天生具备这种能力——它在预测下一个词时，会综合考虑前文语境、语义连贯性和常用表达习惯。

llm-ime 把这两者结合：用户输入拼音，引擎以此为约束，让 LLM 在符合拼音的候选词中按当前语境打分排序，再呈现给用户选择。结果是，即使只用一个 ~350 MB 的量化小模型（Qwen3-0.6B-IQ4_XS），候选词的上下文相关性也能明显优于纯词频方案，且完全本地运行，无隐私风险。

### 当前阶段

验证载体有两个：**Web Dashboard**（在浏览器里打字，实时看到候选词、输入统计和引擎状态）用于快速验证引擎逻辑的正确性与响应速度；**原生 Windows TSF 前端**（`apps/ime`，LlmIme.dll）用于验证真实输入法接入。

## 项目结构

pnpm monorepo：`apps/backend-cpp` 是实际运行的后端（独立 CMake 构建），`apps/web` + `packages/ui` 是管理页前端，`apps/ime` 是原生 Windows TSF 前端：

```
llm-ime/
├── apps/
│   ├── backend-cpp/  C++ 后端（llama.cpp + OpenVINO/CUDA，内嵌 HTTP 管理 API）
│   ├── server/       管理页的 API 类型定义 + C++ 后端读取的共享数据资产（assets/）
│   ├── web/          Dashboard 前端（React + Vite + TanStack Router）
│   └── ime/          原生 Windows TSF 前端（C++ / CMake，M8 发布收尾）
├── scripts/      构建、打包、模型下载、能效测量等辅助脚本
└── packages/
    └── ui/       共享 shadcn/ui 组件库
```

## 技术栈

| 层 | 技术 |
|---|---|
| 运行时 | Node.js ≥ 20（仅用于构建/打包脚本与管理页前端），pwsh 7（后端构建与启动） |
| 后端 | C++（llama.cpp + OpenVINO / CUDA，`apps/backend-cpp`） |
| LLM 推理 | llama.cpp（GGUF 本地模型，CPU / iGPU / NPU / dGPU） |
| 前端框架 | React 19 + Vite |
| 路由 | TanStack Router |
| UI | Tailwind CSS v4 + shadcn/ui |
| 主题 | next-themes（dark / light 切换） |
| API 调用 | 手写 `fetch` 客户端 + TypeScript 类型契约（`apps/web/src/lib/api-types.ts`） |

## 路线图：Rust 重写

本项目的长期方向是**完全用 Rust 重写原生组件**（仓库名 `LLM-IME-rust` 即由此而来）：

- **TSF 前端（`apps/ime`）→ Rust + [windows-rs](https://github.com/microsoft/windows-rs)**：输入法 DLL 会被注入到几乎所有桌面进程，对内存安全与崩溃面要求极高；windows-rs 已提供完整的 TSF/COM API 绑定。
- **推理后端（`apps/backend-cpp`）→ Rust**：候选流水线、词典/用户词库、IPC 与 HTTP API 契约保持不变，推理层经 llama.cpp 绑定（或等价 Rust 推理栈）接入；Web 管理页与词库资产直接复用。
- **保持不动**：Web 管理页（React/TypeScript）、词库与拼音/简繁数据资产、词库生成与打包脚本链。

动机是把原生层统一为一门内存安全语言、简化构建工具链（cargo），并降低长期维护 C++ 双组件的成本。当前 0.9.x 发布仍是 C++/TS 实现，Rust 化处于规划阶段，进展见 [docs/roadmap.md](docs/roadmap.md)。

## 架构设计

### 单进程服务

LLM 推理引擎与 HTTP 管理 API 在同一个 C++ 进程（`llm_ime_backend.exe`）中运行，无需另设算法守护进程。原生 Windows 前端通过 `\\.\pipe\llm_ime` 命名管道调用同一引擎，管理页通过内嵌的 HTTP 服务访问同一后端。

### 管理页类型共享

管理页的 API 契约是 `apps/web/src/lib/api-types.ts` 里的手写类型，客户端是 `apps/web/src/lib/api.ts` 的薄 `fetch` 封装（统一 JSON 解析与 `{ error }` 提取）。响应由 C++ 后端的 `apps/backend-cpp/src/http_api.cpp` 提供；改字段时两处要在同一次改动里同步。

### 异步候选词（防卡顿）

按键时立即更新输入显示（同步），候选词请求经 150ms 防抖后异步发出。快速连击时只触发最后一次请求，旧响应被丢弃，打字过程完全不阻塞。

### 模糊拼音

内置声母/韵母模糊匹配（z↔zh、c↔ch、s↔sh、an↔ang、en↔eng 等），提高容错性。

### 拼音切分

全拼按**最少音节数**动态规划切分（[pinyin.cpp](apps/backend-cpp/src/pinyin.cpp)）：在合法音节表上求音节数最少的路径，同音节数时先看末尾是否还有没打完的半个音节（完整覆盖优先），再按 `ms_dict.tsv` 里相邻两音节的成词词频（`syllablePairScore`）定序，最后按「靠前音节尽量长」兜底。这样 `rengongzhineng` 切成 `ren gong zhi neng`（旧的最长匹配会切成 `reng o niang guang zhi neng`），`fangan` 取「方案」而不是「反感」；`xian` 仍是单音节、`xi'an` 才切成 `xi an`。双拼按键位切分，仍走旧的逐段匹配；全拼遇到非拼音字符时也回退到旧逻辑。

### 中英文混合输入

输入串里同时有英文与拼音时（`powershellmingling`），后端先做边界判定
（[mixed_input.cpp](apps/backend-cpp/src/mixed_input.cpp)），再把英文段原样保留、
中文段交给原来的候选管线拼接（`powershell命令`）。

- 整串能切成**完整拼音音节**（不含简拼/半拼）→ 纯拼音，走原逻辑，行为不变。
- 否则用 DP 在「完整拼音音节」与「英文 literal」之间找最优路径：拼音按字母高分
  （1.0/字母，相邻音节能成词再加词频分）、英文按词表给分（整词 +3.0、半途前缀
  +0.3、未知碎片 -1.2）、每跨一次中英边界扣 1.5；英文段首字母若能补全前一个拼音
  音节再扣 2.0。边界罚分是必需的：没有它，`po+we+rshell` 会拼过整词 `powershell`。
  非末尾的已知英文词允许 3 字母（`gpu`/`api`/`npm`），未知碎片仍要 4 字母——这条规则
  修复了 `renleigpushejidejixianbuzainvidia` 被切成 `人了igpu…` 的长串回归。
- 英文段不转拼音，直接透传；候选提供「混合整句 / 英文前缀 / 整串英文 / 纯中文回退」，
  保持「句 > 词 > 字」的顺序。
- 英文词表 [en_words.txt](apps/server/assets/dict/en_words.txt)（Google 常见 10k +
  开发常用词补充）。**默认拼音优先**：`women`、`name`、`cache`、`api` 这类本身是完整拼音的
  英文词默认按中文解释，只在候选末尾补一条英文原串；**上文以英文结尾时**（`hello ` 后的
  `women`、`clear the ` 后的 `cache`）英文原串会被提到首选，中文解释紧随其后。判定只用
  上文尾部特征 + 模型已有的 next-token 分布做否决票，不增加模型前向、按（输入+上文）缓存
  （见 [generation-pipeline.md](docs/generation-pipeline.md)「中英边界：上下文消歧」）。
- 限制：双拼下关闭混合判定；`'` 隔音符不参与混合；英文一律小写（前端只收小写字母）；英文 + 简拼（`powershellml`）不支持；不在词表里、又包含可切拼音
  片段的未知英文词可能被拆碎；混合串内部的歧义段（`apipowershell` 的 `api`）暂不重切。
  详见 [generation-pipeline.md](docs/generation-pipeline.md)。

### 动态用户词库

真实的新选词提交会自动学习为用户词（排除会话恢复、增量更新、空白/句读、单字，且只学 2–8 个字的词，整句不学），记录文本与选择次数并原子持久化到 JSON（默认 `%LOCALAPPDATA%\llm-ime\user-words.json`）。提交请求可带 `learn: false` 只推进上下文、不写词库（测试脚本用，避免测试句污染真实用户词）。选择次数用于候选概率的对数加权并封顶，重复选择提升排名但不无限压制模型概率。用户词在不同 IME/Web 会话间共享；重置会话只清模型上下文，不清词库。`preload_word.txt` 仍作为初始种子。`/api/learntext` 只学习上下文，不新增用户词。

### 静态词库（微软拼音）

整句分词与候选补充用的静态词库来自**微软拼音词库**：

- `scripts/extract-ms-dict.mjs` 解析 `%APPDATA%\Microsoft\InputMethod\Chs\ChsPinyinUDL.dat`（用户词典，定长 60 字节记录）与 `ChsPinyinIH.dat`（输入历史，变长记录），提取用户词到 `apps/server/assets/dict/ms_words.txt`。
- `scripts/extract-ms-lex.mjs` 解析 `C:\Windows\InputMethod\CHS` 下的系统词库：`ChsWubiNew.lex`（imscwubi 格式，约 52 万通用词，主力来源）、`ChsPinyinAP.lex`（mschxudp 格式）、`ChsPinyinDM01..49.lex` 与 `ChsPinyinHAP.lex`（IMDX 格式，49 个专业词典），提取到 `apps/server/assets/dict/ms_lex_words.txt`。
- `scripts/gen-dict.mjs` 合并上述词表（用户词优先），用 pinyin-pro 注音（统一 v 约定，ü→v）生成规范词库 **`apps/server/assets/dict/ms_dict.tsv`**，三列：`词 <TAB> 拼音（空格分隔音节）<TAB> 语料词频`。语料词频来自 **`apps/server/assets/dict/word_freq.tsv`**（webdict 网络语料计数为主，jieba 词频按语料规模补齐；缺词的写 0）。**该 TSV 不入库**（派生自微软拼音词库数据，版权不随本项目授权），需在本机生成。
- **为什么要真实词频**：只靠“字频”分不开同音词——「反野」的词中字频和曾压过「翻页」、「时线」压过「实现」。现在整句 DP 用 unigram 代价 `-log10(1 + 词频)` 加每词一个惩罚项（`WORD_PENALTY`，见 `apps/backend-cpp/src/dict.cpp`），既让常用词胜出，又不会把常用词过度拆成单字；没有语料词频的词典词（专业词、命名实体）按伪词频 `UNKNOWN_FREQ` 处理。
- **词库文件（`ms_words.txt`、`ms_lex_words.txt`、`ms_dict.tsv`）不随仓库分发**：它们派生自微软拼音的词库数据。克隆后请在 Windows 本机依次运行 `node scripts/extract-ms-dict.mjs`、`node scripts/extract-ms-lex.mjs`、`node scripts/gen-dict.mjs` 生成（前两个脚本读取本机微软拼音词库文件）。构建、测试与打包前必须先生成词库，否则后端无法加载静态词库，打包脚本也会拒绝出包。

### 候选排序（句 → 词 → 字）

候选按覆盖范围分层：**整句**（覆盖全部输入拼音）→ **多字词** → **单字**，层内按分数排序。

- 整句层：**词典 DP 整句排在模型整句之前**。0.3B 小模型的整句排序并不可靠（`fanye` 会编出「凡夜」「饭也」），词典整句用词频统计反而更稳；模型整句保留为第 2 名备选。
- 多字词层：先放词典里能匹配输入前缀的词（按词频排序，如 `fanye` → 翻页/范晔/反野），再放模型按拼音过滤出的词候选。
- 单字层：**字音字典全量枚举**（`assets/pinyin/8105.dict.yaml` + `41448.dict.yaml`，4 万余字）。读音包含该音节的所有字都出，多音字只要任一读音匹配就收；模型词表里的字与字库字合并去重。排序用 `ms_dict.tsv` 的单字语料字频：通用规范汉字表（8105）的字在前、大字表独有的生僻字/异体字在后。完整单音节输入不截断（`ce` 共 50 个字，翻页可见 㥽/㨲/㩍/䇲 等生僻字）；半拼/多音节输入里单字只是首个音节的兜底，取最常用的 24 个（半拼有几十种音节解释时每种 8 个）。
- 同名单词会去重（同一个「翻页」只保留分数最高的那条，来自词典整句而非词典词）。
- 词典 DP 见 `apps/backend-cpp/src/dict.cpp`：`segmentSentenceK` 用 unigram 代价求最优切分，`lookupWords` 取前缀词候选；单字倒排索引见 `apps/backend-cpp/src/char_index.cpp`。

## 前端页面

| 路由 | 页面 | 说明 |
|------|------|------|
| `/` | 写字板 | 打字练习，实时候选词，选词提交 |
| `/statistics` | 统计 | 输入速度、按键间隔等输入统计数据 |
| `/context` | 上下文 | 当前活跃输入会话的上下文与用户词列表，每 1.5 秒自动刷新（`GET /api/context`） |
| `/admin` | 管理 | 引擎状态（就绪时间、词条数、上下文量等）与输入法设置（硬开关、每页候选数、翻页键、候选字号） |

## API 端点

服务默认从 `http://127.0.0.1:40001` 开始监听（起始端口须在 40001–65535 内，可通过 `PORT` / `LLM_IME_PORT` 和 `HOST` / `LLM_IME_HOST` 修改）。端口以独占方式绑定（Windows `SO_EXCLUSIVEADDRUSE`），两个后端不会同时监听同一端口；端口被占用或属系统保留时，在该范围内自动向后选择可用端口。真实监听成功、且命名管道也已创建后，才把实际地址原子写入本机端口发现文件（默认 `%LOCALAPPDATA%\llm-ime\runtime\server.json`，含 URL/端口/PID/实例标识），并由 `/api/status` 报告实际端口与 `pid`/`instanceId`。TSF 前端与 Vite 开发代理读取该发现文件跟随实际端口，正常退出时只清理本实例的发现文件。

| 方法 | 路径 | 说明 |
|------|------|------|
| `GET` | `/api/status` | 引擎状态（就绪时间、词条数等） |
| `GET` | `/api/settings` | 读取输入法设置（硬开关、候选页数、翻页键、候选字号、标点风格、字符集、推理设备） |
| `POST` | `/api/settings` | 更新输入法设置（局部字段），持久化到设置文件并立即对引擎生效 |
| `POST` | `/api/candidates` | 获取拼音候选词（`{ keys: string }`） |
| `POST` | `/api/commit` | 提交选词（`{ text, new?, update?, learn? }`；`learn: false` 不学用户词） |
| `GET` | `/api/userdata` | 用户词（文本 + 选择次数）与 web-default 会话的上下文 Token |
| `GET` | `/api/context` | 当前**活跃输入会话**的上下文与用户词（上下文页轮询用） |
| `GET` | `/api/inputlog` | 输入统计快照 |
| `POST` | `/api/learntext` | 把文本送入模型上下文（学习语境，不新增用户词；`{ text: string }`） |
| `POST` | `/api/ime/session` | 创建 / 续用输入法会话（`{ sessionId? }`） |
| `POST` | `/api/ime/candidates` | 按会话获取候选词（`{ sessionId, keys }`） |
| `POST` | `/api/ime/commit` | 按会话提交文本（`{ sessionId, text, new?, update? }`） |
| `POST` | `/api/ime/reset` | 重置输入法会话上下文（`{ sessionId }`） |
| `GET` | `/api/ime/health` | IME 会话管理健康状态 |

## 快速开始

### 前置条件

- pnpm ≥ 9（Node.js ≥ 20，用于构建管理页前端与打包脚本）
- 后端构建另需 Visual Studio 2022/2026（C++ 工具链）、CMake、Ninja，以及 `.tools/` 下的 OpenVINO（iGPU/NPU）或 CUDA Toolkit（dGPU）
- 一个 GGUF 格式的语言模型文件（默认使用 MNN-Pocket-0.3B-Instruct-Q4_1）

### 安装依赖

在 `llm-ime/` 根目录运行：

```bash
pnpm install
```

### 下载模型

建议将模型仓库放在与本项目同级的目录下：

```
<父目录>/
├── llm-ime/               ← 本仓库
└── Qwen3-0.6B-GGUF/
    └── Qwen3-0.6B-IQ4_XS.gguf
```

推荐直接运行仓库内置脚本，只下载本项目需要的单个模型文件（约 350 MB）：

```bash
pnpm run model:download
```

该命令会直接从 ModelScope 仓库 `https://www.modelscope.cn/unsloth/Qwen3-0.6B-GGUF.git` 下载 `Qwen3-0.6B-IQ4_XS.gguf`，并保存到与本仓库同级的 `Qwen3-0.6B-GGUF/` 目录中，不会下载完整的 20+ GB 模型仓库。

如需自定义保存路径：

```bash
pnpm run model:download -- /path/to/Qwen3-0.6B-IQ4_XS.gguf
```

如不想使用脚本，也可以直接下载单文件：

```bash
curl -L "https://www.modelscope.cn/api/v1/models/unsloth/Qwen3-0.6B-GGUF/repo?Revision=master&FilePath=Qwen3-0.6B-IQ4_XS.gguf" -o Qwen3-0.6B-IQ4_XS.gguf
```

### 配置模型路径

默认从与本仓库同级的 `Qwen3-0.6B-GGUF/` 目录中加载模型，如需使用其他路径，在仓库根目录创建 `.env` 文件（复制 `.env.example` 修改即可）：

```bash
cp .env.example .env
```

`.env` 示例内容：

```env
LLM_IME_MODEL_PATH=D:\models\Qwen3-0.6B-IQ4_XS.gguf
LLM_IME_SHARED_SECRET=change-me
```

`.env` 文件已加入 `.gitignore`，不会被提交。也可以直接设置系统环境变量（优先级高于 `.env`）：

```bash
# Windows
set LLM_IME_MODEL_PATH=D:\models\your-model.gguf

# macOS / Linux
export LLM_IME_MODEL_PATH=/path/to/your-model.gguf
```

### 原生 Windows 前端（M8 发布收尾）

独立 TSF 前端的架构与路线图见 [docs/ime-frontend.md](docs/ime-frontend.md)，源码和安装说明位于 [apps/ime](apps/ime/README.md)。M0–M8 功能开发已完成：独立注册、composition、候选窗、LIM1/MessagePack、partial、翻页/标点、Windows 设置/语言栏、UILess/UIA、会话隔离、ACL 工具、诊断、竖排、版本化分发与升级回滚。x64 构建及 10 项隔离 CTest 通过；真实 UWP、低完整性 ACL、Narrator、触控、正式签名、其他架构和真实模型长跑仍需按 [验证清单](docs/ime-verification.md) 实机验收，脚本不会切换默认输入法。

```bash
# VS2022 + MSBuild 构建 x64 DLL，并运行无 GUI 的 COM/隔离管道测试
pnpm run ime:build
```

### 候选页数、翻页键、候选字号与标点风格

这些选项都由**原生 TSF 前端**（`apps/ime`，LlmIme.dll）在取设置快照时直接消费，改完保存即生效。

- **每页 9 个候选**：`pageSize`（1–9），候选窗按此分页显示；引擎对 `shi` 这类输入会返回上百个候选，翻页由前端负责。
- **翻页键开关**：默认开启「逗号/句号」「减号/等号」「PageUp/PageDown」，默认关闭「方括号」（避免与标点输入冲突）。四组可在管理页 `/admin` 的“候选与显示”里分别开关，前端按键位判定翻页。
- **候选字号**：`fontSize`（8–32，默认 14），前端按字号算行高、序号与注释并用同一缩放。
- **硬开关（模糊拼音、简拼、自动纠错、双拼）**：保存在后端设置里，由引擎消费——模糊拼音走同音变体，简拼接受首字母缩写（`bj` → 北京，关闭后只收全拼/双拼与末尾未打完的音节），自动纠错对拼不出来的输入做保守纠错（`jign` → jing、`zhogguo` → 中国，候选排在正确拼音之后）。设置持久化到 `%LOCALAPPDATA%\llm-ime\settings.json`（随 `LLM_IME_DATA_DIR` 变化）。
- **简繁转换**：三态开关（关闭 / 简体 / 繁体），默认**简体**（对齐微软拼音）。引擎对**所有候选**（整句/词/单字）统一转换：简体用 `t2s`（繁体、异体字转简），繁体用 `s2t`（转台湾正体），关闭则原样输出。转换在分层排序之后进行，转换后同词去重并保留排序最前（层内分数最高）的一条，因此「句 > 词 > 字」的层次不变；例如 `ce` 的 50 个单字候选在简体模式下会合并 `测/測`、`册/冊` 等重复项。切换经 `/api/settings` 立即生效。

### 标点输入：全角 / 半角 / 自动

- **标点直接上屏，不占候选列表**：`，。？！；：、，、「」`…等中文标点按对应键直接上屏（引号成对交替），数字键只用来选候选。标点表由前端持有。
- **标点风格**：管理页“输入选项 → 标点风格”三态（全角 / 半角 / 自动），默认**全角**（中英混排一律全角标点；数字之间的 `.` 仍是半角小数点，`3.14` 直接可用）。半角 = 全部 ASCII，适合写代码；自动 = 上文以英文/数字结尾时半角，否则全角。切换经 `/api/settings` 立即生效。
- 把提交文本里的所有 ASCII 统一转全角（librime `full_shape` 的做法）行不通：`powershell` 会变成 `ｐｏｗｅｒｓｈｅｌｌ`，中英混排无法接受。细节与取舍见 [docs/punctuation.md](docs/punctuation.md)。

## 开发模式

管理页前端用 Vite dev server，后端始终是 C++ 的 `llm_ime_backend.exe`：

```bash
# 终端 1：构建并启动 C++ 后端（-Background 独立进程，日志见 .local/）
pwsh -File apps/backend-cpp/build.ps1 -Variant all
pwsh -File apps/backend-cpp/start.ps1 -Device igpu -Background

# 终端 2：前端（Vite dev server，/api 代理到端口发现文件里的实际后端端口）
pnpm run web:dev
```

| 地址 | 说明 |
|------|------|
| `http://127.0.0.1:5173` | Vite 开发前端（`/api` 代理到端口发现文件/配置的实际后端端口） |
| `http://127.0.0.1:40001` | 后端 API（默认起始端口，占用时自动向后选择） |

## 生产部署

后端是 C++ 单进程（`apps/backend-cpp`），同时提供命名管道、HTTP API 与管理页静态文件；
管理页静态文件的默认位置是 `apps/web/dist`，可用 `LLM_IME_WEB_DIST` 指向别处。

```bash
# 1. 构建管理页前端
pnpm run web:build

# 2. 构建并启动后端（四设备单二进制：cpu / igpu / npu / dgpu）
pwsh -File apps/backend-cpp/build.ps1 -Variant all
pwsh -File apps/backend-cpp/start.ps1 -Device auto -Background
```

Intel NPU 部署同样走 C++ 后端，用设备参数选择：`-Device npu`。NPU 必须显式成功，
不会静默回退 CPU/GPU；OpenVINO 编译缓存由 `start.ps1` 设置（`LLM_IME_OV_CACHE`）。

服务启动后，实际监听地址（默认 `http://127.0.0.1:40001`）同时提供 API 和前端页面，并写入端口发现文件。

### C++ 后端（apps/backend-cpp）

仓库的唯一运行后端是 C++ 实现（llama.cpp + OpenVINO/CUDA，直连同一命名管道协议，并内嵌 HTTP 管理页）：

```powershell
pwsh -File apps/backend-cpp/build.ps1 -Variant openvino      # 或 cuda / all（四设备单二进制）
pwsh -File apps/backend-cpp/start.ps1 -Device igpu -Background   # cpu|igpu|npu|dgpu|cuda|auto
```

在 `backend-launch.env` 里写 `LLM_IME_BACKEND=cpp`（配合 `LLM_IME_DEVICE=…`）即可让
TSF 前端启动 C++ 后端（`scripts/start-backend-hidden.vbs` 与打包脚本默认即此路径）。
候选核心、字符集转换（OpenCC 等价表）、同音词门控、整句补全、中英混输（英文 literal + 拼音段
边界 DP）、双拼（自然码）、多会话 KV 快照、用户词学习（含系统提示词注入）与设置持久化均已实现。
`apps/server` 现在只保留 C++ 后端读取的**共享数据资产**（`assets/`），不再包含任何推理实现，
也不参与管理页的类型推导。

## 配置参考

支持通过仓库根目录的 `.env` 文件或系统环境变量进行配置（系统环境变量优先级更高）：

| 变量 | 默认值 | 说明 |
|------|--------|------|
| `LLM_IME_MODEL_PATH` | 见上方默认路径 | GGUF 模型文件的绝对路径 |
| `LLM_IME_BACKEND` | `cpp` | 后端实现：`cpp` = C++ 后端（唯一运行后端，[docs/backend-cpp.md](docs/backend-cpp.md)）。旧值 `npu`/`igpu` 等会被当作设备名映射到 C++ 的 `LLM_IME_DEVICE` |
| `LLM_IME_DEVICE` | 空（auto） | 设备：`cpu` / `igpu` / `npu` / `dgpu`（`cuda` 同义）。auto 取 iGPU |
| `LLM_IME_CPP_ROOT` | `<repo>/apps/backend-cpp` | C++ 后端目录（`/api/devices` 用它发现 cpp 设备） |
| `LLM_IME_OV_CACHE` | `<数据目录>/ov-cache` | OpenVINO 编译图缓存目录（预编译/重启复用；见 [docs/backend-cpp.md](docs/backend-cpp.md)） |
| `LLM_IME_CONTEXT_SIZE` | `512` | 模型上下文上限（token，不小于 128） |
| `PORT` / `LLM_IME_PORT` | `40001` | 服务监听起始端口（40001–65535，占用时自动向后选择） |
| `HOST` / `LLM_IME_HOST` | `127.0.0.1` | 服务监听地址，建议保持本机回环地址；非 IPv4 loopback/localhost 的值（含 IPv6 `::1`）会被强制改绑 `127.0.0.1` 并打 stderr 提示，管理 API 仅本机可达 |
| `LLM_IME_SHARED_SECRET` | 空 | `/api/ime/*` 的可选 Bearer 密钥 |
| `LLM_IME_SESSION_TTL_MS` | `900000` | IME 会话闲置过期时间（毫秒） |
| `LLM_IME_DATA_DIR` | `%LOCALAPPDATA%\llm-ime` | 运行数据目录（端口发现文件、动态用户词库、输入法设置） |
| `LLM_IME_WAIT_PID` | 空 | 重启交接（由 `/api/backend/restart` 自动设置）：新后端等该 pid（旧后端）退出（最多 20s）后再绑定端口、创建管道 |
| `LLM_IME_DYNAMIC_WORDS_PATH` | `<数据目录>/user-words.json` | 动态用户词库 JSON 路径 |
| `LLM_IME_PAGE_SIZE` | `9` | 每页候选数（1–9）；仅作为初始默认值，管理页保存后以持久化设置优先 |
| `LLM_IME_FONT_SIZE` | `14` | 候选区字号（8–32）；仅作为初始默认值，管理页保存后以持久化设置优先 |
| `LLM_IME_CHARSET` | `simplified` | 候选字符集：`off` / `simplified` / `traditional`；仅作为初始默认值，管理页保存后以持久化设置优先 |
| `LLM_IME_PAGE_KEYS` | `commaPeriod,minusEqual,pageUpDown` | 启用的翻页键分组（逗号/句号、减号/等号、`brackets`、`pageUpDown`），逗号分隔；仅作为初始默认值，管理页保存后以持久化设置优先 |
| `GGML_OPENVINO_CACHE_DIR` | `<数据目录>/ov-cache` | OpenVINO 图编译缓存目录（由 `apps/backend-cpp/start.ps1` 设置，`LLM_IME_OV_CACHE` 可覆盖） |

## 开发说明

### TypeScript 检查

```bash
# 检查管理页的类型定义与前端
pnpm run typecheck

# 构建前端（含类型检查）
pnpm run web:build
```

### 添加新的 API 端点

1. 在 `apps/web/src/lib/api-types.ts` 中添加响应类型
2. 在 `apps/web/src/lib/api-types.ts` 中补上对应的请求/响应类型
3. 在 `apps/backend-cpp/src/http_api.cpp` 中实现真实路由
4. 前端 `apps/web/src/lib/api.ts` 中类型自动同步，只需添加调用方法

## 贡献 & 交流

欢迎一起改进这个项目！

### 🐛 报告问题

使用中遇到 Bug 或有功能建议？请[提交 Issue](https://github.com/lzy0702/LLM-IME-rust/issues/new)，描述清楚复现步骤和环境信息，我会尽快跟进。

### 🔧 提交代码

1. Fork 本仓库
2. 创建你的功能分支：`git checkout -b feat/your-feature`
3. 提交改动：`git commit -m 'feat: add some feature'`
4. 推送分支：`git push origin feat/your-feature`
5. 发起 Pull Request，描述你做了什么以及为什么

> 提交前请确保 `pnpm run web:build` 和 `tsc --noEmit` 通过。

### 📚 第三方数据资产

仓库内置的数据资产来自以下开源项目（各自许可证约束）：

- `apps/server/assets/pinyin/8105.dict.yaml`、`41448.dict.yaml`：[雾凇拼音 rime-ice](https://github.com/iDvel/rime-ice)（CC BY 4.0）字音表。
- `apps/server/assets/charset/t2s.tsv`、`s2t.tsv`：由 [OpenCC](https://github.com/BYVoid/OpenCC)（Apache-2.0）数据经 `scripts/gen-charset-map.mjs` 生成。
- `apps/server/assets/dict/word_freq.tsv`：词频来自 [webdict](https://github.com/ling0322/webdict)（CC BY-SA 3.0，源自 CC-CEDICT）与 [jieba](https://github.com/fxsjy/jieba)（MIT）。
- `apps/server/assets/dict/en_words.txt`：英文词表源自 google-10000-english / Peter Norvig count_1w（无显式许可证，见文件头注释），外加项目自策划的技术词补充。

微软拼音派生的词库文件（`ms_words.txt`、`ms_lex_words.txt`、`ms_dict.tsv`）不随仓库分发，见上文「静态词库（微软拼音）」。

### 💬 交流讨论

有想法、问题或者只是想聊聊？欢迎通过以下方式联系：

- **GitHub Discussions**：[发起讨论](https://github.com/lzy0702/LLM-IME-rust/discussions)
- **GitHub**：[@Deali-Axy](https://github.com/Deali-Axy)

### ⭐ 支持项目

如果这个项目对你有帮助，欢迎点个 Star，这是对我最大的鼓励 🙏

---

由 **[曦远 (DealiAxy)](https://github.com/Deali-Axy)** 用 ❤️ 构建

