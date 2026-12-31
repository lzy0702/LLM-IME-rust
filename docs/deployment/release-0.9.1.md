# LLM IME 0.9.1 Release（安装器用户范围与占用文件处理；管理页模型选择与设备真实性；模型矩阵 mnn / cpm5 / dual）

- 版本：0.9.1（x64）
- 源码 commit：main `0e2a331c7b9b14c0b4b3f4d706de3d0d1494ac28`（M25 r11 `4d68207` + M26 `b3198f4` + M27 `0e2a331`）；
  M28 重建运行 commit `97dd8db90902d6ecf28331a57eab2a3bbf7e200b`（wt-28，分支 `feat/release-0-9-1-matrix`）。
- 日期：2026-12-16（北京时间）；构建窗口 22:13:47–22:24:52 +08（wt-28 驱动一次完成）。
- 构建方式：`scripts/build-release-matrix.ps1`（默认 `-Version 0.9.1 -ExpectCommit 0e2a331…`）一次构建、三包共用；
  产物根 `wt-28/dist/release-0.9.1/`（gitignored）。0.9.0 归档（wt-17）保持不动；**M25 r8 候选归档被本重建取代**
  （候选包内脚本早于 r10 卸载修复与 M26；本重建冒烟与验证全部使用本归档内最新脚本）。
- 压缩：7z-zstandard `-t7z -m0=zstd -mx=9`，压目录本身；包根 `checksums.txt`。

## 相对 0.9.0 的变化

### M25（安装器用户范围与占用文件处理）

1. **uninstall.ps1 根因修复**：`GetServerDiscoveryPath` 仅存在于 C++；新增 PS 助手
   `Get-LlmImeServerDiscoveryPath`（`<dataDir>/runtime/server.json`），卸载经 discovery pid 停后端。
2. **-Scope CurrentUser|AllUsers**：默认 CurrentUser = `%LOCALAPPDATA%\Programs\llm-ime`、免提权；
   AllUsers = `%ProgramFiles%\llm-ime` + 提权（`install-sfx.ps1` 仅对 AllUsers 走 RunAs）；
   `-InstallDir` 覆盖默认目录；安装目录写 `install-state.json`，卸载据此恢复 scope。
3. **-LockedFileAction Prompt|KillProcesses|ScheduleAfterReboot|Abort**（默认 Prompt）：占用检测 =
   discovery pid + Restart Manager；覆盖安装 rename-aside 被锁旧文件；ScheduleAfterReboot 走 RunOnce 清理脚本。
4. **卸载入口与幂等**：Uninstall 注册表键（CurrentUser→HKCU，AllUsers→HKLM）；重复卸载幂等；
   用户数据默认保留，`-RemoveUserData` 显式删除。
5. **regsvr32 medium-IL 回退**：非提权 regsvr32 对 `HKCR\CLSID` exit 5 时改写 `HKCU\Software\Classes\CLSID` 影子键。
6. **回归**：CTest `llm_ime_installer_user_scope`（隔离 HKCU/临时根 + 伪造占用文件，17 用例）。

### M26（管理页模型选择与设备真实性）

- 后端：`GET /api/models`（目录 = `backend/model`，ID = gguf 文件名；清单/大小/默认/当前/下次启动）；
  `POST /api/settings {model}` 成员校验（拒绝路径穿越）+ 会话 `backend-launch.env` 镜像 `LLM_IME_MODEL`；
  `POST /api/backend/restart` 幂等重同步镜像；`/api/devices` igpu/npu `available` 改运行时探测（`OpenVinoKindAvailable`）。
- 前端：管理页「模型」卡（当前加载/包默认/外部覆盖徽标、下拉含大小/默认/当前、独立确认重启条）；
  设备下拉仅列运行时可用者（NPU 剔除后显示「本机未检测到」+ 回退提示）。
- 不变量：`settings.model` 唯一真相源，会话 env 为镜像；VBS 最后加载会话 env → 零启动器改动生效。

### M27（softmax 量化结论与基准）

- 产品代码未改：长输入 softmax 仅占单步 1.1–1.7%（AVX2 dispatch trial ratio 0.532、候选等价、端到端低于噪声）；
  bench/profile harness 与文档进 main，不进包。诊断标记扫描口径不变（M24 十项，本包 0 命中）。

