# GUI 延迟全链路诊断（gui-latency instrumentation）实施计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans (or superpowers:subagent-driven-development) to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking. 实施遵循 superpowers:test-driven-development：先写失败测试，再实现。

**Goal:** 为「键击 → 候选渲染」全链路加低开销诊断计时：同一 generation/PID/TID、单调时钟（steady_clock，µs）记录 key-down、enqueue、worker start/end、backend result posted、HandleBackendResults、SetContent、ShowAt 与首次 WM_PAINT/EndDraw；覆盖 current/stale/cancelled/error 候选；区分 queue、roundTrip、UI 消息等待、布局定位与绘制各段；内存缓冲 + 显式转储/可读摘要。**只加诊断，不改候选行为**：250ms 提交等待（`kCandidateRefreshWait`）、取消语义、BackendWorker 串行、pipe 取消≠模型计算取消，全部保持不变。

**背景（用户原话要点）：** 输入 5~8 次/秒、decode <30ms 情况下 GUI 跟不上键击。已有日志：49 个可见候选 queue p50 0.007ms / p95 0.030ms / max 1145.997ms，roundTrip p50 1.049ms / p95 3.951ms / max 19.998ms；SetContent→ShowAt 仅 6 组 6–21ms；62 次 show=1 对应 163 次 window show/position；取消/stale 成功结果不落日志；缺 key-down 与 WM_PAINT 时间。不预先认定 DWrite/accessibility/诊断 I/O/后端是根因。

**Architecture:** 新增 `llm_ime/latency_trace`（头 + 实现 + 测试）：`LatencyTrace` 类持固定容量原始事件环（8192 条）与按 generation 聚合的链记录（活动链上限 256、已完成链滚动窗口 512），事件写入仅 `steady_clock::now()` + mutex 追加，**不做每事件文件 I/O**；链终结时按 `LLM_IME_LATENCY_DUMP` 环境模式（`chains` 默认 / `summary` / `both` / `off`）经既有 `WriteDiagnostic` 一次性转储（每链一行或聚合摘要），`off` 时纯内存。埋点为纯旁观调用：`BackendWorker::RequestCandidates/Run`（enqueue、worker dequeue/stale/end）、`TextService::HandleKeyDown/EnqueueBackendResult/HandleBackendResults/UpdateCandidateUI`（key-down、250ms 等待、posted、dispatch、apply、SetContent 代次）、`CandidateWindow::SetContent/ShowAt/WM_PAINT`（内容代次、定位、首次绘制/EndDraw）。

**Tech Stack:** C++20 / MSVC（/W4 /WX），Windows TSF + D2D/DWrite；测试为独立 exe（exit 0 = pass，`Require` 模式），构建走 `apps/ime/scripts/build.ps1`（VS2022 + CMake + MSBuild + CTest）。

**Spec:** mission M18 Context（用户原话 + tower 附加指令）。无独立 spec 文件；裁决点以 mission 原文为准。

## Global Constraints

- 只改 `apps/ime/src/**`、`apps/ime/include/**`、`apps/ime/tests/**`、`apps/ime/CMakeLists.txt` 与本计划文档。
- 不改候选/取消/提交等待行为：`WaitForCandidateRefresh` 250ms、`BackendWorker::Run` 串行与 stale-skip、`CancelOutstanding` 均原样；埋点不得改变任何返回值或时序语义（除 µs 级计时本身）。
- 不改 live：不安装、不替换 `C:\Program Files\llm-ime` DLL、不重启后端进程；隔离构建目录 `apps/ime/build-latency-diag`（`.gitignore` 已覆盖 `build-*/`）。
- 所有 Bash 后台（`run_in_background=true`）；PowerShell 一律 `pwsh` 且开头 `[Console]::OutputEncoding=[Text.Encoding]::UTF8`；汇报时间用北京时间（UTC+8）。
- 时间单位一律 **µs（微秒，整数）**，时钟为 `std::chrono::steady_clock`（Windows 上即 QPC，单调），基准 epoch = `LatencyTrace` 实例构造时刻；`t = duration(us, tp - epoch)`。
- 事件关联规则（写入转储头/摘要头）：**generation 为主键**；每条事件带 PID/TID；链行输出 worker/UI 两侧 TID 供跨线程对照。
- MSVC `/W4 /WX`：新增代码零警告。

## 事件与数据结构（接口契约）

### 事件枚举（`llm_ime/latency_trace.h`）

| 事件 | 埋点位置（线程） | generation | detail |
| --- | --- | --- | --- |
| `KeyDown` | `TextService::HandleKeyDown` 入口（UI，`test_only=false`） | 入口时 `input_.generation()` | `wparam` |
| `CommitWaitStart` / `CommitWaitEnd` | 空格/数字 250ms 等待前后（UI） | 等待时 `input_.generation()` | End 时 fresh=1 / timeout=0 |
| `Enqueue` | `BackendWorker::RequestCandidates` 入队后（UI） | 请求 generation | — |
| `WorkerDequeue` | `BackendWorker::Run` 出队后（worker） | 请求 generation | — |
| `WorkerStale` | `Run` 代次不符跳过分支（worker） | 请求 generation | — |
| `WorkerEnd` | `Run` 结果构造后（worker） | 结果 generation | ok=0 / error=1 / cancelled=2 |
| `ResultPosted` | `TextService::EnqueueBackendResult`（worker 回调线程） | 结果 generation | bit0=cancelled, bit1=error |
| `ResultsDispatch` | `TextService::HandleBackendResults` 入口（UI） | 批内首个 Candidates 结果 generation（无则 0） | 批大小 |
| `ResultsApply` | 逐 Candidates 结果应用后（UI） | 结果 generation | current=0 / stale=1 / cancelled=2 / error=3 |
| `SetContent` | `CandidateWindow::SetContent`（UI） | `content_.generation`（新增字段） | `total_count` |
| `ShowAt` | `CandidateWindow::ShowAt` 入口（UI） | `content_.generation` | — |
| `FirstPaint` | `WM_PAINT` 入口且 pending 置位（UI） | pending generation | — |
| `EndDraw` | 同次 `WM_PAINT` 的 `OnPaint()` 返回后（UI，EndDraw 已完成） | pending generation | — |

### 记录与链

```cpp
struct LatencyTraceRecord {           // 原始事件（环形缓冲）
  LatencyTraceEvent event;
  std::chrono::steady_clock::time_point at;
  std::uint64_t generation;
  std::int64_t detail;
  DWORD thread_id;
};

enum class LatencyChainOutcome { Open, Current, Stale, Cancelled, Error };

struct LatencyChain {                 // 按 generation 聚合
  std::uint64_t generation;
  LatencyChainOutcome outcome = LatencyChainOutcome::Open;
  std::uint64_t key_down_detail = 0;  // wparam
  bool commit_wait_fresh = false;
  // 各阶段时间戳（µs since epoch，-1 = 缺失）：
  std::int64_t key_down_us, commit_wait_start_us, commit_wait_end_us,
      enqueue_us, worker_dequeue_us, worker_end_us, result_posted_us,
      results_dispatch_us, results_apply_us, set_content_us, show_at_us,
      first_paint_us, end_draw_us;
  DWORD ui_thread_id = 0;             // 首个 UI 侧事件 TID
  DWORD worker_thread_id = 0;         // 首个 worker 侧事件 TID
};
```

