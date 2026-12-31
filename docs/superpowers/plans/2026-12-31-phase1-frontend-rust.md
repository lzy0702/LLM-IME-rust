# Phase 1: Rust TSF Frontend Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 以内存安全、模块化的 Rust Workspace 从零交付可直接原位替换 C++ 版 `apps/ime` 的 Windows TSF 输入法前端 `LlmIme.dll`（完整覆盖 M0–M8 功能、全新全双工 `LIM2` IPC 客户端、特性隔离的一期旧 C++ 后端兼容层及已批准的 UX/安全缺陷修复）。

**Architecture:** 采用根级虚拟 Cargo Workspace 承载 4 个一期包：`crates/llm-ime-proto`（`#![forbid(unsafe_code)]`，`LIM2`+`postcard` v1 帧协议、共享设置/发现契约与可选 `legacy-cpp-wire`）、`crates/llm-ime-fe-core`（`#![forbid(unsafe_code)]`，纯 UTF-8 按键状态机、符号/`u`/`v` 特殊输入、候选几何排版与脱敏诊断策略）、`crates/llm-ime-win`（`rlib` 无 `build.rs`，基于 `windows` 0.101 `#[implement(..., Agile = false)]` + `StaCell<T>` 的 14 接口 TSF 服务、D2D/DWrite 候选窗、Raw UIA 树与单线程全双工重叠管道 Worker）、以及 `apps/ime-rs`（~60 行 `cdylib` 薄壳，绑定 `LlmIme.def` 与 `version.rc` 产出 `LlmIme.dll`）。

**Tech Stack:** Rust (`rustc >= 1.85`, 开发机 `1.100.0`), `windows = "0.101"`, `windows-core = "0.101"`, `serde = "1"`, `postcard = "1"`, `serde_json = "1"`, `encoding_rs = "0.8"`, `thiserror = "2"`, `proptest = "1"` (dev), PowerShell 7 (`build-ime-rs.ps1`), GitHub Actions (Linux + `windows-latest`).

**Spec:** docs/superpowers/specs/2026-12-31-rust-rewrite-design.md

## Global Constraints

- 工具链与绑定基线：`rustc >= 1.85`（当前开发机 `1.100.0`）；锁定 `windows = "0.101"` 与 `windows-core = "0.101"`（严禁降级至无 `Agile = false` 的 `0.61`）。
- COM 套间线程安全：所有驻留于宿主 STA 线程的 COM 类必须声明 `#[implement(..., Agile = false)]`（拒绝 `IID_IAgileObject` 与 `IID_IMarshal`），内部状态封装于 25 行线程 ID 运行时断言容器 `StaCell<T>`（校验 `GetCurrentThreadId() == owner_tid`，违例返回 `RPC_E_WRONG_THREAD`）。
- 纯核心零 `unsafe`：`crates/llm-ime-proto` 与 `crates/llm-ime-fe-core` 必须在 `src/lib.rs` 顶部声明 `#![forbid(unsafe_code)]`，且严禁依赖 `windows`、`tokio` 或任何 C FFI。
- 固定 GUID 与键盘标识（必须逐字节一致）：
  - `CLSID_TEXT_SERVICE = {edf887c0-5e00-44de-842d-eec05c523eff}`
  - `GUID_PROFILE = {98e6b856-f293-4385-b119-276a03f48c07}`
  - `GUID_FUNCTION_PROVIDER = {0ae6342e-c59f-4faa-a537-a83925e3a8ef}`
  - `GUID_DISPLAY_ATTRIBUTE = {64bb54d2-3a95-4f5f-91bc-7149232dbe46}`
  - `GUID_CANDIDATE_UI_ELEMENT = {7de31c95-62a1-4a17-8f6a-91204b7d33c2}`
  - `GUID_IME_MODE_PRESERVED_KEY = {8f267c94-62d7-4a11-9f03-1786332abc5d}`
  - `PROFILE_TIP = "0804:{EDF887C0-5E00-44DE-842D-EEC05C523EFF}{98E6B856-F293-4385-B119-276A03F48C07}"`
- DLL 导出表契约：`LlmIme.def` 仅导出 4 个 `PRIVATE` 符号（`DllCanUnloadNow`、`DllGetClassObject`、`DllRegisterServer`、`DllUnregisterServer`），不得泄漏任何多余导出符号。
- PE 版本与资源契约（`res/version.rc`）：图标资源 ID `1`（0 基索引 `0`）、`STRINGTABLE` ID `101 = "LLM IME"`、`FileDescription = "LLM IME TSF Text Service"`、`OriginalFilename = "LlmIme.dll"`、4 段版本号 `FileVersion` / `ProductVersion` = `"<major>.<minor>.<patch>.0"`（与 `Cargo.toml` 同步）。
- CRT 与异常安全：`.cargo/config.toml` 对 `x86_64`/`i686`/`aarch64-pc-windows-msvc` 启用 `rustflags = ["-C", "target-feature=+crt-static"]`（零 `vcruntime140*.dll` 依赖；默认 `LIM2` 构建零 `winhttp.dll` 依赖）；`[profile.release]` 显式保持 `panic = "unwind"`（**严禁** `panic = "abort"`），所有 `extern "system"` DLL 入口、COM 方法与 `WndProc` 必须包裹 `catch_unwind`。
- `Test-DiagMarkers` 二进制零命中红线（ISO-8859-1 与 UTF-16LE 双扫描必须 **0 命中**，生产源码字面量、标识符与环境变量名严禁包含以下 10 条子串）：`LLM_IME_LATENCY_DUMP`、`LLM IME latency`、`latency chain`、`latency dump`、`LLM_IME_CANCEL_TRACE`、`LLM_IME_CANCEL_EPOCH`、`cancel: type=`、`DumpNow`、`LLM_IME_TEST_MODEL`、`latency_trace`。
- 协议上限与等待预算：`MAX_FRAME_BYTES = 4 * 1024 * 1024`（4 MiB，分配负载前拦截并用 `usize::try_from` 转换）；`CANDIDATE_REFRESH_WAIT = Duration::from_millis(400)`（循环内必须先读 `seq` 快照再调 `drain()`）。
- 历史目录零改动：`apps/ime/**` 与 `apps/backend-cpp/**` 必须保持 100% 字节级不动。
- AppContainer 目录与管道安全边界：`CurrentUser` 安装仅对 `%LOCALAPPDATA%\Programs\llm-ime\frontend\` 授予 `S-1-15-2-1:(OI)(CI)(RX)`（严禁授予 `%LOCALAPPDATA%\llm-ime` 数据目录）；旧 `WD` SDDL 字符串仅允许存在于 `#[cfg(test)]` 测试兼容缝中，严禁用于生产管道。

## Review Focus

