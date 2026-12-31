# Phase 2: Rust Inference Backend Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 以内存安全、可跨平台测试的 Rust Workspace 从零交付可直接原位替换 C++ 版 `apps/backend-cpp` 的推理与管理后端 `llm_ime_backend.exe`（完整覆盖 M0–M8 与 M13–M36 算法/会话/词库/HTTP 契约、单二进制 `GGML_BACKEND_DL` `CPU + Vulkan + CUDA` 推理［Option A，免捆绑 OpenVINO，NPU 暂不支持］、全新全双工纯 `LIM2` 命名管道服务端与沙箱令牌完整性鉴权，并在完成真模对账与脚本迁移后物理删除一期旧兼容层）。

**Architecture:** 在一期根级虚拟 Cargo Workspace 基础上扩展 3 个二期包并补齐共享协议：`crates/llm-ime-proto` 新增后端 14 字段 `BackendSettings`（64 位饱和夹取与严格 HTTP PATCH 校验）及 M26 `ScanModelCatalog`；`crates/llm-ime-be-core`（`#![forbid(unsafe_code)]`）通过 `InferenceEngine` trait 与显式 `CancelToken` 解耦底层 FFI，完整承载 413 音节拼音/双拼/模糊音/五级纠错、70.8 万词静态词库 DP、`IndexMap` 确定性单字索引、模型词表倒排索引、M33 驼峰与中英混输双态 DP、分层排序与同音提升、M13/M32 用户词库 v2、简繁短语转换及多会话 KV 快照/25% 滞回截断；`crates/llm-ime-llama` 以私有 `ffi` 模块封装固定 `llama.cpp` 提交 `1579b025` 的 37 个 C 函数与两阶段设备管理器（**Option A: `CPU + Vulkan + CUDA`**，修复 `GGML_BACKEND_DL` 下 CUDA 静态空缓存缺陷）；`apps/backend-rs` 基于 Tokio 与 Axum 提供 17 路由 + 5 级预路由安全守卫 HTTP 服务、读写分离 + `watch` 背压合并 + `ClientTrust` 鉴权的纯 `LIM2` 命名管道服务端及异步词库持久化。

**Tech Stack:** Rust (`rustc >= 1.85`, 开发机 `1.100.0`), `tokio = "1.55"`, `axum = "0.8"`, `tower-http = "0.6"`, `socket2 = "0.5"`, `indexmap = "2"`, `serde = "1"`, `serde_json = "1"`, `postcard = "1"`, `thiserror = "2"`, `windows = "0.101"` (`cfg(windows)`), 预构建 `llama.cpp` (`1579b02545274244eb159d204218d8dfab37baf0`, `GGML_BACKEND_DL=ON`, `GGML_VULKAN=ON` + `GGML_CUDA=ON`, `GGML_OPENVINO=OFF`), Node.js 22 (`lim2-client.mjs`), PowerShell 7 (`build-llama-rs.ps1`, `build-backend-rs.ps1`).

**Spec:** docs/superpowers/specs/2026-12-31-rust-rewrite-design.md

## Global Constraints

- 工具链与纯核心零 `unsafe`：`rustc >= 1.85`（当前开发机 `1.100.0`）；`crates/llm-ime-be-core`（及 `crates/llm-ime-proto`）必须在 `src/lib.rs` 顶部声明 `#![forbid(unsafe_code)]`，严禁引入 `windows`、`tokio` 或任何 C FFI 依赖；根 `Cargo.toml` 保持 `default-members = ["crates/llm-ime-proto", "crates/llm-ime-fe-core", "crates/llm-ime-be-core"]` 与 `[profile.release] panic = "unwind"`（**严禁** `panic = "abort"`）。
- 固定 `llama.cpp` 提交与精确 FFI 边界：锁定仓库预构建 `llama.cpp` 提交 `1579b02545274244eb159d204218d8dfab37baf0`；仅在 `crates/llm-ime-llama` 的私有 `ffi` 模块内绑定精确的 **37 个 C 函数 + 9 个类型**（3 个按值结构体 `llama_model_params`/`llama_context_params`/`llama_chat_message` + 6 个不透明句柄），编译期仅链接 `llama.lib`、`ggml.lib`、`ggml-base.lib`，不在 `build.rs` 中重编 `llama.cpp`。
- **Option A `GGML_BACKEND_DL=ON` 单一二进制（`CPU + Vulkan + CUDA`，免捆绑 OpenVINO，NPU 暂不支持）**：单 `llm_ime_backend.exe` 动态加载 `ggml-cpu-<isa>.dll`、`ggml-vulkan.dll`（核显与通用独显，复用系统驱动 `vulkan-1.dll`）与 `ggml-cuda.dll`；不再需要约 250 MB `backend/openvino/`、`openvino.dll`、`tbb12.dll`、`OpenCL.dll` 或冷启动图预编译（`npu` 枚举保留兼容性但上报 `available: false` 与 `note: "暂不支持 NPU 推理"`）。
- 模型加载日志正则保留：`crates/llm-ime-llama` **严禁**调用 `llama_log_set` 屏蔽或改写 `llama.cpp` 默认输出到 `stderr` 的日志，必须原样保留匹配正则 `llama_model_loader: loaded meta data .* from (.+\.gguf)` 的输出行（供 `apps/packaging/verify-full-package.ps1` 冒烟断言）。
- `Test-DiagMarkers` 二进制零命中红线（代码页 28591 单字节与 UTF-16LE 双扫描必须 **0 命中**，生产与测试源码的字符串字面量、日志模板、标识符及环境变量读取键严禁包含以下 10 条子串）：`LLM_IME_LATENCY_DUMP`、`LLM IME latency`、`latency chain`、`latency dump`、`LLM_IME_CANCEL_TRACE`、`LLM_IME_CANCEL_EPOCH`、`cancel: type=`、`DumpNow`、`LLM_IME_TEST_MODEL`、`latency_trace`。
- `+crt-static` 与运行时依赖契约：沿用 `.cargo/config.toml` 的 `+crt-static`，使 `llm_ime_backend.exe` 自身满足 `"no CRT imports"`（无跨 DLL `malloc`/`free` 混用），打包阶段继续为同目录 `/MD` `llama.dll`/`ggml*.dll` 暂存 VC++ Redist 与 `vcomp140.dll`。
- `LIM2` 默认命名管道安全描述符（决策 `1B`）：DACL 精确包含 3 条 ACE —— 当前进程 `TokenUser` SID (`GENERIC_ALL`)、`WinLocalSystemSid` `S-1-5-18` (`GENERIC_ALL`)、`ALL APPLICATION PACKAGES` `S-1-15-2-1`（**严格仅限** `FILE_GENERIC_READ | FILE_GENERIC_WRITE`，严禁 `GENERIC_ALL`/`WRITE_DAC`/`WRITE_OWNER`），并附加低完整性 Mandatory Label SACL `S:(ML;;NW;;;LW)`（**严禁**使用 `WD` Everyone）；首实例必带 `FILE_FLAG_FIRST_PIPE_INSTANCE` 与 `PIPE_REJECT_REMOTE_CLIENTS`，遇 `ERROR_ACCESS_DENIED` 立即以退出码 `1` 退出。
- `ClientTrust` 令牌完整性鉴权矩阵（决策 `1B`）：每个新管道连接在读入首帧后经 `ImpersonateNamedPipeClient` 测定 `TokenIntegrityLevel` 与 `TokenIsAppContainer` 并缓存 `ClientTrust`；对 `ClientTrust::LowOrAppContainer` **拒绝** `PatchSettings` 与 `ResetSession`（返回 `RpcErrorCode::PermissionDenied`），**完整放行** `Hello`、`QueryCandidates`、`CancelGeneration`、`Commit`（含用户词库学习与会话 KV 推进）、`GetSettings` 与 `Ping`。
- HTTP 独占端口扫描与 5 级预路由安全守卫：`loopback_bind_host` 将一切非 `127.0.0.0/8` / `localhost` 地址（含 `0.0.0.0`、`::1`）强制归一为 `127.0.0.1`；Windows 下显式设置 `SO_EXCLUSIVEADDRUSE`（严禁 `SO_REUSEADDR`）扫描 `40001..=min(port + 100, 65535)`；所有 HTTP 响应必带 `Vary: Origin`（4xx 拒绝响应附带 `Connection: close`），预路由按 Peer Loopback -> `Host` 头防 DNS 重绑定 -> `Origin` 校验 -> `OPTIONS` `204` -> `/api/ime/*` `Bearer` 共享密钥依次拦截。
- 历史目录零改动：`apps/ime/**` 与 `apps/backend-cpp/**` 必须永久保持 100% 字节级不动。
- Stage 2.5 纯 `LIM2` 彻底切流与工具迁移（决策 `3A`）：`apps/backend-rs` 管道服务端仅实现纯 `LIM2`（零 `LIM1`/行 JSON 分支）；Stage 2.5 通过零依赖 `scripts/lib/lim2-client.mjs` 将 `scripts/energy-hwinfo/pipe-workload.mjs`、`scripts/test-pipe-protocol.mjs`、`scripts/test-pipe.mjs` 迁移至 `LIM2`，完成全量真模门禁与发布矩阵切流后，**物理删除** `legacy-cpp-wire` 与 `legacy-cpp-backend`。
- 构建变体与便携包策略（决策 `2B` + **Option A**）：`scripts/build-llama-rs.ps1` 与 `scripts/build-backend-rs.ps1` 支持 `-Variant vulkan-cuda|vulkan|cuda`（默认 `vulkan-cuda`）与 `-BuildSuffix <string>`；正式便携发布包（`mnn`/`cpm5`/`dual`）默认随包携带 **`ggml-vulkan.dll`** 与 **`ggml-cuda.dll`**（默认依赖宿主系统 CUDA Runtime，无 CUDA 机器由 `ggml_backend_load_all()` 动态静默跳过；提供可选 `-BundleCudaRuntime` 与 `check-backend-runtime-deps.ps1 -RequireCudaRuntime`）。

## Review Focus

1. **两阶段设备初始化与 `GGML_BACKEND_DL` Option A（`CPU + Vulkan + CUDA`）回退**（在 `llama_backend_init()` 动态加载 `ggml-vulkan.dll`/`ggml-cuda.dll` 之前读取设备表会把 CUDA/Vulkan 永久缓存为空列表，而 `NPU`/缺失 GPU 盲选会失败）→ `prepare_device_env` 零 `ggml_backend_dev_*` 调用；`llama_backend_init()` 之后由 `resolve_and_pin_device` 实时枚举（`CPU=0`、`GPU=1`、`IGPU=2`）并显式锁定 `params.devices`（含末尾 `null` 哨兵），`DGpu` 优先 `CUDA*` 其次 `Vulkan` (`GPU=1`) 再回退 `Cpu`；`IGpu` 选 `Vulkan` (`IGPU=2`) 无则回退 `Cpu`；`Npu` 暂不支持直接回退 `Cpu` 并如实上报 `available: false`；`Auto` 按 `Vulkan IGPU -> CUDA GPU -> Vulkan GPU -> Cpu` 优雅选择（由 Task 9 `two_phase_device_init_fixes_dl_cuda_and_auto_falls_back_to_cpu_without_gpu` 验证）。
2. **`LIM2` 全双工管道沙箱越权防护、`watch` 广播背压合并与 EOF 零轮询即刻取消**（`LowOrAppContainer` 宿主尝试篡改设置或清空会话、挂起的后台 UWP 连接不读管道时的连续 200 次设置变更广播、以及宿主崩溃断连时的在途解码）→ `LowOrAppContainer` 调用 `PatchSettings`/`ResetSession` 稳定返回 `RpcErrorCode::PermissionDenied` 而 `Commit(learn: true)` 正常学词；`tokio::sync::watch` 将高频推送合并为最新 1 份快照绝不撑爆 64 KiB 管道缓冲阻塞其他连接；Reader 读到 EOF 立即置位 `disconnected` 取消在途解码且无 `PeekNamedPipe` 轮询线程（由 Task 10 `lim2_pipe_acl_has_no_wd_enforces_low_il_permission_denied_coalesces_watch_pushes_and_cancels_on_eof` 验证）。
3. **`UserLexicon` v2 锁序、段级容错、先淘汰后插入、空外层 `ctx` 清理与退出前 250ms 有界刷盘**（并发打字与后台写盘竞争、M32 `freqs` 段单条损坏、`16,384`/`4,096` 满容学新词、子表删空残留空 `ctx` 遮蔽 `3->2->1` 回退、以及 `/api/backend/restart` / `/api/quit-for-update` 退出丢词）→ 严格遵循 `persist_write_mu -> core_mu` 单向锁序；`freqs` 局部损坏仅丢弃 `freqs` 段保留 `words` 且加载不改写磁盘；满容先淘汰后插入并同步移除空外层 `ctx`；重启与更新退出定时器在删发现文件前执行 250ms 有界 `flush_user_words_bounded`（由 Task 4 `user_lexicon_v2_evict_before_insert_empty_ctx_prune_and_partial_corrupt_freqs`、Task 6 `persist_lock_order_persist_write_before_core_and_backoff_rearm`、Task 8 `http_all_17_routes_hidden_status_fields_and_250ms_quit_flush` 验证）。
4. **`eval_next` 原子回滚、BPE 续字节边界、`complete_sentence` 6 步/100ms RAII 守卫、显式 `CancelToken` 事务隔离与滞回/退化窗口截断**（多 chunk 解码中途取消或失败、BPE byte-fallback 切在 UTF-8 续字节 `0x80..0xBF`、`complete_sentence` 提前退出污染 `n_past`/`last_result`、管道取消并发波及 HTTP/`Commit`/截断/回放、以及超长系统提示词压过滞回上限的退化小窗口）→ `eval_next` 失败或取消必调 `seq_rm(base, -1)` 完整回滚；`align_utf8_token_start` 依据原始 `token_piece_bytes` 跳过续字节；RAII 守卫在一切出口还原 `restore_pos` 与 `last_result`；全库仅管道 `QueryCandidates` 传 `Some(&cancel)`；退化窗口保留 `room / 2` 且单次超大提交预截断后保留 UTF-8 对齐后缀（由 Task 2 `align_utf8_token_start_skips_bpe_continuation_bytes`、Task 6 `complete_sentence_raii_rollback_cancel_isolation_and_hysteresis_degenerate_trim`、Task 9 `eval_next_chunked_cancel_rolls_back_kv_atomically` 验证）。
5. **HTTP 5 级预路由守卫、隐藏状态字段、`Clamp64` 溢出夹取与 `candidates.cpp:143` 真实排序确定性**（DNS 重绑定 `Host: evil.com`、缺省 `Origin` 不得误发 `ACAO`、`/api/status` 漏 `pid`/`instanceId` 致启动器误判、`contextSize: 4294967296` 32 位截断回绕为 `0`、`POST /api/settings` 接受 `contextSlots: 2` 或路径穿越模型名、备选切分误跑 `Corrected` DP 或零频单字 Hash 随机抖动）→ 5 级守卫逐层闭锁，`load_lenient` 先在 `i64` 域饱和夹取，`validate_http_strict` 严格 `400` 拦截，`si >= 1` 循环跳过 `SegmentationKind::Corrected` 且 `CharIndex` 以 `IndexMap` 锁定文件加载序（由 Task 1 `settings_clamp64_overflow_and_strict_http_patch_validation`、Task 2 `char_index_8105_precedence_and_indexmap_deterministic_order`、Task 5 `candidates_skip_corrected_in_alt_dp_and_single_exit_ngram_boost`、Task 7 `http_five_stage_guard_dns_rebinding_cors_and_ime_bearer_auth`、Task 8 `http_all_17_routes_hidden_status_fields_and_250ms_quit_flush` 验证）。

