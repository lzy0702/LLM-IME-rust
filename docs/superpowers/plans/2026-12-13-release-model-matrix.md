# 2026-12-13 发布模型矩阵（M17 release-model matrix）计划

- 任务：M17（Tower worktree `wt-17`，分支 `feat/release-model-matrix`，base main `82b79f5`）
- 计划时间：2026-12-16（北京时间）；执行记录见 `docs/deployment/release-0.9.0.md`
- 用户原话：生成三个分发包：只包含 MNN、只包含 CPM5、二者都包含；版本 0.9.0，名称 `mnn`/`cpm5`/`dual`；
  含 CPM5 包默认官方 Q4_K_M；MNN-only 保留 MNN；dual 通过 `LLM_IME_MODEL` 切换。

## 0. 目标与范围

- 同一已验证源码提交构建 **一次**，产出三个 0.9.0 分发包：
  - `llm-ime-0.9.0-x64-mnn.7z`：仅 MNN-Pocket-0.3B-Instruct-Q4_1.gguf，默认 MNN；
  - `llm-ime-0.9.0-x64-cpm5.7z`：仅 MiniCPM5-1B-Q4_K_M.gguf，默认 CPM5；
  - `llm-ime-0.9.0-x64-dual.7z`：两者都含，默认 CPM5，`LLM_IME_MODEL` 可切换到 MNN。
- 不重复编译、不重复下载权重；不安装 live、不触发 UAC；权重不进 Git。
- Scope：`apps/packaging/**`、`scripts/build-release-matrix.ps1`、`docs/deployment/release-0.9.0.md`、本计划。

## 1. 输入基线（全部复用，逐项核验）

| 输入 | 位置 | 核验 |
| --- | --- | --- |
| 源码提交 | main `82b79f57fa7ecc2c89c44004ef0186bed6f9bbda`（含 M22 词库 v2 `188e87a`、M23 `03a87aa`、M24 诊断净化 `f1b3195`/`61b7a97`） | `git rev-parse HEAD` == 期望值 |
| CPM5 权重 | `<repo>\model-prep\MiniCPM5-1B\gguf\MiniCPM5-1B-Q4_K_M.gguf` | 688,065,920 B；SHA256 `81b64d05…2deafa`（用户给定，先验后用，不重新下载） |
| MNN 权重 | `<repo>\.tower\worktrees\models\MNN-Pocket-0.3B-GGUF\MNN-Pocket-0.3B-Instruct-Q4_1.gguf`（worktrees 级共享缓存，与 0.8.0 包/live 安装同文件） | 191,896,672 B；SHA256 `a281c127…097`（final-deploy 记录一致） |
| llama.cpp 源码+预构建树 | `LLM_IME_TOOLS_ROOT=<verify-root>\final-deploy\tools`（`llama-cpp-master` + `llama-cpp-openvino-build`，final-deploy 工具链；`build.ninja` 17×`/arch:AVX2`，MSVC 14.52.37025） | `src/llama.lib`、`ggml-openvino.lib` 存在 |
| OpenVINO 2026.5.1 toolkit | `<ToolsRoot>\openvino_toolkit_windows_2026.5.1.23908.ab249a03430_x86_64`（runtime/bin/intel64/Release + tbb bin） | `openvino.dll` FileVersion `2026.5.1.23908` |
| MSVC | ime 前端 = VS2022 Enterprise（vswhere `[17.0,18.0)`，M24 同款 14.44.x）；后端 = `npu-env.ps1` 取 `[17.0,19.0)` 最新 = VS2026 Community 18（14.52.37025，与 llama 树同工具链） | vswhere / cl 版本记录 |
| node/pnpm | node v24.22.1（VS2022 Enterprise `MSBuild\Microsoft\VisualStudio\NodeJs`）+ pnpm 9.15.9（`final-deploy\npm-global`，packageManager pin 一致） | `node --version` |
| 7z | `C:\Program Files\7-Zip-Zstandard\7z.exe`，`-t7z -m0=zstd -mx=9` | Test-Path |
| 词典/管理页 | `apps/server/assets`（dict/pinyin/charset）、`apps/web/dist`（本次构建） | 构建后核验 |

## 2. 设计决策

1. **默认模型机制（新增 `backend\model-default.txt`）**：包内单行文件写明默认模型 GGUF 文件名。
   - `start-backend-hidden.vbs`：存在 `model-default.txt` 且对应文件存在时以其为 `LLM_IME_MODEL` 默认值，
     否则回退 0.8.0 的 MNN 文件名（向后兼容）；`backend-launch.env`（包级、会话级）在其后加载，可覆盖。
   - `install.ps1`：required 清单与 OpenVINO 预编译（`LLM_IME_MODEL`）改读该文件，三包共用同一 install 脚本。
   - dual 切换路径：用户在 `backend\backend-launch.env`（或会话数据目录同名文件）写
     `LLM_IME_MODEL=<root>\backend\model\MNN-Pocket-0.3B-Instruct-Q4_1.gguf`，重启后端即切到 MNN。
