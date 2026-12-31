# 生产诊断净化计划（M24 production-debug-strip-final）

日期：2026-12-15（北京时间）。分支 `feat/production-debug-strip-final`（worktree wt-24，base main `03a87aa` = M23 merge）。
用户原话：“当前为了调试增加了很多功能，在功能完全正常后，应该生成一个去掉这些调试接口的release版”。

## 0. 阅读基线

- M18 `f0c8b87`（full-path GUI latency instrumentation）+ R7–R13 迭代（`8db8520`…`8f7248f`）：latency_trace 模块、全路径埋点、候选窗 paint 钩子、专用测试。
- M20 `9cb9653`（v10 进程内 5s WM_TIMER 落盘）：text_service 定时器/消息触发 + text_service_tests 定时测试 + TIMEOUT 30→60。
- M21 `cfd96e1`…`77467fa`（merge `e8cb94b`）：pipe_server 每连接取消绑定 + engine 取消纪元（单调 max）+ complete_sentence 嵌套作用域 + main.cpp CANCEL_TRACE + 取消回归套件（cancellation_tests.cpp）。
- M23 `03a87aa`（live 验证报告 `docs/deployments/2026-12-15-gui-cancel-live-verification.md`）：p99/max 下降实证（worker 240.1→173.0 / 345.0→173.0ms；cancelled p95 223.95→169.0ms）；**>100ms 比例上移（5/32=15.625% vs 基线 3.425%）、p95 上移、体感未采集——不得夸大**；离线资产口径：模型 `model-prep/MiniCPM5-1B/gguf/MiniCPM5-1B-Q4_K_M.gguf`、PF assets、CTest 13/13（#13 取消回归 12.87s）。
- 当前 HEAD `03a87aa`，工作树干净。

## 1. 逐项分类（诊断专用 / 测试开关 / 必须保留）

### 1.1 移除——M18/M20 诊断埋点与专用入口（生产源码真正删除，非默认 Off）

| 文件 | 移除项 |
| --- | --- |
| `apps/ime/src/latency_trace.cpp`、`include/llm_ime/latency_trace.h`、`tests/latency_trace_tests.cpp` | 整模块删除：原始事件 ring（kMaxRawEvents=8192）、DumpNow、LatencyDumpModeFromEnv（LLM_IME_LATENCY_DUMP）、RecordLatencyEvent/RecordAt、终态纪元区间、SetDumpMode/SetDumpSink/SetDumpSeamHook（专用测试接口）、EffectiveDumpMode |
| `apps/ime/src/text_service.cpp` | `#include latency_trace.h`；g_latency_scope_counter；ctor latency_scope_ 赋值；dtor ForgetScope；ActivateEx 的 SetTraceScope + BackendWorker trace_scope 实参；HandleKeyDown KeyDown/CommitWaitStart/End 三处埋点（保留 WaitForCandidateRefresh/refreshed/WriteDiagnostic）；CreateBackendWindow 5s 定时器武装；BackendWindowProc WM_TIMER→DumpNow、kLatencyDumpMessage 分支、WM_NCDESTROY KillTimer；EnqueueBackendResult candidate-only gate+ResultPosted；HandleBackendResults dispatch_at+ResultsDispatch 循环+ResultsApply 两处；UpdateCandidateUI trace_generation 形参与 content.generation 赋值 |
| `apps/ime/include/llm_ime/text_service.h` | kLatencyDumpMessage（WM_APP+43）、kLatencyDumpTimerId/kLatencyDumpTimerMs（5s）及注释；latency_scope_ 成员；UpdateCandidateUI 形参 |
| `apps/ime/src/candidate_window.cpp` | include；SetContent/ShowAt/FirstPaint/EndDraw 四处埋点；ShowAt paint 武装（paint_trace_pending_/generation/scope）；WM_PAINT trace 块；OnPaint trace_force_paint_failure_ 提前失败 |
| `apps/ime/include/llm_ime/candidate_window.h` | CandidateWindowContent::generation（注释自证 instrumentation only）；SetTraceScope/SetTraceForcePaintFailure；trace_scope_/trace_force_paint_failure_/paint_trace_pending_/paint_trace_generation_/paint_trace_scope_ |
| `apps/ime/src/backend_worker.cpp`、`include/llm_ime/backend_worker.h` | include；ctor trace_scope 形参与成员；RequestCandidates Enqueue 埋点（enqueued_at 捕获）；Run 的 WorkerDequeue/WorkerStale/WorkerEnd 三处（保留 started/cancelled_/continue 与 queue_us/round_trip_us 基线指标） |
| `apps/ime/CMakeLists.txt` | llm_ime_core 的 src/latency_trace.cpp；LlmImeLatencyTraceTests target+add_test；foreach 条目；text_service_tests TIMEOUT 60→30（回退 M20 提档，定时测试已删） |
| `apps/ime/tests/text_service_tests.cpp` | latency_trace.h include；TestPeer 的 Attach SetTraceScope 行、LatencyScope/CreateBackendWindow/BackendWindow/CandidateHwnd/EnqueueResult/HandleBackendResults/StartBackend 七个 latency 专用接口（非 latency 测试零引用，已 grep 证实）；TestLatencyKeyDownRecordsRealKeysOnly…TestLatencyTimerOffByDefault 全部 latency 测试与 SinkCollector/ChainFieldNumber/WaitForTerminalChain/PumpForMilliseconds/CountDumpBoundaries 辅助；wmain 9 条 latency 条目 |
| `apps/ime/tests/candidate_window_tests.cpp` | TestWindowLatencyTrace、TestWindowPaintFailureMarksError 及 wmain 条目、latency_trace.h include |

