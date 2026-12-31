# 端到端键击延迟与单键能耗评测设计（C++ / Rust A/B 通用）

- **日期**：2026-12-31
- **适用范围**：对照评测旧 C++ 基线（`apps/ime` + `apps/backend-cpp`）、一期 Rust 前端（`feat/phase1-rust-frontend`）、以及二期全栈纯 `LIM2` Rust（`feat/phase2-rust-backend`，Option A: `CPU + Vulkan + CUDA`）。
- **核心原则**：**零侵入正式发版二进制**——所有采样均在外部黑盒宿主或独立驱动脚本中完成，**严禁**在生产 `LlmIme.dll` / `llm_ime_backend.exe` 中埋入任何诊断开关，100% 遵守 `Test-DiagMarkers` 10 条禁用子串 0 命中红线。

---

## 1. 现有旧评测脚本的 5 项方法学缺陷（本方案逐一修正）

审计 `scripts/energy-hwinfo/measure-energy-hwinfo.ps1`、`pipe-workload.mjs`、`measure-latency.ps1`、`probe-latency.mjs` 后定位以下系统性偏差：

| # | 旧脚本缺陷 | 本方案修正 |
|---|---|---|
| 1 | **能耗窗口与计数窗口错位**：`pipe-workload.mjs` 跑 `WorkSec + 2` 秒且前 2 秒未剔除，但能耗公式却用 `netW * WorkSec / chars`（`chars` 含额外 ~2 秒产出，系统性低估能耗达 ~16%）。 | 严格五段时序：`[pre-idle 10s] -> [warmup 3s（不计）] -> [measure 30s，精确单调时间戳 t_start..t_end] -> [cooldown 3s] -> [post-idle 10s]`；**仅统计严格完成于 `[t_start, t_end]` 内的物理键击、完成请求与上屏字符**。 |
| 2 | **非真实逐键输入流**：旧 `pipe-workload.mjs` 每次直接发完整词 `"nihao"` 并 `commit("你", new=true)`，每轮重开连接（含 TCP/Pipe 握手噪声），完全测不到 `LIM2` 带内 `CancelGeneration` 与增量前缀打字收益。 | 新增确定性三切片增量语料 `corpus-keystrokes.json`（日常汉语 / 简拼 / 中英混输），复用单一持久连接（支持 `--protocol lim2\|lim1`），按真实 `n -> ni -> nih -> niha -> nihao -> Commit` 序列驱动，覆盖 `paced-150ms`、`burst-70ms`、`max-throughput` 三档节奏。 |
| 3 | **缺少真正端到端（含 TSF + D2D + OS）黑盒延迟测量**：旧 `analyze-gui-latency.py` 依赖已从正式版移除的内部诊断日志。 | 构建独立轻量化 Win32 Edit 宿主 `E2eKeystrokeProbe.cs`，同进程 `QueryPerformanceCounter` 打点 + `SendInput` + `SetWinEventHook(EVENT_OBJECT_IME_*)` + `EN_CHANGE` + UIA 状态探测 + 可选 `DwmFlush()`，直接对**未修改的正式 Release `LlmIme.dll`** 进行黑盒端到端计时。 |
| 4 | **功率采样粗、无漂移守卫、无多厂商传感器适配**：固定 `100ms` 均值采样且未检查前后 idle 漂移；硬编码 `OpenVINO`/`NPU`；仅测 `dgpu` NVIDIA 传感器。 | `50ms`（20Hz）**梯形数值积分** $E_{\text{active}} = \sum \frac{P_i + P_{i+1}}{2}(t_{i+1}-t_i)$；取前后 idle **中位数**基线并校验漂移 $|P_{\text{post}} - P_{\text{pre}}| / \max(P_{\text{idle}}, 1\text{W}) \le 15\%$（超限自动标记 `noisy: true`）；适配 Option A `cpu`/`igpu`(Vulkan)/`dgpu`(CUDA+Vulkan) 并支持无 HWiNFO 时的 EMI / `nvidia-smi` 自动回退（显式记录 `sensorSource`）。 |
| 5 | **无前端+后端能耗拆解与重复度**：仅测单一管道路由单次跑批，无法区分 Rust 前端重写与后端重写的各自贡献，也没有温度/电源计划元数据。 | 提供 `-Scope backend-pipe`（高信噪比后端/设备对比）与 `-Scope e2e-gui`（含 TSF + D2D + IPC 全链路）双口径；默认 `Repeats = 3` 输出中位数与离散度；自动记录电源计划、AC/DC 供电状态与 CPU/GPU 温度。 |