1. **STA 同线程同步重入环路**（`EndComposition -> OnCompositionTerminated`、`langbar_sink.OnUpdate -> GetIcon/GetText/GetTooltipString/GetStatus`、`conversion_compartment.SetValue -> OnChange`、`TrackPopupMenuEx` 模态消息泵重入 `WM_APP + 41` / `OnKillThreadFocus`、`CandidateWindow` `WM_LBUTTONUP -> SelectCandidate -> Hide`）→ 一切外呼 COM / Win32 / `Condvar` 前必须释放 `RefCell` 借用守卫，零 `BorrowMutError` panic 且不丢失 composition 或选词结果（由 Task 10 `reentrant_composition_terminated_and_compartment_change_do_not_panic`、Task 11 `mouse_click_select_reentrant_hide_commits_cleanly`、Task 12 `langbar_update_reentrant_callbacks_and_modal_menu_msg_pump` 验证）。
2. **`LIM2` 全双工常驻管道快速抢占与 `OVERLAPPED` 排空**（`ReadFile` 挂起中连续 30 代按键取消、对端半帧断连/EOF、以及连接销毁）→ 按键抢占时严禁对读通道调 `CancelIoEx`（保持字节流帧边界零失步），而断连或 `Drop` 时必须执行 `CancelIoEx(pipe, &mut ov)` + 阻塞 `GetOverlappedResult(..., TRUE)` 排空内核写入后才释放堆固定缓冲区（由 Task 8 `lim2_30_generation_rapid_cancel_never_desyncs_read_stream` 与 `overlapped_drop_drains_pending_kernel_io_on_abrupt_eof` 验证）。
3. **COM / TSF / UIA 空指针、空切片与 `SAFEARRAY` 边界**（`GetPageIndex(null, 0, &mut count)`、`IEnumTfDisplayAttributeInfo::Next(1, null, null)`、`SafeArrayPutElement` 写入 `VT_UNKNOWN` 传裸指针 `ptr.as_raw()` 而非 `&ptr`、`CandidateWindow::Destroy()` 后屏幕阅读器访问旧 `CandidateAccessibleItem`）→ 零 `(null, 0)` `from_raw_parts_mut` UB，销毁后子项 `Weak::upgrade()` 失败稳定返回 `UIA_E_ELEMENTNOTAVAILABLE`（由 Task 7 `enum_display_attribute_null_out_pointers_safe` 与 Task 12 `uiless_get_page_index_null_zero_and_uia_use_after_destroy_returns_element_not_available` 验证）。
4. **`DllCanUnloadNow` 卸载与后台线程退栈竞态**（末尾 `TextService::Release()` 归零后宿主立即询问 `DllCanUnloadNow`）→ `TextService` 内 `BackendWorker`（及 `legacy-cpp-backend` 下的 `SettingsWatcher`）必须先于 `ModuleRefGuard` 字段声明并完成 `join()`，确保 `G_MODULE_REFS == 0` 时零后台线程驻留本 DLL（由 Task 8 `worker_joins_before_module_ref_reaches_zero` 与 Task 10 `text_service_final_release_joins_workers_before_dll_can_unload` 验证）。
5. **用户已批准的 3 项 UX 修复与 4 MiB 帧边界输入**（`v2016.8.8`/`v12:34`/`v1+2*3` 实时按键与 `1.5e+20` 科学计数法、`ualpha -> α`、单敲 `u,`/`v,` 遇 `informational` 横幅、本地符号 `yi -> ①` 接标点不学词、`4 MiB` vs `4 MiB + 1` 帧头）→ 全部符合 spec §5.2/§5.4/§8（由 Task 2 `lim2_rejects_4mib_plus_1_without_alloc`、Task 3 `lim1_4mib_exact_vs_plus_one_boundary`、Task 4 `v_mode_live_operators_and_informational_or_local_punct_guards`、Task 5 `u_mode_nametable_fallback_and_scientific_notation_format` 验证）。

---

## File Structure

- Modify: `.gitignore`（追加 `/target/`，防止编译产物污染工作树门禁）
- Create: `Cargo.toml`（根虚拟 Workspace，`default-members = ["crates/llm-ime-proto", "crates/llm-ime-fe-core"]`，`[profile.release] panic = "unwind"`）
- Create: `.cargo/config.toml`（`x86_64`/`i686`/`aarch64-pc-windows-msvc` 静态 CRT `+crt-static`）
- Create: `crates/llm-ime-proto/Cargo.toml`, `src/{lib.rs, settings.rs, env_file.rs, discovery.rs, utf16.rs, lim2.rs}`, `src/legacy/{mod.rs, msgpack.rs, lim1.rs, packed_cand.rs, json_rpc.rs}`, `tests/lim2_golden.rs`
- Create: `crates/llm-ime-fe-core/Cargo.toml`, `src/{lib.rs, key.rs, input_state.rs, shift_tracker.rs, candidate_wait.rs, symbol_table.rs, special_input.rs, candidate_layout.rs, launch.rs, language_bar.rs, diagnostics.rs}`, `tests/prop_fuzz.rs`
- Create: `crates/llm-ime-win/Cargo.toml`, `src/{lib.rs, dll_state.rs, sta_cell.rs, ffi_guard.rs}`
- Create: `crates/llm-ime-win/src/com/{mod.rs, class_factory.rs, registration.rs}`
- Create: `crates/llm-ime-win/src/tsf/{mod.rs, guids.rs, display_attribute.rs, composition.rs}`
- Create: `crates/llm-ime-win/src/tsf/text_service/{mod.rs, lifecycle.rs, key_sink.rs, compartments.rs, functions.rs, msg_window.rs}`
- Create: `crates/llm-ime-win/src/ui/{mod.rs, candidate_window.rs, caret_position.rs, accessibility.rs, uiless_element.rs, language_bar.rs}`
- Create: `crates/llm-ime-win/src/ipc/{mod.rs, overlapped.rs, native_lim2.rs, worker.rs}`, `src/ipc/legacy_cpp/{mod.rs, pipe_client.rs, settings_client.rs, settings_watcher.rs}`
- Create: `crates/llm-ime-win/src/system/{mod.rs, runtime_paths.rs, backend_launcher.rs, security.rs, diagnostics.rs}`
- Create: `crates/llm-ime-win/tests/{smoke.rs, protocol_stress.rs, composition_tests.rs, text_service_tests.rs, candidate_window_tests.rs, compatibility_ui_tests.rs, product_tests.rs, stability_tests.rs}`, `tests/common/mock_tsf.rs`
- Create: `apps/ime-rs/{Cargo.toml, build.rs, LlmIme.def, res/version.rc, src/lib.rs}`
- Create: `scripts/build-ime-rs.ps1`
- Create: `.github/workflows/rust-ci.yml`

---

### Task 1: Workspace 脚手架与 `llm-ime-proto` 设置 / Env / 服务发现 / UTF-16 契约

**Files:**
- Modify: `.gitignore`
- Create: `Cargo.toml`, `.cargo/config.toml`
- Create: `crates/llm-ime-proto/Cargo.toml`, `crates/llm-ime-proto/src/{lib.rs, settings.rs, env_file.rs, discovery.rs, utf16.rs}`

**Interfaces:**
- Consumes: 无（根基础包）。
- Produces:
  - `PunctStyle::{Full, Half, Auto}`, `CharsetMode::{Off, Simplified, Traditional}`, `PageKeySettings`, `FrontendSettings`（默认 `charset = CharsetMode::Off`, `page_size = 9`, `font_size = 14`）, `FrontendSettingsPatch`, `FrontendSettings::from_json_strict(&str) -> Result<Self, ProtoError>`
  - `merge_env_file_lines(&str, &[(&str, &str)]) -> String`, `remove_env_file_entry(&str, &str) -> String`, `read_env_file_value(&str, &str) -> String`
  - `ServerDiscovery`, `BackendLaunchConfig`, `BackendLaunchConfig::parse_and_retarget(&str, Option<u32>) -> Result<Self, ProtoError>`, `admin_page_url_from_discovery(Option<&[u8]>) -> String`
  - `utf8_to_wide_strict(&str) -> Vec<u16>`, `wide_to_utf8_strict(&[u16]) -> Result<String, ProtoError>`

- [ ] **Step 1: 写失败单元测试（内嵌于 `settings.rs`、`env_file.rs`、`discovery.rs`、`utf16.rs`）**
  覆盖：`FrontendSettings::default().charset == CharsetMode::Off`；`from_json_strict` 接受外层 `{"settings": ...}` 与 `camelCaseEnglish: null -> false`，拒绝 `pageSize: 0|10`、`fontSize: 7|33`、非布尔 `camelCaseEnglish` 及孤立代理项 `\uD800`；`read_env_file_value` 剥首行 BOM、不裁 `=` 两侧空白、后值覆盖前值；`BackendLaunchConfig::parse_and_retarget` 将 `...\sessions\1` 与 `\\.\pipe\llm_ime_s1` 重靶向到新 `session_id`，但原样保留非纯数字后缀 `llm_ime_s99x`；`admin_page_url_from_discovery` 拒绝 `>16 KiB`、`ftp://` 与含控制字符 URL 并回退 `http://127.0.0.1:40001/admin`；`wide_to_utf8_strict` 拒绝孤立高低代理项。
- [ ] **Step 2: 运行测试确认编译/断言失败**
  Run: `cargo test -p llm-ime-proto`
  Expected: FAIL（模块或函数尚未实现）。
- [ ] **Step 3: 建立根 `Cargo.toml`、`.cargo/config.toml`、`.gitignore` `/target/` 并实现 4 个基础模块**
  在 `crates/llm-ime-proto/src/lib.rs` 顶部加 `#![forbid(unsafe_code)]`；根 `Cargo.toml` 设置 `version = "0.9.2"`、`panic = "unwind"`；`.cargo/config.toml` 为三个 `*-pc-windows-msvc` target 配置 `+crt-static`。
- [ ] **Step 4: 运行测试与 Clippy 确认通过**
  Run: `cargo test -p llm-ime-proto && cargo clippy -p llm-ime-proto -- -D warnings`
  Expected: PASS（0 warnings）。
- [ ] **Step 5: Commit**
  ```bash
  git add .gitignore Cargo.toml Cargo.lock .cargo/config.toml crates/llm-ime-proto
  git commit -m "feat(proto): scaffold workspace and shared settings/env/discovery/utf16 contracts"
  ```