- 事件时间戳首 wins 例外：`SetContent/ShowAt/FirstPaint/EndDraw` 为 **last-wins**（同一 generation 的 loading→ready 两次刷新，链取最终 ready 渲染对；loading 对仍留在原始环中）。其余事件 first-wins。
- **KeyDown 关联**：`Append/Backspace/StartSpecial` 恰好 `++generation_` 一次，故 `Enqueue(g)` 建链时若存在 `generation == g-1` 的最近 KeyDown 则挂入该链（key_down 阶段）。
- **CommitWait 关联**：等待发生在提交键（generation 不随之 +1 再 enqueue 的常见路径），故按全局对聚合进摘要（次数、fresh/timeout、p50/p95/max）；若 `CommitWaitEnd.generation == 链 generation` 同时挂入链行。
- **链终结**：`WorkerStale` → Stale；`ResultsApply` cancelled → Cancelled、error → Error；`EndDraw` → 无条件终结（outcome 取已定者，Open 则记 Current）。活动链超 256 淘汰最旧 Open 链并计数 `evicted`。
- 阶段划分（链行与摘要）：`keydown_to_enqueue`、`enqueue_to_worker`（queue）、`worker_round_trip`、`worker_to_posted`、`posted_to_dispatch`（UI 消息等待）、`dispatch_to_setcontent`（应用+UI 准备）、`setcontent_to_showat`（布局定位）、`showat_to_firstpaint`（绘制调度）、`firstpaint_to_enddraw`（D2D 绘制）、`keydown_to_enddraw`（全链路）、`commit_wait`（全局聚合）。
- 分位数：升序 nearest-rank，p50 = `sorted[(n-1)/2]`，p95 = `sorted[min(n-1, ceil(0.95n)-1)]`；摘要含每阶段 n/p50/p95/max 与 outcome 计数、evicted、单位与 epoch 说明。
- 容量：原始环 8192（覆写最旧）；链窗口 512；转储格式：链行 `LLM IME latency chain generation=<g> outcome=<o> unit=us tidUI=<t> tidWorker=<w> <phase>=<v>...`（缺失阶段省略），摘要多行 `LLM IME latency ...`。
- 公开接口：`LatencyTrace::{Record, RecordAt, SnapshotRaw, Chain, CompletedChains, SummaryLines, FormatChain, Reset}`、自由函数 `RecordLatencyEvent(event, generation, detail=0)`（→ `LatencyTrace::Instance()`）、`Instance()`、env 模式解析 `LatencyDumpModeFromEnv()`。

## Review Focus

1. **行为零扰动**：所有埋点是纯 `Record*` 调用，无返回值/分支/等待变化；`candidate_wait.h`、`Run` 的 stale-skip 与 `CancelOutstanding` 路径逐行对照（Task 3 review）。
2. **每事件无同步 I/O**：`Record` 只做时钟读取 + mutex 追加；I/O 只在链终结转储（Task 2 测试 + Task 3 实现核对）。
3. **stale/cancelled 覆盖**：stale 不落既有日志（`Run` 直接 continue、`HandleBackendResults` 不落 cancelled 日志），新链路必须可见（Task 1 测试 5/6/7 + Task 4 worker 集成）。
4. **last-wins 渲染对**：loading 与 ready 同 generation 两次 SetContent/ShowAt/paint，链须取 ready 对（Task 1 测试 4）。
5. **µs 单位与单调性**：注入固定 time_point 断言精确 µs 差值（Task 1 测试 1/10）。
6. **`/W4 /WX` 与既有测试全绿**：TextService 回归、candidate window 回归、core 回归（Task 4）。

---

### Task 1: 计划文档 + latency_trace 核心（TDD）

**Files:**
- Create: `docs/superpowers/plans/2026-12-14-gui-latency-instrumentation.md`（本文档）
- Create: `apps/ime/include/llm_ime/latency_trace.h`
- Create: `apps/ime/src/latency_trace.cpp`
- Create: `apps/ime/tests/latency_trace_tests.cpp`
- Modify: `apps/ime/CMakeLists.txt`（core 增源文件；新测试目标 `LlmImeLatencyTraceTests` / `llm_ime_latency_trace_tests`，含 `LLM_IME_DATA_DIR` env）

**Tests（先红后绿，`RecordAt` 注入固定 time_point 保证确定性）:**
- [x] T1 raw 记录与单位：快照顺序/kind/generation/detail/TID；1500µs 与 20s 注入 → 精确 µs；单调不减
- [x] T2 环形缓冲溢出：>8192 条 → 保留最近 8192、最旧被覆写
- [x] T3 current 全路径链：KeyDown(g-1)→…→EndDraw(g) 全阶段 µs 精确、outcome=Current、keydown 按 g-1 关联
- [x] T4 last-wins：同 generation 两次 SetContent/ShowAt/FirstPaint/EndDraw → 链取后一对
- [x] T5 stale 链：Enqueue→WorkerDequeue→WorkerStale → outcome=Stale、已终结、无 UI 阶段
- [x] T6 cancelled 链：WorkerEnd(cancelled)+ResultPosted+ResultsApply(cancelled) → outcome=Cancelled
- [x] T7 error 链：ResultsApply(error) → outcome=Error
- [x] T8 EndDraw 无条件终结：无 apply 的 Open 链遇 EndDraw → Current
- [x] T9 commit wait 聚合：两对 wait（fresh/timeout）→ 摘要 n=2、fresh=1、p50/p95 精确
- [x] T10 摘要分位数：enqueue→worker 夹具 {10,20,30,40,100}µs → p50=30、p95=100、max=100；outcome 计数
- [x] T11 链行格式：含 `generation=`、`outcome=`、`unit=us`、TID 与阶段名；缺失阶段省略
- [x] T12 多代次隔离 + 活动链淘汰：两代次独立；>256 Open 链 → evicted 计数、最旧被淘汰
- [x] T13 单例接线：`RecordLatencyEvent` → `Instance().SnapshotRaw()` 可见

### Task 2: 埋点接线（worker / text_service / candidate_window）

**Files:**
- Modify: `apps/ime/src/backend_worker.cpp`（RequestCandidates → Enqueue；Run → WorkerDequeue/WorkerStale/WorkerEnd）
- Modify: `apps/ime/include/llm_ime/candidate_window.h`（`CandidateWindowContent::generation`；paint pending 成员）
- Modify: `apps/ime/src/candidate_window.cpp`（SetContent/ShowAt 记录 + ShowAt 置 pending；WM_PAINT → FirstPaint/EndDraw）
- Modify: `apps/ime/include/llm_ime/text_service.h` + `apps/ime/src/text_service.cpp`（KeyDown/CommitWait/ResultPosted/ResultsDispatch/ResultsApply；`UpdateCandidateUI(refresh_context, trace_generation=0)`，HandleBackendResults 传 `result.generation`）
- Test: `apps/ime/tests/candidate_window_tests.cpp` 新增 `TestWindowLatencyTrace`：Create+SetContent(generation=42)+ShowAt → `ShowAt` 事件；`SendMessageW(hwnd, WM_PAINT)` → `FirstPaint/EndDraw` 且链终结 Current