---

## 2. 三层评测架构

```
Layer 1: 端到端黑盒键击延迟 (scripts/bench/E2eKeystrokeProbe.cs + measure-e2e-latency.ps1)
   └─ 同进程 QPC: SendInput → EN_CHANGE (t_preedit)
                           → EVENT_OBJECT_IME_CHANGE + UIA Ready (t_candidate_ready)
                           → DwmFlush (t_presented, 可选)
                           → Commit/Hide (t_commit)
                           → 70ms 连打尾键 (t_burst_tail)

Layer 2: 增量键击管道拆解基准 (scripts/bench/keystroke-pipe-bench.mjs)
   └─ 持久 LIM2 / LIM1 连接: corpus-keystrokes.json
      ├─ 节奏: paced-150ms | burst-70ms (带内 CancelGeneration) | max-throughput
      ├─ 上下文: ctx-warm-512 | ctx-deep-3200 (ctx=4096 触发滞回截断)
      └─ 拆解公式: Frontend + OS + D2D 开销 = Layer 1 E2E - Layer 2 Pipe RTT

Layer 3: 单键能耗基准 (scripts/bench/measure-keystroke-energy.ps1 + analyze-bench.mjs)
   └─ 精确时间窗 [t_start, t_end] + 50ms 梯形积分 + 前后中位数 idle 扣除 + 15% 漂移守卫
      ├─ 主指标: mJ/physical_key、mJ/completed_key（量化取消节省能耗）
      ├─ 历史兼容指标: J/char（纵向对比 docs/backend-cpp.md）
      └─ 报告生成: analyze-bench.mjs 输出 JSON + Markdown 对比表
```

---

## 3. 各层指标定义与采集细节

### 3.1 Layer 1：端到端黑盒键击延迟（`E2eKeystrokeProbe.cs` + `measure-e2e-latency.ps1`）

运行方式：在隔离的用户数据目录与命名管道上启动待测后端，然后启动 `E2eKeystrokeProbe.cs` 宿主窗口（标准 Win32 `EDIT` 控件，避免浏览器/UWP 自身调度噪声），**完全使用同一份未修改的正式 Release `LlmIme.dll`**。

1. **时钟与输入**：
   - 全部打点均在宿主同一进程内调用 `QueryPerformanceCounter` / `QueryPerformanceFrequency`（亚微秒单调时钟，零跨进程偏移）。
   - 使用 x64 标准 40 字节 `SendInput` 注入按键。
2. **4 项端到端延迟指标（Nearest-Rank P50 / P95 / P99 / Max）**：
   - **`t_preedit`**：`SendInput(pinyin key)` → `EDIT` 控件触发 `EN_CHANGE` / 合成文本更新（反映纯本地 TSF 响应）。
   - **`t_candidate_ready`**：`SendInput(pinyin key)` → `SetWinEventHook` 捕获 `EVENT_OBJECT_IME_CHANGE`（或首次 `EVENT_OBJECT_IME_SHOW`）且 UIA `CandidateAccessibilityRoot` 可读到非 `Loading` 候选条目；可选开启 `-MeasureDwmPresent` 追加 `DwmFlush()` 记录 **`t_presented`**（VSync 上屏时刻）。
   - **`t_commit`**：`SendInput(Space / '1' / punct)` → `EDIT` 文本出现上屏汉字且触发 `EVENT_OBJECT_IME_HIDE`（完整覆盖 400ms `wait_for_candidate_refresh` 与 `pending_select` 延迟选词路径）。
   - **`t_burst_tail`**：以 `70ms` 间隔高速连打一组拼音串，统计最后一个字母键 `SendInput` → 最终 `Ready` 候选更新的耗时（直接验证 Rust `LIM2` 带内 `CancelGeneration` 消除旧键排队积压）。

