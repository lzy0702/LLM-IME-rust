# LLM-IME macOS Apple Silicon（arm64）移植设计文档

> **分支**：`feat/macos-arm64`（基于 `feat/phase2-rust-backend` @ `b5af355`）  
> **状态**：已合入 Wave 0 三路 Carbon 深度审计结论（`#194` IMK/Swift/FFI、`#195` 分发/签名/CI、`#196` Metal/UDS/生命周期）  
> **目标平台**：Apple Silicon（`aarch64-apple-darwin`），macOS 14.0 Sonoma 及以上（含 macOS 15 Sequoia）  
> **参考底座**：`docs/superpowers/specs/2026-12-31-rust-rewrite-design.md`

---

## 1. 目标、非目标与反目标

### 1.1 意图与背景
将已完成的纯 `LIM2` Rust 前后端（二期分支 `feat/phase2-rust-backend`）拆出独立 macOS `arm64` 分支，面向**使用 Apple Silicon Mac 的朋友直接装机日常使用**。目标是在保留 Windows 二期全部核心输入能力（全拼/双拼/模糊音/5 级纠错、M33 驼峰混输、M13/M32 用户词库 v2、多会话 KV 编排、U/V 特殊输入、Web 管理页）的前提下，提供原生观感的 macOS 输入法体验与零开发依赖（无需 Xcode / Command Line Tools）的安装脚本。

### 1.2 目标（Goals）
1. **高复用**：原样复用 `llm-ime-proto`、`llm-ime-fe-core`、`llm-ime-be-core`、`apps/web`、`apps/server/assets` 与 `apps/backend-rs/src/http/`（17 条 HTTP 路由 + 5 级安全守卫）以及 `pipe/server.rs` 中已泛型化的 `LIM2` 协议实现。
2. **原生 Metal 加速（静态后端注册）**：在 `crates/llm-ime-llama` 中新增 `Metal` 后端（固定 `llama.cpp` 提交 `1579b02545274244eb159d204218d8dfab37baf0`），采用 **`GGML_BACKEND_DL=OFF` + `GGML_METAL_EMBED_LIBRARY=ON`** 组合——Metal 着色器直接内嵌至 `libggml-metal.1.dylib` 的 `__DATA,__ggml_metallib` 段，加载 `libggml` 时静态完成 Metal/BLAS/CPU 注册（零运行时 `dlopen`、零 `cwd` 目录扫描劫持风险），支持平滑回退 CPU。
3. **原生 macOS 输入法壳**：使用极薄 Swift `InputMethodKit`（`IMKServer` / `@objc(LlmImeController)`）+ 原生毛玻璃 `NSPanel` 候选窗，所有核心输入状态机、本地 U/V 候选与 `LIM2` 通信均沉淀在纯 `std` Rust 静态库 `crates/llm-ime-mac` 中。
4. **安全可靠的同用户 IPC**：macOS 下使用 Unix Domain Socket（UDS）承载纯 `LIM2` 协议，通过 `FD_CLOEXEC` 独占文件锁（`flock`）、仅针对叶子目录的 `lstat` + `0o700` 校验、`0o600` 套接字权限、`SOL_LOCAL` + `LOCAL_PEERCRED` 同用户校验和 104 字节 `sun_path` 防护确保安全稳定。
5. **零 CLT 依赖的朋友装机体验（兼容 macOS 15 Sequoia）**：通过 GitHub Actions `macos-15`（Apple Silicon runner）完成由内向外（inside-out）ad-hoc 签名并产出 `LlmIme-arm64.zip`、`LlmIme-arm64.dmg` 与 `SHA256SUMS.txt`（支持 `workflow_dispatch` `bundle_default_model=true` 一键内置 `Qwen3-0.6B-IQ4_XS.gguf`）；朋友在无 Command Line Tools 的普通 Mac 上只需在终端执行 `bash ` + 拖入 `install-mac.sh`，即可零 Gatekeeper 弹窗完成去隔离、`codesign --verify` 校验、模型引导与 `MacOS/LlmIme --register` 输入源注册。
6. **零破坏隔离**：`apps/ime/**`、`apps/backend-cpp/**`、`apps/web/**` 与 `apps/server/assets/**` 保持 100% git-clean 字节未改；不破坏现有 Windows 3 架构（`x86_64`/`i686`/`aarch64-pc-windows-msvc`）编译与 CI。

### 1.3 非目标（Non-Goals）
- 不支持 Intel Mac（`x86_64-apple-darwin`）或 Universal Binary。
- 不强依赖付费 Apple Developer 账号的 Developer ID 签名与 Notarization 公证。
- 暂不引入 CoreML、MLX 或 Apple Neural Engine（ANE）推理后端。
- 不另行编写原生 SwiftUI 设置界面，直接复用现有 `apps/web` 管理页（浏览器打开 `http://127.0.0.1:<port>/admin`）。
- 暂不在 macOS 实现层 1 `E2eKeystrokeProbe.cs`（仅 Windows），但层 2 `scripts/bench/keystroke-pipe-bench.mjs` 通过 `--pipe <lim2.sock>` 直接复用。

### 1.4 反目标（Anti-Goals）
- **绝不吞掉系统快捷键**：`Cmd`、`Ctrl`、`Option` 或 `CapsLock` 激活时的按键在任何状态下必须立即透传（`return false` / `KeyAction::Pass`）。
- **绝不在 AppKit 主线程阻塞 IPC 或模型加载**：输入法主线程只做内存状态查询、本地 U/V 计算、候选渲染与投递异步任务；后端拉起、重连与 `LIM2` 收发均在独立 Rust 工作线程执行（保留上屏前的受限 400ms 候选同步等待语义）。
- **绝不因长用户名触发 `ENAMETOOLONG`**：macOS 的 `sockaddr_un.sun_path` 硬限制为 104 字节（含末尾 `\0`），路径超过 100 UTF-8 字节时自动安全回退 `/tmp/llm-ime-<uid>/lim2.sock`。
- **绝不在朋友机器触发 CLT 安装弹窗**：不在 `install-mac.sh` 中调用 `/usr/bin/swift` 或无条件执行 `codesign --sign`（二者在无 CLT 的消费级 Mac 上会触发 3 GB 命令行工具安装弹窗并失败）。
- **绝不引入禁用诊断标记**：保留 10 条 `Test-DiagMarkers` 子串（ASCII/Latin-1 + UTF-16LE）零命中门禁。

---

## 2. 架构方案对比与选型

| 维度 | 方案 A（已选）：薄 Swift IMK 壳 + Rust 静态库 + 独立 `llm_ime_backend`（UDS `LIM2` + Metal） | 方案 B：单进程一体 `LlmIme.app`（无 IPC） | 方案 C：纯 Rust `objc2` 手写 IMK + 独立后端 |
|---|---|---|---|
| 故障隔离 | **高**：切模型重启或 Metal 异常绝不拖死系统输入法进程 | **低**：切模型或显存异常直接导致输入法崩溃/焦点失联 | 高 |
| 代码复用 | **极高**：100% 复用 `apps/backend-rs`、`apps/web`、纯 `LIM2`、`scripts/bench` | 中：丢弃 `LIM2` 管道协议与管道压测复用 | 高 |
| macOS 原生体验 | **优**：Swift + `InputMethodKit` + `NSPanel` 一等公民支持 | 优 | 中：需大量手写 Objective-C selector 绑定 |
| 开发与排障风险 | **低**：薄 Swift 层约 500 行，纯 `swiftc` 构建无 `.xcodeproj` 脆弱工程 | 中 | 高：缺少官方 `objc2-input-method-kit` |

**选型结论**：采用 **方案 A**。面向朋友日常使用场景，切模型/后端异常不拖垮宿主输入、原生毛玻璃候选窗体验以及最大程度复用已验证的二期 Rust 后端是最关键的权衡。

```mermaid
flowchart LR
    App["macOS 前台应用 (Safari / 微信 / 终端)"] <-->|"IMKTextInput / NSEvent"| Swift["LlmIme.app (薄 Swift IMK 壳 + CandidatePanel)"]
    Swift <-->|"C ABI (OpaquePointer LlmImeHandle)"| MacRS["crates/llm-ime-mac (纯 std 静态库)"]
    MacRS --> FeCore["llm-ime-fe-core (状态机 / 布局 / U/V / 符号)"]
    MacRS <-->|"Unix Domain Socket (LIM2 + postcard)"| Backend["Helpers/llm_ime_backend (apps/backend-rs)"]
    Backend --> BeCore["llm-ime-be-core (拼音 / 混输 / 词库 / KV)"]
    Backend --> Llama["crates/llm-ime-llama (Metal MTL* / CPU, DL=OFF)"]
    Backend <-->|"HTTP 127.0.0.1:40001"| Web["apps/web 管理页 (浏览器)"]
```

---

## 3. 仓库与 Workspace 目录规划

在 `feat/macos-arm64` 分支上保持根 `Cargo.toml` 的 `default-members` 仍为 3 个纯算法 crate（`llm-ime-proto`、`llm-ime-fe-core`、`llm-ime-be-core`），将 `crates/llm-ime-mac` 加入 workspace `members`：

