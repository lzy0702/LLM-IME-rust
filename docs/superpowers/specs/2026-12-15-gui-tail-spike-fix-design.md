# GUI 尾延迟尖峰修复设计（M21 gui-tail-spike-fix）

日期：2026-12-15（北京时间）。Mission M21，分支 `feat/gui-tail-spike-fix`（worktree wt-21）。
上游：M20（main `56014a9`）gui-latency-live-diagnosis；数据 `<verify-root>/gui-latency`。

## 1. 目标与验收口径

用户原话要点：键击渲染平均延迟不高（系统性能充足），目标是**不让突发尖峰造成卡顿**。
- 基线（M20 R4 复核，v10 live，n=325 terminal chains / 292 current）：total keydown_to_enddraw p50=24.284ms / p95=89.670 / p99=245.832 / max=355.266；worker_round_trip p50=2.551ms / p95=82.510 / p99=240.123 / max=345.009。
- 尾部焦点：current 链 >100ms 共 10 条，其中 9 条 worker 主导；top5 gen709/746/849/743/289。enqueue_to_worker >61ms 共 5 次（gen329/516/584/711/775；gen775 双尖峰）。cancelled 33 条单独集合（worker p50=72.531ms），不得笼统归因 Alt+Tab。
- 验收：同负载回放对比修复前后 p95/p99/max、>100ms 链比例、取消链；候选内容/焦点/既有行为不变（保留候选）。

## 2. 已确证的链路事实（v10 原始数据 + 源码）

1. **worker_round_trip 语义**：backend_worker.cpp `Run()` 中 WorkerDequeue→WorkerEnd，= 管道请求 + 后端 generate + 响应解析 + 候选合并（非纯 decode）。原始 op 行 `roundTripUs` 与链 `worker_round_trip` 逐 generation 一致（±1µs，284 公共 generation 全核对），故 op 行的 candidates/queueUs/墙钟完成时间可与链相联。
2. **enqueue 尖峰机制**：worker 单线程串行；新 generation 到达即 `CancelOutstanding` 取消在途管道请求（cancelled 链 worker p50=72.5ms = 被取消前已耗时）。gen711 的 enqueue_to_worker=65.8ms 即前序请求（gen710，cancelled）在管道中处理的时间。5 次 enqueue 尖峰与在途请求慢同源。
3. **后端耗时形态（op 行 285 条完成请求）**：
   - 长平台段：~20–23ms、~38–44ms、~60–66ms、~75–99ms 连续多代（如 gen307–317 六代 ~38.7–39.2ms / candidates=22；gen415–426 ~41–89ms / candidates 24–29；gen756–775 ~42–93ms / candidates 15–20；gen849–871 ~60–99ms / candidates 30–35）——平台内 candidates 数波动而延迟钉住 → 与**按键内容决定的解码次数**一致，与候选数无关。
   - 孤立尖峰：gen248=73ms、gen275=106ms、gen289=154ms、gen709=345ms、gen743=176ms、gen746=244ms、gen808=152ms、gen849=240ms，均夹在 ~0.5–2ms 快请求之间。
   - 快请求（1–2ms）多为 candidates=100–516 的长键（模型 top 匹配全覆盖 → 无补全解码）。
4. **UI 侧健康**：posted_to_dispatch p95=3.65ms、setcontent_to_showat p95=4.25ms、showat_to_firstpaint p50=2.68ms、firstpaint_to_enddraw p95=1.16ms；keydown_to_enqueue p50=54µs。尾部 = worker 主导（9/10）。
5. **管道层**：取消后 ClosePipe→下次请求重连（v10 final 段 pipe create success ×19、failure ×0）；pipe_server 监听实例常驻（ConnectNamedPipe 阻塞前已 CreateNamedPipe 下一实例），重连即成功，无 ERROR_PIPE_BUSY 等待证据。
6. **后端配置（live=v10 服务进程）**：PF 安装 `C:\Program Files\llm-ime\backend`，exe 2026-12-13 10:38；模型 MNN-Pocket-0.3B-Instruct-Q4_1.gguf（191.9MB）；backend-launch.env `LLM_IME_DEVICE=cpu`（ggml-cpu，非 iGPU）；ctx 默认 4096；LLM_IME_PROMPT_DEDUP 未设（prompt 双份）。

## 3. 根因假设（可证伪）

