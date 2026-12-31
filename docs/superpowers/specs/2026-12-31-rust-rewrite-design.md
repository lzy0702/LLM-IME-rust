# LLM-IME 全栈 Rust 重写架构设计（一期 TSF 前端 + 二期推理后端 + LIM2 原生 IPC）

- 状态：设计稿 **R2（已合入冷审 1B/2B/3A 决策，待用户最终审批）**（本文档仅落盘正式架构设计，未修改任何既有产品源码或脚本）
- 日期：`2026-12-31`
- 范围：仅本文档 `docs/superpowers/specs/2026-12-31-rust-rewrite-design.md`（重写实施覆盖新增根级 Cargo Workspace、`crates/*`、`apps/ime-rs`、`apps/backend-rs`、新增构建包装脚本及二期切流时受控更新的打包/管道工具脚本；既有 `apps/ime/**` 与 `apps/backend-cpp/**` 永久保持 100% 字节级未改动）
- 只读证据来源：
  - 前端 C++ 与脚本：`apps/ime/CMakeLists.txt`、`apps/ime/LlmIme.def`、`apps/ime/src/{version.rc,dllmain.cpp,globals.cpp,class_factory.cpp,registration.cpp,display_attribute.cpp,composition_controller.cpp,text_service.cpp,candidate_window.cpp,candidate_layout.cpp,candidate_position.cpp,candidate_ui_element.cpp,candidate_accessibility.cpp,language_bar.cpp,input_state.cpp,symbol_table.cpp,special_input.cpp,msgpack.cpp,protocol.cpp,pipe_client.cpp,backend_worker.cpp,backend_launcher.cpp,runtime_paths.cpp,settings.cpp,settings_client.cpp,settings_watcher.cpp,security_utils.cpp,diagnostics.cpp}`、`apps/ime/include/llm_ime/*.h`（含 `candidate_wait.h`、`shift_tracker.h`、`launch_decision.h`、`globals.h`）、`apps/ime/scripts/*.ps1`、`apps/ime/tests/*.{cpp,h,ps1}`
  - 后端 C++ 与测试：`apps/backend-cpp/CMakeLists.txt`、`apps/backend-cpp/{build-llama.ps1,build.ps1,start.ps1,run.ps1,fetch-llama-src.ps1}`、`apps/backend-cpp/src/{main.cpp,device.h,device.cpp,engine.h,engine.cpp,backend.h,backend.cpp,candidates.h,candidates.cpp,pinyin.h,pinyin.cpp,dict.h,dict.cpp,char_index.h,char_index.cpp,model_index.h,model_index.cpp,english.h,english.cpp,mixed_input.h,mixed_input.cpp,mixed_candidates.h,mixed_candidates.cpp,user_lexicon.h,user_lexicon.cpp,charset.h,charset.cpp,utf8.h,utf8.cpp,msgpack.cpp,json.h,json.cpp,protocol.h,protocol.cpp,settings.h,settings.cpp,http_api.h,http_api.cpp,pipe_server.h,pipe_server.cpp}`、`apps/backend-cpp/test/**`
  - Web 管理端与资产契约：`apps/web/src/lib/{api-types.ts,api.ts}`、`apps/server/assets/{charset,dict,pinyin}/**`、`package.json`
  - 打包、验证、CUDA 环境与管道工具脚本：`apps/packaging/{install.ps1,install-sfx.ps1,uninstall.ps1,verify-full-package.ps1,start-backend-hidden.vbs,build-lunar-lake-dev.ps1,build-full-package.ps1,README-CUDA.md}`、`scripts/{build-release-matrix.ps1,check-backend-runtime-deps.ps1,cuda-env.ps1,npu-env.ps1,quit-for-update.ps1,register-backend-startup.ps1,suzu-long-ime-eval.mjs,cross-device-candidates.mjs,test-pipe.mjs,test-pipe-protocol.mjs}`、`scripts/energy-hwinfo/pipe-workload.mjs`
  - 历史专题规范：`docs/superpowers/specs/{2026-12-13-user-lexicon-design.md,2026-12-14-gui-latency-live-diagnosis-design.md,2026-12-15-gui-tail-spike-fix-design.md}`
  - 工具链与生态实测：Linux 开发机 `rustc 1.100.0 (0ef1bc386 2026-11-09)` / `cargo 1.100.0`、`crates.io` 在线索引（`windows 0.101.0`、`windows-core 0.101.0`、`windows-implement 0.101.0`、`tokio 1.55.1` 源码展开核验）

## 修订记录（R1 → R2，2026-12-31，独立实现者冷审收口）