```text
crates/
  llm-ime-mac/                 # 新增：macOS 前端桥接静态库 (staticlib + rlib，纯 std，无 tokio/reqwest)
    Cargo.toml
    include/llm_ime_mac.h      # 严格 _Nonnull/_Nullable C ABI 头文件（供 swiftc -import-objc-header 使用）
    src/
      lib.rs                   # 模块导出与 #[unsafe(no_mangle)] + catch_unwind C ABI 入口
      bridge.rs                # LlmImeHandle、ShiftTapTracker、本地 U/V、事件位掩码、异步回调合并
      key_map.rs               # macOS Carbon kVK_* -> llm_ime_fe_core::VirtualKey 与修饰键透传
      uds_client.rs            # 纯 std UnixStream LIM2 客户端（wire_gen_base、多会话 Hello/CancelGeneration）
      launcher.rs              # GGUF 魔数预检、按需拉起 start-backend.sh、带 Host 头 HTTP 重启与退避重连
    tests/
      uds_client_test.rs       # Linux 直接运行的 UDS LIM2 双向测试（含多会话取消/重启水位防撞/断连）
      key_map_test.rs          # 按键映射、Shift 单击防误触（Shift+A / Shift+Click）与 Cmd/Ctrl/Opt 透传单测
      launcher_and_ffi_test.rs # 无模型 GGUF 预检、C ABI 生命周期、提交文本排空与线程安全销毁单测

apps/
  backend-rs/
    build.rs                   # 新增：macOS 下为 llm_ime_backend 注入 -Wl,-rpath,@loader_path
    src/pipe/unix_server.rs    # 新增：#[cfg(unix)] UDS LIM2 服务端（flock+FD_CLOEXEC、leaf lstat、LOCAL_PEERCRED）
    tests/unix_uds_security_test.rs # 新增：Unix 单实例锁、0o700/0o600、同用户 UID 鉴权、SO_REUSEADDR 重绑测试
  ime-mac/                     # 新增：薄 Swift InputMethodKit 外壳（纯 swiftc 编译，无 .xcodeproj）
    Info.plist                 # LSBackgroundOnly=<true/>、自动终止禁用、@objc(LlmImeController)、TIS 模式表
    README-MAC.md              # 朋友端 Sequoia 兼容安装（bash + 拖拽）、启用、模型导入与排障指南
    Resources/
      start-backend.sh         # 空格安全逐行解析 backend-launch.env + wc -c 5MB 日志轮转 + exec 后端
      en.lproj/
        InfoPlist.strings      # 英文系统下输入法显示名 "LLM-IME"（防止系统设置渲染原始 Bundle ID）
      zh-Hans.lproj/
        InfoPlist.strings      # 简体中文系统下输入法显示名 "LLM-IME"
    Sources/
      main.swift               # 顶层入口（无 @main）：--register/--unregister TIS CLI + 强持有 IMKServer
      RustBridge.swift         # 封装 OpaquePointer LlmImeHandle、C 回调 -> DispatchQueue.main.async
      LlmImeController.swift   # @objc(LlmImeController)：handle(_:client:)、反序焦点保护、扁平 menu()
      CandidatePanel.swift     # NSPanel (hidesOnDeactivate=false) + NSVisualEffectView (.active) + isFlipped 视图

scripts/mac/                   # 新增：macOS 词典生成、构建、打包与零 CLT 安装脚本
  gen-dict-mac.mjs             # 由已提交的 word_freq.tsv + pinyin-pro/opencc-js 生成暂存区 ms_dict.tsv（>20万行）
  build-llama-mac.sh           # 构建 arm64 Metal llama.cpp (1579b025, DL=OFF, OPENSSL=OFF) 至 .tools/llama-cpp-metal-build
  build-mac-app.sh             # 编译 Web/Rust/词典/Swift、拷入可选模型、@loader_path 归一、由内向外签名、打 zip/dmg
  install-mac.sh               # 朋友端零 CLT 安装脚本（ditto --norsrc、codesign --verify、模型引导、--register）
  uninstall-mac.sh             # --unregister 注销输入源、停止进程、移除 LlmIme.app（支持 --purge）

.github/workflows/
  macos-arm64-ci.yml           # 新增：macos-15 Apple Silicon CI 编译 + 门禁校验 + 产出 zip/dmg/SHA256SUMS.txt
```

**跨平台复用边界**：
- `crates/llm-ime-proto`（保持 `#![forbid(unsafe_code)]` 与零 `libc`）：新增纯路径计算 `resolve_unix_socket_path` 与 `default_macos_data_dir`；修复 `discovery.rs::normalize_pipe_name` 保留以 `/` 开头的 Unix 路径；`normalize_device_preference` 增加 `"metal" => Some(DevicePreference::IGpu)`；在 `ModelCatalogEntry` 新增 `#[serde(skip)] pub resolved_path: Option<PathBuf>` 并提供 `scan_model_catalog_multi` 与 `ModelCatalog::resolved_path_for_id`（同步更新 `catalog_id_for_path` 与 `resolve_next_model`）。
- `crates/llm-ime-be-core`：`DeviceBackend` 新增 `Metal`（`"metal"`）变体。
- `crates/llm-ime-llama`：`device.rs` 新增 `MTL*` 识别与 `resolve_device_from_registry_for_os` / `enumerate_statuses_from_registry_for_os`（Linux 可单测双平台矩阵）；`build.rs` 支持 `.tools/llama-cpp-metal-build` 及单配置目录 `"bin"`、`"src"`、`"ggml/src"`。
- `apps/backend-rs`：新增 `build.rs`（`@loader_path` rpath）、`http/bind.rs` `#[cfg(unix)] SO_REUSEADDR`、`src/pipe/unix_server.rs`（`#[cfg(unix)]`），适配 `startup.rs` / `http/state.rs` / `http/routes_admin.rs` 的 macOS 双模型目录、`kill(pid, 0)` 等待、`setsid()` 干净环境重启及 `SIGTERM`/`SIGINT` 退出前 250ms 用户词库有界刷盘。
- `apps/web/**`、`apps/server/assets/**`、`apps/ime/**`、`apps/backend-cpp/**`：**100% 零修改**。

---

## 4. Metal 推理后端与设备管理器

### 4.1 固定提交 `1579b025` 核对事实与 `aarch64-apple-darwin` ABI
经核对 `ggml-org/llama.cpp` 固定提交 `1579b02545274244eb159d204218d8dfab37baf0`：
- **设备注册属性**（`ggml-metal.cpp:762`、`ggml-metal-device.m:1316`）：设备名前缀 `#define GGML_METAL_NAME "MTL"`（实际名如 `MTL0`），`description` 为芯片型号（如 `"Apple M3"`），`ggml_backend_metal_device_get_type()` 固定返回 `GGML_BACKEND_DEVICE_TYPE_GPU`（枚举值 `1`），不返回 `IGPU(2)`。
- **`aarch64-apple-darwin` LP64 / AAPCS64 FFI ABI 一致性**：`include/llama.h:331-439` 中 3 个按值结构体在 Darwin ARM64 下与 `x86_64` 字节级完全一致（`c_char` 为 `i8`，`llama_model_params` = `80` 字节/对齐 `8`、`llama_context_params` = `176` 字节/对齐 `8`、`llama_chat_message` = `16` 字节/对齐 `8`），现有 `abi_and_device_test.rs` 在 `aarch64-apple-darwin` 上无需修改直接断言通过。

### 4.2 设备映射：运行态 `GET /api/status` 与枚举态 `GET /api/devices` 分离
1. 在 `crates/llm-ime-be-core/src/engine.rs` 中为 `DeviceBackend` 增加 `Metal`（`as_str() -> "metal"`）；在 `crates/llm-ime-proto/src/settings.rs` 的 `normalize_device_preference` 中增加 `"metal" => Some(DevicePreference::IGpu)`（支持 `LLM_IME_DEVICE=metal` / `LLM_IME_BACKEND=metal`）。
2. 在 `crates/llm-ime-llama/src/device.rs` 中新增 `is_metal_gpu(e: &BackendDeviceEntry) -> bool { e.dev_type == GGML_DEV_TYPE_GPU && e.name.starts_with("MTL") }`，并提取带显式 `is_macos: bool` 参数的纯函数 `resolve_device_from_registry_for_os` 与 `enumerate_statuses_from_registry_for_os`（默认入口传入 `cfg!(target_os = "macos")`，确保 Linux 单测可同时覆盖 Windows/Linux 与 macOS 全矩阵）：

| 用户偏好 (`DevicePreference`) | macOS 选择逻辑 | **实际生效设备 `DeviceInfo`（`GET /api/status`）** | `n_gpu_layers` |
|---|---|---|---|
| `Auto` | `Metal(MTL*)` → `Cpu(0)` | 有 `MTL*`：`kind: "igpu"`, `backend: "metal"`, `name: "Apple Silicon GPU (Metal): <desc>"`, `available: true`；无则回退 `Cpu` | `999` / `0` |
| `IGpu` | `Metal(MTL*)` → `Cpu(0)` | 有 `MTL*`：同上；无则 `kind: "cpu"`, `backend: "cpu"`, `name: "CPU (Metal unavailable, fallback)"`, `available: true` | `999` / `0` |
| `Cpu` | `Cpu(0)` | `kind: "cpu"`, `backend: "cpu"`, `name: "CPU (ggml runtime ISA dispatch)"`, `available: true` | `0` |
| `DGpu` | 回退 `Cpu(0)` | **`kind: "cpu"`, `backend: "cpu"`, `available: true`**, `note: "Apple Silicon 使用统一内存 Metal GPU，请选择自动或核显"` | `0` |
| `Npu` | 回退 `Cpu(0)` | **`kind: "cpu"`, `backend: "cpu"`, `available: true`**, `note: "暂不支持 NPU/ANE 推理"` | `0` |

- **`GET /api/devices` 四槽位枚举（`[cpu, igpu, npu, dgpu]`）**：在 macOS 下固定报告 `statuses[0]` (`cpu`) = `available: true`；`statuses[1]` (`igpu`) = `{ kind: "igpu", backend: "metal", available: <has_mtl> }`；`statuses[2]` (`npu`) = `{ kind: "npu", backend: "cpu", available: false, note: "暂不支持 NPU/ANE 推理" }`；`statuses[3]` (`dgpu`) = `{ kind: "dgpu", backend: "metal", available: false, note: "Apple Silicon 使用统一内存 Metal GPU，请选择自动或核显" }`。
- **与 `apps/web` 零修改兼容**：`apps/web/src/routes/admin-page.tsx` 通过 `deviceOptionVisible()` 自动隐藏 `available: false` 的 `npu`/`dgpu` 选项，仅展示「自动」、「核显 iGPU · Apple Silicon GPU (Metal): Apple M*」与「CPU」，且当用户通过环境变量强制传 `dgpu`/`npu` 时 `/api/status` 真实反映已回退至 `cpu`。