---

## File Structure

- Modify: `Cargo.toml`（注册 `crates/llm-ime-be-core`、`crates/llm-ime-llama`、`apps/backend-rs`；将 `crates/llm-ime-be-core` 加入 `default-members`）
- Modify: `crates/llm-ime-proto/src/{lib.rs, settings.rs}`, `crates/llm-ime-proto/tests/lim2_golden.rs`
- Create: `crates/llm-ime-proto/src/model_catalog.rs`, `crates/llm-ime-proto/tests/backend_settings_test.rs`
- Create: `crates/llm-ime-be-core/Cargo.toml`, `crates/llm-ime-be-core/src/{lib.rs, engine.rs, utf8.rs, charset.rs, char_index.rs, pinyin.rs, dict.rs, model_index.rs, user_lexicon.rs, english.rs, mixed_input.rs, mixed_candidates.rs, candidates.rs, orchestrator.rs, persist.rs, stats.rs, test_support.rs}`
- Create: `crates/llm-ime-be-core/tests/{user_words_unit.rs, mixed_input_test.rs, replay_dict_gate.rs, context_and_persist_test.rs}`
- Create: `crates/llm-ime-llama/{Cargo.toml, build.rs}`, `crates/llm-ime-llama/src/{lib.rs, ffi.rs, device.rs, engine.rs}`, `crates/llm-ime-llama/tests/abi_and_device_test.rs`
- Create: `apps/backend-rs/Cargo.toml`, `apps/backend-rs/src/{lib.rs, main.rs, startup.rs}`, `apps/backend-rs/src/http/{mod.rs, guard.rs, bind.rs, state.rs, discovery.rs, routes_admin.rs, routes_ime.rs}`, `apps/backend-rs/src/pipe/{mod.rs, security.rs, server.rs}`
- Create: `apps/backend-rs/tests/{http_guard_test.rs, http_routes_test.rs, pipe_lim2_security_and_cancel_test.rs, cancellation_lim2.rs, real_model_gates.rs}`
- Create: `scripts/build-llama-rs.ps1`, `scripts/build-backend-rs.ps1`, `scripts/lib/lim2-client.mjs`
- Modify (Stage 2.4–2.5): `.github/workflows/rust-ci.yml`, `scripts/energy-hwinfo/pipe-workload.mjs`, `scripts/test-pipe-protocol.mjs`, `scripts/test-pipe.mjs`, `scripts/build-ime-rs.ps1`, `scripts/check-backend-runtime-deps.ps1`, `scripts/build-release-matrix.ps1`, `package.json`, `apps/packaging/{install.ps1, start-backend-hidden.vbs, build-lunar-lake-dev.ps1}`
- Delete (Stage 2.5 cutover): `crates/llm-ime-proto/src/legacy/**`, `crates/llm-ime-win/src/ipc/legacy_cpp/**`（同步移除 `legacy-cpp-wire` 与 `legacy-cpp-backend` feature）

---

### Task 1 (Stage 2.1): `llm-ime-proto` 后端 14 字段设置、`Clamp64` 宽松加载、严格 PATCH 与 M26 模型目录

**Files:**
- Modify: `crates/llm-ime-proto/src/{lib.rs, settings.rs}`
- Create: `crates/llm-ime-proto/src/model_catalog.rs`, `crates/llm-ime-proto/tests/backend_settings_test.rs`

**Interfaces:**
- Consumes: Phase 1 `llm_ime_proto::{PunctStyle, CharsetMode, PageKeySettings, FrontendSettings, FrontendSettingsPatch, read_env_file_value, ProtoError}`。
- Produces:
  - `DevicePreference::{Auto, Cpu, IGpu, Npu, DGpu}`, `normalize_device_preference(raw: &str) -> Option<DevicePreference>`（`cuda -> DGpu`, `gpu|vulkan -> IGpu`）
  - `BackendSettings`（14 字段，默认 `charset = CharsetMode::Simplified`, `punct_style = PunctStyle::Full`, `page_size = 9`, `font_size = 14`, `device = DevicePreference::Auto`, `model = ""`, `context_size = 4096`, `context_slots = 1`）
  - `BackendSettings::to_frontend_settings(&self) -> FrontendSettings`, `BackendSettings::apply_frontend_patch(&mut self, patch: &FrontendSettingsPatch)`
  - `BackendSettings::load_lenient(path: &Path, env_lookup: impl Fn(&str) -> Option<String>) -> Self`, `BackendSettings::save_atomic(&self, path: &Path) -> Result<(), ProtoError>`
  - `BackendSettingsPatch`, `BackendSettingsPatch::validate_http_strict(body: &serde_json::Value, catalog: Option<&ModelCatalog>) -> Result<Self, String>`, `BackendSettings::apply_backend_patch(&mut self, patch: &BackendSettingsPatch)`
  - `ModelCatalogEntry`, `ModelCatalog`, `NextModelSource::{SessionEnv, PackageEnv, ModelDefault, None}`, `NextModelResolution`
  - `scan_model_catalog(model_dir: Option<&Path>, default_file: Option<&Path>) -> ModelCatalog`, `ModelCatalog::is_model_id(&self, id: &str) -> bool`, `ModelCatalog::catalog_id_for_path(&self, path: &str) -> Option<String>`, `resolve_next_model(catalog: &ModelCatalog, package_env: Option<&Path>, session_env: Option<&Path>) -> NextModelResolution`

- [ ] **Step 1: 在 `crates/llm-ime-proto/tests/backend_settings_test.rs` 编写失败测试**
  覆盖原 `settings_test.cpp` 全量语义 + **Review Focus #5** `settings_clamp64_overflow_and_strict_http_patch_validation`：
  - `BackendSettings::default().charset == CharsetMode::Simplified`（对比 `FrontendSettings::default().charset == CharsetMode::Off`）；
  - `load_lenient` 先读 `LLM_IME_*`（含历史别名 `LLM_IME_CONTEXT_SIZE`/`LLM_IME_BACKEND` 与 `cuda->dgpu`/`gpu|vulkan->igpu`）再叠加 `settings.json`；当 JSON 含 `"contextSize": 4294967296`、`99999999999999999999` 或 `1e30` 时，64 位饱和夹取精确得到 `8192`（绝不因 `i32` 截断回绕为 `1024`），负值夹取为 `1024`，损坏 JSON 或错误字段类型回退默认值，`"model": ""` 合法覆盖非空默认值；
  - `validate_http_strict` 拒绝越界 `pageSize`/`fontSize`/`contextSize`、浮点数 `pageSize: 4.5`、`contextSlots: 2`（返回含 `"contextSlots 当前固定为 1"` 的错误消息）、未知 `device`/`charset`/`punctStyle`、路径穿越模型名 `"../evil.gguf"` 或不在 `ModelCatalog` 中的非空文件名，但允许 `"model": ""` 清除覆盖；
  - `scan_model_catalog` 枚举 `.gguf`/`.GGUF` 并按 `id` 字典序排列、剥离 `model-default.txt` 中 CR/LF/Tab（缺失或指向不存在文件时回退首个枚举模型，空目录回退 `"MNN-Pocket-0.3B-Instruct-Q4_1.gguf"` 并填 `error`）；`resolve_next_model` 严格复刻 VBS `session-env > package-env > model-default` 优先级，且目录外同名文件 `catalog_id_for_path` 返回 `None`。
- [ ] **Step 2: 运行测试确认失败**
  Run: `cargo test -p llm-ime-proto --test backend_settings_test`
  Expected: FAIL（新增符号未定义）。
- [ ] **Step 3: 扩展 `settings.rs` 并实现 `model_catalog.rs`**
  保持 `#![forbid(unsafe_code)]` 与 `ProtoError` 的 `Clone + PartialEq + Eq` 派生（新增 `ProtoError::Io(String)` 包装文件读写错误）；`clamp_i64` 先将 `u64`/`i64`/`f64` 饱和映射到 `[i64::MIN, i64::MAX]` 再夹取到目标区间；`save_atomic` 采用 `<path>.tmp` + `std::fs::rename` 原子替换。
- [ ] **Step 4: 运行测试与 Clippy 确认全绿**
  Run: `cargo test -p llm-ime-proto && cargo clippy -p llm-ime-proto -- -D warnings`
  Expected: PASS（0 warnings）。
- [ ] **Step 5: Commit**
  ```bash
  git add crates/llm-ime-proto
  git commit -m "feat(proto): add BackendSettings Clamp64 loader, strict HTTP patch, and M26 model catalog"
  ```

---

### Task 2 (Stage 2.2-1): `llm-ime-be-core` 脚手架、`InferenceEngine` / `CancelToken`、`utf8` / `charset` / `char_index` 与 Linux 合成词典夹具

**Files:**
- Modify: `Cargo.toml`
- Create: `crates/llm-ime-be-core/Cargo.toml`, `crates/llm-ime-be-core/src/{lib.rs, engine.rs, utf8.rs, charset.rs, char_index.rs, test_support.rs}`

**Interfaces:**
- Consumes: `CharsetMode`（Phase 1 `llm-ime-proto`）。
- Produces:
  - `TokenId = i32`, `KvPos = i32`, `DeviceKind::{Cpu, IGpu, Npu, DGpu}`, `DeviceBackend::{Cpu, Vulkan, Cuda}`, `DeviceInfo`（含 `openvino_device: Option<String>` 与 `note: Option<String>`，`skip_serializing_if = "Option::is_none"`）
  - `CancelToken`（`new(watermark: Arc<AtomicU64>, generation: u64, disconnected: Arc<AtomicBool>)`, `is_cancelled(&self) -> bool`）
  - `InferenceEngine` trait（spec §7.1.1 全部 17 个方法，含 `token_piece_bytes(&self, TokenId) -> Vec<u8>` 与 `eval_next(&mut self, &[TokenId], Option<&CancelToken>) -> Option<Vec<f32>>`）
  - `MockInferenceEngine`（支持自定义词表与原始 BPE 字节片、按 `n_batch` 分块模拟 `CancelToken` 触发回滚、注入 `eval_next` 失败及 KV 快照序列化校验）
  - `align_utf8_token_start<E: InferenceEngine>(engine: &E, tokens: &[TokenId], start: usize) -> usize`
  - `CharsetConverter`（`load(assets_dir: &Path) -> Result<Self, BeError>`, `convert_text(&self, mode: CharsetMode, text: &str) -> String`）
  - `CharEntry`, `CharIndex`（`load(pinyin_dir: &Path) -> Result<Self, BeError>`, `lookup(&self, syllable: &str) -> &[CharEntry]`, `trans(&self, text: &str) -> Vec<Vec<String>>`, `symbol_count(&self) -> usize`）
  - `test_support::ensure_linux_test_assets() -> PathBuf`（当 `apps/server/assets/dict/ms_dict.tsv` 缺失时，由已提交的 `apps/server/assets/dict/word_freq.tsv` + `pinyin/{8105,41448}.dict.yaml` 自动合成含多音字规范读音的测试 `ms_dict.tsv` 并链接 `pinyin`/`charset`/`en_words.txt` 至 `target/test-assets`）

