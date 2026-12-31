# LLM IME 最终构建与打包记录（OpenVINO 2026.5.1）

- 任务：M6 final-deploy 2026.5.1（Tower worktree `wt-6`，分支 `feat/final-deploy-2026-5-1`）
- 记录时间：2026-12-13 10:45 北京时间（UTC+8）；下文所有时间均为北京时间
- 源码基线：main `1475320671764e79495358309dfa82e561204cb3`（merge `feat/memory-upgrade-and-fix`，含 commit-race 修复 `5020a0c`）
- 状态：构建 ✓ 测试 ✓ 打包 ✓ 包内验证 ✓；安装曾推迟（tower 指令 2026-12-13 10:19，stop-before-install）→ **已于 2026-12-13 17:46–17:49 北京时间完成安装（M8 install-final，用户批准 UAC；详见 §9）**

## 1. 输入与缓存复用（无重复下载）

| 输入 | 位置 | 证据 |
| --- | --- | --- |
| llama.cpp v1.1.1 源码缓存 | `<verify-root>\memory-upgrade\tools\llama-cpp-master` | commit `1579b02545274244eb159d204218d8dfab37baf0`（fetch-llama-src.ps1 默认 pin），含 `src/models/models.h`；未重新下载、未重建 |
| llama.cpp 预构建树 | `…\memory-upgrade\tools\llama-cpp-openvino-memnew-build` | `src/llama.lib`、`ggml/src/{ggml,ggml-base,ggml-cpu}.lib`、`ggml/src/ggml-openvino/ggml-openvino.lib`、`bin/` 内 llama/ggml×4/ggml-openvino/OpenCL 共 6 个 DLL 齐备 |
| OpenVINO 2026.5.1 toolkit | `E:\temp\llm-ime\.tools\openvino_toolkit_windows_2026.5.1.23908.ab249a03430_x86_64` | `openvino.dll` FileVersion `2026.5.1.23908`（ProductVersion `2026.5.1-23908-ab249a03430`）；`H:\pdb_openvino_toolkit_windows_2026.5.1_x86_64.zip` 仅调试用，未入包 |
| MNN Pocket 模型 | 现有安装 `C:\Program Files\llm-ime\backend\model\MNN-Pocket-0.3B-Instruct-Q4_1.gguf` | 191,896,672 B，SHA256 `a281c127e388b16537fd3f5d31ab32d3f87739e6dc514ac1093c80d9eac8d097`；未下载；`model-prep/MiniCPM5-1B` 未入包 |
| junction 工具根 | `<verify-root>\final-deploy\tools` | `llama-cpp-master`、`llama-cpp-openvino-build`→memnew 树、`openvino_toolkit_windows_2026.5.1.23908.ab249a03430_x86_64`→E: toolkit；构建时 `LLM_IME_TOOLS_ROOT` 指向该目录 |

## 2. 脚本一致性修复（OV 2026.4.1 → 2026.5.1 默认）与测试

- `scripts/npu-env.ps1`：默认 `OpenVinoRoot` 由 `openvino-2026.4.1/openvino_toolkit_windows_2026.4.1.22982.07f9c262b05_x86_64` 改为工具根下 `openvino_toolkit_windows_2026.5.1.23908.ab249a03430_x86_64`（`INTEL_OPENVINO_DIR` 覆盖机制不变）。
- `apps/packaging/build-full-package.ps1`：默认 `openvinoRoot` 同步改为 `.tools/openvino_toolkit_windows_2026.5.1.23908.ab249a03430_x86_64`。
- 测试（10:36）：设 `LLM_IME_TOOLS_ROOT=…\final-deploy\tools`、清空 `INTEL_OPENVINO_DIR` 后 dot-source `npu-env.ps1` → `[setupvars] OpenVINO environment initialized`，`cl.exe` = VS18 Community MSVC `14.52.37025`（与 memnew 预构建树同一工具链）；`build-full-package.ps1` 新默认路径 `runtime/bin/intel64/Release` 与 `runtime/3rdparty/tbb/bin` Test-Path 均 True（经 `.tower\worktrees\.tools` junction）。最终打包运行本身未设 `INTEL_OPENVINO_DIR`，实际走通新默认。
- `apps/packaging/build-lunar-lake-dev.ps1` 与 `README-LUNAR-LAKE.md` 未改动：开发资料包刻意随带 2026.4.1 wheel 树，不在最终包路径上。

## 3. 构建（命令与结果）