## 清单（r6 归档，2026-12-16 22:15–22:24 +08）

| 包 | 模型集合（`backend\model\`） | 默认模型 | 暂存 | 归档大小 | 归档 SHA256 |
|---|---|---|---|---|---|
| `llm-ime-0.9.1-x64-mnn.7z` | MNN-Pocket-0.3B-Instruct-Q4_1.gguf | MNN | 68 文件 / 364,433,687 B | 220,788,313 B | `d5e5fe7dd9b9fa5222358925eff66a31f52bb38296f47b6cf2774145076995ce` |
| `llm-ime-0.9.1-x64-cpm5.7z` | MiniCPM5-1B-Q4_K_M.gguf | CPM5 | 68 文件 / 860,602,891 B | 715,861,113 B | `413b3d731288a956d16143e3d52400271e21dfdc6e022554736ea34469153e9b` |
| `llm-ime-0.9.1-x64-dual.7z` | 两者 | CPM5（`LLM_IME_MODEL` 或管理页/API 可切 MNN） | 69 文件 / 1,052,499,785 B | 892,922,737 B | `b255af96f873ae325a1c1b2225d3925f2e3b92c1a1545e155b2c591d567c2acd` |

注：7z 头含文件时间戳，归档 SHA256/大小随暂存时刻变化；以本表（r6）为准。dual 默认模型 = CPM5，
管理页/API 保存 MNN 后重启即切 MNN（r6 已验证 `save=MNN->loader=MNN`）。

## 模型权重（复用，不入 Git）

| 权重 | 路径 | 大小 | SHA256 |
|---|---|---|---|
| MiniCPM5-1B-Q4_K_M.gguf | `<repo>\model-prep\MiniCPM5-1B\gguf\`（主 checkout，gitignored） | 688,065,920 B | `81b64d05a23b17b34c475f42b3e72fbde62d4b92cc34541f7a8031d0752deafa` |
| MNN-Pocket-0.3B-Instruct-Q4_1.gguf | `<repo>\.tower\worktrees\models\MNN-Pocket-0.3B-GGUF\`（worktrees 级共享缓存） | 191,896,672 B | `a281c127e388b16537fd3f5d31ab32d3f87739e6dc514ac1093c80d9eac8d097` |

## 安装与卸载（0.9.1 语义）

```powershell
pwsh -NoProfile -ExecutionPolicy Bypass -File .\install.ps1 -Execute          # 默认 CurrentUser，免提权
pwsh -NoProfile -ExecutionPolicy Bypass -File .\install.ps1 -Execute -Scope AllUsers   # 提权
pwsh -NoProfile -ExecutionPolicy Bypass -File .\uninstall.ps1 -Execute        # 旧 IME 被加载也可卸载
```

占用文件选项 `-LockedFileAction`（Prompt/KillProcesses/ScheduleAfterReboot/Abort）、`-RemoveUserData`、
`-SkipPrecompile`、`-NonInteractive` 见包内 README「Install/Uninstall」节。

## 测试与验证汇总（r6，北京时间 2026-12-16 22:13–22:25）

- 构建：web（vite，1969 modules）/ ime（VS2022 Enterprise MSBuild Release）/ backend（VS2026 cl 14.52.37025，
  Ninja，`/utf-8 /arch:AVX2 /W4 /WX /EHsc`）。产物：`LlmIme.dll 0108cab1deb8e0bdc3036b0c16842cc8cfe1f530b405eb35fca209f35e5becbc`、
  `llm_ime_backend.exe d499846fd1bfeafb1db5283545e4969e985205451df78683cbc881ea7dc71b0c`。
- ime CTest 全量 13/13；TextService 直跑 pass；diag 标记扫描 0 命中（LlmIme.dll + llm_ime_backend.exe）。
- `installer_user_scope` 直跑 exit 0 + 17 case sections + passed line（`==CASE` 运行时打印 12 条为历史口径，
  cases 13–17 无运行时打印，证据以静态 section 计数 + passed line 为准）。
- backend 回归：run-existing-tests 5/5（dict 708,370 词条 / 40,549 符号、cand、probe、test_client nihao top-1 你好、ctx1）；
  `user_words` T1-T8 PASS 0 failures（T8 init degradation cold 192.2 ms + prompt 0.043 ms，≤300 ms 门）；
  settings / chat_template（124 tokens）/ context 25% retention（trim 636 tokens）均 OK。
- 逐包验证（解压普通路径 + 含空格路径 `%TEMP%\m17 rev sp\…`，均用**本归档内**脚本）：
  - `sha256sum -c` 全 OK（mnn/cpm5 67、dual 68）；diag 扫描 0 命中；模型集/默认模型与 setSpec 一致。
  - 隔离启动族（VBS + 隔离端口/管道/数据目录/注册表）：default / spaced / igpu / npu→cpu / dual `LLM_IME_MODEL` 切换——
    health ok、candidates 28、top1=你好、loader 日志 = 期望模型、restart 往返 ok（旧 pid 退出、后继绑定）。
  - M26 API：`/api/models` 清单/`defaultId`/`isDefault`/`current`/`catalogDir` 全对；`/api/devices` cpu=true、
    igpu=true、npu=false（NPU 运行时剔除）；保存流 `POST /api/settings {model}` → `modelSync.written` → restart →
    后继 loader 日志与 `current.id` = 所选模型（mnn/cpm5 同 ID 保存流；**dual 跨模型 CPM5→MNN**）。
  - `POST /api/quit-for-update?spawn=0` → 进程退出（不重启）。
  - install/uninstall 冒烟（真 regsvr32、CurrentUser、隔离 LOCALAPPDATA/数据目录/HKCU 入口快照恢复）：
    install → `install-state.json` scope=CurrentUser → Uninstall 入口 → uninstall ok（HKLM 侧 COM 残留按预期保留）。
- 过程记录（供评审复核）：r1 驱动在 installer 证据门失败（`==CASE` 12 < 17 旧门）→ r2 改静态 section 门；
  r2 `user_words` T1-T8 exit 1 为负载 flake（直跑复跑 PASS 0 failures；紧门：cold RSS +60.9/64 MB、persist P95 15.8/30 ms）；
  r3 mnn 归档+校验过后后继进程 `/api/devices` 断言失败（探针证明端点正确）→ r3.1 确定性解析+重试+raw body；
  r4 清理期探针残留进程持 `openvino.dll` 致 `Remove-Item` 拒绝（杀残留后重跑）；r5 mnn 验证全绿后 finally
  `Stop-Process` 撞 quit 后 terminating-state pid → r4 commit 加 `SilentlyContinue`；r6 全程绿。

## 边界（本机无 UAC/真实输入，需用户在电脑前人工验证）

- AllUsers 提权链路端到端（RunAs 弹窗、HKLM 注册/RunOnce/Uninstall 键）。
- SFX 双击 GUI、交互 prompt 渲染、真实应用中 TSF 宿主加载新 DLL（无真实输入）。
- live 安装目录与 live 后端全程只读参照；live HKLM 注册未被改动（冒烟/回归用影子键与快照恢复）。

## 升级注意事项

- 0.9.0 → 0.9.1：`scripts/quit-for-update.ps1 -Execute`（停 live 后端、切走 IME）→ 解包后 `install.ps1 -Execute`
  （默认 CurrentUser 免提权；AllUsers 需提权/SFX 双击）→ `quit-for-update.ps1 -Reenable`。
  用户数据（会话 data dir 与 `%LOCALAPPDATA%\llm-ime`）默认保留。
- 模型切换：管理页「模型」卡（M26）或 `backend\backend-launch.env` 写 `LLM_IME_MODEL=<包内 gguf>` 后重启后端；
  dual 默认 CPM5。
- M25 r8 候选包（`178b9e67…` / `c00eece3…` / `9ebff8a9…`）已被本重建取代；勿与 r6 归档混装（脚本代际不同）。
- 残留清理：安装器不清理包目录之外的 gguf/CUDA DLL；覆盖安装 0.8.0 或旧 live 目录时旧 CUDA DLL/旧模型可能遗留，
  需用户手动确认清理；包内仍不含 CUDA/PDB。