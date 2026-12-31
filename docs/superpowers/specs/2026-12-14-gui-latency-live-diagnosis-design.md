# GUI 延迟实机诊断设计（gui-latency live diagnosis）

日期：2026-12-14（北京时间）。Mission M20，分支 `feat/gui-latency-live-diagnosis`（base main `4ede063`）。

## 1. 问题与目标

用户原话要点：候选选择效果还可以，GUI 响应偏慢、跟不上键击速率（5~8 键/秒），做不到每次键击立刻响应；模型 decode <30ms。M18（`4ede063`）已合入全链路计时 `latency_trace`（默认 Off、显式 DumpNow、`kLatencyDumpMessage` 触发、`LLM_IME_LATENCY_DUMP=off|chains|summary|both`）。

目标：**用实机数据定位 key-down → 候选首次可见（EndDraw）链路中的主要延迟阶段**。尚未确诊——不得按「后端响应慢」或「渲染慢」任一假设直接修复；无证据不改产品候选行为。主会话 auto 模式已定方案：**受控 Notepad 测试进程 + 短时诊断前端部署 + 恢复原前端**。

## 2. 数据来源与机制（M18 已验证语义）

- 埋点事件（µs、steady_clock、每事件带 PID/TID/generation/scope）：KeyDown →（提交键 CommitWaitStart/End，250ms `kCandidateRefreshWait`）→ Enqueue → WorkerDequeue/WorkerStale/WorkerEnd → ResultPosted → ResultsDispatch → ResultsApply(current/stale/cancelled/error) → SetContent → ShowAt → FirstPaint → EndDraw。
- 转储：`DumpNow()` 显式快照环形缓冲（8192 事件，满则覆写计 `evicted_raw`），按 (scope, generation) 关联；管线相位 first-wins、渲染相位按完整周期 last-wins/primary=首次可见响应；报告头 `LLM IME latency dump id=N events=M retained_events=K open=O evicted_raw=E late_terminal=L`，chains 模式每 terminal 组一行 `LLM IME latency chain ...`，summary 模式输出 outcome 计数与每阶段 n/p50/p95/max（nearest-rank）。
- 触发：向 IME backend 消息窗口（类名 `LlmImeBackendWindow`，message-only）发送 `kLatencyDumpMessage = WM_APP+43 = 0x802B`；输出经 `WriteDiagnostic` 写入 `LLM_IME_DATA_DIR`（默认 `%LOCALAPPDATA%\llm-ime\sessions\<win-session>\`）下 `diagnostics/frontend.log`（256KiB 滚动）。
- 阶段（链行字段）：`keydown_to_enqueue`、`enqueue_to_worker`（queue）、`worker_round_trip`、`worker_to_posted`、`posted_to_dispatch`（UI 消息等待）、`dispatch_to_setcontent`、`setcontent_to_showat`（布局定位）、`showat_to_firstpaint`（绘制调度）、`firstpaint_to_enddraw`（D2D 绘制）、`keydown_to_enddraw`（全链路）、`commit_wait`（全局聚合，fresh/timeout）。

## 3. 环境方案

### 3.1 受控测试进程（数据隔离）

- 新启动隔离 Notepad（不注入用户既有窗口/文本）；进程环境：
  - `LLM_IME_LATENCY_DUMP=both`（链行 + summary 一次采齐；off 可作静默对照）。
  - `LLM_IME_DATA_DIR=<verify-root>\gui-latency\data`：diagnostics/frontend.log 落在隔离目录，**live frontend.log 不被诊断写入**；预置 live `settings.json`、`user-words.json` 副本保持 UI/词库保真（fontSize=22、jianpin、pageSize=9）。
- 后端不动：live `llm_ime_backend.exe` pid=4292（2026-12-13 22:28 起）、pipe `\\.\pipe\llm_ime_s1`、HTTP 40001；不重启、不改模型/上下文/提示词。诊断 Notepad 的 TextService 经默认 pipe 名连同一后端。
- 合成键击（SendInput VK+scan）注入新 Notepad：中文拼音串，覆盖 5–8 键/秒连续输入、空格/数字选词、退格、长会话（≥200 键 + 周期 DumpNow）、焦点切换（两台受控 Notepad A↔B）。避免采集真实用户文本。

### 3.2 短时诊断前端部署（既有受支持更新路径）

- 快照：live `LlmIme.dll`（SHA256 `C50626AD…7DFF469C`，748032B）、backend pid/启动时间、settings.json、user-words.json、live frontend.log 尺寸/哈希、输入法注册状态（Preload 1=0804/2=0409、profile enable）。
- 部署顺序（不重启后端、不强制关用户应用、不重启/注销系统；UAC 已许可）：
  1. `scripts/quit-for-update.ps1 -Execute -SkipBackendStop`：会话级切活跃 IME 至 MS Pinyin、release LLM processor（宿主卸载 TSF 文本服务；`-SkipBackendStop` 保持后端）。
  2. 提权换 DLL（沿用 install-dll 约定：`LlmIme.dll.bak-<stamp>` 备份、mapped image `.old-<stamp>` 移开、新 DLL 就位、双侧 SHA256 核验）；诊断 DLL 由 main `4ede063` 在隔离 `apps/ime/build-latency-diag` 构建。
  3. `quit-for-update.ps1 -Reenable`：重新启用并会话级激活 LLM IME。
- 采集结束后逆序恢复：关受控 Notepad → quit-for-update（-SkipBackendStop）→ 提权还原原 DLL（哈希核验 == 快照值）→ `-Reenable` → 候选健康核验（受控 Notepad 试打，live frontend.log 出现新 candidate 活动行）。
- 占用注意：用户既有应用（Chrome/explorer 等）仍映射旧 DLL，按约定保持旧镜像至其退出；不强杀。若 quit-for-update 报告 holder 阻塞文件替换，用 `-RestartHolders`（Restart Manager 仅重启 holder）而不强杀桌面进程。

## 4. 测试矩阵（每场景独立记录，样本不足则补采）

| 场景 | 内容 | 目的 |
| --- | --- | --- |
| S0 | 启动预热（session/warmup/首批候选，generation 0 不计链） | 建立链路基线 |
| S1 | 主工况 5–8 键/秒（~150ms/键，多组拼音+空格提交） | 用户实际速率下的分相 |
| S2 | 对照 ~12 键/秒（~80ms/键） | 速率敏感性/排队饱和 |
| S3 | 对照 ~3 键/秒（~300ms/键） | 低端对照、stale/cancelled 少发 |
| S4 | 空格提交 + 数字选词 | commit_wait fresh/timeout、选词路径 |
| S5 | 退格编辑后重打 | KeyDown/代次推进、取消链 |
| S6 | 长会话 ≥200 键，周期 DumpNow | 环容量/evicted_raw、长会话漂移 |
| S7 | 焦点切换 A→B→A（两台受控 Notepad） | scope 隔离、跨窗口一致性 |

DumpNow 时机：每场景段落后显式触发（消费 terminal 组，避免环覆写）；`both` 模式链行与 summary 同收。

## 5. 分析与判据

- 解析隔离 frontend.log 的 dump 头/链行/summary 行 → 每 generation 链 + 跨 dump 汇总（terminal 组不重复）。
- 每阶段 n/p50/p95/max（与 summary 内置聚合交叉核对）；outcome current/stale/cancelled/error/open 计数与异常链（负相位、缺失阶段、repaints）明细。
- **主要延迟阶段** = 占 `keydown_to_enddraw` 中位数份额最大的相位；`commit_wait` 为 250ms 提交等待策略项，单列对照（fresh/timeout 比例），不计入管线阶段排名。
- 时间戳 UTC → 报告换算北京时间（UTC+8）。
- 边界（沿 M18）：KeyDown 之前（硬件→TSF 投递、UIA）与 EndDraw 之后（D2D present→DWM 合成→扫描线）进程内不可测，仅作口径声明；`showat_to_firstpaint` 后到实际像素仍有 DWM 帧延迟。

## 6. 产物与交付

- 脚本（scripts/diagnostics/，pwsh UTF8 + python 分析）：deploy/restore DLL 换装、诊断 Notepad 启动、SendInput 定速注入、DumpNow 触发、日志解析统计。
- 原始数据：`<verify-root>\gui-latency\`（隔离 frontend.log 副本、解析输出、注入/Dump 时间线），不进 Git。
- 报告：`docs/deployments/2026-12-14-gui-latency-live-diagnosis.md`（北京时间）：环境快照、部署/恢复记录、DLL SHA256、各场景分相表、主要延迟阶段结论与可复现条件、后续建议（是否另立优化任务）。
- 提交仅 scope 内：设计/计划/报告 + scripts/diagnostics/**；大日志与二进制不进 Git。

## 7. 非目标

- 不改候选/取消/250ms 等待/候选窗口产品行为；不做未经证据支持的优化；不动后端与模型配置。