- [ ] **Step 1: 编写模块内嵌失败单元测试**
  覆盖：
  - **Review Focus #4** `align_utf8_token_start_skips_bpe_continuation_bytes`：构造 3 个 BPE byte-fallback Token `[0xE4, 0xB8, 0xAD]`（`"中"`）+ `[0xE6, 0x96, 0x87]`（`"文"`），从 `start = 1` 或 `2`（首字节 `(b & 0xC0) == 0x80`）调用 `align_utf8_token_start` 精确推进至索引 `3`（`"文"` 起点），`detokenize` 零 `U+FFFD` 乱码；
  - **Review Focus #5** `char_index_8105_precedence_and_indexmap_deterministic_order`：字在 `8105.dict.yaml` 中时 `trans()` 仅返回 `8105` 读音而不混入 `41448.dict.yaml` 生僻异读，未收录字回退 `41448`；`CharScore` 严格满足组 0 基数 `0.00012` / 组 1 基数 `0.00005` + `0.00003 * min(1.0, log10(1 + freq) / 7.0)`，且两个独立实例对同分零频字的返回顺序与 YAML 行序 100% 一致（`IndexMap` 消除 Hash 随机抖动）；
  - `CharsetConverter` 短语优先映射保护 `怎么`、`这么`、`什么` 在繁体/简体转换中不被逐字拆坏，候选列表转换后保首次出现顺序去重；
  - `ensure_linux_test_assets()` 在无 `ms_dict.tsv` 的 Linux 环境下成功生成可读的测试资产目录。
- [ ] **Step 2: 运行测试确认失败**
  Run: `cargo test -p llm-ime-be-core`
  Expected: FAIL。
- [ ] **Step 3: 更新根 `Cargo.toml` 并实现 `engine.rs`、`utf8.rs`、`charset.rs`、`char_index.rs`、`test_support.rs`**
  将 `crates/llm-ime-be-core` 加入根 `Cargo.toml` 的 `members` 与 `default-members`；`crates/llm-ime-be-core/src/lib.rs` 顶部声明 `#![forbid(unsafe_code)]`；使用 `indexmap::IndexMap` 存储单字表以锁定文件加载序。
- [ ] **Step 4: 验证裸 `cargo test` 与 Clippy 通过**
  Run: `cargo test -p llm-ime-be-core && cargo clippy -p llm-ime-be-core -- -D warnings`
  Expected: PASS。
- [ ] **Step 5: Commit**
  ```bash
  git add Cargo.toml Cargo.lock crates/llm-ime-be-core
  git commit -m "feat(be-core): add InferenceEngine trait, utf8/charset/IndexMap char_index, and Linux asset synthesizer"
  ```

---

### Task 3 (Stage 2.2-2): `llm-ime-be-core` 413 音节拼音切分、自然码双拼、模糊音、网格束搜索与五级拼写纠错

**Files:**
- Modify: `crates/llm-ime-be-core/src/lib.rs`
- Create: `crates/llm-ime-be-core/src/pinyin.rs`

**Interfaces:**
- Consumes: 无外部状态（纯算法模块）。
- Produces:
  - `PinyinOptions { pub fuzzy: bool, pub jianpin: bool, pub auto_correct: bool, pub shuangpin: bool }`
  - `SegmentationKind::{Normal, Corrected}`, `ZiIndAndKey { pub ind: String, pub key: String, pub jianpin: bool, pub fuzzy: bool, pub corrected: bool }`, `ZiIndL = Vec<Vec<ZiIndAndKey>>`, `PinyinSegmentation { pub groups: ZiIndL, pub kind: SegmentationKind, pub consumed_keys: usize }`
  - `is_full_pinyin(s: &str) -> bool`, `pinyin_segmentations(keys: &str, op: &PinyinOptions) -> Vec<PinyinSegmentation>`

- [ ] **Step 1: 在 `pinyin.rs` 编写失败单元测试**
  覆盖：① 全部 413 个 `kRealPinyin` 音节识别（含 `"wang"`、方言音节 `"ten","len","fong","yo","lo","kei","chua"`、单字母 `{a,e,o,m,n}`）与 `'` 显式隔音符（`xian` vs `xi'an`）；② K-best DP 优先级（最少音节 -> 完整优先 -> 更少简拼 -> 更高 `syllable_pair_score` -> 更长前导音节）与音节网格束搜索（`beam_width = 32`，`0.3 * syllable_score + pair_score`，单音节 `combo_limit = 8`、多音节 `4`）；③ 双向模糊音（`z/c/s <-> zh/ch/sh`、`an/en/in/uan <-> ang/eng/ing/uang`，如 `zishi -> zhishi`、`pingguo`）；④ 自然码双拼（`zh->v, ch->i, sh->u` + 零声母 + 33 韵母映射，如 `xche -> xiao'he`、`zirjma -> zi'ran'ma`）；⑤ 五级拼写纠错（`iou/uei/uen` 归一、邻位交换 `shaung -> shuang`、`jign -> jing` 因纠错音节数 `1 < 2` 直接替换主简拼切分、双字母去重、长度 `<= 12` 插入 `aeioungh`、删字母、总长 `> 16` 跳过纠错）。
- [ ] **Step 2: 运行测试确认失败**
  Run: `cargo test -p llm-ime-be-core pinyin`
  Expected: FAIL。
- [ ] **Step 3: 实现 `crates/llm-ime-be-core/src/pinyin.rs`**
  严格对齐 spec §7.1.2 第 2 条及 `apps/backend-cpp/src/pinyin.cpp` 的评分表与束搜索剪枝边界。
- [ ] **Step 4: 运行测试与 Clippy 确认通过**
  Run: `cargo test -p llm-ime-be-core && cargo clippy -p llm-ime-be-core -- -D warnings`
  Expected: PASS。
- [ ] **Step 5: Commit**
  ```bash
  git add crates/llm-ime-be-core
  git commit -m "feat(be-core): implement 413-syllable pinyin DP, beam-32 lattice, shuangpin, fuzzy, and 5-tier correction"
  ```

---

### Task 4 (Stage 2.2-3): `llm-ime-be-core` 静态词库 DP（`dict`）、模型倒排索引（`model_index`）与 M13/M32 用户词库 v2（`user_lexicon`）

**Files:**
- Modify: `crates/llm-ime-be-core/src/lib.rs`
- Create: `crates/llm-ime-be-core/src/{dict.rs, model_index.rs, user_lexicon.rs}`, `crates/llm-ime-be-core/tests/user_words_unit.rs`

**Interfaces:**
- Consumes: `InferenceEngine`, `TokenId`, `CharIndex`, `test_support::ensure_linux_test_assets`（Task 2）。
- Produces:
  - `DictEntry`, `SentencePath`, `SyllableLattice = Vec<IndexSet<String>>`, `word_cost(freq: f64) -> f64`
  - `Dict`（`load(ms_dict_path: &Path) -> Result<Self, BeError>`, `lookup_words(&self, syll: &[String], max_results: usize, lattice: Option<&SyllableLattice>, overlay: Option<&UserLexicon>) -> Vec<DictEntry>`, `segment_sentence_k(&self, syll: &[String], k: usize, lattice: Option<&SyllableLattice>, overlay: Option<&UserLexicon>) -> Vec<SentencePath>`, `contains_word(&self, word: &str) -> bool` [`OnceLock<HashSet<String>>`], `char_frequency(&self, ch: &str) -> f64`）
  - `ModelMatch { pub token: TokenId, pub text: String, pub prob: f64, pub pinyin: Vec<String> }`, `ModelIndex`（`build<E: InferenceEngine>(engine: &E, ci: &CharIndex) -> Self`, `filter_by_pinyin(&self, groups: &ZiIndL, probs: &[f32], max_results: usize) -> Vec<ModelMatch>`, `pinyin_mass(&self, first_syllable: &str, probs: &[f32]) -> f64`, `indexed_tokens(&self) -> usize`）
  - `normalize_learned_word(text: &str) -> Option<String>`, `UserWordHit<'a>`, `PersistSnapshot`, `UserLexicon`（`new(v2_enabled: bool)`, `stack_delta(count: u32) -> f64`, `ngram_confidence(count: u32) -> f64`, `overlay_delta(overlay: Option<&Self>, word: &str) -> f64`, `build_prompt_words(&self, dict: &Dict, cap: usize) -> Vec<String>`, `lookup_by_first_syllable(&self, ci: &CharIndex, first_syllables: &[String]) -> Vec<UserWordHit<'_>>`, `observe_commit(&mut self, tail_before: &str, text: &str, ci: &CharIndex) -> bool`, `add_ngram(&mut self, ctx: &str, next: &str)`, `apply_ngram_boost(&self, cands: &mut [RankedCandidate], tail: &str)` [或接受通用 score/word trait], `load(&mut self, path: &Path, ci: Option<&CharIndex>) -> bool`, `take_snapshot(&self) -> PersistSnapshot`, `serialize_snapshot(snap: &PersistSnapshot) -> String`, `write_atomic(path: &Path, data: &str) -> io::Result<()>`）

- [ ] **Step 1: 在 `tests/user_words_unit.rs` 及各模块内编写失败测试**
  覆盖：
  - `Dict`：过滤非汉字（保留基本区+扩展 A/B/F+兼容表意汉字及 `〇` `U+3007`）与含 `:` 行；`word_cost(freq) = 9.3 - log10(1 + (freq > 0 ? freq : 100))`；`lookup_words` 在**截断前**按 `entry.cost - overlay_delta` 升序、同分音节数降序排列；`contains_word` 惰性集合命中准确；
  - `ModelIndex`：排除前导空白 Token 与不完整英文残片（`text == matched[0].ind`），同音归一化后按 **`(prob desc, token_id asc)`** 全序排列，`top.prob < 0.9` 时将概率最高的多音节最长匹配词提至首位，且 `pinyin_mass` 返回**未归一化**全词表概率和；
  - **Review Focus #3** `user_lexicon_v2_evict_before_insert_empty_ctx_prune_and_partial_corrupt_freqs`：
    1. 学习门禁 `2..=8` 字符且 `ci.trans(word).len() > 1`；`StackDelta(c) = 0.5 * min(1, log10(1 + c) / log10(101))`；
    2. `counts` 塞满 `16,384` 词后再 `observe_commit` 一个全新词（`count = 1`），验证**先淘汰** `(count asc, session_lru asc, word_utf8 asc)` 最小旧词**后插入**新词，刚学的新词 100% 存活；
    3. `ngrams` 每 `ctx` 上限 `8`、全局上限 `4,096`（按 `ctx + '\x01' + next` 淘汰）：当某个 `3` 字 `ctx` 下的唯一条目被全局淘汰删空时，**外层 `ngrams` 必须同步移除该空 `ctx` 键**，使后续查询正常回退命中 `2` 字/`1` 字尾缀 `1 + 0.05 * min(1, log10(1 + c) / 2)`；
    4. M32 `freqs` 拆分与局部容错：已在静态词库的词序列化进有序 `"freqs": {"词": count}`（为空时整键省略），未在静态词库的词进 `"words"`，加载时重叠词以 `freqs` 为准；当磁盘 JSON 的 `"freqs"` 含非法负数/字符串条目而 `"words"` 合法时，`load` 仅丢弃 `freqs` 段、完整保留 `words` 段，且**绝不改写原磁盘文件**；`serialize_snapshot -> load` 往返字节级确定性一致。
- [ ] **Step 2: 运行测试确认失败**
  Run: `cargo test -p llm-ime-be-core --test user_words_unit`
  Expected: FAIL。
- [ ] **Step 3: 实现 `dict.rs`、`model_index.rs`、`user_lexicon.rs`**
  `Dict::contains_word` 使用 `std::sync::OnceLock<HashSet<String>>` 实现无锁线程安全惰性初始化（支持持久化线程在 `core_mu` 外只读并发探测）。
- [ ] **Step 4: 运行测试与 Clippy 确认通过**
  Run: `cargo test -p llm-ime-be-core && cargo clippy -p llm-ime-be-core -- -D warnings`
  Expected: PASS。
- [ ] **Step 5: Commit**
  ```bash
  git add crates/llm-ime-be-core
  git commit -m "feat(be-core): implement static Dict DP, ModelIndex, and M13/M32 UserLexicon v2"
  ```

---

### Task 5 (Stage 2.2-4): `llm-ime-be-core` 英文词表、M33 驼峰/混输双态 DP、分层候选排序与 Linux 词典级 `replay_gate`

**Files:**
- Modify: `crates/llm-ime-be-core/src/lib.rs`
- Create: `crates/llm-ime-be-core/src/{english.rs, mixed_input.rs, mixed_candidates.rs, candidates.rs}`, `crates/llm-ime-be-core/tests/{mixed_input_test.rs, replay_dict_gate.rs}`