### 4.3 `llama.cpp` macOS CMake 构建（`GGML_BACKEND_DL=OFF`）与 `@loader_path` 链接
`scripts/mac/build-llama-mac.sh` 检出固定提交 `1579b02545274244eb159d204218d8dfab37baf0` 至 `.tools/llama-cpp-master`，在 `.tools/llama-cpp-metal-build` 执行：
```bash
cmake -S .tools/llama-cpp-master -B .tools/llama-cpp-metal-build -G Ninja \
  -DCMAKE_BUILD_TYPE=Release \
  -DCMAKE_OSX_ARCHITECTURES=arm64 \
  -DCMAKE_OSX_DEPLOYMENT_TARGET=14.0 \
  -DCMAKE_INSTALL_RPATH="@loader_path" \
  -DCMAKE_BUILD_WITH_INSTALL_RPATH=ON \
  -DBUILD_SHARED_LIBS=ON \
  -DGGML_BACKEND_DL=OFF \
  -DGGML_METAL=ON \
  -DGGML_METAL_EMBED_LIBRARY=ON \
  -DGGML_BLAS=ON \
  -DGGML_ACCELERATE=ON \
  -DGGML_OPENMP=OFF \
  -DGGML_NATIVE=OFF \
  -DGGML_VULKAN=OFF \
  -DGGML_CUDA=OFF \
  -DGGML_OPENVINO=OFF \
  -DLLAMA_BUILD_COMMON=OFF \
  -DLLAMA_BUILD_TOOLS=OFF \
  -DLLAMA_BUILD_APP=OFF \
  -DLLAMA_OPENSSL=OFF \
  -DLLAMA_BUILD_TESTS=OFF \
  -DLLAMA_BUILD_EXAMPLES=OFF \
  -DLLAMA_BUILD_SERVER=OFF
cmake --build .tools/llama-cpp-metal-build --config Release -j "$(sysctl -n hw.ncpu)"
```
- **为何选用 `GGML_BACKEND_DL=OFF`（审计 `#196` 关键裁定）**：
  1. 不同于 Windows（无 NVIDIA 驱动的机器缺少 `nvcuda.dll` 需靠 `DL=ON` 按需加载），所有 `macOS >= 14.0` 的 Apple Silicon 机器系统自带 `Metal.framework`、`MetalKit.framework`、`Foundation.framework` 与 `Accelerate.framework`。
  2. `1579b025` 在 `DL=ON` 下会将后端编为 `.so`（`MH_BUNDLE`），且 `llama_backend_init() -> ggml_backend_load_all()` 会扫描进程 `current_path()`（`cwd`）并对 17 个后端名尝试 `dlopen`，既浪费启动 I/O 又存在用户可写目录 `.so` 劫持隐患。
  3. 设为 **`GGML_BACKEND_DL=OFF`** 后，CMake 在 `bin/` 下生成标准动态库（`libllama.0.dylib`、`libggml.1.dylib`、`libggml-base.1.dylib`、`libggml-cpu.1.dylib`、`libggml-blas.1.dylib`、`libggml-metal.1.dylib` 及无版本号软链），`libggml` 加载时静态注册 Metal + BLAS + CPU，`ggml_backend_reg_count() > 0` 直接跳过 `ggml_backend_load_all()`（**零 `dlopen`、零 `cwd` 扫描**），所有依赖由 `dyld` 通过 `@loader_path` 确定性解析。
- **消除 Homebrew OpenSSL 污染与 M1–M4 指令集兼容**：
  - 显式传入 `-DLLAMA_BUILD_COMMON=OFF -DLLAMA_BUILD_TOOLS=OFF -DLLAMA_BUILD_APP=OFF -DLLAMA_OPENSSL=OFF`（`1579b025` 默认开启这些选项，会在 `macos-15` runner 上把 `/opt/homebrew/opt/openssl@3/lib/libssl.3.dylib` 链进产物导致在其他机器无法启动）。
  - `GGML_METAL_EMBED_LIBRARY=ON` 在 `1579b025` 中仅使用 `cat`/`sed`/Clang ASM `.incbin` 将 Metal 源码嵌入 `__DATA,__ggml_metallib` 段并在运行时通过 `[MTLDevice newLibraryWithSource:options:error:]` 并行编译，**仅凭 Command Line Tools 即可 100% 编译，不依赖完整 Xcode 的 `xcrun metal`**。
  - `-DGGML_NATIVE=OFF` 确保即使 CI 运行在 M4 宿主机，也不会生成在 M1 上触发 `SIGILL` 的 `i8mm`/`sme` 指令。
- **双 `build.rs` 与 rpath 传递规则**：
  - `crates/llm-ime-llama/build.rs`：在 `CANDIDATE_BUILD_DIRS` 头部加入 `".tools/llama-cpp-metal-build"`，在 `LIB_SUBDIRS` 加入 `"bin"`、`"src"`、`"ggml/src"`。
  - **关键 Cargo 规则**：`[lib]` crate `build.rs` 输出的 `cargo:rustc-link-arg` **不会**传递给下游二进制 crate。因此新增 `apps/backend-rs/build.rs`，在 `CARGO_CFG_TARGET_OS == "macos"` 时输出 `println!("cargo:rustc-link-arg-bin=llm_ime_backend=-Wl,-rpath,@loader_path");`；CI 执行链接态 `cargo test -p llm-ime-llama` 时通过 `DYLD_LIBRARY_PATH="$PWD/.tools/llama-cpp-metal-build/bin"` 定位动态库。

---

## 5. macOS 后端守护进程、Unix Domain Socket 安全与生命周期

### 5.1 104 字节 `sun_path` 防护、`discovery.rs` 修正与叶子目录 `0o700` 校验
1. **纯函数路径解析（保持 `llm-ime-proto` `#![forbid(unsafe_code)]` 与零 `libc`）**：
   - 新增 `default_macos_data_dir(home: Option<&str>) -> Option<PathBuf>`（非空 `home` 返回 `<home>/Library/Application Support/llm-ime`）。
   - 新增 `resolve_unix_socket_path(data_dir: &Path, uid: u32, env_override: Option<&str>) -> PathBuf`：
     1. 若 `env_override`（`LLM_IME_PIPE`）去除首尾空白后非空：直接返回 `PathBuf::from(trimmed)`。
     2. 默认首选 `preferred = data_dir.join("runtime").join("lim2.sock")`。
     3. 若 `preferred.as_os_str().as_encoded_bytes().len() <= 100`（为 BSD `sockaddr_un.sun_path: [c_char; 104]` 含末尾 `\0` 留足安全余量）：返回 `preferred`；否则自动回退至 `/tmp/llm-ime-<uid>/lim2.sock`（任意 `u32` 下不超过 33 字节）。
2. **`discovery.rs` Unix 路径保留修复**：
   - 修改 `crates/llm-ime-proto/src/discovery.rs` 中的 `normalize_pipe_name`：当 `name.starts_with('/')` 时原样保留，防止 `BackendLaunchConfig::parse_and_retarget` 将 `backend-launch.txt` 第 4 行的 `/Users/.../lim2.sock` 错误拼接为 `\\.\pipe\/Users/.../lim2.sock`。
3. **无竞态叶子目录安全校验（防 macOS `/tmp -> private/tmp` 误判）**：
   - macOS 根目录下 `/tmp` 与 `/var` 本身是系统级符号链接（指向 `private/tmp`、`private/var`），因此 **`ensure_secure_socket_dir(sock_dir, self_euid)` 只对叶子目录 `sock_dir` 执行 `fs::symlink_metadata`（`lstat`），绝不拒绝祖先 `/tmp` 符号链接**。
   - 流程：确保父目录存在 → `DirBuilder::new().mode(0o700).create(sock_dir)`（允许 `AlreadyExists`）→ `meta = fs::symlink_metadata(sock_dir)?` → 强制要求 `!meta.file_type().is_symlink() && meta.file_type().is_dir()` 且 `meta.uid() == self_euid`；若 `(meta.mode() & 0o777) != 0o700`，使用 `open(O_RDONLY | O_NOFOLLOW | O_DIRECTORY | O_CLOEXEC)` 打开目录 fd 后执行 `libc::fchmod(fd, 0o700)`（零 TOCTOU 竞态）。

### 5.2 Unix Domain Socket 服务端（`apps/backend-rs/src/pipe/unix_server.rs`）
在 `apps/backend-rs/Cargo.toml` 增加 `[target.'cfg(unix)'.dependencies] libc = "0.2"` 与 `tokio` `"signal"` feature，完全复用 `pipe/server.rs` 的 `serve_lim2_connection`：
1. **单实例独占锁与 `FD_CLOEXEC` 防死锁**：
   - 锁文件与 socket 同目录：`lock_path = sock_path.with_extension("lock")`（覆盖默认目录、`/tmp/llm-ime-<uid>` 回退目录及测试临时路径）。
   - 通过 Rust `OpenOptions::new().read(true).write(true).create(true).mode(0o600).custom_flags(libc::O_NOFOLLOW)` 打开（Rust 标准库默认设置 **`O_CLOEXEC` / `FD_CLOEXEC`**，确保 `spawn_macos_restart` `fork`/`exec` 出的子进程绝不会继承该锁 fd 而卡死在 `EWOULDBLOCK`！）。
   - 调用 `libc::flock(lock_file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB)`：若返回 `EWOULDBLOCK`，说明已有健康后端持有锁，**立即返回错误退出，绝不删除正在监听的 `lim2.sock`**。
   - 仅在成功获得排他锁后：`remove_file(&sock_path)`（忽略 `NotFound`）→ `UnixListener::bind(&sock_path)` → `fs::set_permissions(&sock_path, Permissions::from_mode(0o600))`。在 `UnixLim2Server` 整个生命周期内持有 `lock_file` 且**永不 `unlink` `lim2.lock`**。
