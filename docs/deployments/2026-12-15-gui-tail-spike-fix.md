# GUI 尾延迟尖峰修复报告（M21 gui-tail-spike-fix）

日期：2026-12-15（北京时间）。Mission M21，分支 `feat/gui-tail-spike-fix`（worktree wt-21，base main `56014a9`）。
设计：`docs/superpowers/specs/2026-12-15-gui-tail-spike-fix-design.md`；计划：`docs/superpowers/plans/2026-12-15-gui-tail-spike-fix.md`。

## 1. 背景与目标

用户原话要点：键击渲染平均延迟不高（系统性能充足），目标是**不让突发尖峰延迟造成卡顿**。M20 基线（v10 live，R4 复核）：current n=292，total p50=24.284ms/p95=89.670/p99=245.832/max=355.266；worker_round_trip p50=2.551ms/p95=82.510/p99=240.123/max=345.009；10/292 current >100ms、9 条 worker 主导；enqueue_to_worker >61ms ×5（gen329/516/584/711/775）；cancelled 33 单列。

## 2. 诊断（T1/T2，全部离线）

### 2.1 原始数据关联（v10 三段日志 + op 行）

- op 行 `roundTripUs` 与链 `worker_round_trip` 逐 generation 一致（284 公共 gen，±1µs）→ worker_round_trip = 前端观测的管道往返+后端处理+解析+合并。
- enqueue 尖峰 = 串行 worker 被在途慢请求占用（新 gen 到达即 CancelOutstanding；cancelled 链 worker p50=72.5ms = 被取消前已耗时）。
- 延迟形态：长平台段（20-23/38-44/60-66/75-99ms，平台内 candidates 数波动）+ 孤立尖峰（gen248=73、275=106、289=154、709=345、743=176、746=244、808=152、849=240ms）夹在 ~0.5-2ms 快请求间；快请求多为 candidates=100-516 长键。

### 2.2 同栈回放（负对照）

- **R-a live 栈**（PF exe + MiniCPM5-1B-Q4_K_M + igpu + sessions\1 配置，隔离 data/pipe 40015）：fingerprint 复现按键内容分层 —— `ni`=0.4-0.7ms、`bj`=3.1、`powershellmingling`=2.3、`zhongguorengongzhineng`=31.7、`jintiantianqihenhaoaosheng`=61.4、37 字节长键=120-132ms（6 次确定性 120-132）；首请求 237.6ms 一次性 warmup（seq1）；>100ms 7/54（回放富采长键）。trim 场景：trim 触发 3 次（ctx 3357→3102 等）= 3.06-3.11s commit 尖峰；候选相位 49-58ms 平稳（ctx 673→3512 仅 +5%）→ H4 不在候选相位、H3 可忽略。
- **R-b 引擎分解**（worktree CPU 构建，mem_load engine 400 iter）：单 token eval_next=14.9-18.8ms，n_past 29-77 无趋势；ime_probe：n_vocab=130560、MiniCPM5-1B。
- **判定**：H1 成立 —— worker_round_trip 尾部 = complete_sentence 逐 syllable 顺序 eval_next 解码次数 × 单次成本（llama 解码 + 全词表 softmax 三遍 ≈2.2-3.5ms + 600KB 零初始化分配）；H2 次要（重复间 ±10ms）；H5 排除。

### 2.3 live 后端配置考古

PF `start-backend-hidden.vbs`：backend-launch.env（DEVICE=cpu）→ sessions\1\backend-launch.env 覆盖（**DEVICE=igpu、PROMPT_DEDUP=1、MODEL=model-prep/MiniCPM5-1B-Q4_K_M.gguf**）→ 最终默认 cpu。v10 服务进程 = MiniCPM5-1B igpu（OpenVINO GPU.0，warm ov-cache），prompt=225 tokens（dedup）。

## 3. 修复（T3）—— 路由回退后已撤销