**Interfaces:**
- Consumes: `CharIndex`（Task 2）, `PinyinOptions`, `PinyinSegmentation`, `SegmentationKind`, `pinyin_segmentations`, `is_full_pinyin`（Task 3）, `Dict`, `ModelIndex`, `ModelMatch`, `UserLexicon`（Task 4）。
- Produces:
  - `EnglishLexicon`（`load(en_words_path: &Path) -> Result<Self, BeError>`, `contains(&self, word: &str) -> bool`, `prefix_matches(&self, prefix: &str, limit: usize) -> Vec<String>`, `has_prefix(&self, prefix: &str) -> bool`）
  - `MixedSegmentKind::{Pinyin, English, Literal}`, `MixedSegment`, `MixedSplit`, `ends_with_english_text(tail: &str) -> bool`
  - `split_mixed_input(keys: &str, op: &PinyinOptions, camel_case_english: bool, dict: &Dict, english: &EnglishLexicon, committed_tail: &str, strong_cn_probe: impl Fn(&str) -> bool) -> MixedSplit`
  - `RankedCandidate { pub word: String, pub score: f64, pub pinyin: Vec<String>, pub remain_keys: Vec<String>, pub preedit: String, pub consumed_keys: usize, pub model_prob: Option<f64>, pub model_sentence: bool }`
  - `SentenceCompletion { pub word: String, pub pinyin: Vec<String>, pub prob: f64 }`
  - `CandidateEngine`（`generate(...) -> Vec<RankedCandidate>`）, `build_mixed_candidates(...) -> Vec<RankedCandidate>`, `promote_homophone(...)`

- [ ] **Step 1: 在 `tests/mixed_input_test.rs` 与 `tests/replay_dict_gate.rs` 编写失败测试**
  覆盖：
  - 原 `mixed_input_test.cpp` 全量场景：M33 `camel_case_english = true` 时 `getUserName`、`XMLHttpRequest`、`myVar2` 整段保留原大小写 `Literal`（全大写 `XML` 仍按常规下沉；`camel_case_english = false` 时按大写边界切分）；`>= 6` 字符纯英文前缀捷径 `powershel -> powershell`；双态 DP 边界/偷字母奖惩与 30 个短英文词双重门控（无英文前文或命中 `>= 200,000` 词频中文简拼如 `my -> 没有`、`by -> 不要` 时保持拼音）；开启 `shuangpin` 时禁用混输切分；
  - **Review Focus #5** `candidates_skip_corrected_in_alt_dp_and_single_exit_ngram_boost`：
    1. 输入触发 `SegmentationKind::Corrected` 备选切分时，严格验证 `si >= 1` 备选整句 DP 循环**跳过** `Corrected`（对齐 `candidates.cpp:143` 真实行为），而主切分已由五级纠错替换时（如 `jign -> jing`、`shaung -> shuang`）仍正常产出整句/前缀/单字候选；
    2. `build_mixed_candidates` 多 run 仅对最后一个 `DictPathMargin <= 0.5` 的目标 run（或末 run）调用模型回调，且出口 `apply_ngram_boost` 全链路**仅乘 1 次**（绝不二次叠加 `1.05^2`）；
    3. `sort_tiered` 三层排序（Tier 0 全覆盖多音节 > Tier 1 多音节前缀 > Tier 2 单音节；同层 `score desc -> pinyin.len() desc -> V2=1 word UTF-8 asc`）+ `promote_homophone`（V2=1 提至 `1.05`，V2=0 提至 `1.0`）；
  - `replay_dict_gate.rs`：在 Linux 合成词典（或真实 `ms_dict.tsv`）上读取已提交的 `apps/backend-cpp/test/replay/cases.tsv` 与 `fixtures/user_words.json`，断言 11 条 `redline` 反污染红线 **`redline_fires == 0/11`** 且核心正向用例命中（当存在完整 `ms_dict.tsv` 时严格断言 `acc1 == 17/17`、`hit5 == 17/17`）。
- [ ] **Step 2: 运行测试确认失败**
  Run: `cargo test -p llm-ime-be-core --test mixed_input_test --test replay_dict_gate`
  Expected: FAIL。
- [ ] **Step 3: 实现 `english.rs`、`mixed_input.rs`、`mixed_candidates.rs`、`candidates.rs`**
  严格对齐 spec §7.1.2 第 6–7 条全部打分常数、V2 用户词保底分公式 `0.62 + 0.16 * min(1, log2(count / 3) / 4)`（`count >= 3` 非静态词，上限 `0.78`）及 `DedupeAndSort` 上限 `60`。
- [ ] **Step 4: 运行测试与 Clippy 确认通过**
  Run: `cargo test -p llm-ime-be-core && cargo clippy -p llm-ime-be-core -- -D warnings`
  Expected: PASS。
- [ ] **Step 5: Commit**
  ```bash
  git add crates/llm-ime-be-core
  git commit -m "feat(be-core): implement M33 mixed-input DP, tiered candidate ranking, and Linux replay gate"
  ```

---

### Task 6 (Stage 2.2-5): `llm-ime-be-core` 多会话编排、KV 快照、25% 滞回截断、6 步 `complete_sentence` 守卫与异步词库持久化

**Files:**
- Modify: `crates/llm-ime-be-core/src/lib.rs`
- Create: `crates/llm-ime-be-core/src/{orchestrator.rs, persist.rs, stats.rs}`, `crates/llm-ime-be-core/tests/context_and_persist_test.rs`

**Interfaces:**
- Consumes: `BackendSettings`, `PunctStyle`, `CharsetMode`, `WireCandidate`（Task 1 & Phase 1 `llm-ime-proto`）, Tasks 2–5 全部 `llm-ime-be-core` 模块。
- Produces:
  - `pub const COMPLETE_SENTENCE_MAX_STEPS: usize = 6;`, `pub const COMPLETE_SENTENCE_BUDGET: Duration = Duration::from_millis(100);`
  - `compute_retained_user_tokens(prompt_len: usize, n_ctx: u32) -> usize`
  - `DoubleRingBuffer<const CAP: usize = 4096>`, `InputLogSnapshot`, `EngineStatusSnapshot`, `UserDataSnapshot`, `ContextSnapshot`, `SessionSwitch`
  - `CommitReq { pub session_id: String, pub text: String, pub is_new: bool, pub update: bool, pub learn: bool }`, `CommitOutcome { pub committed_text: Option<String>, pub punct_style: PunctStyle }`
  - `LinguisticAssets`（只读共享 `Dict` + `CharIndex` + `CharsetConverter` + `EnglishLexicon`）
  - `BackendCore<E: InferenceEngine>`：
    - `new(engine: E, assets: Arc<LinguisticAssets>, settings: &BackendSettings, user_words_path: Option<PathBuf>) -> Result<Self, BeError>`
    - `query_candidates_wire(&self, session_id: &str, keys: &str, limit: u16, cancel: Option<&CancelToken>) -> Result<Option<(Vec<WireCandidate>, u32, PunctStyle)>, BeError>`（返回 `Ok(None)` 表示在 `complete_sentence` 中被 `CancelToken` 协作取消）
    - `candidates_full(&self, session_id: &str, keys: &str) -> Vec<RankedCandidate>`（内部固定传 `cancel: None`）
    - `commit(&self, req: CommitReq) -> CommitOutcome`（内部固定传 `cancel: None`）
    - `activate_session(&self, session_id: &str) -> SessionSwitch`, `reset_session(&self, session_id: &str) -> PunctStyle`, `apply_settings(&self, settings: &BackendSettings)`
    - `status(&self) -> EngineStatusSnapshot`, `user_data(&self) -> UserDataSnapshot`, `context_snapshot(&self) -> ContextSnapshot`, `input_log(&self) -> InputLogSnapshot`, `device_info(&self) -> DeviceInfo`, `context_size(&self) -> u32`, `context_slots(&self) -> u32`, `active_session_id(&self) -> String`, `session_count(&self) -> usize`
    - `flush_user_words_bounded(&self, timeout: Duration) -> bool`

- [ ] **Step 1: 在 `tests/context_and_persist_test.rs` 编写失败测试**
  覆盖：
  - **Review Focus #4** `complete_sentence_raii_rollback_cancel_isolation_and_hysteresis_degenerate_trim`：
    1. `complete_sentence` 最多执行 `6` 步单 Token `eval_next` 或 `100ms` 预算；无论正常完成、第 3 步触发 `CancelToken`（`query_candidates_wire` 返回 `Ok(None)`）、或 `MockInferenceEngine` 注入解码失败，RAII 守卫均将 `engine.n_past()` 回滚至 `restore_pos` 且 `last_result` 精确恢复为进入前分布；
    2. 即使会话 `CancelToken` 水位已置顶，`commit`、`candidates_full`（HTTP）、`trim_context_if_needed`、`activate_session`/`replay_session` 全部以 `cancel = None` 完整执行，KV 与 `committed_tail` 零截断零失步；
    3. 多会话切换：非活跃上限 `32` + `15 min` TTL、KV 快照上限 `4`；会话切回活跃且 `load_seq_state` 成功后**立即清空其缓存快照 `Vec<u8>`**（释放双倍内存）；注入损坏快照字节时 `load_seq_state` 清空 memory 并自动回退 `replay_session`（复用有效提示词前缀并在 UTF-8 边界截断回放）；
    4. `compute_retained_user_tokens`：常规窗口（如 `n_ctx = 4096`）超过 `floor((n_ctx - 64) * 0.9)` 触发截断，目标 `max(max_count / 4, prompt_len + 512)` 并受滞回上限 `trigger - max(128, max_count / 5)` 约束，截断后下一次提交绝不立即二次触发；退化窗口（`prompt_len > safe_ceiling`）返回 `room / 2` 且永不截断系统提示词；单次超大文本提交先预截断再保留 UTF-8 对齐尾缀，`eval_next` 失败的 `update = true` 提交自动回滚 `last_context`；
  - **Review Focus #3** `persist_lock_order_persist_write_before_core_and_backoff_rearm`：
    1. 在写盘钩子持有 `persist_write_mu` 阻塞期间，主线程并发执行 `commit` 与 `query_candidates_wire`（获取 `core_mu`）在 `< 5ms` 内无阻塞完成，且并发调用 `flush_user_words_bounded(Duration::from_millis(30))` 有界超时返回 `false` 绝不死锁；
    2. 模拟磁盘连续写失败 `8` 次后按指数退避暂停重试，再次学入新词时自动清零失败计数重新唤醒刷盘；`Drop` 时自动完成最终刷盘。
- [ ] **Step 2: 运行测试确认失败**
  Run: `cargo test -p llm-ime-be-core --test context_and_persist_test`
  Expected: FAIL。
- [ ] **Step 3: 实现 `stats.rs`、`persist.rs`、`orchestrator.rs`**
  系统提示词使用逐字对齐的 `kBasePrompt` + Top-50 用户词（V2=1 过滤静态词库重复词），默认单次评估提示词（仅 `LLM_IME_PROMPT_DEDUP=0` 时双份）；严格维护 `persist_write_mu -> core_mu` 单向锁序。
- [ ] **Step 4: 运行 Workspace 全量单测与 Clippy 确认通过**
  Run: `cargo test --workspace && cargo clippy --workspace -- -D warnings`
  Expected: PASS。
- [ ] **Step 5: Commit**
  ```bash
  git add crates/llm-ime-be-core
  git commit -m "feat(be-core): implement multi-session KV orchestrator, 25% hysteresis trim, and lock-ordered async persistence"
  ```

---

### Task 7 (Stage 2.3-1): `apps/backend-rs` 脚手架、`SO_EXCLUSIVEADDRUSE` 端口扫描与 5 级 HTTP 预路由安全守卫

**Files:**
- Modify: `Cargo.toml`
- Create: `apps/backend-rs/Cargo.toml`, `apps/backend-rs/src/{lib.rs, main.rs}`, `apps/backend-rs/src/http/{mod.rs, guard.rs, bind.rs}`, `apps/backend-rs/tests/http_guard_test.rs`

**Interfaces:**
- Consumes: `llm-ime-proto`, `llm-ime-be-core`（Tasks 1–6）。
- Produces:
  - `http::guard::{is_ipv4_literal, is_loopback_address, is_local_origin, is_allowed_host, loopback_bind_host}`
  - `http::guard::GuardConfig { pub bound_port: u16, pub shared_secret: Option<String> }`, `pre_routing_guard_middleware`（Axum middleware）
  - `http::bind::bind_exclusive_loopback_range(requested_host: &str, start_port: u16) -> io::Result<(tokio::net::TcpListener, String, u16)>`（Windows 下通过 `socket2` 设置 `SO_EXCLUSIVEADDRUSE`，扫描 `start_port..=min(start_port.saturating_add(100), 65535)`）

