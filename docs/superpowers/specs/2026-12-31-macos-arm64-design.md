# LLM-IME macOS Apple Silicon（arm64）移植设计文档

> **分支**：`feat/macos-arm64`（基于 `feat/phase2-rust-backend` @ `b5af355`）  
> **状态**：待评审（Builder Check 后提交用户确认）  
> **目标平台**：Apple Silicon（`aarch64-apple-darwin`），macOS 14.0 Sonoma 及以上  
> **参考底座**：`docs/superpowers/specs/2026-12-31-rust-rewrite-design.md`

---

## 1. 目标、非目标与反目标

### 1.1 意图与背景
将已完成的纯 `LIM2` Rust 前后端（二期分支 `feat/phase2-rust-backend`）拆出独立 macOS `arm64` 分支，面向**使用 Apple Silicon Mac 的朋友直接装机日常使用**。目标是在保留 Windows 二期全部核心输入能力（全拼/双拼/模糊音/5 级纠错、M33 驼峰混输、M13/M32 用户词库 v2、多会话 KV 编排、Web 管理页）的前提下，提供原生观感的 macOS 输入法体验与零开发依赖的安装脚本。

### 1.2 目标（Goals）
1. **高复用**：原样复用 `llm-ime-proto`、`llm-ime-fe-core`、`llm-ime-be-core`、`apps/web`、`apps/server/assets` 与 `apps/backend-rs/src/http/`（17 条 HTTP 路由 + 5 级安全守卫）以及 `pipe/server.rs` 中已泛型化的 `LIM2` 协议实现。
2. **原生 Metal 加速**：在 `crates/llm-ime-llama` 中新增 `Metal` 后端（固定 `llama.cpp` 提交 `1579b02545274244eb159d204218d8dfab37baf0`），通过内嵌着色器（`GGML_METAL_EMBED_LIBRARY=ON`）实现免外部 `.metallib` 的开箱即用统一内存 GPU 推理，支持平滑回退 CPU。
3. **原生 macOS 输入法壳**：使用极薄 Swift `InputMethodKit`（`IMKServer` / `IMKInputController`）+ 原生毛玻璃 `NSPanel` 候选窗，所有核心输入状态机与 `LIM2` 通信均沉淀在 Rust 静态库 `crates/llm-ime-mac` 中。
4. **安全可靠的同用户 IPC**：macOS 下使用 Unix Domain Socket（UDS）承载纯 `LIM2` 协议，通过独占文件锁、`0700`/`0600` 目录与套接字权限、`LOCAL_PEERCRED` 同用户校验和 104 字节 `sun_path` 防护确保安全稳定。
5. **零开发依赖的朋友装机体验**：通过 GitHub Actions `macos-15`（Apple Silicon runner）构建 `LlmIme-arm64.zip`（可选本地 `--model <gguf>` 生成 `.dmg`），搭配 `install-mac.sh` 完成安装、去隔离属性、本地 ad-hoc 重签、注册输入源和系统设置启用引导。
6. **零破坏隔离**：`apps/ime/**` 与 `apps/backend-cpp/**` 保持 100% 字节未改；不破坏现有 Windows 3 架构（`x86_64`/`i686`/`aarch64-pc-windows-msvc`）编译与 CI。

### 1.3 非目标（Non-Goals）
- 不支持 Intel Mac（`x86_64-apple-darwin`）或 Universal Binary。
- 不强依赖付费 Apple Developer 账号的 Developer ID 签名与 Notarization 公证。
- 暂不引入 CoreML、MLX 或 Apple Neural Engine（ANE）推理后端。
- 不另行编写原生 SwiftUI 设置界面，直接复用现有 `apps/web` 管理页（浏览器打开 `http://127.0.0.1:<port>`）。
- 暂不在 macOS 实现层 1 `E2eKeystrokeProbe.cs`（仅 Windows），但层 2 `scripts/bench/keystroke-pipe-bench.mjs` 通过 `--pipe <lim2.sock>` 直接复用。

### 1.4 反目标（Anti-Goals）
- **绝不吞掉系统快捷键**：`Cmd+C/V/X/Z/A/Q/W/Space` 等 `Cmd`/`Ctrl` 组合键在任何状态下必须立即透传（`return false` / `KeyAction::Pass`）。
- **绝不在 AppKit 主线程阻塞 IPC 或模型加载**：输入法主线程只做内存状态查询、候选渲染与投递异步任务；后端拉起、重连与 `LIM2` 收发均在独立 Rust 工作线程执行（保留上屏前的受限 400ms 候选同步等待语义）。
- **绝不因长用户名触发 `ENAMETOOLONG`**：macOS 的 `sockaddr_un.sun_path` 硬限制为 104 字节（含末尾 `\0`），绝不直接假定 `$HOME/Library/Application Support/.../lim2.sock` 一定放得下。
- **绝不要求朋友安装 Rust / Xcode / CMake**：朋友端只运行一个 `install-mac.sh` 脚本即可安装使用。
- **绝不引入禁用诊断标记**：保留 10 条 `Test-DiagMarkers` 子串零命中门禁。