| 决策编号 | 修订摘要（用户已拍板 `1B / 2B / 3A`） | 涉及章节 |
|---|---|---|
| **1B** | **AppContainer / Low-IL 开箱直连与客户端令牌完整性鉴权**：默认 `LIM2` 命名管道安全描述符授予 `TokenUser` (`GENERIC_ALL`)、`WinLocalSystemSid` (`GENERIC_ALL`)、`ALL APPLICATION PACKAGES` `S-1-15-2-1`（严格仅限 `FILE_GENERIC_READ \| FILE_GENERIC_WRITE`，禁 `GENERIC_ALL`/`WRITE_DAC`/`WD`）及低完整性标签 `S:(ML;;NW;;;LW)`；服务端通过 `ImpersonateNamedPipeClient` 识别 `ClientTrust::LowOrAppContainer`，拒绝 `PatchSettings` / `ResetSession`（返回 `PermissionDenied`），放行正常输入与词库学习链（`[设计者决策]`）；`CurrentUser` 安装目录 `frontend\` 增授 `S-1-15-2-1:(OI)(CI)(RX)`；旧 `WD` SDDL 严格隔离于测试兼容缝 | §1.3、§2.3、§4.2、§5.2、§6.2.2、§6.2.3、§7.3、§9.1、§10.1 |
| **2B** | **正式便携包默认内置 `ggml-cuda.dll` + `build-backend-rs.ps1` 变体参数**：`scripts/build-backend-rs.ps1` 支持 `-Variant openvino\|cuda\|all`（默认 `all`）与 `-BuildSuffix`；正式便携发布包（`mnn`/`cpm5`/`dual`）默认打包 `ggml-cuda.dll`（无 NVIDIA/CUDA 环境时由 `GGML_BACKEND_DL` 动态静默跳过），明确 `check-backend-runtime-deps.ps1` 与 `build-release-matrix.ps1` 对 `ggml-cuda.dll` 及系统 CUDA Runtime 的校验与可选捆绑策略（`[设计者决策]`） | §1.2、§4.3、§7.2、§9.1.1、§9.1.2、§9.3、§10.1 |
| **3A** | **二期纯 `LIM2` 彻底切流与工具/测试脚本全量迁移**：`apps/backend-rs` 管道服务端仅实现纯 `LIM2`（零 `LIM1`/行 JSON 分支）；Stage 2.5 物理删除 `legacy-cpp-wire` 与 `legacy-cpp-backend`，以纯 Rust `LIM2` 真模并发测试完整替代 `build-release-matrix.ps1` 中的 `ime ctest`（含 `cancellation_tests.cpp` 全 6 场景）与 `run-existing-tests.ps1`，并通过零依赖共享模块 `scripts/lib/lim2-client.mjs`（`[设计者决策]`）将 `pipe-workload.mjs`、`test-pipe-protocol.mjs`、`test-pipe.mjs` 迁移至 `LIM2` | §1.2、§1.3、§4.2、§5.4、§7.3.1、§9.1.2、§10.1 |

---

## 1. 意图与分期路线

本设计定义将 `llm-ime` 原生客户端与本地推理服务从 C++20 完整迁移至 Rust 的工程架构，采用**严格两期串行交付、原版 C++ 旁路保留对照**的稳健演进路线：

1. **一期（Phase 1 — 彻底重写 Windows TSF 前端）**：
   - 以 Rust 从零实现完整的 Windows Text Services Framework 输入法组件，产出可直接原位替换的 `LlmIme.dll`（覆盖 M0–M8 全部特性：COM/TSF 14 接口服务、内联预编辑与原子部分上屏、Direct2D/DirectWrite 横竖排自绘候选窗、UILess 候选列表接口、Raw UIA 无障碍片段树、GDI 语言栏图标与菜单、全双工命名管道客户端、后端守护拉起与崩溃转储/脱敏诊断）。
   - 一期即落地全新的强类型 Rust 原生 IPC 协议（`LIM2`），同时在编译特性 `legacy-cpp-wire` / `legacy-cpp-backend` 下隔离提供一套轻量临时旧后端适配层（兼容既有 `apps/backend-cpp` 的 `LIM1`/行分隔 JSON + WinHTTP `/api/settings` + `ReadDirectoryChangesW`），用于二期就绪前的联调回归。
2. **二期（Phase 2 — 彻底重写本地 LLM 推理与管理后端）**：
   - 以 Rust 从零实现后端核心算法与服务进程，产出同名可执行文件 `llm_ime_backend.exe`（覆盖拼音切分与纠错、70.8 万词静态词库 DP、单字与模型词表倒排索引、中英混输与 M33 驼峰模式、分层候选排序与同音提升、M13/M32 用户词库 v2 与异步持久化、简繁转换、多会话 KV 快照与滞回截断、全双工**纯 `LIM2`** 命名管道服务端及客户端完整性鉴权、以及供 Web 管理面板消费的 Axum HTTP `/api/*` 服务）。
   - 通过极薄 `bindgen` FFI 层对接仓库固定版本的预构建 `llama.cpp`（提交 `1579b02545274244eb159d204218d8dfab37baf0`），完整继承 `GGML_BACKEND_DL=ON` 动态后端插件体系，以**单一二进制**同时支持 `cpu`（AVX2 基线 + 运行时 ISA 分发）、`igpu`（OpenVINO `GPU.0`）、`npu`（OpenVINO `NPU`）与 `dgpu`（CUDA），正式便携发布包（`mnn`/`cpm5`/`dual`）默认随包携带 `ggml-cuda.dll` 与 `ggml-openvino.dll`，并修复既有 C++ 后端在 `GGML_BACKEND_DL` 下 CUDA 永久回退 CPU 的初始化缺陷。
   - 二期与一期前端在纯 `LIM2` 协议下完成全量对账验收、并将仓库内 Node 管道压测/能耗脚本与发布矩阵测试门禁全部迁移至 `LIM2` 与纯 Rust 测试套件后，物理删除 `legacy-cpp-wire` 与 `legacy-cpp-backend`，前后端管道均不保留任何 `LIM1` 或行分隔 JSON 分支。
3. **资产复用与历史代码保留边界**：
   - **`apps/ime/**` 与 `apps/backend-cpp/**` 永久 100% 字节级原样保留**：不修改、不删除其中的任何源码、CMake 或 PowerShell 脚本，既作为 A/B 行为与性能对照基线，也确保切流前 `scripts/build-release-matrix.ps1:176` 的工作树校验不被破坏。
   - **前端面板、资产与打包脚本复用及二期受控切流边界**：`apps/web`（React 19 + Vite + TanStack Router 管理后台）、`packages/ui`、`apps/server/assets`（拼音表、英文词表、词频表、静态词库与简繁映射）及 `apps/packaging/{uninstall.ps1,verify-full-package.ps1}` 原样复用；二期正式切流时仅受控更新 `package.json`、`scripts/{build-release-matrix.ps1,check-backend-runtime-deps.ps1}`、`apps/packaging/{install.ps1,start-backend-hidden.vbs,build-lunar-lake-dev.ps1}` 及 3 个 Node 管道工具脚本（详见 §9.1.2）。

---

## 2. 目标、非目标与反目标

### 2.1 核心目标

- **G1 功能零缩水 + 已知缺陷定向收口**：100% 保留既有前后端 M0–M8、M13–M36 的全部用户可见功能与持久化数据兼容性（`settings.json`、`user-words.json`、`backend-launch.env`、`runtime/server.json`、`backend-launch.txt`）；同时按用户已批准结论（见 §8）修复 4 项内存安全/硬件失效缺陷与 3 项既有 C++ 死代码/UX 缺陷。
- **G2 内部架构地道化（零历史包袱）**：在锁死外部契约的前提下，内部自由采用符合 Rust 所有权与并发模型的清晰分层（纯函数/无 `unsafe` 核心算法 Crate、显式 `CancelToken` 参数传递取代 `thread_local` 隐式状态、细粒度 STA 内部可变性取代裸指针重入）。
- **G3 注入式 DLL 级宿主安全**：`LlmIme.dll` 被注入到用户桌面几乎所有 GUI 进程（`explorer.exe`、浏览器、IDE、Office、Win11 AppContainer 应用）的地址空间中。必须消灭所有 Use-After-Free、悬垂 `OVERLAPPED` 栈帧写入、COM 跨套间数据竞争与跨 FFI 未捕获 panic，**严禁因输入法内部异常导致宿主进程崩溃或 `abort()`**。
- **G4 全双工原生 `LIM2` IPC 与沙箱开箱可用**：以单一持久化全双工重叠命名管道承载候选查询、**带内世代水位取消（`CancelGeneration`）**、提交学习与**服务端设置实时推送（`SettingsChanged`）**，配合精确的 `S-1-15-2-1` + `Low-IL` 管道 ACL 与服务端客户端令牌完整性鉴权，使 AppContainer / Low-IL 沙箱宿主开箱直连打字且无法越权篡改全局控制面设置，彻底消除旧架构 `CloseHandle` 断连风暴、`winhttp.dll` 依赖、`ReadDirectoryChangesW` 监听线程与 `PeekNamedPipe` 轮询线程。
- **G5 双轨可验证性**：所有与操作系统/FFI 解耦的核心逻辑（前端状态机、符号/特殊输入、候选排版几何、协议编解码、后端拼音/词典/混输/用户词库/会话管理、Axum HTTP 路由与安全守卫）均须在无 Windows SDK 与无 GGUF 模型的 Linux 主机上通过原生 `cargo test` 秒级执行。

### 2.2 非目标

- **不替换底层推理引擎**：不使用 `candle`、`burn`、`ort` 等替代 `llama.cpp`，也不在 Cargo `build.rs` 内重新编译 `llama.cpp`；直接复用 `apps/backend-cpp/build-llama.ps1` 产出的预构建库与 OpenVINO 编译图缓存（`ov-cache`）。
- **不做长期 C++/Rust 混搭兼容**：不追求新 Rust 前端与旧 C++ 后端（或反之）的长期跨版本混用；`LIM1` 兼容层仅服务于一期前端过渡联调，二期切流后物理删除。
- **不改动模型与 Web 界面业务**：不更改 GGUF 模型提示词模板结构、不重训或微调模型、不重写 `apps/web` TypeScript 前端代码。

### 2.3 反目标（架构红线）

- **严禁**在 `[profile.release]` 中设置 `panic = "abort"`（在进程内 COM DLL 中触发 `abort` 会直接杀死宿主应用并丢失用户未保存文档）。
- **严禁**在 `crates/llm-ime-proto`、`crates/llm-ime-fe-core`、`crates/llm-ime-be-core` 三个核心 Crate 中使用 `unsafe`（统一挂 `#![forbid(unsafe_code)]`）或引入 `windows`、`tokio`、C FFI 依赖。
- **严禁**在默认 `LIM2` 构建的 `LlmIme.dll` 中链接 `winhttp.dll` 或启动 `ReadDirectoryChangesW` 后台监听线程。
- **严禁**在生产 `LIM2` 命名管道上使用 `WD`（Everyone）宽泛 DACL，严禁向 `ALL APPLICATION PACKAGES`（`S-1-15-2-1`）授予 `GENERIC_ALL` / `WRITE_DAC` / `WRITE_OWNER` 权限，严禁放行低完整性或 AppContainer 客户端经管道执行 `PatchSettings` 或 `ResetSession`。
- **严禁**在 TSF STA 主线程（`OnTestKeyDown`/`OnKeyDown` 等回调）上直接读写命名管道或持有跨外呼 COM 接口的 `RefCell` 可变借用。
- **严禁**直接修改 `apps/ime/**` 或 `apps/backend-cpp/**` 下的既有文件。

---

## 3. 约束与外部契约

### 3.1 开发机与目标平台约束

| 环境 | 工具链与条件 | 承担的构建与验证职责 |
|---|---|---|
| **Linux 开发环境 / 快速 CI** | `x86_64-unknown-linux-gnu`，`rustc 1.100.0` / `cargo 1.100.0`；无 MSVC / Windows SDK / `rc.exe` / OpenVINO / CUDA / `ms_dict.tsv` / GGUF | ① 原生运行 `llm-ime-proto`、`llm-ime-fe-core`、`llm-ime-be-core` 全量单测与 `proptest` 属性测试；② 以 `--no-default-features`（`MockInferenceEngine`）原生运行 `apps/backend-rs` 的 Axum 17 路由与 5 级安全守卫实套接字测试；③ 安装 `rustup target add x86_64-pc-windows-msvc` 后对 `llm-ime-win` 与 `apps/ime-rs` 执行全量跨目标类型检查与 `cargo clippy -- -D warnings`。 |
| **Windows CI / 实机验证环境** | Windows 11 x64（及交叉目标 `x86`/`ARM64`），MSVC VS2022/VS2026、`rc.exe`、`dumpbin.exe`、PowerShell 7、OpenVINO `2026.5.1`、CUDA Toolkit、预构建 `llama.cpp` 树与 GGUF 模型 | ① 完整编译链接 `LlmIme.dll` 与 `llm_ime_backend.exe`；② 运行 TSF Mock 集成测试、隐藏窗口 D2D 渲染测试、UIA 测试、真实命名管道并发取消压力测试、句柄/内存泄漏稳定性测试；③ 运行 `test/replay` 词典+真模回放门禁、Suzu 370 题评测、跨设备一致性与安装包全链路冒烟测试。 |

### 3.2 `LlmIme.dll` ABI、GUID 与 PE 资源硬契约

为保证对 Windows TSF 子系统、`regsvr32.exe`、以及全部既有安装/升级/回滚/签名脚本实现**零感知原位替换**，`apps/ime-rs` 产出的 `LlmIme.dll` 必须逐项满足以下硬契约：

1. **6 个固定 GUID 与键盘配置标识（对齐 `apps/ime/include/llm_ime/globals.h:8-37`）**：
   - `CLSID_TEXT_SERVICE`：`{edf887c0-5e00-44de-842d-eec05c523eff}`
   - `GUID_PROFILE`：`{98e6b856-f293-4385-b119-276a03f48c07}`
   - `GUID_FUNCTION_PROVIDER`：`{0ae6342e-c59f-4faa-a537-a83925e3a8ef}`
   - `GUID_DISPLAY_ATTRIBUTE`：`{64bb54d2-3a95-4f5f-91bc-7149232dbe46}`
   - `GUID_CANDIDATE_UI_ELEMENT`：`{7de31c95-62a1-4a17-8f6a-91204b7d33c2}`
   - `GUID_IME_MODE_PRESERVED_KEY`：`{8f267c94-62d7-4a11-9f03-1786332abc5d}`
   - `PROFILE_TIP`（`zh-CN` `0x0804`）：`"0804:{EDF887C0-5E00-44DE-842D-EEC05C523EFF}{98E6B856-F293-4385-B119-276A03F48C07}"`
2. **导出表契约（对齐 `apps/ime/LlmIme.def`）**：
   - 通过 `build.rs` 注入 `cargo:rustc-cdylib-link-arg=/DEF:<abs_path>/LlmIme.def`，使 `dumpbin /exports LlmIme.dll` **仅且只导出**以下 4 个 `PRIVATE` 函数（不得泄漏任何 Rust mangled 或辅助 C 符号）：
     `DllCanUnloadNow`、`DllGetClassObject`、`DllRegisterServer`、`DllUnregisterServer`。
3. **PE 资源与版本信息契约（对齐 `apps/ime/src/version.rc` 与打包门禁）**：
   - 图标资源 ID `1`（对应 `ITfInputProcessorProfileMgr::RegisterProfile` 的 0 基图标索引 `kProfileIconIndex = 0`，复用 `apps/ime/assets/llm_ime.ico`）。
   - `STRINGTABLE` 资源 ID `101` = `"LLM IME"`（对应 `SetLanguageProfileDisplayName` 的 `kProfileDisplayNameResourceId = 101`）。
   - `VS_VERSION_INFO`：
     - `FileDescription` 必须精确等于 **`"LLM IME TSF Text Service"`**（`apps/ime/scripts/installation.ps1:118` 在备份与覆盖升级前强校验该字段，不匹配直接拒绝安装）。
     - `FileVersion` 与 `ProductVersion` 必须为 4 段格式 **`"<major>.<minor>.<patch>.0"`**，且与 `Cargo.toml` 的 `package.version` 自动同步（`apps/ime/scripts/package-ime.ps1:26` 与 `verify-package.ps1:21` 强校验该字段）。
     - `OriginalFilename` = `"LlmIme.dll"`，`ProductName` = `"LLM IME"`，`CompanyName` = `"llm-ime"`。
4. **CRT 静态链接契约（`+crt-static`）**：
   - 在 `.cargo/config.toml` 中对 `x86_64-pc-windows-msvc`、`i686-pc-windows-msvc`、`aarch64-pc-windows-msvc` 配置 `rustflags = ["-C", "target-feature=+crt-static"]`（等价 MSVC `/MT`）。
   - 默认构建的 `LlmIme.dll` 仅依赖 Windows 系统自带 DLL（`kernel32`、`user32`、`gdi32`、`advapi32`、`ole32`、`oleaut32`、`shell32`、`d2d1`、`dwrite`、`uiautomationcore`、`bcrypt`/`ntdll`），**零 `vcruntime140*.dll` 依赖、零 `winhttp.dll` 依赖**，在裸装 Windows 系统任意宿主进程中均可直接加载。
   - 对于二期 `llm_ime_backend.exe`：经核验全部 37 个 `llama.cpp` C 接口仅传递不透明指针与调用方缓冲区，无跨 DLL `malloc`/`free` 混用；`+crt-static` 使 `llm_ime_backend.exe` 自身输出 `"no CRT imports"`，完全通过 `scripts/check-backend-runtime-deps.ps1:57-70` 门禁（打包阶段仍继续为同目录的 `/MD` `llama.dll`/`ggml*.dll` 拷贝 VC++ Redist 与 `vcomp140.dll`）。

### 3.3 发布门禁、日志正则与 DLL 目录隔离硬契约

1. **二进制诊断标记零命中门禁（`scripts/build-release-matrix.ps1:134-165,325-330`）**：
   - `Test-DiagMarkers` 会将编译产出的 `LlmIme.dll` 与 `llm_ime_backend.exe` 原始字节同时按单字节编码（代码页 28591）和 UTF-16LE 解码，扫描以下 **10 条禁用子串**，任一命中即中止发版：
     `LLM_IME_LATENCY_DUMP`、`LLM IME latency`、`latency chain`、`latency dump`、`LLM_IME_CANCEL_TRACE`、`LLM_IME_CANCEL_EPOCH`、`cancel: type=`、`DumpNow`、`LLM_IME_TEST_MODEL`、`latency_trace`。
   - **硬性规则**：所有生产 Crate 的字符串字面量、日志模板、函数/符号名及环境变量读取键中，严禁出现上述 10 条子串中的任何一条。
2. **模型加载日志正则契约（`apps/packaging/verify-full-package.ps1:108,211`）**：
   - 打包冒烟脚本在 `backend-run*.log`（由 `start-backend-hidden.vbs:132` 重定向后端 `stdout` + `stderr` 生成）中按正则 `llama_model_loader: loaded meta data .* from (.+\.gguf)` 提取已加载的 GGUF 文件名进行断言。
   - **硬性规则**：`crates/llm-ime-llama` **不得**调用 `llama_log_set` 屏蔽或改写 `llama.cpp` 默认输出到 `stderr` 的 `llama_model_loader:` 日志行。
3. **OpenVINO 运行时目录隔离契约（M35/M36，`apps/backend-cpp/CMakeLists.txt:223-235`、`build-release-matrix.ps1:470-477`）**：
   - **严禁**将 `openvino.dll` 或 `tbb12.dll` 拷贝到 `llm_ime_backend.exe` 所在目录（`backend/` 根目录）。Windows 加载器优先加载 exe 同目录的 `openvino.dll`，而 OpenVINO 按自身所在目录相对解析硬件插件，会导致 `backend/openvino/openvino_intel_gpu_plugin.dll` 无法被发现并在 `GPU.0` 初始化时触发 `GGML_ABORT`。`openvino.dll`、插件 DLL 与非 debug 的 `tbb*.dll` 必须严格置于 `backend/openvino/` 并通过 `PATH` 前置解析；`ggml-openvino.dll` 与 `OpenCL.dll` 置于 `backend/` 根目录。

---

## 4. 方案比选与关键决策

### 4.1 Cargo Workspace 拓扑比选

| 维度 | 方案 A（选定）：根虚拟 `Cargo.toml` + 7-Crate（拆出 `crates/llm-ime-win` `rlib` + `apps/ime-rs` `cdylib` 薄壳） | 方案 B：根 `Cargo.toml` + 6-Crate（不拆 `llm-ime-win`，将 Win32 代码与 `DllMain` 合入单一 `apps/ime-rs` `["cdylib","rlib"]`） | 方案 C：前后端各自独立 Workspace（`apps/ime-rs/Cargo.toml` + `apps/backend-rs/Cargo.toml`） |
|---|---|---|---|
| Linux `--target x86_64-pc-windows-msvc` 检查 | **最优**：`crates/llm-ime-win` 无 `build.rs`、无 `.rc`/`.def`，100% Win32/TSF/D2D/UIA 代码零摩擦通过 `cargo clippy` | **有坑**：Cargo 在 `cargo check` 阶段仍会在宿主机编译执行 `build.rs`，资源编译脚本稍有不慎即阻塞 Linux 检查 | 跨 Workspace 需手动分别检查 |
| Windows `cargo test` 集成测试 | **最优**：测试二进制直接链接 `llm-ime-win`（`rlib`），绝不会把 `#[no_mangle] DllMain` 或 COM 导出符号混入测试 `.exe` | **冲突**：纯 `cdylib` 无法被 `tests/*.rs` 链接；改为 `["cdylib","rlib"]` 则把 `DllMain` 导出进测试 `.exe` 引发链接/加载副作用 | 双份 `target/` 与双份 `Cargo.lock`，构建翻倍 |
| 历史 C++ 目录保护与仓库约定 | 保持 `apps/ime` 与 `apps/backend-cpp` 零改动；符合 `apps/*` 放可部署产物、`crates/*` 放库模块的仓库直觉；`pnpm`/`turbo` 自动忽略无 `package.json` 目录 | 同左，但测试与 ABI 耦合 | 协议修改无法在单次 `cargo test` 中原子验证前后端一致性 |
| Crate 颗粒度 | **7 个**（已合并细碎的 `proto+common` 与 `llama-sys+llama`） | 6 个 | 分散且存在版本漂移风险 |

**决策**：采用 **方案 A（7-Crate 单一根级虚拟 Workspace）**。同时拒绝把 `llm-ime-proto` 与 `llm-ime-common` 拆成两个纯数据叶节点 Crate，以及把仅 37 个 C 函数的 `llama-sys` 与唯一消费方 `llm-ime-llama` 拆成两个 Crate，保持依赖图精简紧凑。

### 4.2 前后端 IPC 协议与序列化比选

| 维度 | 方案 A（选定）：全双工纯 `LIM2` + `postcard` v1 + 特性隔离的 `legacy-cpp-wire`/`legacy-cpp-backend` | 方案 B：全双工 `LIM2` + `rmp-serde`（MessagePack）或永久保留行 JSON 双协议嗅探 | 方案 C：继续沿用 `LIM1`（`MsgValue` 动态表 + `\x1f/\x1e` 打包串 + 断连取消 + WinHTTP 设置同步） |
|---|---|---|---|
| 类型安全与编码体积 | **最优**：强类型 Rust `enum`/`struct` 直编直解，变长整数紧凑二进制，无字段名字符串开销，`#![forbid(unsafe_code)]`，~1.5k LoC 零膨胀 | 自描述字段名开销不必要；双协议嗅探增加服务端长期维护与攻击面 | 字符串弱类型字典 + 二次解析 `\x1f/\x1e`，易出错 |
| 按键取消机制 | **带内 `CancelGeneration { session_id, up_to_generation }`**：单连接常驻，后端微秒级推进原子取消水位，绝不影响同连接在途 `Commit` | 同左 | 每次按键抢占均执行 `CancelIoEx` + `CloseHandle` 销毁重建内核管道句柄 |
| 设置同步与沙箱安全 | **服务端 `SettingsChanged` 实时推送 + 默认 `S-1-15-2-1` RW/`Low-IL` 管道 ACL + 客户端令牌完整性鉴权**：前端零 `winhttp.dll`、零文件监听线程，AppContainer 宿主开箱直连打字且禁止越权调用 `PatchSettings`/`ResetSession` | 同左 | 每个宿主进程加载 `winhttp.dll` + 常驻 `ReadDirectoryChangesW` 线程，AppContainer 无网络权限且无管道 ACL 放行 |
| 过渡联调与彻底退场 | 一期开启 `--features legacy-cpp-backend` 对接 `apps/backend-cpp`；二期 `apps/backend-rs` 仅实现纯 `LIM2`，工具脚本一并迁至 `LIM2` 后整块物理删除兼容层 | 长期保留旧协议分支 | 无需适配层，但把全部历史缺陷永久带入 Rust |

**决策**：采用 **方案 A**。

### 4.3 后端 `llama.cpp` + OpenVINO / CUDA FFI 比选

| 维度 | 方案 A：社区 `llama-cpp-2` Crate | 方案 B：纯 `libloading` 运行时动态符号表 + 手写 C `#[repr(C)]` 结构体 | 方案 C（选定）：薄专属 `crates/llm-ime-llama`（固定提交 `1579b025` `bindgen` 绑定 + 链接 `llama/ggml/ggml-base.lib`） |
|---|---|---|---|
| 对齐固定提交 `1579b025` 与扩展 API | **不可行**：捆绑不同上游提交，缺失本项目依赖的 `llama_batch_ext_*`、`llama_process` 与 `ggml-openvino` 定制树 | 可按名加载函数，但无头文件级静态校验 | **100% 精确匹配**：直接由 `.tools/llama-cpp-master/include/{llama,ggml-backend}.h` 生成绑定 |
| 按值传参结构体 ABI 安全（`llama_model_params` / `llama_context_params`） | 不适用 | **高危**：手写大结构体字段偏移一旦偏差即静默破坏栈内存 | **编译期安全**：预生成绑定入库 + `sizeof`/`offsetof` 单测静态断言 |
| OpenVINO (`GPU.0`/`NPU`) 与 CUDA 支持 | **破坏既有构建**：Cargo 内置 CMake 重编会破坏 `build-llama.ps1` 与 `ov-cache` | 支持 `GGML_BACKEND_DL` | **原生复用**：`GGML_BACKEND_DL=ON` 下编译期仅链接 `llama/ggml/ggml-base.lib`，单二进制通吃四设备，正式便携包默认同时内置 `ggml-openvino.dll` 与 `ggml-cuda.dll` |
| Linux 无 `.lib` 开发体验 | 失败 | 可编译 | 通过 `apps/backend-rs` 的 `feature = "llama-ffi"` 门控，Linux 下用 `MockInferenceEngine` 编译测试全部核心与 HTTP 代码 |

**决策**：采用 **方案 C**。

---

## 5. Workspace 拓扑与全新 `LIM2` IPC 规范

### 5.1 7-Crate 无环依赖拓扑（DAG）与受审计依赖清单

```mermaid
flowchart TD
  subgraph Phase1["一期：Windows TSF 前端"]
    ImeDll["apps/ime-rs<br/>(cdylib: LlmIme.dll, .def + .rc)"]
    ImeWin["crates/llm-ime-win<br/>(rlib: TSF/COM/D2D/UIA/PipeWorker, 0 build.rs)"]
    FeCore["crates/llm-ime-fe-core<br/>(#![forbid(unsafe_code)], 纯状态机/符号/u-v/排版/菜单)"]
  end

  subgraph Phase2["二期：本地 LLM 推理与管理后端"]
    BeBin["apps/backend-rs<br/>(bin: llm_ime_backend.exe, Axum HTTP + Tokio Pipe + AsyncPersist)"]
    BeLlama["crates/llm-ime-llama<br/>(llama.cpp 1579b025 37-fn FFI + 两阶段 DeviceManager)"]
    BeCore["crates/llm-ime-be-core<br/>(#![forbid(unsafe_code)], InferenceEngine trait + 拼音/词典/混输/词库/会话)"]
  end

  Proto["crates/llm-ime-proto<br/>(#![forbid(unsafe_code)], LIM2 + postcard + Settings/Env/Discovery + optional legacy-cpp-wire)"]

  ImeDll --> ImeWin
  ImeWin --> FeCore
  ImeWin --> Proto
  FeCore --> Proto

  BeBin -->|optional feature: llama-ffi| BeLlama
  BeBin --> BeCore
  BeBin --> Proto
  BeLlama --> BeCore
  BeLlama --> Proto
  BeCore --> Proto
```

- **根 `Cargo.toml` 关键配置**：
  - `resolver = "2"`，`edition = "2024"`（或 `"2021"`，全面兼容 `rustc 1.100.0`）。
  - `default-members = ["crates/llm-ime-proto", "crates/llm-ime-fe-core", "crates/llm-ime-be-core"]`：保证在 Linux 开发机直接执行裸 `cargo test` 与 `cargo clippy` 时零配置全绿通过。
  - `[profile.release]`：**显式保持 `panic = "unwind"`**（默认值，严禁设为 `"abort"`），开启 `lto = "thin"`、`codegen-units = 1`、`strip = "none"`（保留 PDB 符号供 `MiniDumpWriteDump` 事后符号化，且发布包不打包 `.pdb`）。

| Crate 路径 | 包名（`Cargo.toml`） | 类型 | `unsafe` 策略 | 生产依赖（最小受审计集合） |
|---|---|---|---|---|
| `crates/llm-ime-proto` | `llm-ime-proto` | `rlib` | `#![forbid(unsafe_code)]` | `serde = { version = "1", features = ["derive"] }`、`postcard = { version = "1", features = ["alloc"] }`、`serde_json = "1"`、`thiserror = "2"` |
| `crates/llm-ime-fe-core` | `llm-ime-fe-core` | `rlib` | `#![forbid(unsafe_code)]` | `llm-ime-proto`、`encoding_rs = "0.8"`（跨平台 GBK/CP936 严格解码 `vgb<hex>`） |
| `crates/llm-ime-win` | `llm-ime-win` | `rlib` | 允许（限 COM/Win32 FFI 封装，全边界守卫） | `llm-ime-fe-core`、`llm-ime-proto`、`windows = "0.101"`、`windows-core = "0.101"` |
| `apps/ime-rs` | `llm-ime-dll`（`lib.name = "LlmIme"`） | `cdylib` | 允许（仅 5 个 DLL 导出入口 + `build.rs`） | `llm-ime-win`、`windows-core = "0.101"`；`[build-dependencies]`：`winresource` 或 `embed-resource`（非 Windows 且无 `llvm-rc` 时跳过） |
| `crates/llm-ime-be-core` | `llm-ime-be-core` | `rlib` | `#![forbid(unsafe_code)]` | `llm-ime-proto`、`serde`、`serde_json`、`indexmap = "2"`（确定性插入序消除 Hash 抖动） |
| `crates/llm-ime-llama` | `llm-ime-llama` | `rlib` | 允许（限 37 个 `llama.cpp` C FFI 封装） | `llm-ime-be-core`、`llm-ime-proto` |
| `apps/backend-rs` | `llm-ime-backend`（`[[bin]] name = "llm_ime_backend"`） | `bin` | 允许（仅限管道 DACL、`SO_EXCLUSIVEADDRUSE`、`WaitForSingleObject` 进程交接） | `llm-ime-be-core`、`llm-ime-proto`、`llm-ime-llama`（`optional = true`）、`tokio = { version = "1.55", features = ["rt-multi-thread", "net", "io-util", "sync", "time", "macros"] }`、`axum = "0.8"`、`tower-http = { version = "0.6", features = ["fs"] }`、`socket2 = "0.5"`；`[target.'cfg(windows)'.dependencies]` `windows-sys` / `windows = "0.101"` |

> **关键版本核验说明（为什么锁定 `windows = "0.101"` 而非 `"0.61"`）**：经对 `crates.io` 在线索引与源码包直接解包核验，`windows 0.61.0` 与 `0.61.2` 已被官方 `yank`，更重要的是 `0.61.x` 所依赖的 `windows-implement 0.60.0` 在生成 `QueryInterface` 时**无条件应答 `IID_IAgileObject` 与 `IID_IMarshal`（自由线程封送器）**，既无 `Agile = false` 开关也无 `Send + Sync` 约束——在 `ThreadingModel = "Apartment"` 的 TSF STA 组件中会导致 COM/UIA 从 MTA 工作线程跨套间直调方法，引发严重的数据竞争 UB。最新稳定版 **`windows = "0.101"`（`0.101.0`，MSRV `1.85`，完全兼容 `rustc 1.100.0`）** 已原生支持 `#[implement(..., Agile = false)]` 并强制 `'static + Send + Sync` 静态检查，从根源上闭合了 COM 套间线程安全漏洞。

### 5.2 `LIM2` 二进制帧协议与完整消息 Schema

1. **线帧格式（Little-Endian 定长头 + `postcard` 负载）**：
   - 帧头固定 **8 字节**：`magic: [u8; 4] = *b"LIM2"` + `payload_len: u32`（小端 `to_le_bytes()`）。
   - 硬上限常量：`pub const MAX_FRAME_BYTES: u32 = 4 * 1024 * 1024;`（4 MiB）。
   - **解码前预分配守卫**：读取 8 字节头后，必须**在分配任何负载 `Vec<u8>` 之前**依次校验：
     ① `magic == *b"LIM2"`；② `payload_len <= MAX_FRAME_BYTES`；③ `let cap = usize::try_from(payload_len)?`（防止 32 位 `i686` 溢出）。任一失败立即断开当前管道连接且不分配内存。
2. **规范 Rust 消息类型定义（`llm_ime_proto::lim2`）**：

```rust
pub const LIM2_PROTO_VERSION: u16 = 1;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ClientFrame {
    pub req_id: u64,
    pub msg: ClientMsg,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum ClientMsg {
    /// 连接建立后的首个握手帧；返回服务端当前快照设置并按需预热会话。
    Hello {
        proto_ver: u16,
        session_id: String,
        warmup: bool,
    },
    /// 请求候选列表（唯一可被 CancelGeneration 协作取消的请求类型）。
    QueryCandidates {
        session_id: String,
        generation: u64,
        raw_keys: String,
        limit: u16, // 默认 512
    },
    /// 带内世代水位取消：无需断开管道，立即取消该会话 generation <= up_to_generation 的排队及在途解码。
    CancelGeneration {
        session_id: String,
        up_to_generation: u64,
    },
    /// 提交上屏文本（部分前缀上屏 is_new=false, update=true；最终整词上屏 is_new=true, update=true）。
    /// 事务性操作：后端绝不因 CancelGeneration 中断 Commit。
    /// [设计者决策] 允许 LowOrAppContainer 沙箱客户端正常执行 Commit（含用户词库学习与会话 KV 推进），确保 Win11 记事本 / Edge / UWP 应用打字与学词体验无损。
    Commit {
        session_id: String,
        text: String,
        is_new: bool,
        update: bool,
        learn: bool,
    },
    /// 清空指定会话的上下文与 KV 历史（仅限 MediumOrHigher 客户端；LowOrAppContainer 返回 PermissionDenied）。
    ResetSession {
        session_id: String,
    },
    /// 读取前端消费的实时设置快照（MediumOrHigher 与 LowOrAppContainer 均可读取）。
    GetSettings,
    /// 语言栏菜单发起的轻量设置变更（如简繁模式、全半角标点切换），直接走管道落盘并广播，零 WinHTTP。
    /// 权限要求：仅限 MediumOrHigher 客户端调用；LowOrAppContainer 一律返回 PermissionDenied。
    PatchSettings(FrontendSettingsPatch),
    /// 启动器健康探测帧。
    Ping,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum ServerFrame {
    Response {
        req_id: u64,
        settings_epoch: u64,
        result: Result<ServerResp, RpcError>,
    },
    /// 服务端主动推送帧（当 Web /admin 或任一 MediumOrHigher 宿主经 PatchSettings 修改设置时广播给所有活跃管道连接）。
    Push(ServerPush),
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum ServerResp {
    Welcome {
        proto_ver: u16,
        session_id: String,
        settings: FrontendSettings,
    },
    Candidates {
        generation: u64,
        total: u32,
        items: Vec<WireCandidate>,
        punct_style: PunctStyle,
    },
    /// 被 CancelGeneration 提前终止的 QueryCandidates 返回此轻量确认，保持 req_id 一一闭合且零断连。
    Cancelled {
        generation: u64,
    },
    Committed {
        committed_text: Option<String>,
        punct_style: PunctStyle,
    },
    Settings(FrontendSettings),
    Ack,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WireCandidate {
    pub word: String,
    pub consumed_keys: u16,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum ServerPush {
    SettingsChanged {
        settings_epoch: u64,
        settings: FrontendSettings,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RpcError {
    pub code: RpcErrorCode,
    pub message: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum RpcErrorCode {
    InvalidRequest,
    VersionMismatch,
    InvalidSettingsPatch,
    /// 低完整性（Low-IL）或 AppContainer 沙箱客户端调用受限控制面操作（PatchSettings / ResetSession）时拒绝。
    PermissionDenied,
    EngineFailure,
    Internal,
}
```

### 5.3 Windows 全双工命名管道并发与无死锁 / 无 UB 硬性不变量

在单一 Win32 命名管道连接上同时运行异步请求、带内取消（`CancelGeneration`）与服务端主动推送（`SettingsChanged`），前后端必须严格遵守以下三条并发工程不变量：

1. **Win32 重叠全双工内核铁律**：
   - 服务端使用 `PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_REJECT_REMOTE_CLIENTS`，客户端使用 `CreateFileW(..., GENERIC_READ | GENERIC_WRITE, 0, None, OPEN_EXISTING, FILE_FLAG_OVERLAPPED, None)`。
   - 同一 `HANDLE` 上同时挂起的 `ReadFile` 与 `WriteFile` **必须各自拥有完全独立的 `OVERLAPPED` 结构体、独立的堆固定（`Pin<Box<[u8]>>`）读写缓冲区、以及各自独立的手动重置事件句柄（`read_event` 与 `write_event`）**。严禁读写共用同一个 `hEvent`。
   - 任何封装重叠 I/O 的结构体（`OverlappedReadOp` / `OverlappedWriteOp`）必须在 `Drop` 中无条件按序执行：`CancelIoEx(handle, &self.overlapped)` -> **阻塞式** `GetOverlappedResult(handle, &self.overlapped, &mut transferred, TRUE)`，确认内核 I/O 完成包彻底排空后才允许释放缓冲区与 `OVERLAPPED` 内存，从根源上杜绝内核异步写坏已回收内存（C++ A2 类 UAF）。
2. **前端 `BackendWorker` 单线程全双工事件循环（永不中途取消 `ReadFile`）**：
   - **TSF STA 线程零 I/O**：STA 按键与菜单线程仅向 `BackendWorker` 的优先级队列写入指令并 `SetEvent(queue_event)`，绝不触碰管道句柄。
   - **禁止按键更替时 `CancelIoEx` 读通道**：在持久化字节流管道（`PIPE_TYPE_BYTE`）上，一旦对已传输半帧数据的 `ReadFile` 调用 `CancelIoEx`，后续帧边界将永久错位失步！因此连接建立后，`BackendWorker` 始终保持**唯一一个常驻挂起的 `OverlappedReadOp`** 直至连接断开或 Worker 退出。
   - **事件驱动多路复用**：`BackendWorker` 线程阻塞于 `WaitForMultipleObjects([read_event, queue_event, shutdown_event], FALSE, next_deadline_ms)`：
     - **空闲推送（`<1ms`）**：用户未打字时 `read_event` 处于内核零开销等待；一旦 Web `/admin` 修改设置，后端广播 `ServerFrame::Push(SettingsChanged)` 立即唤醒 `read_event`，Worker 解析并投递 `PostMessageW(backend_hwnd, WM_APP + 41)` 更新 STA 语言栏，无需 `winhttp.dll` 或 `ReadDirectoryChangesW`。
     - **在途秒级取消**：当第 `1` 代 `QueryCandidates` 仍在后端解码、用户按下下一键（第 `2` 代）时，`queue_event` 立即唤醒 Worker；Worker **不触碰在途 `read_ov`**，直接通过独立的 `OverlappedWriteOp` 连续写出 `CancelGeneration { up_to_generation: 1 }` 与 `QueryCandidates { generation: 2 }`（队列中尚未发出的旧世代候选请求则在出队时直接原子跳过并记入 `cancelled` 计数；队列优先级保持 `Candidates` 插队到低优先级 `GetSettings` 之前，且重复 `GetSettings` 原地合并）。
3. **后端 `NamedPipeServer` 读写任务分离与 `watch` 背压合并（防死锁铁律）**：
   - 经对 `tokio 1.55.1` `named_pipe.rs` 核验，使用 `ServerOptions::new().first_pipe_instance(is_first).reject_remote_clients(true).access_inbound(true).access_outbound(true).pipe_mode(PipeMode::Byte).in_buffer_size(65536).out_buffer_size(65536).create_with_security_attributes_raw(pipe_path, &mut sa as *mut _ as *mut c_void)` 创建服务端实例，客户端接入后调用 `tokio::io::split(server)` 拆分为非阻塞 IOCP 读半部与写半部，分别交由两个独立 Tokio 任务持有：
     - **Reader Task**：持续读取 `LIM2` 帧（在读入首帧后立即执行一次 §7.3.2 的 `ImpersonateNamedPipeClient` 客户端完整性测定并缓存 `ClientTrust`）。收到 `CancelGeneration { session_id, up_to_generation }` 时**不进引擎串行队列**，直接以 `fetch_max(up_to_generation, Ordering::Release)` 推进 `SessionCancelMap` 中该会话的原子取消水位，使正在执行 `complete_sentence` 的引擎工作线程在当前 chunk 结束处立即中止解码并返回 `ServerResp::Cancelled`；当管道读到 EOF（宿主进程退出）时，自动将该连接关联的在途候选请求标记取消，**彻底取代 C++ `pipe_server.cpp:286-302` 的 `PeekNamedPipe` 1..50ms 轮询线程**。
     - **Writer Task**：`tokio::select!` 同时监听有界 `mpsc::Receiver<ServerFrame>`（容量 `16`，承载该连接自身的 RPC 响应）与 **`tokio::sync::watch::Receiver<SettingsSnapshot>`**（承载全局设置变更广播）。`watch` 通道天然将任意高频设置变更合并为**最新 1 份快照**，且仅在当前连接写通道就绪时写出——即便某个后台/最小化 UWP 宿主被系统挂起不再读取管道，也绝不会因设置广播撑满 64 KiB 内核管道缓冲而反压阻塞后端或其他宿主连接。

### 5.4 一期临时旧后端兼容层范围与纯 `LIM2` 彻底退场条件

- **特性开关严格隔离（仅限一期前端）**：
  - `crates/llm-ime-proto`：`legacy-cpp-wire`（默认关闭）。包含约 220 行纯安全 Rust `msgpack` 编解码器（严格复刻 `msgpack.cpp` 预分配上限：`payload <= 4 MiB`、嵌套深度 `<= 32`、数组 `<= 4096`、Map `<= 8192`、仅字符串键、禁止尾随字节、无符号数兼容 `UInt` / 非负 `Int` / 有限非负整数 `f64`）、`LIM1` `u32 BE` 帧头（严格保持 `pipe_server_test.cpp:236-255` 边界：`len > 4 MiB` 断连，`len == 4 MiB` 读取并返回错误帧不断连）、`\x1f`/`\x1e` `cand` 打包串编解码（上限 4096 行，容忍末尾单个 `\x1e`）。
  - `crates/llm-ime-win`：`legacy-cpp-backend`（启用 `llm-ime-proto/legacy-cpp-wire`，默认关闭；仅一期单测与对接 `apps/backend-cpp` 联调时开启）。包含：
    1. 旧版半双工 `ClosePipe`-on-cancel 管道客户端及**瞬态错误不降级不变量**（`BROKEN_PIPE`、`PIPE_NOT_CONNECTED`、`NO_DATA`、`ERROR_TIMEOUT`、`ERROR_SEM_TIMEOUT`、`ERROR_FILE_NOT_FOUND` 在 **1× 超时预算**内直接失败并保持 `binary_mode = true`；仅 `ERROR_ACCESS_DENIED` 或非 `LIM1` 响应才降级为 `\n` 分隔 JSON，且 `commit` 绝不在同次调用内自动重试）。
    2. `WinHTTP` `/api/settings` 读写客户端与 `ReadDirectoryChangesW` `settings.json` 目录监听线程（`CompareStringOrdinal(..., TRUE)` 精确匹配文件名，忽略高频 `user-words.json` 写盘）。
- **纯 `LIM2` 彻底退场（决策 `3A`）**：
  - 二期 `apps/backend-rs` 的命名管道服务端**从一开始即仅实现纯 `LIM2` 协议**，不引入任何 `LIM1`/MessagePack 或行分隔 JSON 嗅探分支。
  - 在 Stage 2.5 完成真模回放门禁、纯 Rust `LIM2` 6 场景真模并发取消回归、以及将 3 个 Node 管道工具脚本迁移至 `LIM2`（见 §9.1.2）后，在 Workspace 中**物理删除** `legacy-cpp-wire` 与 `legacy-cpp-backend` 特性及对应源码模块，达成前后端 100% 纯 `LIM2` 收敛。

### 5.5 磁盘文件与 Web 管理面板永久共享契约

1. **`settings.json` 全部 14 项字段、校验模式差异与初始默认值差异（`crates/llm-ime-proto::settings`）**：
   - 完整字段（对齐 `apps/web/src/lib/api-types.ts:26-47` 与 `apps/backend-cpp/src/settings.h:21-42`）：
     `fuzzy` (`false`)、`jianpin` (`true`)、`autoCorrect` (`true`)、`shuangpin` (`false`)、`camelCaseEnglish` (`false`)、`charset` (`"off"|"simplified"|"traditional"`)、`punctStyle` (`"full"|"half"|"auto"`，默认 `"full"`)、`pageSize` (`1..=9`，默认 `9`)、`fontSize` (`8..=32`，默认 `14`)、`pageKeys`（`commaPeriod: true`、`minusEqual: true`、`brackets: false`、`pageUpDown: true`）、`device` (`"auto"|"cpu"|"igpu"|"npu"|"dgpu"`，默认 `"auto"`)、`model` (`""`)、`contextSize` (`1024..=8192`，默认 `4096`)、`contextSlots` (`1..=8`，默认 `1`，当前引擎固定单序列，HTTP PATCH 仅接受 `1`）。
   - **必须保留的前后端默认 `charset` 差异**：前端未与后端完成首次握手前的 `FrontendSettings::default().charset` 为 **`CharsetMode::Off`**（`apps/ime/include/llm_ime/protocol.h:27`，语言栏菜单简/繁均不误打勾），而后端 `BackendSettings::default().charset` 为 **`CharsetMode::Simplified`**（`apps/backend-cpp/src/settings.h:30`）。连接建立后 `ServerResp::Welcome` 立即将后端真实设置同步至前端。
   - **三种解析模式严格区分**：
     - `FrontendSettings::from_json_strict`（解析 `/api/settings` 响应，支持剥离外层 `{"settings": ...}`）：越界数值、错误类型或未知枚举立即报错拒绝（其中 `camelCaseEnglish: null` 按缺省 `false` 处理，非布尔非 `null` 报错）。
     - `BackendSettings::load_lenient`（启动加载环境变量 `LLM_IME_*` 含历史别名 `LLM_IME_CONTEXT_SIZE`/`LLM_IME_BACKEND` 及设备别名 `cuda->dgpu`、`gpu|vulkan->igpu`，再叠加 `settings.json`）：损坏 JSON 或单字段类型错误自动回退默认值；**数值必须先在 `i64` 空间做饱和夹取再窄化**（保证 `4294967296` 或超大整数夹取为 `8192`/`8`，绝不因 32 位截断回绕为 `0`，对齐 `settings_test.cpp:193-244`）。
     - `BackendSettingsPatch::validate_http_strict`（供 `POST /api/settings` 使用）：任何越界、非整数、未知枚举、`contextSlots != 1`、或不在 `ScanModelCatalog` 枚举目录内的非空 `model`（同时天然阻断路径穿越）一律返回 HTTP `400` 且不触碰磁盘；`"model": ""` 视为合法清除覆盖。
2. **`.env` 与 `backend-launch.env` 精确读写契约**：
   - `merge_env_file_lines` 与 `remove_env_file_entry`：原样保留注释行、空行、原有 CRLF/LF 换行风格与末尾换行约定，替换首个匹配 `^\s*KEY\s*=` 的行并删除后续重复项。
   - `read_env_file_value`：精确复刻 `apps/packaging/start-backend-hidden.vbs:166-178` 的 `LoadEnvFile` 语义——剥离第 1 行 UTF-8 BOM，仅 `Trim` 整行首尾空白，**不裁剪 `=` 两侧空白**，按首个 `=` 切分为两段（要求 `=` 位置 `>= 1`，值保留后续所有 `=`），同键后出现的行覆盖先出现的行。
3. **服务发现与启动配置契约**：
   - `runtime/server.json`：`{ "url", "host", "port", "pid", "instanceId", "startedAt" }`，由后端在 HTTP 与首管道均监听就绪后经 `.tmp` + 原子重命名写出，退出时校验 `instanceId` 归属后清理；前端 `admin_page_url_from_discovery` 限制文件 `<= 16 KiB`、URL `<= 2048` 字符、仅允许 `http(s)://` 且不含空白/控制字符，拼接 `/admin`，失败回退 `http://127.0.0.1:40001/admin`。
   - `backend-launch.txt`（5 行格式：`<vbs_path>`、`<backend_dir>`、`# llm-ime-installer`、`<data_dir>`、`<pipe_path>`）：支持剥离首行 BOM，并实现跨登录会话 ID 自动重靶向（`...\llm-ime\sessions\<纯数字>` -> 当前 `SessionId`；`\\.\pipe\llm_ime_s<纯数字>` -> 当前 `SessionId`；非纯数字后缀自定义路径如 `llm_ime_s99999x` 原样保留不改写）。

---

## 6. 一期前端详细设计（`crates/llm-ime-fe-core` + `crates/llm-ime-win` + `apps/ime-rs`）

### 6.1 平台无关前端核心（`crates/llm-ime-fe-core`，`#![forbid(unsafe_code)]`）

所有内部文本统一采用地道 UTF-8 `String`（`raw_keys` 恒为纯 ASCII，因此 `consumed_keys: usize` 在 UTF-8 字节、Unicode 标量值与 UTF-16 码元三者间严格恒等）；UTF-8 ↔ UTF-16 严格转换（拒绝孤立代理项，等价 `WC_ERR_INVALID_CHARS`）仅在 `llm-ime-win` 的 Win32/TSF 边界执行一次。按键输入抽象为无 Windows 头文件依赖的 `VirtualKey(pub u16)` 与 `KeyModifiers { pub control: bool, pub alt: bool, pub win: bool, pub shift: bool, pub character: Option<char> }`。

| 原 C++ 模块（`apps/ime/`） | Rust 模块（`llm_ime_fe_core::*`） | 核心职责与锁死的状态机/边界不变量 |
|---|---|---|
| `input_state.{h,cpp}` | `input_state` | `InputStateMachine`：上限 `MAX_RAW_KEYS = 256`、`MAX_CANDIDATES = 512`、`page_size` `1..=9`。① `preview_key(&self)` 严格纯函数幂等（支撑 `OnTestKeyDown`）；② **`apply_candidates` 必须执行 `generation += 1; candidates_generation = generation`**（作废加载期间缓存的 `OnTestKeyDown` `CommitRaw` 预览），而 **`set_offline` 仅置 `candidates_generation = generation` 不递增 `generation`**；③ 候选去重键为 `(consumed_keys, word)`；④ 部分上屏（`0 < consumed_keys < raw_keys.len()`）裁去前缀 `raw_keys[..consumed_keys]`、递增 `generation`、置 `loading = true` 并以 `is_new = false` 提交学习；⑤ 小数点规则：非组词态且上一提交末尾为数字时 `'.'` 强制输出半角 `"."`（`3.14`），而 `','` 仍输出 `"，"`（`14，`）；弯引号 `‘’`/`“”` 仅在实际提交全角引号时翻转开闭状态；覆盖全部 22 组标点映射、Full/Half/Auto 三模式与 4 组翻页键开关；⑥ M33 `camel_case_english`：开启时 `Shift+A..Z` 直接追加大写字母（`Shift+U`/`V` 不触发特殊模式），256 键溢出 `CommitRaw` 保留大写后缀；⑦ 纳入 §8.2 用户批准的 `v` 模式运算符放行与 `PreviewPunctuation` `!informational && !local` 修正。 |
| `shift_tracker.h` | `shift_tracker` | `track_shift_combo(vk, shift_down, other_mod_down, combo_used) -> bool`：按下 `VK_SHIFT`/`LSHIFT`/`RSHIFT` 时重置为 `other_mod_down`，其余键期间更新为 `combo_used \|\| shift_down`，仅纯 Shift 单击松开时切换中英模式。 |
| `candidate_wait.h` | `candidate_wait` | **`CANDIDATE_REFRESH_WAIT = Duration::from_millis(400)`**（核对自 `candidate_wait.h:18`）。**防丢失唤醒不变量**：每轮循环必须在调用 `drain()` **之前**先读取 `seq = snapshot_seq()`；若 `drain()` 后已有新鲜候选或已不在 `loading && composing` 则立即返回，否则以 `max(1ms, deadline - now)` 调用 `wait_since(seq, slice)`。 |
| `symbol_table.{h,cpp}` | `symbol_table` | 零堆分配编译期常量 `NAME_TABLE`。支持 `query_symbol_candidates`、`query_symbol_category_candidates`（`"xh"` 前置 `1..=10` 序号变体；`"zm"` 追加 37 个注音符号 `ㄅ..ㄩ`）及 `merge_inline_symbol_candidates`（数字拼音 `"yi".."wan"` 在固定槽位 **`[2, 4, 5, 7, 9]`** 交错插入 `[汉字, 带圈<=20, 罗马, 阿拉伯, 全角]`，精确符号名插在 `2 + i`，按 `word` 去重并标记 `local = true`）。 |
| `special_input.{h,cpp}` | `special_input` | `u`/`uu`/`v` 单行提示（`informational = true`）。`U` 模式剥离 `'` 后依次查 `uu{dw,xh,ts,bd,sx,jh,zm}` -> 笔画表（`h,s,p,n,z,d`）-> 笔顺拼音混合表 -> 拆字表 -> **回退 `query_symbol_candidates`（`NAME_TABLE`，§8.2 用户批准修复）**。`V` 模式优先级：① `uc<1..6 hex>`（`char::from_u32` 拒绝代理项）与 `gb<偶数 hex>`（**`encoding_rs::GBK.decode_without_bom_handling_and_without_replacement`** 实现跨平台无损 `MB_ERR_INVALID_CHARS` 等价解码，限 `<= 16` UTF-16 码元）；② 单点/双点日期与 `元角分厘` 大小写金额（2 位年补 `20xx`，拒绝 ≥5 位年）；③ `HH:MM[:SS]` 中文时间；④ 递归下降 `ExpressionParser`（`+-*/`、右结合 `^`、一元 `+-`、`0..=20` 整数阶乘 `!`、`sin/cos/tan/sqrt/abs/exp/log`、12 位有效数字格式化且**仅裁剪 `'e'/'E'` 之前的尾随零**，§8.1 修复）；⑤ `0..=10000` 九种数字变体。 |
| `candidate_layout.{h,cpp}` + `candidate_position.{h,cpp}` | `candidate_layout` | 纯几何值类型 `RectF`/`RectI`/`SizeI`/`PointI`。横排首行预留导航区宽度（`2*28 + indicator_w + 12`）、次行起占满全宽；行高 `1.25 * clamp(font, 8, 32)`；超长词折行 `ceil(text_w / max(1, w - 16))`；竖排宽度 `max(360, status_w + 24)` + `22px` 底栏；半开区间 `[l, r) × [t, b)` 命中测试；`round(dip * dpi / 96)` 像素换算；**全程 `i64` 运算**的 `place_candidate_window`（防止副屏负坐标溢出）与 `limit_work_area_for_input_pane` 软键盘避让裁剪。 |
| `language_bar.{h,cpp}` + `text_service.cpp:1483-1607` + `diagnostics.cpp:69-150` | `language_bar`、`launch`、`diagnostics` | `LanguageBarState`、点击路由、`conversion_mode_for_ascii`（仅翻转 `0x0001` `TF_CONVERSIONMODE_NATIVE` 位）、`"中"`/`"英"` 与 6 行提示文本、**11 项右键菜单纯状态模型与命令归约器**；`decide_launch_action` 5 态真值表（无发现文件 `Launch` / 进程已死 `CleanThenLaunch` / 进程映像名非 `llm_ime_backend.exe` `Launch` 不误杀外部进程 / 健康匹配 `Skip` / 僵死 `KillThenLaunch`）；PII 脱敏日志过滤函数 `should_log_diagnostic`（非 verbose 下仅放行生命周期前缀、异常状态标记与失败 `hr=0x[8-9a-fA-F]...`，绝不记录按键原文或候选词面）。 |

### 6.2 Windows TSF / COM / UI / 系统集成层（`crates/llm-ime-win` + `apps/ime-rs`）

#### 6.2.1 `windows-rs` 0.101 COM 套间安全与 5 条 STA 重入环路防护

1. **禁止跨套间自由线程调用（`Agile = false` + `StaCell<T>`）**：
   - 所有驻留于宿主 STA 线程的 COM 类型（`TextService`、`ClassFactory`、`DisplayAttributeInfo`、`DisplayAttributeEnum`、`CompositionEditSession`、`CaretEditSession`、`ResidualCleanupEditSession`、`CandidateUiElement`）一律标注 **`#[implement(..., Agile = false)]`**，使其 `QueryInterface` 拒绝 `IID_IAgileObject` 与 `IID_IMarshal`，严格锁定 `ThreadingModel = "Apartment"`。
   - 定义 25 行线程绑定容器 `StaCell<T>`：构造时记录 `owner_tid = GetCurrentThreadId()`，每次通过 `.get(&self) -> Result<&T>` 访问时校验 `GetCurrentThreadId() == self.owner_tid`（违例返回 `RPC_E_WRONG_THREAD`，绝不触发未定义行为），从而在类型层面安全实现 `Send + Sync`。若极端情况下 COM 末尾 `Release()` 在 RPC 回收线程触发 `Drop`，`TextService::drop` 先停止无线程亲和的 `BackendWorker`，再检查当前线程 ID：若非 `owner_tid` 且 `HWND` 仍存活，则通过 `PostMessageW` / 线程本地清理由原 STA 线程回收窗口句柄，避免跨线程 `DestroyWindow` 失败。