- [ ] **Step 1: 在 `apps/backend-rs/tests/http_guard_test.rs` 编写失败测试（移植全部 `http_api_guard_test.cpp` + 实套接字校验）**
  覆盖 **Review Focus #5** `http_five_stage_guard_dns_rebinding_cors_and_ime_bearer_auth`：
  - 纯函数完备集：`loopback_bind_host` 将 `"0.0.0.0"`、`"::1"`、`"192.168.1.5"`、`"127.evil.com"` 全部归一为 `"127.0.0.1"`，仅保留 `"localhost"` 与合法 `127.a.b.c`；`is_loopback_address` 接受 `127.0.0.0/8`、`::1`、`::ffff:127.0.0.1`，拒绝局域网 IP；`is_allowed_host` 大小写不敏感匹配 `localhost:<port>` 与 `127.a.b.c:<port>`，拒绝缺端口（默认 80）、错端口、`evil.com:<port>` 及 `[::1]:<port>`；`is_local_origin` 仅接受小写 `http://127.0.0.1:` 与 `http://localhost:` 前缀（拒绝 `https://`、大写 `HTTP://`、缺冒号端口）；
  - 真实本地 TCP 套接字请求测试：① 所有 2xx/4xx 响应均含 `Vary: Origin`，且 401/403 拒绝响应带 `Connection: close` 与 `application/json; charset=utf-8` `{"error": ...}`；② 伪造 `Host: evil.com` 或 `Host: 127.0.0.1:9999` 返回 `403`；③ 无 `Origin` 头的请求正常返回 `200` 且**绝不包含** `Access-Control-Allow-Origin` 头；带 `Origin: http://localhost:5173` 原样回显 `ACAO`；带 `Origin: https://evil.example` 返回 `403`（含 `OPTIONS` 预检同样在阶段 3 被 `403` 拦截）；④ 合法 `OPTIONS` 返回 `204` + `Access-Control-Allow-Methods: GET, POST, OPTIONS` + `Access-Control-Allow-Headers: Content-Type, Authorization`；⑤ 配置 `shared_secret` 后 `/api/ime/*` 缺省或错误 `Authorization` 返回 `401`（`{"error": "IME 接口未授权"}`），正确 `Bearer <secret>` 放行，而 `/api/status` 不受 `shared_secret` 限制；⑥ 端口已被占用时 `bind_exclusive_loopback_range` 自动顺延绑定下一空闲端口。
- [ ] **Step 2: 在 Linux 下以 `--no-default-features` 运行测试确认失败**
  Run: `cargo test -p llm-ime-backend --no-default-features --test http_guard_test`
  Expected: FAIL。
- [ ] **Step 3: 建立 `apps/backend-rs`（`default = ["llama-ffi"]`）并实现 `http/{guard, bind}.rs`**
  Windows `#[cfg(windows)]` 分支在 `socket2::Socket` `bind` 前调用 raw `setsockopt(SOL_SOCKET, SO_EXCLUSIVEADDRUSE, 1)`（不设 `SO_REUSEADDR`）；非 Windows 分支直接创建非阻塞 `TcpListener`。注意保持根 `Cargo.toml` 的 `default-members` 仍为 3 个纯算法包。
- [ ] **Step 4: 验证 Linux 实套接字测试与 Windows 跨目标 Clippy 均通过**
  Run: `cargo test -p llm-ime-backend --no-default-features --test http_guard_test && cargo clippy -p llm-ime-backend --no-default-features --tests --target x86_64-pc-windows-msvc -- -D warnings`
  Expected: PASS（0 warnings）。
- [ ] **Step 5: Commit**
  ```bash
  git add Cargo.toml Cargo.lock apps/backend-rs
  git commit -m "feat(backend-rs): add exclusive loopback port scanner and 5-stage HTTP pre-routing guard"
  ```

---

### Task 8 (Stage 2.3-2): `apps/backend-rs` Axum 全量 17 条 HTTP 路由、`SettingsChanged` 广播通知与 250ms 退出刷盘

**Files:**
- Modify: `apps/backend-rs/src/http/mod.rs`
- Create: `apps/backend-rs/src/http/{state.rs, discovery.rs, routes_admin.rs, routes_ime.rs}`, `apps/backend-rs/tests/http_routes_test.rs`

**Interfaces:**
- Consumes: `BackendSettings`, `BackendSettingsPatch`, `ModelCatalog`, `scan_model_catalog`, `resolve_next_model`, `merge_env_file_lines`, `remove_env_file_entry`, `ServerDiscovery`（`llm-ime-proto`）, `BackendCore`, `InferenceEngine`, `DeviceInfo`（`llm-ime-be-core`）, `GuardConfig`, `pre_routing_guard_middleware`（Task 7）。
- Produces:
  - `SettingsSnapshot { pub epoch: u64, pub backend: BackendSettings, pub frontend: FrontendSettings }`
  - `SettingsHub`（线程安全持有 `BackendSettings` + `settings.json` 路径 + 单调递增 `epoch: u64` + `tokio::sync::watch::Sender<SettingsSnapshot>`，统一供 HTTP `POST /api/settings` 与管道 `PatchSettings` 原子落盘并广播）
  - `AppState<E: InferenceEngine>`, `build_http_router<E: InferenceEngine>(state: Arc<AppState<E>>) -> axum::Router`
  - `discovery::{write_discovery_atomic, remove_discovery_if_owned}`

- [ ] **Step 1: 在 `apps/backend-rs/tests/http_routes_test.rs` 编写失败测试**
  基于 `BackendCore<MockInferenceEngine>` 启动真实本地 HTTP 服务，覆盖 **Review Focus #5 & #3** `http_all_17_routes_hidden_status_fields_and_250ms_quit_flush`：
  - `GET /api/status`：必含 `readyAt`、`userWordCount`、`contextTokenCount`、`lastCandidateCount`、`ziCount`、`port`、`url`、**`pid`（`> 0`）**、**`instanceId`（非空字符串）** 与 `device { kind, name, backend, available, openvinoDevice? }`；
  - `GET /api/devices`：返回 `cpu`/`igpu`/`npu`/`dgpu` 4 项真实可用态数组（`cpu` 可用，`igpu` 探测 Vulkan `IGPU=2`，`dgpu` 优先 CUDA 其次 Vulkan `GPU=1`，`npu` `available: false` 且 `note: "暂不支持 NPU 推理"`）；
  - `GET /api/models`：返回 `catalogDir`、`models[] { id, name, sizeBytes, isDefault, current }`、`defaultId`、`current { path, id }`、`next { path, id, source }`、`sessionEnvPath`、`packageEnvPath`（空/缺失目录附带 `error`）；
  - `GET /api/settings` & `POST /api/settings`：非法 PATCH（如 `contextSlots: 2`、`pageSize: 0`、未知模型 `"ghost.gguf"`）返回 `400` 且磁盘 `settings.json` 与 `backend-launch.env` 零改动；合法更新 `device`/`contextSize`/`model`（含 `model: ""` 清除 `LLM_IME_MODEL` 行）原子写入 `settings.json` 与会话 `backend-launch.env`，返回精确的 `deviceSync`/`contextSync`/`modelSync`，并使 `SettingsHub` 的 `watch::Receiver` 收到递增 `epoch` 的新快照；
  - `POST /api/backend/restart`（无 `runtime/backend-launch.txt` 时返回 `409`）与 `POST /api/quit-for-update?spawn=0`（返回 `{"quitting": true, "spawn": false, "relaunched": false}`）：注入未刷盘脏用户词后调用退出路由（测试中用可观测退出回调替代 `process::exit(0)`），断言退出回调触发前 `user-words.json` 已在 250ms 有界刷盘内落盘且所属 `runtime/server.json` 已被清理（非本 `instanceId` 的发现文件保持不动）；
  - `POST /api/candidates`、`POST /api/commit`（空 `text` 返回 `400` `{"error": "未提供文本内容"}`）、`GET /api/userdata`、`GET /api/context`（含 `sessionId`、`words`、`context[] { t, token }`）、`GET /api/inputlog`、`POST /api/learntext`；
  - `/api/ime/{session, warmup, candidates, commit, reset, health}`：校验 `expiresAt: null`、`warmup` 的 `activated`/`restoredFromSnapshot`/`tookMs`/`totalMs`/`activeSessionId`/`sessionCount`、`health` 的 `status: "ok"`/`sessionTtlMs`（支持 `LLM_IME_SESSION_TTL_MS` / `LIME_SESSION_TTL_MS`），缺 `sessionId` 返回 `400` `{"error": "sessionId 必填"}`；
  - 静态资源：存在 `web_dist/index.html` 与 `assets/app.js` 时分别正确响应 `200`，缺失 `index.html` 时回退 `503` 纯文本提示。
- [ ] **Step 2: 运行测试确认失败**
  Run: `cargo test -p llm-ime-backend --no-default-features --test http_routes_test`
  Expected: FAIL。
- [ ] **Step 3: 实现 `http/{state, discovery, routes_admin, routes_ime, mod}.rs`**
  所有阻塞式引擎推理或文件写入通过 `tokio::task::spawn_blocking`（或受控同步执行）隔离，严禁传 `CancelToken`；退出流程严格按「刷出 HTTP 响应 -> 异步等待至多 500ms 窗口内先调 `flush_user_words_bounded(Duration::from_millis(250))` -> `remove_discovery_if_owned()` -> 退出触发器」执行。
- [ ] **Step 4: 验证 Linux 17 路由测试与 Windows 跨目标 Clippy 均通过**
  Run: `cargo test -p llm-ime-backend --no-default-features && cargo clippy -p llm-ime-backend --no-default-features --tests --target x86_64-pc-windows-msvc -- -D warnings`
  Expected: PASS。
- [ ] **Step 5: Commit**
  ```bash
  git add Cargo.lock apps/backend-rs
  git commit -m "feat(backend-rs): implement all 17 Axum HTTP routes, SettingsHub broadcast, and 250ms exit flush"
  ```

---

### Task 9 (Stage 2.4-1): `crates/llm-ime-llama` 37 函数 C FFI、ABI 布局校验与两阶段设备管理器（Option A: CPU / Vulkan / CUDA）

**Files:**
- Modify: `Cargo.toml`, `apps/backend-rs/Cargo.toml`
- Create: `crates/llm-ime-llama/{Cargo.toml, build.rs}`, `crates/llm-ime-llama/src/{lib.rs, ffi.rs, device.rs, engine.rs}`, `crates/llm-ime-llama/tests/abi_and_device_test.rs`

**Interfaces:**
- Consumes: `DevicePreference`（`llm-ime-proto` Task 1）, `InferenceEngine`, `CancelToken`, `TokenId`, `KvPos`, `DeviceKind`, `DeviceBackend`, `DeviceInfo`（`llm-ime-be-core` Task 2）。
- Produces:
  - `prepare_device_env(pref: DevicePreference)`（**阶段 1**：`llama_backend_init` 前调用，仅记录偏好，**零 FFI 设备查询与静态缓存**）
  - `LlamaBackendGuard`（`init() -> Self`，构造调 `llama_backend_init()`，`Drop` 调 `llama_backend_free()`）
  - `BackendDeviceEntry { pub index: usize, pub name: String, pub description: String, pub dev_type: u32 }`（精确对应 `ggml-backend.h`: `CPU = 0`, `GPU = 1`, `IGPU = 2`）
  - `resolve_device_from_registry(pref: DevicePreference, entries: &[BackendDeviceEntry]) -> (DeviceInfo, Option<usize>, i32)`（纯逻辑选择器：返回解析后的 `DeviceInfo`、锁定的设备索引及 `n_gpu_layers`，可在 Linux 无 `.lib` 下 100% 单测）
  - `resolve_and_pin_device(_guard: &LlamaBackendGuard, pref: DevicePreference) -> ResolvedDevice`, `enumerate_device_statuses(_guard: &LlamaBackendGuard, active: &DeviceInfo) -> [DeviceInfo; 4]`（**阶段 2**：`llama_backend_init` 后实时遍历 `ggml_backend_dev_count()`）
  - `LlamaEngineOptions { pub model_path: PathBuf, pub resolved_device: ResolvedDevice, pub context_size: u32, pub threads: i32 }`, `LlamaEngine`（实现 `InferenceEngine`）

- [ ] **Step 1: 在 `crates/llm-ime-llama/tests/abi_and_device_test.rs` 编写失败测试**
  覆盖：
  - ABI 静态布局断言：`size_of` 与关键字段 `offset_of!` 校验 `llama_model_params`（含 `devices`、`n_gpu_layers`、`use_mmap`）、`llama_context_params`（含 `n_ctx`、`n_batch`、`n_ubatch`、`n_seq_max`、`n_threads`）及 `llama_chat_message`（`role`、`content`）与固定提交 `1579b02545274244eb159d204218d8dfab37baf0` x64 ABI 精确一致；
  - **Review Focus #1** `two_phase_device_init_fixes_dl_cuda_and_auto_falls_back_to_cpu_without_gpu`:
    1. 模拟 `GGML_BACKEND_DL=ON` 动态加载时序：阶段 1 `prepare_device_env(DevicePreference::DGpu)` 不触碰任何设备缓存；阶段 2 传入动态注册后的 `[CPU (0), Vulkan0 (IGPU=2), CUDA0 (GPU=1)]` 注册表，`resolve_device_from_registry(DGpu, ...)` 精确选中 `CUDA0`（`backend == Cuda`、`n_gpu_layers = 999`）；当无 `CUDA*` 但有 `Vulkan0 (GPU=1)`（如 AMD 独显或未装 CUDA Runtime）时，`DGpu` 选中 `Vulkan0`（`backend == Vulkan`、`n_gpu_layers = 999`）；均不可用时优雅回退 `Cpu`（`"CPU (dGPU unavailable, fallback)"`、`n_gpu_layers = 0`）；
    2. `IGpu` 选中 `Vulkan` (`IGPU=2`)，无则优雅回退 `Cpu`（`"CPU (iGPU/Vulkan unavailable, fallback)"`）；`Npu` 暂不支持直接回退 `Cpu`（`"CPU (NPU unsupported, fallback)"`）；
    3. `Auto` 按 `Vulkan IGPU(2) -> CUDA GPU(1) -> Vulkan GPU(1) -> Cpu(0)` 优先级选择，全无 GPU 时锁回 `CPU` 设备（`n_gpu_layers = 0`）；
    4. `enumerate_device_statuses` 如实报告 `cpu.available = true`、`igpu.available = is_vulkan_igpu`、`dgpu.available = is_cuda_dgpu || is_vulkan_dgpu`（优先 CUDA）、`npu.available = false`（附 `note: "暂不支持 NPU 推理"`）；
  - **Review Focus #4** `eval_next_chunked_cancel_rolls_back_kv_atomically`：对分块 batch 解码器注入第 2 个 chunk 处的 `CancelToken` 触发或 `llama_process != 0` 错误，断言立即执行 `seq_rm(base_pos, -1)`、`n_past()` 恢复为 `base_pos` 且返回 `None`。