---

## 2. 架构方案对比与选型

| 维度 | 方案 A（已选）：薄 Swift IMK 壳 + Rust 静态库 + 独立 `llm_ime_backend`（UDS `LIM2` + Metal） | 方案 B：单进程一体 `LlmIme.app`（无 IPC） | 方案 C：纯 Rust `objc2` 手写 IMK + 独立后端 |
|---|---|---|---|
| 故障隔离 | **高**：切模型重启或 Metal 异常绝不拖死系统输入法进程 | **低**：切模型或显存异常直接导致输入法崩溃/焦点失联 | 高 |
| 代码复用 | **极高**：100% 复用 `apps/backend-rs`、`apps/web`、纯 `LIM2`、`scripts/bench` | 中：丢弃 `LIM2` 管道协议与管道压测复用 | 高 |
| macOS 原生体验 | **优**：Swift + `InputMethodKit` + `NSPanel` 一等公民支持 | 优 | 中：需大量手写 Objective-C selector 绑定 |
| 开发与排障风险 | **低**：薄 Swift 层约 500 行，无 `.xcodeproj` 脆弱工程 | 中 | 高：缺少官方 `objc2-input-method-kit` |

**选型结论**：采用 **方案 A**。面向朋友日常使用场景，切模型/后端异常不拖垮宿主输入、原生毛玻璃候选窗体验以及最大程度复用已验证的二期 Rust 后端是最关键的权衡。

```mermaid
flowchart LR
    App["macOS 前台应用 (Safari / 微信 / 终端)"] <-->|"IMKTextInput / NSEvent"| Swift["LlmIme.app (薄 Swift IMK 壳 + CandidatePanel)"]
    Swift <-->|"C ABI (LlmImeHandle)"| MacRS["crates/llm-ime-mac (静态库)"]
    MacRS --> FeCore["llm-ime-fe-core (状态机 / 布局 / U/V / 符号)"]
    MacRS <-->|"Unix Domain Socket (LIM2 + postcard)"| Backend["Helpers/llm_ime_backend (apps/backend-rs)"]
    Backend --> BeCore["llm-ime-be-core (拼音 / 混输 / 词库 / KV)"]
    Backend --> Llama["crates/llm-ime-llama (Metal MTL* / CPU)"]
    Backend <-->|"HTTP 127.0.0.1:40001"| Web["apps/web 管理页 (浏览器)"]
```

---

## 3. 仓库与 Workspace 目录规划

在 `feat/macos-arm64` 分支上保持根 `Cargo.toml` 的 `default-members` 仍为 3 个纯算法 crate（`llm-ime-proto`、`llm-ime-fe-core`、`llm-ime-be-core`），新增：

```text
crates/
  llm-ime-mac/                 # 新增：macOS 前端桥接静态库 (staticlib + rlib)
    Cargo.toml
    include/llm_ime_mac.h      # 极简 C ABI 头文件（供 swiftc -import-objc-header 使用）
    src/
      lib.rs                   # 模块导出与 C ABI 入口
      bridge.rs                # LlmImeHandle、事件处理、异步回调队列
      key_map.rs               # macOS NSEvent keyCode -> llm_ime_fe_core::VirtualKey
      uds_client.rs            # 纯 Rust Unix Domain Socket LIM2 客户端（Linux 可单测）
      launcher.rs              # 后端探测、按需拉起、指数退避重连与退出清理
    tests/
      uds_client_test.rs       # Linux 直接运行的 UDS LIM2 双向测试（含取消/断连）
      key_map_test.rs          # 按键映射与 Cmd/Ctrl 透传单测

apps/
  ime-mac/                     # 新增：薄 Swift InputMethodKit 外壳（纯 swiftc 编译，无 .xcodeproj）
    Info.plist                 # LSBackgroundOnly=1、InputMethodConnectionName、TIS 注册元信息
    README-MAC.md              # 朋友端安装、启用、模型导入与排障指南
    Resources/
      start-backend.sh         # 后台拉起 Helpers/llm_ime_backend（供 restart 与前端共用）
    Sources/
      main.swift               # IMKServer 启动、NSApplicationDelegate
      RustBridge.swift         # 封装 LlmImeHandle 与 C 回调 -> DispatchQueue.main.async
      LlmImeController.swift   # IMKInputController：handle(event:client:)、menu()、焦点/会话管理
      CandidatePanel.swift     # borderless + nonactivatingPanel NSPanel + NSVisualEffectView

scripts/mac/                   # 新增：macOS 构建、打包与安装脚本（POSIX sh / bash）
  build-llama-mac.sh           # 构建 arm64 Metal llama.cpp 至 .tools/llama-cpp-metal-build
  build-mac-app.sh             # 编译 Rust + Swift、组装 LlmIme.app、otool -L 检查、ad-hoc 签名、可选 --model 生成 .dmg
  install-mac.sh               # 朋友端一键安装到 ~/Library/Input Methods/ 并注册输入源
  uninstall-mac.sh             # 停止进程、注销并移除 LlmIme.app（保留用户词库或可选 --purge）

.github/workflows/
  macos-arm64-ci.yml           # 新增：macos-15 Apple Silicon CI 编译 + 产出 LlmIme-arm64.zip
```

