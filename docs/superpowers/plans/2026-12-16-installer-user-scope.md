# 2026-12-16 安装器用户范围与占用文件处理（M25 installer-user-scope-locked-files）计划

- 任务：M25（Tower worktree `wt-25`，分支 `feat/installer-user-scope-locked-files`，base main `e519067`）
- 计划时间：2026-12-16（北京时间）；执行记录见 `docs/deployment/release-0.9.1.md`（重建后补写）
- 用户原话：默认应安装到用户自己的目录（不需要管理员权限），给出"为自己安装 / 为所有用户安装"选项；
  卸载脚本无法执行（`uninstall.ps1: 术语 'GetServerDiscoveryPath' 不会被识别为 cmdlet…`）；
  卸载应能在旧输入法被其它进程加载的情况下完成，给出"杀死占用文件的进程 / 注销或重启后删除"选项；
  覆盖安装新版应有同样逻辑。
- 约束：不装 live、不触发 UAC、不真实输入、不扰动 live 后端 pid 6088；验证一律隔离目录/隔离 HKCU；
  不修改 live 输入法注册；0.9.0 已审归档（wt-17 `dist/release-0.9.0/`）不覆盖。

## 0. 根因（systematic-debugging）

**症状**：`uninstall.ps1 -Execute` 在 `apps/packaging/uninstall.ps1:33` 抛
`CommandNotFoundException: GetServerDiscoveryPath`，卸载在停后端、禁用 profile、注销 COM、删目录之前即中止。

**证据链**：

1. `uninstall.ps1:32` dot-source `<installDir>/frontend/scripts/installation.ps1`（= 仓库
   `apps/ime/scripts/installation.ps1` 的包内副本），`:33` 调用 `GetServerDiscoveryPath`。
2. 全仓 grep：该名字只在 **C++** 侧定义 —— `apps/ime/include/llm_ime/runtime_paths.h:12`、
   `apps/ime/src/runtime_paths.cpp:37`（返回 `<dataDir>/runtime/server.json`）。PowerShell 侧
   `installation.ps1` 从未定义同名函数（其发现类函数是 `Get-LlmImeBackendLaunchConfigPath`，
   指向 `runtime/backend-launch.txt`，不是 discovery JSON）。
3. discovery JSON 由 C++ 后端写：`apps/backend-cpp/src/http_api.cpp:166 WriteDiscovery()` →
   `<dataDir>/runtime/server.json`，字段 `url/host/port/pid/instanceId/startedAt`；
   `uninstall.ps1:34-45` 正是按 `pid` + exe 路径匹配来停后端的，语义对应 `server.json`。
4. **为何 0.9.0 审查漏掉**：dry-run（无 `-Execute`）在 `uninstall.ps1:14-17` 提前 `exit 0`，
   `:33` 只在真实执行时到达；0.9.0 的包验证（`verify-full-package.ps1`）只验证后端启动/推理，
   从未运行包内 install/uninstall 脚本。

**结论**：根因 = PS 侧助手从未移植（C++ 函数名被直接当成 PS 函数调用），属未定义函数缺陷，
不是路径/权限问题。修复 = 在 `installation.ps1` 增加 PS 版 `Get-LlmImeServerDiscoveryPath`
（`Join-Path (Get-LlmImeDataDir) "runtime/server.json"`，与 C++ `runtime_paths.cpp` 同构），
`uninstall.ps1` 改用之。

**同类扫描**（install/uninstall/install-sfx/register/unregister/installation + 参数）：