- [ ] **Step 2: 验证测试失败**
  Run: `cargo test -p llm-ime-llama --no-default-features`
  Expected: FAIL。
- [ ] **Step 3: 实现私有 `ffi.rs`（精确 37 函数 + 9 类型）、`device.rs`、`engine.rs` 与 `build.rs`**
  - 私有 `mod ffi` 严格仅声明 **9 个类型**（按值 `llama_model_params`, `llama_context_params`, `llama_chat_message`；不透明句柄 `llama_model`, `llama_context`, `llama_vocab`, `llama_batch_ext`, `llama_memory_t`, `ggml_backend_dev_t`）与 **37 个 C 函数**：`llama_backend_init`, `llama_backend_free`, `ggml_backend_dev_count`, `ggml_backend_dev_get`, `ggml_backend_dev_name`, `ggml_backend_dev_description`, `ggml_backend_dev_type`, `llama_model_default_params`, `llama_model_load_from_file`, `llama_model_free`, `llama_model_get_vocab`, `llama_vocab_n_tokens`, `llama_context_default_params`, `llama_init_from_model`, `llama_free`, `llama_n_ctx_seq`, `llama_n_batch`, `llama_n_seq_max`, `llama_tokenize`, `llama_detokenize`, `llama_token_to_piece`, `llama_model_meta_val_str`, `llama_chat_apply_template`, `llama_batch_ext_init`, `llama_batch_ext_free`, `llama_batch_ext_clear`, `llama_batch_ext_add_token`, `llama_batch_ext_set_pos`, `llama_batch_ext_set_output_logits`, `llama_process`, `llama_get_logits_ith`, `llama_get_memory`, `llama_memory_clear`, `llama_memory_seq_rm`, `llama_state_seq_get_size`, `llama_state_seq_get_data`, `llama_state_seq_set_data`。
  - `crates/llm-ime-llama/Cargo.toml` 设 `default = ["link-llama"]`：关闭 `link-llama` 时仅编译 ABI 结构体布局与纯设备/分块逻辑以便 Linux 直接运行 `cargo test -p llm-ime-llama --no-default-features`；开启 `link-llama` 时 `build.rs` 从 `LLM_IME_LLAMA_BUILD_DIR`（或 `.tools/llama-cpp-vulkan-cuda-build` -> `llama-cpp-vulkan-build` -> `llama-cpp-cuda-build` -> `llama-cpp-master-build`）解析并输出 `cargo:rustc-link-lib=llama`、`ggml`、`ggml-base`。`LlamaEngine` 严禁调用 `llama_log_set`；`llama_model_meta_val_str` 采用两趟动态缓冲区探测（完整支持 MiniCPM5-1B 的 9,062 字节 `tokenizer.chat_template`）；`params.devices` 指向 `LlamaEngine` 持有的 `[ggml_backend_dev_t; 2]`（`[dev, null]`）保证生命周期安全；`load_seq_state` 入口与失败时均清空 memory 并置 `n_past = 0`。
- [ ] **Step 4: 验证 Linux ABI/设备测试与 Clippy 通过**
  Run: `cargo test -p llm-ime-llama --no-default-features && cargo clippy -p llm-ime-llama --no-default-features --tests -- -D warnings`
  Expected: PASS。
- [ ] **Step 5: Commit**
  ```bash
  git add Cargo.toml Cargo.lock crates/llm-ime-llama apps/backend-rs/Cargo.toml
  git commit -m "feat(llama): bind 37 llama.cpp 1579b025 C APIs and implement two-phase 4-device manager"
  ```

---

### Task 10 (Stage 2.4-2): `apps/backend-rs` Windows 纯 `LIM2` 管道服务端、默认 AppContainer 安全描述符、`ClientTrust` 鉴权、`watch` 背压合并与启动五步曲

**Files:**
- Modify: `apps/backend-rs/src/{lib.rs, main.rs}`
- Create: `apps/backend-rs/src/pipe/{mod.rs, security.rs, server.rs}`, `apps/backend-rs/src/startup.rs`, `apps/backend-rs/tests/pipe_lim2_security_and_cancel_test.rs`

**Interfaces:**
- Consumes: `ClientFrame`, `ClientMsg`, `ServerFrame`, `ServerResp`, `ServerPush`, `RpcError`, `RpcErrorCode`, `encode_lim2_frame`, `decode_lim2_header`, `decode_lim2_payload`（Phase 1 `llm-ime-proto` Task 2）, `BackendCore`, `CancelToken`（Task 6）, `SettingsHub`, `SettingsSnapshot`, `AppState`（Task 8）, `prepare_device_env`, `LlamaBackendGuard`, `resolve_and_pin_device`, `LlamaEngine`（Task 9）。
- Produces:
  - `ClientTrust::{MediumOrHigher, LowOrAppContainer}`
  - `pipe::security::build_lim2_pipe_security_descriptor()`（Windows：DACL 精确 3 条 ACE `TokenUser:GA` + `S-1-5-18:GA` + `S-1-15-2-1:(FILE_GENERIC_READ | FILE_GENERIC_WRITE)` + SACL `S:(ML;;NW;;;LW)`，**零 `WD`**）
  - `pipe::security::determine_client_trust(pipe_handle: HANDLE) -> ClientTrust`（RAII `RevertToSelf` 守卫 + `ImpersonateNamedPipeClient` + `TokenIntegrityLevel`/`TokenIsAppContainer`，异常默认回退 `LowOrAppContainer`）
  - `pipe::server::serve_lim2_connection<E, R, W>(reader: R, writer: W, trust: ClientTrust, core: Arc<BackendCore<E>>, settings_hub: Arc<SettingsHub>, cancel_map: Arc<SessionCancelMap>)`（跨平台泛型读写分离循环，Linux 用 `tokio::io::duplex` 单测，Windows 用 `tokio::net::windows::named_pipe::NamedPipeServer` 驱动）
  - `startup::run_backend_main() -> ExitCode`（完整启动五步曲，含 `LLM_IME_WAIT_PID` 20s 交接与 `LLM_IME_PRECOMPILE=1` OpenVINO 预编译退场）

- [ ] **Step 1: 在 `apps/backend-rs/tests/pipe_lim2_security_and_cancel_test.rs` 编写失败测试**
  覆盖 **Review Focus #2**：`lim2_pipe_acl_has_no_wd_enforces_low_il_permission_denied_coalesces_watch_pushes_and_cancels_on_eof`：
  - 跨平台 `tokio::io::duplex` 全双工协议与并发测试（Linux + Windows 均执行）：
    1. **`ClientTrust` 权限矩阵**：当 `trust == ClientTrust::LowOrAppContainer` 时，发送 `ClientMsg::PatchSettings` 与 `ClientMsg::ResetSession` 均返回 `ServerFrame::Response { result: Err(RpcError { code: RpcErrorCode::PermissionDenied, .. }), .. }` 且 `SettingsHub` 与会话上下文毫发无损；同一 `LowOrAppContainer` 连接发送 `Hello`、`GetSettings`、`Ping`、`QueryCandidates`、`CancelGeneration` 与 `Commit { learn: true, .. }` 全部成功且新词被正常记入 `UserLexicon`；`MediumOrHigher` 连接调用 `PatchSettings` 成功更新并向其他连接推送 `ServerFrame::Push(SettingsChanged)`；
    2. **`watch` 背压合并防死锁**：连接 A 的客户端故意停止读取（模拟被挂起的后台 UWP 窗口，读写缓冲上限设为 `1024` 字节），此时连续触发 `200` 次 `SettingsHub` 设置变更广播；断言连接 B 的 `QueryCandidates` / `Commit` 与最新一次 `SettingsChanged` 推送全程 `< 50ms` 正常往返、零阻塞，连接 A 恢复读取后立即收到合并后的最新 `epoch == 200` 快照；
    3. **带内 `CancelGeneration` 与 EOF 零轮询取消**：`MockInferenceEngine` 慢速分块解码第 `1` 代 `QueryCandidates` 期间，同连接写入 `CancelGeneration { up_to_generation: 1 }` + 第 `2` 代 `QueryCandidates`，断言第 `1` 代立即返回 `ServerResp::Cancelled { generation: 1 }`、第 `2` 代返回完整 `ServerResp::Candidates`；另一连接在慢解码中途直接关闭写端触发 EOF，断言在途解码立即被 `disconnected` 标志中止回滚；
  - `#[cfg(windows)]` 内核安全描述符与首实例测试：① 解析 `build_lim2_pipe_security_descriptor()` 生成的 SDDL/DACL，断言包含 `LW` 低完整性标签、包含 `S-1-15-2-1` 且其访问掩码精确等于 `FILE_GENERIC_READ | FILE_GENERIC_WRITE`（不含 `WRITE_DAC`/`WRITE_OWNER`/`GENERIC_ALL`）、且 **0 条 `WD`（Everyone）ACE**；② 同一管道路径启动第二个 `first_pipe_instance(true)` 服务端立即被 `ERROR_ACCESS_DENIED` 拒绝；③ 使用 `CreateRestrictedToken` / Low-IL 模拟令牌连接真实命名管道，实测 `PatchSettings` 返回 `PermissionDenied`。
- [ ] **Step 2: 运行 Linux 测试与 Windows 跨目标检查确认失败**
  Run: `cargo test -p llm-ime-backend --no-default-features --test pipe_lim2_security_and_cancel_test`
  Expected: FAIL。
- [ ] **Step 3: 实现 `pipe/{security, server, mod}.rs`、`startup.rs` 与 `main.rs`**
  严禁在 `pipe::server` 中引入任何 `LIM1`/MessagePack 或行 JSON 分支；首实例命名管道监听就绪后才调用 `write_discovery_atomic` 发布 `runtime/server.json`；`LLM_IME_PRECOMPILE=1` 在完成 `commit("你好", learn=false)` + `candidates("nihao")` 后显式 drop `LlamaEngine` 与 `LlamaBackendGuard`（调 `llama_backend_free()`）并以 `0` 退出。
- [ ] **Step 4: 验证 Linux 测试与 Windows 跨目标 Clippy 均通过**
  Run: `cargo test -p llm-ime-backend --no-default-features && cargo clippy -p llm-ime-backend --no-default-features --tests --target x86_64-pc-windows-msvc -- -D warnings`
  Expected: PASS（0 warnings）。
- [ ] **Step 5: Commit**
  ```bash
  git add apps/backend-rs
  git commit -m "feat(backend-rs): add pure LIM2 pipe server, S-1-15-2-1+LW ACL, ClientTrust auth, and startup lifecycle"
  ```

---

### Task 11 (Stage 2.4-3): `scripts/build-llama-rs.ps1`、`scripts/build-backend-rs.ps1` 多变体构建暂存脚本与双平台 CI 扩展

**Files:**
- Create: `scripts/build-llama-rs.ps1`, `scripts/build-backend-rs.ps1`
- Modify: `.github/workflows/rust-ci.yml`

**Interfaces:**
- Consumes: `apps/backend-rs`（`llm_ime_backend.exe`）与 `.tools/llama-cpp-*-build` 预构建树。
- Produces:
  - `pwsh -NoProfile -File scripts/build-llama-rs.ps1 [-Variant vulkan-cuda|vulkan|cuda] [-CudaArch <arch>] [-BuildSuffix <string>] [-Parallel <int>]`
  - `pwsh -NoProfile -File scripts/build-backend-rs.ps1 [-Variant vulkan-cuda|vulkan|cuda] [-BuildSuffix <string>] [-Configuration Release|Debug] [-ToolsRoot <dir>] [-SkipTests]`