**跨平台复用边界**：
- `crates/llm-ime-proto`：新增跨平台 `resolve_lim2_socket_path`（仅 `#[cfg(unix)]` 导出或纯函数以便 Linux/Windows 均可单测）与 `default_macos_data_dir`。
- `crates/llm-ime-be-core`：`DeviceBackend` 新增 `Metal`（`"metal"`）变体。
- `crates/llm-ime-llama`：扩展 `device.rs` 支持 `MTL*` 设备识别与 Metal 选择逻辑，扩展 `build.rs` 支持 `.tools/llama-cpp-metal-build` 与 `@loader_path`。
- `apps/backend-rs`：新增 `src/pipe/unix_server.rs`（`#[cfg(unix)]`），适配 `startup.rs` 的 macOS 路径、`kill(pid, 0)` 等待、`setsid()` 重启以及双模型目录扫描。
- `apps/web`、`apps/server/assets`、`apps/ime/**`、`apps/backend-cpp/**`：**零修改**。

---

## 4. Metal 推理后端与设备管理器

### 4.1 固定提交 `1579b025` 核对事实
经检查 `ggml/src/ggml-metal/ggml-metal.cpp`（commit `1579b02545274244eb159d204218d8dfab37baf0`）：
- 注册设备名前缀：`#define GGML_METAL_NAME "MTL"`（实际设备名形如 `MTL0`）。
- `ggml_backend_metal_device_get_type()` 固定返回 `GGML_BACKEND_DEVICE_TYPE_GPU`（枚举值 `1`），即使在 Apple Silicon 统一内存架构上也不返回 `IGPU(2)`。

### 4.2 设备映射与选择优先级
在 `crates/llm-ime-be-core/src/engine.rs` 中：
```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum DeviceBackend {
    #[default]
    Cpu,
    Vulkan,
    Cuda,
    Metal,
}
```
在 `crates/llm-ime-llama/src/device.rs` 中新增 `is_metal_gpu(e: &BackendDeviceEntry) -> bool { e.dev_type == GGML_DEV_TYPE_GPU && e.name.starts_with("MTL") }`，并按平台条件（`cfg!(target_os = "macos")` 或通过显式 `PlatformTarget` 参数以便 Linux 全覆盖单测）执行：

| 用户偏好 (`DevicePreference`) | macOS Apple Silicon 选择逻辑 | `DeviceInfo` 报告 | `n_gpu_layers` |
|---|---|---|---|
| `Auto` | `Metal(MTL*)` → `Cpu(0)` | `kind: "igpu"`, `backend: "metal"`, `available: true` | `999` / `0` |
| `IGpu` | `Metal(MTL*)` → `Cpu(0)` | `kind: "igpu"`, `backend: "metal"`, `available: true`（无则回退 CPU） | `999` / `0` |
| `Cpu` | `Cpu(0)` | `kind: "cpu"`, `backend: "cpu"`, `available: true` | `0` |
| `DGpu` | 回退 `Cpu(0)` | `kind: "dgpu"`, `available: false`, `note: "Apple Silicon 使用统一内存 Metal GPU，请选择自动或核显"` | `0` |
| `Npu` | 回退 `Cpu(0)` | `kind: "npu"`, `available: false`, `note: "暂不支持 NPU/ANE 推理"` | `0` |

> **与 `apps/web` 的兼容性**：`apps/web/src/routes/admin-page.tsx` 通过 `deviceOptionVisible()` 自动隐藏 `available: false` 的选项，只展示 `自动`、`核显 iGPU · Apple M*（metal）` 与 `CPU`，因此无需改动前端代码即可准确呈现。