- **H1（主）补全解码次数**：worker_round_trip 尾部 = `complete_sentence`（backend.cpp）逐 syllable 组的顺序 `eval_next` 解码；次数 = top 模型匹配未覆盖的 syllable 组数（长累积键 → 多解码）。每次 eval_next = llama 解码 + 全词表 softmax + 600KB probs 分配（engine.cpp）。证伪：同键离线回放延迟不随解码次数分层 / 平台段不可复现。
- **H2 环境争用**：tower 多代理同机 CPU 争用抬高解码。证伪：engine 模式受控重复解码延迟稳定、平台段在低负载回放中复现。
- **H3 KV 增长**：n_past 随 commit 增长拖慢解码（会话晚期平台 60–99ms 高于中期 40ms）。证伪：engine 模式延迟 vs n_past 无趋势。
- **H4 trim 阻塞**：commit 触发 trim（90% ctx 重建 prefill）延迟下一个候选请求。证伪：v10 会话上下文估算 ~600–700 tokens ≪ 触发线 3643（4096−64 的 90%）；回放 /api/status contextTokenCount 实测。
- **H5 管道重连等待**：已排除（§2.5）。

## 4. 修复候选与 scope 映射

| 位置 | 内容 | scope |
| --- | --- | --- |
| engine.cpp `eval_next` | 全词表 softmax（max/exp+sum/scale 三遍）+ 每调用 600KB `vector<float>` 分配 | ✅ |
| backend.cpp `complete_sentence` | 解码循环本身（次数=内容驱动） | ❌（越 scope 需升级） |
| candidates.cpp / model_index.cpp | 过滤/排序 CPU 工作 | ❌ |
| backend_worker.cpp | worker 串行、取消、1500ms 超时 | ✅ |
| pipe_server.cpp / http_api.cpp / main.cpp / settings.* / device.* | 管道/HTTP/装配/配置 | ✅ |
| apps/ime/tests/** + apps/ime/CMakeLists.txt | 回归测试落点（backend 测试目录不在 scope） | ✅ |

## 5. TDD 与验证设计

- **RED**：apps/ime/tests 新增回归测试（链接 ime_core + llama 预构建树）：(a) `eval_next` 数值恒等（对参考三遍实现 max|Δ| 容差 + top-K 一致，保候选）；(b) 尾延迟相关断言——修复前对当前实现 FAIL（相对参考实现的耗时比 ≥ 阈值），修复后 GREEN。
- **负对照**：mem_load engine/pipe 同负载回放（PF 模型、device=cpu、隔离 data+pipe）；analyze-gui-latency.py 合成夹具（M20 R4 已验）；测试夹具负对照（错值断言 FAIL）。
- **对比口径**：修复前后同机同负载 p50/p95/p99/max、>100ms 比例、取消链；离线（不部署 live、不动 HKCU/env、不启测试宿主、不扰动 live 后端）。

## 6. 路由回退后的只读追踪与协作取消设计（2026-12-15，主会话 inbox 3fd407a3）

### 6.1 取消路径事实（源码只读）

- **前端取消触发**：`BackendWorker::RequestCandidates`（backend_worker.cpp:50-79）先 `latest_generation_.store(gen)` 再 `client_.CancelOutstanding()`（有在途 candidates 时 SetEvent(cancel_event_) + CancelIoEx）→ 在途 `PipeClient::Request` 的 `WaitForIo` 在 {io_event_, cancel_event_} 上等待 → cancel 唤醒 → `RequestCancelled` → `ClosePipe` → `Run()` 捕获 → cancelled 结果 + WorkerEnd(2)。
- **取消只打断 IO 等待**：post-IO 的 parse/merge/callback/stats 尾巴不被打断；**backend 侧 generate 完全不被打断**（pipe_server `handler_mutex` 串行，generate 跑完才释放；N+1 的 handler 等 mutex = N 的 generate 剩余段）。
- **eval_next 循环可协作停止**：`complete_sentence`（backend.cpp，M15）`while (used < rest.size() && !probs.empty())` —— engine `eval_next` 返回 `{}` 即 break，**无需改 backend.cpp**；取消源 = pipe_server 每连接 watcher（PeekNamedPipe 轮询，不消费字节，与服务线程 ReadFile 并行）检测客户端断开 → `on_disconnect(true)` → main.cpp 置 `SetDecodeCancelEpoch(当前 request epoch)` → `eval_next` 检查 `cancel_epoch >= request_epoch` 返回 `{}`。epoch 单调：request epoch 每 handler 递增（main.cpp handler lambda 打戳），下一 request epoch+1 > cancel epoch → 自然复位。
- **排队时机**：N+1 在 keydown 即入队（串行 worker）；worker 释放时点 = N 的完成路径（IO 取消传播 + post-IO 尾巴）或 N 的 stale-skip（dequeue 时非 latest 直接跳过，不过 backend）。
- **v10 证据**：gen711 enqueue_to_worker=65.8ms = 709 完成尾巴（709 outcome=current → cancel 未命中其 IO 等待 → 709 已在 post-IO 段）；cancelled 链 worker p50=72.5ms = 被取消前 IO 等待；mode-2 剩余段（N generate 超出 cancel 的部分）v10 不可直接测 → 故障注入 harness 测。

### 6.2 harness（apps/ime/tests/cancellation_tests.cpp，LlmImeCancellationTests）

- `io-wait-cancel`：取消传播 sanity（gen1 300ms server delay，gen2 100ms 到达 → gen1 cancelled、gen2 served）——前后皆 PASS。
- `post-io-tail-bound`：340 候选 payload parse+merge ≤10ms/轮 —— **PASS 即否定 mode-1（post-IO 尾巴）主导**（gen711 读法撤回）。
- `cancelled-backend-tail`（model-gated，LLM_IME_TEST_MODEL/ASSETS/DEVICE）：真实 RunPipeServer+Backend+BackendWorker，gen1 长键 generate 中 gen2 到达取消 → gen2 round_trip ≤250ms 预算；**RED=修复前（gen2 吸收 N 剩余 generate 段）→ GREEN=修复后（epoch 停循环）**。

### 6.3 修复范围

- pipe_server.cpp/h（watcher + on_disconnect 参数）、engine.cpp/h（epoch API + eval_next 检查）、main.cpp（epoch 打戳 + on_disconnect 接线）——全在 M21 scope；**backend.cpp/candidates.cpp/backend CMakeLists（M15）零改动**；backend_worker.cpp 不改（mode-1 已否定）。

## 7. R1 评审返工设计（2026-12-15，review r1 p1-4items，fix-then-merge）

评审基线 `6297d58`。四项 P1 与对应设计（全在 M21 scope，backend.cpp/candidates.*/backend CMakeLists = M15 零改动）：