---

### Task 2: `llm-ime-proto` 全新 `LIM2` 二进制帧协议与 `postcard` v1 编解码

**Files:**
- Modify: `crates/llm-ime-proto/src/lib.rs`
- Create: `crates/llm-ime-proto/src/lim2.rs`, `crates/llm-ime-proto/tests/lim2_golden.rs`

**Interfaces:**
- Consumes: `FrontendSettings`, `FrontendSettingsPatch`, `PunctStyle`, `ProtoError`（Task 1）。
- Produces:
  - `pub const LIM2_MAGIC: [u8; 4] = *b"LIM2";`, `pub const LIM2_PROTO_VERSION: u16 = 1;`, `pub const MAX_FRAME_BYTES: u32 = 4 * 1024 * 1024;`
  - Spec §5.2 完整类型：`ClientFrame`, `ClientMsg`, `ServerFrame`, `ServerResp`, `ServerPush`, `WireCandidate`, `RpcError`, `RpcErrorCode`（含 `PermissionDenied`）
  - `encode_lim2_frame<T: Serialize>(msg: &T) -> Result<Vec<u8>, ProtoError>`
  - `decode_lim2_header(hdr: [u8; 8]) -> Result<usize, ProtoError>`
  - `decode_lim2_payload<T: DeserializeOwned>(buf: &[u8]) -> Result<T, ProtoError>`

- [ ] **Step 1: 在 `tests/lim2_golden.rs` 写失败测试**
  包含：① `ClientFrame`/`ServerFrame` 全变体往返相等；② **Review Focus #5** `lim2_rejects_4mib_plus_1_without_alloc`：传入 `[b'L', b'I', b'M', b'2', 0x01, 0x00, 0x40, 0x00]`（`4_194_305u32.to_le_bytes()`）给 `decode_lim2_header` 立即返回 `Err(ProtoError::FrameTooLarge)`，而 `4_194_304u32` 返回 `Ok(4_194_304)`，错误魔数 `b"LIM1"` 返回 `Err(ProtoError::BadMagic)`；③ 固定黄金字节向量断言（锁定 `ClientMsg::Hello`、`QueryCandidates`、`CancelGeneration`、`Commit` 与 `RpcErrorCode::PermissionDenied` 的 ULEB128 变体序号，供二期 `lim2-client.mjs` 对账）。
- [ ] **Step 2: 运行测试确认失败**
  Run: `cargo test -p llm-ime-proto --test lim2_golden`
  Expected: FAIL。
- [ ] **Step 3: 实现 `crates/llm-ime-proto/src/lim2.rs`**
  帧头固定 `[b"LIM2", (payload.len() as u32).to_le_bytes()]`；`decode_lim2_header` 先验魔数与 `len <= MAX_FRAME_BYTES` 再执行 `usize::try_from(len)`。
- [ ] **Step 4: 运行测试确认全绿**
  Run: `cargo test -p llm-ime-proto && cargo clippy -p llm-ime-proto -- -D warnings`
  Expected: PASS。
- [ ] **Step 5: Commit**
  ```bash
  git add crates/llm-ime-proto
  git commit -m "feat(proto): implement LIM2 postcard v1 framing and wire schema"
  ```

---

### Task 3: `llm-ime-proto` 特性门控 `legacy-cpp-wire`（有界 MsgPack + `LIM1` + `cand` 打包串 + 行 JSON）

**Files:**
- Modify: `crates/llm-ime-proto/Cargo.toml`, `crates/llm-ime-proto/src/lib.rs`
- Create: `crates/llm-ime-proto/src/legacy/{mod.rs, msgpack.rs, lim1.rs, packed_cand.rs, json_rpc.rs}`

**Interfaces:**
- Consumes: `MAX_FRAME_BYTES`, `PunctStyle`, `WireCandidate`, `ProtoError`（Tasks 1–2）。
- Produces（全部位于 `#[cfg(feature = "legacy-cpp-wire")] pub mod legacy`）：
  - `MsgValue`, `encode_msgpack(&MsgValue) -> Result<Vec<u8>, ProtoError>`, `decode_msgpack(&[u8]) -> Result<MsgValue, ProtoError>`
  - `encode_lim1_frame(&MsgValue) -> Result<Vec<u8>, ProtoError>`, `decode_lim1_header([u8; 8]) -> Result<usize, ProtoError>`
  - `LegacyCandidatesResp { pub candidates: Vec<WireCandidate>, pub punct_style: Option<PunctStyle>, pub total_count: usize }`
  - `unpack_candidates_str(&str) -> Result<Vec<WireCandidate>, ProtoError>`
  - `parse_legacy_candidates_response(&[u8]) -> Result<LegacyCandidatesResp, ProtoError>`
  - `encode_legacy_json_line(req_type: &str, session_id: &str, keys: Option<&str>, commit: Option<(&str, bool, bool)>) -> String`

- [ ] **Step 1: 写失败测试**
  覆盖：① `msgpack` 全部预分配守卫（嵌套 `> 32`、数组 `> 4096`、Map `> 8192`、非字符串 Map 键、尾随垃圾字节、截断 `0xd9`/`0xdb` 大长度前缀不 OOM、`f64` `12.0 -> u64` 兼容但拒绝 `12.5`/`-1.0`/`NaN`）；② **Review Focus #5** `lim1_4mib_exact_vs_plus_one_boundary`（大端 `u32 BE` `4 MiB` 通过、`4 MiB + 1` 拒绝）；③ `cand` `"你好\x1f5\x1e你\x1f2\x1e"`（含末尾 `\x1e` 容错、4096 行上限、拒绝 `consumed == 0`）；④ 后端 `{"error": "..."}` 识别与 JSON 控制字符 `\u00xx` 转义。
- [ ] **Step 2: 运行测试确认失败**
  Run: `cargo test -p llm-ime-proto --features legacy-cpp-wire`
  Expected: FAIL。
- [ ] **Step 3: 实现 `legacy` 子模块并在 `Cargo.toml` 声明 `[features] legacy-cpp-wire = []`**
  确保默认不开启该 feature 时 `legacy` 模块完全不参与编译。
- [ ] **Step 4: 双配置验证通过**
  Run: `cargo test -p llm-ime-proto && cargo test -p llm-ime-proto --features legacy-cpp-wire`
  Expected: PASS。
- [ ] **Step 5: Commit**
  ```bash
  git add crates/llm-ime-proto
  git commit -m "feat(proto): add feature-gated legacy-cpp-wire LIM1/msgpack/json codec"
  ```

---

### Task 4: `llm-ime-fe-core` 按键状态机、Shift 追踪、400ms 刷新等待与已批 UX 修复 #1/#3

**Files:**
- Modify: `Cargo.toml`
- Create: `crates/llm-ime-fe-core/Cargo.toml`, `crates/llm-ime-fe-core/src/{lib.rs, key.rs, input_state.rs, shift_tracker.rs, candidate_wait.rs}`

**Interfaces:**
- Consumes: `PunctStyle`, `CharsetMode`, `FrontendSettings`（Task 1）。
- Produces:
  - `VirtualKey(pub u16)`（含 `VK_BACK`, `VK_RETURN`, `VK_SHIFT`, `VK_ESCAPE`, `VK_SPACE`, `VK_PRIOR`, `VK_NEXT`, `VK_OEM_PLUS`, `VK_OEM_COMMA`, `VK_OEM_MINUS`, `VK_OEM_PERIOD`, `VK_OEM_4`, `VK_OEM_6`, `VK_OEM_7` 等常量）, `KeyModifiers`
  - `SpecialInputMode::{None, Symbols, Numbers}`, `Candidate { pub word: String, pub consumed_keys: usize, pub local: bool, pub informational: bool }`
  - `InputPhase::{Disabled, Empty, Composing, Selecting, Committing}`, `KeyAction`, `KeyDecision`
  - `InputStateMachine`（`preview_key(&self, VirtualKey, &KeyModifiers) -> KeyDecision`, `preview_candidate(&self, usize) -> KeyDecision`, `apply(&mut self, &KeyDecision)`, `apply_candidates(&mut self, u64, &str, &[Candidate]) -> bool`, `set_offline(&mut self, u64, &str) -> bool`, `apply_settings(&mut self, &FrontendSettings)`）
  - `track_shift_combo(vk: VirtualKey, shift_down: bool, other_mod_down: bool, combo_used: bool) -> bool`
  - `pub const CANDIDATE_REFRESH_WAIT: Duration = Duration::from_millis(400);`
  - `wait_for_candidate_refresh<D, S, W>(input: &mut InputStateMachine, drain: D, snapshot_seq: S, wait_since: W, timeout: Duration) -> bool`