- [ ] **Step 1: 编写纯 ASCII `scripts/build-llama-rs.ps1` 与 `scripts/build-backend-rs.ps1`（决策 `2B` + **Option A**）**
  实现：
  1. `scripts/build-llama-rs.ps1`：纯 ASCII，基于 `.tools/llama-cpp-master` 编译 `llama.cpp`，固定 `-DGGML_BACKEND_DL=ON -DGGML_CPU_ALL_VARIANTS=ON -DGGML_NATIVE=OFF -DGGML_OPENVINO=OFF`，按 `-Variant` 设置 `-DGGML_VULKAN=<ON|OFF>` 与 `-DGGML_CUDA=<ON|OFF>`（默认 `vulkan-cuda`）；
  2. `scripts/build-backend-rs.ps1`：参数默认 `-Variant vulkan-cuda`、`-BuildSuffix ""`、`-Configuration Release`；按 `-Variant` 解析 `.tools` 预构建 `llama.cpp` 目录（`vulkan-cuda` -> `llama-cpp-vulkan-cuda$BuildSuffix-build`；`vulkan` -> `llama-cpp-vulkan$BuildSuffix-build`；`cuda` -> `llama-cpp-cuda$BuildSuffix-build`），导出 `LLM_IME_LLAMA_BUILD_DIR` 执行 `cargo build -p llm-ime-backend`；
  3. 对产出的 `llm_ime_backend.exe` 执行 `Test-DiagMarkers`（代码页 28591 + UTF-16LE 扫描 10 条禁用标记，任一命中立即 `throw`）；
  4. 将 `llm_ime_backend.exe`、`llama.dll`、`ggml.dll`、`ggml-base.dll`、`ggml-cpu-*.dll` 及变体对应后端插件（`vulkan-cuda` 必须同时暂存 **`ggml-vulkan.dll`** 与 **`ggml-cuda.dll`**）暂存至 `apps/backend-cpp/build-$Variant$BuildSuffix/`，**显式过滤并断言目标目录中不存在 `openvino.dll`、`tbb12.dll` 及 `*.pdb`**；当 `-Variant vulkan-cuda` 且 `-BuildSuffix ""` 时同步镜像至 `apps/backend-cpp/build/`（保持 `apps/backend-cpp/**` 追踪文件 0 改动）；
  5. 未传 `-SkipTests` 时运行 `cargo test --workspace`、`cargo test -p llm-ime-llama --no-default-features` 与 `cargo test -p llm-ime-backend --no-default-features`。
- [ ] **Step 2: 更新 `.github/workflows/rust-ci.yml`**
  在 `linux-fast-verify` Job 中增补：`cargo test -p llm-ime-llama --no-default-features`、`cargo test -p llm-ime-backend --no-default-features`、以及 `cargo clippy -p llm-ime-backend --no-default-features --tests --target x86_64-pc-windows-msvc -- -D warnings`。
- [ ] **Step 3: 在 Linux 开发机验证新增 CI 命令集与历史目录零改动**
  Run:
  ```bash
  cargo test --workspace
  cargo test -p llm-ime-llama --no-default-features
  cargo test -p llm-ime-backend --no-default-features
  cargo clippy -p llm-ime-backend --no-default-features --tests --target x86_64-pc-windows-msvc -- -D warnings
  git diff --exit-code -- apps/ime apps/backend-cpp
  ```
  Expected: 全部退出码 `0`（0 warnings，0 diff）。
- [ ] **Step 4: Commit**
  ```bash
  git add scripts/build-llama-rs.ps1 scripts/build-backend-rs.ps1 .github/workflows/rust-ci.yml
  git commit -m "ci(backend-rs): add vulkan-cuda build-llama-rs.ps1, build-backend-rs.ps1, and CI checks"
  ```

---

### Task 12 (Stage 2.5-1): 零依赖 Node `LIM2` 客户端（`scripts/lib/lim2-client.mjs`）与 3 个管道工具脚本迁移

**Files:**
- Modify: `crates/llm-ime-proto/tests/lim2_golden.rs`
- Create: `scripts/lib/lim2-client.mjs`
- Modify: `scripts/energy-hwinfo/pipe-workload.mjs`, `scripts/test-pipe-protocol.mjs`, `scripts/test-pipe.mjs`

**Interfaces:**
- Consumes: `llm_ime_proto::lim2` 帧头 `[b"LIM2", u32 LE]` 与 `postcard` v1 ULEB128 编码契约（Phase 1 Task 2）。
- Produces:
  - `scripts/lib/lim2-client.mjs`：导出 `encodeLim2ClientFrame(reqId, msg)`、`decodeLim2ServerFrame(payloadBuf)`、`Lim2Client`（基于单一持久 `node:net` 双工连接，支持 `connect(pipePath)`、`hello({ sessionId, warmup })`、`queryCandidates({ sessionId, generation, rawKeys, limit })`、`cancelGeneration({ sessionId, upToGeneration })`、`commit({ sessionId, text, isNew, update, learn })`、`getSettings()`、`ping()`、`close()`，自动剥离并缓存穿插到达的 `ServerFrame::Push(SettingsChanged)`）。

- [ ] **Step 1: 在 `crates/llm-ime-proto/tests/lim2_golden.rs` 编写 Rust ↔ Node 黄金字节双向对账失败测试**
  通过 `std::process::Command::new("node")` 调用 `scripts/lib/lim2-client.mjs` 的自检入口：验证 Node 编码的 `Hello`、`QueryCandidates`、`CancelGeneration`、`Commit`、`GetSettings`、`Ping` 帧字节与 Rust `encode_lim2_frame` **逐字节 100% 相等**，且 Rust 编码的 `Welcome`、`Candidates`（含多字节中文 UTF-8 与 `PunctStyle`）、`Cancelled`、`Committed`、`Push(SettingsChanged)`、`Err(RpcError { code: PermissionDenied, .. })` 被 Node `decodeLim2ServerFrame` 精确还原。
- [ ] **Step 2: 运行测试确认失败**
  Run: `cargo test -p llm-ime-proto --test lim2_golden`
  Expected: FAIL（`scripts/lib/lim2-client.mjs` 尚未创建）。
- [ ] **Step 3: 实现 `scripts/lib/lim2-client.mjs` 并迁移 3 个 `.mjs` 脚本（决策 `3A`）**
  - `scripts/energy-hwinfo/pipe-workload.mjs`：保持 `--pipe` / `--sec` CLI 参数与末尾输出的 `{ chars, rounds, candP50, candP95, commitP50, commitP95 }` JSON schema 完全不变，改为复用**单一持久 `Lim2Client` 连接**（零每轮重连与子进程派生噪声）；
  - `scripts/test-pipe-protocol.mjs`：保持 `--keys` / `--rounds` 参数，验证持久 `LIM2` 连接握手、`QueryCandidates`、带内 `CancelGeneration`、`Commit` 与 P50/P95 往返耗时及帧字节体积；
  - `scripts/test-pipe.mjs`：迁移为 `Lim2Client` 快速冒烟（`hello` -> `nihao`/`women`/`zhongguo` `queryCandidates` -> `commit("你好")`）。
- [ ] **Step 4: 运行 Rust ↔ Node 黄金对账单测与 Node 语法检查确认通过**
  Run: `cargo test -p llm-ime-proto --test lim2_golden && node --check scripts/lib/lim2-client.mjs && node --check scripts/energy-hwinfo/pipe-workload.mjs && node --check scripts/test-pipe-protocol.mjs && node --check scripts/test-pipe.mjs`
  Expected: PASS。
- [ ] **Step 5: Commit**
  ```bash
  git add crates/llm-ime-proto/tests/lim2_golden.rs scripts/lib/lim2-client.mjs scripts/energy-hwinfo/pipe-workload.mjs scripts/test-pipe-protocol.mjs scripts/test-pipe.mjs
  git commit -m "feat(scripts): add zero-dep lim2-client.mjs and migrate Node pipe tools to pure LIM2"
  ```

---

### Task 13 (Stage 2.5-2): Windows 真模 6 场景 `LIM2` 取消竞态套件、70.8 万词 `user_words` T1–T10 性能门禁与真模 `replay_gate`

**Files:**
- Modify: `apps/backend-rs/Cargo.toml`
- Create: `apps/backend-rs/tests/{cancellation_lim2.rs, real_model_gates.rs}`

**Interfaces:**
- Consumes: 真实编译产出的 `llm_ime_backend.exe`（Task 11）、`llm-ime-proto::lim2`（Phase 1 Task 2）、`llm-ime-fe-core::merge_inline_symbol_candidates`（Phase 1 Task 5，作 `[dev-dependencies]` 引入）、`llm-ime-be-core`（Tasks 2–6）。
- Produces:
  - `cargo test --release -p llm-ime-backend --test cancellation_lim2 -- --ignored`（读取环境变量 **`LLM_IME_GATE_MODEL`**、`LLM_IME_GATE_ASSETS`、`LLM_IME_GATE_BACKEND_EXE`；**严禁**使用禁用标记子串 `LLM_IME_TEST_MODEL` 或 `cancel: type=`）
  - `cargo test --release -p llm-ime-backend --test real_model_gates -- --ignored`

- [ ] **Step 1: 编写 `apps/backend-rs/tests/cancellation_lim2.rs`（100% 移植 `cancellation_tests.cpp` 全 6 个黑盒场景至纯 `LIM2`）**
  1. `post_io_tail_bound`（无需外部模型，默认常开非 ignored）：反序列化 340 条候选的 `ServerFrame` 并执行 `merge_inline_symbol_candidates` 耗时 `<= 10ms`；
  2. `stale_disconnect_and_generation_isolation`：验证慢解码中途断连即刻早停，且连接 1b 的延迟关闭或旧世代取消绝不截断连接 2 正在解码的 `gen2`（候选列表与未取消基线 100% 一致）及连接 3 重连正常；
  3. `http_parallel_unaffected_by_pipe_cancel`：管道 `QueryCandidates` 在途取消/断连时，并发 `POST /api/ime/candidates` 返回与参考基线完全一致的完整候选；
  4. `commit_and_trim_transactional_under_disconnect`：小上下文窗口触发 `Commit(learn: true)` + `trim_context_if_needed` 期间客户端断连/发取消，验证提交与截断完整落入 KV，后续候选与多会话快照存取回放与基线一致；
  5. `monotonic_cancel_watermark_race`：乱序 `CancelGeneration`（先 `up_to: 5` 后迟到 `up_to: 2`）及新旧连接先后断连，通过 `/api/inputlog` `lastCandidates` 黑盒验证原子水位保持单调最大值 `5`，在途第 `5` 代被准确取消而不被旧水位覆盖复活；
  6. `http_first_not_truncated_by_queued_pipe_cancel`：HTTP `/api/ime/candidates` 先行持锁解码，排在其后的新管道请求入队并取消/断连，验证先行 HTTP 响应完整无损。
- [ ] **Step 2: 编写 `apps/backend-rs/tests/real_model_gates.rs`（真模与 70.8 万词全量性能/质量门禁）**
  包含：① `user_words_t1_to_t10_full_708k_dict`：加载真实 70.8 万词 `ms_dict.tsv`，验证 T1–T10 全部断言、**T8 满配 `16,384` 词 + `4,096` N-gram 持久化+加载 P95 `< 30ms`**、静态词集合惰性冷构建 `< 300ms` 且增量 RSS `< 64 MB`、满词库单键延迟增量 `<= 0.5ms`；② `real_model_replay_gate`：驱动真模运行 `apps/backend-cpp/test/replay/cases.tsv`，断言 **`acc1 >= 16/17`**、**`hit5 == 17/17`**、**`redline_fires == 0/11`**；③ `real_model_chat_template_and_context_25pct_retention`：校验 MNN 与 MiniCPM5（9,062 字节模板）`build_prompt` 正常分词解码，以及长文提交跨过 90% 阈值后精确按 25% 滞回策略留存上下文。
- [ ] **Step 3: 在 Linux 运行常开子集并校验 Windows 跨目标 Clippy（及零禁用标记自检）**
  Run: `cargo test -p llm-ime-backend --no-default-features --test cancellation_lim2 && cargo clippy -p llm-ime-backend --no-default-features --tests --target x86_64-pc-windows-msvc -- -D warnings`
  Expected: `post_io_tail_bound` PASS，跨目标 0 warnings。
- [ ] **Step 4: 在 Windows 实机（具备预构建 `llama.cpp`、70.8 万词 `ms_dict.tsv` 与 MNN/CPM5 GGUF）跑通全量真模门禁**
  Run:
  ```powershell
  pwsh -NoProfile -File scripts/build-backend-rs.ps1 -Variant all
  $env:LLM_IME_GATE_MODEL = "<path-to-MiniCPM5-or-MNN.gguf>"
  $env:LLM_IME_GATE_ASSETS = "$PWD/apps/server/assets"
  $env:LLM_IME_GATE_BACKEND_EXE = "$PWD/apps/backend-cpp/build/llm_ime_backend.exe"
  cargo test --release -p llm-ime-backend --test cancellation_lim2 -- --ignored --test-threads=1
  cargo test --release -p llm-ime-backend --test real_model_gates -- --ignored --test-threads=1
  ```
  Expected: 6 项取消竞态与全部真模/词库性能门禁 100% PASS。
- [ ] **Step 5: Commit**
  ```bash
  git add Cargo.lock apps/backend-rs
  git commit -m "test(backend-rs): port 6-scenario LIM2 cancellation suite, 708k user_words T1-T10, and real-model replay gates"
  ```

---

### Task 14 (Stage 2.5-3): 发布矩阵与打包脚本正式切流（`1B` + `2B` + `3A`）及 `legacy-cpp-*` 兼容层物理删除

