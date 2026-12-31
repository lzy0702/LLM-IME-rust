# GUI 尾延迟尖峰修复计划（M21 gui-tail-spike-fix）

设计：`docs/superpowers/specs/2026-12-15-gui-tail-spike-fix-design.md`。分支 `feat/gui-tail-spike-fix`（wt-21）。时间一律北京时间。

## Task 1 — 诊断与根因假设（完成 2026-12-15）

- 读 M20 报告（`docs/deployments/2026-12-14-gui-latency-live-diagnosis.md`）、R4 评审（`.tower/comms/reviews/review-feat-gui-latency-live-diagnosis-gui-live-review-r4-r1.md`，clean/merge）、v10 原始三段日志（`llm-ime-verify/gui-latency/data-host/diagnostics/frontend-v10-{seg1,seg2,final}.log`）与 backend_worker/engine/pipe_server/pipe_client/backend/candidates/model_index 实现。
- 关联结论（详设计 §2/§3）：op 行 roundTripUs == 链 worker_round_trip（±1µs）；enqueue 尖峰 = 串行 worker 被在途慢请求占用；延迟平台段/孤立尖峰由按键内容（补全解码次数）驱动；live 后端 = PF MiniCPM5-1B-Q4_K_M、igpu（OpenVINO GPU.0）、PROMPT_DEDUP=1、ctx 4096（sessions\1\backend-launch.env 覆盖）。
- 假设 H1–H5 入设计文档，H5（管道重连）已排除。

## Task 2 — 同负载负对照回放（完成 2026-12-15，tower 决定已并入）

回放结果（详报告 §2）：
- R-a live 栈（PF exe + MiniCPM5-1B igpu + sessions\1 配置，隔离 data/pipe）：fingerprint 复现按键内容分层 —— ni=0.4-0.7ms、zhongguorengongzhineng=31.7ms、jintiantianqihenhaoaosheng=61.4ms、37 字节长键=120-132ms（6 次确定性）；首请求 237ms 一次性 warmup；trim 场景：trim=3.1s commit 尖峰（ctx>3628 触发 3 次）、候选相位不受影响（49-58ms 平稳，ctx 673→3512 仅 +5%）。
- R-b 引擎分解（worktree CPU 构建，mem_load engine）：单 token eval_next=14.9-18.8ms（n_past 29-77 无趋势）；ime_probe n_vocab=130560。
- H1 成立（解码次数×单次成本）；H2 次要（重复间 ±10ms）；H3 可忽略；H4 v10 未触发；H5 排除。
- tower 决定（inbox 2026-12-15）：本轮仅 engine.cpp eval_next 热路径（SSE2/exp 近似 + 去零初始化，RED 先行，AVX2 基线、不得要求 AVX-512/AMX）；backend.cpp 解码封顶留后续协调；backend CMakeLists=M15 不改 → scripts/diagnostics/m21-offline-build.ps1 注入 stub ggml-openvino.lib + PF ggml-openvino.dll/OpenCL.dll，默认 OPENVINO=ON 走原生 CMakeLists（worktree igpu 亦可跑）。

## Task 3 — TDD RED→GREEN 单一最小修复

- RED：apps/ime/tests 新增回归测试（经 apps/ime/CMakeLists.txt 注册，链接 backend ime_core + llama 预构建树）：
  - 数值恒等守护：优化后 softmax 归一化对参考三遍实现 max|Δ| 容差 + top-K 一致（保候选）。
  - 尾延迟断言：n_vocab=130560（ime_probe 实测）规模下优化路径耗时 < 参考路径 × 0.85；修复前（同码路径）FAIL。
- GREEN：engine.cpp `SoftmaxFullVocab` 最小修复（去零初始化 + AVX2/标量 exp 近似，容差 1e-5），候选/焦点/行为不变（tower 决定：本轮仅 engine 热路径；AVX2 基线、不要求 AVX-512/AMX）。
- 负对照：夹具错值断言 FAIL；既有 latency_trace/protocol_stress 测试全绿。

## Task 4 — 离线全量验证与前后对比