- [ ] **Step 1: 写失败测试**
  覆盖原 `core_tests.cpp` 状态机全部断言 + **Review Focus #5** `v_mode_live_operators_and_informational_or_local_punct_guards`：
  - `v` 模式下依次键入 `v2016.8.8`、`v12:34`、`v1+2*3`（含 `Shift+=` 产出的 `'+'` 及有新鲜候选时的 `'.'`/`'-'`）均返回 `KeyAction::Append` 而非翻页或标点提交；普通拼音模式下 `Shift + VK_OEM_PLUS` 不触发 `PageNext`；
  - 单敲 `u` 载入 `informational = true, consumed_keys = 1` 的说明横幅后再敲 `','`，`preview_key` 提交 `"u，"` 且 `learning_text.is_empty()`（绝不把 90 字横幅上屏）；
  - 选中 `local = true, consumed_keys == raw_keys.len()` 的内联符号候选 `①` 后敲 `'。'`，上屏 `"①。"` 且 `learning_text.is_empty()`；
  - `apply_candidates` 使 `generation()` 递增 1，而 `set_offline` 保持 `generation()` 不变；`3` 后敲 `'.'` 得 `"."`、`14` 后敲 `','` 得 `"，"`；弯引号成对翻转；M33 `camel_case_english` 256 键溢出保大写；`wait_for_candidate_refresh` 在 `drain()` 期间已有新结果入队时不发生死等。
- [ ] **Step 2: 运行测试确认失败**
  Run: `cargo test -p llm-ime-fe-core`
  Expected: FAIL。
- [ ] **Step 3: 实现 `key.rs`、`input_state.rs`、`shift_tracker.rs`、`candidate_wait.rs`**
  `src/lib.rs` 顶部加 `#![forbid(unsafe_code)]`；严格落实 spec §6.1 与 §8.2 第 1、3 项修复。
- [ ] **Step 4: 运行测试与 Clippy 确认通过**
  Run: `cargo test -p llm-ime-fe-core && cargo clippy -p llm-ime-fe-core -- -D warnings`
  Expected: PASS。
- [ ] **Step 5: Commit**
  ```bash
  git add Cargo.toml Cargo.lock crates/llm-ime-fe-core
  git commit -m "feat(fe-core): implement pure input state machine, shift tracker, and 400ms wait"
  ```

---

### Task 5: `llm-ime-fe-core` 符号表、`[2,4,5,7,9]` 内联交错合并与 `U`/`V` 特殊输入

**Files:**
- Modify: `crates/llm-ime-fe-core/Cargo.toml`, `crates/llm-ime-fe-core/src/lib.rs`
- Create: `crates/llm-ime-fe-core/src/{symbol_table.rs, special_input.rs}`

**Interfaces:**
- Consumes: `Candidate`, `SpecialInputMode`（Task 4）。
- Produces:
  - `query_symbol_candidates(mode: SpecialInputMode, query: &str, consumed: usize) -> Vec<Candidate>`
  - `query_symbol_category_candidates(category: &str, consumed: usize) -> Vec<Candidate>`
  - `merge_inline_symbol_candidates(raw_keys: &str, backend_candidates: Vec<Candidate>) -> Vec<Candidate>`
  - `query_advanced_special_candidates(mode: SpecialInputMode, query: &str, consumed_keys: usize) -> Vec<Candidate>`

- [ ] **Step 1: 写失败测试**
  覆盖：① `"yi"` 与 10 条后端候选合并后，槽位 `[2, 4, 5, 7, 9]` 精确对应 `["一", "①", "Ⅰ", "1", "１"]` 且 `local == true`；② `uudw`/`uuxh`/`uuts`/`uubd`/`uusx`/`uujh`/`uuzm`（含 37 个注音符号）、笔画 `uhspn -> 木`、拆字 `ushuishuishui -> 淼`、混合 `ulouphpn -> 数`；③ **Review Focus #5** `u_mode_nametable_fallback_and_scientific_notation_format`：`query_advanced_special_candidates(Symbols, "alpha", 6)` 回退命中 `α` 与 `Α`（`upi -> π/Π`）；`v` 模式 `1e20 + 5e19`（`1.5e+20`）格式化输出 `"1.5e+20"` 而绝非 `"1.5e+2"`；④ `vuc4e2d -> 中`、拒绝代理项 `vucd800`、`vgbced2 -> 我`（通过 `encoding_rs::GBK.decode_without_bom_handling_and_without_replacement` 在 Linux 原生跑通并拒绝非法 GBK `vgb813f`）、日期/金额/时间/阶乘/函数表达式与 `0..=10000` 九种数字变体。
- [ ] **Step 2: 运行测试确认失败**
  Run: `cargo test -p llm-ime-fe-core`
  Expected: FAIL。
- [ ] **Step 3: 实现 `symbol_table.rs` 与 `special_input.rs`**
  `FormatResult` 等价函数先按 `'e'`/`'E'` 拆分尾数与指数，仅裁剪尾数部分小数点后的尾随 `'0'` 与 `'.'`。
- [ ] **Step 4: 运行测试与 Clippy 确认通过**
  Run: `cargo test -p llm-ime-fe-core && cargo clippy -p llm-ime-fe-core -- -D warnings`
  Expected: PASS。
- [ ] **Step 5: Commit**
  ```bash
  git add Cargo.lock crates/llm-ime-fe-core
  git commit -m "feat(fe-core): add symbol table, U/V special input, and cross-platform GBK decoder"
  ```

---

### Task 6: `llm-ime-fe-core` 候选排版/多屏几何、启动决策、语言栏模型、脱敏过滤与 `proptest`

**Files:**
- Modify: `crates/llm-ime-fe-core/Cargo.toml`, `crates/llm-ime-fe-core/src/lib.rs`
- Create: `crates/llm-ime-fe-core/src/{candidate_layout.rs, launch.rs, language_bar.rs, diagnostics.rs}`, `crates/llm-ime-fe-core/tests/prop_fuzz.rs`

**Interfaces:**
- Consumes: `Candidate`, `InputStateMachine`（Task 4）, `FrontendSettings`, `CharsetMode`, `PunctStyle`（Task 1）。
- Produces:
  - `CandidateLayoutMode::{Horizontal, Vertical}`, `CandidateWindowStatus::{Ready, Loading, Offline}`, `CandidateWindowItem`, `CandidateWindowContent`, `CandidateLayout`, `RectF`, `RectI`, `SizeI`, `PointI`
  - `build_horizontal_layout`, `build_vertical_layout`, `place_candidate_window(caret: RectI, win: SizeI, work: RectI) -> PointI`, `limit_work_area_for_input_pane(work: RectI, pane: RectI) -> RectI`, `should_preserve_candidate_window(composing: bool, loading: bool, has_fresh: bool, visible: bool, has_items: bool) -> bool`
  - `LaunchProbeInput`, `LaunchAction::{Skip, Launch, CleanThenLaunch, KillThenLaunch}`, `decide_launch_action(&LaunchProbeInput) -> LaunchAction`
  - `LanguageBarState`, `LanguageBarMenuEntry`, `MenuCommand`, `build_language_bar_menu(&LanguageBarState, &FrontendSettings, CandidateLayoutMode) -> Vec<LanguageBarMenuEntry>`, `conversion_mode_for_ascii(current: u32, ascii: bool) -> u32`
  - `should_log_diagnostic(line: &str, verbose: bool) -> bool`, `format_redacted_worker_metric(...) -> String`

- [ ] **Step 1: 写失败单测与 `tests/prop_fuzz.rs` 属性测试**
  覆盖：横排首行预留导航区与超长候选词多行折行、竖排 `>=360` 宽度与底栏、副屏负坐标 `(-32000, -1800)` 下 `i64` `place_candidate_window` 翻转夹取不溢出、`limit_work_area_for_input_pane` 软键盘裁剪、`decide_launch_action` 5 态（尤其外部同名 PID 非 `llm_ime_backend.exe` 时返回 `Launch` 不误杀）、11 项菜单勾选态、`should_log_diagnostic` 拦截含拼音/汉字原文行；`proptest` 对任意随机按键序列验证 `InputStateMachine` 不变量（`raw_keys.len() <= 256`、`selected_index` 恒合法）及任意随机字节流下 `LIM2` 解码永不 panic。