### 4.3 `llama.cpp` macOS CMake 构建与链接
`scripts/mac/build-llama-mac.sh` 检出固定提交 `1579b02545274244eb159d204218d8dfab37baf0` 至 `.tools/llama-cpp-master`，在 `.tools/llama-cpp-metal-build` 执行：
```bash
cmake -S .tools/llama-cpp-master -B .tools/llama-cpp-metal-build \
  -DCMAKE_BUILD_TYPE=Release \
  -DCMAKE_OSX_ARCHITECTURES=arm64 \
  -DCMAKE_OSX_DEPLOYMENT_TARGET=14.0 \
  -DCMAKE_INSTALL_RPATH="@loader_path" \
  -DCMAKE_BUILD_WITH_INSTALL_RPATH=ON \
  -DGGML_BACKEND_DL=ON \
  -DGGML_METAL=ON \
  -DGGML_METAL_EMBED_LIBRARY=ON \
  -DGGML_BLAS=ON \
  -DGGML_ACCELERATE=ON \
  -DGGML_OPENMP=OFF \
  -DGGML_NATIVE=OFF \
  -DGGML_VULKAN=OFF \
  -DGGML_CUDA=OFF \
  -DGGML_OPENVINO=OFF \
  -DLLAMA_BUILD_TESTS=OFF \
  -DLLAMA_BUILD_EXAMPLES=OFF \
  -DLLAMA_BUILD_SERVER=OFF
cmake --build .tools/llama-cpp-metal-build --config Release -j "$(sysctl -n hw.ncpu)"
```
- **内嵌 shader 优势**：`GGML_METAL_EMBED_LIBRARY=ON` 将 Metal kernel 直接编入 `libggml-metal.dylib` 的 `__DATA,__ggml_metallib` 段，彻底免除外部 `default.metallib` / `kernels/` 路径解析问题，且构建机只需 Xcode Command Line Tools（不需要完整 Xcode）。
- **`build.rs` 扩展**：在 `CANDIDATE_BUILD_DIRS` 头部（或 `#[cfg(target_os = "macos")]` 优先）加入 `".tools/llama-cpp-metal-build"`，在 `LIB_SUBDIRS` 加入 `"src"`、`"ggml/src"`、`"bin"`（兼容 Ninja/Make 单配置布局）。打包时将 `libllama.dylib`、`libggml.dylib`、`libggml-base.dylib`、`libggml-cpu*.dylib` 与 `libggml-metal.dylib` 统一置于 `LlmIme.app/Contents/Helpers/`，并以 `install_name_tool` 校验所有依赖指向 `@loader_path` 或系统 `/System/Library/Frameworks`。

---

## 5. macOS 后端守护进程、Unix Domain Socket 安全与生命周期

### 5.1 104 字节 `sun_path` 防护（前后端共用函数）
在 `crates/llm-ime-proto` 新增确定性路径解析函数 `resolve_unix_socket_path(data_dir: &Path, uid: u32, env_override: Option<&str>) -> PathBuf`：
1. 若 `LLM_IME_PIPE`（环境变量）非空：直接采用（作为绝对路径，允许测试覆盖）。
2. 默认首选：`data_dir/runtime/lim2.sock`（通常为 `$HOME/Library/Application Support/llm-ime/runtime/lim2.sock`）。
3. 若首选路径 UTF-8 字节长度 **`> 100`**（为 macOS `sun_path[104]` 与末尾 `\0` 预留安全余量）：自动回退至 `/tmp/llm-ime-<uid>/lim2.sock`。
4. 回退目录 `/tmp/llm-ime-<uid>` 创建与使用前必须校验：不是符号链接（`lstat` / `O_NOFOLLOW`）、属主 `uid == geteuid()`、权限严格 `0o700`（否则拒绝启动并返回错误，防多用户目录劫持）。

### 5.2 Unix Domain Socket 服务端（`apps/backend-rs/src/pipe/unix_server.rs`）
完全复用 `pipe/server.rs` 的 `serve_lim2_connection_with_trust_fn`：
1. **单实例独占锁**：在 `bind` 前先打开同目录 `lim2.lock`（`0o600`）并执行非阻塞排他锁 `flock(fd, LOCK_EX | LOCK_NB)`。
   - 若返回 `EWOULDBLOCK`：说明已有健康实例持有该锁，立即以非零错误退出，绝不删掉对方正在监听的 `lim2.sock`（等价 Windows `first_pipe_instance(true)`）。
   - 拿到锁后：才允许 `remove_file` 清理上次异常退出遗留的陈旧 `lim2.sock`，随后 `bind` 并 `chmod 0o600`。
   - 整个监听生命周期内持有 `lim2.lock` 的文件句柄，进程退出（包括崩溃/SIGKILL）时内核自动释放锁。