### 1.2 移除——M21 测试专用环境开关（生产源码真正删除）

| 文件 | 移除项 |
| --- | --- |
| `apps/backend-cpp/src/main.cpp` | `LLM_IME_CANCEL_TRACE` 读取、cancel_trace 分支、steps_before/hits_before 计数与 printf；注释段中 CANCEL_TRACE 句 |
| `apps/backend-cpp/src/engine.cpp` | `LLM_IME_CANCEL_EPOCH=0` 静态开关（取消检查改为恒开）；g_decode_steps/g_decode_cancel_hits 及两处 fetch_add；DecodeStepCount/DecodeCancelHitCount 定义；不再使用的 `<cstdlib>` |
| `apps/backend-cpp/src/engine.h` | DecodeStepCount/DecodeCancelHitCount 声明；类注释中 CANCEL_EPOCH/CANCEL_TRACE 句 |
| `apps/ime/tests/cancellation_tests.cpp` | SpawnBackend env 的 `LLM_IME_CANCEL_TRACE=1`；ParseTrace/TraceLine/TraceIndexOf/g_pipe_order/MarkPipe；TestDecodeStepsTrace 整步；http-order-truncate 的 trace hits 断言；epoch-race 改黑盒（见 1.4）；头部步骤注释同步 |

判定口径：`CANCEL_ONLY`/`TEST_MODEL`/`TEST_ASSETS`/`TEST_BACKEND_EXE`/`TEST_DEVICE` 仅存在于测试 TU 与 CMake 测试注入（不进发布二进制），属离线黑盒回归自身 plumbing，保留；`CANCEL_EPOCH`（现无任何设置者，纯死开关）与 `CANCEL_TRACE` 在生产源码，删除。

### 1.3 保留（真实修复 / 普通日志 / 行为）