- [ ] **Step 2: 运行测试确认失败**
  Run: `cargo test -p llm-ime-fe-core`
  Expected: FAIL。
- [ ] **Step 3: 实现 4 个纯策略模块与 `prop_fuzz.rs`**
  注意所有诊断日志前缀与格式字符串严禁触碰 Global Constraints 中的 10 条 `Test-DiagMarkers` 子串。
- [ ] **Step 4: 运行全量单测与 `proptest` 通过**
  Run: `cargo test --workspace && cargo clippy --workspace -- -D warnings`
  Expected: PASS。
- [ ] **Step 5: Commit**
  ```bash
  git add Cargo.lock crates/llm-ime-fe-core
  git commit -m "feat(fe-core): add candidate geometry, launch decision, menu model, and proptests"
  ```

---

### Task 7 (Stage 1A): `llm-ime-win` COM/STA 基座、13 项 TSF 注册、显示属性与 `apps/ime-rs` `LlmIme.dll`

**Files:**
- Modify: `Cargo.toml`
- Create: `crates/llm-ime-win/{Cargo.toml, src/lib.rs, src/dll_state.rs, src/sta_cell.rs, src/ffi_guard.rs, src/com/mod.rs, src/com/class_factory.rs, src/com/registration.rs, src/tsf/mod.rs, src/tsf/guids.rs, src/tsf/display_attribute.rs}`, `crates/llm-ime-win/tests/smoke.rs`
- Create: `apps/ime-rs/{Cargo.toml, build.rs, LlmIme.def, res/version.rc, src/lib.rs}`

**Interfaces:**
- Consumes: `utf8_to_wide_strict`（Task 1）。
- Produces:
  - `ModuleRefGuard`, `set_dll_instance(HMODULE)`, `dll_instance() -> HMODULE`, `module_ref_count() -> i32`, `StaCell<T>`（`new(T)`, `get(&self) -> windows_core::Result<&T>`）, `com_try!`, `wndproc_try!`
  - 6 个固定 `GUID` 常量 + `tsf_categories() -> [GUID; 13]`（11 个来自 `windows::Win32::UI::TextServices`，`GUID_TFCAT_PROPSTYLE_CUSTOM` 与 `GUID_TFCAT_PROPSTYLE_STATICCOMPACT` 经 `#[link(name = "uuid")] unsafe extern "C"` 绑定 SDK `uuid.lib`）
  - `ClassFactory`, `DisplayAttributeInfo`, `DisplayAttributeEnum`（均带 `#[implement(..., Agile = false)]`）
  - `dll_can_unload_now() -> HRESULT`, `dll_get_class_object(...) -> HRESULT`, `dll_register_server() -> HRESULT`, `dll_unregister_server() -> HRESULT`（由 `apps/ime-rs` 导出）

- [ ] **Step 1: 写 `crates/llm-ime-win/tests/smoke.rs` 失败测试**
  覆盖：① `StaCell` 同线程 `.get()` 成功，跨 `std::thread::spawn` `.get()` 返回 `RPC_E_WRONG_THREAD`；② `ClassFactory` `QueryInterface` 拒绝 `IID_IAgileObject` 与 `IID_IMarshal`（证明 `Agile = false` 生效）；③ **Review Focus #3** `enum_display_attribute_null_out_pointers_safe`：`DisplayAttributeEnum::Next(1, std::ptr::null_mut(), std::ptr::null_mut())` 安全返回 `E_INVALIDARG`/`E_POINTER` 不触发空切片 UB，正常迭代精确产出 1 项 `GUID_DISPLAY_ATTRIBUTE`（`TF_LS_SOLID`, `TF_ATTR_INPUT`）；④ `tsf_categories()` 去重后恰好 13 项；⑤ `ModuleRefGuard` 创建与丢弃前后 `dll_can_unload_now()` 在 `S_FALSE` 与 `S_OK` 间精确翻转。
- [ ] **Step 2: 安装交叉目标并验证测试/检查失败**
  Run: `rustup target add x86_64-pc-windows-msvc && cargo check -p llm-ime-win -p llm-ime-dll --target x86_64-pc-windows-msvc`
  Expected: FAIL（尚未实现）。
- [ ] **Step 3: 实现 `llm-ime-win` Stage 1A 模块与 `apps/ime-rs` `cdylib`**
  `registration.rs` 完整实现 `HKCR -> HKCU\Software\Classes\CLSID` 非提权阴影回退、13 项 Category、`0x0804` Profile + 资源 `101` 显示名 + 删除遗留 `HKLM\...\CTF\TIP\{CLSID}\Enable` + 失败回滚；`apps/ime-rs/build.rs` 输出 `cargo:rustc-cdylib-link-arg=/DEF:...`，且当 `std::env::consts::OS != "windows"` 且无 `llvm-rc` 时跳过 `.rc` 编译，确保 Linux `cargo check --target x86_64-pc-windows-msvc` 零阻碍通过。在此步提供一个最小 `TextService` 空壳供 `ClassFactory::CreateInstance` 编译闭合（Task 10 展开完整实现）。
- [ ] **Step 4: 验证 Linux 跨目标 Clippy（及 Windows 实机 `cargo test -p llm-ime-win --test smoke`）**
  Run: `cargo clippy -p llm-ime-win -p llm-ime-dll --tests --target x86_64-pc-windows-msvc -- -D warnings`
  Expected: PASS（0 warnings；Windows 下 `smoke` + `install_scripts.ps1` / `upgrade_matrix.ps1` / `installer_user_scope.ps1` 全绿）。
- [ ] **Step 5: Commit**
  ```bash
  git add Cargo.toml Cargo.lock crates/llm-ime-win apps/ime-rs
  git commit -m "feat(ime-win): add STA COM foundation, TSF registration, and LlmIme.dll cdylib"
  ```

---

### Task 8 (Stage 1B): `llm-ime-win` 全双工重叠 `LIM2` 管道 Worker 与 `legacy-cpp-backend` 临时适配层

**Files:**
- Modify: `crates/llm-ime-win/Cargo.toml`, `crates/llm-ime-win/src/lib.rs`
- Create: `crates/llm-ime-win/src/ipc/{mod.rs, overlapped.rs, native_lim2.rs, worker.rs}`, `crates/llm-ime-win/src/ipc/legacy_cpp/{mod.rs, pipe_client.rs, settings_client.rs, settings_watcher.rs}`, `crates/llm-ime-win/tests/protocol_stress.rs`

**Interfaces:**
- Consumes: `ClientFrame`, `ClientMsg`, `ServerFrame`, `ServerResp`, `ServerPush`, `legacy::*`（Tasks 2–3）, `Candidate`, `merge_inline_symbol_candidates`（Tasks 4–5）, `ModuleRefGuard`（Task 7）。
- Produces:
  - `pub const WM_BACKEND_RESULT: u32 = WM_APP + 41;`
  - `OverlappedReadOp`, `OverlappedWriteOp`（独立堆固定 `Pin<Box<[u8]>>` + 独立手动重置 `HANDLE` 事件 + `Drop` 内 `CancelIoEx(pipe, &mut self.ov)` + 阻塞 `GetOverlappedResult(..., TRUE)`）
  - `WorkerEvent`（`CandidatesReady { generation, keys, candidates, punct_style, total_count }`, `Offline { generation, keys }`, `SettingsUpdated(FrontendSettings)`, `SessionReady`, `Committed`）
  - `WorkerMetrics`, `BackendWorker`（`start`, `request_candidates`, `commit`, `reset`, `request_settings`, `patch_settings`, `warmup`, `stop`, `metrics`）

- [ ] **Step 1: 在 `tests/protocol_stress.rs` 写失败测试**
  覆盖：① **Review Focus #2** `lim2_30_generation_rapid_cancel_never_desyncs_read_stream`：在进程内启动真实 Win32 重叠命名管道测试服务端（模拟慢解码 + 穿插主动推送 `ServerFrame::Push(SettingsChanged)`），客户端连续迸发 30 代 `request_candidates`，断言读通道 0 次 `CancelIoEx`、全部 `SettingsChanged` 推送帧与第 30 代最终候选准确送达且 0 帧失步；② **Review Focus #2** `overlapped_drop_drains_pending_kernel_io_on_abrupt_eof`：服务端发送 4 字节半包头后延迟断连，同时销毁客户端连接，断言 `Drop` 干净排空不崩溃；③ **Review Focus #4** `worker_joins_before_module_ref_reaches_zero`：包裹 `ModuleRefGuard` 的宿主结构销毁时断言 Worker 线程已退出后 `module_ref_count()` 才归零；④ `--features legacy-cpp-backend` 下瞬态错误（`ERROR_SEM_TIMEOUT`/`ERROR_FILE_NOT_FOUND`/`ERROR_TIMEOUT`）1× 超时不降级 JSON、`ERROR_ACCESS_DENIED` 降级 JSON 且 `commit` 不重发。