2. **对端身份校验（`ClientTrust`）**：
   - 接入每个连接后、首次读取前或首帧读取后，通过 `LOCAL_PEERCRED`（macOS `xucred.cr_uid`）/ `SO_PEERCRED`（Linux `ucred.uid`）读取对端有效 UID。
   - 若 `peer_uid != geteuid()`：**立即断开连接**（不处理任何请求）。
   - 若 `peer_uid == geteuid()`：授予 `ClientTrust::MediumOrHigher`（macOS 输入法与后端同属当前登录用户，无 AppContainer 低完整性层级概念）。
3. **就绪顺序**：严格在 `lim2.sock` 完成 `listen()` 后才调用 `write_discovery_atomic` 发布 `runtime/server.json`。

### 5.3 `startup.rs` macOS 适配
- **数据目录 `data_dir`**：`LLM_IME_DATA_DIR` > `$HOME/Library/Application Support/llm-ime` > `data`。
- **用户词库**：`LLM_IME_DYNAMIC_WORDS_PATH` > `data_dir/user-words.json`（与 Windows 一致）。
- **Bundle 资源定位**：若 `current_exe()` 位于 `<App>/Contents/Helpers/llm_ime_backend`，自动解析：
  - `assets_dir` = `argv[2]` > `LLM_IME_ASSETS` > `LLM_IME_ASSETS_DIR` > `../Resources/assets`
  - `web_dist` = `LLM_IME_WEB_DIST` > `../Resources/web`
- **双模型目录策略（避免增删模型破坏 `.app` 签名）**：
  - 支持扫描两个目录：**用户可写目录** `~/Library/Application Support/llm-ime/models/`（优先）和 **包内只读目录** `Contents/Resources/model/`。
  - `GET /api/models` 合并两处 `.gguf` 列表并按文件名去重（用户目录优先）；`LLM_IME_MODEL` / `LLM_IME_MODEL_PATH` / `argv[1]` 仍保持最高优先级；`LLM_IME_MODEL_DIR` 显式指定时以它为准。
  - 为避免 `post_settings` / `post_backend_restart` 只在单一 `catalog.dir` 拼接路径导致切模失效，统一通过辅助解析函数 `resolve_model_in_dirs(id, &[user_dir, bundled_dir])`（或在 `ModelCatalogEntry` 上添加 `#[serde(skip)] pub resolved_path: Option<PathBuf>`，保持对外 JSON schema 与 `apps/web` 完全一致）供 `startup.rs`、`resolve_next_model` 与 `routes_admin.rs` 共用。
- **交接与重启**：
  - `wait_for_previous_pid`（`#[cfg(unix)]`）：读取并立即移除 `LLM_IME_WAIT_PID`，用 `kill(pid, 0)` 每 50ms 轮询至多 20s，直至返回 `ESRCH`。
  - `spawn_macos_restart`：通过 `Command::new("/bin/sh").arg(&cfg.script)` 搭配 `pre_exec(|| { libc::setsid(); Ok(()) })`、空 stdio（`Stdio::null()`），传入 `LLM_IME_WAIT_PID=<pid>`、`LLM_IME_DATA_DIR`、`LLM_IME_PIPE`，确保父进程退出后新后端独立存活。
  - `LLM_IME_PRECOMPILE=1`：完成 `commit("你好", learn=false)` + `candidates("nihao")` 预热并按顺序释放 `core` 与 `backend_guard` 后以 `0` 退出。
- **发现文件 `runtime/server.json`**：沿用现有结构，包含 `url`、`host`、`port`、`pid`、`instanceId`、`startedAt`。

---

## 6. `LlmIme.app` 前端、C-ABI 桥接与交互细节

### 6.1 Bundle 与数据目录布局
```text
~/Library/Input Methods/LlmIme.app/
  Contents/
    Info.plist
    MacOS/
      LlmIme                     # 薄 Swift IMK 可执行文件（静态链接 libllm_ime_mac.a）
    Helpers/
      llm_ime_backend            # Rust 后端守护进程（arm64）
      libllama.dylib
      libggml.dylib
      libggml-base.dylib
      libggml-cpu*.dylib
      libggml-metal.dylib        # 内嵌 Metal shader
    Resources/
      start-backend.sh           # 启动脚本
      assets/                    # 词典、字表、繁简映射（复用 apps/server/assets）
      web/                       # 管理前端构建产物（复用 apps/web/dist）
      model/                     # 可选内置默认 .gguf 模型与 model-default.txt
      LlmIme.icns                # 输入法图标

~/Library/Application Support/llm-ime/
  settings.json                  # 前后端设置（与 Windows 同 schema）
  user-words.json                # 用户词库 v2
  models/                        # 用户自行拖入的 .gguf 模型目录（不破坏 .app 签名）
  runtime/
    server.json                  # 后端发现文件
    backend-launch.txt           # 既有行格式：第 0 行=script、第 1 行=cwd、第 4 行=Unix socket 路径（对齐 state.rs::read_launch_config）
    lim2.lock                    # 单实例文件锁
    lim2.sock                    # 若路径字节数 <= 100 则位于此；否则位于 /tmp/llm-ime-<uid>/lim2.sock
    backend.log                  # 后端标准输出/错误日志（供排障，限大小或轮转）
```