2. **5 条已确证的 STA 同步重入环路与微借用硬性不变量**：
   源码审计确证在同一个 STA 线程调用栈上存在 5 条同步回调环路（若使用整块 `RefCell<TextServiceState>` 必触发 `BorrowMutError` panic，若使用非递归 `Mutex` 必原地死锁）：
   - 环路 1：`ProcessDecision` -> `RequestEditSession(TF_ES_SYNC)` -> `EndComposition` -> 同步回调 `TextService::OnCompositionTerminated`；
   - 环路 2：`Show(BOOL)` / `ToggleAsciiMode` -> `UpdateLanguageBar` -> `langbar_sink.OnUpdate` -> 同步回调 `GetIcon` / `GetText` / `GetTooltipString` / `GetStatus`；
   - 环路 3：`UpdateLanguageBar` -> `conversion_compartment.SetValue` -> 同步回调 `ITfCompartmentEventSink::OnChange`；
   - 环路 4：`OnClick(Right)` -> `TrackPopupMenuEx` 启动模态消息泵 -> 在 `OnClick` 尚未返回时重入分发 `WM_APP + 41`（`HandleBackendResults`）或 `OnKillThreadFocus`；
   - 环路 5：`CandidateWindow` `WM_LBUTTONUP` -> 回调 `TextService::SelectCandidate` -> `ProcessDecision` -> `CandidateWindow::Hide`。
   - **微借用硬性不变量**：① 标量标志、Cookie、模式位全部采用 `Cell<T>`（零借用期）；② 复合结构体拆分为正交的独立短生命周期 `RefCell`（`input: RefCell<InputStateMachine>`、`composition: RefCell<CompositionController>`、`ui: RefCell<CandidateWindow>`）；③ **在进行任何外部 COM 调用（`RequestEditSession`、`EndComposition`、`BeginUIElement`、`SetValue`、`OnUpdate`）、任何 Win32 消息调用（`SetWindowPos`、`ShowWindow`、`DestroyWindow`、`TrackPopupMenuEx`）或 `Condvar::wait_timeout` 之前，当前栈帧持有的所有 `RefMut`/`Ref` 借用守卫必须显式离开作用域释放！**