2. **`accept()` 即刻对端 UID 鉴权（`LOCAL_PEERCRED` / `SO_PEERCRED`）**：
   - 不同于 Windows 命名管道需读首帧后才能模拟客户端，Unix 内核凭据在 `accept()` 返回瞬间即可读取：
     - **macOS (`target_os = "macos")**：调用 `libc::getsockopt(fd, libc::SOL_LOCAL /* 值为 0，严禁传 SOL_SOCKET=0xffff 否则必报 ENOPROTOOPT */, libc::LOCAL_PEERCRED, &mut cred as *mut libc::xucred as *mut _, &mut len)`，校验 `rc == 0 && len as usize == size_of::<libc::xucred>() && cred.cr_version == libc::XUCRED_VERSION`，取 `cred.cr_uid`。
     - **Linux (`target_os = "linux")**：调用 `libc::getsockopt(fd, libc::SOL_SOCKET, libc::SO_PEERCRED, &mut cred as *mut libc::ucred as *mut _, &mut len)`，校验 `rc == 0 && len as usize == size_of::<libc::ucred>()`，取 `cred.uid`。
   - 若读取失败或 `peer_uid != unsafe { libc::geteuid() }`：**在 accept 循环内直接丢弃 `UnixStream`**（0 字节读取、0 任务派生）。
   - 若校验通过：`stream.into_split()` 派生 `serve_lim2_connection(r, w, ClientTrust::MediumOrHigher, ...)`。对 `accept()` 瞬态错误（`EINTR`、`ECONNABORTED`、`EMFILE`）记录/短暂退避后继续监听，不拖垮守护进程。
3. **就绪顺序**：严格在 `lim2.sock` 完成 `bind` + `0o600` 权限收敛且 HTTP 端口完成绑定后，才调用 `write_discovery_atomic` 发布 `runtime/server.json`。

### 5.3 HTTP `SO_REUSEADDR` 防端口漂移、双目录 `ModelCatalog` 与 `startup.rs` 生命周期
1. **HTTP `TIME_WAIT` 端口漂移修复（`apps/backend-rs/src/http/bind.rs`）**：
   - 在 `bind_exclusive_loopback_range` 中增加 `#[cfg(unix)] socket.set_reuse_address(true)?;`（**严禁**设置 `SO_REUSEPORT`，Windows 继续保持 `SO_EXCLUSIVEADDRUSE`）。
   - 原因：用户在浏览器 `/admin` 点击「应用并重启后端」时，旧连接关闭后进入 30s TCP `TIME_WAIT`；POSIX 下未设 `SO_REUSEADDR` 会报 `EADDRINUSE` 导致新后端漂移到 `40002`（浏览器旧标签页轮询 `40001` 超时失败），而 POSIX `SO_REUSEADDR` 在允许穿透 `TIME_WAIT` 重绑 `40001` 的同时，**依然严格拒绝抢占存活 `LISTEN` 套接字**（端口占用自动顺延语义 100% 保持）。
2. **零 Schema 破坏的双模型目录 `ModelCatalog`**：
   - 保持 `ModelCatalog { dir, error, entries, default_id }` 四个字段与对外 JSON 完全不变；仅在 **`ModelCatalogEntry`** 上新增 `#[serde(skip)] pub resolved_path: Option<PathBuf>`，并提供 `ModelCatalog::resolved_path_for_id(&self, id: &str) -> Option<PathBuf>`。
   - 同步更新 `ModelCatalog::catalog_id_for_path` 与 `resolve_next_model` 优先比对/采用 `entry.resolved_path`（回退 `Path::new(&self.dir).join(&entry.id)`），彻底消除使用包内 `Contents/Resources/model/*.gguf` 时 `apps/web` 误报 **「外部路径覆盖」** 或永久卡在 **「模型待重启生效」** 的缺陷。
   - 新增 `scan_model_catalog_multi(primary_display_dir: &Path, scan_dirs: &[&Path], default_files: &[&Path]) -> ModelCatalog`：优先检查显式 `LLM_IME_MODEL_DIR` / `options.model_dir`（有则走单目录 `scan_model_catalog`）；否则在 macOS 下**无论包内 `Contents/Resources/model` 是否存在**（含默认不内置模型的轻量 CI 包），始终以用户可写目录 `user_dir = data_dir/models` 作为 `primary_display_dir` 与首扫描目录（附加存在的 `bundled_dir`）调用 `scan_model_catalog_multi`，按文件名大小写不敏感去重（用户目录优先覆盖包内同名文件），仅当全部目录合计 0 个模型时才填写 `catalog.error`；`startup.rs`、`http/state.rs::load_catalog` 与 `http/routes_admin.rs`（`post_settings`、`post_backend_restart`）统一改用 `catalog.resolved_path_for_id(...)`。
3. **`startup.rs` macOS 路径、干净环境重启与 `SIGTERM` 刷盘**：
   - **`data_dir` 优先级**：`LLM_IME_DATA_DIR` >（`#[cfg(target_os = "macos")]` `$HOME/Library/Application Support/llm-ime`）> `LOCALAPPDATA/llm-ime` > `data`。
   - **Bundle 资源定位与 `HttpOptions.pipe_name`**：当 `exe_dir` 为 `<App>/Contents/Helpers` 时，`assets_dir` 额外探测 `../Resources/assets`，`web_dist` 额外探测 `../Resources/web`，包内模型目录探测 `../Resources/model`；`#[cfg(unix)]` 下**必须**将 `HttpOptions.pipe_name` 设为 `Some(unix_sock_path.to_string_lossy().into_owned())`（严禁沿用 Windows `resolve_pipe_name` 的 `\\.\pipe\llm_ime_s0`，否则 `POST /api/backend/restart` 会将 Windows 管道名注入 `LLM_IME_PIPE` 导致重启失败）。
   - **`wait_for_previous_pid`（`#[cfg(all(unix, feature = "llama-ffi"))]`）**：入口单线程读取并立即 `remove_var("LLM_IME_WAIT_PID")`；严格校验 `pid > 1 && (pid as u32) != std::process::id()`（绝不向 `0`、`-1` 或 `1`=`launchd` 调 `kill`）；每 `50ms` 调 `libc::kill(pid, 0)` 轮询至多 `20s`，遇 `ESRCH`（已退出）或 `EPERM`（PID 被其他用户复用）立即结束等待。
   - **`spawn_macos_restart`**：先对 `Command::new("/bin/sh").arg(&cfg.script)` 调用 `.env_remove` 清除 8 个旧进程覆盖变量（`LLM_IME_MODEL`、`LLM_IME_MODEL_PATH`、`LLM_IME_DEVICE`、`LLM_IME_BACKEND`、`LLM_IME_CTX`、`LLM_IME_CONTEXT_SIZE`、`LLM_IME_SLOTS`、`LLM_IME_PRECOMPILE`——防止在 `/admin` 清空模型覆盖后子进程仍继承旧 `LLM_IME_MODEL`），再注入 `LLM_IME_WAIT_PID=<pid>`、`LLM_IME_DATA_DIR`、`LLM_IME_PIPE`，设置 `Stdio::null()` 与 `pre_exec(|| { if libc::setsid() < 0 { return Err(io::Error::last_os_error()); } Ok(()) })`。
   - **`SIGTERM`/`SIGINT` 有界词库刷盘**：Unix 下 `tokio::select!` 同时运行 `axum::serve`、`run_lim2_unix_listener` 与 `SIGTERM`/`SIGINT` 信号分支；收到终止信号（如升级安装 `pkill` 或系统注销）时先执行 `core.flush_user_words_bounded(QUIT_FLUSH_BOUND)`（250ms）与 `remove_discovery_if_owned`，再按 `rt -> core -> backend_guard` 顺序安全释放。

---

## 6. `LlmIme.app` 前端、C-ABI 桥接与 InputMethodKit 交互细节

### 6.1 Bundle 布局、精确 `Info.plist` 与 `InfoPlist.strings`
```text
~/Library/Input Methods/LlmIme.app/
  Contents/
    Info.plist
    MacOS/
      LlmIme                     # 薄 Swift IMK 可执行文件（静态链接 libllm_ime_mac.a，支持 --register/--unregister）
    Helpers/
      llm_ime_backend            # Rust 后端守护进程（arm64，rpath=@loader_path）
      libllama.0.dylib           # 及无版本号软链（GGML_BACKEND_DL=OFF 静态注册后端）
      libggml.1.dylib
      libggml-base.1.dylib
      libggml-cpu.1.dylib
      libggml-blas.1.dylib
      libggml-metal.1.dylib      # 内嵌 __DATA,__ggml_metallib 着色器
    Resources/
      start-backend.sh           # 空格安全解析 backend-launch.env + wc -c 5MB 日志轮转
      en.lproj/InfoPlist.strings # "com.llmime.inputmethod.LlmIme.Hans" = "LLM-IME";
      zh-Hans.lproj/InfoPlist.strings
      assets/                    # 暂存复制自 apps/server/assets + gen-dict-mac.mjs 生成的 dict/ms_dict.tsv
      web/                       # 管理前端构建产物（复制自 apps/web/dist）
      model/                     # 可选内置默认 .gguf 模型与 model-default.txt（签名前拷入）
      LlmIme.icns                # 输入法图标
      menu_icon.png              # 16pt 菜单栏模板图标

~/Library/Application Support/llm-ime/
  settings.json                  # 前后端设置（14 字段，与 Windows 100% 同 schema）
  backend-launch.env             # 会话覆盖环境变量（可能含带空格路径，严禁 shell source）
  user-words.json                # 用户词库 v2
  uninstall-mac.sh               # 安装时同步备份的卸载脚本（方便从只读 DMG 安装后随时卸载）
  models/                        # 用户自行拖入的 .gguf 模型目录（不破坏 .app 签名）
  runtime/
    server.json                  # 后端发现文件
    backend-launch.txt           # 严格 5 行契约：0=start-backend.sh, 1=Helpers, 2=# llm-ime-installer, 3=data_dir, 4=lim2.sock
    lim2.lock                    # FD_CLOEXEC 单实例排他锁（若回退 /tmp 则位于 /tmp/llm-ime-<uid>/lim2.lock）
    lim2.sock                    # 路径 <= 100B 时位于此；否则回退 /tmp/llm-ime-<uid>/lim2.sock
    backend.log                  # 后端日志（>5 MB 时轮转为 backend.log.prev）
```