- `WriteDiagnostic` frontend.log 体系（diagnostics.cpp/h + backend_launcher/registration/runtime_paths/pipe_client/text_service 调用）——基线 9e49888 即有，普通错误日志，非 M18/M20 埋点。
- pipe_server `PipeConnState` + PeekNamedPipe 断连 watcher + on_disconnect（M21 每连接绑定，真实修复）。
- engine `DecodeCancelScope` 四元组 thread_local + `NextDecodeRequestEpoch` + `SetDecodeCancelEpoch` 单调 max CAS + 嵌套作用域（外层 pipe-candidates 标记、内层 complete_sentence 才武装）+ eval_next 取消检查（恒开）——“ensure_session 后 complete_sentence 补全才可取消”的作用域原样保留。
- backend.cpp M21 R2 的 +5 行（M22 scope 文件，不动）；M22 词库文件（user_lexicon/dict/candidates/mixed_candidates/backend.cpp/backend CMakeLists）全部不动。
- device.cpp `LLM_IME_DUMP_DEVICES`（基线）、http_api/settings/device 无 M21 改动。
- BackendWorker 基线指标（queue_us/round_trip_us/BackendMetrics）与 Request::enqueued_at。
- 焦点/候选/提交行为、候选布局、kCandidateLayoutMessage、kBackendMessage。
- 诊断脚本（scripts/diagnostics/*）与历史文档（M18/M20/M21/M23 plans/deployments/specs）——审计保留；发布二进制不含诊断入口。
- CMake 取消回归块（add_subdirectory backend、LlmImeCancellationTests、TEST_MODEL/ASSETS/BACKEND_EXE ENVIRONMENT 注入）——离线黑盒回归所需。

### 1.4 取消回归的黑盒化（保留真实取消行为回归）

- `TestDecodeStepsTrace`：断言全部依赖 trace steps/hits → 整步删除（覆盖面由 stale-disconnect gen2==baseline、reconnect gen3==baseline、commit-trim-session 参考对比承接）。
- `TestEpochRace`（单调 max 纪元，原 trace 驱动）→ 黑盒重设计：
  1. 新会话 `m21-race`：conn_old 发 X、conn_keep 发 N（handler_mutex 串行，N 排在 X 后）；
  2. `ReadCandidates(conn_old)` 读回 X（X handler 结束 ⇒ N 开始解码；替代“等 race-X trace 行”的时序）；sleep 15ms（N 解码中，served_epoch 已盖章）；
  3. 先关 conn_keep（当前连接，cancel=N），5ms 后关 conn_old（旧连接，epoch=X<N，max 保 N）；
  4. 读回 conn_keep 上 N 的响应（被截断）；参考后端同序无断连跑 X_ref/N_ref（N_ref 完整）；
  5. 断言 `n.count>0 && n.packed != ref_n.packed`：RED（plain store 被 X 覆盖）⇒ N 完整 ⇒ n==ref_n 失败；GREEN（max 保 N）⇒ 截断 ⇒ 通过。非 vacuous（同会话谱系同输入，唯一差异 = 截断）。
- `TestHttpOrderTruncate`：HTTP 等值断言保留（黑盒），trace hits 断言删除。
- `TestStaleDisconnect` Phase A：gen1 在途取消仍执行（路径覆盖），注释由“trace asserts”改为黑盒口径（Phase B gen2 + reconnect gen3 承接断言）。

## 2. TDD 与验证步骤

1. **A（先更新回归）**：1.1 测试侧 + 1.2 测试侧 + 1.4 重设计 + CMake latency 清理；生产源码未动 → 隔离构建 + 全 CTest 必须绿（证明更新后的回归在净化前生产上成立；取消回归经 CMake ENVIRONMENT 注入模型门）。
2. **B（再净化）**：1.1 生产侧 + 1.2 生产侧删除；latency_trace 三文件 `git rm`。
3. **C（隔离验证）**：全新 configure（Release，`-DCMAKE_CXX_FLAGS="/utf-8 /arch:AVX2 /W4 /WX"`；ime 全 target /W4 /WX 本底已有；backend CMakeLists 为 M22/M15 scope 不改，ime_core 基线 /W3 + 本 flags 的 /WX 生效）→ 全量构建 → CTest 全量（13 测试，含 TextService/候选/取消黑盒）→ 二进制扫描：`LlmIme.dll`/`llm_ime_backend.exe` 无 `LLM_IME_LATENCY_DUMP`/`LLM IME latency dump`/`LLM_IME_CANCEL_TRACE`/`LLM_IME_CANCEL_EPOCH`/`cancel: type=`（ASCII+UTF-16 双扫）+ dumpbin /exports 无诊断入口 + 链接成功本身证明 ring/DumpNow/计数器符号不存在。
4. **D（记录）**：`docs/deployments/2026-12-15-production-debug-strip-final.md`：命令、北京时间、源码提交、二进制 SHA256、验证证据；提交并请求独立评审。

边界：不安装 live、不触发 UAC、不扰动当前后端（pid 6088）；构建/测试全部在 wt-24 隔离目录（`apps/ime/build-m24`、`.local/m24`）；所有 Bash 后台、pwsh UTF8、北京时间。

## 3. 判据（M23 口径，不夸大）

- 取消链 p99/max 下降为 M21 实证；>100ms 比例与 p95 判据未满足、体感未采集维持 M23 记录；本任务只净化源码与二进制，不重开延迟判据。