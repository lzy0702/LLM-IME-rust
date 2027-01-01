# LLM IME 原生 Windows 前端：架构与实施路线图

> **状态更新（2026-12-31）**：M0–M8 TSF 架构已用 Rust 完整重写至 `apps/ime-rs` + `crates/llm-ime-{fe-core,win}`，并切流为纯 `LIM2` 二进制协议（含 Electron/Chromium 候选框焦点跟随修复与 `DllMain` 非导出转发）。`apps/ime` 保留作为 C++ 对照基线；设计详见 [2026-12-31-rust-rewrite-design.md](superpowers/specs/2026-12-31-rust-rewrite-design.md)。

> 阶段：M0–M8 前端功能与发布工程完成。发布与实机验收见 [ime-compatibility.md](ime-compatibility.md) 和 [ime-verification.md](ime-verification.md)。
>
> 安全边界：自动化验证不安装或启用输入法，不改当前用户的键盘布局，不做真实打字/GUI 自动化。只有用户显式执行安装命令后才会改变系统；Windows 设置中的列表识别与各应用真实打字仍需测试账户或 VM 验证。

## 1. 决策摘要

| 项目 | 决策 |
| --- | --- |
| 前端形态 | 原生 x64 TSF text service DLL，加载在每个应用程序进程内；不实现旧 IMM32 `.ime` |
| 算法服务 | 复用 C++ 后端（`apps/backend-cpp`），直接使用 `\\.\pipe\llm_ime` 行分隔 JSON |
| 热路径 | 按键回调只更新本地状态并入队；专用 worker 做 IPC，UI 线程按请求代次接收结果 |
| 文档写入 | 所有 composition、preedit、commit、caret 更新都放在 `ITfEditSession` 中 |
| 候选 UI | Direct2D + DirectWrite + Win32 owned popup；后续增加 TSF UILess 候选接口，不采用 WinUI |
| 配置 UI | `ITfFnConfigure::Show` 从 Windows 输入法选项打开现有 Web `/admin`；动态读取 `server.json` |
| 设置数据 | 后端仍是权威来源；候选/简繁算法设置由后端消费，页数/翻页键/字号由前端读取并缓存 |
| 构建 | CMake + Visual Studio 2022 v143 + MSBuild，x64，MSVC 静态运行库，仅 Windows SDK 依赖 |
| 安装 | 管理员注册 COM/TSF，`InstallLayoutOrTip` 仅为当前用户添加输入法；不改 `Keyboard Layout\Preload` |
| 首期兼容范围 | 先验证 Win32 桌面进程；UWP/AppContainer、搜索集成、触控键盘和辅助功能列为后续专项 |

## 2. 验证口径