| 位置 | 问题 | 处置 |
| --- | --- | --- |
| `uninstall.ps1:33` | 未定义 `GetServerDiscoveryPath`（根因） | 新增 PS 助手并改用 |
| `uninstall.ps1:22-26` | 无条件要求提权终端（0.9.0 默认 ProgramFiles 的假设） | CurrentUser 默认不再要求提权 |
| `uninstall.ps1:18-21` | 目录不存在即 `exit 0`，不检查 COM/profile 残留（幂等洞） | 全量残留检查后再判"已卸载" |
| `uninstall.ps1` 全文 | 无占用文件处理（旧 DLL 被 TSF 宿主加载、后端文件被锁时删目录/覆盖必失败） | `-LockedFileAction` 四分支 |
| `install.ps1:3,44-48` | 默认 `$env:ProgramFiles\llm-ime` + 无条件提权 | `-Scope`，CurrentUser 默认 `%LOCALAPPDATA%\Programs\llm-ime` 免提权 |
| `install.ps1` 全文 | 覆盖安装直接 `Copy-Item -Force`，被加载的旧 `LlmIme.dll`/后端文件写入必失败（半新半旧） | 先停后端 + 占用检测，rename-aside 后落新文件 |
| `install-sfx.ps1:14` | 无条件 `RunAs` 提权（CurrentUser 也会弹 UAC） | 仅 AllUsers 提权 |
| `install-sfx.ps1:31` | 结尾无条件 `Read-Host`（阻塞非交互） | `-NoClose` 跳过 |
| 全包 | 无卸载入口（grep `UninstallString` 0 命中） | 新增 Uninstall 注册表入口（HKCU/HKLM 按 scope） |
| `register.ps1:51-52,61` | 已有 rename-aside 与 RM 重启 holders（开发流），无未定义引用 | 复用其模式到包内脚本 |
| 其余 | `install.ps1`/`register.ps1`/`unregister.ps1` 引用的助手全部已定义（grep 核验） | 无 |

## 1. 设计

### 1.1 安装范围（-Scope）

- `-Scope CurrentUser|AllUsers`。**默认 CurrentUser**：目录 `%LOCALAPPDATA%\Programs\llm-ime`，
  全程免提权；**AllUsers**：目录 `%ProgramFiles%\llm-ime`，需管理员（非提权时明确失败并提示，
  不静默降级；`install-sfx.ps1` 对 AllUsers 自动 `RunAs`）。`-InstallDir` 显式覆盖默认目录。
- 交互式（TTY 且未给 `-Scope` 且未给 `-NonInteractive`）：给出 1=为自己安装（默认）/ 2=为所有用户安装
  选择；非交互默认 CurrentUser。stdin 重定向检测 `![Console]::IsInputRedirected` + `UserInteractive`。
- 安装目录写 `install-state.json`（scope/version/installDir/dataDir/installedAt）；卸载读取它恢复
  scope（缺失时按 CurrentUser 处理，兼容 0.9.0 live 安装）。
- HKCU 可行性（证据见 §5）：COM/TSF 注册——medium IL 的 `regsvr32` 对 `HKCR\CLSID` **一律 exit 5**
  （既有 HKLM 条目与全新条目均拒绝，无 VirtualStore 回退），故 CurrentUser 的 per-user 机制 =
  `Invoke-LlmImeComRegistration` 回退写 `HKCU\Software\Classes\CLSID` 影子键（HKCR 合并视图对当前用户优先）；
  输入法 profile `InstallLayoutOrTip`（HKCU CTF）免提权可用；
  后端自启 = 安装时经 VBS 拉起（CurrentUser 非提权直接 `wscript` 启动，本就 medium IL；
  仅当安装器已提权时才走既有 `Start-LlmImeBackend` 降权计划任务）；卸载入口 = Uninstall 注册表键
  （CurrentUser→HKCU，AllUsers→HKLM）；重启后清理 = RunOnce（CurrentUser→HKCU RunOnce，
  AllUsers→HKLM RunOnce）。必须提权而不可行的部分：AllUsers 全部注册/删除动作（明确失败/提权）；
  CurrentUser 卸载时 HKLM 侧旧注册残留（明确列剩余项）。

### 1.2 占用文件处理（-LockedFileAction Prompt|KillProcesses|ScheduleAfterReboot|Abort，默认 Prompt）