### 7.1 取消状态按连接/请求绑定（P1-1）

- 旧缺陷：main 全局 `current_request_epoch` + `pipe_server on_disconnect(bool)` 无连接身份 → 旧连接晚断连把 cancel epoch 写成最新请求的编号，误伤活跃请求；HTTP 从不自打戳，断连后持续命中取消条件。
- 新设计：`PipeConnState { atomic<int64_t> served_epoch }` 每连接一份；pipe handler 在 handler_mutex 下把本次 dispatch 的 epoch 写入**本连接**的 served_epoch；watcher 断连回调携带该连接状态 → main `SetDecodeCancelEpoch(conn.served_epoch)`。引擎侧 `eval_next` 判 `cancel_epoch >= 本请求 epoch`（thread_local，由 `DecodeCancelScope` 在 handler 线程打戳）→ 旧连接晚断连 target 是更老 epoch（< 新请求）自然不误伤；多连接/重连各自独立；HTTP 线程无 scope（`t_cancel_allowed=false` 默认）→ 永不受影响。
- `LLM_IME_CANCEL_EPOCH=0` 保留为 RED/A-B 复现门。

### 7.2 取消检查仅 candidates 补全循环（P1-2）

- 旧缺陷：全局检查对 commit/session/reset/trim/HTTP 一律生效；`eval_next` 空结果被 backend.cpp 当作正常概率继续重建元数据（commit_offset_/context_tokens_/用户词学习 vs 引擎 n_past 不推进；trim/会话回放同）。
- 新设计：`DecodeCancelScope(cancellable)` 每 dispatch 开（RAII，thread_local epoch + allowed，析构还原）；仅 pipe candidates dispatch 传 true → commit/trim/session/HTTP 路径取消检查恒关 → 空 probs 不再出现 → KV/元数据一致性保持。complete_sentence 自带 `seq_rm(restore_pos)` 恢复 KV，取消只省解码不损状态。backend.cpp 零改动；若评审要求更强一致性保证再升级协调。

### 7.3 测试重构：真实 Backend + 消 ODR/堆损坏（P1-3）

