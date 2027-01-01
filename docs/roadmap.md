# 开发路线图与当前状态（2026-12-31）

全量 Rust 重写一期与二期核心功能已合入 `main` 并完成纯 `LIM2` 切流；旧 C++ 实现（`apps/ime`、`apps/backend-cpp`）保留在仓库中作为行为对照参考。

## 已完成里程碑

- **一期（Windows 原生 Rust TSF 前端）**：完成 `crates/llm-ime-proto`、`crates/llm-ime-fe-core`、`crates/llm-ime-win` 与 `apps/ime-rs`（`LlmIme.dll`），覆盖 TSF/COM 14 接口、Direct2D/DirectWrite 候选窗、UILess/UIA、符号与 `u`/`v` 特殊输入、Electron/Chromium 输入焦点跟随，以及 `LlmIme.def` 仅导出 4 个 COM 函数的 `global_asm!` `DllMain` 转发修复。
- **二期（Rust 后端 + Option A + 纯 `LIM2` 切流）**：完成 `crates/llm-ime-be-core`、`crates/llm-ime-llama` 与 `apps/backend-rs`（`llm_ime_backend.exe`）；采用 `llama.cpp` Option A（`CPU` / `Vulkan` iGPU / `CUDA` dGPU），物理移除临时 `legacy-cpp-wire` / `legacy-cpp-backend` 兼容层，全双工纯 `LIM2` 管道支持带内 `CancelGeneration` 与 `SettingsChanged` 推送；完整移植 17+ Axum HTTP 管理路由与安全守卫。
- **Mode D 前缀树重排与多槽焦点上下文**：统一 KV 池（`0..S-1` 常驻窗口/焦点槽位 + `S..31` 瞬态树分支），`contextSize`（1024–8192，默认 4096）与 `contextSlots`（1–8，默认 4）已在 Web 管理页 `/admin` 全部放开编辑（重启生效）。
- **三层零侵入基准评测套件**：完成 [scripts/bench/RUNBOOK.md](../scripts/bench/RUNBOOK.md) 对应的端到端键击延迟、持久管道延迟与分域能耗评测脚本及自测。
- **Apple Silicon macOS 验证分支（`feat/macos-arm64`）**：已完成 InputMethodKit + Metal（`DL=OFF` 内嵌着色器）+ UDS `LIM2` + 零 TCC 权限多槽焦点上下文实现，`macos-15` CI 门禁与产包已通过。

## 后续计划

1. **macOS 实机冒烟与合并**：在真实 Apple Silicon Mac 上完成 `feat/macos-arm64` 安装、多窗口切换、Metal 推理及管理页重启冒烟验证，确认通过后合入 `main`。
2. **本机端到端延迟与能耗基准**：在 Windows（CPU / Vulkan / CUDA）及 Apple Silicon Mac（Metal）上按 [scripts/bench/RUNBOOK.md](../scripts/bench/RUNBOOK.md) 实测 `P50/P95/P99` 延迟与 `mJ/key`。
3. **Windows CI 权限测试修复**：排查并修复 `windows-latest` Runner 上 `legacy_test_sddl_round_trips_on_temp_pipe` 返回 `E_ACCESSDENIED (0x80070005)` 的测试环境权限问题。
4. **分发体验与模型评估**：持续评估更大/更优的小尺寸 GGUF 模型与多架构正式签名/公证流程。