- **精确 `Info.plist` 关键键值（审计 `#194` & `#200` 强制规范）**：
  - 标准 Bundle 必备键（缺 `CFBundleExecutable` 会导致 `codesign` 报 `bundle format unrecognized`）：`CFBundleInfoDictionaryVersion` = `6.0`、`CFBundlePackageType` = `APPL`、`CFBundleExecutable` = `LlmIme`、`CFBundleName` = `LLM-IME`、`CFBundleDisplayName` = `LLM-IME`、`CFBundleShortVersionString` = `0.9.2`、`CFBundleVersion` = `0.9.2`。
  - `<key>LSBackgroundOnly</key><true/>`（布尔 `<true/>`，不设 `LSUIElement`，且 `main.swift` 中**严禁**调用 `NSApp.setActivationPolicy(...)`，确保 `.prohibited` 进程永远不会抢占宿主焦点）。
  - `<key>NSSupportsAutomaticTermination</key><false/>` 与 `<key>NSSupportsSuddenTermination</key><false/>`，并在 `main.swift` 启动时调用 `ProcessInfo.processInfo.disableAutomaticTermination("IMKServer")`，防止 macOS 14/15 App Nap / Jetsam 后台休眠杀死空闲输入法。
  - `<key>InputMethodConnectionName</key><string>com.llmime.inputmethod.LlmIme_Connection</string>`（`main.swift` 通过 `Bundle.main.object(forInfoDictionaryKey:)` 动态读取并以 `var globalImkServer: IMKServer!` 强引用持有）。
  - `<key>InputMethodServerControllerClass</key><string>LlmImeController</string>` 与 `<key>InputMethodServerDelegateClass</key><string>LlmImeController</string>`，Swift 类必须声明 `@objc(LlmImeController) final class LlmImeController: IMKInputController`（否则 Swift 模块名修饰会导致 `NSClassFromString` 静默返回 `nil`）。
  - 顶层 TIS 键：`CFBundleIdentifier` = `com.llmime.inputmethod.LlmIme`、`TISInputSourceID` = `com.llmime.inputmethod.LlmIme`、`tsInputMethodCharacterRepertoireKey` = `["Hans"]`、`tsInputMethodIconFileKey` = `LlmIme.icns`、`TICapsLockLanguageSwitchCapable` = `<true/>`、`LSMinimumSystemVersion` = `14.0`。
  - `ComponentInputModeDict`：在 `tsInputModeListKey` 下定义 `com.llmime.inputmethod.LlmIme.Hans`（含 `TISInputSourceID` = `com.llmime.inputmethod.LlmIme.Hans`、`TISIntendedLanguage` = `zh-Hans`［使系统将其归入「简体中文」并在 `EnableSecureEventInput` 密码框中自动旁路中文］、`tsInputModeDefaultStateKey` = `<true/>`、`tsInputModeIsVisibleKey` = `<true/>`、`tsInputModePrimaryInScriptKey` = `<true/>`、`tsInputModeScriptKey` = `smUnicodeScript`）及 `tsVisibleInputModeOrderedArrayKey` = `["com.llmime.inputmethod.LlmIme.Hans"]`。
  - **`InfoPlist.strings` 必备本地化**：`Resources/{zh-Hans,en}.lproj/InfoPlist.strings` 均写入 `"com.llmime.inputmethod.LlmIme.Hans" = "LLM-IME";`、`CFBundleName = "LLM-IME";` 与 `CFBundleDisplayName = "LLM-IME";`，避免系统设置渲染裸 Bundle ID。

### 6.2 `crates/llm-ime-mac` Rust 2024 C-ABI 契约、线程模型与 3 项状态机对齐
- **Rust 2024 FFI 规范、纯 `std` 与 `#![cfg(unix)]` 平台门控**：
  - 对称于 `crates/llm-ime-win` 的 `#![cfg(windows)]`，在 `crates/llm-ime-mac/src/lib.rs` 及 `tests/*.rs` 顶部声明 **`#![cfg(unix)]`**，使 Linux 与 macOS 100% 编译运行全套测试，同时保证 Windows 下执行 `cargo test --workspace` 无缝通过。
  - `crates/llm-ime-mac` 仅依赖纯 `std`（`UnixStream` + `TcpStream`）及工作区纯算法 crate（`llm-ime-proto`、`llm-ime-fe-core`、`serde`、`serde_json`、`libc`），**零 `tokio`/`reqwest` 依赖**，静态库 `libllm_ime_mac.a` 除 `-lSystem` 外无额外原生库负担。
  - 根 Workspace 为 `edition = "2024"` + `panic = "unwind"`：所有导出函数必须使用 **`#[unsafe(no_mangle)] pub unsafe extern "C" fn`** 并以 `std::panic::catch_unwind` 包裹（注意 Rust 2024 默认开启 `unsafe_op_in_unsafe_fn`，函数体内的裸指针解引用、`CStr::from_ptr`、`Box::from_raw`、`CString::from_raw` 等必须显式包裹在内层 `unsafe { ... }` 块中）。
- **精确 C 头文件（`crates/llm-ime-mac/include/llm_ime_mac.h`）**：
  - 全量指针标注 `_Nonnull` / `_Nullable`；不完整类型 `typedef struct LlmImeHandle LlmImeHandle;` 在 Swift 中映射为 `OpaquePointer`（`OpaquePointer?`）。
  - 动作位掩码常量：`LLM_IME_ACT_HANDLED (1<<0)`、`LLM_IME_ACT_COMMIT (1<<1)`、`LLM_IME_ACT_UPDATE_PREEDIT (1<<2)`、`LLM_IME_ACT_UPDATE_CANDIDATES (1<<3)`、`LLM_IME_ACT_MODE_CHANGED (1<<4)`。
  - 核心导出函数：
    - `llm_ime_create(callbacks: LlmImeCallbacks) -> *mut LlmImeHandle` / `llm_ime_destroy(handle)`（置位关闭并唤醒工作线程后**必须在释放内存前 `JoinHandle::join()`**，彻底杜绝回调悬垂指针）。
    - `llm_ime_activate_session(handle, session_id_utf8, current_modifier_flags: u64)` / `llm_ime_deactivate_session(handle, session_id_utf8)`（仅当 `current_session_id == sid` 时清理当前组合态）。
    - `llm_ime_handle_key(handle, key_code: u16, modifier_flags: u64, mouse_buttons: u64, chars_utf8: *const c_char, is_flags_changed: bool) -> u8`。
    - **`llm_ime_take_commit_text(handle) -> *mut c_char`**（排空最近一次按键或鼠标选词产生的上屏文本——因 `InputStateMachine::apply` 上屏后即重置状态机不保留 `commit_text`）与 **`llm_ime_flush_composition(handle) -> *mut c_char`**（供 `commitComposition` 强制刷出残余 `raw_keys`）。
    - `llm_ime_commit_candidate(handle, page_item_index: usize) -> u8`（接收当前页内相对索引 `0..page_size`，内部通过 **`global_idx = input.page_start().saturating_add(page_item_index)`** 换算为全局候选索引后调用 `input.preview_candidate(global_idx)`，确保第 2 页及之后点击选词精准命中当页词条；并返回相同的 `LLM_IME_ACT_*` 位掩码以支持部分前缀选词）与 `llm_ime_turn_page(handle, delta: i32) -> u8`。
    - `llm_ime_get_state_json(handle) -> *mut c_char`、`llm_ime_compute_layout_json(...) -> *mut c_char`（桥接 `fe-core::build_candidate_layout`）、`llm_ime_hit_test(handle, x: f32, y: f32) -> i32`（桥接 `fe-core::hit_test_candidate` 与 `hit_test_page_navigation`）+ `llm_ime_string_free(ptr)`（所有返回字符串均由 `CString::into_raw()` 分配，仅限 `llm_ime_string_free` 释放）。
    - 菜单与管理动作：`llm_ime_toggle_mode(handle) -> u8`、`llm_ime_set_punct_style(handle, style: u8)`（`0=Full, 1=Half, 2=Auto`）、`llm_ime_set_charset(handle, mode: u8)`（`0=Off, 1=Simplified, 2=Traditional`）、`llm_ime_get_admin_url(handle) -> *mut c_char`、`llm_ime_get_models_dir(handle) -> *mut c_char`、`llm_ime_restart_backend(handle)`。
  - **无死锁回调约定**：工作线程在触发 `on_state_changed(user_data)` 前**必须释放全部内部 `Mutex`**（配合 `AtomicBool` 脏标志合并突发通知），Swift 侧通过无捕获 `@convention(c)` 函数转发至 `DispatchQueue.main.async`。
- **3 项关键协议与状态机对齐（审计 `#194` & `#195`）**：
  1. **跨重启 `wire_gen_base` 与多会话 `CancelGeneration`**：后端 `SessionCancelMap` 按 `session_id` 维护单调水位（`watermark >= generation` 即取消）。为防止 `LlmIme.app` 重启而后端存活时 `local_gen` 从 `1` 重新计数撞上旧水位导致全部请求被判 `Cancelled`，`LlmImeHandle` 初始化时取 `wire_gen_base = (unix_epoch_ms as u64) << 20`（线上发送 `wire_gen = wire_gen_base + local_gen`，回包减回 `local_gen`）；每个 `WorkerCommand` 显式携带 `session_id`，切换应用会话时发送 `ClientMsg::Hello { proto_ver: 1, session_id, warmup: true }` 预热槽位，并跟踪 `in_flight: Option<(String, u64)>` 使带内 `CancelGeneration` 精确作用于上一在途请求的 `(prev_session_id, prev_wire_gen)`。
  2. **U/V 特殊输入本地同步计算**：对齐 Windows `text_service/mod.rs:498-512`，当 `input.special_mode() != SpecialInputMode::None` 时，`bridge.rs` 直接在进程内同步调用 `query_advanced_special_candidates(special_mode, &raw_keys[1..], raw_keys.len())` 填充候选，**绝不请求 `lim2.sock` 也不发送 `Commit` 学词**。
  3. **GGUF 魔数预检与冷启动重启闭环**：`launcher.rs::has_usable_gguf()` 依次检查 `LLM_IME_MODEL*`、`backend-launch.env`、`~/Library/Application Support/llm-ime/models/*.gguf` 与 `Contents/Resources/model/*.gguf`，跳过 `.partial`/`.crdownload`/`.download` 临时文件并校验 `size >= 64` 且前 4 字节为 `b"GGUF"`（防止拷贝/下载未完成时抢跑崩溃）。当处于 `MissingModel` 时停止自动重试拉起、打字透传英文，菜单显示 `未找到模型文件（请拖入 .gguf 后重试）`，并在 `activate_session` 或每 `2s` 检测到 `models/` 目录 `mtime` 变化时自动恢复拉起。点击菜单「重启推理后端」时：若 `runtime/server.json` 可连则用 `TcpStream` 发送带 **`Host: 127.0.0.1:<port>`** 头的 `POST /api/backend/restart`（满足 `http/guard.rs` 第 2 级 DNS 重绑定守卫）；若后端未运行或刚放入模型，则直接重置冷却并拉起 `start-backend.sh`。