- **检测（真实）**：后端 = discovery `server.json` 的 pid（+ 路径/会话核验）；DLL/exe 占用者 =
  Restart Manager（`rstrtmgr.dll`，`installation.ps1` 既有 P/Invoke 提炼为
  `Initialize-LlmImeRestartManager` + `Get-LlmImeFileHolders`，`Restart-LlmImeDllHolders` 复用）。
- **Prompt**：列出占用者；交互 → 选择 K=杀/S=重启后删/A=中止；非交互 → 按 Abort（明确列出后中止）。
- **KillProcesses**：明确列出进程；停后端（discovery pid，优雅 `/api/quit-for-update` 优先，
  `Stop-Process` 兜底）+ 杀占用者；保护名单（System/Registry/smss/csrss/wininit/services/lsass/
  winlogon/svchost）不杀；替换后 `Restart-LlmImeDllHolders` 让宿主加载新 DLL。
- **ScheduleAfterReboot**：不杀进程；旧文件 rename-aside（被加载镜像可 rename）→ 新文件落原路径
  （无半新半旧）；RunOnce 清理脚本（写 `<dataDir>/runtime/llm-ime-cleanup.ps1` + RunOnce 值）
  在注销/重启后删除剩余项；清理脚本可直接执行验证。
- **Abort**：列出占用者，`exit 1`，不改任何状态。
- 安装、覆盖安装、卸载共用同一检测与分支（覆盖安装先停后端再 rename-aside 落新，`New-LlmImeBackup`
  保留旧 DLL/COM 备份供回滚）。

### 1.3 卸载

- 顺序：读 state 定 scope → 停后端 → 禁用 profile（`InstallLayoutOrTip` tip 移除）→ `regsvr32 /u`
  （DLL 仍在盘上时注销）→ 移除 RunOnce 清理值与 Uninstall 入口 → 删安装目录（剩余项按
  `-LockedFileAction` 处理）→ 用户数据默认保留（`<dataDir>` 即 `%LOCALAPPDATA%\llm-ime\sessions\<sid>`），
  `-RemoveUserData` 显式删除。
- 幂等：重复卸载全部已无 → `exit 0`（含注册残留检查，堵住 §0 的幂等洞）。
- 失败：`exit 1` + 逐项列出剩余（目录/注册表/profile/RunOnce）。

### 1.4 三包共用

- 逻辑全部落在 `apps/packaging/{install,install-sfx,uninstall}.ps1` + `apps/ime/scripts/installation.ps1`
  （包内即 `frontend/scripts/`）；driver `Stage-Package` 已把同一组脚本拷入 mnn/cpm5/dual 三包，无需分叉。
- driver `Test-Package` 新增每包 install/uninstall 冒烟（隔离数据目录 + CLSID 快照/恢复，不动 live 注册）。

## 2. 测试（TDD，先红后绿）

- 新增 `apps/ime/tests/installer_user_scope.ps1` + CMake `add_test llm_ime_installer_user_scope`
  （与 `upgrade_matrix`/`install_scripts` 同模式：`-DllPath $<TARGET_FILE:LlmIme> -WorkDir <build>`）。
- 隔离缝：`LLM_IME_DATA_DIR`、`LOCALAPPDATA` 覆写（默认目录与数据目录同时隔离）、
  `$global:LlmImeComRegistryPath`（既有）、新增 `$global:LlmImeRunOncePath`、
  `$global:LlmImeUninstallRegistryPath`、global 函数 mock（profile/COM，`upgrade_matrix` 模式）、
  临时伪造包根（frontend/backend 布局 + 真 `apps/ime/scripts/*.ps1` 副本）、
  假后端 = `ping.exe` 副本改名 `llm_ime_backend.exe`（长驻、路径可匹配）、
  假占用者 = 子 pwsh 独占打开文件（Restart Manager 真实检测）。
