# M27 报告：长输入 softmax 量化与优化（engine-softmax-long-input）

日期：2026-12-16（北京时间）。Mission M27，分支 `feat/engine-softmax-long-input`（worktree wt-27，base main `e519067`）。计划：`docs/superpowers/plans/2026-12-16-engine-softmax-long-input.md`。

## 1. 结论

**softmax 占 eval_next 仅 1.1–1.7%（CPU 与 igpu 同量级，解码成本主导）；AVX2 运行时分派把它砍半（0.271→0.144ms，ratio 0.532，M21 为 0.703）且候选完全一致，但端到端 A/B（CPU+igpu 指纹回放各两轮 + mem_load 416 行）全部落在轮间噪声带内 → 按 mission 规则还原产品代码，提交基准 harness + 文档 + 结论。**

- M21 先例（ratio 0.703 退回）在 2 倍改进幅度下结论不变：全词表 softmax 即使减半，也推不动 GUI 尾延迟；残留尾部主因 = complete_sentence 解码次数 × 解码成本（M15/tower 协调项）。
- 候选一致证据：同二进制 scalar↔AVX2 equiv 12 键 top1/count/order mismatch=0；before/after exe 回放 416 行 top1/count mismatch=0。
- 拼音子集方案（exp 只算 17.33% 可匹配 token）被 `pinyin_mass` 绝对阈值（0.02，需全词表归一 scale）+ model_index 冻结阻断，仅评估留档。

## 2. 量化（T1）

### 2.1 softmax 相位分解（ime_softmax_bench bench，n=130560，300 iters，p50，CPU）

| 相位 | p50 ms |
| --- | --- |
| alloc_zero（vector<float>(n) 分配+零初始化 ≈510KB） | 0.0069 |
| max_pass（标量 max 链） | 0.0533 |
| exp_sum_pass（标量 std::exp + 求和） | 0.2589 |
| scale_pass | 0.0228 |
| baseline_full（e519067 整体） | 0.2710 |
| M27 AVX2 整体（已还原，历史测量） | 0.1443 |

new/baseline p50 ratio = **0.532**。exp 遍占基线 softmax 的 ~95%；分配+零初始化仅 0.007ms（M21 文档"600KB 分配"量级正确、耗时占比小）。

### 2.2 eval_next 每步成本与份额（ime_engine_softmax_profile steps，p50）

| n_past | CPU p50 ms | igpu p50 ms | softmax 基线占比（CPU） |
| --- | --- | --- | --- |
| 94 | 16.105 | 15.931 | 1.68% |
| 380 | 16.757 | 16.834 | 1.62% |
| 1580 | 21.290 | 20.832 | 1.27% |
| 3080 | 24.886 | — | 1.09% |

- `real` 模式：eval_next p50=16.020ms（n_past=214，200 iters）——与 M21（14.9–18.8ms）一致。
- `longinput`（16 步 greedy × 20 轮，CPU）：round p50=259.8ms、step p50=16.1ms。
- **igpu ≈ CPU**（GPU.0 解码不快于 CPU，M21 同发现）→ 份额同量级。
- G1 份额门（计划 §2 定 ≥5%）：CPU/igpu 均未达（1.1–1.7%）→ 去留交 G2 端到端 A/B。

### 2.3 拼音子集可行性

n_vocab=130560，indexed_tokens=22624，**占比 17.33%**（backend 日志 model_tokens 同源）。子集 exp 可省 ~83% exp 成本，但：`pinyin_mass` 绝对阈值需全词表归一 scale；model_index.cpp/h 冻结（无 token 集合访问器）；英文倾向路径（refine_english_first 0.02 阈值）无语义证明 → 不实施。

## 3. M27 实现（已还原，留档）

- `engine.h`：`SoftmaxFullVocab(logits, n_vocab)` 自由函数 + `SoftmaxFullVocabAvx2` 声明；`eval_next` softmax 段单次调用。
- `engine.cpp`：`CpuHasAvx2Fma()` 运行时分派（cpuid leaf1 OSXSAVE/AVX2/FMA3 + XGETBV YMM）；标量回退 = e519067 逐位一致；`LLM_IME_SOFTMAX_SCALAR=1` 强制标量（同二进制 A/B 门）。
- `src/softmax_avx2.cpp`（单文件 `/arch:AVX2`）：NaN 安全 max 归约（GT_OQ+blendv = std::max 链语义）、Taylor-7 近似 exp（x<−88→0、NaN 传播）、顺序 double 求和（基线结合序）、AVX2 scale。
- 还原后保留：`backend.h` 诊断访问器（model_vocab/model_indexed_tokens/n_vocab_ratio）、两个测试 harness、CMake 目标（/utf-8 /W4 /WX /EHsc）。