**验收：** Task 1 测试保持绿；新窗口测试绿；`BuildBackendLogMessage`、`BackendResult`、`metrics()` 不变。

### Task 3: worker 集成测试（真 pipe，覆盖 stale/cancelled 埋点）

**Files:**
- Modify: `apps/ime/tests/latency_trace_tests.cpp`（复用 core_tests `TestBackendWorker` 的命名管道 mock 模式）

**场景：** session+warmup 后 `RequestCandidates(g7)`、紧接 `RequestCandidates(g8)`（worker 未及处理 → g7 stale-skip）；服务端读到 candidates-8 请求后置闸，主线程 `RequestCandidates(g9)` 触发 `CancelOutstanding` → g8 得 cancelled 结果、g9 正常返回。断言快照含 `Enqueue(g7/g8/g9)`、`WorkerStale(g7)`、`WorkerDequeue(g8/g9)`、`WorkerEnd(g8,cancelled)/(g9,ok)`、`ResultPosted(g8, cancelled)`；结果数 4（session/warmup/g8/g9）。

### Task 4: 隔离构建 + 全量回归

- [x] `pwsh -NoProfile -Command "[Console]::OutputEncoding=[Text.Encoding]::UTF8; & apps/ime/scripts/build.ps1 -BuildDir <wt>/apps/ime/build-latency-diag"`（configure+MSBuild+CTest 全量，含新测试、TextService 回归、candidate window 回归、core 回归、upgrade/install 脚本测试）
- [x] 产物 `build-latency-diag/Release/LlmIme.dll` 即诊断构建；不安装 live、不替换 DLL、不重启后端
- [x] `git status` 无构建产物入库；提交（源码 + 文档）

## 边界与不可测项（报告口径）

- **像素/合成器边界**：EndDraw 之后 D2D 呈现 → DWM 合成 → 屏幕扫描线的延迟进程内不可测（无 present/flip 回调）；`showat_to_firstpaint` 只覆盖消息调度，WM_PAINT 后 DWM 合成帧仍需实机主观对照。
- accessibility（UIA）事件、TSF 框架键击投递（硬件中断→TSF 回调）在 key-down 之前，同样不可测；`KeyDown` 是进程内最早锚点。
- 诊断 I/O 自身扰动：转储每链一次 `WriteDiagnostic`（与既有每事件日志同量级），`LLM_IME_LATENCY_DUMP=off` 可完全静默复核。
## R1 rework（review 65cf769：4×P1 + 4×P2，fix-then-merge）

- **P1-1 链终结重定义**：请求终结（WorkerStale / ResultsApply stale、cancelled）与最终绘制终结（EndDraw）分离；Error/Current 不在 ResultsApply 提前终结；EndDraw 关闭后同 (scope, generation) 的后续渲染事件 reopen-merge（渲染对 last-wins），CompleteChainLocked 按 key 去重 → loading→ready 与 error→offline 各成单条完整链。回归：TestLoadingReadyDoublePaintMerge / TestErrorOfflinePaintMerge（T5/T7 同步更新）。
- **P1-2 批内 dispatch**：HandleBackendResults 批入口以同一 dispatch_at 为批内每个 Candidates generation 记 ResultsDispatch → g9 不再丢失 posted_to_dispatch / dispatch_to_setcontent。回归：TestBatchDispatchPhases（[cancelled(g8), current(g9)] 同批）。
- **P1-3 fresh commit-wait**：等待前捕获关联 generation，Start/End 同键配对（drain 的 ApplyCandidates 推进 input generation 不再拆对）；样本改滚动窗口（≥512 淘汰最旧）。回归：TestCommitWaitFreshPairingAndRolling（真实 drain 序列 + n=512/max=5）。
- **P1-4 转储 I/O 隔离**：summary/both 改终结转储（不再每 RecordAt 写全量摘要）；dump sink 可注入（SetDumpSink）、模式可覆盖（SetDumpMode）；写次数回归 TestDumpSinkWriteCounts（off=0 / chains=6 / summary=Σ摘要 / both=6+Σ，六键 burst 即 5–8 键/秒对照）。
- **P2-5 scope 隔离**：链与 pending 以 (scope, generation) 为键；TextService 以自身指针为 scope 传入 BackendWorker（ctor 第 4 参）与 CandidateWindow（SetTraceScope）；KeyDown 仅 test_only=false 记录。回归：TestScopeIsolation + text_service_tests「latency key-down records real keys only」。
- **P2-6 Enqueue 时序**：以 request.enqueued_at 记录（worker 可见前），enqueue_to_worker 恒 ≥0。回归：TestEnqueueOrderingNonNegative + worker 集成断言。
- **P2-7 CTest 隔离**：llm_ime_candidate_window_tests 纳入 LLM_IME_DATA_DIR 列表；验证用户 frontend.log 不变。
- **P2-8 EndDraw 结果**：WM_PAINT 传递 OnPaint HRESULT，失败→detail 1→outcome error；ShowAt 在放置成功后才 arm pending。回归：TestEndDrawFailureOutcome。
- 行为不变：250ms 等待、取消、stale-skip、候选流、BuildBackendLogMessage、metrics 原样；不安装 live。

## R2 rework（review bfb84c9：1×P1 + 3×P2，fix-then-merge）

- **P1 终结转储真正异步**：CompleteChainLocked 经 QueueDumpLineLocked 入有界队列（1024 行，满则丢最旧），专用 dump 线程 DrainLoop 经 sink/WriteDiagnostic 写出；summary/both 以 `\x01summary` 标记入队，聚合与排序在 dump 线程执行（离开被测 UI/worker 路径与 trace 锁）；析构停线程并排空队列。批内 cancelled/stale 的转储不再延后 current，WorkerStale 不再阻塞下一条。回归：TestAsyncDumpIsolatesIoLatency（sink 睡眠 5ms，终结 RecordAt <3ms 返回 + 析构排空 + off 零写）。
- **P2 pending 按 scope 分槽 + 生命周期唯一 scope**：pending_key_downs_/pending_commit_waits_ 改 std::map<scope, …>；TextService scope 改 g_latency_scope_counter 单调递增 ID（地址复用不再串链）。回归：TestPendingScopeSlots（A/B 交错 key-down 与 commit-wait 各自成对）、TestLatencyScopeIdsAreLifecycleUnique（三实例 ID 互异）。
- **P2 生产路径回归**：TestLatencyBatchDispatchThroughHandleBackendResults（peer 注入 cancelled(g1)+current(g2) → HandleBackendResults → 同批 dispatch 时间戳一致、g1 cancelled/g2 current+SetContent）；TestLatencyFreshCommitWaitThroughRealDrain（peer 启动真 BackendWorker + mock pipe session → OnTestKeyDown(' ') 缓存 → EnqueueResult → OnKeyDown → WaitForCandidateRefresh 内 drain → ApplyCandidates 推进 generation（pre+1）→ commit_wait n=1 fresh=1 + 链挂接）。
- **P2 mock pipe 取消断连容忍**：WriteResponse 对 ERROR_BROKEN_PIPE/NO_DATA/NOT_CONNECTED 视为合法丢弃（预期取消），后续 ReadRequest 重连路径接住 g9。
- **P2 WM_PAINT/OnPaint 失败传播**：TestWindowPaintFailureMarksError（零尺寸 resize → OnPaint 失败 → EndDraw detail=1 → outcome error，真实 WM_PAINT 路径）。
- 验证：reviewer 同款 `ctest -R ^llm_ime_latency_trace_tests$ --repeat until-fail:20 --output-on-failure` + 压力循环；全量 CTest；四转储模式；真实 TextService batch/drain。行为不变（250ms/取消/候选/stale-skip/metrics）；不安装 live。

