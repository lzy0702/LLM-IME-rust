# llm-ime

基于本地 GGUF 大语言模型的中文拼音输入法引擎，已完成全量 **Rust** 重写（原生 Windows TSF 前端 + Rust 推理后端 + 纯 `LIM2` 二进制协议 + Mode D 前缀树重排 + 多槽焦点上下文），并提供 Web Dashboard 用于打字练习、输入统计与引擎管理。

![llm-ime 截图](docs/screenshot.webp)

## 项目背景

本项目受到 [lime](https://github.com/xushengfeng/lime) 的启发，探索一种新的输入法思路：**利用本地大语言模型的语言理解能力来驱动候选词排序**，而非依赖传统的 N-gram 统计词库。

### 核心思路

传统输入法的候选词来自预先统计的词频库，缺乏真正的语境理解。llm-ime 把拼音约束与本地 LLM 结合：用户输入拼音，引擎先用词典与字音表给出候选集合，再由本地 GGUF 模型结合上文语境进行概率打分与 **Mode D 前缀树重排**，完全本地运行、无隐私外泄风险。

### 当前架构与状态

- **全 Rust 重写已完成并切流（`main`）**：Windows 原生 TSF 前端（`apps/ime-rs` → `LlmIme.dll`）与 Rust 后端（`apps/backend-rs` → `llm_ime_backend.exe`）已统一到纯 `LIM2` + `postcard` 全双工二进制管道协议（原临时 `legacy-cpp-wire` / `legacy-cpp-backend` 兼容层已物理移除）。
- **推理后端（Option A）**：基于 `llama.cpp` 封装，支持 `CPU`、`Vulkan`（iGPU / 通用 GPU）、`CUDA`（NVIDIA dGPU）；`NPU` 暂不支持。
- **多槽焦点上下文与 Mode D**：统一 KV 池支持 `contextSlots`（`1–8`，默认 `4`）与 `contextSize`（`1024–8192`，默认 `4096`），均已在 Web 管理页 `/admin` 开放编辑（重启后端生效）。
- **旧 C++ 基线保留对照**：`apps/ime` 与 `apps/backend-cpp` 原样保留在仓库中作为行为对照参考，不再作为默认构建/发布目标。
- **Apple Silicon macOS 版（`feat/macos-arm64` 分支）**：已实现原生 `InputMethodKit` 前端 + Metal GPU（`DL=OFF` 内嵌着色器）+ UDS `LIM2` + 零 TCC 权限多槽焦点上下文，`macos-15` CI 门禁与产包已通过，待真实 Mac 冒烟测试后合入 `main`。

## 项目结构

根级 Cargo Workspace + pnpm Monorepo：

```text
LLM-IME-rust/
├── crates/
│   ├── llm-ime-proto/     纯安全 Rust：LIM2 + postcard 协议、设置/发现契约、模型目录
│   ├── llm-ime-fe-core/   纯安全 Rust：UTF-8 按键状态机、符号/u/v 特殊输入、候选排版
│   ├── llm-ime-win/       Windows TSF/COM 服务、D2D/DWrite 候选窗、UIA、全双工 LIM2 管道
│   ├── llm-ime-mac/       macOS InputMethodKit C-ABI 桥接、按键映射、启动器与 UDS LIM2 客户端
│   ├── llm-ime-be-core/   拼音/混输/双拼 DP、词典与单字索引、用户词库 v2、Mode D 重排
│   └── llm-ime-llama/     llama.cpp 最小 C FFI 封装与两阶段设备初始化（Option A / Metal）
├── apps/
│   ├── ime-rs/            Windows TSF DLL 薄壳（cdylib，仅导出 4 个 COM 入口）
│   ├── ime-mac/           macOS Apple Silicon 原生 InputMethodKit 前端（Swift + Rust）
│   ├── backend-rs/        Rust 后端（纯 LIM2 管道 + 内嵌 Axum HTTP 管理 API + 静态页）
│   ├── web/               Web Dashboard（React 19 + Vite + TanStack Router）
│   ├── server/assets/     共享运行时数据资产（dict / pinyin / charset）
│   ├── packaging/         Windows 便携版安装/卸载脚本与说明
│   ├── ime/               旧 C++ TSF 前端（只读对照保留）
│   └── backend-cpp/       旧 C++ 后端（只读对照保留）
├── packages/
│   └── ui/                共享 shadcn/ui 组件库
├── scripts/
│   ├── build-*.ps1        Rust 前端/llama.cpp/后端/发布矩阵构建脚本（纯 ASCII）
│   ├── mac/               macOS Metal llama.cpp 构建、LlmIme.app 打包与安装/卸载脚本
│   ├── bench/             三层零侵入端到端延迟与能耗基准套件
│   └── *.mjs              词库生成、模型下载与测试工具
└── docs/                  架构设计、路线图、部署与评测文档
```

## 技术栈

| 层 | 技术 |
|---|---|
| 原生前端（Windows） | Rust（edition 2024）+ `windows-rs` 0.101（TSF/COM、Direct2D/DirectWrite、UIA） |
| 推理后端 | Rust + `tokio` + `axum` 0.8（单进程承载 `LIM2` 管道、HTTP API 与静态管理页） |
| LLM 推理 | `llama.cpp`（GGUF 本地模型，Option A：CPU / Vulkan iGPU / CUDA dGPU；macOS 分支支持 Metal） |
| IPC 协议 | 全双工纯 `LIM2` + `postcard` v1（带内 `CancelGeneration`、`SettingsChanged` 推送） |
| Web 管理页 | React 19 + Vite + TanStack Router + Tailwind CSS v4 + shadcn/ui |
| 构建工具 | Cargo、pnpm ≥ 9（Node.js ≥ 20）、pwsh 7、CMake + Ninja + VS 2022/2026 MSVC |

## 核心设计与能力

### 单进程 Rust 后端

LLM 推理引擎、多槽 KV 池、纯 `LIM2` 命名管道（默认 `\\.\pipe\llm_ime_s0`）与内嵌 Axum HTTP 管理 API 运行在同一个 `llm_ime_backend.exe` 进程内：

- **安全守卫**：HTTP 层内置 5 阶段回环 / `Host` / `Origin` / Bearer 守卫；管道层强制 ACL 隔离与对端校验。
- **独占端口与发现**：默认从 `http://127.0.0.1:40001` 起以 `SO_EXCLUSIVEADDRUSE` 独占绑定（占用时自动向后顺延），HTTP 与管道均就绪后才原子写入 `runtime/server.json`。

### Mode D 前缀树重排与多槽焦点上下文

- **统一 KV 池**：`contextSlots`（`1–8`，默认 `4`）个槽位为常驻焦点上下文槽（`0..S-1`），其余槽位（`S..31`）作为 Mode D 前缀树重排的瞬态分支，切走窗口再切回无需重新预热。
- **参数调整**：`contextSize`（`1024–8192`，默认 `4096`）与 `contextSlots`（`1–8`，默认 `4`）均可在 Web 管理页 `/admin` 直接修改，保存后重启后端生效。
- **滞回截断策略**：达到 `n_ctx - 64` 的 90% 触发线后，保留完整系统提示词（永不截断）与最近已提交用户 token（目标 `max(budget/4, prompt+512)`，并留滞回余量防止频繁触发）。

### 输入体验与语言能力

- **异步防卡顿与焦点跟随**：按键热路径只更新本地状态并入队；快速连击自动发送带内 `CancelGeneration` 取消旧代际计算；已修复 Electron/Chromium 环境下候选框不跟随输入焦点的问题。
- **拼音切分与模糊音**：全拼最少音节数 DP 切分（同音节数结合成词词频），内置声/韵母模糊匹配、简拼、保守纠错与自然码双拼。
- **中英文混合输入**：DP 在「完整拼音音节」与「英文 literal」间寻找最优路径，结合 [en_words.txt](apps/server/assets/dict/en_words.txt) 与上下文尾部特征消歧（双拼模式下关闭）。
- **动态用户词库 v2**：真实新选词（2–8 字）自动学习并原子持久化至 `user-words.json`（支持 `learn: false` 不落盘），包含词面次数与条件 N-gram 学习。
- **静态词库（微软拼音派生，不入库）**：仓库不分发 `ms_words.txt`、`ms_lex_words.txt`、`ms_dict.tsv`；在 Windows 本机克隆后依次运行 `node scripts/extract-ms-dict.mjs`、`node scripts/extract-ms-lex.mjs`、`node scripts/gen-dict.mjs` 生成。
- **候选排序、简繁与标点**：严格按「整句 → 多字词 → 单字」分层排序与去重；支持简繁三态（`off` / `simplified` / `traditional`）与标点三态（全角 / 半角 / 自动，数字间 `.` 保持小数点），细节见 [docs/punctuation.md](docs/punctuation.md)。

## 前端页面

| 路由 | 页面 | 说明 |
|---|---|---|
| `/` | 写字板 | 打字练习、实时候选词、选词提交 |
| `/statistics` | 统计 | 输入速度、按键间隔等输入统计数据 |
| `/context` | 上下文 | 当前活跃输入会话的上下文与用户词列表（轮询 `GET /api/context`） |
| `/admin` | 管理 | 引擎状态、设备与模型切换、`contextSize`（1024–8192）与 `contextSlots`（1–8）、候选与显示设置 |

## HTTP API 端点

路由定义见 [apps/backend-rs/src/http/mod.rs](apps/backend-rs/src/http/mod.rs)：

| 方法 | 路径 | 说明 |
|---|---|---|
| `GET` | `/api/status` | 引擎状态（就绪时间、端口、`pid`/`instanceId`、词条数、上下文与槽位等） |
| `GET` | `/api/devices` | 可用推理设备枚举与当前活跃设备 |
| `GET` | `/api/models` | 模型目录扫描、当前模型与默认模型信息 |
| `GET` | `/api/settings` | 读取当前完整设置 |
| `POST` | `/api/settings` | 局部更新设置（含 `contextSize`、`contextSlots`、`device`、`model` 等） |
| `POST` | `/api/backend/restart` | 同步 env 后触发后端重启交接 |
| `POST` | `/api/quit-for-update` | 安全刷盘并退出以供更新 |
| `POST` | `/api/candidates` | 获取拼音候选词（`web-default` 会话） |
| `POST` | `/api/commit` | 提交选词并推进上下文（可选 `learn: false`） |
| `GET` | `/api/userdata` | 用户词与 `web-default` 会话上下文 |
| `GET` | `/api/context` | 当前活跃输入会话的上下文与用户词 |
| `GET` | `/api/inputlog` | 输入统计快照 |
| `POST` | `/api/learntext` | 仅将文本送入模型上下文（不新增用户词） |
| `POST` | `/api/ime/session` | 创建 / 续用 IME 会话 |
| `POST` | `/api/ime/warmup` | 预热指定 IME 会话 |
| `POST` | `/api/ime/candidates` | 按会话获取候选词 |
| `POST` | `/api/ime/commit` | 按会话提交文本 |
| `POST` | `/api/ime/reset` | 重置指定会话上下文 |
| `GET` | `/api/ime/health` | IME 健康检查 |

## 快速开始

### 前置条件

- Rust stable 工具链（edition 2024）
- Node.js ≥ 20、pnpm ≥ 9、PowerShell 7（`pwsh`）
- Windows 原生后端构建另需：Visual Studio 2022/2026（MSVC）、CMake、Ninja，以及 Vulkan SDK / CUDA Toolkit（按所选 `-Variant`）
- 一个 GGUF 模型文件（如 `Qwen3-0.6B-IQ4_XS.gguf` 或 `MNN-Pocket-0.3B-Instruct-Q4_1.gguf`）

### 1. 安装依赖、生成词库与下载模型

```bash
pnpm install

# 在 Windows 本机从微软拼音词库生成 ms_dict.tsv（不入库）
node scripts/extract-ms-dict.mjs
node scripts/extract-ms-lex.mjs
node scripts/gen-dict.mjs

# 下载默认量化小模型（约 350 MB，也可传自定义保存路径）
pnpm run model:download
```

### 2. 构建各组件

```powershell
# 构建 Web 管理页（输出至 apps/web/dist）
pnpm run web:build

# 构建 Windows 原生 Rust TSF 前端 LlmIme.dll（支持 -Architecture x64|x86|ARM64）
pnpm run ime:build

# 构建 pinned llama.cpp（Option A：vulkan-cuda | vulkan | cuda）
pwsh -NoProfile -ExecutionPolicy Bypass -File scripts/build-llama-rs.ps1 -Variant vulkan-cuda

# 构建 Rust 后端 llm_ime_backend.exe
pnpm run backend:build

# 构建便携版发布矩阵
pwsh -NoProfile -ExecutionPolicy Bypass -File scripts/build-release-matrix.ps1
```

### 3. 本地测试

```bash
# 与 CI 对齐的三组 Rust 测试（无需预编译 llama.lib）
cargo test --workspace --exclude llm-ime-llama --exclude llm-ime-backend
cargo test -p llm-ime-llama --no-default-features
cargo test -p llm-ime-backend --no-default-features

# Web 类型检查与构建
pnpm --filter web typecheck
pnpm --filter web lint
pnpm run web:build

# 基准评测脚本自测
node --test scripts/bench/analyze-bench.test.mjs
```

### 4. 延迟与能耗基准测试

仓库内置三层零侵入基准套件（Win32 E2E 键击延迟、持久 `LIM2` 管道延迟、`HWiNFO64` 分域能耗），运行方法见 [scripts/bench/RUNBOOK.md](scripts/bench/RUNBOOK.md)。

### 5. macOS Apple Silicon（`feat/macos-arm64` 分支）

Apple Silicon（M1–M4）macOS 适配当前在独立验证分支 `feat/macos-arm64` 上维护（`InputMethodKit` + Metal + UDS `LIM2` + 零 TCC 权限多槽焦点上下文），待真实 Mac 冒烟验证后合入 `main`：

- 安装与使用说明：[apps/ime-mac/README-MAC.md](apps/ime-mac/README-MAC.md)
- 架构设计文档：[docs/superpowers/specs/2026-12-31-macos-arm64-design.md](docs/superpowers/specs/2026-12-31-macos-arm64-design.md)

## 配置参考

支持通过 `.env` 或系统环境变量配置（系统环境变量优先级更高）：

| 变量 | 默认值 | 说明 |
|---|---|---|
| `LLM_IME_MODEL` / `LLM_IME_MODEL_PATH` | 目录/包默认 | GGUF 模型文件路径 |
| `LLM_IME_DEVICE` | `auto` | `auto` / `cpu` / `igpu`（Vulkan）/ `dgpu`（CUDA，兼容别名 `vulkan`/`metal`/`cuda`） |
| `LLM_IME_CTX` / `LLM_IME_CONTEXT_SIZE` | `4096` | 模型上下文上限（`1024–8192`） |
| `LLM_IME_SLOTS` | `4` | 常驻焦点上下文槽位数（`1–8`） |
| `LLM_IME_PIPE` | `\\.\pipe\llm_ime_s0` | 纯 `LIM2` 命名管道名（Unix 上为 UDS 路径） |
| `PORT` / `LLM_IME_PORT` | `40001` | HTTP 管理页监听起始端口（占用时自动顺延） |
| `HOST` / `LLM_IME_HOST` | `127.0.0.1` | 服务绑定地址（强制本机回环） |
| `LLM_IME_DATA_DIR` | `%LOCALAPPDATA%\llm-ime` | 运行数据目录（设置、发现文件、用户词库） |
| `LLM_IME_ASSETS` | `<exe>/assets` 或 `apps/server/assets` | 共享词典/字音/简繁资产目录 |
| `LLM_IME_WEB_DIST` | `<exe>/web` 或 `apps/web/dist` | 管理页静态文件目录 |
| `LLM_IME_DYNAMIC_WORDS_PATH` | `<数据目录>/user-words.json` | 动态用户词库 JSON 路径 |
| `LLM_IME_SHARED_SECRET` | 空 | `/api/ime/*` 可选 Bearer 密钥 |
| `LLM_IME_SESSION_TTL_MS` | `900000` | IME 会话闲置过期时间（毫秒） |
| `LLM_IME_WAIT_PID` | 空 | 重启交接时等待旧后端 PID 退出（最多 20s） |
| `LLM_IME_LLAMA_BUILD_DIR` | 自动探测 `.tools/` | 预编译 `llama.cpp` 构建目录 |

以下环境变量仅作为初始默认值，管理页保存后以持久化 `settings.json` 优先：

- `LLM_IME_PAGE_SIZE`（默认 `9`，范围 `1–9`）
- `LLM_IME_FONT_SIZE`（默认 `14`，范围 `8–32`）
- `LLM_IME_CHARSET`（默认 `simplified`，可选 `off` / `simplified` / `traditional`）
- `LLM_IME_PUNCT_STYLE`（默认 `full`，可选 `full` / `half` / `auto`）
- `LLM_IME_PAGE_KEYS`（默认 `commaPeriod,minusEqual,pageUpDown`）
- `LLM_IME_FUZZY`、`LLM_IME_JIANPIN`、`LLM_IME_AUTO_CORRECT`、`LLM_IME_SHUANGPIN`、`LLM_IME_CAMEL_CASE_ENGLISH`

## 开发说明

### 添加新的 HTTP API 端点

1. 在 [apps/web/src/lib/api-types.ts](apps/web/src/lib/api-types.ts) 中添加请求/响应类型。
2. 在 [apps/backend-rs/src/http/routes_admin.rs](apps/backend-rs/src/http/routes_admin.rs) 或 [routes_ime.rs](apps/backend-rs/src/http/routes_ime.rs) 实现处理器，并在 [mod.rs](apps/backend-rs/src/http/mod.rs) 注册路由。
3. 在 [apps/web/src/lib/api.ts](apps/web/src/lib/api.ts) 中添加对应客户端调用。

### 相关文档

- [CHANGELOG.md](CHANGELOG.md) — 版本变更日志
- [docs/roadmap.md](docs/roadmap.md) — 当前开发状态与后续路线图
- [docs/superpowers/specs/2026-12-31-rust-rewrite-design.md](docs/superpowers/specs/2026-12-31-rust-rewrite-design.md) — Rust 全量重写架构设计
- [docs/superpowers/specs/2026-12-31-e2e-latency-energy-bench.md](docs/superpowers/specs/2026-12-31-e2e-latency-energy-bench.md) — 端到端延迟与能耗评测设计
- [docs/benchmarks/2027-01-01-phase2-vs-phase2b-minicpm5.md](docs/benchmarks/2027-01-01-phase2-vs-phase2b-minicpm5.md) — Phase 2 vs Phase 2B 延迟、能耗与质量评测报告（MiniCPM5-1B）
- [scripts/bench/RUNBOOK.md](scripts/bench/RUNBOOK.md) — 基准测试执行手册
- [docs/punctuation.md](docs/punctuation.md) — 全角/半角/自动标点设计
- [docs/backend-cpp.md](docs/backend-cpp.md) — 旧 C++ 后端参考说明
- [docs/ime-frontend.md](docs/ime-frontend.md) — 原 TSF 前端架构与路线图参考

### 第三方数据资产

仓库内置的数据资产来自以下开源项目（各自许可证约束）：

- `apps/server/assets/pinyin/8105.dict.yaml`、`41448.dict.yaml`：[雾凇拼音 rime-ice](https://github.com/iDvel/rime-ice)（CC BY 4.0）字音表。
- `apps/server/assets/charset/t2s.tsv`、`s2t.tsv`：由 [OpenCC](https://github.com/BYVoid/OpenCC)（Apache-2.0）数据经 `scripts/gen-charset-map.mjs` 生成。
- `apps/server/assets/dict/word_freq.tsv`：词频来自 [webdict](https://github.com/ling0322/webdict)（CC BY-SA 3.0，源自 CC-CEDICT）与 [jieba](https://github.com/fxsjy/jieba)（MIT）。
- `apps/server/assets/dict/en_words.txt`：英文词表源自 google-10000-english / Peter Norvig count_1w（见文件头注释），外加项目补充的常用技术词。

## 贡献 & 交流

欢迎一起改进这个项目！

- **报告问题 / 建议**：[提交 Issue](https://github.com/lzy0702/LLM-IME-rust/issues/new)
- **发起讨论**：[GitHub Discussions](https://github.com/lzy0702/LLM-IME-rust/discussions)
- **提交 PR**：Fork 本仓库 → 创建 `feat/*` 分支 → 确保 Rust 测试与 `pnpm run web:build` 通过 → 发起 Pull Request。