## 4. TDD 与等价（T3）

- `check`（17 用例：n=0/1、全等、真实形态 ×2、±40、±1e30、±INF、NaN×3、次正规尾、空守卫）：AVX2 路径 ALL PASS（max|Δ| ≤ 7.451e-09、top-8 一致、sum=1、NaN 形态一致）；标量路径 ALL PASS 且 max_delta=0.0（逐位）。
- `cancel` 5 段全 PASS：unarmed-outer / armed-inner（empty=1）/ inner-exit-stays-armed（M21 R2 语义：depth>0 不恢复 allowed）/ dispatch-exit / transactional-outer。
- `equiv`（12 键：ni/bj/d/nihao/…/powershellmingling/zhongguorengongzhineng/jintiantianqihenhaoaosheng/aosheng，scalar↔AVX2 同二进制）：top1/count/order mismatch=0，max_prob_delta=0（1e-6 输出精度）。

## 5. 端到端 A/B（T4，北京时间 2026-12-16）

负载：`start-replay-backend.ps1 -Form worktree -ExeDir <before|after> -Device cpu|igpu`（隔离 pipe/port/datadir，live 未扰动；PROMPT_DEDUP=1；prompt=291，live user-words 自 M21 漂移、两侧同源）+ `replay-tail-latency.py --scenario fingerprint --repeat 2`（n=54/轮）+ `compare-replays.py`；mem_load pipe A/B（416 候选行）。before = e519067 exe（`.local/m27-before-dir`），after = build-m27。

### 5.1 CPU 指纹（两轮，交替次序）

| 轮 | 侧 | p50 | p95 | p99 | max | >100ms |
| --- | --- | --- | --- | --- | --- | --- |
| r1 | before | 1.95 | 165.85 | 644.63 | 644.63 | 7/54 |
| r1 | after | 2.09 | 170.94 | 642.66 | 642.66 | 7/54 |
| r2 | before | 2.04 | 166.61 | 648.21 | 648.21 | 7/54 |
| r2 | after | 2.11 | 166.91 | 644.46 | 644.46 | 7/54 |

长键逐键（p50/max）：jintiantianqihenhaoaosheng 91.30/92.76→91.65/93.71（r1）、91.98/94.27→91.80/93.80（r2）；…degaoxuqidu 164.47/168.06→168.92/170.95（r1）、162.00/167.19→166.41/168.83（r2）；zhongguorengongzhineng 39.00/40.40→38.60/39.75（r1）、37.99/39.31→37.93/39.67（r2）。**before 侧轮间自漂 −2.5ms（degaoxuqidu）→ 每键 n=6 的带 ±2.5–4ms；期望效应上限 0.85%×~165ms ≈ 1.4ms < 带。**

### 5.2 CPU mem_load（A/B/C/E，n=240/144/12/20）

A：1.55/18.64/19.14/639.30 → 1.62/18.98/20.39/633.69；B：1.23/18.51/19.08/644.75 → 1.21/18.44/19.00/633.38；C：0.89/3.11 → 0.90/3.11；E：1.42/18.74/19.34 → 1.58/20.07/20.24。**416 行 top1 mismatch=0、count mismatch=0。**

### 5.3 igpu 指纹（两轮，交替次序）

| 轮 | 侧 | p50 | p95 | p99 | max | >100ms |
| --- | --- | --- | --- | --- | --- | --- |
| r1 | before | 2.01 | 158.59 | 622.66 | 622.66 | 7/54 |
| r1 | after | 2.08 | 162.56 | 640.73 | 640.73 | 7/54 |
| r2 | before | 2.03 | 159.59 | 616.18 | 616.18 | 7/54 |
| r2 | after | 1.99 | 155.16 | 626.76 | 626.76 | 7/54 |