#### 6.2.2 TSF 14 接口服务、UI、无障碍与注册实现要点

1. **`TextService`（14 声明叶接口 + 3 基接口 + `IUnknown` = 18 个 `QueryInterface` IID）**：
   - `#[implement(ITfTextInputProcessorEx, ITfThreadMgrEventSink, ITfThreadFocusSink, ITfKeyEventSink, ITfTextLayoutSink, ITfCompositionSink, ITfCompartmentEventSink, ITfDisplayAttributeProvider, ITfFunctionProvider, ITfFnConfigure, ITfFnGetPreferredTouchKeyboardLayout, ITfLangBarItemButton, ITfSource, ITfLangBarItemSink, Agile = false)]`
   - **共享基接口顺序铁律**：`ITfFnConfigure` 与 `ITfFnGetPreferredTouchKeyboardLayout` 均继承自 `ITfFunction`。在 `windows-rs` 0.101 中只需编写一次 `impl ITfFunction_Impl`，且 **`ITfFnConfigure` 必须在属性列表中排在 `ITfFnGetPreferredTouchKeyboardLayout` 之前**，使 `QueryInterface(IID_ITfFunction)` 命中 `ITfFnConfigure` 的虚表，与 `text_service.cpp:186` 完全一致。
   - **元数据签名细节**：`ITfFnGetPreferredTouchKeyboardLayout_Impl::GetLayout` 的第二参数在 `windows 0.101` 中生成为 `pwpreferredlayoutid: *const u16`，判非空后通过 `unsafe { *pwpreferredlayoutid.cast_mut() = 0x0804 }` 写入，并置 `*ptkblayouttype = TKBLT_OPTIMIZED`。
   - **按键与延迟选词机制**：`OnTestKeyDown` -> `OnKeyDown` 按 `(vk, lparam, generation)` 缓存单步预览决策；加载态按下空格/`1..=9`/标点时先阻塞等待至多 `400ms`（`wait_for_candidate_refresh`），若仍处于 `loading && !offline` 则存入 `pending_select` 吞掉按键，待匹配世代候选到达 `WM_APP + 41` 时自动重放上屏（无关的设置推送不得冲掉 `pending_select`）。