### 6.2 `crates/llm-ime-mac` C ABI 与线程模型
- 对外仅暴露不透明指针 `*mut LlmImeHandle` 与纯 C 函数（定义在 `include/llm_ime_mac.h`）：
  - `llm_ime_create(callbacks: LlmImeCallbacks) -> *mut LlmImeHandle` / `llm_ime_destroy(handle)`
  - `llm_ime_activate_session(handle, session_id_utf8)` / `llm_ime_deactivate_session(handle, session_id_utf8)`
  - `llm_ime_handle_key(handle, key_code: u16, flags: u64, chars_utf8: *const c_char, is_key_up: bool) -> u8`（返回位掩码：`HANDLED`、`COMMIT`、`UPDATE_PREEDIT`、`UPDATE_CANDIDATES`、`MODE_CHANGED`）
  - `llm_ime_commit_candidate(handle, index: usize)` / `llm_ime_turn_page(handle, delta: i32)`
  - `llm_ime_get_state_json(handle) -> *mut c_char` + `llm_ime_string_free(ptr)`（返回当前 `preedit`、候选列表、高亮索引、页码、中英/标点模式、后端连接状态）
  - `llm_ime_toggle_mode(handle)` / `llm_ime_toggle_punct(handle)` / `llm_ime_get_admin_url(handle)` / `llm_ime_restart_backend(handle)`
- **线程边界**：
  - Swift 主线程（`DispatchQueue.main`）只调用上述同步函数读写内存状态，绝不直接做 socket IO。
  - Rust 内部维护一条后台工作线程（`uds_client.rs` + `launcher.rs`）：负责连接 `lim2.sock`、维护单调 `generation` 与带内 `CancelGeneration`、接收 `ServerPush::SettingsChanged`、按指数退避重连（`100ms → 200ms → 500ms → 1s → 2s`），以及在未连接且无存活后端时按需拉起 `Helpers/llm_ime_backend`（带启动冷却防风暴）。**首次安装无模型保护**：拉起前 `launcher.rs` 先探测 `~/Library/Application Support/llm-ime/models/`、`Contents/Resources/model/` 及 `LLM_IME_MODEL*` 是否存在 `.gguf` 文件；若均不存在，则**停止自动重试拉起**，菜单栏状态显示 `未找到模型文件（请拖入 .gguf 后重试）` 并保持「打开模型目录」可用，避免后端因无模型反复崩溃重启。
  - 后台收到新候选或状态变化时通过 `callbacks.on_state_changed(ctx)` 通知 Swift，Swift 内统一 `DispatchQueue.main.async` 刷新 `CandidatePanel` 与状态栏图标。
  - 保留 `llm_ime_fe_core::wait_for_candidate_refresh` 的 `400ms` 语义，避免快打按空格/标点时上屏旧候选。

### 6.3 按键映射与快捷键保护
- **`key_map.rs`**：将 macOS 虚拟键码（Carbon `kVK_*`）完整映射至 `llm_ime_fe_core::VirtualKey`（字母 `A–Z`、数字 `0–9`、退格 `51 -> VK_BACK`、回车 `36/76 -> VK_RETURN`、ESC `53 -> VK_ESCAPE`、空格 `49 -> VK_SPACE`、翻页 `116/121 -> VK_PRIOR/VK_NEXT`、标点 `- = [ ] , . '` 与 Shift）。
- **修饰键安全**：检测到 `NSEvent.ModifierFlags.command` 或 `.control` 按下时，一律返回 `Pass` 透传（不进入拼音、不吞快捷键）。
- **中英文切换**：监听 `flagsChanged` 事件，通过 `llm_ime_fe_core::track_shift_combo` 判断左右 Shift 单击（且无其他键组合），在中文/英文模式间切换并同步更新状态。
- **应用级会话隔离**：`activateServer(_ sender:)` 取 `client.bundleIdentifier()`（为空时回退 `"default"`）作为 `session_id`，确保在 Safari、微信、终端之间切换时上下文互不污染。
- **焦点切换清理**：`deactivateServer(_ sender:)` 与 `commitComposition(_ sender:)` 清理未上屏预编辑并隐藏候选窗，防止残留候选浮窗挂在屏幕上。
- **密码框安全**：macOS 系统在 `EnableSecureEventInput` 下会自动屏蔽第三方输入法或仅允许英文，不主动介入。