- [ ] **Step 2: 验证跨目标检查失败**
  Run: `cargo check -p llm-ime-win --tests --target x86_64-pc-windows-msvc`
  Expected: FAIL。
- [ ] **Step 3: 实现 `overlapped.rs`、`native_lim2.rs`、`worker.rs` 及 `#[cfg(feature = "legacy-cpp-backend")]` 适配模块**
  `native_lim2` 在 `WaitForMultipleObjects([read_event, queue_event, shutdown_event])` 单线程事件循环中保持唯一常驻 `OverlappedReadOp`，按键世代更新时仅经 `OverlappedWriteOp` 连续写出 `CancelGeneration` + 新 `QueryCandidates`；`winhttp` 特性仅在 `legacy-cpp-backend` 开启时启用，确保默认 `LlmIme.dll` 零 `winhttp.dll` 导入。
- [ ] **Step 4: 双特性集跨目标 Clippy 验证（及 Windows `protocol_stress` 测试）**
  Run: `cargo clippy -p llm-ime-win --tests --target x86_64-pc-windows-msvc -- -D warnings && cargo clippy -p llm-ime-win --features legacy-cpp-backend --tests --target x86_64-pc-windows-msvc -- -D warnings`
  Expected: PASS。
- [ ] **Step 5: Commit**
  ```bash
  git add crates/llm-ime-win
  git commit -m "feat(ime-win): implement full-duplex overlapped LIM2 worker and legacy adapter"
  ```

---

### Task 9 (Stage 1C-1): `llm-ime-win` 内存态 `MockTsfHost` 测试夹具与原子 `CompositionController`

**Files:**
- Modify: `crates/llm-ime-win/src/tsf/mod.rs`
- Create: `crates/llm-ime-win/src/tsf/composition.rs`, `crates/llm-ime-win/tests/common/mock_tsf.rs`, `crates/llm-ime-win/tests/composition_tests.rs`

**Interfaces:**
- Consumes: `StaCell`, `com_try!`, `GUID_DISPLAY_ATTRIBUTE`（Task 7）, `utf8_to_wide_strict`（Task 1）。
- Produces:
  - `CompositionWriteState::{NotWritten, TextWritten, Complete}`, `CompositionOpResult { pub state: CompositionWriteState, pub error_hr: HRESULT }`
  - `CompositionController`（`start_or_update`, `commit`, `commit_partial`, `cancel`, `on_composition_terminated`, `has_composition`, `active_context`）
  - `MockTsfHost`（完整实现内存态 `ITfThreadMgr`/`ITfDocumentMgr`/`ITfContext`/`ITfContextComposition`/`ITfRange`/`ITfProperty`/`ITfKeystrokeMgr`/`ITfCompartmentMgr`/`ITfLangBarItemMgr`/`ITfUIElementMgr` 及可注入的 `TF_E_NOLOCK`/`E_FAIL` 故障开关）

- [ ] **Step 1: 在 `tests/composition_tests.rs` 写失败测试**
  覆盖：① `start_or_update` 创建合成、设置 `GUID_PROP_ATTRIBUTE`（`VT_I4` atom）并将选区折叠到末尾；② `commit` 先清除显示属性再 `EndComposition`；③ `commit_partial` 单编辑会话原子性：注入写前失败时 `state == NotWritten` 且缓冲区零修改，注入写后 `StartComposition` 失败时返回 `S_FALSE` 且 `state == TextWritten`；④ 宿主不发通知终止合成后 `ResidualCleanup` 自动清理残余下划线并自愈重建。
- [ ] **Step 2: 验证跨目标检查失败**
  Run: `cargo check -p llm-ime-win --test composition_tests --target x86_64-pc-windows-msvc`
  Expected: FAIL。
- [ ] **Step 3: 实现 `composition.rs` 与 `tests/common/mock_tsf.rs`**
  所有 `ITfEditSession` 实现类标注 `#[implement(ITfEditSession, Agile = false)]`；在调用 `context.RequestEditSession` 与 `composition.EndComposition` 前确保外层未持有 `CompositionController` 的 `RefMut`。
- [ ] **Step 4: 验证跨目标 Clippy（及 Windows `composition_tests`）**
  Run: `cargo clippy -p llm-ime-win --test composition_tests --target x86_64-pc-windows-msvc -- -D warnings`
  Expected: PASS。
- [ ] **Step 5: Commit**
  ```bash
  git add crates/llm-ime-win
  git commit -m "feat(ime-win): implement atomic CompositionController and MockTsfHost harness"
  ```

---

### Task 10 (Stage 1C-2): `llm-ime-win` 14 接口 `TextService`、按键事件槽、400ms 延迟选词与重入防护

**Files:**
- Modify: `crates/llm-ime-win/src/tsf/mod.rs`, `crates/llm-ime-win/src/com/class_factory.rs`
- Create: `crates/llm-ime-win/src/tsf/text_service/{mod.rs, lifecycle.rs, key_sink.rs, compartments.rs, functions.rs, msg_window.rs}`, `crates/llm-ime-win/tests/text_service_tests.rs`

**Interfaces:**
- Consumes: `InputStateMachine`, `track_shift_combo`, `wait_for_candidate_refresh`, `CANDIDATE_REFRESH_WAIT`, `query_advanced_special_candidates`（Tasks 4–5）, `StaCell`, `ModuleRefGuard`, 6 GUIDs（Task 7）, `BackendWorker`, `WM_BACKEND_RESULT`（Task 8）, `CompositionController`（Task 9）。
- Produces:
  - `pub const WM_CANDIDATE_LAYOUT: u32 = WM_APP + 42;`
  - `TextService`（`#[implement(ITfTextInputProcessorEx, ITfThreadMgrEventSink, ITfThreadFocusSink, ITfKeyEventSink, ITfTextLayoutSink, ITfCompositionSink, ITfCompartmentEventSink, ITfDisplayAttributeProvider, ITfFunctionProvider, ITfFnConfigure, ITfFnGetPreferredTouchKeyboardLayout, ITfLangBarItemButton, ITfSource, ITfLangBarItemSink, Agile = false)]`；**`ITfFnConfigure` 严格排在 `ITfFnGetPreferredTouchKeyboardLayout` 之前**；内部 `worker` 字段严格先于 `_module_ref: ModuleRefGuard` 声明）

- [ ] **Step 1: 在 `tests/text_service_tests.rs` 写失败测试（移植全部 28 项场景 + 重入/卸载专项）**
  覆盖：① 全部 18 个 IID（14 叶 + 3 基 + `IUnknown`）`QueryInterface` 成功，且拒绝 `IID_IAgileObject`/`IID_IMarshal`；② **Review Focus #1** `reentrant_composition_terminated_and_compartment_change_do_not_panic`：`MockTsfHost` 在 `EndComposition` 内同步回调 `OnCompositionTerminated`、在 `Compartment::SetValue` 内同步回调 `OnChange`，断言零 `BorrowMutError` panic 且状态一致；③ **Review Focus #4** `text_service_final_release_joins_workers_before_dll_can_unload`：最终 `Release()` 返回 `0` 当刻 `dll_can_unload_now() == S_OK` 且后台线程已退出；④ `OnTestKeyDown` 幂等缓存、加载态空格/`1..=9`/标点 `400ms` 等待与 `pending_select` 延迟选词（设置更新消息不冲掉 `pending_select`）、`GUID_COMPARTMENT_KEYBOARD_DISABLED` 放行、纯 Shift 切换中英而 `Shift+A` 不误切、焦点切换 `PreserveInputAcrossContextChange`、`Deactivate` 完整注销全部 Sink 并恢复原 `CONVERSIONMODE`。
- [ ] **Step 2: 验证跨目标检查失败**
  Run: `cargo check -p llm-ime-win --test text_service_tests --target x86_64-pc-windows-msvc`
  Expected: FAIL。
- [ ] **Step 3: 实现 `text_service/{mod, lifecycle, key_sink, compartments, functions, msg_window}.rs`**
  `GetLayout` 中判非空后执行 `*pwpreferredlayoutid.cast_mut() = 0x0804` 并置 `*ptkblayouttype = TKBLT_OPTIMIZED`；严格执行正交微借用纪律（`Cell` 存标量，`input`/`composition`/`ui` 分置独立 `RefCell`，一切外呼前显式 drop 守卫）。