## R3 rework（review 26bcbc3：3×P1 + 1×P2 — 并发与终结状态机，coherent 设计）

### 设计：单一 dump 状态机（锁序、队列、终结、消费）

**锁序（唯一方向）**：生产者 `mutex_ → dump_mutex_`（先改链/收集，后入队）；消费者只单独持 `dump_mutex_`（出队），marker 处理时单独短持 `mutex_`（快照）即释放，聚合/排序/写出全程无锁。两锁不再嵌套反向 → 无死锁；deque 与 stop 仅由 `dump_mutex_` 保护 → 消除 R2 的双锁数据竞争与丢唤醒。

**链状态机**：
```
Open ──(EndDraw / ResultsApply stale|cancelled)──▶ Completed(rev=n, dump_pending=true)
Completed ──(同 key 渲染事件 reopen-merge：last-wins 渲染对、保留 rev 与 outcome 历史)──▶ Open
Completed ──(终结 finalization)──▶ 入队链行(chains/both) + summary 标记(summary/both)，dump_pending=false
```
- **rev**：每次 CompleteChainLocked 同 key 递增；reopen 保留 rev；链行输出 `rev=` 供辨识。
- **终结触发**（取代"每次 CompleteChain 即转储"）：(a) 同 scope 新建 key（EnsureOpenChainLocked 新键）→ 先 flush 该 scope 全部 dump_pending 完成链（旧代次已定格）；(b) 析构 → flush 全部 scope 的 dump_pending 完成链后停线程并 join（消费者排空队列）。loading→ready 的中间态**永不入队**，只有最终合并链入队 → 默认 chains 不再双计；loading→offline error 同理只出 error 终态。
- **Enqueue 时序**：`RequestCandidates` 在 `condition_.notify_one()` **之前** RecordAt(Enqueue, enqueued_at) → worker 可见前完成关联记录，Dequeue→Stale→Enqueue 交错不再 reopen 掉 stale。

**生产者/消费者**：
```
生产者(任意线程, RecordAt)：lock mutex_ → ApplyEventLocked（链更新；终结处 FlushScope 入队：lock dump_mutex_ 有界 append（满丢最旧）→ notify_all）→ unlock
消费者(dump 线程)：lock dump_mutex_ → wait(stop || !empty) → pop → unlock
   marker：lock mutex_ → SnapshotForSummary（completed_chains_/commit_wait_samples_ 副本+计数）→ unlock → AggregateSummaryLines（纯函数，锁外排序聚合）→ 经 sink/WriteDiagnostic 写出（无锁）
   普通行：直接经 sink/WriteDiagnostic 写出
析构：lock dump_mutex_ → stop=true → notify_all → unlock → join（消费者先排空队列再退出）
```

### R3 回归（TDD）
- TestLoadingReadyDoublePaintMerge / TestErrorOfflinePaintMerge：**sink 层**断言 loading→ready 仅一条最终链行（ready 值：dispatch_to_setcontent=100、keydown_to_enddraw=330、outcome=current、rev=2）；error→offline 仅一条 outcome=error（offline paint 值）。
- TestEnqueueStaleOrdering：Enqueue(早)→Dequeue→Stale → 链 outcome=Stale 且 enqueue 保留（无 reopen、无丢失）。
- TestDumpConcurrency：多生产者 + 慢 sink + 满队淘汰 + 析构排空；无死锁、最终行全部写出。
- TestSummarySnapshotOffLock：128 链 + marker + 慢 sink；生产者 RecordAt 延迟有界（聚合排序在锁外）。（512 链在 8-worker 满载下 sink 5ms×512 行超测试超时，128 规模已覆盖锁外聚合窗口。）
- TestAsyncDumpIsolatesIoLatency / TestDumpSinkWriteCounts 按终结语义重写（flush 于下次建 key / 析构）。
- 复跑：全量 CTest、latency repeat/压力、四转储模式、live 隔离（用户 frontend.log 不变）。候选行为不变（250ms/取消/stale-skip/metrics）。

## R4 architecture reset（review 6db1899：1×P1 + 3×P2 — 内存环形缓冲 + 显式 DumpNow）

不再对 chain revision / finality / dump queue 状态机打补丁：热路径只剩**固定容量原始事件环形缓冲**，转储改为**显式 DumpNow 快照 → 锁外关联/聚合 → 写盘**。

### 数据模型与热路径

- `LatencyTraceRecord`（event, steady_clock at, generation, detail, scope, pid, tid）追加进 `kMaxRawEvents=8192` 的环形数组；满则覆盖最旧并计入 `evicted_raw_`（`EvictedRawCount()` 显式可查）。RecordAt 热路径 = 短锁内 append（+evict 计数），**无** chain/revision/finality/排序/文件 I/O/CV/后台线程；`LLM_IME_LATENCY_DUMP=off`（或 SetDumpMode(Off)）时 RecordAt 直接返回，近零开销。
- 生产埋点、scope 生命周期唯一 ID、批内逐 generation dispatch、真实 WM_PAINT/EndDraw 记录、250ms/取消/候选行为全部保留。

### DumpNow（显式转储）

1. 短锁内：复制一致 raw snapshot + epoch + evicted_raw + dump mode + sink，随即释放。
2. 锁外纯函数：按 (scope, generation) 分组（组内按环形到达序；组间按 (scope,generation) 升序，确定性）。
3. **链行**（chains/both 模式）：每组恰一条 `LLM IME latency chain ...`（**不再输出 rev=**）。关联规则（文档化、确定）：
   - 管线相位 first-wins：enqueue/worker_dequeue/worker_end/result_posted/results_dispatch(generation≠0)/results_apply 取该组**首个**对应事件；tidUI/tidWorker 取首个 UI/worker 事件的线程。
   - 渲染相位 last-wins：set_content/show_at/first_paint/end_draw 取该组**最后**一个对应事件 → loading→ready 双 paint 自动解析为 ready 对；**finalized 后旧代重绘（preserve+layout 的 ShowAt(g1)/paint）只是追加原始事件，同组聚合一次，不漏计不双计、无 reopen**。
   - outcome 顺序扫描（镜像原 ApplyEvent 规则）：WorkerStale→stale；ResultsApply detail 1→stale、2→cancelled、3→error（粘滞）、其余→current（粘滞）；EndDraw detail≠0→error，outcome==open→current，否则保留粘滞值；无终结事件→open。
   - key_down 关联：同 scope 且 `keydown.generation+1==group.generation` 的**最后一个** KeyDown 事件（镜像 pending 槽覆写）。
   - commit_wait 关联：按到达序，同 scope+generation 的 Start/End 配对（End 消费其前最近的未消费 Start）；样本 {generation, end-start, fresh=detail≠0}；链上 commitwait= 取该组**首个**配对。
   - 组过滤：仅含 KeyDown/CommitWait* 的组不产链行（keydown 是 gen+1 组的辅助事件）。
