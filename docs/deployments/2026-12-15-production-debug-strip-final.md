# 生产诊断净化执行记录（M24 production-debug-strip-final）

日期：2026-12-15（北京时间）。分支 `feat/production-debug-strip-final`（worktree wt-24，base main `03a87aa` = M23 merge）。计划：`docs/superpowers/plans/2026-12-15-production-debug-strip-final.md`。
用户原话：“当前为了调试增加了很多功能，在功能完全正常后，应该生成一个去掉这些调试接口的release版”。

## 0. 阅读基线

- M18 `f0c8b87`（full-path GUI latency instrumentation）+ R7–R13 迭代：latency_trace 模块（ring/DumpNow/LLM_IME_LATENCY_DUMP/专用测试接口）、全路径埋点、候选窗 paint 钩子与 trace 接缝、专用测试。
- M20 `9cb9653`（v10 进程内 5s WM_TIMER 落盘）：backend 窗定时器武装/WM_TIMER→DumpNow/WM_NCDESTROY KillTimer + text_service_tests 定时测试 + TIMEOUT 30→60。
- M21 `cfd96e1`…`77467fa`（merge `e8cb94b`）：pipe_server 每连接取消绑定 + engine 取消纪元（单调 max CAS）+ complete_sentence 嵌套作用域 + main.cpp CANCEL_TRACE + engine CANCEL_EPOCH 死开关 + 取消回归套件。
- M23 `03a87aa`（`docs/deployments/2026-12-15-gui-cancel-live-verification.md`）：p99/max 下降实证；**>100ms 比例上移（5/32=15.625% vs 3.425%）、p95 上移、体感未采集——维持不夸大**；离线口径：Q4_K_M 模型 + PF assets + CTest 13/13。
- M22 词库 blocked：user_lexicon/dict/candidates/mixed_candidates/backend.cpp/backend CMakeLists 全部未触碰。

## 1. 移除清单（生产源码真正删除，非默认 Off/死代码）

| 文件 | 移除 |
| --- | --- |
| `apps/ime/{include/llm_ime/latency_trace.h, src/latency_trace.cpp, tests/latency_trace_tests.cpp}` | 整模块 git rm：ring（kMaxRawEvents=8192）、DumpNow、LatencyDumpModeFromEnv、RecordLatencyEvent/RecordAt、终态纪元区间、SetDumpMode/SetDumpSink/SetDumpSeamHook、EffectiveDumpMode |
| `apps/ime/src/text_service.cpp` + `include/llm_ime/text_service.h` | latency include、g_latency_scope_counter、ctor/dtor scope 赋值与 ForgetScope、ActivateEx trace 实参+SetTraceScope、KeyDown/CommitWaitStart/End 埋点、CreateBackendWindow 5s 定时器、BackendWindowProc WM_TIMER/kLatencyDumpMessage 分支/KillTimer、EnqueueBackendResult gate、ResultsDispatch 循环、ResultsApply×2、UpdateCandidateUI trace_generation 形参、kLatencyDumpMessage/kLatencyDumpTimerId/kLatencyDumpTimerMs 常量、latency_scope_ 成员 |
| `apps/ime/src/candidate_window.cpp` + `include/llm_ime/candidate_window.h` | latency include、SetContent/ShowAt/FirstPaint/EndDraw 埋点、ShowAt paint 武装、OnPaint trace_force 接缝、WM_PAINT trace 块、CandidateWindowContent::generation、SetTraceScope/SetTraceForcePaintFailure、trace_scope_/trace_force_paint_failure_/paint_trace_pending_/paint_trace_generation_/paint_trace_scope_ |
| `apps/ime/src/backend_worker.cpp` + `include/llm_ime/backend_worker.h` | latency include、ctor trace_scope 形参/成员、RequestCandidates Enqueue 埋点、Run WorkerDequeue/WorkerStale/WorkerEnd 埋点（保留 started/cancelled_/continue 与 queue_us/round_trip_us 基线指标） |
| `apps/backend-cpp/src/main.cpp` | LLM_IME_CANCEL_TRACE 读取 + cancel_trace printf 块 + steps/hits 计数；注释 CANCEL_TRACE 句 |
| `apps/backend-cpp/src/engine.cpp` + `engine.h` | LLM_IME_CANCEL_EPOCH 静态开关（取消检查恒开）、g_decode_steps/g_decode_cancel_hits + 两处 fetch_add、DecodeStepCount/DecodeCancelHitCount 定义与声明、不再使用的 `<cstdlib>`、注释 CANCEL_EPOCH/CANCEL_TRACE 句 |
| `apps/ime/CMakeLists.txt` | llm_ime_core 的 latency_trace.cpp、LlmImeLatencyTraceTests target+add_test、foreach 条目；text_service_tests TIMEOUT 60→30（回退 M20 提档） |
| `apps/ime/tests/{text_service_tests.cpp, candidate_window_tests.cpp}` | latency 专用测试与辅助（SinkCollector/ChainFieldNumber/WaitForTerminalChain/PumpForMilliseconds/CountDumpBoundaries）、TestPeer 七个 latency 专用接口、Attach SetTraceScope、wmain latency 条目、TestWindowLatencyTrace/TestWindowPaintFailureMarksError、latency include |

