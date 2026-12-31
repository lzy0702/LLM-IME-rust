# LLM IME 0.8.0 Release（全 C++ 后端）

- 版本：0.8.0（x64）
- 源码 commit：`479b80e`（前端 `1e4bcbe` 管理页 option 主题色修复、`2f1143e` 仅单独 Shift 切换中英文、`479b80e` 空格/数字等待在途候选（≤250ms）防落屏拼音；后端二进制沿用 `f00f5dd` 构建，含 `7f6335a` parity 修复）
- 日期：2026-11-30
- 后端：**全 C++**（`llm_ime_backend.exe`，node 后端不再随包）。混输 / 双拼 / 提示词用户词已补齐 C++，与 node 逐题 parity 一致。
- 压缩：7z-zstandard，**最大压缩率 `-m0=zstd -mx=19`**；基础包为 GUI 自解压（SFX）。

## 清单

| 文件 | 用途 | 大小 |
|---|---|---|
| `llm-ime-0.8.0-x64-full.exe` | **基础自解压安装包**：TSF 前端（含 Shift/空格等待修复）+ C++ 四设备单二进制（含 parity 修复）+ OpenVINO 运行时 + CUDA 运行库 + 管理页（含 option 主题色修复）+ 词典 + Q4_1 模型；安装时预编译 igpu/npu 图 | 683,019,889 B |
| `llm-ime-0.8.0-lunar-lake-dev.7z` | **开发资料包**：源码（含 backend-cpp 最终修复、OpenVINO 缓存/预编译、前端三处新修复）+ OpenVINO 2026.4.1 toolkit + llama.cpp 源码 + Q4_1 模型 + scripts/docs/patches（含能效 harness + Qwen0.8B 文档/限制矩阵） | 309,341,722 B |
| `llm-ime-0.8.0-x64.7z` | 轻量前端包（仅 DLL + 安装/回滚脚本 + 文档，适合已装后端的机器升级前端） | 306,768 B |
| `checksums.txt` | 上述产物 SHA-256 | — |

校验：`sha256sum -c checksums.txt`

## CUDA 包策略