- worktree：Release /W4 /WX 构建（backend-cpp + ime）、ime 完整 CTest、TextService 测试、backend 适用测试（dict/settings/context/chat_template/cand/mem_load，手动跑，模型=MiniCPM5 Q4_K_M）。
- 同负载对比：回放修复前后 p50/p95/p99/max、>100ms 比例、取消链（CPU：worktree 构建前后同栈；igpu：PF exe=修复前 vs worktree+stub OV 注入=修复后）；记录未测边界（用户硬件键击流 = 合成回放近似）。
- 不部署 live、不改 HKCU/env、不启测试宿主、不扰动 live 后端（3 个 llm_ime_backend.exe 在跑，仅内存占用）。

## Task 5 — 提交与评审

- 源码/脚本/报告（北京时间）提交 wt-21；`docs/deployments/2026-12-15-gui-tail-spike-fix.md` 报告；tower.complete 请求独立评审。

## 路由回退后阶段（2026-12-15，主会话 inbox 3fd407a3）

- **P1 清理**（ae7cc89）：engine 还原 main、tail_spike_tests 移除、CMake 槽位留给 cancellation 回归。
- **P2 只读追踪**：取消路径事实入 spec §6.1（取消只打断 IO 等待；backend generate 不中断；eval_next 可协作停止——complete_sentence 以空 probs 断循环，backend.cpp 零改动）。
- **P3 TDD**（cfd96e1）：cancellation_tests（post-io-tail-bound 0.031ms 否定 mode-1；cancelled-backend-tail RED 302.2 → GREEN 179.4，预算 250）+ cfd96e1 修复（watcher + epoch + main 接线）。脚手架：pipe_client/backend_worker printf 与 watcher env 门已清；engine epoch env 门保留作 RED 复现。
- **P4 A/B 同栈同 prompt**（完成 2026-12-15，北京 03:42-03:56）：before=`ae7cc89` exe（`.local/m21-before-dir`）/ after=`cfd96e1` 双 exe；CPU A p50 5.17→3.61 / p95 18.28→17.50（n=240），igpu B p95 26.64→16.74（−37%）；>100ms 两侧同（CPU A 1/240）；416 行候选 top1/count mismatch=0；fingerprint >100ms 7/54 两侧同、分层保持。归因：igpu A/E 上移 = prompt 225→233 漂移 + 独立 OV 路径（详报告 §4.2）。
- **P5 全量 CTest**（完成 2026-12-15）：ime 13/13（40.76s，llm_ime_cancellation_tests Passed 0.60s，model env 经 CMake cache→test ENVIRONMENT 注入）；报告 §4/§5/§6 回填 + spec/plan/start-replay-backend `-ExeDir` 同提交；评审 = tower review 步。

## R1 评审返工（2026-12-15，review r1 p1-4items fix-then-merge，基线 6297d58）

设计详 spec §7。四项 P1：

- **R1-1 取消按连接/请求绑定**：PipeConnState.served_epoch 每连接（handler_mutex 下打戳）；watcher 回调带连接状态 → cancel epoch = 该连接 served epoch；eval_next 判 thread_local（DecodeCancelScope RAII）。覆盖旧连接晚断连/多连接/重连/HTTP 并行。
- **R1-2 取消检查仅 candidates**：DecodeCancelScope(cancellable)；commit/session/reset/trim/HTTP 恒关 → KV/元数据一致性保持（backend.cpp M15 零改动）。
- **R1-3 测试重构**：backend = 真实产品 exe（spawn + 独占 pipe/HTTP）；测试 TU 仅 ime 头（消 ODR/堆损坏面）；手动 LIM1 驱动定序断连；断言 error/候选全等/解码步数（CANCEL_TRACE）；primary vs reference 双后端。
- **R1-4 在途取消回放**：replay-tail-latency.py --scenario cancel（新连接/请求 + 上一连接解码中关闭）；A/B = CANCEL_EPOCH 0 vs 默认；§4.2 取消收益归因撤回（合成线索）。

执行：RED（run 14：4 段全 FAIL + post-io PASS，vs 6297d58 exe）→ GREEN（run 23：5 段全 PASS，0 failures；trim 触发 ctx 628 ∈ [600,660]；trace baseline=10/gen1 早停 hits=1/gen2 hits=0/commit hits=0）→ cancel 回放 A/B（hits ON=3/OFF=0；记录行 n=27：OFF p95=122.05/max=238.54/>100ms 4 vs ON p95=143.24/max=156.71/>100ms 3；长键尾部缩短、p50/p95 噪声带 → 不宣称全面削峰）→ 完整 CTest 13/13 100%（#13 cancellation Passed 196.99s）+ backend 套件全 0（dict/settings/context/chat/cand）→ 文档/提交。harness 教训：pipe/port 按 pid 唯一化、cmd 级 stdout 重定向、standalone backend exe 须 bat 显式重编（LNK1104 残留占住）、settings clamp [1024,8192]（trigger 864 → 32x commit）。