“源码证实”与“实机证实”必须分开：本阶段可以从源码确定调用关系并验证编译、COM 类厂和隔离 IPC；
输入法列表、Windows 设置选项按钮、各应用真实打字，只能在后续由用户在测试账户或虚拟机中显式安装后确认。
微软公开文档用于校正 TSF 接口用法：[IME requirements](https://learn.microsoft.com/en-us/windows/apps/develop/input/input-method-editor-requirements)、
[RegisterProfile](https://learn.microsoft.com/en-us/windows/win32/api/msctf/nf-msctf-itfinputprocessorprofilemgr-registerprofile)、
[ITfFnConfigure](https://learn.microsoft.com/en-us/windows/win32/api/ctffunc/nn-ctffunc-itffnconfigure)、
[UILess mode](https://learn.microsoft.com/en-us/windows/win32/tsf/uiless-mode-overview)、
[compositions](https://learn.microsoft.com/en-us/windows/win32/tsf/compositions)、
[InstallLayoutOrTip](https://learn.microsoft.com/en-us/windows/win32/tsf/installlayoutortip)。

## 3. 自研前端总体设计

### 3.1 组件和线程模型

```text
每个应用进程 ─────────────────────────────────────
  LlmIme.dll
    TextService（STA/UI 线程）
      InputController：键盘状态、English/Chinese、按键去重
      CompositionController：edit sessions、preedit、commit、caret
      CandidateModel：完整候选、分页、高亮、请求代次
      CandidateWindow：Direct2D/DirectWrite owned popup
      CandidateUIElement：后续 UILess 适配
      SettingsController：低频 HTTP 设置快照、Web admin 入口
    BackendWorker（每个 TextService 实例一个）
      PipeClient：短连接、超时、UTF-8、代次丢弃
                  │
                  ▼
每用户 C++ 后端 llm_ime_backend.exe ──────────────
  \\.\pipe\llm_ime → 会话管理 → 候选/整句管线 → llama.cpp
  HTTP /api/settings + /admin + runtime/server.json
```

规则：

- DLL 被注入不可信程度不同的宿主进程，不在 `DllMain` 里初始化 COM、D2D、worker、管道或窗口。
- `OnTestKey*`/`OnKey*` 不做磁盘、HTTP、命名管道或模型等待。本地可立即判定的导航键同步更新，候选请求入队。
- 当前管道没有 server-push 和取消请求。worker 以短连接发一行、读一行；断线/超时只结束本次请求，旧响应由 `sessionId + generation + rawKeys` 三重校验丢弃。
- 新键不必等待旧模型计算结束；每实例单 worker 保证请求顺序，UI 只接受最新代次。后续若实测排队延迟明显，可关闭旧连接并重建，协议仍不变。
- 后端不可用时保留原始按键或提交 raw preedit，不吞键、不弹模态错误框；候选区显示一次简短离线状态并限频记录日志。

### 3.2 COM 接口分层

| 接口 | 用途 | 阶段 |
| --- | --- | --- |
| `ITfTextInputProcessor` / `Ex` | 激活、保存 thread manager/client id、识别 immersive | M0 基础；M2 完整清理 |
| `ITfKeyEventSink` | 测试/处理 key down/up 与 preserved key | M0 不吞键 stub；M2 实现 |
| `ITfCompositionSink` | 应用终止 composition 时同步状态 | M0 stub；M2 实现 |
| `ITfThreadMgrEventSink` / `ITfThreadFocusSink` | 文档/线程焦点切换、取消与 warmup | M2 |
| `ITfTextLayoutSink` | caret/layout 改变后重定位 | M3 |
| `ITfEditSession` | 安全更新文档 | M2 |
| `ITfDisplayAttributeProvider` | inline preedit 下划线等样式 | M2 |
| `ITfCompartmentEventSink` | open/close、conversion mode、禁用上下文 | M2 |
| `ITfFunctionProvider` + `ITfFnConfigure` | 系统配置入口 | M0 基础；M6 实机验证 |
| `ITfLangBarItemButton` | 中英、全半角和菜单 | M6 |
| `ITfUIElement` / `ITfCandidateListUIElement*` | 宿主接管候选绘制 | M7 |
| `ITfFnGetPreferredTouchKeyboardLayout` | 中文触控优化布局 | M7 |
| `ITfFnSearchCandidateProvider` / integratable candidate UI | Windows 搜索集成 | M8，可选 |

只有真正实现对应能力时才注册相关 category。M2 注册 TIP/keyboard 与 display-attribute provider/property；M6 增加 systray support，M7 增加已实现的 UIELEMENTENABLED。仍不声明 secure mode、immersive 或尚未实现的 conversion-mode 能力。

### 3.3 输入状态机与按键约定

最小状态：`Disabled / Empty / Composing / Committing`。另有独立的 `asciiMode` 和请求代次，不把“等待网络”做成阻塞状态。

- `Empty + 可输入字母`：创建/复用会话，追加 raw keys，开始 composition，发候选请求。
- `Composing + 字母/退格`：立即更新 raw keys 和 preedit，增加 generation，发新请求。
- `Composing + 数字/Space/Enter`：Space/数字选当前候选；Enter 无候选时提交 raw keys。无候选时的 Space 行为在真实可用性测试中固定，默认提交 raw keys 后输入空格；候选请求在途时 Space/数字/标点键都先等待结果刷新（≤400ms），在线超时记录延迟选择键（候选到达时按当时 PreviewKey 语义补做，陈旧键丢弃），仅 offline、Enter 或空状态回退 raw keys 提交。
- `Esc`：取消 composition、清候选，不重置整个模型会话。
- `Shift`：切换中英文；有 composition 时先按约定提交或取消，默认提交 raw keys。`Ctrl/Alt/Win` 组合不拦截。
- `PageUp/PageDown`、可配置的 `,/.`、`-/=`、`[/]`：只操作本地 CandidateModel；第一页的标点冲突规则沿用当前管理页语义。
- 标点键不进入候选：`，。？！；：、`等按当前标点风格直接上屏（全角/半角/自动，见 [punctuation.md](punctuation.md)），数字键只用于选候选；半角与自动模式下由前端直接提交 ASCII 标点，数字后的 `.` 是半角小数点。
- 焦点丢失、文档切换、profile 停用：结束/取消 composition，隐藏窗口；是否保留会话历史与当前 Lua 一致，保留会话但不在错误文档继续输入。

`OnTestKey` 与 `OnKey` 必须幂等；用物理键序列和 pending eaten 结果去重，不在 test 阶段重复发送候选请求。后续还要覆盖 `VK_PACKET`、长按自动重复、IME open/close compartment 和 `GUID_COMPARTMENT_KEYBOARD_DISABLED/EMPTYCONTEXT`。

### 3.4 Composition 与提交协议

- preedit 通过 inline composition 显示 raw pinyin；`CandidateWindowContent` 可保留该数据，但候选窗不再测量或绘制独立拼音行。
- 候选完整覆盖输入时，最终上屏调用 `commit {sessionId,text,new:true,update:true}`，再结束 composition。
- `consumedkeys < keys.length` 表示部分覆盖：提交已选中文前缀并结束旧 composition，发送 `commit {text:prefix,new:false,update:true}`；在同一 read/write edit session 中以剩余 keys 开始新 composition，再请求候选。最终完成时用 `new:true`。这与当前 Lua 的 partial-prefix 学习语义一致。
- `consumedkeys` 对当前允许的 ASCII 拼音/隔音符输入按字节计数，前端必须验证 `1 <= consumedkeys <= keys.size()`，拒绝越界数据。
- `reset` 只用于用户明确重置会话或后端会话失效后的恢复，不能在普通 Esc/切焦点时误清模型上下文。
- Node 管道目前没有鉴权字段，共享密钥只保护 HTTP；命名管道 ACL、同一用户多实例和低权限/AppContainer 访问在 M7 专项核查。

### 3.5 候选模型与翻页

一次响应保存完整有序数组 `{word, consumedkeys}`，翻页不重新请求模型。状态包括：`rawKeys`、`candidates`、`pageSize`、`pageStart`、`selectedAbsoluteIndex`、`generation`、`offline/loading`。

- 页数取后端设置 1–9，默认 9；序号键映射到当前页。
- `GetPageIndex` 为 UILess 提供每页绝对索引，需要完整的多页实现（不能只有单页占位）。
- 高亮变化不调用后端；选中才调用 commit。
- 新响应只替换相同 generation 且 raw keys 未变的模型；loading 不清空上一帧可避免闪烁，但提交键到来时不得以旧候选上屏。
- 空候选、畸形 JSON/MessagePack、超大响应和候选去重均需防御；worker 实现带深度/数组/响应大小限制的 JSON、LIM1 与 UTF-8 解析。M5 接受所有合法 partial，并按 `(word, consumedkeys)` 去重。

### 3.6 候选渲染方案

选择 **Direct2D + DirectWrite + Win32 popup**：

- 文本 shaping、中文 fallback 和 ClearType 由 DirectWrite 处理，Direct2D 处理高亮/圆角；需要透明阴影时后续改分层窗口或 DirectComposition。
- 候选窗以 `ITfContextView::GetWnd` 的 HWND 为 owner，失败才回退 `GetFocus`；使用 `WS_EX_NOACTIVATE`，点击候选不抢焦点。
- 不在 DLL 中设置进程 DPI awareness。按 `GetDpiForWindow`/monitor DPI 缩放，并处理跨屏移动。
- 位置来自 composition/caret `GetTextExt`，按 monitor work area 防越界；后续避让 `InputPane` 触控键盘。
- WinUI 3 不放入注入 DLL：会引入包部署、runtime、线程/Dispatcher、XAML 岛和宿主进程兼容成本。纯 GDI 虽简单，但高质量中文排版、DPI 与后续效果不如 D2D/DWrite。
- 显示/隐藏/变化时发送 `EVENT_OBJECT_IME_SHOW/HIDE/CHANGE`；M7 增加 AutomationId `IME_Candidate_Window` 和 UIA selection 事件。

`CandidateWindow` 已接入输入状态机：默认横排且不绘制 preedit 行，页码和前后翻页箭头固定在第一行右端。页码区按 footer 字体的实际页码文本测量并禁止换行，避免大字号多位页数溢出。`ShowAt` 将最大宽度限制为当前显示器屏幕宽度的 1/2，候选项排满后换行，单项过宽时也在项内按字符换行；行高固定为字号的 1.25 倍，不再用省略号或 tooltip 截断内容。总高超过工作区时使用可滚动视口，鼠标滚轮可访问完整布局，UIA bounds 同步滚动偏移。窗口位置/尺寸不变时跳过 `SetWindowPos`，已可见时不重复 `SWP_SHOWWINDOW`，圆角区域仅在尺寸或 DPI 变化时重建；类样式不再强制全窗重绘。新按键进入 loading 且尚无 fresh 候选时，已可见窗口直接保留上一帧，不再塌缩为 loading 小窗；首次不可见时仍允许 loading 出现，fresh/offline 和 commit/cancel 走正常更新或隐藏。竖排仍作为可选项保留。选中/hover、鼠标命中和 UIA 子项矩形均使用换行后的实际 bounds，支持 loading/offline、圆角与系统明暗色。窗口仅在 composing 且存在当前候选/加载/离线状态时显示，不会在 DLL 激活时自动弹出；自动化测试通过隐藏窗口执行同一渲染路径。

M7 同时提供 `CandidateUIElement`：实现 `ITfCandidateListUIElement`、`ITfCandidateListUIElementBehavior` 和 `ITfIntegratableCandidateListUIElement`，包括绝对索引、页数组、Finalize/Abort 和 raw finalization。接口对象保留用于查询和可选增强；默认生产路径始终结束/不启动宿主展示并显示上述 popup，不再因 `host_draws=TRUE` 隐藏自绘窗。这避免 Chromium 声明支持 UILess 但不实际渲染第三方候选时出现空窗，也避免简单保留双路径造成重复候选窗。

自绘 popup 通过 raw UIA fragment tree 暴露 `IME_Candidate_Window` / `IME_Candidate_Item_<index>`、List/ListItem、运行时 ID、Selection/SelectionItem 和结构/选中事件。`WM_GETOBJECT` 返回 raw provider，`SetFocus` 不激活窗口。`ITfFnGetPreferredTouchKeyboardLayout` 返回 `TKBLT_OPTIMIZED` + `0x0804`，候选定位会排除可见 `IPTip_Main_Window`。

### 3.7 前后端通信协议（低开销 IPC）

前端与后端两端都自研，可以按需设计帧格式。设计：

- **持久命名管道 + overlapped 异步**：`\\.\pipe\llm_ime` 常开，按键线程不阻塞等待；worker 线程发请求，用**会话号 + 请求代次**丢弃陈旧响应（与 4.1 一致）。
- **二进制帧替代热路径 JSON**：`LIM1` magic + 4 字节大端长度 + MessagePack payload，packed 候选减少小对象编解码；保留行 JSON 兼容回退。
- **按需分页**：首屏只传第 1 页（pageSize 条），翻页再取；候选只带所需字段（word/consumedkeys/score），不传冗余。避免 yi 800+ 条全量下发。
- **共享内存环形缓冲（候选量大时可选）**：后端写候选数组到共享内存 ring buffer，前端零拷贝读，管道仅传就绪信号 + 元数据（偏移/长度/代次）。延迟最低，实现复杂（同步/生命周期），M4 之后按需引入。
- **降级与超时**：管道断/后端离线时前端本地回退（词典/英文 literal），请求限时，超时不阻塞按键。
- 简繁转换、词频排序仍在后端；前端不重复实现 OpenCC。

认知：模型推理（~30ms）是延迟大头，IPC 通常 1–5ms；本协议主要消除 lua-JSON 瓶颈、降低每键固定开销。后端推理本身的优化见 generation-pipeline.md「后端推理优化」。

**后端侧实现状态（2026-11-28）**：

- **行 JSON 保持兼容**：「请求一行、响应一行」，但候选可以要求 `format: "packed"`
  ——响应变成 `{ punctStyle, total, count, cand: "词按键数词按键数" }`，lua 用
  `gmatch`/`plain find` 切分，不再为每键建候选表、跑整表 JSON 解码（`yi` 780 条 23.7KB→12.8KB）。
- **二进制帧已实现**：同一管道按首字节区分协议，`{` 行 JSON、`LIM1` 二进制帧
  （4 字节 magic + 4 字节大端长度 + MessagePack）。MessagePack 编解码在
  [msgpack.cpp](../apps/backend-cpp/src/msgpack.cpp) 自实现（无第三方依赖），
  帧格式在 [protocol.cpp](../apps/backend-cpp/src/protocol.cpp)，
  协议回归用 `scripts/test-pipe-protocol.mjs`。
  二进制请求不传 `format` 时默认回 `cand` 打包串（780 条候选编 780 个小数组代价高于一个字符串）。
- **按需分页已实现**：请求带 `page`/`pageSize`，响应带 `total`；前端按需翻页，不必一次拿到
  完整候选才能翻页），留给本文描述的前端。
- **持久连接**：管道服务端天然支持同一 socket 连续多帧（行 JSON 与二进制帧都行），前端
  只需保持句柄；lua 侧仍每键开关（无超时机制，长连接会在后端异常时冻住输入法）。
- **共享内存候选缓冲**：仍为设计项。候选量（≤780 条 / 13KB）用管道足够，等前端实机测出
  瓶颈再引入。
- **管道名可隔离**：环境变量 `LLM_IME_PIPE` 覆盖管道名，基准脚本与前端联调可起独立实例
  （`scripts/test-pipe-protocol.mjs` 用它做协议回归）。

**前端 M4/M5 实现状态**：

- C++ 自实现 MessagePack/LIM1 编解码，默认请求 packed `cand`，以 `page=1,pageSize=512` 取得本地分页所需数据；支持结构化数组、错误包络和行 JSON 回退。
- worker 独占 overlapped 持久连接；新代次只取消旧候选，不取消 commit。取消关闭旧连接，后续请求自动重连；断线不会误降级成 JSON，结果不确定的 commit 不盲目重放。
- 每个结果带 queue/round-trip 微秒与汇总指标。30 代次隔离压力测试覆盖 active cancel、重连和最终帧唯一生效；取消结果不触发 offline，避免候选窗闪烁。
- M5 实现 partial、四组翻页键与鼠标翻页、完整标点表、引号交替、full/half/auto 及数字后小数点。文档文本与学习文本分离，标点不进入 commit 学习。

## 4. Windows 设置集成

### 4.1 出现在输入法列表

安装顺序：

1. 把签名的 x64 DLL 复制到稳定目录（默认 `%ProgramFiles%\llm-ime\LlmIme.dll`）。
2. `regsvr32 /s` 调 `DllRegisterServer`：写 COM `InprocServer32`，经 `ITfCategoryMgr` 注册 `GUID_TFCAT_CATEGORY_OF_TIP`、`GUID_TFCAT_TIP_KEYBOARD` 及实际支持的能力，经 `ITfInputProcessorProfileMgr::RegisterProfile` 注册 `0x0804` profile；再参考 Mozc 补旧版 `AddLanguageProfile` 与 `SetLanguageProfileDisplayName` 元数据，不重复调用旧版 `Register`，并清理其历史遗留的 TIP 根 `Enable`。
3. profile 描述为 `LLM IME`，图标指向 DLL 内第一个图标组且 `IconIndex=0`，`dwFlags=0`，不能设置 `TF_RP_HIDDENINSETTINGUI`。per-user profile 启用仍由 `InstallLayoutOrTip` 管理，不依赖 TIP 根 `Enable`。
4. 从系统 `input.dll` 动态取得 `InstallLayoutOrTip`，传入 `0804:{EDF887C0-5E00-44DE-842D-EEC05C523EFF}{98E6B856-F293-4385-B119-276A03F48C07}`，把 profile 加到当前用户已启用输入法。`regsvr32` 本身不执行这一步。
5. 用户在“设置 → 时间和语言 → 语言和区域 → 中文（简体，中国）→ 语言选项 → 键盘”中看到 `LLM IME`。具体页面文案随 Windows 11 版本略有差异。

不使用 `ILOT_DEFPROFILE`，不自动切换当前输入法，不写 `Keyboard Layout\Preload`，不注册 IMM32 `Keyboard Layouts` 项。卸载先用 `ILOT_UNINSTALL` 移除当前用户项，再 `DllUnregisterServer` 清 profile/category/COM，最后删除自己的 DLL；不枚举或修改其它输入法的 CLSID/profile。

### 4.2 “选项”按钮打开配置界面

配置链不是通用 `ms-settings:` URI：

```text
Windows 输入法选项
  → TSF 按 profile 找到 text service CLSID
  → CoCreateInstance / ITfFunctionProvider::GetFunction
  → ITfFnConfigure::Show(hwndParent, langid, guidProfile)
  → 读取 %LOCALAPPDATA%\llm-ime\runtime\server.json 的 url
  → ShellExecuteW(url + /admin)
```

实现同时支持直接 `QueryInterface(IID_ITfFnConfigure)` 和激活后的 `ITfSourceSingle::AdviseSingleSink(IID_ITfFunctionProvider)`。微软 `ITfFnConfigure` 文档明确旧 Text Services 控制面板通过 text service CLSID `CoCreateInstance`，并未要求注册独立 function-provider GUID；`RegisterProfile` 公开参数也没有 configure 开关，此入口只能按 TSF 文档实现。

Windows 11 设置的完整筛选条件没有公开文档，且同类实测表明该页可在不加载 TIP 的情况下决定是否显示「选项」。因此除上述接口外，注册还参考 Mozc 的旧版 `AddLanguageProfile` 和 DLL 资源 ID 101 的 `Display Description`，修正图标索引为 0，并清理旧版 `Register` 遗留的 TIP 根 `Enable`；per-user 启用由 `InstallLayoutOrTip` 管理。配置发现/Show HRESULT 会写入日志。这些属于有实现依据的兼容措施，不保证不同 Windows 11 版本一定显示按钮，仍需实机验收。

选择 Web 管理页可复用现有设置并避免在 Settings 进程内承载复杂原生 UI。`Show` 本身不启动后端；激活 worker 会按启动配置检测/拉起后端，读取不到 discovery 时回退 `http://127.0.0.1:40001/admin`。动态端口和 `/admin` 拼接已通过临时 discovery 文件验证。微软旧文档要求配置 `Show` 在对话框关闭后才返回，而外部浏览器模式是异步的，Windows 11 实际按钮行为仍需实机验证；若某版本要求模态返回，再改为独立原生配置进程。

`ms-settings:regionlanguage` 只能打开系统页面，不能成为本 IME 的配置面板，因此不作为主方案。

语言栏入口使用 Windows 8 起要求的 `GUID_LBI_INPUTMODE`，样式保留 `BTN_BUTTON|BTN_MENU` 并去掉 `SHOWNINTRAY`。项目只在 TIP 激活时加入，Deactivate 时移除，不强制显示或常驻通知区域。另通过 `ITfThreadMgr::GetGlobalCompartment` 获取 `GUID_COMPARTMENT_KEYBOARD_INPUTMODE_CONVERSION`，以 `TF_CONVERSIONMODE_NATIVE` 置位表示中文、清除表示英文，保留 FULLSHAPE 等其它位；激活时保存旧值，切换时同步，停用时仅在值未被其它 IME 改写时恢复，使任务栏输入指示器不依赖桌面语言栏开关。`GUID_COMPARTMENT_KEYBOARD_OPEN_CLOSE` 不由本服务修改。`GetIcon` 另用离屏 32 位 DIB 和 `CreateIconIndirect` 生成随 ascii_mode 变化的「中/英」字形图标，每次调用返回独立 HICON，宿主按 TSF 约定销毁，避免共享句柄失效。主文本只显示“中/英”输入状态，详细标点、字符集和后端状态留在 tooltip。左键切换中英；右键通过 `TrackPopupMenuEx` 弹出原生上下文菜单，菜单包含模式、标点、字符集、后端重连、横竖排和“打开 LLM IME 设置”。原生菜单与 `InitMenu` 共用条目模型和 `OnMenuSelect` 处理。

用户应在切换到 LLM IME 后右键其输入模式项，而不是 Windows 的“简体”输入指示器。若桌面语言栏被隐藏，需由用户在“设置 → 时间和语言 → 输入 → 高级键盘设置”启用“使用桌面语言栏（可用时）”；前端不修改这个全局偏好。

### 4.3 设置同步

- `/admin` 继续调用 `/api/settings`；模糊拼音、简拼、纠错、双拼、简繁由 Node 立即消费。
- 前端在激活、焦点返回读取 `GET /api/settings`，本地应用 `pageSize/pageKeys/fontSize/punctStyle/charset`。每个 DLL 进程还用 `ReadDirectoryChangesW` 监听后端 `settings.json` 的原子改名，变更后立即重新拉取，重复请求合并；不进入按键热路径。
- 语言栏标点/简繁切换先更新本进程，再由 worker `POST /api/settings`，随后目录监听同步其他进程。离线时显示未同步/离线状态，不阻塞输入。
- 后端发现遵循 `LLM_IME_DATA_DIR`，缺省 `%LOCALAPPDATA%\llm-ime\sessions\<SessionId>`；默认管道为 `\\.\pipe\llm_ime_s<SessionId>`，裸名会由前后端统一补全前缀，后端子进程用独立环境块继承，避免跨用户/登录会话串扰。启动配置为 `runtime/backend-launch.txt`，可用 `LLM_IME_BACKEND_SCRIPT`、`LLM_IME_REPO_ROOT` 覆盖。安装器只更新自己创建的配置，卸载只删除带安装器标记的文件。
- 重拉前先校验 `runtime/server.json`：pid 存活且进程映像是 `llm_ime_backend.exe` 时，用 `GET <url>/api/status`（2s 超时）比对 pid/instanceId，HTTP 不可用再以管道短超时探测（`settings` 请求，不激活会话）；健康则直接复用不拉起，否则先终止旧实例——`TerminateProcess` 等待 5s，拒绝访问时回退 UAC `pwsh/powershell -NoProfile -Command "Stop-Process -Id <pid> -Force"` 并轮询最多 15s，成功后重置节流；pid 已死则删除陈旧发现文件后拉起，新实例经 `LLM_IME_WAIT_PID` 等待旧实例退出再绑定端口/管道。决策日志写入 `diagnostics/frontend.log`。
- 后端不再同步任何外部输入法配置；前端的部署只依赖后端与其数据资产。

### 4.4 本地符号变体与 u/v 特殊输入

- 正常拼音结果由 `BackendWorker` 先经过本地内联合并：仅对完整的数字读音或符号名匹配，避免 `ni` 误中 `nine`。数字名按中文第 3 位、带圈第 5 位、罗马第 6 位、阿拉伯第 8 位、全角第 10 位插入（长度不足则追加），例如 `以 已 一 乙 ① Ⅰ 易 1 亿 １ 仪`；其它符号名从第 3 位插入。重复词不重复注入，`total_count` 和分页随实际新增项更新。注入项带 `local` 标记，选中后 `learning_text` 为空，不产生学习提交。合并默认启用，可用函数参数关闭。
- `u` 首屏以单段不可提交帮助文本说明笔画/拆分/混合/符号，`uu` 收窄为仅符号说明。笔画键为 `h/s/p/n/z/d`，支持 `uhsh → 扌`、`uspnp → 少`；部件拼音支持 `uyuxia → 雫`、`uyouyouyouyou → 叕`、`usen → 森`、`ushuishuishui → 淼`；混合模式支持 `ulouphpn → 数`、`upnyun → 会`。`uu + dw/xh/ts/bd/sx/jh/zm` 分别进入单位、序号、特殊、标点、数学、几何和字母/注音符号。笔画与拆字表为有限自备数据，解析机制可扩展。
- `v` 首屏以单段帮助文本说明数字/日期/时间/公式，时间输出中文读法（如 `v12:34 → 十二时三十四分`）。数字提供口语数字、财务大写、罗马、大小写金额和正式中文，并保留带圈/全角附加项；一个点支持月日/年月和小写/大写金额，两个点支持年月日及两位年缩写，年份达到五位则拒绝。时间支持 `hh:mm[:ss]`。计算器使用本地递归下降解析，支持 `+ - * / ^ ( )`、`sin/cos/tan/sqrt/abs/exp/log` 和阶乘，不执行外部代码。`UC+hex` 转 Unicode，`GB+hex` 按 GB18030 解码。
- 两种模式只在空 composition 的首键触发，正常 `wu`、`lv` 不受影响；`u`/`v` 单独作为首键则保留给特殊模式。Esc 取消，Backspace 编辑并在删除前缀后退出，提交后复位。候选同步在本地生成，不调用 LLM 或学习提交，复用现有候选窗、分页和选词路径。

## 5. 项目结构与构建

```text
apps/ime/
  CMakeLists.txt
  LlmIme.def
  README.md
  assets/llm_ime.ico
  include/llm_ime/
    globals.h, text_service.h, input_state.h,
    composition_controller.h, backend_worker.h, pipe_client.h,
    protocol.h, registration.h, display_attribute.h,
    candidate_window.h, candidate_layout.h, candidate_position.h,
    settings.h, settings_client.h, settings_watcher.h,
    backend_launcher.h, runtime_paths.h, language_bar.h, msgpack.h,
    candidate_ui_element.h, candidate_accessibility.h, security_utils.h,
    diagnostics.h, symbol_table.h, special_input.h
  src/
    dllmain.cpp, class_factory.cpp, globals.cpp,
    text_service.cpp, input_state.cpp, composition_controller.cpp,
    backend_worker.cpp, pipe_client.cpp, protocol.cpp,
    registration.cpp, display_attribute.cpp, candidate_window.cpp,
    candidate_layout.cpp, candidate_position.cpp, msgpack.cpp,
    backend_launcher.cpp, runtime_paths.cpp, language_bar.cpp,
    candidate_ui_element.cpp, candidate_accessibility.cpp, security_utils.cpp,
    settings.cpp, settings_client.cpp, settings_watcher.cpp, diagnostics.cpp,
    symbol_table.cpp, special_input.cpp, version.rc
  scripts/
    build.ps1, installation.ps1, register.ps1, unregister.ps1, verify.ps1,
    sign-ime.ps1, rollback.ps1, pipe-security.ps1,
    package-ime.ps1, verify-package.ps1
  tests/
    smoke.cpp, core_tests.cpp, composition_tests.cpp,
    candidate_window_tests.cpp, protocol_stress_tests.cpp,
    product_tests.cpp, compatibility_tests.cpp, stability_tests.cpp,
    upgrade_matrix.ps1, install_scripts.ps1
```

设计边界：COM/TSF 代码与管道、窗口、设置解析分离；核心静态库可被无 GUI 的 smoke executable 复用。CMake 用 `Visual Studio 17 2022 -A x64` 生成解决方案，MSBuild 构建 `Release|x64`。`/MT` 避免要求目标机器另装 VC++ Redistributable；只依赖 Windows SDK 的 `msctf/d2d1/dwrite` 等系统库。

```powershell
# 配置、编译并运行无 GUI smoke/CTest
powershell -NoProfile -ExecutionPolicy Bypass -File apps/ime/scripts/build.ps1

# 默认只打印计划，不注册、不复制、不要求管理员
powershell -NoProfile -ExecutionPolicy Bypass -File apps/ime/scripts/register.ps1
powershell -NoProfile -ExecutionPolicy Bypass -File apps/ime/scripts/unregister.ps1

# 真实安装/卸载：留待用户显式执行，建议在测试账户或 VM
powershell -NoProfile -ExecutionPolicy Bypass -File apps/ime/scripts/register.ps1 -Execute
powershell -NoProfile -ExecutionPolicy Bypass -File apps/ime/scripts/unregister.ps1 -Execute
```

构建产物位于被 git 忽略的 `apps/ime/build/`、`apps/ime/build-x86/`、`apps/ime/build-arm64/`，分发产物位于 `apps/ime/dist/`；大二进制、PDB 和分发包不入库。M2 已恢复默认 Release 函数级裁剪；M3 候选窗已进入真实调用链，D2D/DWrite/WinHTTP/UIAutomationCore 均只依赖 Windows 系统 DLL。版本资源为 0.8.0，profile 图标使用 16/32/48/256 px 的 PNG-compressed ICO。`build.ps1 -Architecture x86|ARM64 -SkipTests` 提供多架构配置，只有 x64 在本机实际编译和测试。

### M0 本机验证记录

- `pnpm run ime:build`：CMake 配置、VS2022 v143/MSBuild x64 Release 构建成功，产出 `apps/ime/build/Release/LlmIme.dll`。
- CTest `llm_ime_foundation_smoke`：1/1 通过；直接加载 DLL 验证四个导出、类厂、引用计数、TIP/key/composition/function-provider/configure QI 和按键透传；隔离 mock pipe 完成真实 session/candidates 字节流往返。
- `dumpbin`：PE32+ x64，只有 `DllCanUnloadNow`、`DllGetClassObject`、`DllRegisterServer`、`DllUnregisterServer` 四个导出；D2D/DWrite 等依赖均为 Windows 系统 DLL，无 VC++ runtime DLL 依赖。
- 三个 PowerShell 脚本均通过语法解析；注册和卸载脚本默认 dry-run 均成功，只输出计划，没有复制文件或调用系统注册。
- `pnpm run typecheck`：server、web、ui 三个现有工作区全部通过。
- 未执行 `DllRegisterServer` / `InstallLayoutOrTip`，未连接正在运行的 Node 管道，未显示候选窗，未做 Windows 设置或真实打字测试。

### M1/M2 本机隔离验证记录

- M1：COM 写入/删除在 HKCU 下的独立临时注册表根执行，验证 `InprocServer32` 路径、`Apartment`、完全清理与重复清理。PowerShell 全部通过语法解析；register/unregister 默认 dry-run 不创建目录；临时目录备份保存旧 DLL 与清单。真实安装具备旧 DLL/COM 备份、失败回滚、安装后校验、卸载校验与重复卸载处理，但未在本机实际执行。
- M1：注册 profile 固定为 `0x0804` 简体，独立 CLSID/profile GUID；注册能力缩减为实际实现的 TIP、keyboard、display-attribute provider/property。加入多尺寸图标与 0.2.0 版本资源。未读取或修改其它输入法的注册项，未写 Preload，未设默认 IME。
- M2：状态机覆盖首次字母、连续拼音、退格、Esc、Enter、Space/数字、ASCII/disabled、offline、完整/部分候选过滤与陈旧代次。JSON 覆盖 Unicode、surrogate pair、UTF-8 round trip、错误包络及畸形输入。
- M2：隔离 mock pipe 完成 session/warmup/candidates/commit，包括中文 UTF-8 commit 和 `new:true,update:true`。worker 与 UI 回投分离，首键前只自动创建 session，不让可选 warmup 阻塞候选队列。
- M2：内存 TSF mock 实际执行 `ITfEditSession`，验证 query-only range、composition start/update、inline display attribute、caret、commit/cancel/direct insert 和宿主意外终止。
- `pnpm run ime:build`：VS2022 v143 x64 Release 构建通过，CTest 4/4 通过（foundation、core/state/worker、composition、install scripts）。没有执行真实注册、连接运行中的 Node 管道、显示候选窗或 GUI 打字。

### M3 本机隔离验证记录

- 候选模型保存完整数组、绝对高亮索引、页起点/pageSize 与 loading/offline；数字键映射当前页，Space 使用高亮项，PageUp/Down 和 -/= 本地翻页且不请求模型。可选 score 已解析，partial 仍留 M5。
- `pageSize/fontSize/pageKeys` 由 worker 通过现有只读 `GET /api/settings` 获取，候选可越过排队 settings；失败回退默认值。隔离 loopback HTTP 已验证真实 WinHTTP 路径，没有连接运行中服务。
- caret 由只读 edit session 调用 `ITfContextView::GetTextExt`，owner 取 `GetWnd`，失败回退 `GetFocus`/窗口矩形；layout sink 通过 PostMessage 延迟定位，避免嵌套 edit session。
- DirectWrite 实际测量、中文 fallback、Direct2D ClearType/圆角/选中/hover/loading/offline 已接入。隐藏窗口完成真实渲染、模拟 WM_DPICHANGED 和鼠标点击回调测试，全程未显示窗口或激活目标。
- 纯布局测试覆盖半屏宽上限、候选项及单项内部换行、1.25 倍行高、大字号页码实测单行、超高滚动视口、重复 `ShowAt` 缓存计数、换行/滚动后命中与 UIA 矩形、可选竖排、96/192 DPI、负坐标 monitor、底/右边缘翻转和过矮工作区；实际窗口另按 work area 限制尺寸并发 WinEvent。
- `pnpm run ime:build`：VS2022 v143 x64 Release 构建通过，CTest 5/5 通过。真实可见候选窗、混合 DPI、多屏、各应用打字仍留用户测试账户或 VM 验证。

### M4/M5 本机隔离验证记录

- MessagePack/LIM1 round trip 覆盖 nil/bool/整数/float/string/map/array 和截断拒绝；packed `cand` 验证 partial/full consumedkeys 与 punctStyle。旧行 JSON 测试继续通过。
- 单连接 mock 完成 `quanjiao` partial（`new:false`）→ `jiao` final（`new:true`），connect 次数为 1；另一 mock 在服务断连后验证错误传播与后续二进制重连，不重放 commit。
- 30 代次压力测试先阻塞首帧再取消/重连，最终只有第 30 代能更新模型；queue_us、round_trip_us、cancelled、connects/cancellations 均有非零验证。未使用真实模型或真实管道。
- partial composition mock 验证 `拳脚 + biaodianfuhao` 新 composition → `拳脚标点符号`，且正常结束不会被误判为宿主意外终止。
- 状态机覆盖全部翻页键组、partial 连续选词、候选+标点、full/half/auto、数字后 ASCII 小数点与引号交替；候选窗 mock 增加鼠标上一页。
- `pnpm run ime:build`：VS2022 v143 x64 Release 构建通过，CTest 6/6 通过。真实 packed 模型、用户词学习、服务重启和连续打字仍需用户联调。

### M6 本机隔离验证记录

- COM smoke 直接覆盖 `ITfLangBarItemButton`、`ITfSource`、`GUID_LBI_INPUTMODE`、无 `SHOWNINTRAY` 的样式、动态文本/icon/tooltip、`InitMenu`、菜单动作、左键切换和 item sink 刷新；纯路由测试另覆盖右键显示菜单，菜单断言包含“打开 LLM IME 设置”，未显示语言栏 GUI。FunctionProvider/Configure 路径保留。
- 临时 discovery 文件验证动态端口与 `/admin`，未打开浏览器。语言栏“打开配置”复用同一 `OpenAdminPage`，Windows 11 的真实按钮留用户点击。
- 两个独立 watcher 模拟两个 DLL 进程，loopback HTTP 接收 `POST /api/settings` 并原子更新临时 `settings.json`，两个进程都收到同步；响应验证 pageSize/fontSize/pageKeys/punctStyle/charset。
- 启动配置测试覆盖 `LLM_IME_DATA_DIR`、配置文件、环境覆盖和隐藏 wscript 命令行；未实际启动后端。安装脚本测试验证安装器配置创建/更新/删除与用户配置保留。
- `pnpm run ime:build`：VS2022 v143 x64 Release 构建通过，CTest 7/7 通过。真实 Windows 设置、语言栏、后端拉起和跨应用设置变化仍需用户联调。

### M7 本机隔离验证记录

- UILess mock 验证 count/selection/page 数组、SetSelection/Finalize/Abort、integratable 数字选词和 raw finalization；默认自绘显示路径与 UIELEMENTENABLED 注册均保留。
- Raw UIA 验证 AutomationId、FirstChild/sibling、SelectionItem、GetSelection、runtime ID 和 `WM_GETOBJECT`；没有启动 Narrator。
- InputPane 纯几何测试覆盖可见区域裁剪和离屏忽略；touch layout 返回 optimized zh-CN。会话数据目录、默认管道和子进程环境块均验证 SessionId 隔离。
- 隔离命名管道验证普通 DACL 备份/恢复与权限不足分支；当前令牌无 SeSecurityPrivilege，未宣称低完整性 SACL/低权限连接已实测。管理员脚本提供 Grant/Restore，后端重建需重授权。
- `MiniDumpWriteDump` 生成有效测试 dump 并删除；日志脱敏测试确认 raw keys、候选、sessionId 和错误原文不进入日志。Crash filter 默认关闭。
- 签名/回滚/ACL 脚本 dry-run 与 PowerShell 语法通过；版本化 manifest 含 previousVersion/createdAtUtc。多架构 CMake/构建脚本已提供，但未在 x86/ARM64 实机编译。
- `pnpm run ime:build`：VS2022 v143 x64 Release 构建通过，CTest 8/8 通过。真实 UWP、Narrator、触控、低标签、正式签名和其他架构留用户，详见 [ime-compatibility.md](ime-compatibility.md)。

### M8 本机发布与稳定性验证记录

- `package-ime.ps1 -Execute` 生成 `llm-ime-0.8.0-x64.7z`，包含 DLL、安装/卸载/回滚/签名/ACL 脚本、图标、manifest、checksums 和迁移/稳定文档；`verify-package.ps1` 校验版本、逐文件 SHA-256 和签名状态，7z 清单无中间产物。分发目录已 gitignore，未提交二进制包。
- 临时 HKCU + mock COM/profile 的升级矩阵通过：全新安装→旧版升级→回滚旧 DLL→再次安装→卸载→重复卸载；settings/词库哈希不变，DLL/COM/profile/安装器配置无残留。真实注册未执行。
- `stability_tests` 完成 1000 次顺序候选往返、定期断线与 25 次 worker 启停，检查进程句柄和私有内存；通过。真实模型 2 小时长跑与 WinDbg 分析流程见 [ime-stability.md](ime-stability.md)。
- 新增横/竖排布局、语言栏切换和 `LLM_IME_CANDIDATE_LAYOUT=vertical`，纯布局与隐藏渲染通过；Windows 搜索集成仅评估，不注册未实现能力。
- 安装/回滚/卸载脚本相互可逆，词库与会话数据边界明确，不会自动停用或替换其它输入法。
- `pnpm run ime:build`：VS2022 v143 x64 Release 构建通过，CTest 10/10 通过。真实签名、UWP、低标签、Narrator、触控、x86/ARM64 和真实模型长跑仍留用户，汇总见 [ime-verification.md](ime-verification.md)。

## 6. 分阶段实施路线图

### M0：地基（已完成）

- 架构文档、固定独立 CLSID/profile GUID、CMake/VS2022 x64。
- DLL 导出、类厂、引用计数、基础 TIP/key/composition sink、配置接口。
- COM/profile/category 注册实现和默认 dry-run 的安装/卸载脚本。
- 带超时的命名管道 stub、Direct2D/DirectWrite 候选窗 stub。
- 验收：DLL 构建；无注册条件下直接调用类厂/QI；隔离 mock pipe 完成 session/candidates；脚本语法和 dry-run。无真实系统安装。

### M1：系统识别与可逆安装（代码完成，实机识别待用户验证）

- 注册/回滚/卸载逻辑和隔离注册表验证已完成；版本资源与多尺寸图标已加入。
- 仍需在测试账户或 VM 显式安装，核对 profile 枚举、中文键盘列表、切换、卸载后无残留及宿主崩溃日志。
- 验收：不影响其它输入法；安装/卸载重复执行可恢复；绝不自动成为默认 IME。

### M2：键盘与 composition 最小闭环（代码与隔离测试完成）

- 已完成 key sink 幂等决策、输入状态机、open/close 与 disabled compartment、焦点清理、edit sessions、inline preedit/display attributes。
- 已支持 raw preedit、退格、Esc、Enter、Space/数字选完整候选上屏，以及 session/candidates/commit 的异步后端闭环；候选窗和 partial 留后续阶段。
- 隔离状态机、worker、协议与 TSF mock 已通过；Notepad、编辑器、浏览器地址栏、Office/终端的不吞键、不串文档和取消行为仍需用户实机验收。

### M3：候选窗完整渲染（代码与隔离测试完成）

- 已接入 CandidateModel、DirectWrite 测量、半屏宽多行横排、1.25 倍行高、第一行右侧页码/箭头、DPI、边缘翻转、鼠标 hover/点击、系统明暗色、本地分页和后端 pageSize/fontSize/pageKeys；竖排可选。
- 已实现 caret 只读 edit session、deferred layout sink、loading/offline 和显示生命周期 WinEvent；数字/鼠标均复用完整候选 composition commit。
- 隔离布局、隐藏渲染、模拟 DPI 和 loopback settings 已通过；真实单屏/多屏/混合 DPI、最大化/全屏与不抢焦点仍需用户实机验收。

### M4：帧协议、恢复与性能（代码与隔离测试完成）

- 已实现 LIM1/MessagePack、packed 候选、JSON 回退、持久 overlapped 管道、主动取消/重连、断线恢复和 queue/round-trip 指标。
- 30 代次隔离压力验证旧响应不覆盖新输入、取消不造成 offline 闪烁、最终帧完整；真实模型延迟和服务重启仍需联调。

### M5：选词、部分覆盖、翻页与标点（代码与隔离测试完成）

- 已实现数字/Space/Enter/鼠标、四组翻页键、鼠标翻页、partial `consumedkeys` 连续 composition 和 `commit new/update` 语义。
- 已实现 full/half/auto 标点、完整全角表、引号交替、候选+标点及数字后小数点；真实连续选词、跨页生僻字和用户词学习仍需实机验收。

### M6：Windows 设置与产品功能（代码与隔离测试完成）

- 已实现 Configure/provider 动态 `/admin`、语言栏中英/标点/简繁状态与菜单、启动/重连后端入口、隐藏启动发现和离线指示。
- 已通过目录监听 + `/api/settings` 实现所有 DLL 进程的即时设置同步，无需任何“重新部署”。
- 真实系统入口、语言栏 GUI、后端拉起、设置跨进程一致和 Web 与原生状态不互相覆盖仍需用户实机验收。

### M7：Windows 兼容、安全与可访问性（代码与隔离测试完成，实机专项待用户）

- 已实现 UILess/integratable、raw UIA、InputPane 避让、touch layout、会话隔离、ACL 工具、日志脱敏、可选 crash dump、签名/回滚准备和多架构配置。
- 普通 DACL、UIA/UILess、几何、dump 和脚本已隔离验证；AppContainer、低完整性 ACL、Narrator、触控、正式签名和 x86/ARM64 实机必须按 [ime-compatibility.md](ime-compatibility.md) 验收。

### M8：发布、升级回滚、迁移与稳定性（代码与隔离验证完成，前端开发收尾）

- 已实现版本化 7z 分发包、checksums/签名状态、升级/回滚矩阵、JSON/LIM1 兼容测试、1000 次稳定性测试和资源检查。
- 安装与回退都由用户显式执行；不自动停用或卸载其它输入法，也不改动它们的用户数据。
- 横/竖排已实现；Windows 搜索集成、原生设置进程和管道 settings 扩展仅列为后续可选方向，不纳入本里程碑承诺。
- x64 构建与 CTest 10/10 通过；真实签名、UWP、低标签、Narrator、触控、其他架构和真实模型长跑按清单验收。

## 7. 风险与后续必须实机确认的事项

- TSF DLL 会被加载进大量进程：一次访问冲突可能影响用户应用；必须优先保证异常边界、引用计数和 deactivate 清理。
- 同步 IPC 会放大模型延迟：M4 需要按键延迟和队列数据，不能仅以平均候选响应时间验收。
- Windows 设置入口的公开文档仍使用旧 Text Services 控制面板措辞，Windows 11 的“选项”按钮必须实测。
- UWP/AppContainer 对命名管道、localhost HTTP、discovery 文件和 `ShellExecute` 的限制不能由桌面测试推定。
- 仅有 x64 DLL 不覆盖 32 位进程；生产安装若需要完整覆盖，必须另建 x86 并处理注册视图，ARM64 另立里程碑。
- M0–M8 仍未做真实注册、输入法列表检查、可见候选窗、Windows「选项」点击、语言栏 GUI、真实后端拉起、UWP、低完整性 ACL、Narrator、触控、正式签名、x86/ARM64 实编译、运行中 Node 模型请求、真实用户词学习、真实模型长跑或打字测试；隔离 mock、loopback HTTP、隐藏渲染、目录监听、升级矩阵和稳定性测试通过不等于这些实机场景已验证。
