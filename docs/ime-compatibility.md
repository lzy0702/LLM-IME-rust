# LLM IME 兼容、安全与发布操作说明

本文是 M7 的实机操作清单。自动化只覆盖隔离 COM、布局、HTTP、ACL、dump 和脚本测试；UWP、Narrator、触控、真实签名和其他架构仍需用户验证。

## 1. 会话与后端隔离

- 默认数据目录：`%LOCALAPPDATA%\llm-ime\sessions\<Windows-SessionId>`。
- 默认管道：`\\.\pipe\llm_ime_s<Windows-SessionId>`。
- 后端子进程只继承对应的 `LLM_IME_DATA_DIR` 和 `LLM_IME_PIPE`，不会改变默认 `llm_ime` 管道或其它输入法。
- 显式环境变量优先：`LLM_IME_DATA_DIR`、`LLM_IME_PIPE`、`LLM_IME_BACKEND_SCRIPT`、`LLM_IME_REPO_ROOT`。`LLM_IME_PIPE` 可写裸名，前后端都会补全 `\\.\pipe\`；已有 `\\.\pipe\` 或 `\\?\pipe\` 前缀时保持不变。
- 安装时若旧 `%LOCALAPPDATA%\llm-ime\settings.json` 存在，且当前会话尚无设置，会复制一次作为迁移起点；之后各会话独立。

## 2. UILess、UIA 和触控

- UILess 接口：`ITfCandidateListUIElement`、`ITfCandidateListUIElementBehavior`、`ITfIntegratableCandidateListUIElement` 保留用于查询和可选增强。默认生产路径始终显示 Direct2D 自绘窗，不因宿主声明 `host_draws` 而隐藏，避免 Chromium 宿主不实际绘制第三方 UIElement 时出现空窗。
- UIA 根 AutomationId：`IME_Candidate_Window`，ControlType 为 List。候选 AutomationId 为 `IME_Candidate_Item_<absolute-index>`，支持 Selection/SelectionItem、运行时 ID、结构变化和选中事件。
- 候选窗保留 `WS_EX_NOACTIVATE`，UIA `SetFocus` 不激活窗口。
- 触控布局返回 `TKBLT_OPTIMIZED` + `0x0804`。`IPTip_Main_Window` 可见时，候选窗 work area 会排除其矩形。

实机建议：用 Inspect/UI Accessibility Checker 检查树和事件，再用 Narrator 验证候选数量、选中项、翻页、提交和离线提示。Chromium 等声明 UILess 能力的宿主中也要确认自绘窗可见且无重复候选窗。

## 3. AppContainer 与命名管道 ACL

普通桌面 TSF 可用不等于 AppContainer 可用。实际限制包括：

- 宿主进程是否允许加载该 TSF text service；
- AppContainer 的文件能力是否允许读取用户目录中的 `server.json` / `settings.json`；
- `privateNetworkClientServer` / `internetClient` 等网络能力是否允许 localhost HTTP；
- 管道 DACL 和完整性标签是否允许低完整性客户端读写。

`pipe-security.ps1` 提供备份、授权和恢复。**先在测试账户启动隔离后端，再从管理员终端执行**：

```powershell
# 查看当前会话管道 DACL（不修改）
powershell -NoProfile -ExecutionPolicy Bypass -File apps/ime/scripts/pipe-security.ps1 -Action Get -Execute

# 备份现有 DACL，并设置 Everyone 读写 + Low Integrity 标签
powershell -NoProfile -ExecutionPolicy Bypass -File apps/ime/scripts/pipe-security.ps1 -Action Grant -Execute

# 从备份恢复
powershell -NoProfile -ExecutionPolicy Bypass -File apps/ime/scripts/pipe-security.ps1 -Action Restore -Execute
```

注意：后端重建管道会重置 ACL，需要重新授权。普通 DACL 备份/恢复已隔离验证；当前无 `SeSecurityPrivilege` 的令牌无法应用低标签，因此低完整性连接必须另在管理员测试账户验证。不要把 ACL 放宽用于生产多用户共享管道；优先保持每会话管道和最小授权。

## 4. 日志与 crash dump

前端滚动日志位于当前会话 `diagnostics/frontend.log`，旧文件为 `frontend.log.1`，每个最大 256 KiB。日志含实际管道路径、连接结果和 Win32 错误码、后端启动 HRESULT、operation、generation、候选数量、queue/round-trip 和 offline 状态；候选 UI 还记录 show 判定、自绘/UILess 分支、caret/fallback 矩形及 Create/ShowAt HRESULT，配置入口记录发现/Show HRESULT。不含 raw keys、候选文本、commit 文本、后端 sessionId 或后端错误原文。写入失败不会影响输入。

Crash dump 默认关闭。仅在诊断时设置：

```powershell
$env:LLM_IME_CRASH_DUMP = "1"
```

Dump 写入当前会话 `diagnostics` 目录，使用 `MiniDumpNormal`，异常过滤器随后继续系统默认异常处理。Dump 仍可能包含宿主内存和输入片段，属于敏感数据：不要上传或外发，验证后删除。未经过用户明确启用，不安装异常过滤器。

## 5. 签名

`sign-ime.ps1` 默认 dry-run。测试证书只用于隔离账户/VM：

```powershell
# 生成 30 天自签测试证书、导出公钥并签名（显式用户操作）
powershell -NoProfile -ExecutionPolicy Bypass -File apps/ime/scripts/sign-ime.ps1 -CreateTestCertificate -Execute

# 使用现有证书 thumbprint 签名
powershell -NoProfile -ExecutionPolicy Bypass -File apps/ime/scripts/sign-ime.ps1 -Thumbprint <thumbprint> -Execute
```

测试证书不会自动加入 Trusted Root。正式分发需要用户自己的 CA 代码签名证书、时间戳服务和发布策略，不在仓库中生成或保存私钥。

## 6. 升级与回滚

每次真实安装都会在 `%ProgramFiles%\llm-ime\.backup` 保存上一版 DLL、COM 注册和 `manifest.json`（版本与 UTC 时间）。`register.ps1` 失败会回滚当前安装；`rollback.ps1` 用于显式恢复上一版：

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File apps/ime/scripts/rollback.ps1
powershell -NoProfile -ExecutionPolicy Bypass -File apps/ime/scripts/rollback.ps1 -Execute
```

回滚不切换当前输入法、不停止其它程序、不修改 Preload。若首次安装前没有旧版本，回滚等价于完全卸载本次安装。

## 7. x86 / ARM64 构建

默认 x64 构建与测试不变。其他架构使用独立输出目录：

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File apps/ime/scripts/build.ps1 -Architecture x86 -SkipTests
powershell -NoProfile -ExecutionPolicy Bypass -File apps/ime/scripts/build.ps1 -Architecture ARM64 -SkipTests
```

CMake 同时校验目标架构与指针大小。当前仅本机 x64 已编译并通过 10/10 CTest；x86/ARM64 的配置和交叉编译、加载、注册视图及测试须在对应设备上执行。x86 安装还需 `SysWOW64` 注册视图，ARM64 需单独实机验证，不能用 x64 结果推定。