**主会话路由反馈（2026-12-15，inbox 3fd407a3）**：a63d1f3 的 softmax 优化端到端收益低于噪声、不满足削峰目标 → engine.cpp/engine.h 还原至 main `56014a9`、`tail_spike_tests.cpp` 移除（死代码/回归风险清理）；诊断证据（§2/§4/回放 CSV/脚本）保留。下一单根因假设 = **前端 cancelled 旧请求仍在 backend 完整运行（cancelled worker p50=72.5ms），占住串行 worker 并引发后续 enqueue_to_worker 尖峰**；只读追踪取消路径 → 证明/否定 → M21 scope 内最小取消修复 → TDD + 同栈同 prompt A/B。§3 原文（softmax 修复）与 §4.1 TDD 行作为历史记录保留。

### 3.2 协作取消修复（cfd96e1，路由回退后主修复）

- **pipe_server.cpp/h**：`ServeConnection` 增加 watcher 线程 —— `PeekNamedPipe` 轮询（不消费字节，与服务线程 `ReadFile` 并行）检测客户端断开 → `on_disconnect(true)`；`RunPipeServer` 新增第 4 参 `on_disconnect`（默认空）。
- **engine.cpp/h**：`NextDecodeRequestEpoch()` / `SetDecodeCancelEpoch(epoch)`（原子 epoch）；`eval_next` 在 `cancel_epoch >= request_epoch` 时返回 `{}` → `complete_sentence`（backend.cpp，M15，**零改动**）`while (… && !probs.empty())` 循环即断 —— 取消请求的剩余解码不再占住 `handler_mutex`。
- **main.cpp**：handler lambda 每请求打戳 `NextDecodeRequestEpoch()`；`on_disconnect` → `SetDecodeCancelEpoch(当前 epoch)`（epoch 单调，下一请求自然复位）。
- **TDD**：`apps/ime/tests/cancellation_tests.cpp` + `cancellation_server.cpp`（TU 拆分：两树各自定义 `llm_ime::Candidate`）：
  - `post-io-tail-bound`：340 候选 parse+merge **0.031 ms/轮** ≤10ms → **否定 mode-1**（post-IO 尾巴大读法撤回；gen711 的 65.8ms = 串行 worker 被在途请求占用，非 parse）。
  - `cancelled-backend-tail`（model-gated）：真实 RunPipeServer + Engine 12 步解码循环 + gen2 40ms 到达取消；**RED（LLM_IME_CANCEL_EPOCH=0）gen2=302.2ms > 250 预算 FAIL**（gen2 吸收被取消请求的解码尾巴）→ **GREEN gen2=179.4ms ≤ 250 PASS**（−41%）。
- **测试脚手架边界**：Backend/dict/charset 全栈曾 0xC0000374 堆损坏（cpu/igpu 同现）→ engine-only handler 干净；`LLM_IME_CANCEL_EPOCH=0` 为 RED 复现门（保留）。

### 3.1 历史记录：softmax 修复（a63d1f3，已撤销）

- **范围（tower 决定）**：仅 engine.cpp `eval_next` 热路径；backend.cpp 解码封顶/批量化（影响候选质量、M15 文件）留后续协调；backend CMakeLists=M15 不改。
- **实现**：`llm_ime::SoftmaxFullVocab(logits, n_vocab)`（engine.h/cpp 自由函数）= max 遍 + exp/sum 遍 + scale 遍；优化 = 去零初始化（reserve+push_back）+ AVX2 8-wide / 标量 exp 近似（x≤0：k=round(x·log2e) magic-trick、r∈[-ln2/2,ln2/2] Taylor 7 次、2^k 指数位、k 钳制 -126），容差 1e-5、top-8 一致、不要求 AVX-512/AMX。
- **构建注入**（M15 CMakeLists 不动）：`scripts/diagnostics/m21-offline-build.ps1` —— VsDevCmd 环境 + stub `ggml-openvino.lib` + PF `ggml-openvino.dll`/`OpenCL.dll` 入 llama 构建树（默认 OPENVINO=ON 原生通过；worktree igpu 亦可运行）+ `-DCMAKE_CXX_FLAGS="/utf-8 /arch:AVX2"`。
- **TDD**：`apps/ime/tests/tail_spike_tests.cpp`（ime CMakeLists 经 add_subdirectory(EXCLUDE_FROM_ALL) 链接 backend ime_core）：恒等+负对照+耗时比 ≤0.85；RED=修复前 ratio≈1 FAIL；GREEN=修复后 PASS。