### 6.3 `IMKInputController` 事件契约、`flagsChanged` Shift 防误触与组合文本时序
- **精确 Xcode 16 Swift 重写签名**：
  - `override func recognizedEvents(_ sender: Any!) -> Int { Int(NSEvent.EventTypeMask([.keyDown, .flagsChanged]).rawValue) }`（返回类型为 **`Int`** 而非 `UInt`，且不包含 `.keyUp`）。
  - 仅重写 `override func handle(_ event: NSEvent!, client sender: Any!) -> Bool`（**严禁**同时实现 `inputText(_:client:)` 或 `didCommand(by:)`，避免 IMK selector 探测导致退格/回车双路由）。
  - 在 `init(server:delegate:client:)` 与 `activateServer(_:)` 中调用 `client.overrideKeyboard(withKeyboardNamed: "com.apple.keylayout.ABC")`，确保 Dvorak/AZERTY/日文等基底布局下键码与标点行为一致。
- **全量 Carbon 键码与 `ShiftTapTracker`（规避 `fe-core::shift_tracker.rs` 抬起清零及未映射键漏记陷阱）**：
  - `key_map.rs` 除映射 `A–Z`、`0–9`、控制键、`56/60` 左右 Shift 与 `- = [ ] , . '` 外，**完整映射** `;`（`41 -> VirtualKey(0xBA)`）、`\`（`42 -> VirtualKey(0xDC)`）、`/`（`44 -> VirtualKey(0xBF)`）、`` ` ``（`50 -> VirtualKey(0xC0)`）及小键盘数字与运算符（`65, 67, 69, 75, 76, 78, 82..=89, 91, 92`），确保 `？ ； ： 、 ～` 及 V 模式 `v12:34` / `v10/2` 全部生效。
  - `bridge.rs` 维护 `prev_flags`（`activate_session` 时由 Swift 传入 `CGEventSource.flagsState(.combinedSessionState)` 初始化）、`shift_tap_armed: bool` 与 `combo_used: bool`：
    1. `.flagsChanged`：当 Shift `0 -> 1` 时，`combo_used = track_shift_combo(VK_LSHIFT, true, other_mod, combo_used)` 且 `shift_tap_armed = !other_mod && mouse_buttons == 0`；若任意非 Shift 修饰键变化或检测到鼠标按键按下（如 `Shift+Click` 选区），置 `combo_used = true; shift_tap_armed = false`；当 Shift `1 -> 0` 时，仅当 `shift_tap_armed && !combo_used && !other_mod && mouse_buttons == 0` 成立才切换 `ascii_mode`（若正在 `composing()`，先原样提交 `raw_keys` 清空预编辑再翻转 `ascii_mode`），随后重置 `shift_tap_armed = false; combo_used = false`。Swift `handle` 对 `.flagsChanged` **始终 `return false`**（若有待提交 `raw_keys` 先执行 `insertText` 再 `return false`），确保宿主正常感知修饰键变化。
    2. `.keyDown`：**在任何提前返回之前**对所有 `.keyDown` 无条件调用 `shift_tracker.on_key_down(mapped_vk.unwrap_or(VirtualKey(0)), modifier_flags)`（确保 `Shift+Arrow` `123..126` 选字或任意未映射键按下时立即解除 `shift_tap_armed` 并置 `combo_used = true`，绝不在抬起 Shift 时误切中英！）；若含 `.command`、`.control`、`.option` 或 `.capsLock`，立即透传 `return false`；提取单标量 ASCII 可见字符填入 `KeyModifiers.character`，当键码未映射但 `modifiers.character.is_some()` 时以 `VirtualKey(0)` 传入 `InputStateMachine::preview_key` 处理标点与运算符。
- **`insertText` / `setMarkedText` 严格顺序、`hasMarkedText` 防重与 `NSNotFound` 范围**：
  - 统一使用 `let notFoundRange = NSRange(location: NSNotFound, length: 0)`（**绝不使用** `NSRange(location: 0, length: 0)`，后者会在 `NSTextView` / Xcode 中覆盖文档第 0 个字符！）。
  - 部分前缀上屏（`consumed_keys < raw_keys.len()`）会同时置位 `COMMIT | UPDATE_PREEDIT | UPDATE_CANDIDATES`：Swift **必须先执行 `COMMIT`（`client.insertText(commitText, replacementRange: notFoundRange)` 并立即置 `hasMarkedText = false`），再执行 `UPDATE_PREEDIT`**（严禁写成 `if ... else if`！）：当 `!preedit.isEmpty` 时调用 `setMarkedText`（`selectionRange` 使用 `preedit.utf16.count` 并附带 `mark(forStyle: kTSMHiliteSelectedRawText, at: notFoundRange)` 下划线属性）并置 `hasMarkedText = true`；当 `preedit.isEmpty` 时**仅在 `hasMarkedText == true`**（如按 `Esc` 取消或退格删空但未触发 `insertText`）才调用 `setMarkedText("", selectionRange: NSRange(location: 0, length: 0), replacementRange: notFoundRange)` 并置 `hasMarkedText = false`，避免在 Chromium/Electron 中于完整上屏 `insertText` 后再发多余空 `setMarkedText`。
- **多应用反序焦点切换防护**：
  - Safari/Chrome/Electron 常在未调 `activateServer` 时直接调 `handle`，或切应用时先调新窗口 `controllerB.activateServer` 再调旧窗口 `controllerA.deactivateServer`。
  - 在 `activateServer` 与 `handle` 顶部均调用 `RustBridge.shared.ensureActive(controller: self, sessionId: sid)`；每个 `LlmImeController` 独立维护 `hasMarkedText: Bool`，`deactivateServer` 仅清理自身残留预编辑，且**仅当 `RustBridge.shared.activeController === self` 时**才隐藏 `CandidatePanel` 并通知 Rust `llm_ime_deactivate_session`。

### 6.4 候选窗（`CandidatePanel.swift`）与扁平菜单栏（`menu()`）
- **`CandidatePanel.swift`**：
  - `NSPanel` 参数：`styleMask: [.borderless, .nonactivatingPanel]`、`level = .popUpMenu`、`collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .ignoresCycle]`、`isFloatingPanel = true`、`becomesKeyOnlyIfNeeded = true`、**`hidesOnDeactivate = false`**（AppKit 默认 `true`，后台输入法必设 `false`）、`isOpaque = false`、`backgroundColor = .clear`、`hasShadow = true`。
  - 毛玻璃背景 `NSVisualEffectView`：`material = .popover`、`blendingMode = .behindWindow`、**`state = .active`**（避免非激活面板变死灰），同步 `panel.appearance = NSApp.effectiveAppearance`。
  - **光标查询与三级 `.zero` 回退**：必须在 `setMarkedText` **之后**调用 `client.attributes(forCharacterIndex: 0, lineHeightRectangle: &rect)`（固定传索引 `0`）。若返回 `.zero` 或非有限坐标（Electron/终端边界情形）：① 优先使用当前有效 `rect`；② 回退同 `session_id` 在已连接屏幕上最近一次缓存的 `lastValidCaretRect`；③ 回退当前鼠标位置 `NSRect(x: mouse.x, y: mouse.y - 20, width: 1, height: 20)`，绝不落到屏幕左下角 `(0, 0)`。
  - **Y 轴翻转与横竖排本地持久化**：macOS `NSRect` 已是独立于 Retina 缩放的逻辑点（直接采用 `CandidateLayout.{width,height}`，不调 Windows DPI 像素换算）；自定义绘制视图 `CandidateContentView` 声明 `override var isFlipped: Bool { true }`，使 `fe-core::candidate_layout` 的 Y-down 矩形与 `hit_test_candidate` / `hit_test_page_navigation` 点击测试 **1:1 零换算映射**；屏幕贴靠在 AppKit Y-up 坐标系下针对 `targetScreen.visibleFrame` 计算（默认光标下方 `rect.minY - 4 - h`，底部越界且上方空间更优时翻至 `rect.maxY + 4`，并双向夹取进 `visibleFrame`）。横排/竖排（`CandidateLayoutMode`）作为前端菜单开关持久化在 `UserDefaults.standard` 的 `"candidateVertical"` 键中（默认 `Horizontal`；**不修改 `settings.json` schema**）。
- **扁平菜单栏（`IMKInputController.menu()` 崩溃防护）**：
  - `IMKServer` 跨进程转发菜单点击时传入的 `sender` 是 **`NSMutableDictionary`** 而非 `NSMenuItem`！所有菜单 action 必须声明为 `@objc func actionName(_ sender: Any?)` 且 `item.target = self`。
  - 保持 **100% 单层扁平菜单**（不使用子菜单，避免 `TextInputMenuAgent` 跨进程子菜单失效）并设置 `menu.autoenablesItems = false`：包含不可点状态头（设备/连接/无模型提示 + 版本号）、中英文切换、标点（全角/半角/自动）、字符集（简体/繁体/关闭）、候选横竖排切换、打开管理设置页（无模型且后端未起时自动在访达打开 `models/`）、打开用户模型目录、重启推理后端。

---

## 7. 构建、CI 与零 CLT 分发给朋友

### 7.1 构建脚本（`scripts/mac/`）
- **`gen-dict-mac.mjs <staged_dict_dir>`（解决 CI 缺失 `.gitignore` `ms_dict.tsv` 阻断）**：
  - 仓库中 `apps/server/assets/dict/ms_dict.tsv` 被 `.gitignore` 忽略，CI 检出时不存在，而 `LinguisticAssets::load` 启动必读该文件。
  - `gen-dict-mac.mjs` 直接读取已提交的 `apps/server/assets/dict/word_freq.tsv`（22.58 万开源词条 + 语料词频），复用 `apps/server/package.json` 已声明的 `pinyin-pro` 与 `opencc-js`，将多字词与单字读音表直接生成到打包暂存区 `<App>/Contents/Resources/assets/dict/ms_dict.tsv`（校验行数 `> 200000`，且保持 `apps/server/assets` 工作区 100% 干净）。