- [ ] **Step 4: 验证跨目标 Clippy（及 Windows 28+ 项 `text_service_tests`）**
  Run: `cargo clippy -p llm-ime-win --test text_service_tests --target x86_64-pc-windows-msvc -- -D warnings`
  Expected: PASS。
- [ ] **Step 5: Commit**
  ```bash
  git add crates/llm-ime-win
  git commit -m "feat(ime-win): implement 14-interface TextService with reentrancy-safe micro-borrows"
  ```

---

### Task 11 (Stage 1D): `llm-ime-win` Direct2D / DirectWrite 横竖排候选窗与四级光标定位

**Files:**
- Modify: `crates/llm-ime-win/src/lib.rs`, `crates/llm-ime-win/src/tsf/text_service/mod.rs`
- Create: `crates/llm-ime-win/src/ui/{mod.rs, candidate_window.rs, caret_position.rs}`, `crates/llm-ime-win/tests/candidate_window_tests.rs`

**Interfaces:**
- Consumes: `CandidateWindowContent`, `CandidateLayoutMode`, `build_horizontal_layout`, `build_vertical_layout`, `place_candidate_window`, `limit_work_area_for_input_pane`, `should_preserve_candidate_window`（Task 6）, `wndproc_try!`（Task 7）, `TextService`, `WM_CANDIDATE_LAYOUT`（Task 10）。
- Produces:
  - `CandidateWindow`（`create`, `set_font_size`, `set_layout_mode`, `set_selection_callback`, `set_page_callback`, `set_content`, `show_at`, `hide`, `destroy`, `render`, `hwnd`）
  - `CaretEditSession`, `resolve_caret_rect(context: &ITfContext, client_id: u32, last_caret: Option<RectI>, candidate_hwnd: HWND) -> (RectI, Option<HWND>)`

- [ ] **Step 1: 在 `tests/candidate_window_tests.rs` 写失败测试**
  覆盖：① 隐藏 `LlmImeCandidateWindow` 创建（`WS_EX_NOACTIVATE`、`WM_MOUSEACTIVATE == MA_NOACTIVATE`）、D2D/DWrite 横竖排 `render()` `S_OK`、`D2DERR_RECREATE_TARGET` 丢弃后自动恢复、深浅色主题画刷切换、`WM_DPICHANGED` 重排、`SetWindowPos` 位置未变时不重复调用、滚轮裁剪；② **Review Focus #1** `mouse_click_select_reentrant_hide_commits_cleanly`：向候选条目坐标发送 `WM_LBUTTONUP`，回调同步重入 `TextService::SelectCandidate -> CandidateWindow::hide()`，断言无借用冲突且上屏准确；③ 四级光标回退链（有效 `GetTextExt` -> `last_caret` -> `GetGUIThreadInfo` -> 宿主/工作区中心）与 `IPTip_Main_Window` 避让。
- [ ] **Step 2: 验证跨目标检查失败**
  Run: `cargo check -p llm-ime-win --test candidate_window_tests --target x86_64-pc-windows-msvc`
  Expected: FAIL。
- [ ] **Step 3: 实现 `candidate_window.rs` 与 `caret_position.rs` 并接入 `TextService`**
  集成 `ITfTextLayoutSink::OnLayoutChange -> PostMessageW(WM_CANDIDATE_LAYOUT)` 异步重定位与 `EVENT_OBJECT_IME_SHOW/HIDE/CHANGE` 单次触发。
- [ ] **Step 4: 验证跨目标 Clippy（及 Windows `candidate_window_tests`）**
  Run: `cargo clippy -p llm-ime-win --test candidate_window_tests --target x86_64-pc-windows-msvc -- -D warnings`
  Expected: PASS。
- [ ] **Step 5: Commit**
  ```bash
  git add crates/llm-ime-win
  git commit -m "feat(ime-win): implement Direct2D/DirectWrite candidate window and 4-tier caret positioning"
  ```

---

### Task 12 (Stage 1E-1): `llm-ime-win` Raw UIA 无障碍树、4-IID UILess 元素与 GDI 语言栏

**Files:**
- Modify: `crates/llm-ime-win/src/ui/mod.rs`, `crates/llm-ime-win/src/ui/candidate_window.rs`, `crates/llm-ime-win/src/tsf/text_service/mod.rs`
- Create: `crates/llm-ime-win/src/ui/{accessibility.rs, uiless_element.rs, language_bar.rs}`, `crates/llm-ime-win/tests/compatibility_ui_tests.rs`

**Interfaces:**
- Consumes: `LanguageBarState`, `build_language_bar_menu`, `MenuCommand`（Task 6）, `CandidateWindow` `WM_GETOBJECT`（Task 11）, `TextService`（Task 10）。
- Produces:
  - `CandidateAccessibilityRoot`, `CandidateAccessibleItem`（COM 引用计数托管，**不加** `Agile = false`，共享 `Arc<RwLock<UiaState>>` / `Weak<RwLock<UiaState>>`）
  - `CandidateUiElement`（`#[implement(ITfCandidateListUIElementBehavior, ITfIntegratableCandidateListUIElement, Agile = false)]`，应答全部 4 个 UIElement IID）
  - `create_mode_hicon(ascii_mode: bool, dpi: u32) -> windows_core::Result<HICON>`（32 位顶向下 DIB 非零像素强制刷 `0xFF` Alpha）

- [ ] **Step 1: 在 `tests/compatibility_ui_tests.rs` 写失败测试**
  覆盖：① **Review Focus #3** `uiless_get_page_index_null_zero_and_uia_use_after_destroy_returns_element_not_available`：`CandidateUiElement::GetPageIndex(std::ptr::null_mut(), 0, &mut pages)` 安全返回页数、缓冲区过小返回 `HRESULT_FROM_WIN32(ERROR_MORE_DATA)`；获取 `CandidateAccessibleItem` COM 强引用并验证 `GetRuntimeId`/`GetSelection`（校验 `SafeArrayPutElement` `VT_UNKNOWN` 引用正常），随后调用 `CandidateWindow::destroy()` 再访问该旧子项 `GetPropertyValue`/`get_BoundingRectangle`/`Select`，断言零崩溃且稳定返回 `UIA_E_ELEMENTNOTAVAILABLE`；② **Review Focus #1** `langbar_update_reentrant_callbacks_and_modal_menu_msg_pump`：`ITfLangBarItemSink::OnUpdate` 内同步回调 `GetIcon`/`GetText`/`GetTooltipString`/`GetStatus`，断言 `GetIcon` 返回非空且含 `0xFF` Alpha 像素的新 `HICON` 且零借用 panic，`ITfSource` 校验单槽 Cookie `0x60606`。
- [ ] **Step 2: 验证跨目标检查失败**
  Run: `cargo check -p llm-ime-win --test compatibility_ui_tests --target x86_64-pc-windows-msvc`
  Expected: FAIL。
- [ ] **Step 3: 实现 `accessibility.rs`、`uiless_element.rs`、`language_bar.rs` 并接入 `CandidateWindow` / `TextService`**
  `SafeArrayPutElement` 写 `VT_UNKNOWN` 时第 3 参数严格传 `unk.as_raw()`；`CandidateWindow::destroy` 执行 `UiaDisconnectProvider` 并仅释放 `ComObject` 引用（严禁手动释放底层内存）。
- [ ] **Step 4: 验证跨目标 Clippy（及 Windows `compatibility_ui_tests`）**
  Run: `cargo clippy -p llm-ime-win --test compatibility_ui_tests --target x86_64-pc-windows-msvc -- -D warnings`
  Expected: PASS。
- [ ] **Step 5: Commit**
  ```bash
  git add crates/llm-ime-win
  git commit -m "feat(ime-win): add UAF-free UIA provider tree, 4-IID UILess element, and GDI language bar"
  ```

---

### Task 13 (Stage 1E-2): `llm-ime-win` 运行时路径、5 态守护启动器、AppContainer ACL / 崩溃转储与 1,000 轮稳定性测试

**Files:**
- Modify: `crates/llm-ime-win/src/lib.rs`, `crates/llm-ime-win/src/ipc/worker.rs`
- Create: `crates/llm-ime-win/src/system/{mod.rs, runtime_paths.rs, backend_launcher.rs, security.rs, diagnostics.rs}`, `crates/llm-ime-win/tests/{product_tests.rs, stability_tests.rs}`