- 旧 harness：测试 exe 内 engine-only 合成 server（两树各自定义 `llm_ime::Candidate` 同程序 = ODR UB；0xC0000374 仅以 engine-only 绕开）；gen2 失败可判 PASS。
- 新 harness：**backend = 真实产品 exe**（test spawn，独占 pipe + HTTP，model/assets 经 env）；测试 TU 仅 ime 头文件 → 单一 Candidate 定义（ODR 消除）、无进程内 Backend/dict（堆损坏面移除，真实 Backend 在产品 exe 内运行 = live 同路径）；手动 LIM1 管道驱动 → 断连时序确定；断言：响应 error 字段、候选内容（packed 串 vs baseline/reference 全等）、**实际解码步数**（`LLM_IME_CANCEL_TRACE=1` stdout：每 dispatch `steps`/`cancel_hits`）；primary（注入断连）vs reference（同序列无断连）双后端对照。
- 用例：stale-disconnect（Phase A 在途取消 gen1 早停 + Phase B 晚断连保护 gen2 + 重连）、http-parallel（断连窗口 HTTP candidates 与 reference 全等）、commit-trim-session（ctx 512 触发 trim；commit 中途断连后候选/会话 save-load 与 reference 全等；trim 实际触发守卫）、decode-steps-trace。

### 7.4 在途取消回放（P1-4）

- 旧负载（mem_load send_recv / replay fingerprint）逐请求同步等待 → 无在途取消 → §4.2 的取消收益归因撤回（降为合成线索）。
- 新回放：`replay-tail-latency.py --scenario cancel`（fingerprint 键流 = 同 prompt；每请求新 pipe 连接；上一连接在上一请求解码中关闭 = 前端 CancelIoEx+ClosePipe 语义；latency_i 吸收被取消前驱的串行 handler 等待 = worker_round_trip 语义）；A/B = `LLM_IME_CANCEL_EPOCH=0` vs 默认同栈同 prompt；统计取消链与后续 p50/p95/p99/max、>100ms；**无改善边界保留**（CPU A/E、igpu A/E、fingerprint 分层）。

### 7.5 R1 执行结果（北京 2026-12-15 04:19-05:00）

- RED run 14：stale-disconnect / http-parallel / commit-trim-session / decode-steps-trace 四段 FAIL + post-io PASS（旧全局 epoch + 无 trace）。
- GREEN run 23：五段全 PASS（0 failures）：stale gen2 packed==baseline（warm 139.9ms、close 0.5×warm 入窗）；HTTP 7601B 全等；commit/trim/session 一致（trim 触发 ctx 628 ∈ [600,660]）；trace baseline=10 / gen1 早停 hits=1 / gen2 hits=0 steps>0 / commit hits=0（candidates-only 门证实）。
- 完整 CTest 13/13 100%（#13 Passed 196.99s）；backend 套件 dict/settings/context/chat/cand 全 0。
- cancel 回放 A/B：hits ON=3 / OFF=0；记录行 n=27：OFF p95=122.05/max=238.54/>100ms 4 vs ON p95=143.24/max=156.71/>100ms 3；长键尾部缩短（37B max 238.5→156.7）、p50/p95 噪声带 → **不宣称全面削峰**（§4.2 归因撤回维持）。

### 7.6 R2 设计（2026-12-15，review r2 p1-1items+P2，基线 bc6040f）

- **P1 取消作用域**：candidates 整 dispatch 取消门覆盖 `ensure_session`/`replay_session`（backend.cpp:583-585 → 231-250）：新会话/逐出会话的 replay eval_next 被取消返回空后仍写 context_tokens_/commit_offset_/session 元数据而 n_past_ 不推进 → 后续候选分叉（评审 8/8，steps=0/cancel_hits=2）。修法 = 取消门精确化：`DecodeCancelScope` 嵌套（外层 dispatch cancellable=false + 打戳/记录 PipeConnState；内层 `Backend::complete_sentence` 复用 dispatch epoch 仅置 allowed）→ replay/commit/trim/session/HTTP 恒不可取消；backend.cpp 入 M21 scope 仅此最小改动（tower 授权，backend.h 未动）。回归 replay-disconnect：新会话 + 逐出 replay 立即断连，post 候选 vs reference 全等。
- **P2 单调 epoch**：SetDecodeCancelEpoch 普通 store → 旧连接晚断连压低新 epoch → 当前在途请求取消丢失（评审 3/10 轮 hits=0 steps=9）。修法 = CAS max；回归 epoch-race（当前先断 + 旧后断 5ms → hits≥1 && steps≤4）。
- **P2 报告**：§4.2:63-64 同步负载取消收益因果句删除（保留 §4.3 有限结论）。

