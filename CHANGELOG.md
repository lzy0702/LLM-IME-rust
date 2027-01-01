# Changelog

本文件记录 LLM IME 的重要变更。历史版本的详细构建与验证记录见 `docs/deployment/`。

格式遵循 [Keep a Changelog](https://keepachangelog.com/zh-CN/1.1.0/)。

## [Unreleased]

### 修复 (Fixed)

- **多音字单字权重异常与罕见异读音降权**：
  - `scripts/gen-dict.mjs` 在生成 `ms_dict.tsv` 时引入 `apps/server/assets/pinyin/8105.dict.yaml` 分读音权重比例：主读音保留 `word_freq.tsv` 原值，次读音按 `max(1, round(freq * w / maxW))` 缩放；字在 `8105` 中存在但该读音未收录的异读/古音（如 `属 zhu`、`助 chu`、`不 fou`、`说 yue`）降权为 `1`。
  - `crates/llm-ime-be-core`（`Dict`、`CharIndex`、`LinguisticAssets::load`）改为按 `(字, 读音)` 粒度记录 `group` 与频率，`41448.dict.yaml` 独占读音（如 `宁 zhu`）降级至 `group = 1`；并在加载旧版等权 `ms_dict.tsv` 时通过 `Dict::reweight_polyphones_from_char_index` 运行时兜底重权。
- **模糊拼音（`fuzzy`）分层与降权惩罚**：
  - 修复 `candidates.rs` 在开启模糊音时 `whole_syllable` 误判导致精确单音节候选被截断为 8 个的问题。
  - 单字、词典前缀/整句 DP、模型单 token、用户词库与 Mode D 提议池统一区分精确读音与模糊变体（单字使用 `char_score_with_fuzzy` 分层，多字词/整句施加 `FUZZY_SYLLABLE_COST_PENALTY` 与分数上限），确保精确读音始终优先于模糊音，同时保留纯模糊输入能力（如 `zidao -> 知道`）。
- **`SessionId` 动态探测与防止重复拉起后端**：
  - `apps/packaging/start-backend-hidden.vbs` 改用 WMI `Win32_Process` 优先动态解析当前 Windows `SessionId`（回退 `explorer.exe` / 隐藏 PowerShell / `backend-launch.txt`），兼容 CRLF/LF 与正斜杠路径，并在 `RetainLogs` 中增加目录存在性校验与动态数组扩容。
  - `crates/llm-ime-proto` 会话目录 retarget 逻辑兼容正斜杠（`/` -> `\`）。
  - `crates/llm-ime-win`（`backend_launcher.rs`）与 `crates/llm-ime-fe-core`（`launch.rs`）新增跨进程冷却时间戳（`launch-cooldown.stamp`）、同会话已运行 `llm_ime_backend.exe` 检测，以及相对 DLL 位置的 `backend-launch.txt` 回退，避免 `SessionId` 变化后多个宿主进程不断堆叠后端。
- **安装器检查并更新开机自启项**：
  - `apps/packaging/install.ps1` 安装/升级时检查并更新 `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\llm-ime-backend` 指向当前安装目录的 `start-backend-hidden.vbs`（安装失败时支持回滚）。
  - `apps/packaging/uninstall.ps1` 卸载（含幂等路径）时仅在自启项指向本安装目录时清理该条目。
- **覆盖升级历史残留清理与配置迁移**：
  - `apps/packaging/install.ps1` 清理早期未拆分 `frontend/` 前遗留在安装根目录的 `LlmIme.dll`、`LlmIme.old*.dll`、`LlmIme.dll.old-*` 与 `.backup\` 残留文件（锁定文件自动重命名并排入 `RunOnce` 延迟清理）。
  - 规范化 `backend-launch.txt` 中的会话数据目录分隔符；若检测到旧版根目录 `%LOCALAPPDATA%\llm-ime\settings.json`，在会话配置缺失时自动迁移并归档为 `settings.json.migrated`。

### 新增与变更 (Added / Changed)

- **Rust 全量重写**：引入 Rust TSF 前端（`apps/ime-rs`、`crates/llm-ime-win`、`crates/llm-ime-fe-core`）、纯 Rust 二进制 `LIM2` 协议（`crates/llm-ime-proto`）与纯 Rust 后端（`apps/backend-rs`、`crates/llm-ime-be-core`、`crates/llm-ime-llama`，支持 CPU / Vulkan / CUDA）。
- **Mode D 树状注意力重排与多槽上下文**：新增基于 KV 多槽的树状注意力候选重排与上下文管理，Web `/admin` 开放 `contextSlots`（1–8）调节，并修复 Electron/Chromium 组合态光标跟随问题。
- **CI 与工具链修复**：修复 Rust 1.100+ 下 `LlmIme.dll` 误导出 `DllMain` 的问题；补充 3 层端到端键击延迟与能耗评测套件（`scripts/bench`）。
- **文档与评测**：发布脱敏后的 Phase 2 vs Phase 2B 延迟、能耗与质量评测报告（[docs/benchmarks/2027-01-01-phase2-vs-phase2b-minicpm5.md](docs/benchmarks/2027-01-01-phase2-vs-phase2b-minicpm5.md)）并补充统计口径说明；同步更新 `README.md`、`docs/roadmap.md` 等文档并移除过时的原作者归属链接。
- **macOS Apple Silicon (`arm64`) 分支 (`feat/macos-arm64`)**：新增 `apps/ime-mac`（IMKit Swift 输入法前端）、`crates/llm-ime-mac-ffi`、Metal 推理、多槽上下文支持，以及同步修复 `scripts/mac/gen-dict-mac.mjs` 多音字分读音权重缩放。

## [0.9.2] - 2026-12-18

详见 [docs/deployment/release-0.9.2.md](docs/deployment/release-0.9.2.md)。

- 安装器默认即执行（`-DryRun` opt-in）与 AllUsers UAC 自提权。
- `ime_replay_gate` 回放门禁框架、用户词库静态词典去重、`camelCaseEnglish` 开关、运行时 DLL 就近 staging。

## [0.9.1] - 2026-12-16

详见 [docs/deployment/release-0.9.1.md](docs/deployment/release-0.9.1.md)。

## [0.9.0] - 2026-12-13

详见 [docs/deployment/release-0.9.0.md](docs/deployment/release-0.9.0.md)。

## [0.8.0] - 2026-11-30

详见 [docs/ime-release-notes.md](docs/ime-release-notes.md)（全 C++ 后端里程碑归档）。