长键逐键：jintiantianqihenhaoaosheng 87.83/93.02→86.28/89.67（r1 −1.8%）、91.14/92.57→83.99/85.67（r2 −7.8%）；degaoxuqidu 156.75/159.86→159.26/163.59（r1 +1.6%）、157.76/166.93→151.92/155.63（r2 −3.7%）；zhongguorengongzhineng 35.90/38.50→36.16/37.69（r1 +0.7%）、37.48/40.02→35.26/36.80（r2 −5.9%）。**r1 恶化 / r2 改善、跨轮不一致 → 轮间方差主导。**

### 5.4 判定（G2）

任一设备任一指标一致超噪声带未出现：CPU 全 ≈0（带内）、igpu 跨轮反号。期望效应（份额 1.6% × 0.53 ≈ 0.85% 上限）< 带（±2–8%）→ **低于噪声 → 还原产品代码**（engine.cpp/h 回 e519067、softmax_avx2.cpp 删除；harness/文档保留）。

## 6. 验证（还原后，北京时间 2026-12-16）

- 构建：Ninja + VsDevCmd VS2022 + `-DCMAKE_CXX_FLAGS="/utf-8"`（无全局 /arch）+ `LLM_IME_TOOLS_ROOT=wt-21/.tools`（M21 stub OV 注入树）；harness 目标 /utf-8 /W4 /WX /EHsc 零警告；还原后 harness 复跑确认（bench 相位 + cancel ALL PASS）。
- backend 套件（MiniCPM5-1B-Q4_K_M、cpu、repo assets）：ime_dict_test=0、ime_cand_test=0、ime_settings_test=0、ime_context_test=0、ime_chat_template_test=0、ime_user_words_test=0（全 PASS）。
- ime 完整 CTest：**12/12 100%，35.73s**（#12 llm_ime_cancellation_tests Passed 14.23s，模型门 MiniCPM5-1B-Q4_K_M + PF assets + spawn 真实 backend；base e519067 = 12 测试）。
- 已知陈旧缓存坑：ime 树首次 configure 未带 `LLM_IME_TOOLS_ROOT` 会把 `LLAMA_SRC` 钉死为 DEPLOY_ROOT 默认值（`set(...CACHE)` 无 FORCE），后续 -D 改 TOOLS_ROOT 不生效 → 清 build 目录重configure。

## 7. 边界

- 无真实输入/键击流（合成回放近似，M20/M21 同）；live 后端未扰动（隔离 pipe/port/datadir；prompt=291 与 M21 的 233 差异 = live user-words 漂移，两侧同源）。
- igpu = worktree 构建 + PF ggml-openvino.dll + live ov-cache（warm）；冷编译首跑不计（ni 键 616–648ms 首推理 warmup 两侧同现）。
- 近似 exp 容差 1e-5 口径（M21 同）；候选一致 = 回放 mismatch=0，非逐位（标量回退逐位）。
- M25/M26 未并入本树 base；ime CTest 以本树为准，合并后以主干复跑为准。

## 8. 复现（worktree 根，北京时间 2026-12-16）

- 构建：`.local/m27-build.bat` 模式（VsDevCmd VS2022 + Ninja + `-DCMAKE_CXX_FLAGS="/utf-8"` + `-DLLM_IME_TOOLS_ROOT=<repo>/.tower/worktrees/wt-21/.tools`，`-S apps/backend-cpp -B apps/backend-cpp/build-m27`）。
- harness：`build-m27/ime_softmax_bench.exe bench 300`；`ime_softmax_bench.exe real <model> cpu|igpu 4096 200`；`ime_engine_softmax_profile.exe steps|longinput|cancel|equiv <model> cpu|igpu [ctx] [assets] <out>`；`diff <a> <b>`。
- A/B：`scripts/diagnostics/start-replay-backend.ps1 -Form worktree -ExeDir .local/m27-before-dir|apps/backend-cpp/build-m27 -Device cpu|igpu -PipeName … -Port … -DataDir …` → `replay-tail-latency.py --pipe <name> --port <p> --scenario fingerprint --repeat 2 --out <csv>` → `compare-replays.py fingerprint <before> <after>`；mem_load：`build-m27/mem_load.exe pipe '\\.\pipe\<name>' <datadir> <csv>` → `compare-replays.py memload`。
- 套件：`.local/m27-suite.bat` 模式（backend 六测试 + ime configure（LLM_IME_TEST_MODEL/ASSETS）+ build + ctest）。