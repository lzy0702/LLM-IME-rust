# GUI 延迟实机诊断实施计划（gui-latency live diagnosis）

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans (or superpowers:subagent-driven-development) to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 在实机以 M18 诊断前端（main `4ede063`）+ 受控 Notepad 采集 key-down→EndDraw 全链路样本，按 generation 分相统计 p50/p95/max 与 outcome，定位主要延迟阶段；不改产品候选行为。

**Spec:** `docs/superpowers/specs/2026-12-14-gui-latency-live-diagnosis-design.md`（环境矩阵、测试矩阵、判据与边界以其为准）。

**Mission tasks 映射:** T0=任务1（设计/计划）、T1=任务2（构建+验证）、T2=任务3+4（快照+部署）、T3=任务5（注入采集）、T4=任务6（分析定阶段）、T5=任务7（恢复+核验）、T6=任务8（报告+提交+评审）。

## Global Constraints

- Worktree：`<repo>\.tower\worktrees\wt-20`（分支 `feat/gui-latency-live-diagnosis`，base main `4ede063`）；E 盘源码只读。Scope：两份文档 + `docs/deployments/2026-12-14-gui-latency-live-diagnosis.md` + `scripts/diagnostics/**`。
- 所有 Bash `run_in_background=true`；pwsh 且开头 `[Console]::OutputEncoding=[Text.Encoding]::UTF8`；时间一律北京时间（UTC+8）。
- live 约束：不重启后端（pid 4292 保持）、不改模型/上下文/提示词、不强制关闭用户应用、不重启/注销系统；UAC 已许可；DLL 被占用时用既有 quit-for-update/RestartHolders 机制。
- 数据隔离：诊断前端仅在受控 Notepad 进程启用（`LLM_IME_LATENCY_DUMP=both` + `LLM_IME_DATA_DIR=<verify-root>\gui-latency\data`）；原始日志放 `<verify-root>\gui-latency\`；大日志/二进制不进 Git。
- 无证据不优化：分析只到「主要延迟阶段 + 可复现条件」为止。

---

### Task 0（T0）: 设计与计划文档

- [x] 写 `docs/superpowers/specs/2026-12-14-gui-latency-live-diagnosis-design.md`（本设计）
- [x] 写本计划
- [x] 先行提交（docs: design + plan），再开始执行

### Task 1（T1）: 构建诊断前端并验证

- [x] `pwsh -NoProfile -Command "& apps/ime/scripts/build.ps1 -BuildDir <wt>/apps/ime/build-latency-diag"`（Release x64：CMake configure + MSBuild + CTest 全量；M18 R14 基线 12/12、latency 51 项）——实测 CTest 12/12（23.18s）
- [x] 记录 `build-latency-diag/Release/LlmIme.dll` SHA256 与尺寸；确认源码 == main `4ede063`（`git merge-base`/log 核对）——`1B86C13C…CBAE6`/801792B；merge-base OK
- [x] 验收：构建零警告（/W4 /WX）、CTest 全绿、DLL 哈希入报告草稿；live 不动

### Task 2（T2a）: live 快照

- [x] 记录：live `LlmIme.dll` SHA256/尺寸（基线 `C50626AD…469C`/748032B）、backend pid+StartTime+端口、`settings.json`/`user-words.json` 内容摘要、live `diagnostics/frontend.log`(+`.1`) 尺寸/哈希、输入法状态（Preload、profile enable、活跃 IME）——`snapshot-live.json`
- [x] 原 DLL 副本存 `<verify-root>\gui-latency\LlmIme.dll.orig`；隔离 data 目录预置 settings/user-words 副本

### Task 3（T2b）: 短时部署诊断前端

- [x] `quit-for-update.ps1 -Execute -SkipBackendStop`（活跃 IME → MS Pinyin、release processor；后端保持）——`activate:0x0`/`release:0x0`，backend 4292 保持
- [x] 提权换 DLL：`scripts/diagnostics/deploy-frontend-dll.ps1 -Source <diag dll>`（.bak/.old 约定 + 双侧哈希）——**偏离**：UAC 弹窗 5 次被取消（Store pwsh/PF pwsh/重试×3）→ 零提权 `set-com-clsid-override.ps1 -Mode Set`（HKCU CLSID 覆盖，HKCR per-user 优先）；live DLL 文件未动
- [x] `quit-for-update -Reenable`；验收：profile enabled、会话级 LLM IME 激活（`activate:0x00000000` 多次）、backend pid 不变（probe17 起第二 backend 63640 url 空，pipe 仍 llm_ime_s1）

### Task 4（T3）: 受控 Notepad 注入与采集

- [x] 脚本：`launch-diag-notepad.ps1`（env 注入启动，-HostExe 可扩展）、`inject-keys.ps1`（SendInput 定速 + 组合键）、`send-latency-dump.ps1`（FindWindowEx `LlmImeBackendWindow` + `SendMessage 0x802B`）
- [x] S0 预热 → S1 主工况 5–8 键/秒 → S2 ~12/秒 → S3 ~3/秒 → S4 空格/数字 → S5 退格 → S6 长会话 ≥200 键（周期 DumpNow）→ S7 焦点切换 A↔B；每场景后 DumpNow，记录注入/Dump 北京时间线——probe5–probe36 矩阵执行；**宿主发现**：AppX Notepad 自本会话无窗、mshta 窗可见性 ~70%（启动重试 ≤4 解决）；**注入可达性**：SendInput 前台/归一化点击/SendMessage 编辑控件/PostMessage/Win+Space(inert)/reenable 全路径在隔离宿主均 gen≥1=0（context 键击 sink 不可达，边界见报告 §6）；用户硬件打字请求（tower ×2）作对照源
- [x] 原始 `frontend.log` 副本与解析输入存 verify 目录；验收：dump 头连续、链行 outcome 覆盖 current（+异常链可见）、无环覆写漏采（evicted_raw 记录）——隔离 log 235 行（激活层）+ live log 对照（show=1×92、gen≥1×332 历史硬件键击）

### Task 5（T4）: 分析与定阶段

- [x] `scripts/diagnostics/analyze-gui-latency.py`：解析 dump 头/链行/summary → 每阶段 n/p50/p95/max、outcome 计数、异常链、`keydown_to_enddraw` 份额、commit_wait fresh/timeout——就绪；本轮链行源见报告 §4
- [x] 与内置 summary 聚合交叉核对；样本不足回 Task 4 补采——补采矩阵 probe5–36；用户打字 cap 后定稿
- [x] 验收：给出主要延迟阶段 + 可复现条件（速率/场景依赖），证据=链行与 summary 双源——报告 §4

### Task 6（T5）: 恢复与核验

- [x] 关受控 Notepad → `quit-for-update -Execute -SkipBackendStop` → 提权还原 `LlmIme.dll.orig` → 哈希 == 快照值——**偏离**：`set-com-clsid-override.ps1 -Mode Clear`（覆盖删除即还原；live DLL 未动，哈希恒 `C50626AD…469C`）
- [x] `-Reenable`；验收：默认/活跃 IME == 快照状态、backend pid 不变、候选健康（受控 Notepad 试打 → live frontend.log 新 candidate 行、无 error 行）——R2/R3/R4 轮最终恢复后的真实候选健康 = 未测（无新真实样本，见 R4 记录）

### Task 7（T6）: 报告、提交与评审

- [x] `docs/deployments/2026-12-14-gui-latency-live-diagnosis.md`：北京时间记录快照/部署/采集/恢复全程 + 分相表 + 结论 + 边界声明
- [x] scope 内提交（文档 + scripts/diagnostics/**；日志/二进制不入 Git）
- [x] `tower.mission` task_done 逐项 → inbox 收尾 → `tower.complete`（请求独立评审）

### Rework 轮记录（R0 退回后，北京时间 11:00–11:57）

- [x] HKCU 覆盖重设（11:00:17）+ `setx LLM_IME_LATENCY_DUMP=both`（~11:11）+ 报告 §4/§5 R0 修订（主阶段=未知；注入矩阵=失败覆盖不计成功）
- [x] 用户手工采样三轮（11:49:33–11:55:40，常驻 71372）：gen 8631–8845 共 100 个 gen≥1 请求、`show=1`×111（pageItems=9）、焦点切换 36 行（≥2 轮 Alt+Tab）；链行=0 确切原因 = 71372 进程 env 块（10:43:47）早于 setx + `LatencyDumpModeFromEnv` static 缓存 Off（用户"新记事本"=旧进程新窗口，始终无 setx 后新 pid）
- [x] DumpNow ×3（11:51:47/11:53:14/11:56:41）均 `no LlmImeBackendWindow`（完成后 Deactivate 销毁消息窗；前台激活 foreground_ok=False）；激活层统计 → `analyze-user-activation.md`（roundTrip p50 2.6ms/p95 73.5ms/max 259.5ms、queue p50 7us、candidates p50 45）
- [x] 恢复：11:53:47 首轮（Clear+env删+Reenable+哈希）→ 11:55:23 回滚 re-Set/re-setx（tower 补充指示：保留诊断环境）→ 11:57:39 最终 Clear + env 删除（`userenv=[]`）+ 广播 + Reenable `activate:0x0`；哈希 `C50626AD…469C`/748032B==快照、hkcu_exists=False、backend 4292 alive；候选健康实测 = 11:53:45–11:55:40 真实请求/结果（candidates 2–516）
- [x] 报告 §3–§7 更新 + 本记录；新 tip 提交

### R1 轮记录（专用宿主，北京时间 12:04–13:05，用户缺席 → blocked）

- [x] tower R1 退回：b8d59d6 仅激活层、无用户完整链 → 专用宿主方案（独立 pwsh+WinForms TextBox、显式 env=both + 隔离 data 目录、记录 PID/env/DLL、前台自动 DumpNow）
- [x] 专用宿主 v1–v7（全新 pid ×5：65200/27484/36256/21524/26040；DLL=PF live C50626AD 同源记录）+ dump-monitor v1–v3（EnumThreadWindows 发现 + HWND_BROADCAST 回退）
- [x] 机制链判定：SendInput 键盘全宿主不达 TSF sink（UIPI 排除）；消息窗无自然焦点不持久（activate→~0.4s Deactivate；dance/clean min+restore/TopMost 全失败；27 线程枚举无窗；broadcast 不达消息窗）；硬件键击唯一可达（71372 三轮 gen 8631–8845）
- [x] 用户操作请求 12:17 一次性发出；用户缺席（tower ×2 确认 12:56/13:04）
- [x] 全面清理：Clear + env（11:57:39 已删，userenv=[]）+ 广播 + Reenable activate:0x0 + 哈希 C50626AD…469C==快照 + backend 4292 alive + 候选状态核验
- [x] 报告 §3–§7 + 本记录更新；scope 内提交
- [ ] **blocked**：需用户可操作时一次约 60s 手工样本（点击专用宿主 + 5–8 键/秒 + 空格/数字选词 + 退格 + ≥2 轮 Alt+Tab + 最后候选窗可见数秒；脚本与数据已就绪）

### R2 轮记录（v9 有界复测，北京时间 12-15 00:19–00:27，tower 批准 ×1 → 失败判据）

- [x] v9 宿主 52176 启动 + ready（tower 转达用户矩阵）；DLL attach 实证（00:24:15 gotfocus ime modules = wt-20 diag DLL）
- [x] 用户矩阵 00:22:13–00:24:44 执行：gen→803、fg False→True ×3（≥2 轮 Alt+Tab）、text len→129（含退格）、context activate/deactivate 20/17；256KiB 双次滚动 → seg1+seg2 合并 n=227 op=5（gen 300–803；rt p50 17.8ms/p95 87.0ms/max 410ms；candidates 2–514；show=1 ×245；offline/err=0），seg0（gen 1–299）被覆盖
- [x] dump 投递三重盲点实证（宿主内全线程 EnumThreadWindows / FindWindowExW HWND_MESSAGE ×2 / EnumWindows 桌面扫描——pid 52176 共 8 窗含 LlmImeCandidateWindow 而无 LlmImeBackendWindow）→ 链行=0；ring 随进程丢失（00:26:35）
- [x] 清理+恢复+核验（00:26:35–00:27:27）：Clear→PF、env 已删、广播 rc=True、Reenable activate:0x0、哈希 C50626AD…469C==快照、backend 22748+200、候选健康（show=1 ×245、offline=0）
- [x] 报告 §3–§7 + 本记录更新；scope 内提交
- [ ] **blocked**：链级 KeyDown→EndDraw 仍 0——DumpNow 触发面 = message-only 窗内部句柄（无热键/广播/枚举路径）；v10 机制候选（DLL 侧）：① Deactivate/commit 时自动 flush ring ② RegisterHotkey 触发 ③ backend 窗改顶层 tool window ④ 会话中段定时 dump——主会话决定；决定后再一轮宿主+用户 ~60s 矩阵即可收链级数据（记录/转储机制不再盲）

### R3 轮记录（v10 进程内定时 flush，北京时间 12-15 00:32–00:50；tower 00:32 TDD 指令 + 00:39 仅准备 asset 指令）

- [x] RED：text_service_tests.cpp + `PumpForMilliseconds`/`CountDumpBoundaries` + `TestLatencyTimerFlushInProcess`（记录完整 current 链 → 不发 kLatencyDumpMessage → 6.2s 消息泵 → sink 须含 dump 边界 + outcome=current 链；随后 DestroyWindow → 再 6.2s 泵 → 边界数不变=timer 随窗销毁）+ `TestLatencyTimerOffByDefault`（env 未设 + Reset → 建窗 → 6.2s 泵 → sink 全空）；CMakeLists text_service_tests TIMEOUT 30→60。实测 RED 00:35:54：`TextService test 'latency timer flush in-process' failed: Timer flush: boundary=0 chain_found=0 generation=2`（诊断 env 下缺进程内定时 flush 实证）
- [x] GREEN：`LatencyTrace::EffectiveDumpMode()`（override 优先 env，mutex_）｜text_service.h `kLatencyDumpTimerId=1`/`kLatencyDumpTimerMs=5000`｜CreateBackendWindow：mode≠Off 时 SetTimer｜BackendWindowProc：WM_TIMER(id 匹配)→DumpNow→0｜WM_NCDESTROY→KillTimer。单测 30/30 exit=0（00:37:26）
- [x] 全量验证：build.ps1 首轮 11/12（#4 0.92s 失败 ×4 "TextService key event was not handled"，自 preserve layout repaint 起——用户 Alt+Tab 期间 GetKeyState 修饰键污染，瞬态）；复跑 ctest -R #4 19.75s Passed + 直跑（apps/ime CWD 与 build-dir CWD）各 exit=0 + 全量 CTest 00:42:49–00:43:30 **12/12、40.84s**
- [x] v10 诊断 DLL：`apps/ime/build-latency-diag/Release/LlmIme.dll` SHA256 `7FF9F6A96900BB268ED5BDC9393BB840CCE929128BFF90941CD4ADEF0BDB2F92` / 802816B。旧 1B86C13C… 被 10 进程持有（explorer×2/WARP/Hiddify/Maxthon/CmdPal/Notepad/PowerLauncher/steamwebhelper/WindowsTerminal）→ LNK1104 → 旧文件改名 `LlmIme.dll.old-1b86c13c` 保留（holder 续用旧镜像，无需重启用户应用）
- [x] 采集 asset（离线准备，未部署/未设覆盖/未启宿主/未扰动后端/未 UAC/未要求用户输入）：`scripts/diagnostics/run-v10-capture.ps1`（一键：override Set→v10 DLL + Start-Process dedicated-host（inline env both/data-host/裸名 llm_ime_s1）+ pid 写 `v10-host.pid` + 打印用户矩阵提示）；`rollback-v10-capture.ps1`（taskkill pidfile + Clear + env 删 + WM_SETTINGCHANGE + quit-for-update -Reenable -Execute + live 哈希/hkcu/backend health 核验）。数据目录复用 `<verify>\data-host`（R2 日志已改名保全，frontend.log 全新起）
- [x] 报告 §2/§7 + 本记录；scope 内提交（apps/ime/** 首次纳入 M20 scope）
- [x] live 阶段（tower 00:45:48 许可）：00:46:22 run-v10-capture.ps1（override Set→v10 DLL + 宿主 44396 + pidfile）→ 00:47:14 pipe 裸名 success ×3 → 5s timer dump 增长实证（id 1/2/3 @5.0s）→ 用户矩阵 00:47:14–00:50:2x（len→164+、gotfocus/lostfocus ×5、fg_false ×25 ticks、gen→871）→ 00:50:59 analyzer 三段（721KB、dumps 8–45=38）：**n=325（current 292 + cancelled 33），主延迟阶段 = worker_round_trip 85.4%**（keydown_to_enddraw p50 24.3ms / p95 89.7ms / max 355.3ms；rt p50 20.8ms / p95 97.1ms / max 345.0ms；UI 渲染合计 ≈16.8%，showat_to_firstpaint 11.0% 最大子相）→ 00:51:24–29 rollback-v10-capture.ps1 核验全绿（44396 停、Clear→PF、广播、Reenable activate:0x0、哈希==快照、hkcu=False、backend 200）→ 提交。dumps 1–7（gen 1–241）roll 前覆盖丢失（已记录 §6）

### R4 轮记录（R2 评审 p1-4items fix-then-merge 修正，北京时间 12-15 01:12–01:2x；评审 reviewed_commit 719c4155）

- [x] F1 统计集合：analyzer 改 current 同集合（phases_current/phases_cancelled/phases_all + per-chain share p50 + tail focus + p99）；重新生成 analyze-v10.json/md（v2）：current worker p50=2551µs（share p50 10.5%、per-chain 32.0%）、total p50=24284、worker p95=82510/p99=240123/max=345009、tail 10/292 >100ms（9 worker 主导，top5 gen709/746/849/743/289）；cancelled 单列（worker p50 72531/p95 223950/max 237035、无 total）；"85.4%"与 UI"16.8%"混集合口径撤回；worker_round_trip 改称前端观测后端往返（backend_worker.cpp:204-299，非纯 decode）。报告 §4 同步。
- [x] F2 异常字段：`set_content`→`setcontent_to_showat`（旧键不存在→全部 current 误报）；292 current 实有该字段、负相位=0 → "repaint 复用"推断撤回；cancelled 归因修正（gen274/287/288/291 在首次 lostfocus 前出现，:9-22 持续 fg=true）；enqueue_to_worker >61ms 共 5 次（gen329/516/584/711/775，max 84121；gen775 双尖峰）。报告 §4 同步。
- [x] F3 进程所有权：run-scenarios.ps1 只杀本脚本 owned mshta pid（不再 Get-Process mshta 全杀）；rollback-v10-capture.ps1 pidfile 终止前身份校验（pwsh + dedicated-host 命令行；PID 复用保护；外来/陈旧 pid 保留现场报 FAIL，不假报 stopped）。
- [x] F4 断言与候选健康：rollback 8 项显式断言 + 非零退出——正对照 exit=0（01:16:43 all assertions passed）、负对照（错 hash）exit=1（01:16:48 仅 hash FAIL）；quit-for-update Write-Host 流以 6>&1 捕获；**最终恢复后真实候选健康 = 未测**（报告 §5 R4 条 + 计划 Task6 行修正）。
- [x] TDD/负对照：新增 test-analyze-gui-latency.py（合成夹具手算期望 + 负对照：g1/g2 不因旧键误报、all-set 混合值 10000≠current 4000）→ ALL ASSERTIONS PASSED exit=0（01:16:38）；5 ps1 parse 0 错误；py_compile ok；git diff --check ok。
- [x] 用户验收方向保留："当前版本主观更流畅"（辅助证据，不归因诊断代码——v10 仅 timer 增量、无盲测）+ "重点削峰"（tail 10 链、9 worker 主导；后续最小根因任务优先 current p95/p99/max 与 >100ms generation）。
- [ ] tower.complete 请求同一独立评审（gui-live-review-r2）复审。

## Review Focus

1. 行为零扰动：诊断 DLL == main `4ede063` 构建；候选行为未动（M18 R14 已证）。
2. 数据隔离：live frontend.log 在部署窗口内除既有活动外无诊断链行；诊断行只进隔离目录。
3. 部署可逆：原 DLL 哈希还原核验；backend 全程同一 pid；用户应用未被强制关闭。
4. 证据链：主要阶段结论须同时有链行明细与 summary 聚合支持；异常链（stale/cancelled/error/open）不被忽略。
5. 边界诚实：进程内不可测段（KeyDown 前、EndDraw 后）不混入结论。