## R2 评审返工（2026-12-15，review r2 p1-1items+P2，fix-then-merge，基线 bc6040f）

- **R2-1 取消作用域精确化**：DecodeCancelScope 嵌套（外层 dispatch cancellable=false + 打戳/记录连接状态；内层 `Backend::complete_sentence` 复用 dispatch epoch 仅置 allowed）→ replay_session/commit/trim/session/HTTP 的 eval_next 恒不见空结果。回归 replay-disconnect：新会话首次 candidates 立即断连 + 5 会话切换逐出后 replay 断连，post 候选 vs reference 全等。RED（bc6040f exe）= 新会话分叉 FAIL → GREEN = PASS。
- **R2-2 单调 max epoch**：SetDecodeCancelEpoch CAS max（旧连接晚断连不压低新 epoch）。回归 epoch-race：X 在途 + N 排队 → N 在途时关当前连接 + 5ms 关旧连接 → trace hits≥1 && steps≤4。RED = hits=0 steps=8 FAIL → GREEN = PASS。
- **R2-3 报告归因句**：§4.2:63-64 同步负载取消收益因果句删除，保留 §4.3 有限 p99/max 结论。
- 验证：直跑 7 段全 PASS（TEST_EXIT=0）；完整 CTest 13/13 100%（#13 cancellation Passed 38.66s，总 78.45s）+ backend 套件全 0（dict/settings/context/chat/cand）+ cancel 回放 A/B 重跑：hits ON=6/OFF=0；n=27：OFF p95=185.76/p99=247.56/max=247.56 vs ON p95=159.76/p99=189.93/max=189.93、>100ms 同 4/27、p50 2.60→5.17 噪声（ni p50 84.91→10.28）→ 维持限定结论；backend.cpp 仅 complete_sentence 一处（tower 授权），其余 M15 文件/词库逻辑未碰，backend.h 未动。

## R3 评审返工（2026-12-15，review r3 p1-1items+P2，fix-then-merge，基线 a4dc804）

- **R3-1 反向交错**：HTTP 先开始（mu_ 持有 ~decode 时长）→ 较新 pipe 请求排队 → pipe 断连：R2 内层 complete_sentence scope 在 HTTP 线程 depth-0 以自打更老 epoch 武装 → `cancel(N_pipe) >= N_http` 截断 HTTP（评审 5/5，trace hits=2/轮）。修法 = 作用域继承：外层 pipe dispatch scope 标记 `t_pipe_candidates`（depth-0 打戳 + allowed=false）；内层补全 scope 仅当 depth>0 且 t_pipe_candidates 才武装（复用外层 epoch）；HTTP 直接 complete_sentence（depth-0 无外层）恒不武装。回归 http-order-truncate：HTTP body vs reference 全等 + pipe trace hits≥1。RED（a4dc804 exe）= HTTP 截断 FAIL → GREEN PASS。
- **R3-2 选择器**：step_if 按步名子串映射（含 replay/epoch/http-order）；未匹配任何步 → 显式非零失败；文档命令逐段复验。
- 验证：直跑 8 段全 PASS ×2 轮（TEST_EXIT=0）+ ONLY=replay 实跑 PASS + ONLY=foo → `no step matched selector 'foo'` 非零 + epoch-race trace 驱动 hits=1/steps=2；backend 套件全 0（dict/settings/context/chat/cand）；完整 CTest 13/13 100%（ctest6：#13 cancellation Passed 12.89s、总 54.99s；R3 负载带 ×5 #13 Timeout：ctest1-3 300s → CMakeLists TIMEOUT 300→600 → ctest4/5 600.03s/600.01s（stale exe，taskkill/pre-exit 未入二进制）→ 清 18 orphan backend + 重编后全绿；同 exe 直跑 ~40s、评审单跑 146.07s；TIMEOUT 600 保留为基建余量）+ cancel 回放 A/B 重跑：hits ON=3/OFF=0；n=27：OFF p95=187.15/p99=197.61/max=197.61 vs ON p95=149.29/p99=188.13/max=188.13、>100ms 4→5、p50 2.72→2.86 噪声 → 维持限定结论；不部署 live。