## 4. 验证（T4，北京时间 2026-12-15）

### 4.1 构建与测试

- 构建注入 `m21-offline-build.ps1`：VsDevCmd（VS2022 钉扎，VS2026 头/19.44 cl 混配触发 STL1001）+ stub ggml-openvino.lib（**dumpbin 导出 10 项**；空 lib 会使 DLL 不进导入表→不加载→igpu 静默回落 CPU，首轮实测 device=cpu 证实）+ PF ggml-openvino.dll/OpenCL.dll 入 llama 构建树 + `-DCMAKE_CXX_FLAGS="/utf-8 /arch:AVX2"`。backend-cpp/build-m21 与 apps/ime/build-m21 均 builds OK。
- ime 完整 CTest：R0 13/13（40.76s，北京 03:53）；**R1 重构后 13/13 100%（#13 llm_ime_cancellation_tests Passed 196.99s，真实产品 exe spawn 全栈）**；R2 后 13/13 100%（#13 38.66s、总 78.45s）；**R3 后 13/13 100%（ctest6，北京 06:36：#13 Passed 12.89s、总 54.99s）**；R3 负载带 ×5 #13 Timeout（ctest1-3 300.01-300.03s；TIMEOUT 300→600 后 ctest4/5 600.03s/600.01s——ctest4/5 为 stale exe（bat 仅 configure+ctest 未重编，taskkill/pre-exit 未入二进制）且 18 个 orphan backend 未清；清理+重编后全绿，详见 §6 时间线）；ctest 曾阻塞 = orphan backend 持有 cmd→ctest stdout 管道（杀后完成）。
- cancellation TDD（直跑 `LlmImeCancellationTests.exe` 证据）：post-io-tail-bound **0.031 ms/轮 PASS**（否定 mode-1）；cancelled-backend-tail **RED（LLM_IME_CANCEL_EPOCH=0）gen2=302.2ms FAIL > 250 预算 → GREEN gen2=179.4ms PASS**，suite 0 failures。
- backend 适用测试（MiniCPM5-1B-Q4_K_M、cpu）：ime_dict_test=0、ime_settings_test=0、ime_context_test=0（OK）、ime_chat_template_test=0（OK）。
- softmax 阶段历史 TDD（已撤销，a63d1f3）：RED `ratio=1.003` FAIL（reference=0.301ms/optimized=0.302ms，同码路径）→ GREEN `ratio=0.703` PASS（reference=0.360ms/optimized=0.253ms）；恒等 max|Δ|≤1e-5 + top-8 一致 + 负对照全绿。

### 4.2 同负载前后对比（取消修复 cfd96e1：before=HEAD~1 `ae7cc89` 清理态 exe / after=HEAD；mem_load pipe + fingerprint 回放，北京 03:42-03:56）

> **R1 归因撤回（review r1 item 4）**：mem_load `send_recv` 与 fingerprint 回放均逐请求同步等待、无在途取消 —— 本节的 CPU A/B/C 下降与 igpu B p95 −37% **不再作取消收益归因**（负载本身不产生"断连旧请求占串行 worker"场景），降级为合成线索；在途取消对比见 §4.3。无改善边界（CPU A/E、igpu A/E、fingerprint 分层）保留如下。