- **`build-llama-mac.sh`**：检出并构建固定提交 `1579b025` 的 arm64 Metal `llama.cpp` 动态库（`GGML_BACKEND_DL=OFF`、`GGML_METAL_EMBED_LIBRARY=ON`、`LLAMA_OPENSSL=OFF`），写入 `.tools/llama-cpp-metal-build/.built-commit` 支持 CI 缓存命中秒跳。
- **`build-mac-app.sh [--model <path.gguf>] [--dmg]`**：
  1. 执行 `pnpm run web:build`（对应 `apps/web` 包名 `web`）或校验 `apps/web/dist/index.html`。
  2. 执行 `cargo build --release --target aarch64-apple-darwin -p llm-ime-mac -p llm-ime-backend`。
  3. 调用 `swiftc -sdk "$(xcrun --sdk macosx --show-sdk-path)" -O -swift-version 5 -target arm64-apple-macosx14.0 -module-name LlmIme -import-objc-header crates/llm-ime-mac/include/llm_ime_mac.h apps/ime-mac/Sources/*.swift target/aarch64-apple-darwin/release/libllm_ime_mac.a -framework Cocoa -framework InputMethodKit -framework Carbon -o "$APP/Contents/MacOS/LlmIme"`（`Sources/main.swift` 采用顶层入口代码，不加 `@main` 与 `-parse-as-library`）。
  4. 组装 `LlmIme.app`：`cp -a` 拷入 `Helpers/llm_ime_backend` 与 `.tools/llama-cpp-metal-build/bin/lib*.dylib`（保留版本实体与软链），遍历非软链实体（`[ ! -L "$f" ]`）先执行 **`install_name_tool -id "@loader_path/$(basename "$f")" "$f"`** 重写自身 `LC_ID_DYLIB`，再执行 `install_name_tool -change` 将 `Helpers/llm_ime_backend` 与各 `.dylib` 中所有 `@rpath/lib*.dylib` 规范化为 `@loader_path/lib*.dylib`；暂存复制 `apps/server/assets` 并运行 `node scripts/mac/gen-dict-mac.mjs "$APP/Contents/Resources/assets/dict"`；拷入 `apps/web/dist`、`InfoPlist.strings`、`start-backend.sh` 与图标。
  5. **若传入 `--model <path.gguf>`**：校验 `GGUF` 4 字节魔数后，**必须在 `codesign` 之前**拷入 `Contents/Resources/model/` 并写入 `model-default.txt`（签后再改 `Resources/` 会破坏 `CodeResources` 封条导致 Gatekeeper 报「已损坏」！）。
  6. 执行 `otool -L` 门禁（跳过软链后，所有非首行记录含第 2 行 `LC_ID_DYLIB` 均仅限 `@loader_path/`、`/System/Library/`、`/usr/lib/`，零 `/opt/homebrew`、零构建机绝对路径、零残留 `@rpath/`）与 **10 条 `Test-DiagMarkers` 双编码零命中扫描**。
  7. **由内向外（inside-out）显式签名**：先 `xattr -cr "$APP"`，依次对 `Contents/Helpers/` 下非软链（`[ ! -L "$f" ]`）的 `*.dylib`（及任何 `*.so`）执行 `codesign --force --sign -`，再签 `Contents/Helpers/llm_ime_backend`，最后签外层 `"$APP"`，并用 `codesign --verify --deep --strict --verbose=2 "$APP"` 校验封条完整。
  8. 组装 `dist/LlmIme-arm64/`（含 `LlmIme.app`、`install-mac.sh`、`uninstall-mac.sh`、`README-MAC.md`），用 `ditto -c -k --norsrc --keepParent` 打出 `dist/LlmIme-arm64.zip`；若传 `--dmg` 则用 `hdiutil create -volname "LLM-IME" -srcfolder dist/LlmIme-arm64 -ov -format UDZO dist/LlmIme-arm64.dmg` 生成压缩镜像，并输出 `dist/SHA256SUMS.txt`（确保经 Windows 下载或微信中转仍 100% 保留 `0755` 权限与签名封条）。

### 7.2 朋友端零 CLT 安装流程（兼容 macOS 14 Sonoma 与 macOS 15 Sequoia）
- **macOS 15 Sequoia Gatekeeper 适配（`README-MAC.md` 三步引导）**：
  - macOS 15 移除了访达「右键 → 打开」绕过未公证应用的入口（直接双击或右键打开 `.app`/`.command` 只会弹出「移到废纸篓 / 完成」）。而系统内置平台二进制 `/bin/bash` 以只读数据打开 `install-mac.sh` 不会触发 Gatekeeper 拦截，且安装至用户目录 `~/Library/Input Methods/` 全程无需 `sudo` 密码：
    1. 双击解压 `LlmIme-arm64.zip`（或双击挂载 `LlmIme-arm64.dmg`）。**不要直接双击 `LlmIme.app`**（若误点弹窗，点「完成 / Done」，切勿点「移到废纸篓」）。
    2. 按 `Cmd + 空格` 打开 **「终端」(Terminal)**，输入 `bash `（`bash` 后带一个空格），将访达中的 **`install-mac.sh` 拖入终端窗口**，按回车。
    3. 若弹窗提示「“终端”想要访问“下载”文件夹中的文件」，点击 **「允许 (Allow)」**。
- **`scripts/mac/install-mac.sh [--model <path.gguf>] [--download-model]` 精确步骤**：
  1. 校验 `uname -m == arm64` 且 `sw_vers -productVersion >= 14.0`。
  2. 用 `ditto --norsrc "$SRC_APP" "$STAGE_APP"` + `/usr/bin/xattr -cr "$STAGE_APP"` 暂存拷贝并剥离全部 `com.apple.quarantine` 扩展属性，确认 `MacOS/LlmIme`、`Helpers/llm_ime_backend`、`Resources/start-backend.sh` 具备 `+x` 权限。
  3. **零 CLT 签名校验**：调用系统自带无需 CLT 的 `/usr/bin/codesign --verify --deep --strict "$STAGE_APP"` 验证 CI 由内向外签名完好（仅在 `--verify` 失败且 `xcode-select -p` 存在 CLT 时才执行本地由内向外重签，绝不在普通用户机器弹窗索要 CLT）。
  4. 优雅终止旧 `LlmIme` 与 `llm_ime_backend` 进程（触发后端 `SIGTERM` 词库刷盘；**严禁** kill 系统 `imklaunchagent` 或 `cfprefsd`），毫秒级原子替换至 `~/Library/Input Methods/LlmIme.app`。
  5. 创建 `~/Library/Application Support/llm-ime/{models,runtime}`，备份 `uninstall-mac.sh`，按 `state.rs::read_launch_config` 严格写入 **5 行** `runtime/backend-launch.txt`（行 0=`start-backend.sh`、行 1=`Helpers` 目录、行 2=`# llm-ime-installer`、行 3=`data_dir`、行 4=解析后的 `lim2.sock`）。
  6. **模型引导**：若传 `--model` 或同目录发现 `*.gguf`（校验 `size >= 64` 与 4 字节 `GGUF` 魔数），自动考入 `~/Library/Application Support/llm-ime/models/`；若包内与用户目录均无模型，在交互终端（或传 `--download-model`）下提供 `[Y/n]` 一键通过 `/usr/bin/curl` 从 ModelScope 拉取 `Qwen3-0.6B-IQ4_XS.gguf`（约 350 MB，`.partial` 下载 + `GGUF` 魔数校验后原子改名）；若用户跳过或离线，则自动 `open "$MODELS_DIR"` 弹出隐藏的 `models` 访达窗口并打印三行拖入提示。
  7. **原生 TIS 输入源注册（`"$DEST_APP/Contents/MacOS/LlmIme" --register`）**：在 `main.swift` 顶部直接调用 Carbon `TISRegisterInputSource` + `TISEnableInputSource`（使用 `[kTISPropertyBundleID as String: bundleID] as CFDictionary` 桥接字典、`takeRetainedValue()` 解包列表及 `Unmanaged<CFBoolean>.fromOpaque(ptr).takeUnretainedValue()` 读取属性；不依赖 `kTISPropertyInputSourceIsEnabled` 假阳性，改用 `TISCreateInputSourceList(filter, false)` 检验真实启用态；升级覆盖时先 `TISDisableInputSource` → `CFRunLoopRunInMode` 静置 1.0s → `TISEnableInputSource`；不默认抢切当前键盘）。若输出 `TIS_VISIBLE=1` 提示直接按 `Ctrl+Space` 切换；若为 `TIS_VISIBLE=0` 则自动打开键盘设置页引导在「简体中文」下勾选添加 `LLM-IME`（首次安装无需注销重登；若升级前已打开的应用未刷新，重启该应用即可）。
- **`scripts/mac/uninstall-mac.sh [--purge]`**：调用 `LlmIme --unregister` 停用输入源，终止 `LlmIme` 与 `llm_ime_backend`，清理 `~/Library/Input Methods/LlmIme.app` 与 socket/lock（默认保留 `user-words.json`、`settings.json` 与 `models/`；传 `--purge` 全量清除）。