2. **一次构建、三包共用**：`apps/web/dist`、`apps/ime/build/Release/LlmIme.dll`、`apps/backend-cpp/build`
   （openvino 变体，`/W4 /WX` + `/arch:AVX2` 基线）与 OV 运行时、assets 全部来自同一次构建/同一 toolkit；
   打包阶段只做复制 + 模型选择，不重编、不下载。
3. **包布局**：沿用 `build-full-package.ps1` 的 0.8.0 full 布局，**去掉 CUDA**：
   - `frontend/`：`LlmIme.dll`、`assets/llm_ime.ico`、`scripts/*.ps1`、`docs/`；
   - `backend/`：`llm_ime_backend.exe` + 运行时 DLL（llama/ggml/ggml-base/ggml-cpu/ggml-openvino/OpenCL，无 ggml-cuda、无 PDB）、
     `openvino/`（OV 运行时布局：OV DLL + cache.json + tbb DLL）。**NPU 四件
     （openvino_intel_npu_compiler/compiler_loader/plugin/vm_runtime）与 TBB `*_debug.dll` 四件剔除 = r1 返工（351de24）**；
     r2 返工（89c231e）另加：VBS 插件缺失时 npu 请求映射 cpu、install 预编译仅 igpu。
     `assets/`、`web/`、`model/*.gguf` + `model-default.txt`、`backend-launch.env`（`LLM_IME_DEVICE=cpu`、`PORT=40001`）；
   - 包根：`install.ps1`、`install-sfx.ps1`、`uninstall.ps1`、`start-backend-hidden.vbs`、`README.md`、`checksums.txt`。
   - PDB/CUDA/NPU 额外内容不进包：openvino 变体二进制（无 ggml-cuda 设备）、不拷 CUDA DLL、不收 `*.pdb`。
4. **归档**：`7z a -t7z -m0=zstd -mx=9 <包名>.7z <目录名>`（压目录本身，归档内含顶层目录）；
   包根 `checksums.txt`（`<sha256> *<相对路径>`，排序，GNU `sha256sum -c` 兼容）；打包后 `7z t` 完整性 + `7z l` 清单核对。
5. **CPU 基线**：llama 预构建树 `/arch:AVX2`（GGML_NATIVE=ON）；后端自身 TU 以
   `CMAKE_CXX_FLAGS="/utf-8 /arch:AVX2 /W4 /WX /EHsc /D_CRT_SECURE_NO_WARNINGS /wd4456"` 构建（M23/M24 口径；
   `/wd4456` 仅针对 `test/mem_load.cpp` 开发期 A/B 工具的历史 `t0` 遮蔽声明——`/WX` 下 C4456→C2220 阻断
   ninja 38/41，apps/backend-cpp 不在 M17 scope，已另报 tower finding 建议改源码后撤掉该抑制
   （评审 r1 核验：产品 TU `src/main.cpp` + 全部 `src/*.cpp` 经 `cl /Zs /W4 /we4456` 0 命中，抑制不遮蔽发布代码）；
   不强制 AVX-512/AMX，OV 插件运行期自行 ISA dispatch。
6. **诊断净化核验**：发布二进制扫描 M24 十项标记 ×（ASCII + UTF-16LE）：
   `LLM_IME_LATENCY_DUMP`、`LLM IME latency`、`latency chain`、`latency dump`、`LLM_IME_CANCEL_TRACE`、
   `LLM_IME_CANCEL_EPOCH`、`cancel: type=`、`DumpNow`、`LLM_IME_TEST_MODEL`、`latency_trace`。
7. **M14 保留**：web 设置页上下文长度 1024–8192（默认 4096）/槽数 1–8 与后端 25% 保留策略
   （`ComputeRetainedUserTokens`：目标 `max(25%×max_count, prompt_len+512)`，512 下限优先）随本次构建进包，
   由 `ime_settings_test`/`ime_context_test` 回归 + web dist 内容扫描核验。

## 3. 实施步骤（命令均北京时间记录）

- **T1 计划文档**：本文件。
- **T2 脚本与 packaging 改动**：
  - 新增 `scripts/build-release-matrix.ps1`（驱动：preflight → 构建 → 回归 → 暂存 → 归档 → 逐包验证 → 汇总 JSON）；
  - `apps/packaging/start-backend-hidden.vbs`：`model-default.txt` 默认模型解析（§2.1）；
  - `apps/packaging/install.ps1`：required/precompile 改读 `model-default.txt`；
  - `apps/packaging/README.md`：0.9.0 矩阵化（模型集合机制、`{{VERSION}}`/模型清单占位、无 CUDA 说明）；
  - `apps/packaging/verify-full-package.ps1`：`-ModelName`（默认读 `model-default.txt`）、`-ExpectFirstWord`、`-EnvExtraLines`。