2. **`CompositionController` 与异常宿主自愈**：
   - `TF_ES_READWRITE | TF_ES_SYNC` 同步编辑会话；`InsertAtSelection(TF_IAS_QUERYONLY)` 起始定位 -> `StartComposition`；设置与清除 `GUID_PROP_ATTRIBUTE`（`VT_I4` `TfGuidAtom` 实线下划线 `TF_LS_SOLID` + `TF_ATTR_INPUT`）；光标折叠至末尾 `Collapse(ec, TF_ANCHOR_END)`。
   - **单会话原子 `CommitPartial`**：在同一次 `DoEditSession` 中依次完成旧文本写入 -> `EndComposition` -> 插入剩余拼音 -> 新 `StartComposition`，以 `WriteState::{NotWritten, TextWritten, Complete}` 追踪进度；若文本已写入但后续重建返回错误，编辑会话与外层统一返回 `S_FALSE`（防止上层回滚 `InputStateMachine` 造成宿主文本重复），若 `NotWritten` 则完整回滚 `InputStateMachine`。
   - **`ResidualCleanup`**：针对宿主不发通知强行终止合成的兼容自愈（对 `TF_E_NOOBJECT`/`TF_E_INVALIDVIEW` 最多重试 2 次 `GetRange`，遇 `TF_E_NOLOCK`/`TF_E_DISCONNECTED`/`TF_E_NOLAYOUT` 复位失效上下文指针）。
3. **Direct2D/DirectWrite 候选窗、光标定位、UILess 与 Raw UIA 无障碍树**：
   - **自绘候选窗（`LlmImeCandidateWindow`）**：`WS_POPUP` + `WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE`，`WM_MOUSEACTIVATE -> MA_NOACTIVATE`；单线程 `ID2D1Factory` + `IDWriteFactory`（`Microsoft YaHei UI`，`zh-CN`，ClearType，`D2DERR_RECREATE_TARGET` 自动重建）；按 `GetSysColor(COLOR_WINDOW)` 亮度 `< 128` 切换深/浅色板；Per-Monitor DPI（`GetDpiForWindow` + `WM_DPICHANGED` 按显示器半宽重排）、`Scale(16, dpi)` 圆角 `HRGN` 与 `SetWindowPos` 去重缓存；加载态 `ShouldPreserveCandidateWindow` 保留上一帧候选消除按键闪烁；滚轮裁剪与 `IDC_HAND` 悬停高亮；状态变化按需触发一次 `NotifyWinEvent(EVENT_OBJECT_IME_SHOW/HIDE/CHANGE)`。
   - **四级光标定位回退链**：`ITfContextView::GetTextExt`（校验 `!clipped && right > left && bottom > top` 及宿主窗口包含关系，宿主优先级 `GetFocus -> view.GetWnd -> GetAncestor(fg, GA_ROOTOWNER)` 排除自身候选窗）-> `last_caret_rect` -> `GetGUIThreadInfo` -> 宿主窗口中心 / 显示器工作区中心，并叠加上可见 `IPTip_Main_Window` 触摸键盘工作区裁剪；`ITfTextLayoutSink::OnLayoutChange` 通过投递 `WM_APP + 42` 合并异步重定位。
   - **UILess 兼容（`CandidateUiElement`）**：实现 `ITfCandidateListUIElementBehavior` 与 `ITfIntegratableCandidateListUIElement`（含基接口共 4 IID），维护 6 项 `TF_CLUIE_*` 标志与翻页/选词回调供主机查询，同时保持自绘 D2D 弹窗为主显示（避免 Chromium 等半实现 UILess 宿主出现空白无候选）。**空切片 UB 防护**：`GetPageIndex(null, 0, &mut cnt)` 与 `IEnumTfDisplayAttributeInfo::Next` 必须在 `std::slice::from_raw_parts_mut` 前先判 `ptr.is_null() || len == 0`。
   - **Raw UIA 无障碍树（根除 C++ UAF）**：`CandidateAccessibilityRoot`（`#[implement(IRawElementProviderSimple, IRawElementProviderFragment, IRawElementProviderFragmentRoot, ISelectionProvider)]`）与 `CandidateAccessibleItem`（`#[implement(IRawElementProviderSimple, IRawElementProviderFragment, ISelectionItemProvider)]`）均由 COM 引用计数托管（因 UIA 可能跨套间访问，二者**不设** `Agile = false`，内部全部共享在线程安全的 `Arc<RwLock<UiaState>>` 中，子项持有 `Weak<RwLock<UiaState>>`，窗口销毁时调用 `UiaDisconnectProvider` 并释放强引用，子项升级失败统一返回 `UIA_E_ELEMENTNOTAVAILABLE`）。**`SafeArrayPutElement` 铁律**：写入 `VT_UNKNOWN` / `VT_BSTR` 元素时第 3 参数必须传裸指针本身 `ptr.as_raw()`（而非 `&ptr`）。