工作目录均为 `<repo>\.tower\worktrees\wt-6`；日志在 `<verify-root>\final-deploy\`。

1. **后端**（10:38 完成，`build-backend-final.log`）：
   ```
   $env:LLM_IME_TOOLS_ROOT='<verify-root>\final-deploy\tools'
   pwsh -NoProfile -ExecutionPolicy Bypass -File apps\backend-cpp\build.ps1 -Variant openvino -Parallel 8
   ```
   → `apps\backend-cpp\build`：ninja 32/32；产物 `llm_ime_backend.exe`、`ime_probe/ime_test_client/ime_dict_test/ime_cand_test/mem_load` 6 个 exe + staged `llama.dll/ggml.dll/ggml-base.dll/ggml-cpu.dll/ggml-openvino.dll/OpenCL.dll`。
2. **前端**（10:38–10:39，`build-frontend-final.log`）：`pwsh -NoProfile -ExecutionPolicy Bypass -File apps\ime\scripts\build.ps1`（VS2022 Enterprise MSVC 14.44.35207）→ `apps\ime\build\Release\LlmIme.dll`，内嵌 CTest 同跑（见 §4）。
3. **Web 管理页**（10:41–10:42，`build-web-pnpm.log`）：本机无 pnpm；用 VS2022 随带 node v24.22.1 经 `npm.cmd install -g pnpm@9.15.9 --prefix <verify-root>\final-deploy\npm-global` 安装（packageManager pin 一致），随后 `pnpm install --frozen-lockfile`（659 包，53.5s）+ `pnpm --filter web build` → `apps\web\dist`（tsc -b 通过；vite 7.3.2，1969 modules，6 文件）。
4. **CPU 基线**：backend 产品 TU 由本仓库 CMake 全局 `/arch:AVX2` 编译（MSVC 14.52.37025）；llama 侧为 `GGML_NATIVE=OFF + GGML_BACKEND_DL=ON + GGML_CPU_ALL_VARIANTS=ON`，运行时由 ggml 按 CPU 特性分派（x64 基线为上游 SSE2，AVX2 机器由 haswell 变体服务）；未强制 AVX-512/AMX；OV CPU 插件运行期自行 ISA dispatch；分发包含 app-local VC++ CRT。

## 4. 测试（最终构建重跑，全部通过）

- **隔离后端 5/5**（10:39，`runtests-final.log`）：
  ```
  pwsh -NoProfile -ExecutionPolicy Bypass -File <verify-root>\memory-upgrade\scripts\run-existing-tests.ps1 `
    -Label final -BuildDir <repo>\.tower\worktrees\wt-6\apps\backend-cpp\build `
    -OvLibs "E:\temp\llm-ime\.tools\openvino_toolkit_windows_2026.5.1.23908.ab249a03430_x86_64\runtime\bin\intel64\Release;E:\temp\llm-ime\.tools\openvino_toolkit_windows_2026.5.1.23908.ab249a03430_x86_64\runtime\3rdparty\tbb\bin" `
    -Device igpu -WorkDir <verify-root>\final-deploy
  ```
  独立 pipe `\\.\pipe\llm_ime_test_final`、端口 40092、独立 data/ov-cache 目录；live 后端（pid 8808）全程未动。`ime_dict_test`（708,370 词条 / 40,549 字符，与 old/new 基线逐字一致）、`ime_cand_test`（GPU.0 加载 MNN GGUF）、`ime_probe`、`ime_test_client nihao/ctx1` 均 exit 0 → `5/5 passed`。
- **IME CTest 11/11**（两遍：10:39 与 10:42 打包管线内嵌重跑）：`llm_ime_foundation_smoke / core_tests / composition_tests / text_service_tests / candidate_window_tests / protocol_stress_tests / product_tests / compatibility_tests / stability_tests / upgrade_matrix / install_scripts` —— `100% tests passed, 0 tests failed out of 11`。
- **TextService 25/25**：`apps\ime\tests\text_service_tests.cpp` 恰含 25 个 `Test*` 函数；直跑 `apps\ime\build\Release\LlmImeTextServiceTests.exe`（ctest 同款 `LLM_IME_DATA_DIR`）输出 `LLM IME TextService lifecycle tests passed`，exit 0。
- **运行时 DLL 版本**：包内 `backend\openvino\openvino.dll` FileVersion `2026.5.1.23908`；`OpenCL.dll` 3.0.6.0；`llama.dll`/`ggml*.dll` 无版本资源，以源码 commit `1579b025`（v1.1.1）+ SHA256 标识（如 `llama.dll` = `08753c6534308e82e830fa8435fde8843c5bed2607352a868d3042f28b37909f`，见包内 checksums.txt）。