### 7.7 R2 执行结果（北京 2026-12-15 ~05:15-05:27）

- RED（bc6040f exe）：replay-disconnect FAIL（新会话分叉）+ epoch-race FAIL（hits=0 steps=8）；其余 5 段 PASS。
- GREEN：7 段全 PASS（TEST_EXIT=0）：replay-disconnect（新会话+逐出 vs reference 全等）、epoch-race（hits≥1 && steps≤4）、R1 五段维持。
- 完整 CTest 13/13 100%（#13 Passed 38.66s，总 78.45s）；backend 套件全 0。
- cancel 回放 A/B 重跑：hits ON=6/OFF=0；n=27：OFF p95=185.76/p99=247.56/max=247.56 vs ON p95=159.76/p99=189.93/max=189.93、>100ms 同 4/27、p50 噪声 → 维持限定结论。

### 7.8 R3 设计（2026-12-15，review r3 p1-1items+P2，基线 a4dc804）

- **P1 反向交错**：HTTP 先开始 → 较新 pipe 排队 → pipe 断连：R2 内层 `complete_sentence` scope 在 HTTP 线程 depth-0 以自打更老 epoch 武装 → `cancel(N_pipe) >= N_http` 截断在途 HTTP（5/5，primary trace hits=2/轮 vs reference 0）。修法 = **作用域继承**：外层 pipe dispatch scope（depth-0）打戳 + `t_pipe_candidates` 标记 + allowed=false；内层补全 scope 仅 depth>0 且 t_pipe_candidates 时武装（复用外层 epoch → 取消只匹配所属请求）；HTTP 直接 complete_sentence（depth-0 无外层）恒不武装。replay/epoch/stale 修复维持（pipe candidates 外层标记 + 内层武装同 R2）。回归 http-order-truncate：HTTP body vs reference 全等 + pipe trace hits≥1。
- **P2 选择器**：`LLM_IME_CANCEL_ONLY` 按步名子串映射（含 replay/epoch/http-order）；未匹配任何步显式非零失败（消除 ONLY=replay/epoch 空跑假绿）；文档命令逐段复验。
- **RED**（a4dc804 exe + http-order-truncate 新测试）：FAIL `HTTP candidates truncated by newer pipe disconnect: primary=7357 reference=7621`；余 7 段 PASS；TEST_EXIT=1。
- **GREEN**：8 段全 PASS ×2 轮（green2/green3，TEST_EXIT=0）：http-order-truncate（HTTP body vs reference 全等 + pipe trace hits≥1）、R2 七段维持。
- **选择器复验**：`ONLY=replay` → replay-disconnect 实跑 PASS（新会话+逐出一致）；`ONLY=foo` → `no step matched selector 'foo'` 显式非零；epoch-race 改 trace 驱动 → hits=1/steps=2（原固定关闭点晚于冷启动 X 派发 → hits=0/steps=9 假绿）。
- **完整 CTest**：13/13 100%（ctest6：#13 Passed 12.89s、总 54.99s；R3 负载带 ×5 #13 Timeout：ctest1-3 300s → CMakeLists #13 TIMEOUT 300→600（测试基建余量）→ ctest4/5 600.03s/600.01s（stale exe）→ 清 18 orphan backend + 重编后全绿；同 exe 直跑 ~40s、评审单跑 146.07s）。backend 套件全 0（dict/settings/context/chat/cand）。
- **cancel 回放 A/B 重跑**：hits ON=3/OFF=0；n=27：OFF p50=2.72/p95=187.15/p99=197.61/max=197.61 vs ON p50=2.86/p95=149.29/p99=188.13/max=188.13、>100ms 4→5、p50 噪声带 → 维持 R1/R2 限定结论；R2 CSV 同法重算全等（口径校准）。

## 8. 边界

- DWM 合成、KeyDown 前投递不可测（M20 同）。
- 回放 = 合成键流，非用户硬件键击；键流以 v10 op 行指纹（candidates/延迟平台）+ FixedKeys 近似。
- v10 逐键 keys 未落盘（ring KeyDown detail=wparam 不入链行）；回放键流为推断重建，以延迟指纹对齐验证。