### 6.4 候选窗与菜单栏（`apps/ime-mac`）
- **`CandidatePanel.swift`**：
  - `NSPanel`（`.borderless` + `.nonactivatingPanel`，`level = .popUpMenu`，`collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary]`）。
  - 背景采用 `NSVisualEffectView`（`.popover` 材质，自动跟随系统浅色/深色外观）。
  - 通过 `IMKTextInput.attributes(forCharacterIndex:lineHeightRectangle:)` 获取光标屏幕矩形（注意 AppKit 左下角原点坐标），结合光标所在 `NSScreen.visibleFrame` 做右侧/底部翻转与防越界贴靠，多屏及 Retina 缩放下位置稳定。
  - 复用 `llm-ime-fe-core::candidate_layout` 计算水平/垂直布局（默认跟随 `settings.candidate_layout`），支持鼠标点击选词、滚轮翻页和页码提示。
- **菜单栏菜单（`IMKInputController.menu()`）**：
  - 切换中文 / 英文
  - 切换全角 / 半角标点
  - 打开管理设置页（读取 `runtime/server.json` 的 `url` 调用 `NSWorkspace.shared.open`）
  - 打开用户模型目录（`~/Library/Application Support/llm-ime/models`）
  - 重启推理后端（`POST /api/backend/restart`）
  - 状态行（当前设备如 `Apple M3 · Metal` 或 `后端启动中…` + 版本号）

---

## 7. 构建、CI 与无证书分发给朋友

### 7.1 构建脚本（`scripts/mac/`）
- **`build-llama-mac.sh`**：构建固定提交 `1579b025` 的 arm64 Metal `llama.cpp` 动态库（内嵌 shader）。
- **`build-mac-app.sh [--model <path.gguf>] [--dmg]`**：
  1. 构建 `apps/web`（复用既有 `pnpm --filter @llm-ime/web build`）或校验 `apps/web/dist`。
  2. 执行 `cargo build --release --target aarch64-apple-darwin -p llm-ime-mac -p llm-ime-backend`。
  3. 对 `llm_ime_backend` 与 `libllm_ime_mac.a` 执行 **10 条 `Test-DiagMarkers` 禁用子串扫描**，命中立即失败退出。
  4. 调用 `swiftc -O -target arm64-apple-macosx14.0 -import-objc-header crates/llm-ime-mac/include/llm_ime_mac.h` 链接 `libllm_ime_mac.a` 与 `Cocoa`/`InputMethodKit`/`Carbon` 生成 `LlmIme`。
  5. 组装 `LlmIme.app` 并执行 `otool -L` 校验：所有非系统动态库必须为 `@loader_path/` 相对路径且无 Homebrew 绝对路径泄露。
  6. 执行本地 ad-hoc 签名：`codesign --force --deep --sign - LlmIme.app`。
  7. 若传 `--model <path.gguf>`，将模型拷入 `LlmIme.app/Contents/Resources/model/` 并写入 `model-default.txt`；若传 `--dmg`，通过 `hdiutil` 封装 `LlmIme-arm64.dmg`。

### 7.2 朋友端安装流程（`scripts/mac/install-mac.sh`）
无付费开发者证书时的零门槛安装步骤：
1. 校验 `uname -m == arm64` 且 `sw_vers -productVersion >= 14.0`。
2. 终止运行中的旧 `LlmIme` 与 `llm_ime_backend` 进程。
3. 拷贝 `LlmIme.app` 至 `~/Library/Input Methods/LlmIme.app`。
4. 递归清除 Gatekeeper 隔离标记：`xattr -dr com.apple.quarantine "$HOME/Library/Input Methods/LlmIme.app"`。
5. 本机重新执行 ad-hoc 签名：`codesign --force --deep --sign - "$HOME/Library/Input Methods/LlmIme.app"`。
6. 创建 `~/Library/Application Support/llm-ime/{models,runtime}`，写入 `runtime/backend-launch.txt`（指向 `Contents/Resources/start-backend.sh`）。
7. 注册输入源（调用小工具或内联 Swift `TISRegisterInputSource`）并打印中文启用步骤：打开 **系统设置 → 键盘 → 输入法 → 编辑 → `+` → 简体中文 → LLM-IME**（如系统未立即列出，提示注销重登一次即可）。
8. **`uninstall-mac.sh`**：停止进程、移除 `~/Library/Input Methods/LlmIme.app` 与临时 socket（默认保留 `user-words.json` 与 `models/`，传 `--purge` 一并清理）。