4. **summary 块**（summary/both）：`LLM IME latency summary unit=us chains=<组数> open=<open 组数> evicted_raw=<n> outcome current=/stale=/cancelled=/error=` + 各 phase 行（n/p50/p95/max，nearest-rank；commit_wait 附 fresh=/timeout=）——排序/聚合全程在转储线程锁外执行。
5. 写盘：sink（测试注入）或 WriteDiagnostic（默认）。**RecordAt 绝不隐式转储**；TextService 析构调用 `Instance().DumpNow()`（每实例析构转储一次全环，重复转储幂等确定）。
6. late Enqueue 只是原始事件顺序异常：环形缓冲不删任何事件，first-wins 规则下 enqueue 相位保持首记录值。

### R4 回归（TDD，全部 mutex/atomic 同步 + 精确行数断言）

- TestRingBufferOverflow + EvictedRawCount 精确值（kMaxRawEvents+57 → 57）。
- TestDumpNowPreserveLayoutReopen（P1）：EndDraw(g1)→Enqueue(g2)→ShowAt(g1)→FirstPaint(g1)→EndDraw(g1) → chains 恰 2 行（g1 current 单行、g2 open），无第三行。
- TestLoadingReadyDoublePaintMerge / TestErrorOfflinePaintMerge 改 sink 层精确行数（DumpNow 后 g7 单行 ready 对 / error 行 + g8 open 行）。
- TestDumpNowMultiProducer（P2-3）：4 生产者×30 链并发 RecordAt → DumpNow → 恰 120 链行（mutex 收集）。
- TestDumpNowOffLockSeam（P2-4）：gated sink 使聚合/写盘与生产者 RecordAt 确定性重叠 → RecordAt 不受阻（<500ms/50 次）。
- TestDumpNowModeCounts：Off=0 / Chains=6 / Summary=11（1 header+10 phase）/ Both=17。
- 确定性 Enqueue 顺序：真实 worker 用例断言 SnapshotRaw 中 Enqueue(g) 索引 < WorkerDequeue(g) 索引（RequestCandidates 在 insert 前 RecordAt）。
- stale/cancelled/error/open、scope 隔离、批内共享 dispatch 时间戳、commit-wait fresh 配对与无滚动上限（n=513、max=999）照旧覆盖。
- 复跑：Release /W4 /WX、全量 CTest、TextService、latency --repeat until-fail:20、四转储真实文件 + live 隔离；不安装 live、不替换 DLL、不重启后端。

## R5 coherent 收尾（review c29d07e：2×P1 + 3×P2 — 转储生命周期/渲染周期/默认 Off/noexcept）

### 默认 Off 与 live 触发

- `LLM_IME_LATENCY_DUMP` 未设置 → **Off**（显式 off/chains/summary/both 才记录/转储）；Off 时 RecordAt 直接返回、DumpNow 不写不递增 id。
- 移除每实例析构自动全环转储。live 触发 = 注册消息 `kLatencyDumpMessage = WM_APP + 43`（text_service.h 公开）：`BackendWindowProc` 收到后调 `LatencyTrace::Instance().DumpNow()`（noexcept）。用户触发方式：设 `LLM_IME_LATENCY_DUMP=chains|summary|both` 后向 IME backend 消息窗口发送 `kLatencyDumpMessage`（测试经 peer 真实接线；文档写入计划与 header）。不重新引入每事件后台线程/CV。
- 生产 DumpNow 边界 `noexcept`：快照/关联/格式化/sink 全部包 try/catch，低内存与 sink 异常不穿越调用方（消息窗口 proc 已有 catch(...)）。

### 转储生命周期（消费语义 + dump_id）

- 进程级 `dump_id_`（锁内递增）。**消费语义**：DumpNow 短锁内取一致快照（records/epoch/evicted_raw/mode/sink/seam hook）并**清空环形游标**（raw_count_=0/raw_write_=0）→ 重复触发只报告自上次转储以来的新事件，同一全量历史不再重复成链；多 TextService/多窗口各自触发互不重复。
- 报告头（每次转储首行，边界标记）：`LLM IME latency dump id=N events=M scope_min=.. scope_max=.. gen_min=.. gen_max=.. evicted_raw=E`（evicted_raw 为进程累计；空报告 events=0）。随后按模式输出链行/summary 块。off 不写。
- 四模式测试断言**唯一链与报告边界**（dump id/events/链唯一性），不再以行数自洽作质量证据。

### 关联语义（pipeline first-wins 不变；渲染按完整周期配对）

- 渲染事件按到达序切周期：SetContent 开新周期；ShowAt/FirstPaint/EndDraw 各自填当前（最新）周期的**首个空槽**；EndDraw 置 end 即该周期完整；无周期时的孤立 ShowAt/FirstPaint/EndDraw 丢弃 → 半周期/跨周期不产生负值拼接。
- ready/offline 周期 = 首个 `SetContent >= ResultsApply` 的周期（**R7：原严格 `>` 在 Apply/SetContent 同一 µs tick 碰撞时错过 ready 周期 → 组不终结、outcome=current 无 terminal；高负载下复现**）；**primary 周期** = 首个完整 ready 周期，无完整 ready 则首个完整周期，再无则首个有 SetContent 的周期。链行 setcontent_to_showat/showat_to_firstpaint/firstpaint_to_enddraw/keydown_to_enddraw（=primary end）全部取自 primary 完整周期 = **首次可见响应**；primary 之后的完整周期计 `repaints=N`（preserve/layout 重绘单独计数，不覆盖首次响应）。
- `dispatch_to_setcontent` 仅当存在 ready 周期（result_render）时输出：stale/cancelled 保留的更早 loading SetContent 不再与 dispatch 配成负值，相位省略。
- loading 单独记录：存在 ResultsApply 且首个 SetContent < apply → `loading=<us>`（绝对时间，不混入 ready/offline 响应相位）。
- AppendPhase 与 summary collect 均加 `end>=start` 防御；测试证明正确配对（周期/省略/repaints），而非仅截断负值。

### R5 回归（TDD，跨线程全部同步 + 精确断言）