4. **GDI 语言栏、COM/TSF 双域注册、AppContainer 目录 ACL 与卸载生命周期**：
   - 语言栏（`GUID_LBI_INPUTMODE`，`TF_LBI_STYLE_BTN_BUTTON | TF_LBI_STYLE_BTN_MENU`）：32 位顶向下 `CreateDIBSection` 绘制 `"中"`/`"英"` 后逐像素为非零色值强制刷入 `0xFF` Alpha 通道 + 1bpp 掩码 `CreateIconIndirect`（每次 `GetIcon` 返回全新 `HICON`）；单连接 `ITfSource`（Cookie `0x60606`）；左键切换中英、右键及 `InitMenu` 共用 11 项菜单模型。
   - 注册（`registration.rs`）：注册全部 **13 项 TSF Category**（其中 11 项直接引用 `windows::Win32::UI::TextServices::GUID_TFCAT_*`，缺失的 `GUID_TFCAT_PROPSTYLE_CUSTOM` 与 `GUID_TFCAT_PROPSTYLE_STATICCOMPACT` 通过 `#[link(name = "uuid")] unsafe extern "C"` 直接绑定 Windows SDK `uuid.lib` 符号，零手抄错误风险）；`HKCR\CLSID\{...}` 遇 `ERROR_ACCESS_DENIED` 自动回退写入 `HKCU\Software\Classes\CLSID\{...}` 每用户阴影键（卸载时先探查 `HKCU` 是否真实存在以避免误报错误）；注册 `0x0804` Profile + 旧版 `AddLanguageProfile` + 资源 `101` 显示名 + 清理遗留 `HKLM\SOFTWARE\Microsoft\CTF\TIP\{CLSID}\Enable`；全程具备失败事务回滚。
   - **`CurrentUser` 安装目录 AppContainer 加载权限与 `security_utils` 边界（决策 `1B`）**：
     - AppContainer 宿主（Win11 记事本、系统设置、Edge 沙箱、UWP）进程内加载 `%LOCALAPPDATA%\Programs\llm-ime\frontend\LlmIme.dll` 时要求该 DLL 目录具备 `ALL APPLICATION PACKAGES`（`S-1-15-2-1`）读取与执行权限（`AllUsers` 下 `C:\Program Files` 默认已继承该权限，`%LOCALAPPDATA%` 默认缺失）。因此必须**仅对 `frontend\` 目录**授予 **`S-1-15-2-1:(OI)(CI)(RX)`**（严禁授予 `%LOCALAPPDATA%\llm-ime` 用户数据目录，确保 `user-words.json` 与 `settings.json` 对沙箱进程不可读）：一期由 `scripts/build-ime-rs.ps1` 及注册辅助流程覆盖（保持 `apps/ime/**` 零改动），二期切流合入 `apps/packaging/install.ps1`。
     - 旧 C++ `security_utils.cpp` 中的宽泛 `D:(A;;GA;;;WD)S:(ML;;NW;;;LW)` SDDL 辅助函数（被 `apps/ime/tests/compatibility_tests.cpp:175-185` 用于临时测试管道 `\\.\pipe\llm_ime_acl_test_<pid>` 断言 `"ML"` 与 `"WD"`）**严格隔离在 `#[cfg(test)]` / 测试专属兼容缝中**，严禁导出或应用于生产 `LIM2` 管道。
   - **安全卸载不变量（`DllCanUnloadNow`）**：每个 `#[implement]` 对象内嵌 RAII `ModuleRefGuard`（构造递增 `G_MODULE_REFS: AtomicI32`，析构递减）。**字段声明顺序必须保证 `backend_worker` 先于 `_module_ref: ModuleRefGuard` 声明**（Rust 按字段声明顺序依次 `drop`，确保后台线程完全 `join` 退出后 `G_MODULE_REFS` 才归零，杜绝 `FreeLibrary` 卸载仍有线程正在退栈的 DLL 代码页）。所有 `extern "system"` 导出、COM 方法与 `WndProc` 统一包裹 `catch_unwind`（捕获异常记录脱敏错误码并返回 `E_FAIL` / `DefWindowProcW`）。

#### 6.2.3 一期分阶段实施里程碑（Stage 1A – 1E）

- **Stage 1A（Workspace 脚手架 + M0/M1 注册与工厂）**：建立根 `Cargo.toml`、`llm-ime-proto`、`llm-ime-fe-core`、`llm-ime-win`、`apps/ime-rs`（`.def` + `.rc` + `ModuleRefGuard` + `ClassFactory` + 13 项 TSF 注册/卸载 + `DisplayAttribute` + 14 接口骨架 `TextService`）；通过 `smoke`、`install_scripts.ps1`、`upgrade_matrix.ps1`、`installer_user_scope.ps1`。
- **Stage 1B（前端核心算法全量移植 + M4 `LIM2` 与临时 `legacy-cpp-backend` 管道层）**：完成 `llm-ime-fe-core` 全部纯模块与 Linux 单测/`proptest`；实现 `LIM2` 全双工 `BackendWorker` 与 `legacy-cpp-backend` 适配层；通过 Linux 协议压力测试与 Windows 30 代并发取消 / 1000 次往返稳定性测试。
- **Stage 1C（M2/M5 合成控制器、按键事件槽与 400ms 延迟选词）**：完成 `CompositionController`、`TextService` 按键/Compartment/Shift 保留键、`u`/`v` 特殊输入（含 §8.2 三项修复）；通过完整移植的 `composition_tests` 与 28 项 `text_service_tests`。
- **Stage 1D（M3/M8 D2D/DWrite 横竖排候选窗与光标定位）**：完成 `CandidateWindow`、`CaretEditSession` 四级回退与软键盘避让、`WM_APP + 42` 异步重定位；通过隐藏窗口 D2D 渲染与多屏几何测试套件。
- **Stage 1E（M6/M7 语言栏、守护启动器、UILess、UIA、AppContainer ACL 与诊断转储）**：完成 GDI 图标与 11 项菜单、`backend_launcher`、4-IID `CandidateUiElement`、`Arc<RwLock>` Raw UIA 树、`CurrentUser` `frontend\` `S-1-15-2-1:(OI)(CI)(RX)` ACL 授权（及测试隔离的 SDDL 兼容套件）、按需 `MiniDumpWriteDump` 与 256 KiB 脱敏日志滚动；对接 `apps/backend-cpp` 完成真机端到端打字验收。

---

## 7. 二期后端详细设计（`crates/llm-ime-be-core` + `crates/llm-ime-llama` + `apps/backend-rs`）

### 7.1 纯安全算法与会话编排核心（`crates/llm-ime-be-core`，`#![forbid(unsafe_code)]`）

#### 7.1.1 `InferenceEngine` 抽象接口与显式协作取消

通过以下 trait 将全部语言学、候选排序、会话管理及 Axum HTTP 层与底层 C FFI 彻底解耦，并在类型签名层面根除 C++ `thread_local DecodeCancelScope` 误伤事务路径的隐患：

```rust
pub type TokenId = i32;
pub type KvPos = i32;

/// 绑定单次 QueryCandidates 请求的协作取消令牌：当 session_cancel_watermark >= req_generation 或连接断开时触发。
pub struct CancelToken {
    watermark: Arc<AtomicU64>,
    generation: u64,
    disconnected: Arc<AtomicBool>,
}
impl CancelToken {
    pub fn is_cancelled(&self) -> bool {
        self.disconnected.load(Ordering::Acquire)
            || self.watermark.load(Ordering::Acquire) >= self.generation
    }
}

pub trait InferenceEngine: Send {
    fn n_vocab(&self) -> usize;
    fn n_ctx(&self) -> u32;
    fn n_batch(&self) -> u32;
    fn n_seq_max(&self) -> u32;
    fn device_info(&self) -> &DeviceInfo;
    fn tokens_evaluated(&self) -> u64;

    fn tokenize(&self, text: &str, add_special: bool, parse_special: bool) -> Vec<TokenId>;
    fn detokenize(&self, tokens: &[TokenId]) -> String;
    /// 返回未经 UTF-8 损毁替换的原始 Token 字节片（供 BPE byte-fallback 续字节 `(b[0] & 0xC0) == 0x80` 边界对齐使用）。
    fn token_piece_bytes(&self, token: TokenId) -> Vec<u8>;
    fn build_prompt(&self, system_prompt: &str) -> Vec<TokenId>;

    /// 按 n_batch 分块原子解码（仅最末 token 请求 logits）+ f64 累加全词表 softmax。
    /// 仅当传入 Some(cancel) 且触发取消、或上下文溢出/解码出错时，自动执行 seq_rm(base, -1) 完整回滚 KV 并返回 None。
    fn eval_next(&mut self, tokens: &[TokenId], cancel: Option<&CancelToken>) -> Option<Vec<f32>>;

    fn n_past(&self) -> KvPos;
    fn set_n_past(&mut self, pos: KvPos);
    fn memory_clear(&mut self);
    fn seq_rm(&mut self, p0: KvPos, p1: KvPos); // p1 < 0 表示删至末尾，并同步置 n_past = p0
    fn save_seq_state(&mut self) -> Vec<u8>;
    fn load_seq_state(&mut self, data: &[u8]) -> bool; // 入口与失败时均清空 memory 并置 n_past = 0
}
```

> **事务安全保证**：全代码库中**唯有**命名管道 `ClientMsg::QueryCandidates` 传入 `Some(&cancel_token)`；HTTP `/api/*`、`Commit`、`trim_context_if_needed`、`Warmup`、`replay_session` 全部传入 `None`，在编译期保证提交与上下文裁剪的 KV 状态与文本元数据永不因取消而失步。

#### 7.1.2 核心语言学、排序、用户词库与会话模块映射及不变量

只读语言学资产封装为 `Arc<LinguisticAssets>` 全局共享，可变会话/词库状态与引擎实例置于受控核心锁内：

1. **`utf8`**：标准 `.chars()` 码点计数与切片；`align_utf8_token_start` 通过 `engine.token_piece_bytes(tok)` 检查首字节 `(b[0] & 0xC0) == 0x80` 跳过 UTF-8 续字节 Token；UI/JSON 展示侧使用 `String::from_utf8_lossy`（顺带消除 C++ `Utf8Sanitize` 对代理项与过长编码的盲区）。
2. **`pinyin`**：内置全部 **413 个 `kRealPinyin` 合法音节**（含 `"wang"` 及方言音节 `"ten","len","fong","yo","lo","kei","chua"`）、单字母音节 `{a,e,o,m,n}` 与 `'` 分隔符；K-best DP（最少音节 -> 完整优先 -> 更少简拼 -> 更高 `syllable_pair_score` -> 更长前导音节）；音节网格束搜索（`beam_width = 32`，`0.3 * syllable_score + pair_score`，1 音节 `combo_limit = 8` 其余 `4`）；模糊音双向展开（`z/c/s <-> zh/ch/sh`、`an/en/in/uan <-> ang/eng/ing/uang`）；自然码双拼（`zh->v, ch->i, sh->u` + 零声母表 + 33 韵母映射，开启双拼时禁用中英混输切分）；五级拼写自动纠错（`iou/uei/uen` 归一、邻位交换、双字母去重、长度 `<= 12` 插入 `aeioungh`、删字母；上限 16 字符；纠错结果音节数严格少于简拼时直接替换主简拼切分如 `jign -> jing`）。
3. **`dict`**：加载 `ms_dict.tsv`（过滤保留基本区+扩展 A/B/F+兼容表意汉字及 `〇` `U+3007`，跳过含 `:` 行）；`WordCost(freq) = 9.3 - log10(1 + (freq > 0 ? freq : 100))`；`segment_sentence_k` 与 `lookup_words`（≥2 音节多字词，**截断前**按 `entry.cost - OverlayDelta(lexicon, word)` 升序、同分音节数降序排列）；`contains_word` 采用 `OnceLock<HashSet<String>>` 惰性构建 ~70.8 万词面集合（冷构建 `< 300ms`、增量 RSS `< 64 MB`）。
4. **`char_index`**：加载 `8105.dict.yaml`（组 0，基数 `0.00012`）与 `41448.dict.yaml`（组 1，基数 `0.00005`），`CharScore = base + 0.00003 * min(1, log10(1 + freq) / 7)`；`trans(text)` 严格遵循「字在 8105 中则仅取 8105 读音，仅 8105 未收录字回退 41448」；使用 **`IndexMap` 保持词表文件加载次序**作为零频字确定性 `order` 平局键（消除 Rust SipHash 随机种子导致的候选尾序抖动）。
5. **`model_index`**：构建 `first_pinyin -> Vec<TokenId>` 倒排表；`filter_by_pinyin` 排除前导空白 Token 与不完整英文残片（`text == matched[0].ind`），按匹配同音 Token 总概率归一化后以 **`(prob desc, token_id asc)` 全序排列**，并在 `top.prob < 0.9` 时将概率最高的超长匹配词（最大 `py.len() > 1`）提至首位；`pinyin_mass` 保持**未归一化的全词表 softmax 概率和**，确保 `refine_english_first` 的 `0.02` 阈值语义不变。
6. **`english` + `mixed_input` + `mixed_candidates`**：`en_words.txt` 排序 `Vec` 前缀二分 + `HashSet` 精确匹配；`SplitMixedInput` 支持 M33 `camelCaseEnglish`（同时含大小写字母的 `[A-Za-z0-9]+` 整段保原样大小写作为 `Literal`，全大写如 `XML` 仍按原逻辑下沉）、≥6 字符纯英文前缀捷径（如 `powershel`）、双态 DP（完整复刻字母/成词/前缀/边界/偷字母奖惩系数、反碎片最小长度门控、以及 30 个短英文词受前文英文结尾与 20 万高频中文简拼如 `my->没有`/`by->不要` 双重门控）；`BuildMixedCandidates` 多 run 仅对单个目标 run（最后满足 `DictPathMargin <= 0.5` 的 run 或末 run）调用 LLM 并组合 `<= 12` 个笛卡尔候选，补齐前导英文（`0.5`）、原始串（`2e-5`）、纯中文兜底（`1e-5`），并在 `DedupeAndSort`（上限 60）前执行**全链路唯一单次**出口 N-gram 乘性加成。
7. **`candidates`**：
   - 整句候选（`best_path` + 全覆盖网格词 + 非 `Corrected` 备选切分 DP）按加权代价升序赋分 `0.99 - rank * 0.005`。**核实准则**：严格对齐 `apps/backend-cpp/src/candidates.cpp:143` 真实代码逻辑，在 `si >= 1` 循环中跳过 `SegmentationKind::Corrected`（不采信 `docs/backend-cpp.md:26` 的过期描述）。
   - 前缀词：`0.6 + 0.35 * min(1, (log10(1 + freq) + OverlayDelta) / 6)`（备选切分扣减 `0.005 + ai * 0.005`，限 4 条）；模型整句补全（`0.9`，`model_sentence = true`）与单 Token 模型匹配；单字候选（单完整音节全量，否则单读音 `(24, 24)` / 网格 `(8, 96)`）；用户词注入与分数下限（V2=1 且非静态词 `count >= 3` 时 `0.62 + 0.16 * min(1, log2(count / 3) / 4)`，至 `0.78` 饱和；其余保持 `0.0001 * (1 + min(3, log2(count + 1)))`）。
   - 纯中文单次 N-gram 乘性加成 -> `sort_tiered`（Tier 0 全覆盖多音节 > Tier 1 多音节前缀 > Tier 2 单音节；同层按 `score` 降序 -> 拼音长降序 -> V2=1 UTF-8 词面字节升序）-> 保 `model_prob` 去重 -> `PromoteHomophone`（K=4 `DictPathMargin <= 0.5`，`dict_prob > 0` 时比值 `>= 4.0` 否则几何平均 `prob^(1/n) >= 0.3`，提升分数 V2=1 为 **`1.05`**、V2=0 为 **`1.0`**；纯中文 `allow_word_level = false`，混输 `true`）。
8. **`user_lexicon`（M13 + M32 完整契约）**：
   - `LLM_IME_USER_LEXICON_V2` 默认启用（除非显式为 `"0"`）；学习门禁 `2..=8` 字符（ASCII 字母数字或 `>= U+0080`）且 `ci.trans(word).len() > 1`。
   - 频率叠加 `StackDelta(c) = 0.5 * min(1, log10(1 + c) / log10(101))`；条件 N-gram 对 `tail_before` 的 1/2/3 字尾缀分别累加，查询按最长匹配 `3 -> 2 -> 1` 回退乘 `1 + 0.05 * min(1, log10(1 + c) / 2)`。
   - 容量硬顶：`counts` 上限 `16,384`（**先淘汰后插入**，淘汰键 `(count asc, session_lru asc, word_utf8 asc)`，保护刚学到的 `count=1` 新词）；`ngrams` 每 `ctx` 上限 `8`、全局上限 `4,096`（按虚拟复合键 `ctx + '\x01' + next` 淘汰，且子表删空时**必须一并移除外层空 `ctx` 键**，防止遮蔽 `3 -> 2 -> 1` 回退）。
   - 持久化兼容 v1 / v2 / M32 `freqs` 段（已在静态词库的词仅将次数写入有序映射 `"freqs": {"词": count}`，为空时整键省略；加载时 `freqs` 或 `ngrams` 任一条目非法则仅丢弃该段而保留 `words`，重叠词以 `freqs` 为准，加载永不改写磁盘文件）。
9. **`charset`**：`t2s.tsv` / `s2t.tsv` 优先匹配多字短语表（保护 `怎么`、`这么`、`什么` 等恒等短语不被逐字误转），未命中再逐字转换，转换后保首次出现顺序去重。
10. **`orchestrator`（会话、KV 快照、滞回截断与统计）**：
    - 系统提示词：`kBasePrompt` + Top-50 用户词（V2=1 过滤静态词库已有词）；默认单次评估提示词（仅 `LLM_IME_PROMPT_DEDUP=0` 且二次 `eval_next` 成功时双份）。
    - 多会话与 KV 快照：初始 `"default"` 会话；非活跃会话上限 `32` + 空闲超时 `15 min`（`LLM_IME_SESSION_TTL_MS`）；非活跃 `save_seq_state` KV 快照上限 `4`（会话切回活跃并 `load_seq_state` 成功后**立即释放其快照 `Vec<u8>`** 避免双倍内存驻留；快照已淘汰或加载失败自动回退 `replay_session` 复用有效提示词 KV 前缀并在 UTF-8 Token 边界截断回放）。
    - 滞回上下文截断（`trim_context_if_needed`）：超过 `floor((n_ctx - 64) * 0.9)` 时触发，保留 `ComputeRetainedUserTokens(prompt_len, n_ctx)` 个用户 Token（经 `align_utf8_token_start` 对齐并同步重建 `committed_tail = detokenize(tail)`）；单次超大文本提交先触发一次预截断并截取能放入剩余窗口的最新 UTF-8 后缀，绝不静默丢弃提交；失败的 `update = true` 提交自动回滚 `last_context`。
    - `complete_sentence`：上限 `6` 步、`100ms` 墙钟预算，RAII 守卫确保无论正常返回、取消或异常均执行 `engine.seq_rm(restore_pos, -1)` 还原引擎游标与 `last_result`。
    - 输入统计：`key_delta_times` / `zi_delta_times`（上限 100,000）+ `offset_times: BTreeMap<i32, DoubleRingBuffer<4096>>`。

### 7.2 `crates/llm-ime-llama`：37 函数 FFI 清单与两阶段设备初始化

1. **确切 C FFI 绑定范围（固定 `llama.cpp` 提交 `1579b02545274244eb159d204218d8dfab37baf0`）**：
   - 仅绑定 **9 个类型**（3 个按值结构体 `llama_model_params`、`llama_context_params`、`llama_chat_message` + 6 个不透明句柄 `llama_model`、`llama_context`、`llama_vocab`、`llama_batch_ext`、`llama_memory_t`、`ggml_backend_dev_t`）与 **37 个 C 函数**（精确覆盖 `engine.cpp` 与 `device.cpp` 全部外部符号），编译期仅链接 `llama.lib`、`ggml.lib`、`ggml-base.lib`：
     - *生命周期（2）*：`llama_backend_init`、`llama_backend_free`
     - *设备注册表（5）*：`ggml_backend_dev_count`、`ggml_backend_dev_get`、`ggml_backend_dev_name`、`ggml_backend_dev_description`、`ggml_backend_dev_type`
     - *模型与上下文（11）*：`llama_model_default_params`、`llama_model_load_from_file`、`llama_model_free`、`llama_model_get_vocab`、`llama_vocab_n_tokens`、`llama_context_default_params`、`llama_init_from_model`、`llama_free`、`llama_n_ctx_seq`、`llama_n_batch`、`llama_n_seq_max`
     - *分词与动态聊天模板（5）*：`llama_tokenize`、`llama_detokenize`、`llama_token_to_piece`、`llama_model_meta_val_str`（两趟动态探测长度，支持 MiniCPM5-1B 的 9062 字节超长模板）、`llama_chat_apply_template`
     - *扩展 Batch 与解码（8）*：`llama_batch_ext_init`、`llama_batch_ext_free`、`llama_batch_ext_clear`、`llama_batch_ext_add_token`、`llama_batch_ext_set_pos`、`llama_batch_ext_set_output_logits`、`llama_process`（`LLAMA_PROCESS_TYPE_DECODE`）、`llama_get_logits_ith`
     - *KV 内存与序列快照（6）*：`llama_get_memory`、`llama_memory_clear`、`llama_memory_seq_rm`、`llama_state_seq_get_size`、`llama_state_seq_get_data`、`llama_state_seq_set_data`
   - 预生成的 Rust 绑定文件随仓库提交，附带 `sizeof` / `offsetof` 布局校验测试；当设置 `LLM_IME_TOOLS_ROOT` 时支持按需验证头文件一致性。
2. **两阶段设备初始化与 Option A（`CPU + Vulkan + CUDA`，免捆绑 OpenVINO，NPU 暂不支持）**：
   - **阶段 1（`prepare_device_env`，单线程 `main` 入口，`llama_backend_init` 之前）**：仅解析设备偏好（显式环境变量 `LLM_IME_DEVICE`/`LLM_IME_BACKEND` > `settings.json` `device` > `"auto"`），**严禁在此阶段调用任何 `ggml_backend_dev_*` 查询或缓存设备列表！**
   - **执行 `llama_backend_init()`**：在 `GGML_BACKEND_DL=ON` 下由 `ggml_backend_load_all()` 动态尝试加载 exe 目录下的 `ggml-cpu-<isa>.dll`、`ggml-vulkan.dll`（核显与通用独显，复用系统显卡驱动自带的 `vulkan-1.dll`）与默认随包分发的 `ggml-cuda.dll`。在无 NVIDIA 驱动（缺 `nvcuda.dll`）或未安装 CUDA Runtime（缺 `cudart64_*.dll` / `cublas64_*.dll` / `cublasLt64_*.dll`）的机器上，Windows `LoadLibraryExW` 返回 `ERROR_MOD_NOT_FOUND`，`ggml_backend_load_all()` 静默跳过 `ggml-cuda.dll` 而不报错、不中断；CPU 与 Vulkan（Intel/AMD 核显及 AMD/Intel/回退 N 卡独显）正常运行，无需约 250 MB OpenVINO 运行库与冷启动图预编译。
   - **阶段 2（`resolve_and_pin_device`，`llama_backend_init` 之后）**：实时遍历 `ggml_backend_dev_count()`，按 `ggml-backend.h` 设备类型枚举（`GGML_BACKEND_DEVICE_TYPE_CPU = 0`、`GPU = 1`、`IGPU = 2`）匹配：
     - `is_cpu`: `dev_type == 0`
     - `is_cuda_dgpu`: `dev_type == 1 && name.starts_with("CUDA")`
     - `is_vulkan_dgpu`: `dev_type == 1 && name.starts_with("Vulkan")`
     - `is_vulkan_igpu`: `dev_type == 2 && name.starts_with("Vulkan")`
     - 选择策略：
       - `Cpu`：置 `n_gpu_layers = 0`，锁定全部 `is_cpu` 设备（`backend = Cpu`）。
       - `IGpu`：首选首个 `is_vulkan_igpu`（`n_gpu_layers = 999`，`backend = Vulkan`，`name = "iGPU (Vulkan): <desc>"`）；无可用核显时优雅回退 `Cpu`（`"CPU (iGPU/Vulkan unavailable, fallback)"`）。
       - `DGpu`：优先级 1 为首个 `is_cuda_dgpu`（`backend = Cuda`，`n_gpu_layers = 999`，`name = "NVIDIA dGPU (CUDA): <desc>"`）；优先级 2 为首个 `is_vulkan_dgpu`（`backend = Vulkan`，`n_gpu_layers = 999`，`name = "dGPU (Vulkan): <desc>"`）；均不可用时优雅回退 `Cpu`（`"CPU (dGPU unavailable, fallback)"`）。
       - `Npu`：当前版本暂不支持，优雅回退 `Cpu`（`"CPU (NPU unsupported, fallback)"`），`/api/devices` 如实上报 `npu.available = false`（附 `note: "暂不支持 NPU 推理"`）。
       - `Auto`：`is_vulkan_igpu` → `is_cuda_dgpu` → `is_vulkan_dgpu` → `Cpu`（锁定 `is_cpu`，`n_gpu_layers = 0`）。

### 7.3 `apps/backend-rs`：HTTP 服务、命名管道服务端、异步持久化与进程生命周期

1. **Axum HTTP 管理与测试服务（17 条路由 + 静态 Web + 5 级安全守卫）**：
   - **绑定与端口扫描**：通过 `loopback_bind_host` 将一切非 `127.0.0.0/8` / `localhost` 的请求地址（含 `0.0.0.0`、`::1`）强制归一为 `127.0.0.1`；Windows 下使用 `socket2` 显式设置 **`SO_EXCLUSIVEADDRUSE`**（绝不用 `SO_REUSEADDR`），在 `port..=min(port + 100, 65535)`（默认 `40001`）区间扫描首个空闲端口。
   - **5 级预路由安全中间件（100% 对齐 `http_api_guard_test.cpp`）**：
     ① 所有响应必带 `Vary: Origin`（4xx 拒绝响应附带 `Connection: close`）；
     ② 连接层 Peer IP 必须通过 `is_loopback_address`（`127.0.0.0/8`、`::1`、`::ffff:127.0.0.0/8`），否则 `403`；
     ③ `Host` 头防 DNS 重绑定校验 `is_allowed_host(host, bound_port)`（大小写不敏感匹配 `localhost:<port>` 或四段十进制 `127.a.b.c:<port>`，缺失/错误端口或 IPv6 `[::1]` 一律 `403`）；
     ④ 浏览器 `Origin` 校验：无 `Origin` 头直接放行且**不回写** `Access-Control-Allow-Origin`；有 `Origin` 头必须精确以小写 `http://127.0.0.1:` 或 `http://localhost:` 开头并原样回显至 `ACAO`，否则 `403`；
     ⑤ `OPTIONS` 预检直接返回 `204`（允许 `GET, POST, OPTIONS` 与 `Content-Type, Authorization`）；`/api/ime/*` 路由在配置了非空 `LLM_IME_SHARED_SECRET`（或 `LIME_SHARED_SECRET`）时校验 `Authorization: Bearer <secret>`，不匹配返回 `401`（`{"error": "IME 接口未授权"}`）。
   - **全量路由表（核对自 `http_api.cpp:593-992` 与 `api-types.ts`）**：
     - `GET /api/status`：返回 `EngineStatus` **外加必选字段 `pid: u64` 与 `instanceId: String`**（供前端启动器核验身份）。
     - `GET /api/devices`：基于阶段 2 真实 `ggml` 设备表返回 `cpu`/`igpu`/`npu`/`dgpu` 4 项 `DeviceStatus`（`cpu` 可用；`igpu` 探测 Vulkan iGPU；`dgpu` 优先探测 CUDA else Vulkan dGPU；`npu` 如实返回 `available = false` 与 `note: "暂不支持 NPU 推理"`）。
     - `GET /api/models`：M26 `ScanModelCatalog`（枚举 `LLM_IME_MODEL_DIR` 或 `<exe_dir>/model` 下 `.gguf`/`.GGUF`，解析 `model-default.txt` 并复刻 VBS `package-env -> session-env` 顺序推导 `next { path, id, source }`）。
     - `GET /api/settings` & `POST /api/settings`：严格校验 PATCH，落盘 `settings.json`，实时推送 `ServerPush::SettingsChanged` 至所有活跃 `LIM2` 管道连接，并按需将 `LLM_IME_DEVICE`、`LLM_IME_CTX`/`LLM_IME_SLOTS=1`、`LLM_IME_MODEL` 镜像写入会话 `backend-launch.env`（返回 `deviceSync` / `contextSync` / `modelSync`）。
     - `POST /api/backend/restart`（无 `runtime/backend-launch.txt` 返回 `409`）与 `POST /api/quit-for-update?spawn=0|1`（返回 `{"quitting": true, "spawn": bool, "relaunched": bool}`）：响应刷出后在后台 500ms 退出流程内**先执行至多 250ms 有界 `flush_user_words`**，再执行 `remove_discovery_if_owned()` 并 `process::exit(0)`。
     - Web 调试与统计路由：`POST /api/candidates`、`POST /api/commit`（空 `text` 返回 `400`）、`GET /api/userdata`、`GET /api/context`、`GET /api/inputlog`、`POST /api/learntext`。
     - 自动化评测与冒烟路由：`POST /api/ime/session`（含 `expiresAt: null`）、`POST /api/ime/warmup`（含 `activated`、`restoredFromSnapshot`、`tookMs`、`totalMs`、`activeSessionId`、`sessionCount`、`expiresAt: null`）、`POST /api/ime/candidates`、`POST /api/ime/commit`、`POST /api/ime/reset`、`GET /api/ime/health`（`status`、`activeSessionId`、`sessionCount`、`sessionTtlMs`）。
     - 静态资源：挂载 `<web_dist>/assets` 至 `/assets`，其余 `GET /*` 回退 `<web_dist>/index.html`（文件缺失时返回 `503` 纯文本提示）。
2. **Windows `LIM2` 命名管道默认安全描述符、AppContainer 开箱直连与客户端令牌完整性鉴权（决策 `1B`）**：
   - **默认安全描述符（DACL + 低完整性 Mandatory Label SACL）**：
     - **DACL（精确 3 条 ACE，严禁 `WD` Everyone）**：
       ① 当前后端进程 `TokenUser` SID：`GENERIC_ALL`；
       ② `WinLocalSystemSid`（`S-1-5-18`）：`GENERIC_ALL`；
       ③ `ALL APPLICATION PACKAGES`（`WinBuiltinAnyPackageSid`，`S-1-15-2-1`）：**严格仅限 `FILE_GENERIC_READ | FILE_GENERIC_WRITE`**（严禁授予 `GENERIC_ALL`、`WRITE_DAC` 或 `WRITE_OWNER`）。
     - **Mandatory Label SACL**：附加 **`S:(ML;;NW;;;LW)`**（Low 完整性级别 + `NO_WRITE_UP`）。通过 SDDL `ConvertStringSecurityDescriptorToSecurityDescriptorW` 组装（或 `LABEL_SECURITY_INFORMATION` 设置）：在非提权 Medium-IL 后端进程中将自有内核对象的完整性标签下调至 Low **无需 `SeSecurityPrivilege` 特权**即可直接生效（区别于审计类 `SACL_SECURITY_INFORMATION`），使同用户下的 AppContainer（Win11 记事本、系统设置、Edge 沙箱、UWP）与 Low-IL 宿主无需手工运行脚本即可开箱直连。
   - **按连接客户端令牌完整性与 AppContainer 鉴权（`ClientTrust`）**：
     - 每个新连接在 Reader Task 读入首个 `ClientFrame` 字节后（遵循 Win32 管道必须先读取至少一次数据方可模拟的内核规则），在 RAII `RevertToSelf` 守卫内执行：`ImpersonateNamedPipeClient(pipe_handle)` -> `OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, TRUE, &h_tok)` -> 同时查询 `TokenIntegrityLevel`（判定 `rid < SECURITY_MANDATORY_MEDIUM_RID`）与 `TokenIsAppContainer`（判定 `is_app_container != 0`）-> 立即 `RevertToSelf()`，将结果缓存为该连接生命周期不可变的 `ClientTrust::{MediumOrHigher, LowOrAppContainer}`（若模拟或令牌查询异常，按最小权限原则回退为 `LowOrAppContainer`）。
     - **RPC 权限控制矩阵**：
       - **控制面写操作拦截**：`ClientTrust::LowOrAppContainer` 发起 `ClientMsg::PatchSettings` 或 `ClientMsg::ResetSession` 时，服务端直接返回 `Err(RpcError { code: RpcErrorCode::PermissionDenied, .. })`，防止不可信沙箱进程篡改全局 `settings.json` / `backend-launch.env` 或清空用户会话上下文。
       - **`[设计者决策]` 输入与学词链放行**：对 `ClientTrust::LowOrAppContainer` 完整放行 `Hello`、`QueryCandidates`、`CancelGeneration`、`Commit`（**含正常的用户词库学习与会话 KV 上下文推进**）、`GetSettings` 与 `Ping`，确保用户在 Win11 记事本、浏览器沙箱与 UWP 应用中打字时享有完整无损的上下文预测与个人词库演进体验。
   - **首实例独占**：首实例必带 `FILE_FLAG_FIRST_PIPE_INSTANCE`（及 `PIPE_REJECT_REMOTE_CLIENTS`）；若返回 `ERROR_ACCESS_DENIED` 说明已有另一后端持有同名管道，立即打印明确错误并以退出码 `1` 退出，绝不静默混入他人管道。
3. **异步 `user-words.json` 持久化锁序不变量**：
   - 严格单向锁序 **`persist_write_mu -> core_mu`**：后台刷盘线程（及 `flush_user_words`）先拿 `persist_write_mu`，再短暂获取 `core_mu` 仅拷贝内存词频与 N-gram 快照即刻释放 `core_mu`；耗时的 70.8 万静态词存在性探测、字典序排序、确定性 JSON 拼装、`.tmp` 写入与原子 `rename` 全部在 `core_mu` 之外完成，确保打字热路径零磁盘阻塞。失败按 `1s -> 2s -> ... -> 60s` 指数退避，满 8 次暂停直至下次新词触发，`Drop` 时执行 10s 有界等待刷盘。
4. **启动五步曲**：① 读取并立刻清除 `LLM_IME_WAIT_PID`，对旧进程执行 `OpenProcess(SYNCHRONIZE)` + `WaitForSingleObject(..., 20_000)` 完成平滑重启交接；② 解析 `exe_dir`、不覆盖式加载仓库 `.env`、初始化 `SettingsStore` 并按 `argv[1] > LLM_IME_MODEL/PATH > 目录内合法 settings.model > 默认路径` 解析模型；③ 执行两阶段设备初始化；④ 初始化引擎与资产，若 `LLM_IME_PRECOMPILE=1` 则执行一次快速预热（`commit("你好", learn=false)` + `candidates("nihao")`）后调 `llama_backend_free()` 并以 `0` 退出（兼容历史调用方）；⑤ 启动 Axum HTTP 监听 + 创建首个命名管道监听实例，**仅在首管道创建成功的 `on_listening` 时机**原子发布 `runtime/server.json`。

#### 7.3.1 二期分阶段实施里程碑（Stage 2.1 – 2.5）

- **Stage 2.1（`llm-ime-proto` 后端配置/目录扩展）**：补齐 `BackendSettings`、`.env` VBS 语义读写、`ScanModelCatalog`，在 Linux 跑通全部 `settings_test.cpp` 对等用例。
- **Stage 2.2（`llm-ime-be-core` 纯算法与会话引擎）**：实现全部 10 个核心子模块与 `MockInferenceEngine`；在 Linux 利用仓库已提交的 `8105`/`41448`/`en_words.txt`/`word_freq.tsv`/`charset/*.tsv`/`test/replay/cases.tsv` 合成测试词典，原生跑通 `mixed_input_test`、`user_words_test`（T1–T10 逻辑 + 锁序/退避）、`context_test`（含 byte-fallback 边界与 KV 损坏回退）及词典级 `replay_gate`。
- **Stage 2.3（Axum HTTP 服务与 5 级安全守卫）**：在 Linux 下基于 `BackendCore<MockInferenceEngine>` 跑通 17 路由与完整 `http_api_guard_test` 实套接字回归。
- **Stage 2.4（`llm-ime-llama` FFI + Windows 纯 `LIM2` 管道服务端、客户端完整性鉴权与进程生命周期）**：接入 `1579b025` 预构建树与两阶段设备管理器（**Option A: `CPU + Vulkan + CUDA`**，免 OpenVINO，NPU 暂不支持），完成 `SO_EXCLUSIVEADDRUSE`、`S-1-15-2-1` RW + `LW` 命名管道安全描述符、`ImpersonateNamedPipeClient` `ClientTrust` 控制面写保护及纯 `LIM2` 读写分离服务端。
- **Stage 2.5（全栈真模对账、脚本纯 `LIM2` 迁移、发布矩阵切流与旧兼容层物理删除）**：在 Windows 实机完成 `cancellation_tests.cpp` 全 6 场景的纯 Rust `LIM2` 真模并发移植、真模 `replay_gate`、Suzu 370 题、`cpu`/`igpu`/`dgpu` 跨设备一致性、3 个 `.mjs` 管道工具脚本 `LIM2` 迁移、含 `ggml-vulkan.dll` + `ggml-cuda.dll` 的轻量便携包全流程冒烟及 `build-release-matrix.ps1` 切流后，**物理删除** `legacy-cpp-wire` 与 `legacy-cpp-backend`。

---

## 8. 既有 C++ 缺陷处理策略（用户已确认全部采纳修复）

经对既有 C++ 前后端源码的逐行交叉审计，共定位 7 项真实代码缺陷，用户已明确批准**全部在 Rust 重写中一并修复**（不再保留历史错误行为）：

### 8.1 内存安全、并发 UB 与硬件失效自动修复（4 项）

1. **UIA COM 对象直接 `delete` 导致的 Use-After-Free（`apps/ime/src/candidate_window.cpp:250-251`、`candidate_accessibility.cpp:233,259`）**：
   - *原缺陷*：`CandidateWindow::Destroy()` 直接 `delete accessibility_;` 无视 COM 引用计数，且 `CandidateAccessibleItem` 持裸指针 `root_` 跨 `items_.clear()` 悬垂，Narrator/屏幕阅读器持引用访问即崩溃。
   - *Rust 修复*：全部交由 `windows-rs` COM 引用计数管理，共享状态置于 `Arc<RwLock<UiaState>>`，子项持 `Weak` 升级失败返回 `UIA_E_ELEMENTNOTAVAILABLE`。
2. **COM STA 组件误暴露自由线程封送器（`windows-rs` 旧版 `#[implement]` 默认行为）**：
   - *风险*：未加 `Agile = false` 时 COM/TSF 跨套间调用可在 MTA 线程并发进入单线程状态。
   - *Rust 修复*：锁定 `windows = "0.101"`，所有 STA COM 类显式声明 `#[implement(..., Agile = false)]` 并配 `StaCell<T>` 线程 ID 运行时断言。
3. **`GGML_BACKEND_DL=ON` 下 CUDA 永久回退 CPU（`apps/backend-cpp/src/main.cpp:183-184`、`device.cpp:105,245-248`）**：
   - *原缺陷*：`SelectDevice(DGpu)` 在 `llama_backend_init()` 动态加载 `ggml-cuda.dll` **之前**调用 `CudaDeviceList()`，将局部 `static std::vector` 永久初始化为空列表，导致整个进程生命周期内 `dgpu` 选择与 `/api/devices` 探测全部失效。
   - *Rust 修复*：采用 §7.2 两阶段设备初始化，严禁在 `llama_backend_init()` 前探测或缓存 `ggml` 设备表；同时为 `"auto"` 增加无 `GPU.0` 时回退 `Cpu` 的保护。
4. **`V` 模式科学计数法尾零误裁（`apps/ime/src/special_input.cpp:498-501`）与重启前未刷盘退出（`http_api.cpp:822,848`）**：
   - *原缺陷*：`FormatResult` 只要字符串含 `'.'` 就循环剥离末尾 `'0'`，把 `"1.5e+20"` 篡改为 `"1.5e+2"`（`150`）；后端重启/更新退出在 `ExitProcess(0)` 前未刷写异步脏词库。
   - *Rust 修复*：仅对 `'e'`/`'E'` 之前的尾数部分裁剪小数尾零；重启/退出定时器内执行 250ms 有界 `flush_user_words`。

### 8.2 用户已批准一并修复的既有 UX / 死代码缺陷（3 项）

1. **`V` 模式实时按键放行（修复 `apps/ime/src/input_state.cpp:107-164` 拦截 `special_input.cpp:271-517` 的死代码问题）**：
   - *原缺陷*：UI 提示横幅（`special_input.cpp:44-45`）明确宣传支持日期 `v2016.8.8`、时间 `v12:34`、公式 `v1+2`，且 `special_input.cpp` 已实现并单测了全部解析器，但 `InputStateMachine::PreviewKey` 在 `SpecialInputMode::Numbers` 下仅放行 `'0'..'9'` 与字母/`'\''`——输入 `.`、`-`、`+`（`VK_OEM_PLUS` 甚至漏判 `!modifiers.shift`）直接误触发候选翻页或标点上屏。
   - *批准修复*：当 `special_mode == SpecialInputMode::Numbers` 时，在翻页键与通用标点分支**之前**，若 `modifiers.character` 属于 `'.' | ':' | '+' | '-' | '*' | '/' | '^' | '!' | '(' | ')'`，统一按 `AppendDecision(ch)` 追加进 `raw_keys`（受 `MAX_RAW_KEYS = 256` 保护）；同时为普通组词态的 `VK_OEM_MINUS` / `VK_OEM_PLUS` / `VK_OEM_COMMA` / `VK_OEM_PERIOD` / `VK_OEM_4` / `VK_OEM_6` 翻页判定补齐 `!modifiers.shift` 条件，使 `Shift+=`（`+`）不再误翻页。
2. **`U` 模式 `NameTable` 符号拼音/英文名回退（修复 `apps/ime/src/special_input.cpp:134-153` 漏调 `symbol_table.cpp` 问题）**：
   - *原缺陷*：`symbol_table.cpp` 定义了完整的希腊字母与常用符号名称表（如 `alpha`/`aerfa` -> `α`/`Α`、`pi`/`pai` -> `π`/`Π`、`du`/`degree` -> `°`），但 `TextService::RequestSpecialCandidates` 调用的 `QueryU` 在查完 `uu<cat>`、笔画、笔顺混合与拆字表后直接返回，从未回退查询 `QuerySymbolCandidates`。
   - *批准修复*：在 `query_u` 末尾若 `SplitTable` 仍无命中（或合并去重），回退调用 `query_symbol_candidates(SpecialInputMode::Symbols, &normalized, consumed)`，使实时输入 `ualpha`、`upi`、`udu` 等即可正常选出对应符号。
3. **`PreviewPunctuation` 拦截 `informational` 提示横幅上屏并禁止 `local` 符号污染学习词库（修复 `apps/ime/src/input_state.cpp:380-387`）**：
   - *原缺陷*：`PreviewCandidate`（170、178 行）检查了 `!informational` 与 `local ? "" : word`，而 `PreviewPunctuation`（382 行）两者皆未检查。由于输入单字母 `u` 或 `v` 时说明横幅的 `consumed_keys == 1 == raw_keys.len()`，用户连打 `u,` 或 `v,` 会直接把整段 90 字的帮助说明文本连同逗号一起上屏并送入后端学习；普通拼音命中本地内联符号（如 `yi` 选中 `①`）后接标点上屏也会把本地符号送入词库学习。
   - *批准修复*：`PreviewPunctuation` 仅在 `!selected.informational && selected.consumed_keys == raw_keys.len()` 时采用当前选中候选上屏（若 `selected.informational == true` 则保留 `raw_keys` 原文 + 标点上屏），且当 `selected.local == true` 时将 `decision.learning_text` 置空。

---

## 9. 构建脚本、CI 与验证验收矩阵

### 9.1 脚本入口与渐进切流策略（永久保持 `apps/ime/**` 与 `apps/backend-cpp/**` 零改动）

1. **新增独立 Rust 构建与兼容暂存脚本（一期与二期开发期）**：
   - `scripts/build-ime-rs.ps1`：支持 `-Configuration Release|Debug`、`-Architecture x64|x86|ARM64`、`-LegacyCppBackend`（一期联调开启 `--features legacy-cpp-backend`，二期切流移除该开关）、`-GrantAppContainerAcl <FrontendDir>`（为 `CurrentUser` 安装目录 `frontend\` 授予 `S-1-15-2-1:(OI)(CI)(RX)`）、`-SkipTests`。执行 `cargo build` 产出 `LlmIme.dll`，校验 `Test-DiagMarkers`（0 命中）与 `dumpbin /exports`（精确 4 个 `PRIVATE` 导出），并将 `LlmIme.dll` 复制暂存至 `apps/ime/build/Release/LlmIme.dll`（或 `build-$Architecture/$Configuration/LlmIme.dll`），使既有 `apps/ime/scripts/{register,unregister,rollback,sign-ime,package-ime}.ps1` 与 PowerShell 安装回归脚本**零改动直接运行**。
   - `scripts/build-backend-rs.ps1`（决策 `2B` + **Option A**）：支持 **`-Variant vulkan-cuda|vulkan|cuda`（默认 `vulkan-cuda`）**、**`-BuildSuffix <string>`**（如 `-vs2026`，镜像 `apps/backend-cpp/build.ps1:30-52` 多工具链目录隔离习惯）、`-Configuration Release|Debug`、`-SkipTests`。执行 `cargo build --release -p llm-ime-backend` 产出单二进制 `llm_ime_backend.exe`，校验 `Test-DiagMarkers`（0 命中），并按 `-Variant` 解析 `.tools` 预构建 `llama.cpp` 树（`vulkan-cuda` -> `llama-cpp-vulkan-cuda<suffix>-build`；`vulkan` -> `llama-cpp-vulkan<suffix>-build`；`cuda` -> `llama-cpp-cuda<suffix>-build`），将 `llm_ime_backend.exe` 与对应 `bin/{llama.dll,ggml.dll,ggml-base.dll,ggml-cpu-*.dll}` 及设备插件 DLL（`vulkan-cuda` 同时包含 **`ggml-vulkan.dll`** 与 **`ggml-cuda.dll`**，严格排除 `openvino.dll`/`tbb12.dll`/`*.pdb`）暂存至变体目录（`apps/backend-cpp/build-<Variant><suffix>/`），且当默认 `-Variant vulkan-cuda`（无自定义后缀）时同步镜像至 `apps/backend-cpp/build/`，供发布矩阵脚本与 `apps/backend-cpp/{start,run}.ps1` 直接消费。配合新增的 `scripts/build-llama-rs.ps1`（`-DGGML_BACKEND_DL=ON -DGGML_CPU_ALL_VARIANTS=ON -DGGML_NATIVE=OFF -DGGML_VULKAN=<ON|OFF> -DGGML_CUDA=<ON|OFF> -DGGML_OPENVINO=OFF`）构建。
2. **二期验收完成后的正式切流受控改动清单（决策 `1B` + `2B` + `3A` + **Option A**）**：
   - **根 `package.json`**：将 `ime:build` 更新为调用 `scripts/build-ime-rs.ps1`，将 `backend:build` 更新为调用 `scripts/build-backend-rs.ps1 -Variant vulkan-cuda`。
   - **安装包脚本（`apps/packaging/install.ps1` 与 `start-backend-hidden.vbs`）**：
     - 在 `apps/packaging/install.ps1` 的 `CurrentUser` 安装分支中，对 `$frontendTarget`（`%LOCALAPPDATA%\Programs\llm-ime\frontend`）增补授予 `S-1-15-2-1:(OI)(CI)(RX)` ACL（不动 `%LOCALAPPDATA%\llm-ime` 用户数据目录），确保便携包安装后 AppContainer 应用开箱加载 `LlmIme.dll`。
     - 在 `apps/packaging/start-backend-hidden.vbs:84` 组装进程 `PATH` 时：仅当随包 `backend\openvino` 存在时才将其加入 `PATH`；若存在随包 `backend\cuda` 目录或宿主系统环境变量 `CUDA_PATH`（指向 `%CUDA_PATH%\bin`），自动将其附加至 `PATH`，确保系统装有 CUDA Runtime 时 `ggml-cuda.dll` 开箱解析；当 `backend\openvino` 不存在时跳过 OpenVINO 预编译步骤。
   - **发布矩阵与运行时依赖门禁（`scripts/build-release-matrix.ps1` 与 `scripts/check-backend-runtime-deps.ps1`，逐行核对落点）**：
     - **`[设计者决策]` 便携包 `ggml-vulkan.dll` + `ggml-cuda.dll` 内置与 CUDA Runtime DLL 分发策略**：正式便携发布包（`mnn`/`cpm5`/`dual`）**默认随包内置 `ggml-vulkan.dll` 与 `ggml-cuda.dll`**，不再捆绑约 250 MB 的 `backend/openvino/` 与 `OpenCL.dll`，且默认不随包捆绑 ~700 MB 的 CUDA Toolkit 运行时三件套（`cudart64_*.dll`、`cublas64_*.dll`、`cublasLt64_*.dll`），改为依赖宿主系统 `PATH` / `CUDA_PATH\bin` 提供的 CUDA Runtime（同时为 `build-release-matrix.ps1` 提供可选 `-BundleCudaRuntime` 开关：显式开启时调用 `scripts/cuda-env.ps1` 从 `$CudaRoot\bin` 将上述三件套拷入 `$fullRoot/backend/cuda/`）。
     - `scripts/build-release-matrix.ps1` 四处精确改造：① 第 `176` 行 `git diff` 守卫路径更新为 `Cargo.toml Cargo.lock .cargo crates apps/ime-rs apps/backend-rs scripts apps/packaging apps/server apps/web`；② 第 `189-197` 行移除强制 OpenVINO 运行时检查，改为校验 `llama-cpp-vulkan-cuda-build/bin` 下 `llama.dll`、`ggml-vulkan.dll`、**`ggml-cuda.dll`** 与 `ggml-cpu-*.dll` 齐全；③ 第 `227-295` 行编译段改为调用 `scripts/build-ime-rs.ps1 -SkipTests` 与 `scripts/build-backend-rs.ps1 -Variant vulkan-cuda -SkipTests`；④ 第 `309-382` 行测试段**彻底移除 C++ `ime ctest`、`LlmImeTextServiceTests.exe`、`run-existing-tests.ps1` 与 `$backendBuild/ime_*_test.exe`**，全量切换为纯 Rust `cargo test --release --workspace` + 真模/真进程专项门禁套件（含 **100% 移植 `apps/ime/tests/cancellation_tests.cpp` 全部 6 个 `LIM2` 管道+并发 HTTP 竞态与解码早停场景**、70.8 万词 `user_words` T1–T10 含 T8 `<30ms`、真模 `replay_gate`、`chat_template`、`context` 25% 留存、`installer_user_scope.ps1` 19 节用例及双二进制 `Test-DiagMarkers` 扫描）。
     - `scripts/check-backend-runtime-deps.ps1` 精确核对与增补：① 强制断言 `backend/ggml-vulkan.dll` 与 `backend/ggml-cuda.dll` 均存在，且**不存在** `openvino.dll` 或 `tbb12.dll`；② 新增可选 `-RequireCudaRuntime` 参数（配合 `-BundleCudaRuntime` 时校验 `backend/cuda/` 下 `cudart64_*.dll`、`cublas64_*.dll`、`cublasLt64_*.dll` 齐全，默认模式下打印 `ggml-cuda.dll: system CUDA runtime mode` 明确审计记录）。
   - **Node 管道工具脚本与开发包打包清单迁移至纯 `LIM2`（决策 `3A`）**：
     - **`[设计者决策]` Node 工具脚本 `LIM2` 客户端实现方案**：新增零第三方 npm 依赖的共享纯 Node ESM 模块 **`scripts/lib/lim2-client.mjs`**（~100 行，基于 `node:net` 持久双工连接实现 `[b"LIM2", u32 LE]` 帧封装与 ULEB128 `postcard` v1 编解码，并由 `cargo test -p llm-ime-proto` 导出黄金字节向量交叉校验），将 `scripts/energy-hwinfo/pipe-workload.mjs`、`scripts/test-pipe-protocol.mjs`、`scripts/test-pipe.mjs` 全部迁移至该模块。
     - 同步更新 `apps/packaging/build-lunar-lake-dev.ps1`：第 `24-28` 行 `$sourcePaths` 补入 `Cargo.toml`、`Cargo.lock`、`.cargo`、`crates`、`apps/ime-rs`、`apps/backend-rs`，第 `55-66` 行必备脚本校验补入 `lib/lim2-client.mjs`。

### 9.2 GitHub Actions 双平台 CI 工作流

新增 `.github/workflows/rust-ci.yml`，每次 Push / PR 并行运行两个 Job：

1. **`linux-fast-verify`（`ubuntu-latest`，`< 90s`）**：
   - `cargo test --workspace`（覆盖 `llm-ime-proto`、`llm-ime-fe-core`、`llm-ime-be-core` 全量单测、`postcard` 黄金字节向量校验与 `proptest`）；
   - 一期过渡期内额外运行 `cargo test -p llm-ime-proto --features legacy-cpp-wire`（二期 Stage 2.5 删除兼容层后一并移除该步）；
   - `cargo test -p llm-ime-llama --no-default-features`（ABI 布局与 Option A 设备选择器纯逻辑测试）；
   - `cargo test -p llm-ime-backend --no-default-features`（实套接字跑通 Axum 17 路由与 5 级安全守卫）；
   - `rustup target add x86_64-pc-windows-msvc i686-pc-windows-msvc aarch64-pc-windows-msvc` 后对 `llm-ime-win` 与 `llm-ime-dll` 执行全三架构 `cargo clippy --target <triple> -- -D warnings`（注：`apps/ime-rs/build.rs` 在检测到宿主机非 Windows 且无 `llvm-rc` 时自动跳过 `.rc` 编译，确保跨目标检查顺畅）。
2. **`windows-msvc-gate`（`windows-latest`）**：
   - 编译 `x64`/`x86`/`ARM64` Release `LlmIme.dll`，校验 `dumpbin /exports`（仅 4 项）、`dumpbin /dependents`（零 `vcruntime*`、零 `winhttp.dll`）、PE `VersionInfo`（`FileDescription` 与 4 段 `FileVersion`）及 `Test-DiagMarkers`（0 命中）；
   - 运行 `crates/llm-ime-win` 全量 Windows 集成测试（`smoke`、`mock_tsf` 驱动的 `composition_tests` 与 `text_service_tests`、隐藏窗口 `candidate_window_tests`、`compatibility_tests`、真实命名管道 30 代取消压力、低完整性令牌 `PatchSettings`/`ResetSession` `PermissionDenied` 鉴权测试与 1000 轮句柄/私有工作集 `stability_tests`）；
   - 运行 `install_scripts.ps1`、`upgrade_matrix.ps1`、`installer_user_scope.ps1`（全 19 节用例）。

### 9.3 全栈功能与性能验收矩阵

| 阶段 | 验收套件 / 门禁项 | 通过标准（硬性红线） |
|---|---|---|
| **一期（前端）** | `fe-core` + `proto` 单测与 `proptest` | 原 `core_tests.cpp` 16 个纯逻辑套件 + 新增 §8.2 三项 UX 修复用例 + 任意字节流 `LIM2` 不 panic 且 `>4 MiB` 零分配拦截 100% 通过 |
| **一期（前端）** | `ime-win` TSF / D2D / UIA / 管道 / 安装脚本 | `smoke` + `composition` + `text_service`（28 场景）+ `candidate_window` + `compatibility` + `stability`（1000 轮无句柄/内存持续增长）+ 3 套 PS1 安装升级回归 + Win11 AppContainer 宿主实测输入全绿 |
| **二期（后端）** | `test/replay` 回放门禁 + 纯 Rust `LIM2` 6 场景取消回归 | **词典级**：`acc1 == 17/17`、`hit5 == 17/17`、`redline_fires == 0/11`；**真模级**：`acc1 >= 16/17`、`hit5 == 17/17`、`redline_fires == 0/11`；`cancellation_tests` 全 6 个真模管道+HTTP 竞态场景与 `LowOrAppContainer` 管道鉴权测试全绿 |
| **二期（后端）** | `user_words_test`（T1–T10）与性能预算 | T1–T10 全绿；**T8 满配持久化+加载 P95 `< 30ms`**；70.8 万静态词惰性集合冷构建 `< 300ms` 且增量 RSS `< 64 MB`；满词库单键延迟增量 `<= 0.5ms` |
| **二期（后端）** | 宏观质量、跨设备与端到端延迟 | `suzu-long-ime-eval.mjs`（370 题简拼/全拼 Top-1/Top-3 与 C++ 基线持平）；`cross-device-candidates.mjs`（`cpu <-> igpu <-> dgpu` 77/77 Top-12 一致；NPU 暂不支持，`available: false`）；3 个 `.mjs` 脚本在纯 `LIM2` 下运行通过；ctx 4096 下按键响应 **P95 `<= 100ms`** |
| **全栈发版** | `check-backend-runtime-deps.ps1` + `Test-DiagMarkers` + `verify-full-package.ps1` | `ggml-vulkan.dll` 与 `ggml-cuda.dll` 齐备（零 `openvino.dll`/`tbb12.dll`）、CRT 与 AVX2 基线 ISA 检查通过；双二进制 10 条禁用标记 0 命中；`CurrentUser` `frontend\` `S-1-15-2-1` ACL 生效；含空格路径安装启动、`/api/models` 切模重启、`llama_model_loader:` 日志核验与 `quit-for-update` 优雅退出全绿 |

---

## 10. 留给实现者的决策边界

为兼顾契约严密性与编码推进效率，明确划分**已锁定契约**与**实现者自主裁量区**：

1. **本文档已锁定、实现阶段不得擅自变更的边界**：
   - §3 的全部 6 个 GUID、4 个 `PRIVATE` 导出、`version.rc` 资源 ID/描述/4 段版本号、`+crt-static`、10 条禁用字符串零命中、`llama_model_loader:` 日志保留；
   - §5 与 §7.3.2 的 7-Crate 拓扑、`#![forbid(unsafe_code)]` 范围、`windows = "0.101"` + `Agile = false` + `StaCell<T>`、纯 `LIM2` 帧头与消息语义（二期物理删除全部 `LIM1`/行 JSON 兼容代码）、全双工命名管道「永不中途取消 `ReadFile` + 后端 `watch` 合并推送」并发不变量、默认 `LIM2` 管道安全描述符（`TokenUser`/`SYSTEM` `GENERIC_ALL` + `S-1-15-2-1` `FILE_GENERIC_READ | FILE_GENERIC_WRITE` + `S:(ML;;NW;;;LW)`，禁 `WD`）、`ImpersonateNamedPipeClient` `ClientTrust` 拦截 `LowOrAppContainer` 的 `PatchSettings`/`ResetSession`（放行 `Commit` 与学词链）、以及 `CurrentUser` `frontend\` 目录 `S-1-15-2-1:(OI)(CI)(RX)` ACL；
   - §6–§9 的状态机世代号推进规则、`400ms` 候选刷新等待先取 `seq` 再 `drain`、微借用重入纪律、全部 17 条 HTTP 路由 JSON 字段与 5 级安全守卫、异步词库 `persist_write_mu -> core_mu` 锁序、两阶段设备初始化（**Option A: `CPU + Vulkan + CUDA`，免捆绑 OpenVINO，NPU 暂不支持**）、便携发布包默认携带 `ggml-vulkan.dll` + `ggml-cuda.dll` + `build-llama-rs.ps1` + `build-backend-rs.ps1 -Variant/-BuildSuffix`、以及用户已批准的 7 项缺陷修复行为。
2. **授权实现工程师在制定实施计划与编码时自主决定的细节**：
   - **Crate 内部私有模块文件拆分**：例如 `llm-ime-fe-core`、`llm-ime-win`、`llm-ime-be-core` 内部子目录与私有 helper 文件的具体命名与拆分粒度；
   - **内部错误类型与辅助宏实现**：`thiserror` 枚举变体命名、`com_try!` / `wndproc_try!` panic 捕获宏的具体展开写法、以及满足脱敏过滤规则与体积限制前提下的内部诊断辅助结构；
   - **测试夹具组织形式**：Linux 下由已提交资产（`word_freq.tsv` + `8105`/`41448`）在内存中合成微型/中型测试 `ms_dict.tsv` 的辅助构造器接口、`mock_tsf` 内部录制断言辅助 API 的人体工学设计、以及 `proptest` 生成器策略参数；
   - **CPU 热路径微优化手段**：在保证排序结果与浮点容差完全符合 §7 验收门禁的前提下，`eval_next` `f64` 累加 softmax 的自动向量化写法、词典 Trie/前缀切片内存布局及栈上 `SmallVec`/预分配缓冲区调优。
