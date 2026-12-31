# M27 计划：长输入 softmax 量化与优化（engine-softmax-long-input）

- Mission：M27，分支 `feat/engine-softmax-long-input`（worktree wt-27，base main `e519067`，含 M22 词库、M24 净化）。
- 用户原话：“完成当前修复后生成release，并尝试进一步优化长输入中的softmax实现”。
- 规则：先量化再优化；证据不足则提交基准/结论而不是无效改动；候选结果必须一致；不得 live/UAC/真实输入/扰动 live 后端；隔离端口/管道/数据目录；北京时间汇报。

## 1. 基线证据（M21 历史 + 代码分析）

### 1.1 M21 实测（2026-12-15，deployments/2026-12-15-gui-tail-spike-fix.md）

- CPU 单 token `eval_next` = **14.9–18.8ms**（mem_load engine 400 iter，n_past 29–77 无趋势；MiniCPM5-1B-Q4_K_M，n_vocab=130560）。
- 标量 softmax（max 遍 + exp/sum 遍 + scale 遍 + `vector<float>(n)` 零初始化 ≈510KB/次）参考实现 **0.301–0.360ms** → 占 eval_next **≈2%**。
- M21 AVX2 近似 exp + 去零初始化（a63d1f3）：softmax 0.360→0.253ms（ratio 0.703，容差 1e-5、top-8 一致）；端到端 A/B 低于噪声 → **路由退回**（ae7cc89，engine 还原、tail_spike_tests 移除、回放 harness 保留）。
- 回放 harness（保留在 scripts/diagnostics/）：`m21-offline-build.ps1`、`start-replay-backend.ps1`（-ExeDir 双 exe A/B）、`replay-tail-latency.py`、`compare-replays.py`（top1/count mismatch）。

### 1.2 当前实现（e519067 engine.cpp eval_next）

三遍遍历 + 每调用一次 ~510KB 分配/零初始化：

1. `std::vector<float> probs(n_vocab_)` —— 分配 + 零初始化；
2. max 遍（130560 读）；
3. exp/sum 遍（130560 读 + `std::exp` + 写 probs）；
4. scale 遍（`sum>0` 时 130560 读 + 写 × inv）。

### 1.3 消费端语义（决定优化必须保持什么）

- `ModelIndex::filter_by_pinyin`（model_index.cpp，**M27 scope 冻结**）：只读 `probs[token]`（首拼音命中的候选 token 子集），随后 **按子集和 score_sum 重新归一** → 输出对全局 scale **不变**。
- `ModelIndex::pinyin_mass`（backend.cpp:525 `prior >= 0.02` 阈值）：对子集求和、**绝对阈值** → 对全词表归一 scale **敏感** → 归一化必须保留（全词表 sum=1 语义）。
- `Backend::complete_sentence`：每步 `filter_by_pinyin` 取 front（子集内 argmax，scale 不变）+ `prob *= m.prob` 乘积链（每步子集归一 → 不变）。
- Session/HTTP 只拷贝 vector。
- **结论**：优化自由度 = 计算路径与速度；约束 = 全词表归一语义 + 数值容差内一致（近似 exp ≤1e-5）+ 候选回放 mismatch=0。

### 1.4 长输入形态

长键/多音节逐步补全 = complete_sentence 每音节一次 `eval_next`（解码 + softmax 各一遍）；M21 指纹：37B 长键 120–132ms、`zhongguorengongzhineng` 31.7ms（CPU 与 igpu 相当）。softmax 份额按步重复累计，但每步占比不随步数变化。

## 2. 量化设计（T1，先于产品逻辑改动）

新增（scope 内）：

- `apps/backend-cpp/test/softmax_bench.cpp`（目标 `ime_softmax_bench`）：
  - `check`：等价性——新 `SoftmaxFullVocab` vs 基线参考实现（测试内冻结副本）：n=0/1、全等、真实形态合成 logits（Gumbel 型偏斜）、宽分布 ±40、极端（±1e30、±INF、NaN、单 NaN）、sum≈1、max|Δ|≤1e-5、top-8 顺序一致、NaN 形态一致。
  - `bench`：n=130560 合成真实形态 logits，p50/p95：基线整体 / 分配+零初始化 / max 遍 / exp+sum 遍 / scale 遍 / 新实现整体。
  - `real`：加载引擎（argv 模型/设备），eval_next 循环总时长（解码+softmax 分母）。
- `apps/backend-cpp/test/engine_softmax_profile.cpp`（目标 `ime_engine_softmax_profile`）：
  - `steps`：n_past 扫描（prompt 后 ~30 / 300 / 1500 / 3000）单 token eval_next 每步 p50/p95/p99，CPU 与 igpu。
  - `longinput`：complete_sentence 形态 greedy 逐步解码循环（8/16 步 × R 轮）每键延迟分布。
  - `cancel`：取消门（DecodeCancelScope + epoch）下 eval_next 返回空——softmax 重构不破坏取消路径。
  - `equiv`：固定键语料（M21 指纹键 + mem_load FixedKeys + 英文倾向键）generate → 词表+概率校验和 JSONL，A/B diff（top1/count mismatch=0）；另记录 pinyin token 占比（mi_.indexed_tokens()/n_vocab）供子集方案评估。
- CMakeLists：注册两目标（/W4 /WX per-target；runtime DLL staging 列表追加）。

判定门（写死于本节）：