### 3.2 Layer 2：增量键击管道拆解基准（`keystroke-pipe-bench.mjs`）

- 支持 `--protocol lim2`（调用 `scripts/lib/lim2-client.mjs`）与 `--protocol lim1`（持久连接兼容旧 C++ 后端）。
- **确定性语料 `scripts/bench/corpus-keystrokes.json`**（3 个切片）：
  1. `daily_cn`：高频日常汉语全拼句；
  2. `jianpin`：短首字母/简拼输入；
  3. `mixed_en`：中英混输与驼峰词（如 `powershellmingling`、`typescriptkaifa`）。
- **3 档输入节奏**：
  - `paced-150ms`：稳定打字（~400 keys/min）；
  - `burst-70ms`：高速连打（~850 keys/min），在上一代未完成时即发送 `CancelGeneration` + 新 `QueryCandidates`，单独统计 `physicalKeys`、`completedKeys`、`cancelledKeys`；
  - `max-throughput`：0ms 思考间隔连续打字，最大化后端功率信噪比（SNR）。
- **2 档上下文深度**（在 `ctx = 4096` 下运行）：
  - `ctx-warm-512`（常规短会话）；
  - `ctx-deep-3200`（近满上下文，触发真实 25% 滞回截断）。
- 支持精确窗口过滤参数 `--window-start-ms <epoch>` / `--window-end-ms <epoch>`，或由驱动器在收到 `stdin` 的 `START`/`STOP` 控制行时记录精确 `t_start`/`t_end` 并仅输出窗口内完成的统计量。

### 3.3 Layer 3：单键能耗评测（`measure-keystroke-energy.ps1` + `analyze-bench.mjs`）

1. **五段精确时序**：
   - `pre-idle`（`10s`）→ `warmup`（`3s`，不计入统计与能量）→ **`measure`（`30s`，精确时间戳 `t_start..t_end`）** → `cooldown`（`3s`）→ `post-idle`（`10s`）。
   - 仅统计严格落在 `[t_start, t_end]` 内的 `physicalKeys`、`completedKeys`、`cancelledKeys`、`commits`、`chars`。
2. **功率积分与漂移守卫**：
   - 默认采样间隔 `50ms`（`20Hz`），对每个功率域做梯形数值积分：
     $$E_{\text{active}} = \sum_{i=0}^{n-2} \frac{P_i + P_{i+1}}{2} (t_{i+1} - t_i)$$
   - 取 `pre-idle` 与 `post-idle` 各自中位数并求平均作为 $P_{\text{idle}}$，净能耗 $E_{\text{net}} = \max(0, E_{\text{active}} - P_{\text{idle}} \cdot (t_{\text{end}} - t_{\text{start}}))$。
   - **漂移守卫**：若 $|P_{\text{post}} - P_{\text{pre}}| / \max(P_{\text{idle}}, 1.0) > 0.15$，自动在结果中标记 `"noisy": true` 并输出告警，提示在本地重跑该档。