**Interfaces:**
- Consumes: `ServerDiscovery`, `BackendLaunchConfig`, `admin_page_url_from_discovery`（Task 1）, `decide_launch_action`, `should_log_diagnostic`, `format_redacted_worker_metric`（Task 6）, `BackendWorker`（Task 8）。
- Produces:
  - `current_process_session_id() -> Option<u32>`, `session_data_dir() -> PathBuf`, `default_session_pipe_path() -> String`
  - `launch_backend_process() -> HRESULT`, `open_admin_page() -> HRESULT`
  - `grant_appcontainer_frontend_rx_acl(frontend_dir: &Path) -> windows_core::Result<()>`（仅对 `frontend\` 目录授予 `S-1-15-2-1:(OI)(CI)(RX)`）
  - `#[cfg(test)] pub mod legacy_test_sddl`（仅向临时测试管道提供 `get/grant/set` SDDL 兼容缝，严禁非测试可见）
  - `write_diagnostic(line: &str)`（256 KiB 双文件滚动 `frontend-diagnostics.log` -> `.1.log`）, `write_minidump_for_path(path: &Path) -> HRESULT`, `install_crash_dump_handler_if_enabled()`

- [ ] **Step 1: 在 `tests/product_tests.rs` 与 `tests/stability_tests.rs` 写失败测试**
  覆盖：① 会话路径推导、`admin_page_url_from_discovery`、5 态启动决策与 15s 本地命名锁节流；② `grant_appcontainer_frontend_rx_acl` 在临时 `frontend` 目录上成功写入 `S-1-15-2-1` `RX` ACE 且同级 `data` 目录不受影响；隔离测试管道 SDDL 备份与恢复；③ `write_minidump_for_path` 动态加载 `dbghelp.dll` 生成非空 `.dmp`；`write_diagnostic` 256 KiB 滚动且确认日志零用户拼音/候选词面泄漏；④ `stability_tests`：1,000 次 `ActivateEx -> 输入 -> 候选渲染 -> 上屏 -> Deactivate` 循环与 30 代取消压力后，进程句柄增量 `<= 16`、私有工作集增量 `< 8 MiB`。
- [ ] **Step 2: 验证跨目标检查失败**
  Run: `cargo check -p llm-ime-win --tests --target x86_64-pc-windows-msvc`
  Expected: FAIL。
- [ ] **Step 3: 实现 `system/{runtime_paths, backend_launcher, security, diagnostics}.rs` 并接入 `BackendWorker` 冷启动拉起链**
  `dbghelp.dll` 仅在 `LLM_IME_CRASH_DUMP=1` 或测试显式调用时通过 `LoadLibraryExW(..., LOAD_LIBRARY_SEARCH_SYSTEM32)` 按需加载。
- [ ] **Step 4: 验证全三架构跨目标 Clippy（及 Windows `product_tests` + `stability_tests`）**
  Run: `cargo clippy -p llm-ime-win -p llm-ime-dll --tests --target x86_64-pc-windows-msvc -- -D warnings`
  Expected: PASS。
- [ ] **Step 5: Commit**
  ```bash
  git add crates/llm-ime-win
  git commit -m "feat(ime-win): add backend launcher, AppContainer frontend ACL, crash dump, and stability suite"
  ```

---

### Task 14 (Build / Stage / CI): `scripts/build-ime-rs.ps1`、双平台 GitHub Actions CI 与一期端到端门禁

**Files:**
- Create: `scripts/build-ime-rs.ps1`
- Create: `.github/workflows/rust-ci.yml`

**Interfaces:**
- Consumes: `llm-ime-dll`（`LlmIme.dll`）与全部一期 Workspace 测试目标（Tasks 1–13），只读复用既有 `apps/ime/scripts/*.ps1` 与 `apps/ime/tests/{install_scripts,upgrade_matrix,installer_user_scope}.ps1`。
- Produces:
  - `pwsh -NoProfile -File scripts/build-ime-rs.ps1 [-Configuration Release|Debug] [-Architecture x64|x86|ARM64] [-LegacyCppBackend] [-GrantAppContainerAcl <Dir>] [-SkipTests]`
  - `.github/workflows/rust-ci.yml`（`linux-fast-verify` + `windows-msvc-gate` 双 Job）

- [ ] **Step 1: 编写 `scripts/build-ime-rs.ps1`（纯 ASCII 脚本以兼容 Windows PowerShell 5.1 / pwsh 7）**
  实现：① 将 `x64|x86|ARM64` 映射为 `{x86_64,i686,aarch64}-pc-windows-msvc` 执行 `cargo build`（当传 `-LegacyCppBackend` 时附加 `--features llm-ime-win/legacy-cpp-backend`）；② 将产出的 `LlmIme.dll` 复制暂存至 `apps/ime/build/$Configuration/LlmIme.dll`（非 x64 为 `apps/ime/build-$Architecture/$Configuration/LlmIme.dll`），保持 `apps/ime/**` 源码与脚本零字节改动；③ 内置 `Test-DiagMarkers` 扫描 10 条禁用字符串（命中即 `throw`）、`dumpbin /exports` 校验精确 4 个导出符号、`dumpbin /dependents` 校验零 `vcruntime*`（且未传 `-LegacyCppBackend` 时零 `winhttp.dll`）、校验 PE `FileDescription == "LLM IME TSF Text Service"` 与 4 段 `FileVersion`；④ 提供 `-GrantAppContainerAcl` 调用 `icacls <dir> /grant "*S-1-15-2-1:(OI)(CI)(RX)"`；⑤ 未传 `-SkipTests` 时运行 `cargo test --workspace` 与 3 套 PowerShell 安装回归套件。
- [ ] **Step 2: 编写 `.github/workflows/rust-ci.yml`**
  - `linux-fast-verify` (`ubuntu-latest`): `cargo test --workspace`、`cargo test -p llm-ime-proto --features legacy-cpp-wire`、安装 `x86_64`/`i686`/`aarch64-pc-windows-msvc` 并对 `llm-ime-win` + `llm-ime-dll`（含 `--features legacy-cpp-backend`）执行 `cargo clippy --tests --target <triple> -- -D warnings`。
  - `windows-msvc-gate` (`windows-latest`): 调用 `pwsh -NoProfile -File scripts/build-ime-rs.ps1 -Architecture x64`（跑通全部 Rust 单元/集成测试、`dumpbin`/`Test-DiagMarkers` 门禁及 `install_scripts.ps1`、`upgrade_matrix.ps1`、`installer_user_scope.ps1` 全 19 节用例），并额外构建校验 `x86` 与 `ARM64` `-SkipTests` 产物。
- [ ] **Step 3: 在 Linux 开发机执行全套本地门禁验证**
  Run:
  ```bash
  rustup target add x86_64-pc-windows-msvc i686-pc-windows-msvc aarch64-pc-windows-msvc
  cargo test --workspace
  cargo test -p llm-ime-proto --features legacy-cpp-wire
  for t in x86_64-pc-windows-msvc i686-pc-windows-msvc aarch64-pc-windows-msvc; do
    cargo clippy -p llm-ime-win -p llm-ime-dll --tests --target "$t" -- -D warnings
    cargo clippy -p llm-ime-win -p llm-ime-dll --features llm-ime-win/legacy-cpp-backend --tests --target "$t" -- -D warnings
  done
  git diff --exit-code -- apps/ime apps/backend-cpp
  ```
  Expected: 全部命令退出码 `0`（0 warnings，`apps/ime` 与 `apps/backend-cpp` 0 diff）。
- [ ] **Step 4: Windows 实机对接现有 C++ 后端端到端冒烟（一期封版清单）**
  在 Windows 实机运行 `pwsh -NoProfile -File scripts/build-ime-rs.ps1 -LegacyCppBackend` 构建暂存后执行 `apps/ime/scripts/register.ps1 -Execute`（或便携目录安装并赋 `frontend\` `S-1-15-2-1:(OI)(CI)(RX)`），在 Win32 应用（记事本/VS Code/浏览器）与 Win11 AppContainer 宿主中逐项确认：全拼/简拼/中英混输/部分前缀上屏、`v2016.8.8` & `v1+2*3`、`ualpha -> α`、`u,` 不上屏说明横幅、Shift 中英切换、语言栏右键 11 项菜单、DPI 拖动与深浅色主题切换全部正常。
- [ ] **Step 5: Commit**
  ```bash
  git add scripts/build-ime-rs.ps1 .github/workflows/rust-ci.yml
  git commit -m "ci(ime-rs): add build-ime-rs.ps1 staging gate and dual-OS GitHub Actions workflow"
  ```