- **CPU A/B（worktree 同栈；before exe 由 ae7cc89 构建至 `.local/m21-before-dir`）**：A 相 p50 5.17→3.61 / p95 18.28→17.50 / p99 18.53→18.74 / max 500.44→483.55（n=240）；B p50 1.19→1.15 / p95 17.33→16.41（n=144）；C p50 0.88→0.80；E p50 12.60→15.62 / p95 17.29→17.80（n=20，噪声带）。>100ms 两侧同（A 1/240、B 1/144、C 0/12、E 0/20）。**候选一致：416 行 (phase,seq) 对齐，top1 mismatch=0、count mismatch=0**；E 上移在 n=20 噪声带内。（R2：同步负载无在途取消，本行数字仅作基线记录，不作取消归因。）
- **igpu A/B（before=PF exe vs after=worktree+stub 注入；device=igpu 已确认，prompt=233）**：A p50 1.03→3.38 / p95 15.64→17.13 / p99 16.23→19.25 / max 267.91→489.65；**B p95 26.64→16.74（−37%）** / p50 1.20→1.15；C p50 0.94→0.85；E p50 0.84→15.37（before E 含 max=74.15 孤立尖峰）。416 行 top1/count mismatch=0。**归因**：A/E 上移 = user-words 漂移（live 后端学习新词，prompt 225→233）+ worktree igpu 独立 ggml-openvino.dll 注册路径（PF 为内置链接），非修复 delta。（R2：B p95 −37% 的取消收益句删除——同步负载不产生在途取消；有限结论见 §4.3。）
- **fingerprint（按键分层，igpu，各 n=54）**：before p50=2.36 / p95=131.85 / max=237.58 / >100ms 7/54；after p50=1.83 / p95=133.52 / max=471.28（首推理 warmup）/ >100ms 7/54。分层保持：ni 0.67→0.48、zhongguorengongzhineng 31.75→29.47、jintiantianqihenhaoaosheng 61.42→75.25、37 字节长键 122.63→132.66（长键带 +8%，与 prompt 漂移同源）。
- CTest 全绿明细见 §4.1（13/13，40.76s）。

### 4.3 R1 在途取消回放（cancel scenario，北京 2026-12-15）

- 负载：`replay-tail-latency.py --scenario cancel` = fingerprint 键流（同 prompt）+ 每请求新 pipe 连接 + 上一连接在上一请求解码中关闭（前端 CancelIoEx+ClosePipe 语义）；latency_i 吸收被取消前驱的串行 handler 等待（worker_round_trip 语义）。
- A/B：同栈同 prompt（fingerprint 键流 repeat=2），`LLM_IME_CANCEL_EPOCH=0`（取消关）vs 默认（取消开）；偶数迭代读响应（latency 含被取消前驱等待），奇数连接不读 = 下一偶数迭代的取消点。
- **取消命中证据**：ON backend-replay.log `cancel_hits=[1-9]` = **3**，OFF = **0**（取消确实触发且仅 ON 触发）。
- 数字（记录行 n=27）：OFF p50=2.41 / p95=122.05 / p99=238.54 / max=238.54 / >100ms 4/27；ON p50=2.76 / p95=143.24 / p99=156.71 / max=156.71 / >100ms 3/27。逐键长尾缩短：37B 键 max 238.54→156.71、ni 69.77→15.34、powershellmingling 30.20→21.18、aosheng 108.83→91.05、zhongguo 39.73→36.07；**p50/p95 上移在 n=27 噪声带内 → 不宣称全面削峰**。
- 无改善边界保留：CPU A/E、igpu A/E、fingerprint 分层（§4.2）+ 本场景 p50/p95。
- **R2 重跑（bc6040f+R2 修复，北京 ~05:26）**：hits ON=6 / OFF=0；记录行 n=27：OFF p50=2.60/p95=185.76/p99=247.56/max=247.56/>100ms 4/27 vs ON p50=5.17/p95=159.76/p99=189.93/max=189.93/>100ms 4/27；逐键 ni p50 84.91→10.28、powershellmingling 15.61→14.80、zhongguo 持平。**结论维持 R1 限定**：p99/max/逐键长尾改善、p50/p95 与 >100ms 在噪声带 → 不宣称全面削峰。
- **R3 重跑（作用域继承修复，北京 ~06:01）**：hits ON=3 / OFF=0；记录行 n=27：OFF p50=2.72/p95=187.15/p99=197.61/max=197.61/>100ms 4/27 vs ON p50=2.86/p95=149.29/p99=188.13/max=188.13/>100ms 5/27；逐键 min/max：jintiantianqihenhaoaoshengdegaoxuqidu 128.27-197.61→139.30-149.29（max −24%）、ni 64.57-187.15→6.12-188.13、powershellmingling 17.27-17.94→16.85-17.57、zhongguorengongzhineng 持平。口径校准：R2 原始 CSV（off2/on2）同法重算与 R2 记录全等；R4 复验：`compare-replays.py fingerprint` off3/on3 汇总与本块全等（p99=197.61/188.13=max，n=27；证据 `.local/m21-r4-compare3-fingerprint.log`）。**结论维持 R1/R2 限定**：p95/max/逐键长尾改善、p50 与 >100ms（4→5）在噪声带 → 不宣称全面削峰。