保留：WriteDiagnostic frontend.log 体系（基线 9e49888 普通错误日志）、pipe_server 每连接绑定+断连 watcher、engine DecodeCancelScope 四元组+单调 max+嵌套作用域+恒开取消检查、backend.cpp M21 R2 +5 行（M22 scope）、M22 词库文件、device.cpp DUMP_DEVICES（基线）、BackendWorker 基线指标、焦点/候选/提交行为、kBackendMessage/kCandidateLayoutMessage、诊断脚本与历史文档（审计）、CMake 取消回归块与 TEST_MODEL/ASSETS/BACKEND_EXE 注入（离线黑盒 plumbing，不进发布二进制）、CANCEL_ONLY/TEST_* 测试 harness 选择器（仅测试 TU）。

## 2. 取消回归黑盒化（保留真实取消行为回归）

- `TestDecodeStepsTrace` 整步删除（断言全依赖 CANCEL_TRACE stdout）；覆盖面由 stale-disconnect gen2/reconnect==baseline、commit-trim-session 参考对比承接。
- `TestHttpOrderTruncate`：HTTP 等值断言保留，trace hits 断言删除。
- `TestEpochRace`（单调 max）三轮黑盒化：v1 赛后补发 candidates 对比参考（失败：候选列表对截断不敏感，dict 主导）→ v2 contextTokenCount 差（失败：candidates dispatch 不更新 context_tokens_，stale-disconnect 实证 116→116）→ **v3 `/api/inputlog` lastCandidates 词表对比**：note_candidates 对每次 dispatch（含 pipe 写已关闭连接）都记录词表 → primary（截断 N）vs reference（完整 N_ref）必须不同；RED（plain store 覆盖）⇒ 相等 ⇒ 失败。实证：`epoch race OK (inputlog lastCandidates primary n=35 reference n=36)`。
- `TestStaleDisconnect` Phase A 注释改黑盒口径（在途路径仍执行；断言由 Phase B + reconnect 承接）。

## 3. TDD 与执行时间线（北京时间，2026-12-15）

- ~22:38 计划文档（T1）。
- 22:40–22:44 A 步：取消套件黑盒化 + latency 测试/CMake 清理（测试先行）。
- 22:42:52–22:45:1x 净化前检查点（生产未动 + 更新后回归）：12/13，#13 epoch-race v2 FAIL（ctx 盲）；其余全绿。
- 22:47:43–22:47:57 cancel-only v3：PASS 13.77s（epoch-race 黑盒判据成立）。
- 22:48–22:49 B 步：生产源码净化 + latency 三文件 git rm。
- 22:49:37 / 22:50:21 / 22:50:4x–22:51:4x 净化后三轮：ninja 陈旧对象事故（core/protocol、product/stability、text_service/candidate_window 三批 obj 未按 header 变化重编）→ 链接失败与 #4(23 失败)/#5 假失败。
- 22:52–22:54 A/B 判定：stash 生产+原 CMake+更新测试 → 双目标 PASS；stash pop + 删对象目录全清重编 → 双目标 PASS（failed_count=0）⇒ 假失败系 ninja 漏编，非 hunk 行为。
- 22:54:3x–22:55:55 终轮（全清）：build OK 22:55:20；**CTest 12/12 全过（35.18s；#4 0.22s、#5 0.62s、#12 14.16s）**；ctest OK 22:55:55。
- 22:56–22:57 发布二进制扫描：scan failures=0。