**Files:**
- Delete: `crates/llm-ime-proto/src/legacy/mod.rs`, `crates/llm-ime-proto/src/legacy/msgpack.rs`, `crates/llm-ime-proto/src/legacy/lim1.rs`, `crates/llm-ime-proto/src/legacy/packed_cand.rs`, `crates/llm-ime-proto/src/legacy/json_rpc.rs`, `crates/llm-ime-win/src/ipc/legacy_cpp/mod.rs`, `crates/llm-ime-win/src/ipc/legacy_cpp/pipe_client.rs`, `crates/llm-ime-win/src/ipc/legacy_cpp/settings_client.rs`, `crates/llm-ime-win/src/ipc/legacy_cpp/settings_watcher.rs`
- Modify: `crates/llm-ime-proto/{Cargo.toml, src/lib.rs}`, `crates/llm-ime-win/{Cargo.toml, src/ipc/mod.rs, src/ipc/worker.rs, tests/protocol_stress.rs}`, `scripts/build-ime-rs.ps1`, `.github/workflows/rust-ci.yml`, `package.json`, `apps/packaging/{install.ps1, start-backend-hidden.vbs, build-lunar-lake-dev.ps1}`, `scripts/{check-backend-runtime-deps.ps1, build-release-matrix.ps1}`

**Interfaces:**
- Consumes: Tasks 1–13 全部二期交付物与 Phase 1 交付物。
- Produces:
  - 100% 纯 `LIM2` 前后端 Workspace（零 `LIM1`/MsgPack/行 JSON/`winhttp` 分支）
  - 正式切流后的 `pnpm ime:build`、`pnpm backend:build`、`scripts/check-backend-runtime-deps.ps1 [-RequireCudaRuntime]`、`scripts/build-release-matrix.ps1 [-BundleCudaRuntime]` 与便携安装包（`mnn`/`cpm5`/`dual` 默认内置 `ggml-cuda.dll` + `ggml-openvino.dll` + `CurrentUser` `frontend\` `S-1-15-2-1` ACL）

- [ ] **Step 1: 物理删除 `legacy-cpp-wire` 与 `legacy-cpp-backend`（决策 `3A`）**
  使用 `git rm -r crates/llm-ime-proto/src/legacy crates/llm-ime-win/src/ipc/legacy_cpp` 删除两个临时兼容目录；从 `crates/llm-ime-proto/Cargo.toml` 移除 `legacy-cpp-wire`、从 `crates/llm-ime-win/Cargo.toml` 移除 `legacy-cpp-backend`（及任何 `Win32_Networking_WinHttp` feature）；移除 `scripts/build-ime-rs.ps1` 的 `-LegacyCppBackend` 参数与 `.github/workflows/rust-ci.yml` 中的旧兼容 feature 构建步。
- [ ] **Step 2: 受控更新根 `package.json`、安装包脚本与开发包清单（决策 `1B` + `2B` + `3A` + **Option A**）**
  1. `package.json`：`ime:build` 更新为 `pwsh -NoProfile -ExecutionPolicy Bypass -File scripts/build-ime-rs.ps1`，`backend:build` 更新为 `pwsh -NoProfile -ExecutionPolicy Bypass -File scripts/build-backend-rs.ps1 -Variant vulkan-cuda`；
  2. `apps/packaging/install.ps1`：在 `CurrentUser` 安装分支拷贝完 `frontend` 后，**仅对 `$frontendTarget`** 执行 `icacls $frontendTarget /grant "*S-1-15-2-1:(OI)(CI)(RX)"`（严禁触碰 `%LOCALAPPDATA%\llm-ime` 用户数据目录）；
  3. `apps/packaging/start-backend-hidden.vbs`：在第 `84` 行组装进程 `PATH` 时，仅当 `fso.FolderExists(openvinoPath)` 为真时才加入 `openvinoPath`；若存在 `fso.BuildPath(backendDir, "cuda")` 则前置加入 `PATH`，若宿主存在 `CUDA_PATH` 环境变量且 `%CUDA_PATH%\bin` 存在则附加至 `PATH`；当无 `openvino` 目录时跳过 OpenVINO 预编译步骤；
  4. `apps/packaging/build-lunar-lake-dev.ps1`：`$sourcePaths` 补入 `"Cargo.toml"`, `"Cargo.lock"`, `".cargo"`, `"crates"`, `"apps/ime-rs"`, `"apps/backend-rs"`，必备脚本检查补入 `"lib/lim2-client.mjs"`。
- [ ] **Step 3: 受控更新 `scripts/check-backend-runtime-deps.ps1` 与 `scripts/build-release-matrix.ps1`（纯 ASCII，决策 `2B` + `3A` + **Option A**）**
  - `scripts/check-backend-runtime-deps.ps1`：① 强制断言 `$BackendDir` 下同时存在 **`ggml-vulkan.dll`** 与 **`ggml-cuda.dll`**，且**不存在** `openvino.dll` 或 `tbb12.dll`；② 新增 `[switch]$RequireCudaRuntime`（开启时校验 `backend/cuda/` 下 `cudart64_*.dll`、`cublas64_*.dll`、`cublasLt64_*.dll` 齐全，默认模式下输出 `ggml-cuda.dll: system CUDA runtime mode`）；
  - `scripts/build-release-matrix.ps1`：① 新增可选 `[switch]$BundleCudaRuntime`（开启时调用 `scripts/cuda-env.ps1` 将上述 CUDA Runtime 三件套拷入 `$fullRoot/backend/cuda/` 并在依赖检查时传 `-RequireCudaRuntime`）；② 第 `176` 行 `git diff` 守卫路径更新为 `Cargo.toml Cargo.lock .cargo crates apps/ime-rs apps/backend-rs scripts apps/packaging apps/server apps/web`；③ 第 `189-197` 行移除强制 OpenVINO 运行时检查，预检改为校验 `llama-cpp-vulkan-cuda-build/bin/{llama,ggml-vulkan,ggml-cuda}.dll` 与 `ggml-cpu-*.dll` 齐全；④ 编译段改为调用 `scripts/build-ime-rs.ps1 -SkipTests` 与 `scripts/build-backend-rs.ps1 -Variant vulkan-cuda -SkipTests`；⑤ 移除强制 `backend/openvino/` 与 `OpenCL.dll` 暂存；⑥ 测试段彻底移除 C++ `ime ctest`、`LlmImeTextServiceTests.exe`、`run-existing-tests.ps1` 与 `ime_*_test.exe`，全量切换为纯 Rust `cargo test --release --workspace`、`llm-ime-win` 集成套件、`cancellation_lim2`（全 6 场景）、`real_model_gates`（70.8 万词 `user_words` T1–T10 + 真模 `replay_gate` + `chat_template` + `context` 25%）、`installer_user_scope.ps1`（19 节）及双二进制 `Test-DiagMarkers` 扫描。
- [ ] **Step 4: 执行全栈切流门禁验证（Linux 本地 + Windows 实机封版清单）**
  Linux 本地立即验证：
  ```bash
  cargo test --workspace
  cargo test -p llm-ime-llama --no-default-features
  cargo test -p llm-ime-backend --no-default-features
  for t in x86_64-pc-windows-msvc i686-pc-windows-msvc aarch64-pc-windows-msvc; do
    cargo clippy -p llm-ime-win -p llm-ime-dll --tests --target "$t" -- -D warnings
  done
  cargo clippy -p llm-ime-backend --no-default-features --tests --target x86_64-pc-windows-msvc -- -D warnings
  ! rg -n "legacy-cpp-wire|legacy-cpp-backend|LLM_IME_LATENCY_DUMP|LLM IME latency|latency chain|latency dump|LLM_IME_CANCEL_TRACE|LLM_IME_CANCEL_EPOCH|cancel: type=|DumpNow|LLM_IME_TEST_MODEL|latency_trace" crates apps/ime-rs apps/backend-rs
  git diff --exit-code -- apps/ime apps/backend-cpp
  ```
  Windows 实机封版验收：运行 `scripts/build-llama-rs.ps1 -Variant vulkan-cuda`、`scripts/build-release-matrix.ps1`、`suzu-long-ime-eval.mjs`（370 题持平 C++ 基线）、`cross-device-candidates.mjs`（`cpu <-> igpu <-> dgpu` 77/77 Top-12 一致；NPU 暂不支持 `available: false`）、3 个纯 `LIM2` `.mjs` 脚本、ctx 4096 按键 P95 `<= 100ms`、以及 `apps/packaging/verify-full-package.ps1`（含空格路径安装、`CurrentUser` AppContainer 宿主实测打字学词、`llama_model_loader:` 日志提取、`/api/models` 切模重启与 `quit-for-update` 优雅退出全绿）。
- [ ] **Step 5: Commit**
  ```bash
  git add -A Cargo.toml Cargo.lock crates apps/backend-rs scripts package.json apps/packaging .github/workflows/rust-ci.yml
  git commit -m "feat(cutover): switch release matrix and packaging to pure LIM2 Rust stack and remove legacy C++ wire adapters"
  ```

---

### Task 15 (Stage 2.6): 端到端键击延迟与单键能耗评测套件（`scripts/bench/`）

**Files:**
- Create: `scripts/bench/corpus-keystrokes.json`, `scripts/bench/keystroke-pipe-bench.mjs`, `scripts/bench/E2eKeystrokeProbe.cs`, `scripts/bench/measure-e2e-latency.ps1`, `scripts/bench/measure-keystroke-energy.ps1`, `scripts/bench/analyze-bench.mjs`, `scripts/bench/analyze-bench.test.mjs`, `scripts/bench/RUNBOOK.md`

**Spec:** `docs/superpowers/specs/2026-12-31-e2e-latency-energy-bench.md`

**Interfaces:**
- Consumes: `scripts/lib/lim2-client.mjs`（Task 12）, `scripts/energy-hwinfo/hwinfo-lib.ps1`, 正式 Release `LlmIme.dll` 与 `llm_ime_backend.exe`（零内部诊断标记）。
- Produces:
  - `analyze-bench.mjs` 导出纯计算函数 `nearestRankPercentile(values, q)`、`trapezoidalEnergyJ(samples)`、`median(values)`、`computeIdleDriftRatio(preMedian, postMedian)`、`summarizeEnergyRun(run)`、`renderMarkdownReport(runs)`；
  - 可在 Linux 直接执行的 `node --test scripts/bench/analyze-bench.test.mjs`；
  - 可在本地 Windows Antigravity 会话一键运行的 `measure-e2e-latency.ps1`、`measure-keystroke-energy.ps1` 与 `RUNBOOK.md`。

- [ ] **Step 1: 编写 `scripts/bench/analyze-bench.test.mjs` 失败测试**
  覆盖：① `nearestRankPercentile` 对空数组、单元素与 20 样本 P50/P95/P99；② `trapezoidalEnergyJ` 精确验证恒定功率与斜坡功率的梯形积分（含乱序/非均匀 `50ms` 间隔）；③ `computeIdleDriftRatio` 在 `<= 15%` 与 `> 15%` 时的 `noisy` 判定及 `mJ/physical_key`、`mJ/completed_key`、`J/char` 净能耗计算（不含 `warmup`/`cooldown`）；④ 使用 `node:net` 启动本地 Unix socket / TCP Mock `LIM2` 服务端驱动 `keystroke-pipe-bench.mjs` 跑完 `corpus-keystrokes.json` 增量前缀序列与 `burst-70ms` 带内 `CancelGeneration`，断言精确窗口计数与输出 JSON schema。
- [ ] **Step 2: 运行测试确认失败**
  Run: `node --test scripts/bench/analyze-bench.test.mjs`
  Expected: FAIL（模块尚未创建）。
- [ ] **Step 3: 实现 `scripts/bench/` 全部 8 个文件**
  严格约束：所有 `.ps1` 与 `.cs` 必须**纯 ASCII**（Windows PowerShell 无 BOM UTF-8 兼容）；`scripts/bench/` 全目录严禁包含任何 `Test-DiagMarkers` 禁用子串；`measure-keystroke-energy.ps1` 严格实现五段时序（`pre-idle 10s -> warmup 3s -> measure 30s -> cooldown 3s -> post-idle 10s`）、`50ms` 采样、Option A（`cpu`/`igpu`/`dgpu`）非重复计数功率域及无 HWiNFO 时的传感器回退（显式记录 `sensorSource`）。
- [ ] **Step 4: 在 Linux 验证语法、单测、纯 ASCII 与零禁用标记**
  Run:
  ```bash
  node --check scripts/bench/keystroke-pipe-bench.mjs
  node --check scripts/bench/analyze-bench.mjs
  node --check scripts/bench/analyze-bench.test.mjs
  node --test scripts/bench/analyze-bench.test.mjs
  ! rg -n "LLM_IME_LATENCY_DUMP|LLM IME latency|latency chain|latency dump|LLM_IME_CANCEL_TRACE|LLM_IME_CANCEL_EPOCH|cancel: type=|DumpNow|LLM_IME_TEST_MODEL|latency_trace" scripts/bench
  git diff --exit-code -- apps/ime apps/backend-cpp
  ```
  Expected: 全部退出码 `0`。
- [ ] **Step 5: Commit**
  ```bash
  git add scripts/bench
  git commit -m "feat(bench): add 3-layer E2E keystroke latency and per-keystroke energy benchmark suite"
  ```