## 5. 边界与残留

- 用户硬件键击流 = 合成回放近似（v10 逐键 keys 未落盘）；DWM 合成不可测（M20 同）。
- 首推理 warmup（CPU 500ms / igpu 237-268ms）一次性，未修（v10 gen224/226 同形态 40-47ms）。
- trim 3.06-3.11s commit 尖峰（ctx>3628 触发，长会话）不在候选链相位（v10 ctx≈600-900 未触发）；commit_wait v10 n=0。
- 尾部主因残留 = complete_sentence 解码次数 × 解码成本（backend.cpp=M15、llama 钉扎）；取消修复只截断**被取消请求**的解码尾巴，未被取消请求的单请求解码成本不变。解码封顶/批量化 = tower 后续协调项。
- igpu 修复后 = worktree 构建 + PF ggml-openvino.dll（stub 导入）；OV 工具链缺失未重编 ggml-openvino。
- R0 取消 harness 边界（已被 R1 取代，留档）：Backend/dict 全栈 handler 曾 0xC0000374 堆损坏（cpu/igpu 同现、独立于修复）→ cancellation_server 真实栈 TU 取 engine-only；两树各自定义 `llm_ime::Candidate`（TU 拆分）。**R1 重构**：backend = 真实产品 exe spawn（独占 pipe/HTTP）→ 测试 TU 仅 ime 头（单 Candidate 定义、无进程内 Backend/dict 堆面）；cancellation_server.cpp 删除。
- R1 harness 细节：pipe/port 按测试 pid 唯一化（残留 backend 占住 FIRST_PIPE_INSTANCE/端口会让本 run backend 秒退）；backend stdout 经 cmd 级 `> log 2>&1` 重定向（句柄继承曾失效 → trace 不可读）；HTTP 客户端 = 裸 Winsock（WSAStartup + Connection: close）；standalone backend exe 须由 bat 显式重编（ime 树子项目 exe ≠ spawn 路径；LNK1104 = 残留进程占住 exe）。
- 取消复现门：`LLM_IME_CANCEL_EPOCH=0`=RED/A-B（epoch 关）；`LLM_IME_CANCEL_ONLY=<步名子串>`=单测选择（**R3**：按步名子串映射，未匹配任何步 → `no step matched selector '<x>'` 显式非零退出，消除 ONLY 空跑假绿）；`LLM_IME_TEST_MODEL`/`LLM_IME_TEST_ASSETS`/`LLM_IME_TEST_DEVICE`/`LLM_IME_TEST_BACKEND_EXE`=模型门/设备/spawn 路径；`LLM_IME_CANCEL_TRACE=1`=每 dispatch `steps`/`cancel_hits` trace（flushed）。
- 测试不变量教训：`steps == baseline` 非不变量（completer 可经不同 token 路径收敛同词 → packed 相同步数不同）→ 断言改 `cancel_hits==0 && steps>0`；trim 触发判别 = post-trim context ∈ [600,660]（settings clamp [1024,8192]：LLM_IME_CTX=512→1024、trigger 864；32x commit ~1152 tok → 1268 > 864 → trim → 628）；commit 一致性 = candidates packed 全等 + 会话 save/load 往返 body 全等。
- igpu A/E 归因噪声源：prompt 225→233 漂移 + worktree 独立 OV 路径（§4.2）；before/after exe 链接形态不同（PF 内置 vs stub 导入 + PF dll）。
- **R2 取消作用域**（review r2 P1/P2）：取消门精确化 = `DecodeCancelScope` 嵌套（外层 dispatch 打戳+记录连接状态、cancellable=false；内层 `Backend::complete_sentence` 复用 dispatch epoch 仅置 allowed）→ replay_session/commit/trim/session/HTTP 的 eval_next 恒不见空结果（KV/元数据与 n_past 一致）；`SetDecodeCancelEpoch` 改 CAS 单调 max（旧连接晚断连不再压低新 epoch）。**backend.cpp 入 M21 scope 仅此处最小改动**（tower 授权；其余 M15 文件/词库逻辑未碰；backend.h 未动）。
- R2 回归：replay-disconnect（新会话首次 candidates 立即断连 + 5 会话切换逐出后 replay 断连，post 候选与 reference 全等）；epoch-race（X 在途 + N 排队 → N 在途时关当前连接 + 5ms 关旧连接 → trace hits≥1 && steps≤4；plain store 被旧 epoch 覆盖 → hits=0/steps=8 = RED）。
- **R3 作用域继承**（review r3 P1）：外层 pipe candidates dispatch scope 打戳 epoch + `t_pipe_candidates` 标记 + allowed=false；内层 `Backend::complete_sentence` scope 仅 depth>0 且 `t_pipe_candidates` 时武装（复用外层 epoch → 取消只匹配所属请求）；HTTP 直接 complete_sentence（depth-0 无外层）恒不武装 → 反向交错（HTTP 先执行 + 较新 pipe 排队断连）HTTP 候选不再被截断。回归 http-order-truncate：HTTP body vs reference 全等 + pipe trace hits≥1；RED（a4dc804 exe）= primary 7357 vs reference 7621 字节 FAIL → GREEN PASS。
- **R3 epoch-race 改 trace 驱动**：固定 sleep 关闭点在冷启动下晚于 X 的 dispatch（hits=0/steps=9 假绿风险）→ 轮询 trace 行 `TraceIndexOf("race-X")` 出现即关当前连接（+5ms 关旧连接 +500ms 汇总），断言语义不变（hits≥1 && steps≤4）；修复后 hits=1/steps=2。