- TestRenderCyclePairing：SetContent→ShowAt→FirstPaint→EndDraw→孤立 ShowAt → 周期 1 相位精确、无负值。
- TestFirstResponseVsRepaint：ready 周期 1 + 重绘周期 2 → keydown_to_enddraw=周期 1、repaints=1。
- TestIncompleteCycleNoNegative：半周期（无 paint/end）→ 相应相位省略、无负值。
- TestCancelledStaleLoadingPrefix：前置 loading 完整周期 + dispatch/apply(stale) → 无 dispatch_to_setcontent、loading 字段、summary 无该相位。
- TestDumpLifecycleConsume：id 递增 + 消费（二次 DumpNow events=0 无链行；新事件后仅新链）。
- TestDumpSeamHook：seam 放快照后聚合阶段（AfterSnapshot hook gate），gate 期间生产者记录**会改变链/摘要**的事件且 RecordAt 不阻塞；报告排除 post-snapshot 事件。
- TestDumpExceptionSink：抛异常 sink → DumpNow 不穿越（noexcept）+ 游标仍消费。
- 真实接线：text_service preserve=loading + kCandidateLayoutMessage + CandidateWindow WM_PAINT 重绘回归；kLatencyDumpMessage 真实 SendMessage 触发 + 隔离 frontend.log 断言（唯一链 + dump 头）。
- 模式隔离：latency/text_service/candidate_window 测试按用例显式 SetDumpMode（默认 Off 不再失败旧断言）；产品行为不变。
- 复跑：Release /W4 /WX、全量 CTest、latency 与 TextService 各 repeat:20、四模式真实文件 + live 隔离；不安装 live、不替换 DLL、不重启后端。

## R6 集中修复（review 1f284ca：1×P1 + 2×P2 — terminal-only 转储 + 环压缩保留 + 整份报告序列化）

### 转储只输出 terminal groups；open/aux 跨转储保留

- **terminal 定义**：stale/cancelled 在 WorkerStale / ResultsApply(1|2) 即终结；current/error 必须有 **post-ResultsApply 的首个完整结果渲染周期**（该周期 ShowAt/FirstPaint/EndDraw 齐备）——ResultsApply(current) 本身不算最终 current。仅 loading paint 或 apply 后未 paint 的组仍为 open，不计入 current outcome/summary 分位数。
- **环压缩（compaction）**：DumpNow 短锁快照 → 锁外 Correlate/Aggregate 定 terminal keys → **第二次短锁内压缩环**：删除本快照 terminal group 的全部事件（含 snapshot 后到达的迟到 repaint/stale——已关闭组的迟到事件，文档化，不再形成下一份残片链）；保留 open group 全部事件、同 scope gen+1 的 KeyDown 辅助前缀、未完结 CommitWait（Start 无 End）、以及 snapshot 后到达的新 group 事件。重复 DumpNow 的空报告不重写已完成历史。
- **报告边界头**：`LLM IME latency dump id=N events=M retained_events=K open=O evicted_raw=E`（retained_events=压缩后环内事件数；open=快照内 open 组数）。
- **dump_mutex_ 序列化整份报告**：DumpNow 全程持独立 `dump_mutex_`（snapshot→关联→压缩→整份 sink/WriteDiagnostic），多 UI 线程同时触发时报告不穿插、dump_id 有序、空报告不插入他份中间；RecordAt 不取该锁（仍仅原短 trace 锁 + 环形 append，无 I/O）。

### 渲染周期与 preserve repaint

- 周期解析：SetContent 开新周期；ShowAt 填当前**未完结**周期首个空槽；**当前周期已完结（有 EndDraw）后到达的 ShowAt 开 set_content_us=-1 的 repaint 周期**；FirstPaint/EndDraw 填当前周期首个空槽；无周期时孤立 paint 事件忽略。半周期不计 repaints。
- primary（首个完整 post-apply 周期 = 首次响应）相位/keydown_to_enddraw 永不变；primary 之后 **sc==-1 的完整周期**计 `repaints=N`；SetContent 开启的后续周期不计 repaints（文档化）。真实 preserve=loading + layout message + WM_PAINT 断言 repaints=1 且首次响应不变。

### R6 回归（TDD）

- 跨两次 DumpNow：current（KeyDown(g0)→Enqueue(g1)→Apply→SetContent/ShowAt→Dump1 open=1 无 current 链；FirstPaint/EndDraw→Dump2 仅一条完整 current 含 keydown/queue/dispatch/enddraw，累计 current=1）；error 与 stale/cancelled 同款跨边界；KeyDown/CommitWaitStart/End 跨边界关联保持。
- 并发 DumpNow：受控 gate 两线程同时转储 → 每份 header/chains/summary 连续且归属准确，空报告不穿插。
- 环满/open 保留：ring 满 + open 组 → retained_events 精确；空转储不写历史。
- 真实 preserve+layout+WM_PAINT：repaints=1 + 首次 keydown_to_enddraw 不变。
- 既有 seam/异常 sink/多生产者/四模式/默认 Off 继续验证；header/plan 消费语义注释同步（删除"复位整个 ring"表述）。
- 复跑：Release /W4 /WX、全量 CTest、latency/TextService repeat:20、四模式真实文件 + live 隔离；不安装 live/替换 DLL/重启后端。

## R7 集中修复（review 9783f6e：1×P1 + 2×P2 — CommitWait 消费粒度 / post-snapshot 保留 / 完整渲染周期）

### CommitWait 消费与 open 组保留（P1）

- 配对不再是删除整组的理由：drop_keys 仅收 **aux-only**（无管线/渲染事件）且 Start/End 同快照配对的组；含管线事件的 open 组（真实空格/数字等待：drain 先 Apply/SetContent/ShowAt 再记同代 End，WM_PAINT 未到时组仍 open）全部事件保留到 terminal。
- 样本随组终结上报：summary 的 commit_wait 只收 **terminal 组** 或 **本快照被消费的 aux-only 配对** 的样本（CommitWaitSample 带 scope）；open 组样本留在环中，terminal 时连同完整链汇总一次，不提前、不重复。
- 回归：TestDumpCrossBoundaryCommitWaitOpenGroup（真实 wait→apply→SetContent/ShowAt→Dump→paint→Dump：首报 open=1 无 current 无 commit_wait；次报唯一完整 current 含 commitwait=250 fresh=1 且 summary n=1 fresh=1；三报 events=0 不重复）。

### terminal 组压缩：未配对 Start + post-snapshot 保留（P2）

- terminal 组压缩保留：快照内**未配对** CommitWaitStart（Correlate 输出 paired_start_keys）+ **snapshot 后到达**的全部记录（DumpContext.snapshot_at；迟到 repaint、快照/压缩窗口内到达的 End）。本快照已完整配对的组整组消费，下一报不重复。
- 回归：TestDumpPostSnapshotCommitWaitEnd（AfterSnapshot gate 内记 End(g7,fresh)：首报 stale 链、无 commit_wait；次报 commit_wait n=1 fresh=1 且无链行；三报 events=0）。

### 统一完整渲染周期（P2）

- IsCompleteReadyCycle = SetContent+ShowAt+FirstPaint+EndDraw 齐备；IsCompleteRepaintCycle = ShowAt+FirstPaint+EndDraw 齐备（SetContent 可缺）。ready primary 扫描与 repaint 计数均改用完整周期谓词；仅 EndDraw 或缺 FirstPaint 的周期保持 open、不计 repaint；primary 回退链（首个完整周期 → 首个 SetContent 周期）与相位防御（end>=start）保留。
- 回归：TestCompleteRenderCycleRequirements（缺 ShowAt / 缺 FirstPaint 各自 open=1 无链行；半周期后补齐 → 唯一完整 current 链 + 全相位精确）。

### R7 preserve 回归重写