- **G1 份额门**：softmax（三遍+分配）占 eval_next ≥5%（CPU 或 igpu 任一）才继续产品改动；<5% 则提交基准+结论（M21 先例 2% 即退回）。
- **G2 端到端门**：实现后同负载 A/B（mem_load pipe + 指纹回放，多轮）任一设备 p95/p99/max 改善超噪声带（≥2× 轮间波动）且候选 mismatch=0 → 保留；否则还原产品代码，只留基准/测试/文档。

## 3. 优化设计（T2，证据支持下）

主方案（最小产品改动）：

1. `engine.h` 新增自由函数 `SoftmaxFullVocab(const float* logits, std::int32_t n_vocab)`（M21 同型 API，可测）。
2. **运行时分派**：`__cpuid`（leaf1 OSXSAVE+AVX2）+ `_xgetbv`（YMM OS 支持）+ FMA3 位检查 → AVX2 TU `src/softmax_avx2.cpp`（CMake 单文件 `/arch:AVX2`，新增 src 文件为最小 scope 扩展）；无 AVX2/FMA3 → 标量回退 = 当前实现逐位一致。
3. AVX2 路径：
   - max 遍：`_mm256_cmp_ps(GT_OQ)+blendv` 归约 = 与 `std::max` 链逐元素同语义（NaN 恒不入选）；
   - exp/sum 遍：M21 Taylor-7 近似 exp（x≤0，k 钳制 -126，|误差|≤~5e-9）8-wide + 块内树形 double 求和（结合序与基线略异，容差测试覆盖）；`resize` 后直接覆写（无 push_back 逐元素开销）；
   - scale 遍：AVX2 乘 inv。
4. `eval_next` softmax 段替换为一次 `SoftmaxFullVocab(logits, n_vocab_)` 调用（取消门、n_past 推进不变）。

评估后不采纳（记录）：

- **拼音子集 exp**：省 exp/写遍历 ∝ (1−占比)，但 `pinyin_mass` 绝对阈值需要全词表 sum（子集 sum 改变 scale → 0.02 阈值语义漂移），且 model_index 冻结无 token 集合访问器 → 仅测占比留档。
- **缓冲区复用**：eval_next 按值返回；成员 scratch + move 下次仍重分配；改引用 API 触及 http_api.cpp（M26 冻结）→ 测分配占比留档。
- **解码批量化/封顶**：M15/tower 协调项，改变候选语义，超出本 mission“候选一致”约束。

## 4. TDD（T3）

先写测试（RED：新 API 未实现编译失败/等价失败）→ 实现 → GREEN：

- 概率归一化（sum≈1，scale 语义）；top-k 顺序（top-8 索引一致 + 回放 top1/count mismatch=0）；数值容差（max|Δ|≤1e-5）；极端 logits（±1e30/±INF/全等/单点尖峰）；NaN/Inf 防护（NaN 传播形态与基线一致）；空词表边界（n=0 → 空）；取消路径（cancel 门 → 空 probs）；长输入（longinput 循环 + n_past 扫描无异常）。

## 5. 验证（T4）

- 构建：Ninja + VsDevCmd VS2022 + `-DCMAKE_CXX_FLAGS="/utf-8"`（可移植基线，无全局 /arch）+ `LLM_IME_TOOLS_ROOT=wt-21/.tools`（M21 stub OV 注入树）；新代码 /W4 /WX；Release。
- before/after 双 exe：`.local/m27-before-dir`（base e519067）vs build-m27（改动后）；`start-replay-backend.ps1 -ExeDir` + `replay-tail-latency.py` + `compare-replays.py` 多轮 A/B（CPU + igpu 若可用）。
- backend 套件：dict/cand/settings/context/chat_template/user_words（模型/资产门）；ime 完整 CTest（apps/ime 树，M25/M26 依赖序合并，本树 base 跑全量）。
- 报告：北京时间；p50/p95/p99/max + 轮间噪声；不夸大。

## 6. 边界

- 无真实输入/键击流（合成回放近似，M20/M21 同）；live 后端不扰动。
- igpu 依赖 OV 运行时 DLL 与 warm cache；冷编译首跑不计入稳态。
- 近似 exp 容差 1e-5（M21 同口径）；候选一致以回放 mismatch=0 为准，非逐位。
- M25/M26 未并入本树 base：ime CTest 以本树为准，合并后以主干复跑为准。

## 7. 结果与判定（2026-12-16 回填，详见 deployments/engine-softmax-long-input.md）

- T1：softmax 基线 0.271ms（exp 遍占 ~95%；alloc+zero 仅 0.007ms）；eval_next p50 16.0–24.9ms（n_past 94→3080，CPU）；**份额 1.1–1.7%，igpu≈CPU** → G1（≥5%）未达。
- T3：check 17/17 PASS（AVX2 max|Δ|≤7.5e-9；标量逐位 0.0）；cancel 5 段 PASS；equiv scalar↔AVX2 12 键 mismatch=0。
- T4 A/B：CPU 指纹两轮 + mem_load 416 行（top1/count mismatch=0）全在噪声带；igpu 两轮跨轮反号（r1 p95 +2.5% / r2 −2.8%）；期望效应上限 0.85% < 带（±2–8%）→ **G2 低于噪声 → 还原产品代码**（engine 回 e519067、softmax_avx2.cpp 删除），保留 harness（ime_softmax_bench 基线相位版、ime_engine_softmax_profile）+ backend.h 诊断访问器 + 文档。
- 结论：全词表 softmax 减半（ratio 0.532，M21 0.703 的 2 倍幅度）仍推不动端到端；M21 结论在更大改进幅度下成立。残留尾部主因 = 解码次数 × 解码成本（M15/tower 协调项）。拼音子集（17.33% token）被 pinyin_mass 绝对阈值 + model_index 冻结阻断。