3. **非重复计数的 Option A 功率域**：
   - `cpu`：$\Delta(\text{CPU Package Power})$
   - `igpu`（Intel/AMD Vulkan 核显）：$\Delta(\text{CPU Package Power})$ 为主口径；同时单独记录 `GT Cores Power` / `IGPU Power` / `GPU Core Power (iGPU)` 边际值作交叉验证（绝不相加）。
   - `dgpu`（NVIDIA CUDA / AMD & Intel Vulkan 独显）：$\Delta(\text{CPU Package Power}) + \Delta(\text{dGPU Power})$，同时分别报告 `pkg` 与 `dgpu` 分项。
   - **传感器源自动回退**：首选 HWiNFO 共享内存（`Global\HWiNFO_SENS_SM2`，只读免提权）；不可读时自动尝试 `nvidia-smi --query-gpu=power.draw`（仅 dGPU）或 Windows EMI 计数器，并在 JSON `sensorSource` 字段显式标注来源。
4. **核心输出指标**：
   - **`mJ/physical_key`** = $1000 \cdot E_{\text{net}} / \text{physicalKeys}$
   - **`mJ/completed_key`** = $1000 \cdot E_{\text{net}} / \text{completedKeys}$
   - **`J/char`** = $E_{\text{net}} / \text{chars}$（与 `docs/backend-cpp.md` 历史基线纵向可比）
   - `Repeats = 3` 默认输出 3 轮中位数 + 最小/最大值，并记录电源计划、AC/DC 状态与 CPU/GPU 峰值温度。
5. **双口径对比**：
   - `-Scope backend-pipe`：高信噪比后端与推理设备（`cpu`/`igpu`/`dgpu`）对比；
   - `-Scope e2e-gui`：同时拉起 Layer 1 `E2eKeystrokeProbe` 连打，测得全栈（TSF + D2D + IPC + 后端）单键能耗，与 `backend-pipe` 相减可得前端 UI 能耗开销。

---

## 4. A/B 对照矩阵（供本地 Windows Antigravity 会话一键执行）

| 组别 | 前端 `LlmIme.dll` | 后端 `llm_ime_backend.exe` | 协议 | 设备 |
|---|---|---|---|---|
| **C++ 基线** | `apps/ime` (C++) | `apps/backend-cpp` (C++) | `LIM1` | `cpu`, `igpu`(OpenVINO), `dgpu`(CUDA) |
| **一期对照** | `apps/ime-rs` (Rust, `legacy-cpp-backend`) | `apps/backend-cpp` (C++) | `LIM1` | `cpu` |
| **二期全栈** | `apps/ime-rs` (Rust, 纯 `LIM2`) | `apps/backend-rs` (Rust, Option A) | `LIM2` | `cpu`, `igpu`(Vulkan), `dgpu`(CUDA/Vulkan) |

`scripts/bench/analyze-bench.mjs` 自动汇总三组 JSON，生成带 P50/P95/P99、`mJ/physical_key`、`mJ/completed_key`、`J/char`、前后端延迟拆解与噪声标记的 Markdown 对比报告。

---

## 5. 交付文件清单（将在二期 Task 15 落地）

- `scripts/bench/corpus-keystrokes.json` — 确定性三切片增量按键语料
- `scripts/bench/keystroke-pipe-bench.mjs` — Layer 2 增量键击管道基准（支持 `--protocol lim2|lim1`）
- `scripts/bench/E2eKeystrokeProbe.cs` — Layer 1 独立 Win32 Edit 黑盒端到端延迟探针（纯 ASCII）
- `scripts/bench/measure-e2e-latency.ps1` — Layer 1 自动化驱动脚本（纯 ASCII）
- `scripts/bench/measure-keystroke-energy.ps1` — Layer 3 五段式梯形积分单键能耗脚本（纯 ASCII）
- `scripts/bench/analyze-bench.mjs` — JSON → Markdown 对比分析器（含百分位、梯形积分、漂移守卫纯函数导出）
- `scripts/bench/analyze-bench.test.mjs` — Linux 可直接运行的 `node --test` 单测（含本地 Mock `LIM2` 套接字增量流端到端验证）
- `scripts/bench/RUNBOOK.md` — 供本地 Windows Antigravity 会话直接复制执行的评测操作手册