### 7.3 GitHub Actions CI（`.github/workflows/macos-arm64-ci.yml`）
在 `macos-15`（Apple Silicon `arm64` runner）上触发（`feat/macos-arm64` push/PR 及支持 `bundle_default_model: boolean = false` 的 `workflow_dispatch`）：
1. 校验 `uname -m == arm64`，安装 `pnpm/action-setup@v4` + Node 22（缓存 pnpm）执行 `pnpm install --frozen-lockfile`，配置 `dtolnay/rust-toolchain@stable`（`clippy`, `aarch64-apple-darwin`）+ `Swatinem/rust-cache@v2`，并用 `actions/cache@v4` 缓存 `.tools/llama-cpp-metal-build`。
2. 执行 `bash scripts/mac/build-llama-mac.sh` 与 `pnpm run web:build`；当 `inputs.bundle_default_model == true` 时运行 `node scripts/download-model.mjs "$RUNNER_TEMP/Qwen3-0.6B-IQ4_XS.gguf"`，随后调用 `bash scripts/mac/build-mac-app.sh --dmg [--model ...]`。
3. **硬门禁校验**：`plutil -lint Info.plist`；`otool -L` 全二进制/非软链动态库依赖白名单校验（含 `LC_ID_DYLIB` 在内的所有非首行记录仅限 `@loader_path/`、`/System/Library/`、`/usr/lib/`）；`codesign --verify --deep --strict --verbose=2` 封条校验；10 条 `Test-DiagMarkers` 双编码扫描；暂存区 `Resources/assets/dict/ms_dict.tsv` 行数 `> 200000`；`git diff --exit-code -- apps/ime apps/backend-cpp apps/web apps/server/assets`。
4. **真机 `arm64` 单测与 Clippy**：
   - `cargo clippy -p llm-ime-mac -p llm-ime-llama -p llm-ime-backend --all-targets -- -D warnings`
   - `cargo test --workspace --exclude llm-ime-llama --exclude llm-ime-backend`
   - `cargo test -p llm-ime-llama --no-default-features` 与 `LLM_IME_LLAMA_BUILD_DIR="$PWD/.tools/llama-cpp-metal-build" DYLD_LIBRARY_PATH="$PWD/.tools/llama-cpp-metal-build/bin" cargo test -p llm-ime-llama`
   - `cargo test -p llm-ime-backend --no-default-features`（真机校验 macOS `SOL_LOCAL` + `LOCAL_PEERCRED` `xucred`、`flock`、`SO_REUSEADDR` 与 UDS `LIM2`）
5. 通过 `actions/upload-artifact@v4` 上传 `dist/LlmIme-arm64.zip`、`dist/LlmIme-arm64.dmg` 与 `dist/SHA256SUMS.txt`。

---

## 8. 验证策略与评测复用

1. **云端 Linux 侧即时可验证**：
   - `cargo test --workspace --exclude llm-ime-llama --exclude llm-ime-backend`（覆盖 `llm-ime-proto` 104B `sun_path`/`discovery.rs` `/` 保留/双目录 `ModelCatalog`，以及 `llm-ime-mac` 的全量按键映射、`ShiftTapTracker`、本地 U/V、第 2 页选词、`wire_gen_base` 多会话 UDS `LIM2`、GGUF 魔数预检与 C ABI 销毁同步）。
   - `cargo test -p llm-ime-llama --no-default-features`（验证 Windows/Linux 与 macOS `MTL*` 双平台设备选择与枚举矩阵）。
   - `cargo test -p llm-ime-backend --no-default-features`（验证 Unix `flock` + `FD_CLOEXEC` 单实例锁、叶子目录 `lstat` + `0o700`、对端 UID 鉴权、双目录及单用户目录模型切换与 `SO_REUSEADDR` 端口重绑）。
   - 默认特性全路径类型检查：`cargo clippy -p llm-ime-llama -p llm-ime-backend --lib --bins --tests -- -D warnings`（Linux Unix `llama-ffi` 路径）与 `cargo clippy -p llm-ime-llama -p llm-ime-backend -p llm-ime-mac --lib --bins --tests --target x86_64-pc-windows-msvc -- -D warnings`（Windows MSVC `llama-ffi` 与 `#![cfg(unix)]` 兼容路径）。
   - `node scripts/mac/gen-dict-mac.mjs /tmp/llm-ime-dict-smoke`（Linux 实跑验证产出 `ms_dict.tsv` 行数 `> 200000` 且仓库 `apps/server/assets` 零脏改动）。
   - Windows 3 架构回归：`cargo clippy -p llm-ime-win -p llm-ime-dll --lib --tests --target {x86_64,i686,aarch64}-pc-windows-msvc -- -D warnings`。
   - 0 命中 `Test-DiagMarkers` 扫描与 `git diff --exit-code -- apps/ime apps/backend-cpp apps/web apps/server/assets`。
2. **GitHub Actions `macos-15` CI 验证**：
   - 完整 `arm64` Metal（`DL=OFF`）编译、Swift `InputMethodKit` 编译、`plutil`/`otool -L`/`codesign --verify` 门禁、真机 `arm64` 测试与 `LlmIme-arm64.{zip,dmg}` 产包。
3. **朋友 Apple Silicon Mac 实机冒烟清单**：
   - 终端 `bash ` + 拖入 `install-mac.sh` 完成安装并启用 `LLM-IME`。
   - 在备忘录/Safari/微信/终端打字：全拼、简拼、双拼、模糊音、部分前缀选词、U/V 模式、`Cmd/Ctrl/Opt` 快捷键透传、`Shift+A`/`!` 不误切中英、单击左右 Shift 切中英、点击/滚轮选词。
   - 打开管理设置页确认显示 `Apple Silicon GPU (Metal): Apple M*`，验证应用并重启后端不漂移端口（保持 `:40001`）且输入法进程不崩、不丢焦点。
   - 复用二期基准脚本：
     ```bash
     node scripts/bench/keystroke-pipe-bench.mjs \
       --pipe "$HOME/Library/Application Support/llm-ime/runtime/lim2.sock" \
       --protocol lim2 --scenario burst-70ms
     ```

---

## 9. 已拍板关键决策汇总

1. **最低系统版本**：`macOS 14.0 Sonoma`（同时完整适配 `macOS 15 Sequoia` Gatekeeper 变更）。
2. **`llama.cpp` 链接模式**：采用 `GGML_BACKEND_DL=OFF` + `GGML_METAL_EMBED_LIBRARY=ON` + `LLAMA_OPENSSL=OFF`（纯 CLT 可编译、无外部 `.metallib`、无 Homebrew 依赖泄露、无 `cwd` `dlopen` 劫持）。
3. **签名与零 CLT 分发**：CI `macos-15` 在拷入可选模型后执行由内向外（inside-out）ad-hoc 签名并封装 `.zip` + `.dmg`；朋友端通过终端 `bash ` + 拖入 `install-mac.sh` 执行 `ditto --norsrc` 去隔离与 `codesign --verify`，全程无需安装 Xcode / CLT、无需 `sudo`。
4. **模型分发双模式**：CI 默认构建轻量包（`install-mac.sh` 支持自动导入同目录 `.gguf` 或一键从 ModelScope 下载 `Qwen3-0.6B-IQ4_XS.gguf`），同时 `workflow_dispatch` 提供 `bundle_default_model=true` 一键在云端打出含默认模型的开箱即用 `.dmg`/`.zip`。
5. **中英文切换与候选横竖排**：沿用「单击左右 Shift」切中英（`ShiftTapTracker` 彻底规避 `Shift+字母`/`Shift+点击` 抬起误触发）；候选横竖排作为前端菜单开关存入 `UserDefaults`（`"candidateVertical"`），保持 `settings.json` 与 `apps/web` 零 schema 改动。
6. **`start-backend.sh` 与日志轮转**：严禁对含空格路径的 `backend-launch.env` 使用 `source`/`.`，改为逐行键值解析；使用 POSIX `wc -c` 在 `backend.log > 5 MB` 时轮转为 `backend.log.prev`。
7. **无模型首装与冷启动重启**：`launcher.rs` 校验 `GGUF` 4 字节魔数，无模型时零风暴静默退避并监听 `models/` 目录 `mtime` 自动恢复；菜单「重启推理后端」在后端存活时发带 `Host` 头的 `POST /api/backend/restart`，在后端未起时直接拉起 `start-backend.sh`。

---

## 10. Mode D（Metal GPU）与 macOS 多槽焦点上下文（合入 `phase2b`）

1. **Mode D 前缀树重排支持 Metal**：
   - `crates/llm-ime-be-core/src/trie_rescorer.rs` 将 `DeviceBackend::Metal` 并入 GPU 预算档（`GPU_MAX_CANDIDATES` / `GPU_MAX_TRIE_NODES` / `GPU_MIXED_MAX_TRIE_NODES`）。
   - `apps/backend-rs/src/startup.rs` 将 `settings.context_slots`（默认 `4`，范围 `1..=8`）透传至 `LlamaEngineOptions.context_slots`，配合 `llama.cpp` 统一 KV 池（`kv_unified = true`、`n_seq_max = 32`）提供 `0..S-1` 常驻焦点槽位与 `S..31` 瞬态树分支。
2. **稳定窗口/应用焦点会话 ID（零 TCC 权限）**：
   - `apps/ime-mac/Sources/LlmImeController.swift` 使用纯公开 API（`IMKTextInput.bundleIdentifier()`、`NSWorkspace.shared.frontmostApplication`、`CGWindowListCopyWindowInfo`，**严禁**读取 `kCGWindowName` 以防触发屏幕录制权限弹窗）生成确定性 `session_id`：`mac-{pid}-w{wid}`（回退 `mac-{pid}-{bundle}` / `mac-app-{bundle}` / `mac-ctrl-{objid}`）。
   - 仅在 `activateServer` 或控制器首次接管焦点时刷新 `session_id`，零按键级 CoreGraphics 开销。
3. **切窗保活与显式清空语义**：
   - `crates/llm-ime-mac/src/bridge.rs::deactivate_session` **不再**发送 `ResetSession`（仅在组合中发送 `CancelGeneration`），确保切走窗口后其常驻 KV 槽位完好保留；菜单新增「**清空当前窗口上下文**」动作，通过 C-ABI `llm_ime_reset_session` 显式清理当前窗口上下文。
4. **UDS 客户端重连保持、同会话抢占与 FIFO 屏障**：
   - `crates/llm-ime-mac/src/uds_client.rs` 维护 `DesiredSession` 跨断线自动重连；队列仅合并相邻同会话 `QueryCandidates` 与相同 `Hello`，严禁跨 `Commit`/`Hello`/`CancelGeneration`/`ResetSession`/`PatchSettings` 重排；同会话新代际查询自动先发 `CancelGeneration` 抢占旧代际 Mode D 计算。