- **T3 共享构建**（wt-17，全新构建目录）：
  1. web：`pnpm install --frozen-lockfile` + `pnpm --filter web build` → `apps/web/dist`；
  2. ime：cmake（VS2022 generator，Release，`BUILD_TESTING=ON`，`LLM_IME_TEST_MODEL=<CPM5>`、
     `LLM_IME_TEST_ASSETS=apps/server/assets` 注入取消回归真实栈）→ MSBuild → **完整 CTest（12 项）**；
  3. TextService 回归：直跑 `LlmImeTextServiceTests.exe`（25 项）；
  4. backend：`npu-env.ps1` + cmake/Ninja（`-Variant openvino` 同参 + `/W4 /WX /arch:AVX2` flags）→ `apps/backend-cpp/build`。
- **T4 后端回归**：`run-existing-tests.ps1`（dict/cand/probe/test_client×2，隔离 pipe/端口/data，cpu，MNN 模型）+
  直跑 `ime_user_words_test.exe <assets>`（T1–T8）、`ime_settings_test.exe`、`ime_chat_template_test.exe <model> cpu`、
  `ime_context_test.exe <model> cpu <assets>`；全部 exit 0。
- **T5 暂存+归档**：逐集合 staging（§2.3）→ checksums → 7z mx=9 → `7z t`/`7z l` → 归档 SHA256/大小/文件数。
- **T6 逐包验证**（隔离目录，不动 live）：解压 → `sha256sum -c checksums.txt` → 诊断标记扫描 →
  模型集合/默认模型断言 → 包内 VBS 起隔离后端（独立端口/pipe/data）→ `/api/ime/health` + `nihao` 候选（top-1 `你好`）；
  dual 额外一次 `LLM_IME_MODEL` 覆盖（切 MNN）复验切换机制。
- **T7 文档与提交**：`docs/deployment/release-0.9.0.md`（三包路径/大小/SHA256/文件数/默认模型/验证结果/命令/时间）；
  提交脚本+文档（包与权重不入 Git：`dist`、`model-prep/` 均 gitignored）。

## 4. 验证清单

- [x] 三归档 `7z t` 通过；`7z l` 清单与预期文件集合一致（无 CUDA/PDB/node/构建杂物/NPU 四件/TBB debug）
- [x] 逐包 `sha256sum -c` 全 OK；归档 SHA256 记录在 release 文档
- [x] 二进制诊断标记扫描 0 命中（LlmIme.dll、llm_ime_backend.exe，ASCII+UTF-16）
- [x] 模型集合：mnn=1 文件（MNN）、cpm5=1 文件（CPM5）、dual=2 文件；`model-default.txt` = mnn→MNN、cpm5/dual→CPM5
- [x] 隔离后端 health ok + nihao 候选（top-1 你好）×3 包——评审 r1/r2 扩展：每包主启动 + 含空格路径启动 +
  iGPU 启动 + npu→cpu 映射启动；每次带 `/api/backend/restart` 往返（旧退/新 discovery/health ok；
  RetainLogs 回归 r3 修正：5 个晚命名种子（count>keep，被持日志 = 最旧删除目标）+ 被持日志存活断言，run20 三包独立复跑）+ loader 日志 loaded-model 断言；
  dual `LLM_IME_MODEL` 切 MNN 复验通过（切换 LoadedModel=MNN 断言）
- [x] checksum OK 数 == 内容文件数断言（含 checksums.txt 非空）；基线守卫 = 工作区 apps/ == 82b79f5 + `git status --porcelain` 净（-AllowDirty 覆盖）
- [x] CTest 12/12、TextService 25/25、run-existing-tests 5/5、user_words T1–T8、settings/context/chat_template 全过
- [x] web dist 含上下文设置（1024–8192/槽位）；OV `openvino.dll` FileVersion 2026.5.1.23908
- [x] live 未扰动（不装 PF、不 UAC、不动 live 后端进程）
- [ ] 管理页 NPU 选项与后端设备一致性（web/backend scope 外，tower finding 记录）

## 5. 假设与边界

- 0.9.0 矩阵只发普通 `.7z`（mission 未要求 SFX；`install-sfx.ps1` 随包保留供以后 SFX 构建使用）。
- 「NPU 额外内容不进包」执行口径：NPU 四件（compiler/compiler_loader/plugin/vm_runtime）+ TBB debug 四件剔除 = **r1 返工（351de24）**
  （非 OV 标准组成）；r2 返工（89c231e）另加 VBS 无 NPU 插件时 npu→cpu 映射、install 预编译仅 igpu；管理页 NPU 选项为 web/backend scope 外（finding）。
- CPM5 权重源为主 checkout `model-prep/`（gitignored，wt-17 内不存在），按 mission 给定路径复用。
- 目标机 Intel CPU/iGPU：cpu 默认、igpu 经 OV `GPU.0`；二进制无 CUDA 设备（dgpu 不可用，VBS legacy 别名安全回退）。
- 不重开 M23 判据口径；M15 旧依赖已被 M22 替代（mission Notes）。