**CUDA 运行库已随基础包**，不再单独提供 CUDA 附加包。`all` 单二进制已含 `ggml-cuda`，包内
`backend\` 同时附带 `cudart64_13.dll` / `cublas64_13.dll` / `cublasLt64_13.dll`（取自 CUDA 13.5），
目标机无需另装 CUDA toolkit 即可用 dGPU。OpenVINO 运行时（iGPU/NPU 插件 + TBB） likewise 随包
（`backend\openvino\`），无需另装 OpenVINO。目标机亦无需 node。

## 安装（目标机需 pwsh 在 PATH）

基础包双击自解压 → 自动运行 `install-sfx.ps1`（UAC 自提权）→ `install.ps1 -Execute`。
或解包后手动：

```powershell
pwsh -NoProfile -ExecutionPolicy Bypass -File .\install.ps1 -InstallDir "D:\Apps\llm-ime" -Execute
```

省略 `-InstallDir` 默认 `%ProgramFiles%\llm-ime`；省略 `-Execute` 为 dry-run。
卸载：`uninstall.ps1 -InstallDir <dir> -Execute`（保留 LocalAppData 用户数据）。
安装不设为默认输入法、不动其它 IME。

前置运行库：Microsoft VC++ 2015-2022 x64 redistributable（`MSVCP140`/`VCRUNTIME140`，Windows 10/11 通常已具备）。

## 推理设备（全 C++，四设备单二进制）

安装目录 `backend\backend-launch.env` 或管理页「推理设备」选择 `LLM_IME_DEVICE`：
- `cpu`（默认）
- `igpu`（Intel Arc 核显，OpenVINO；能效最优）
- `npu`（Intel NPU，OpenVINO）
- `dgpu`（NVIDIA dGPU，CUDA；亦接受别名 `cuda`）

设备切换需重启后端（管理页「应用并重启后端」）。`all` 二进制按 `LLM_IME_DEVICE` 运行时分派，
不可用时显式回退并记日志。

## OpenVINO 图缓存与预编译（f00f5dd）

- **启动器 OpenVINO PATH 修复**：仓库与打包版 VBS 按 `INTEL_OPENVINO_DIR` → 部署根 `.tools/openvino*`
  → 包内 `backend/openvino` 定位 toolkit，预置 `runtime/bin/intel64/Release` 与 TBB bin 到 PATH。
  此前缺这一步会让 `ggml-openvino.dll` 加载失败、进程静默退出（管理页切 igpu/npu 重启失败的根因）。
- **持久编译缓存**：`LLM_IME_OV_CACHE`（默认 `<数据目录>/ov-cache`）导出 `GGML_OPENVINO_CACHE_DIR`
  （插件缓存）与 `GGML_OPENVINO_COMPILED_MODEL_CACHE_DIR`（前端 blob + manifest）。
- **安装预编译**：`install.ps1` 对 igpu/npu 各跑一次 `LLM_IME_PRECOMPILE=1`（评估提示词 + 提交一个 token
  + 取一次候选后退出），把 prefill/decode 的 `CompiledModel` 写入缓存。

冷启动 → 缓存命中（MNN-Pocket-0.3B，ctx 512，含模型加载）：

| 设备 | 冷启动（无缓存） | 缓存命中 |
|---|---|---|
| igpu | 18.2s | 9.2s |
| npu | 26.4s | 9.0s |

**驱动/编译器更新自动失效**：blob manifest 校验 OpenVINO buildNumber + 图拓扑 + 权重指纹；
`import_model` 失败被捕获并回退重编、随后重写 blob，插件缓存另按设备/驱动做兼容检查。
驱动更新后首次启动自动 miss 并重编一次，无需手动清缓存。

## Parity 与跨设备一致性

**与 node 逐题一致**（Suzu 长难句 370 题 × 简拼/全拼，cpu，ctx 4096，MNN-Pocket-0.3B）：
node 对而 C++ 错 **0** 条、C++ 对而 node 错 **0** 条，top-1 完全一致（简拼 18.6% = 69/370，
全拼 74.9% = 277/370）。`7f6335a` 修复了三处逻辑缺口（非浮点噪声）：提示词默认双评估
（上下文 248 token，对齐 node）、字符集短语表补 identity 映射（`怎么` 不再误转 `怎幺`）、
拼音音节表补 `wang`（`wangluo→网络`）。复现：`node scripts/suzu-long-ime-eval.mjs --backend cpp`。

**跨设备一致性**（build-all 单二进制，77 条输入，前 12 候选词序与分数）：
- **cpu / igpu / dgpu 三者 top-1 与完整次序 100% 一致**（77/77），仅模型概率派生 score 有 ≤0.04 数值差，不改排序。
- **NPU 是唯一分歧源**（3/77 次序差、1/77 top-1 差），全部在模型整句/同音词门控的**平局附近偶发换序**
  （OpenVINO NPU 插件与 ggml/CPU/CUDA 注意力/浮点实现差异），非候选逻辑差异。
复现：`node scripts/cross-device-candidates.mjs --devices cpu,igpu,npu,dgpu --limit 60` 后 `--compare`。

## 能效（HWiNFO，净 J/字）

口径：`cpu/igpu/npu = net(CPU Package)`，`dgpu = net(CPU Package) + net(GPU Power)`；
active−idle 背景扣除，工作负载为 candidates+commit 字符流（`-Ctx 4096`，20s；igpu 40s）。
数据见 `docs/backend-cpp.md`（`.tools/energy-hwinfo/`）。

| 设备 | chars/时间 | net W | J/char | 候选 P50/P95 (ms) | commit P50 (ms) |
|---|---|---|---|---|---|
| cpu | 772 / 20s | 46.0（pkg） | 1.19 | 15.4 / 19.6 | 15.3 |
| igpu | 932 / 40s | 0（pkg）/ 3.0（GT） | ≈0.13（GT 口径） | 25.2 / 28.3 | 25.1 |
| npu | 288 / 20s | 7.0（pkg） | 0.49 | 43.9 / 47.2 | 43.9 |
| dgpu | 4029 / 20s | 56.0（pkg 4 + gpu 52） | 0.28 | 3.0 / 4.1 | 2.9 |

**NPU 口径限制**：本平台 HWiNFO 无独立 NPU 瓦特传感器（仅 NPU Clock/Usage），NPU 能耗按 CPU
封装口径计入。iGPU 推理时 IA 功耗下降（CPU park）使 package 净值被 `Max(0,…)` 截为 0，故 iGPU
采用 GT 域边际值（≈0.13 J/char）。NPU 概率输出依赖上游 OpenVINO 注意力支持，部分模型/平台可能无效。

### Qwen3.5-0.8B（Q4_K_M）

**仅 cpu / dgpu(CUDA) 可用**；igpu / npu（OpenVINO）对 Qwen3.5（`qwen3next` 混合架构）失败，
**与量化格式无关**（Q4_K_M/Q4_0 均失败；对照 Qwen3-0.6B 在 igpu/npu 正常）：igpu 在 decode 第二次
infer 的 Concat shape 推断失败（`dynamic dim value mismatch`），npu 首轮执行即 `ZE_RESULT_ERROR_DEVICE_LOST`。
igpu 此时候选退化为纯词典（无 modelProb），不予采用。详见 `docs/backend-cpp.md`「Qwen3.5 OpenVINO 限制」节
及 `apps/backend-cpp/patches/llama-quantize-msvc-float-literals.patch`。
正确性抽查（cpu）：nihao→你好、wangluo→网络、powershellmingling→powershell命令，均正确。

能效（小上下文字符流，Ctx 4096，20s）与满上下文延迟（~3114 token）：

| 设备 | 状态 | 吞吐 | net W | J/char | 候选 P50/P95 (ms) | commit P50 (ms) | 首载 (ms) |
|---|---|---|---|---|---|---|---|
| cpu | OK | 200/s | 16（pkg） | 0.080 | 19.8 / 21.0 | 17.5 | 4733 |
| dgpu | OK | 402/s | 28（pkg8+gpu20） | 0.070 | 20.0 / 22.3 | 17.6 | 4708 |
| igpu | 失败 | — | — | — | OpenVINO 图计算失败 | — | — |
| npu | 失败 | — | — | — | OpenVINO 图计算失败 | — | — |

vs 0.3B：0.8B 在 cpu/dgpu 字符流能效与吞吐显著更优（J/字约 1/15~1/4，吞吐 2~5×），但满上下文
单键延迟略增（cpu 19.8 vs 15.4ms）；dgpu 满上下文单 token 延迟与 cpu 相近（小批量 GPU 每调用开销主导），
优势在吞吐与能效。详见 `docs/backend-cpp.md`「Qwen3.5-0.8B」节与 `.tools/energy-hwinfo/qwen0p8b-summary.json`。

## 开发包

布局 `lunar-lake-dev/{llm-ime,.tools,models}`。含 `apps/backend-cpp` 源码、`.tools/llama-cpp-master`
（llama.cpp 源码）、`.tools/openvino-2026.4.1` toolkit、Q4_1 模型、scripts/docs（含 `scripts/energy-hwinfo`
能效 harness 与 `scripts/quit-for-update.ps1`）。构建：`apps/backend-cpp/build-llama.ps1` → `build.ps1 -Variant all`；
运行：`apps/backend-cpp/start.ps1 -Device <cpu|igpu|npu|dgpu>`。详见包内 `README-LUNAR-LAKE.md` 与 `docs/backend-cpp.md`。
需自备 VS2022/2026 C++ 工作负载、CMake、Ninja；dGPU 需 CUDA toolkit；`LLM_IME_TOOLS_ROOT`/`INTEL_OPENVINO_DIR` 可覆盖工具链路径。

## 验证摘要

- 最终二进制（后端沿用 `f00f5dd` 构建，含 `7f6335a`）抽查：上下文 **248** token（对齐 node）；`wangluo`→网络、`zenme`→怎么、`nihao`→你好。
- 后端二进制未变（`f00f5dd` 构建），沿用上次 SFX 健康检查：解包后用包内 `llm_ime_backend.exe` 起 backend
  （隔离 PIPE/PORT=40999/DATA_DIR），`/api/ime/health` OK；`nihao`→你好、`wangluo`→网络；混输 `powershellmingling`→powershell命令。
- 前端 DLL 抽查：`343b6609be900981ac649305757a9457a2aef51805c4842f0974bed65026a729`，从 x64.7z 与基础 SFX
  `frontend\LlmIme.dll` 解出后哈希均一致（Shift/空格修复构建）。
- SFX 解包抽查：`backend\web\assets\index-DPOw_i7_.js` 含 `bg-background text-foreground`（option 主题色修复），
  包内 web 资源与 `apps/web/dist` 一致。
- 三包 `7z t` 全过；`7z l` 清单无杂物（无 node.exe / node_modules / 构建中间产物），基础包 80 文件、开发包 3907 文件、
  前端包 21 文件；release `sha256sum -c checksums.txt` 全过。
- 前端 CTest 10/10；前端包 `verify-package.ps1` 20 文件通过。
- 未做真实 UAC/GUI 安装与 NPU/iGPU/dGPU 硬件推理（留待实机；能效表为实机 HWiNFO 测量）。