- 用例矩阵：CurrentUser 默认目录；AllUsers 解析 + 非提权明确失败；非交互不弹 prompt（stdin 重定向）；
  占用检测（真实 RM）；Abort 分支；KillProcesses 分支（杀 + 保护名单分类）；ScheduleAfterReboot
  （RunOnce 值 + 清理脚本生成 + 直接执行删除剩余）；覆盖安装（停后端、rename-aside、新哈希、
  旧 DLL 入 `.backup`、COM 重指向、无半新半旧）；卸载（数据保留、`-RemoveUserData`、幂等、
  锁定时 Abort 非零 + 剩余清单）。
- 既有 `install_scripts`/`install_scripts`/`upgrade_matrix` 不改动语义（installation.ps1 纯增量；
  RM 提炼保持行为）。

## 3. 证据脚本

- `apps/ime/tests/user_scope_evidence.ps1`：medium IL 下对真 `LlmIme.dll` 实跑
  `regsvr32 /s`、`regsvr32 /u /s`、`InstallLayoutOrTip` 增删 profile；CLSID 键与语言列表
  InputMethodTips 先快照后恢复（不动 live 注册净状态）；输出落计划 §5。

## 4. 文档与 driver

- 包内 `README.md`：Install/Uninstall 章节重写（默认目录、`-Scope`、交互选择、`-LockedFileAction`
  语义、卸载免提权/幂等/`-RemoveUserData`）；`{{VERSION}}` 与 `<!-- BUNDLED-MODELS -->` 占位保留。
- `scripts/build-release-matrix.ps1`：每包 install/uninstall 冒烟步骤；0.9.1 运行参数
  `-Version 0.9.1 -ExpectCommit <M25 提交> -MnnGguf <共享缓存>`（模型 sha/size 由 preflight 核验）。
- `docs/deployment/release-0.9.1.md`：0.9.1 重建记录（重建后写实际数字）。0.9.0 归档在
  wt-17 `dist/release-0.9.0/`，本次 0.9.1 用 wt-25 自己的 `dist/release-0.9.1/`，不互相覆盖。

## 5. 证据（运行后回填）

`apps/ime/tests/user_scope_evidence.ps1`，2026-12-16 北京时间，本机 medium IL（非提权 shell）：

- `elevated=false`；live CLSID `{EDF887C0-…}` 先验存在于 HKLM（0.9.0 提权安装），
  InprocServer32 = `C:\Program Files\llm-ime\frontend\LlmIme.dll`。
- `regsvr32 /s`（非提权，既有 HKLM CLSID）：exit **5**（access denied）；HKCU/VirtualStore 落位均 false；
  合并 HKCR 仍可见 live 值。`regsvr32 /u /s`：exit 5，CLSID 仍在。
- `reg delete HKLM\Software\Classes\CLSID\{…}`（非提权）：access denied。
- 全新 CLSID 于 `HKCR\CLSID` 创建（非提权）：access denied ⇒ **非提权 regsvr32 完全写不了
  `HKCR\CLSID`**（pwsh/regsvr32 manifest 无 VirtualStore 回退）⇒ per-user 机制只能是
  `HKCU\Software\Classes` 影子键写入（产品回退路径），而非 regsvr32 成功。
- `InstallLayoutOrTip` 启用：true 且进入 `Get-WinUserLanguageList`；禁用：true 且消失
  ⇒ 键盘 profile 免提权完全可用；`tipWasEnabled=true` 末尾恢复。
- 推论：CurrentUser 覆盖既有 AllUsers 注册 = 影子写入（仅本用户生效）+ 卸载时 HKLM 残留
  （明确列剩余项）；AllUsers（提权）= 原 regsvr32 全量注册；全新用户 + CurrentUser = 影子写入。

## 6. 边界（本机无 UAC/真实输入不可验证项）

- AllUsers 提权链路端到端（RunAs 弹窗、HKLM 侧 regsvr32/RunOnce/Uninstall 键）——仅参数解析与
  失败分支可隔离验证。
- SFX 双击 GUI、交互 prompt 渲染、真实应用中 TSF 宿主加载新 DLL（无真实输入）、explorer 重启副作用。
- live 安装（`C:\Program Files\llm-ime`，pid 6088）全程只读参照。