## 6. 产物与复现（北京时间时间线）

- 脚本（全部入 Git，`scripts/diagnostics/`）：`m21-offline-build.ps1`（VsDevCmd VS2022 钉扎 + stub OV lib（dumpbin 导出）+ PF dll 注入 + 双树构建）、`start-replay-backend.ps1`（pf/worktree × cpu/igpu 隔离回放后端，`-ExeDir` 可指向任意 exe 目录 = before/after 双 exe A/B）、`replay-tail-latency.py`（JSON-line 指纹/trim 回放）、`compare-replays.py`（前后对比 + 候选一致）、既有 `analyze-gui-latency.py`。
- 数据（verify 目录，不进 Git）：`llm-ime-verify/gui-latency`（v10 原始）；worktree `.local/m21-*`（回放 CSV：pipe-before/after-cpu2、pipe-before-igpu/after-igpu2b、replay-fingerprint-before/after2、engine-before、构建/测试日志；`.local/m21-before-dir` = ae7cc89 before exe；m21-data* 隔离数据目录；m21-*.bat 构建/测试脚手架）。
- 时间线（北京）：01:40-02:30 softmax 阶段（诊断/构建/基线回放/RED-GREEN/igpu 独立重跑/报告初稿；a63d1f3）→ 02:30-02:47 路由退回（inbox 3fd407a3）+ 取消路径只读追踪（spec §6.1）+ harness 初稿 → 02:47-03:37 取消 TDD（io-wait 堆损坏 bisect → engine-only TU → RED 302.2 FAIL → GREEN 179.4 PASS）→ 03:39-03:40 脚手架清理 + `cfd96e1` 提交 + before/after 双 exe 构建 → 03:42-03:52 CPU A/B 回放 + igpu after 回放/fingerprint → 03:52-03:56 compare（CPU/igpu/fingerprint）+ CTest 13/13 → 03:58-04:19 报告回填 + 文档提交（6297d58）→ **R1**：04:19 review r1 p1-4items → 04:20-04:44 测试重构迭代（harness 坑：argv 引号 / cmd set 尾空格 / LIM1 整帧 / WSAStartup / pipe-port 唯一化 / cmd 级 stdout 重定向 / standalone exe 重编 / settings clamp）→ RED run 14 四段 FAIL → GREEN run 23 全 PASS → 04:44-04:56 完整 CTest 13/13（#13 196.99s）+ backend 套件全 0 → 04:53-05:00 cancel 回放 A/B（hits ON=3/OFF=0；长键尾部 p99/max 238.5→156.7）→ 05:00-05:14 回填/提交（bc6040f）→ **R2**：05:14 review r2 → 05:15-05:20 RED（replay-disconnect + epoch-race FAIL）→ GREEN（嵌套 scope + max epoch + backend.cpp complete_sentence 作用域）7 段全 PASS → 05:22-05:27 CTest 13/13（#13 38.66s）+ backend 套件 + cancel 回放重跑（hits ON=6/OFF=0；ON p99/max 247.6→189.9）→ 回填/提交 → **R3**：05:47 review r3（p1-1items+P2）→ 05:48-05:50 RED（http-order-truncate FAIL primary=7357 vs reference=7621；余 7 段 PASS）→ 05:50-05:52 GREEN 作用域继承（engine.cpp thread_local 作用域四元组 + main.cpp 外层 candidates 标记）+ 选择器步名映射 + epoch-race trace 驱动，8 段全 PASS ×2 轮（TEST_EXIT=0）→ 05:51-05:52 选择器复验（ONLY=replay 实跑 PASS / ONLY=foo 非零 / epoch hits=1 steps=2）+ backend 套件全 0 → 05:51:44-05:58 完整 CTest ×2 并行 #13 双 Timeout 300s（92%，竞争）→ 06:00-06:02 cancel 回放重跑（hits ON=3/OFF=0；ON p95/max 187.15/197.61→149.29/188.13；p50/>100ms 噪声 → 维持限定结论）→ 06:00-06:06 干净 CTest ×3 #13 三 Timeout 300s（92%；负载带 38.66-300+s，同 exe 直跑 ~40s、评审单跑 146.07s）→ CMakeLists #13 TIMEOUT 300→600（测试基建余量）→ 06:1x-06:3x TIMEOUT 600 双跑 #13 均 Timeout（ctest4 600.03s/总 639.97s、ctest5 600.01s/总 639.90s，均 12/13 92%；#13 日志含八段全 PASS+末行 PASS 却 Timeout；判别：两跑 exe mtime 05:52:18 < 源 06:19:58——bat 仅 configure+ctest 未重编，taskkill/pre-exit 未入二进制，pre-exit 缺失由此解释）→ 06:3x 清 18 个 orphan backend（wt-21 2 + 产品路径 16）+ 重编（exe 06:35:18 含 pre-exit/taskkill）→ ctest6 完整 CTest 13/13 100%（#13 Passed 12.89s、总 54.99s）→ 负载带/orphan 确认为 #13 超时主因（同 exe 直跑 ~40s、评审单跑 146.07s；TIMEOUT 600 保留为基建余量）→ 回填/提交（71bff4c）→ **R4**：06:51 review r4 p2-1items（cancel 对比命令 memload 读 phase KeyError；产品代码零返工）→ 06:53 compare-replays.py fingerprint 汇总补 p99 + 复现门命令修正 fingerprint，off3/on3 实测（n=27 p99 before=197.61/after=188.13、>100ms 4/5 与 §4.3 全等；plan/spec 同类错误排查零命中）→ 提交/请求最终复审。
- 复现命令（worktree 根）：
  - 构建：`pwsh -NoProfile -File scripts/diagnostics/m21-offline-build.ps1`
  - 取消测试（直跑）：`.local/m21-test-run.bat`（VsDevCmd + configure + 构建 ime 测试 target 与 standalone `llm_ime_backend` + 直跑 exe）；exe env `LLM_IME_TEST_MODEL`/`LLM_IME_TEST_ASSETS`/`LLM_IME_TEST_DEVICE`/`LLM_IME_TEST_BACKEND_EXE`；RED：`LLM_IME_CANCEL_EPOCH=0`；单测：`LLM_IME_CANCEL_ONLY=<步名子串>`（可选段：post-io-tail-bound / stale-disconnect / http-parallel / commit-trim-session / http-order-truncate / replay-disconnect / epoch-race / decode-steps-trace；无匹配 → `no step matched selector` 显式非零退出）；trace：`LLM_IME_CANCEL_TRACE=1`（spawn 的 backend 自带）。ctest `--test-dir apps/ime/build-m21`（model/backend exe env 经 CMake cache 变量注入 test ENVIRONMENT）
  - 在途取消回放（R1 item 4）：`start-replay-backend.ps1` ×2（pipe/port 各异；其一父 shell `LLM_IME_CANCEL_EPOCH=0`、双方 `LLM_IME_CANCEL_TRACE=1`）→ `replay-tail-latency.py --scenario cancel --pipe <name> --port <p> --out <csv>` ×2 → `compare-replays.py fingerprint <off> <on>`（**R4**：cancel CSV = op/err/keys/latency_ms schema，无 phase/req_type → memload 模式 `KeyError: 'phase'`；fingerprint 模式汇总含 p99，off3/on3 实测 n=27 p99 before=197.61/after=188.13 与 §4.3 全等；证据 `.local/m21-r4-compare3-fingerprint.log`）；取消命中数 = backend-replay.log `cancel_hits=[1-9]` 行数
  - 回放后端：`pwsh -NoProfile -File scripts/diagnostics/start-replay-backend.ps1 -Form pf|worktree [-ExeDir DIR] -Device cpu|igpu -PipeName ... -Port ... -DataDir ...`（before exe 用 `-ExeDir .local/m21-before-dir`）
  - 回放：`apps/backend-cpp/build-m21/mem_load.exe pipe '\\.\pipe\<name>' <datadir> <csv>`；`python scripts/diagnostics/replay-tail-latency.py --pipe <name> --port <p> --scenario fingerprint|trim --out <csv>`
  - 对比：`python scripts/diagnostics/compare-replays.py memload|fingerprint <before.csv> <after.csv>`
  - backend 测试：`ime_dict_test <assets>`、`ime_settings_test`、`ime_context_test <model> cpu`、`ime_chat_template_test <model> cpu`、`ime_cand_test <assets> <model> cpu`