### 7.3 GitHub Actions CI（`.github/workflows/macos-arm64-ci.yml`）
- 在 `macos-15`（GitHub 托管免费 Apple Silicon runner）上触发（`feat/macos-arm64` 分支或手动 `workflow_dispatch`）：
  1. 缓存 `.tools/llama-cpp-metal-build` 与 Rust target。
  2. 执行 `scripts/mac/build-llama-mac.sh` + `scripts/mac/build-mac-app.sh`。
  3. 运行 `cargo test -p llm-ime-mac -p llm-ime-llama --no-default-features` 及 `cargo test -p llm-ime-backend --no-default-features`。
  4. 上传 Artifact `LlmIme-arm64.zip`（内含 `LlmIme.app`、`install-mac.sh`、`uninstall-mac.sh`、`README-MAC.md`），可直接发给朋友下载安装。

---

## 8. 验证策略与评测复用

1. **云端 Linux 侧即时可验证**：
   - `cargo test --workspace --exclude llm-ime-llama --exclude llm-ime-backend`（含新增 `llm-ime-mac` 的 `key_map_test`、`uds_client_test` 及 `llm-ime-proto` 的 `sun_path` 104 字节回退单测）。
   - `cargo test -p llm-ime-llama --no-default-features`（验证 Metal `MTL*` 映射与 `Auto`/`IGpu`/`DGpu`/`Npu`/`Cpu` 设备选择矩阵）。
   - `cargo test -p llm-ime-backend --no-default-features`（验证 Unix `flock` 单实例锁、陈旧 socket 清理与同用户校验）。
   - 保持 Windows 3 架构 `cargo clippy -p llm-ime-win -p llm-ime-dll --lib --tests --target {x86_64,i686,aarch64}-pc-windows-msvc -- -D warnings` 全绿。
   - 0 命中 `Test-DiagMarkers` 扫描与 `git diff --exit-code -- apps/ime apps/backend-cpp`。
2. **GitHub Actions `macos-15` CI 验证**：
   - 完整 `arm64` Metal 编译、Swift `InputMethodKit` 编译、`otool -L` `@loader_path` 自检、ad-hoc `codesign --verify --deep --strict`、打包 `LlmIme-arm64.zip`。
3. **朋友 Apple Silicon Mac 实机冒烟清单**：
   - 执行 `install-mac.sh` 后在系统设置中添加 LLM-IME。
   - 在备忘录/Safari/终端打字：全拼、简拼、双拼、模糊音、`Cmd+C/V/Space` 快捷键透传、左右 Shift 切中英、点击/滚轮选词。
   - 打开管理设置页确认显示 `Apple M*（metal）`，验证切模型/重启后端期间输入法进程不崩、不丢焦点。
   - 复用二期基准脚本：
     ```bash
     node scripts/bench/keystroke-pipe-bench.mjs \
       --pipe "$HOME/Library/Application Support/llm-ime/runtime/lim2.sock" \
       --protocol lim2 --scenario burst-70ms
     ```

---

## 9. 已默认拍板的细节（供评审时核对）

以下细节为减少来回沟通由我们暂定默认方案，若你有不同偏好可随时调整：
1. **最低系统版本**：`macOS 14.0 Sonoma`（覆盖当前绝大多数 Apple Silicon Mac 且 Swift/Metal API 干净）。
2. **签名与分发**：GitHub Actions `macos-15` 产包 + 本机 `install-mac.sh` ad-hoc 重签与去隔离属性（无需付费 Apple Developer 证书）。
3. **模型分发策略**：CI 默认产包**不内置**大体积 `.gguf`（保持 zip 轻巧），支持通过 `install-mac.sh` 引导或直接将 `.gguf` 拖入 `~/Library/Application Support/llm-ime/models/`；同时 `build-mac-app.sh --model <gguf>` 支持你本地一键打入单个模型发给朋友。
4. **中英文切换**：默认沿用与 Windows 一致的「单击左右 Shift」切换；系统 `Caps Lock` 保持 macOS 原生行为，避免冲突。
5. **设置界面**：直接复用 `apps/web` 管理页（从输入法菜单栏「打开设置」呼出），不另建原生设置窗口。
6. **日志策略**：后端日志默认写入 `~/Library/Application Support/llm-ime/runtime/backend.log`（启动时若超过 5 MB 自动轮转保留一份 `.prev`）。
7. **无模型首装行为（Builder Check 已闭环）**：不在 `BackendCore` 新增无模型降级模式；由前端 `launcher.rs` 启动前探测 `.gguf`，无模型时不反复拉起后端，直接提示并在菜单栏保留「打开模型目录」入口（放入 `.gguf` 后点击「重启后端」或再次切回输入法即可自动拉起）。
8. **`backend-launch.txt` 与双目录解析（Builder Check 已闭环）**：`install-mac.sh` 严格按现有 `state.rs::read_launch_config` 行格式写入（第 0 行=script、第 1 行=cwd、第 4 行=socket 路径）；双模型目录通过共享解析函数 / `#[serde(skip)] resolved_path` 解决，保持对外 JSON schema 零破坏。