## 4. 构建口径（隔离，wt-24 `apps/ime/build-m24`，不动 live）

- 驱动：`.local/m24/m24-isolated.ps1`（VsDevCmd VS2022 Enterprise 钉扎 MSVC 14.44.35207 + VS cmake/ninja；M23 基线 `-DCMAKE_BUILD_TYPE=Release -DCMAKE_CXX_FLAGS="/utf-8 /arch:AVX2 /W4 /WX /EHsc /D_CRT_SECURE_NO_WARNINGS"`；tools=wt-21/.tools；模型 `model-prep/MiniCPM5-1B/gguf/MiniCPM5-1B-Q4_K_M.gguf`；assets=PF `backend/assets`；取消回归经 CMake ENVIRONMENT 注入）。
- /W4 /WX 落点：ime 树全部 target 本底 `/W4 /WX`（llm_ime_core/LlmIme/9 测试 target）；backend `ime_core` target `/W3` 覆盖全局 `/W4`（cl D9025 重写警告，backend CMakeLists 为 M22/M15 scope 不改）+ 全局 `/WX /EHsc` 生效；backend exe target 无 target 级 /W → `/W4 /WX /EHsc`。
- 链接成功本身即证明 ring/DumpNow/取消计数器符号不存在（latency_trace 不在 lib；无残留引用）。

## 5. 发布二进制证据（`.local/m24/m24-scan.ps1`，ASCII+UTF-16 双扫）

- 标记全 absent ×10 ×2 二进制：`LLM_IME_LATENCY_DUMP`、`LLM IME latency`、`latency chain`、`latency dump`、`LLM_IME_CANCEL_TRACE`、`LLM_IME_CANCEL_EPOCH`、`cancel: type=`、`DumpNow`、`LLM_IME_TEST_MODEL`、`latency_trace`；scan failures=0。
- 导出：LlmIme.dll 仅 4 个标准导出（DllCanUnloadNow/DllGetClassObject/DllRegisterServer/DllUnregisterServer）；llm_ime_backend.exe 无导出。
- SHA256：`LlmIme.dll = 1C3DD4F5547EB2E5F71BA15DA12513700A18FF2B0D58FE3FF0AD69C697CF9829`（746496B）；`llm_ime_backend.exe = C0B32468353976BE4B3C3A140371539FD7B17EF9CF12F6A71F2ED62D932CB287`（1231360B）。

## 6. 边界与残留

- 不安装 live、不触发 UAC、不扰动当前后端（pid 6088 未动）；构建/测试全在 wt-24 隔离目录（`apps/ime/build-m24`、`.local/m24`）。
- M22 scope（user_lexicon/dict/candidates/mixed_candidates/backend.cpp/backend CMakeLists）零改动；取消作用域/候选/焦点/提交/模型配置零改动。
- ninja 陈旧对象为环境性事故（三批 obj 漏编）：A/B + 全清重编后双目标与全量 CTest 均绿；评审若复跑建议先删 `CMakeFiles/*.dir` 或全清。
- `CANCEL_ONLY`/`LLM_IME_TEST_MODEL/ASSETS/BACKEND_EXE/DEVICE` 保留为离线黑盒 harness plumbing（仅测试 TU/CMake ENVIRONMENT，发布二进制扫描 absent）。
- M23 判据口径不重开（>100ms 比例/p95/体感维持 M23 记录）；本任务只净化源码与二进制。
- 脚本/历史文档（scripts/diagnostics、M18/M20/M21/M23 plans+deployments+specs）审计保留。

## 7. 产物与复现

- 文档：本文件 + 计划文档（入 Git）。源码：见 §1（13 改 + 3 删）。
- 复现（worktree 根，北京时间戳由脚本打印）：`pwsh -NoProfile -File .local/m24/m24-isolated.ps1`（构建+全 CTest）；`.local/m24/m24-cancel-only.ps1`（仅取消回归）；`.local/m24/m24-ab.ps1`（双目标直跑）；`.local/m24/m24-scan.ps1`（二进制扫描+SHA256）。四脚本在 `.local/m24/`（gitignore，不入 Git）。
- 源码提交 = 本次提交（tower 评审请求随 `tower.complete` 发出）。