- TestLatencyPreserveLayoutRepaint 不再重跑整场景：单 fixture/单 generation，有界 pump/wait（轮询目标 generation EndDraw 计数，超时带诊断失败）；重绘前经 Chain 视图记录 primary keydown_to_enddraw，重绘后解析目标 generation 整行，字段边界精确断言 repaints==1（不匹配 repaints=10）且 keydown_to_enddraw 完全相等、无负相位。
- **验证补记（同 µs tick 碰撞）**：ready_index 原严格 `SetContent > ResultsApply`，Apply/SetContent 落同一 µs tick 时错过 ready 周期 → 组不终结（高负载复现：preserve/live terminal 等待 10s 超时，end_draws=1/fp=1/ed=1/outcome=current）→ 改 `>=`（loading 判定严格 `<` 不变）；live/preserve 两测试的等待同步改为 Chain 视图 terminal 判定 + paints_before 基线重绘等待（EndDraw 计数在 stray paint 下不可靠）。

### R7 复跑

- Release /W4 /WX、全量 CTest、latency/TextService repeat:20、真实四模式文件 + live 隔离；不安装 live/替换 DLL/重启后端。候选行为（250ms/取消/stale-skip/metrics）不变。

## R8 集中修复（review cf19d15：2×P2，无 P1 — sequence 快照边界 + 逐记录 CommitWait 消费）

### 入环序号界定快照侧（P2-1）

- `LatencyTraceRecord.sequence`：`AppendRawLocked` 在 mutex_ 内分配单调序号（`next_sequence_`，Reset 与环一同重启）；`DumpContext.snapshot_max_sequence` = 快照时最后已分配序号。**compaction 第一规则**：`sequence > snapshot_max_sequence` 一律保留——不看 `record.at`、不看 terminal/drop_keys。旧时间戳 post-snapshot、未来时间戳 pre-snapshot、同 tick pre/post 全部确定性判定（R7 的 `record.at >= snapshot_at` 在锁前捕获时间戳下双向误判）。`at` 回归纯测量时间。
- 回归：TestDumpPostSnapshotOldTimestampEnd（gate 内旧 at 的 End：retained=2、次报 n=1 fresh=1、三报不重复）；TestDumpSequenceBoundaryTimestamps（未来 at 的 terminal 组被 sequence 消费不保留；同 tick pre/post 配对由 sequence 判定）。

### 逐记录 CommitWait 消费（P2-2）

- `CommitWaitSample` 携带配对 Start/End 的具体 sequence；DumpNow 按组分类构建 consumed_start/end_sequences：terminal 组样本随链上报、aux-only 组随配对消费上报、open 组配对留环待 terminal。**不再整 key 判断**：terminal 组仅未配对 Start 保留（等后续 End）；已配对 Start/End 按 sequence 删；aux-only 仅删本快照已配对的具体 Start/End，未配对 S2 与全部 post-snapshot 记录保留；KeyDown-only 消费同守 post-snapshot 保留（规则 1 覆盖）。
- 回归：TestDumpCommitWaitPerRecordConsumption（aux-only S1→E1→S2→Dump→E2→Dump：首报 n=1 + retained=2（S2/E2 保留）、次报 n=1 fresh=1、三报不重复；terminal 双配对 n=2 fresh=1/timeout=1 + 空环；AfterSnapshot 内 post Start 跨报配对一次）。

### R8 复跑

- header/plan 同步（到达侧由 sequence 定义，at 仅测量）；dump_mutex_/RecordAt 短锁/默认 Off/noexcept/完整渲染谓词/真实 preserve 精确测试不变。Release /W4 /WX、全量 CTest、latency/TextService repeat:20、真实四模式 + live 隔离；不安装 live/替换 DLL/重启后端。

## R9 集中收尾（review 8db8520：2×P2，无 P1 — terminal tombstones + candidate-only worker events）

### 有界 terminal tombstones + late/orphan 消费（P2-1）

- 已报告 terminal (scope,generation) 注册进有界 FIFO tombstone（kMaxTombstones=1024，最旧优先淘汰计 tombstone_evicted，Reset 清理）。RecordAt 默认 Off 检查后：tombstone 组的迟到 pipeline/render/KeyDown 不入环计 `late_terminal_events_`；CommitWaitStart/End 仍入环（跨报完成未配对 aux）。compaction 对本快照 terminal 组的 post-snapshot 迟到 render/KeyDown 同规则丢弃计数（primary 已上报，迟到 repaint 不另开链）；open/new group post-snapshot 仍按 sequence 全保留。
- 兜底：无 SetContent、无 pipeline/apply 锚点的纯 render 残片（ring/tombstone 淘汰碎片）分类 orphan render，compaction 消费计数，不永久 open；有管线锚点的正常 open current 不受影响。
- 报告 header 新增 `late_terminal=`（累计）与 `tombstone_evicted=`；文档说明迟到 repaint 语义。
- 回归：TestDumpTerminalTombstoneLateRepaint（current/error/cancelled × AfterSnapshot ShowAt→FP→ED：首报 terminal + late_terminal=3、次报 events=0/open=0 无残片）；TestDumpTombstoneCommitWaitCrossReport（terminal 未配对 Start 保留、tombstone 放行 aux End、跨报配对一次、三报不重复）；TestDumpTombstoneCapacityAndEviction（1025 terminal 组 → tombstone_evicted=1；被淘汰组 late render 重入环成 orphan 消费、tombstoned 组 RecordAt 拦截、late_terminal=3、空环）。

### Candidate-only worker events（P2-2）

- BackendWorker::Run 仅在 `operation==Candidates && generation!=0` 记录 WorkerDequeue/WorkerEnd（WorkerStale 本就在 Candidates 分支）；session/settings/update/warmup/commit/reset（generation 0）不再形成永久 open 组、不再占用环容量。候选 worker 计时（queue/roundTrip）完整。
- 回归：TestDumpNonCandidateWorkerEventsOpenZero（真实 session+warmup+settings 后 Dump events=0/open=0/无 generation=0 链）；TestWorkerStaleAndCancelled 候选断言保持。

### R9 复跑

- header/plan 同步（tombstone/late_terminal/orphan/candidate-only）；序号边界、逐记录消费、完整渲染谓词、dump_mutex_/RecordAt 短锁/默认 Off/noexcept、真实 preserve 精确测试不变。Release /W4 /WX、全量 CTest、latency/TextService repeat:20、真实四模式 + live 隔离；不安装 live/替换 DLL/重启后端。

## R10 集中修复（review a4d0c6d：1×P1 + 1×P2 — KeyDown 前缀 + 可合并 terminal 区间）

### KeyDown 始终作为 gen+1 前缀放行（P1）

- KeyDown(g) 是 chain(g+1) 的前缀：RecordAt 区间检查放行 KeyDown/CommitWait Start/End（仅 pipeline/render 计 late_terminal）；compaction post-snapshot terminal 组同例外；pre-snapshot terminal 组保留 KeyDown 至其 consumer（gen+1）已 terminal，随后按既有 keydown-only 规则消费。回归 TestDumpKeyDownPrefixAfterTerminal（AfterSnapshot gate 变体 + scope 隔离）：g2 keydown_to_enqueue/keydown_to_enddraw 完整、late_terminal 不增加。

### 每 scope 可合并 terminal 闭区间（P2）