## 5. 打包与验证

命令（10:42，`build-package-final.log`；完整管线，非 -SkipBuild）：
```
$env:PATH = "<VS2022 NodeJs>;<final-deploy>\npm-global;" + $env:PATH
$env:LLM_IME_TOOLS_ROOT='<verify-root>\final-deploy\tools'
pwsh -NoProfile -ExecutionPolicy Bypass -File apps\packaging\build-full-package.ps1 -BackendVariant openvino
```
管线依次执行：`pnpm --filter web build` → `apps\ime\scripts\build.ps1`（含 CTest 11/11）→ `apps\backend-cpp\build.ps1 -Variant openvino`（ninja: no work to do，增量）→ staging → checksums → 7z `-t7z -m0=zstd -mx=9`。

- **staging**：`wt-6\dist\full-package\stage\llm-ime-0.8.0-x64-full` —— 75 文件，未压缩 477,442,633 B；`checksums.txt` 74 条，`sha256sum -c` → **OK=74/74**。
- **归档**：`wt-6\dist\full-package\llm-ime-0.8.0-x64-full.7z` —— 253,331,487 B，**SHA256 `6f6e0e0b134f555a0bf51601e2af5dda9339a0dc9ed515506d348e7393f35b5b`**；`7z t` 完整性通过（75 files）。包版本沿用脚本默认 0.8.0（任务未要求升号）。
- **OpenVINO-only 核验**：`backend\openvino` 27 文件（18 个 OV DLL + cache.json + 8 个 tbb DLL，与现安装布局一致）；无 `ggml-cuda.dll`/`cudart`/`cublas*`；**PDB 计数 0**（`find -name *.pdb`）；**MiniCPM 计数 0**；`backend\model` 仅 MNN Pocket GGUF 一个文件。
- **包内关键文件哈希**：`frontend/LlmIme.dll` = `c50626ade0e92f3fecb491db0418f51ff9b43a5498b7489c6037c5067dff469c`；`backend/llm_ime_backend.exe` = `7ebb373213f8952b4e16e1d48b9b09c729111a273e29a8850b8276d93d6ad94c`；`backend/openvino/openvino.dll` = `d6e3dceec36ae7c9b99c27058b6397c890832f7208ca1a64de0774498d6e9e65`。
- **包内后端实机验证**（`apps\packaging\verify-full-package.ps1`，cpu 设备、端口 43177、独立 `verify-data`，10:43–10:44 三次调用均达断言；末次 UTF-8 完整输出见 `verify-package-final3.log`）：
  - health：`{"status":"ok","activeSessionId":"default","sessionCount":1,"sessionTtlMs":900000}`
  - candidates（`nihao`）：28 个，top-1 `你好`
  - 已知 cosmetic 噪音：finally 清理 `verify-data\AppData\Roaming\NVIDIA\ComputeCache\.gclock` 时被退出中的进程占用，Remove-Item 报错于验证完成之后，不影响结论。

## 6. Live 安装「before」状态（已保留；安装推迟）

- `C:\Program Files\llm-ime`（0.8.0）：`checksums.txt` 79 条 → 78 OK；唯一不符项 `frontend/LlmIme.dll`——清单值 `343b6609…`（原包），盘上实际 `2f2f3bbbe5df4fca17a5fdd9310c3578cb91d01635985f554d32a83d30425cce`（即任务书给定的 existing installed DLL；说明此后有热修替换过 DLL 而未刷新 checksums.txt，已另报 tower finding）。
- `backend\llm_ime_backend.exe` 盘上 `f4a8afa3f55f9d2dea0098bfc84d731956f31578b2f27ea1e19581b083a892f2`（与清单一致）。
- live 后端 pid 8808（`C:\Program Files\llm-ime\backend\llm_ime_backend.exe`）全程运行，未停止、未重启；本任务所有测试均用独立实例。
- IME 选择现状：zh-Hans-CN = Microsoft Pinyin（列表首位/默认）+ LLM IME（次位）；en-US = `0409:00000409`。**LLM IME 当前非默认**，安装时须保持。
- 用户返回后的既定安装路径（需 UAC）：`scripts\quit-for-update.ps1 -Execute`（经支持路径停 live 后端并切走 IME）→ 解包后 elevated `apps\packaging\install.ps1 -Execute`（备份旧 DLL、注册 TSF、**不选默认 IME**、预编译 OV igpu/npu 缓存、用户级权限拉起新后端）→ `quit-for-update.ps1 -Reenable`；用户数据/设置（会话 data dir 与 `%LOCALAPPDATA%\llm-ime`）不在替换范围内。届时补记 after 哈希：`LlmIme.dll` 应为 `c50626ad…`、后端 exe 应为 `7ebb3732…`。