- 1024 FIFO tombstone 与 tombstone_evicted 语义移除，改为每 scope 有序、可合并闭区间（插入合并相邻/重叠；连续输入每 scope 仅 1 区间；乱序 terminal 只产生实际 gap 数量的区间）；RecordAt O(log gaps) 判定，旧 generation 的迟到锚点（Enqueue/ResultPosted/ResultsDispatch）不再因"淘汰"复活为 open。`LatencyTrace::ForgetScope(scope)` 仅清理该 scope 区间（TextService 析构调用；scope ID 生命周期唯一、防复用）；header 仅暴露 late_terminal。回归：TestDumpTerminalIntervalCapacity（1025 组合并为单区间 + 旧 g1 迟到锚点消费 + open=0）、TestDumpTerminalIntervalOutOfOrder（g2 先 g1 后合并 [1,2] + gap 内 g3 保持 open）、TestDumpForgetScope。current/error/cancelled late repaint、orphan render、CommitWait 跨报、sequence/ring wrap、R8 序号边界全保留。

### 测试隔离

- latency_trace_tests wmain：未设 LLM_IME_DATA_DIR 时强制隔离临时目录（显式 test-only opt-in 才允许其他目录）；直接调用不再写 live frontend.log；live 现场不删改（R10 reviewer 07:38:40 的 5 条测试行保留）。

### R10 复跑

- Release /W4 /WX、全量 CTest、latency/TextService repeat:20、真实四模式 + live 隔离；不安装 live/替换 DLL/重启后端。

## R11 集中修复（review 4b86763：2×P2 — 区间桥接二分 + ResultPosted 守卫）

### 区间桥接合并与二分查询（P2-1）

- terminal_intervals_ 不变量：按 first 有序、不相交、不相邻（next.first > prev.second + 1）。RegisterTerminalIntervalLocked：lower_bound 定位首个 second >= generation 的区间，**向左合并相邻前驱、向右合并全部桥接区间**（g1→g3→g2 → 单 [1,3]；重复 5→4→7→6…→21→20 仍单区间）；gap 算术仅减法（uint64 边界/0 generation 无 end+1 溢出）。IsTerminalGenerationLocked 改有序二分（O(log gaps)，不再逐区间扫描）。新增诊断 `TerminalIntervalCount(scope)`。回归 TestDumpTerminalIntervalBridge（g1→g3→g2 单区间 + 迟到锚点消费；21 代重复桥接单区间；gap 双区间 → g2 open 不误判 → 填平桥接）。

### ResultPosted 仅候选（P2-2）

- TextService::EnqueueBackendResult 仅 `operation==Candidates && generation!=0` 记 ResultPosted（队列/PostMessage/wait_cv 不变）；session/warmup/settings（generation 0）不再形成永久 open 组。回归 TestLatencyResultPostedGuard（真实 peer 注入 Session/Warmup/Settings(generation=0) → Dump events=0/open=0；Candidates(gen!=0) → ResultPosted 保留 + current 链含 posted_to_dispatch）。守卫测试两处落地细节：注入的 Settings 须带 FrontendSettings 默认值（page_size=9/font_size=14）——BackendResult 默认 font_size=0 使 CreateTextFormat 返 E_INVALIDARG(0x80070057)，RebuildLayout 失败令每次 ShowAt 在 paint-trace arm 前早退（诊断日志 createHr/showHr=0x80070057 三连），无 FP/ED 则链永不 terminal；测试对齐 live-dump/repaint 的 env-aware 惯用法（assert_via_sink/recording 门控，off 模式 0 行不变量）。

### R11 复跑

- Release /W4 /WX、全量 CTest、latency/TextService repeat:20、真实四模式 + live 隔离；直接运行 latency 测试验证默认强制隔离（R10 现场不删改）。不安装 live/替换 DLL/重启后端。

## R12 集中修复（review 1234fb8：1×P2 — 重叠合并幂等 min/max）

### 右侧重叠合并 min/max（P2）

- RegisterTerminalIntervalLocked 右侧 walk：重叠/相邻分支同时 `merged_start = min(merged_start, it->first)`、`merged_end = max(merged_end, it->second)`——重复注册已被区间覆盖的 generation 不再缩窄原区间（修复前 [1,3] 再注册 g2 → [2,3]，g1 成员资格丢失）。真实错误路径：DumpNow 先注册区间（:672-677）后做 compaction 分配（:678-679），二者之间异常（catch :808-810）→ 重试重复注册同一批 terminal 键。左侧 walk 与不变量（有序/不相交/不相邻）不变；header 类注释与函数不变量注释同步。

### 回归

- TestDumpTerminalIntervalBridge：新增两组跨 Dump 生产顺序块——g3→g1→g2 分三次 Dump 注册（[3,3] → [1,1]+[3,3] → 桥接 [1,3]，late×3 消费）；{1,3,2} 首 Dump + 其余代次每 Dump 一个的 21 代重复乱序桥接收敛单区间（late×2）。单 Dump 批量块保留并注明覆盖范围（terminal_keys 有序 map → 单 Dump 注册必按序，跨 Dump 乱序仅跨 Dump 块覆盖）。
- TestDumpTerminalIntervalIdempotentRetry（新，4 块）：seam#1(AfterSnapshot) 抛 → 首 Dump 无写入无注册，重试链恰报一次、注册恰一次；seam#2(AfterAggregate) 抛 → 行丢失但区间保留，重试不重复/不丢链；受控分配（测试文件 operator new 替换 + 8KiB 阈值 + KeyDown 垫高 reserve）→ 双簇 [1,3]+[5,7]（gap=4）注册后 reserve 失败，重试重复注册（内部 g2/g6 + 端点 g1/g3/g5/g7）幂等，RP(1/3/5/7) 全 late；单区间端点（g8）重复注册幂等。

## R13 集中修复（review beae647：1×P2 — erase 返回 iterator）

### erase 返回 iterator（P2）

- RegisterTerminalIntervalLocked：`intervals.erase(first_touch, last_touch)` 后原 first_touch 失效（vector::erase 使删除点及其后 iterator 失效），再传 insert 为 UB——checked iterators（/D_ITERATOR_DEBUG_LEVEL=2）下正常 g1→g3→g2 桥接稳定触发 `vector emplace iterator outside range`；Release 因连续移位保留旧地址凑巧通过。改 `const auto insert_at = intervals.erase(first_touch, last_touch); intervals.insert(insert_at, {merged_start, merged_end});`，其余计时语义不变。

### 回归

- TestDumpTerminalIntervalModel（新）：5000 步重复乱序模型——LCG 确定性生成 5000 步 generation（1..5000，允许重复）转 terminal，每 100 步 Dump 注册；每 Dump 后 TerminalIntervalCount 与暴力参考模型（已注册 generation 排序数相邻段）精确比对；末尾 RP 采样端点/内部 ≥4 个全 late 且 events=0。
- checked-iterator 回归：Debug 配置（_ITERATOR_DEBUG_LEVEL=2）构建跑全量 LatencyTrace 套件（正常桥接/重复注册/AfterSnapshot+AfterAggregate 异常重试/5000 步模型），确认 Release 凑巧通过不是唯一验证。