## 7. 本分支 Git 改动

- `scripts/npu-env.ps1`、`apps/packaging/build-full-package.ps1`：OV 默认版本修复（§2）。
- `docs/deployment/final-build-2026.5.1.md`：本记录。
- 其余均为构建产物/日志/junction，按 `.gitignore` 留在 Git 之外。

## 8. 外部产物索引（`<verify-root>\final-deploy\`）

`tools\`（junction 工具根）、`npm-global\`（pnpm 9.15.9）、`build-backend-final.log`、`build-frontend-final.log`、`build-web-pnpm.log`、`build-package-final.log`、`runtests-final.log`、`tests-backend-final.log(.err)`、`data-test-final\`、`ovcache-test-final\`、`verify-package-final{,2,3}.log`；worktree 内 `apps\backend-cpp\build\`、`apps\ime\build\`、`apps\web\dist\`、`dist\full-package\`（staging + .7z）、`.local\*.ps1`（构建辅助脚本）。

## 9. Live 安装记录（M8 install-final，2026-12-13）

- 任务：M8 install-final（Tower worktree `wt-8`，分支 `feat/install-final-2026-5-1`）；记录时间 2026-12-13 17:49 北京时间（UTC+8），本节所有时间均为北京时间
- UAC：用户明确授权（解除 §6 stop-before-install 推迟）；两次 elevated 安装各触发一次 UAC 提示，均获批准
- 包验证与解包（未重建、未重新下载）：
  - `…\final-deploy\artifacts\llm-ime-0.8.0-x64-full.7z`：253,331,487 B，SHA256 `6f6e0e0b134f555a0bf51601e2af5dda9339a0dc9ed515506d348e7393f35b5b`（与 §5 一致）；`7z t` → Everything is Ok（75 files / 477,442,633 B）
  - 全新解包目录 `…\final-deploy\extract-20261213\`（包为扁平结构，`install.ps1` 位于包根）
  - `sha256sum -c checksums.txt` → **74/74 OK**；包内关键哈希与 §5 一致：`frontend/LlmIme.dll` `c50626ad…469c`、`backend/llm_ime_backend.exe` `7ebb3732…ad94c`、`backend/openvino/openvino.dll` `d6e3dcee…`
  - 包内 `install.ps1`、`frontend/scripts/installation.ps1` 与 repo `b858ead` 版本逐字节一致（diff）
- 安装前（实测 17:41–17:43，与 §6 及任务书一致）：
  - `frontend/LlmIme.dll` = `2f2f3bbbe5df4fca17a5fdd9310c3578cb91d01635985f554d32a83d30425cce`；`backend/llm_ime_backend.exe` = `f4a8afa3f55f9d2dea0098bfc84d731956f31578b2f27ea1e19581b083a892f2`
  - live 后端 pid 8808（端口 40001）；COM InprocServer32 → `C:\Program Files\llm-ime\frontend\LlmIme.dll`
  - IME 列表：zh-Hans-CN = Microsoft Pinyin（首位/默认）+ LLM IME（次位）；en-US = `0409:00000409`；ja 空
  - `%LOCALAPPDATA%\llm-ime` 全量清单已存档（settings.json 240 B @ 12-12 23:17:44；user-words.json 9,595 B @ 12-13 02:12:00；ov-cache 全部条目等）
- 安装步骤（支持的 quit-for-update → install → re-enable 流程）：
  1. 17:44 `scripts/quit-for-update.ps1 -Execute`（非 elevated）：pid 8808 gracefully 退出；active IME 切至 Ms Pinyin（activate S_OK）；ReleaseInputProcessor S_OK。Restart Manager 报告唯一 holder：**Maxthon pid 43512**（映射 LlmIme.dll；默认模式仅报告不关闭）。
  2. 17:44:21–17:44:22 elevated 安装尝试 1（`Start-Process pwsh -Verb RunAs -Wait` → 包根 `install.ps1 -Execute`，wrapper `run-elevated-install-20261213.ps1` + 转录 `install-elevated-20261213.log`）：备份成功（`.backup`：LlmIme.previous.dll + com.previous.reg + manifest），`Copy-Item frontend` 在 `LlmIme.dll` 上失败（Maxthon 映射未释放）→ exit 1；旧 DLL 未被覆盖、无需回滚（复制步骤位于 try/catch 之外）。
  3. 17:46 Restart Manager `RmShutdown`（辅助脚本 `rm-close-holder-20261213.ps1`，复用 quit-for-update 的 RmQuit 定义）：关闭唯一 holder Maxthon pid 43512 → AFTER_HOLDERS=0。Maxthon 于 17:46:25 自行重启（在文件复制之后，加载新 DLL）。
  4. 17:46:12–17:46:49 elevated 安装尝试 2（同一 UAC 方式）：`LLM IME portable installation completed.`，exit 0，转录无警告。备份 manifest `previousDll=true`（回滚目标 = 旧 `2f2f3bbb…` DLL，previousVersion 0.8.0.0）；`backend-launch.txt` 17:46:14 重写；precompile igpu（17:46:20，done in 23 ms）/ npu（17:46:47，done in 40 ms），均命中既有 ov-cache；后端经计划任务以用户权限拉起（无 fallback 警告）。
  5. 约 17:47:45 `quit-for-update.ps1 -Reenable -Execute`（非 elevated）：profile 已启用（安装器已启用）；LLM IME 会话级重新激活 S_OK——LLM IME 恢复为 active 输入法；语言列表顺序不变。
- 安装后验证（17:47–17:49，全部通过）：
  - 已装哈希：`frontend/LlmIme.dll` = `c50626ade0e92f3fecb491db0418f51ff9b43a5498b7489c6037c5067dff469c` ✓；`backend/llm_ime_backend.exe` = `7ebb373213f8952b4e16e1d48b9b09c729111a273e29a8850b8276d93d6ad94c` ✓；`backend/openvino/openvino.dll` = `d6e3dceec36ae7c9b99c27058b6397c890832f7208ca1a64de0774498d6e9e65` ✓
  - 安装目录 `checksums.txt`（已替换为包版本，74 条）：`sha256sum -c` → **74/74 OK**（§6 所述旧 79 条清单及唯一不符项随之消解）
  - live 后端：新 pid 8756（session 1，`C:\Program Files\llm-ime\backend\llm_ime_backend.exe`，用户级令牌，端口 40001；server.json instanceId `8756-1797155210964`）
  - health：`{"status":"ok","activeSessionId":"tsf-25140-2439138268272-0","sessionCount":21,"sessionTtlMs":900000}`
  - candidates（session `m8-postinstall`，`nihao`）：28 个，**top-1 `你好`**（top5：你好, 泥嚎, 拟好, 你号, 你）
  - 设备：VBS 先加载 `backend\backend-launch.env`（安装器默认 cpu/40001）、后加载 per-session `backend-launch.env`（`LLM_IME_DEVICE=igpu`，11-30 以来未变）且后者最后生效 → live 后端运行于 igpu，与用户设置（`settings.json` device=igpu）及安装前行为一致
  - COM：InprocServer32 → `C:\Program Files\llm-ime\frontend\LlmIme.dll`（新 DLL）
- 用户数据 / 设置 / 默认 IME 保留（安装前后 `%LOCALAPPDATA%\llm-ime` 清单对比）：
  - 未变：`sessions\1\settings.json`（240 B @ 12-12 23:17:44）、`user-words.json`（9,595 B @ 12-13 02:12:00）、`backend-launch.env`（igpu）、全部既有 ov-cache blobs/manifests（大小与 mtime 逐项一致）、diagnostics 历史（frontend.log.1）
  - 预期内变化：`runtime/server.json`（新后端 pid）、`runtime/backend-launch.txt`（安装器重写）、precompile-*.log（安装器覆盖）、ov-cache 新增本构建的编译图、frontend.log 增长（前端重连）
  - 默认 IME 不变：zh-Hans-CN 首位 = Microsoft Pinyin，LLM IME 次位（未被选为默认）；en-US = `0409:00000409`；ja 空；`quit-for-update-state.json` 不存在（全程未 disable profile）
- 进程中断范围：LLM IME 自身进程（后端 pid 8808 → 8756）与唯一 DLL holder Maxthon（RM 关闭，17:46:25 自行重启并加载新 DLL）；未触及其他用户应用，未重启系统
- 外部产物（`…\final-deploy\`，均在 Git 之外）：`extract-20261213\`、`install-elevated-20261213.log`（尝试 2 转录；尝试 1 内容被同路径覆盖，见步骤 2）、`run-elevated-install-20261213.ps1`、`rm-close-holder-20261213.ps1`、`post-install-verify-20261213.ps1`
- 未运行：MiniCPM 推理基准（任务书要求）
