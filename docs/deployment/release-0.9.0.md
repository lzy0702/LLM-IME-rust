# LLM IME 0.9.0 Release（模型矩阵：mnn / cpm5 / dual）

- 版本：0.9.0（x64）
- 源码 commit：main `82b79f57fa7ecc2c89c44004ef0186bed6f9bbda`（含 M22 词库 v2 `188e87a`、M23 `03a87aa`、M24 诊断净化 `f1b3195`/`61b7a97`）
- 日期：2026-12-16（北京时间）
- 构建方式：**一次构建、三包共用**——驱动 `scripts/build-release-matrix.ps1`（Tower worktree `wt-17`，分支 `feat/release-model-matrix`）：
  preflight → web/ime/backend 共享构建 → 回归 → 逐集合暂存 → 归档 → 逐包隔离验证 → 汇总 JSON。
  打包阶段只做复制 + 模型选择，不重编、不下载。
- 压缩：7z-zstandard，`-t7z -m0=zstd -mx=9`，压目录本身（归档内含顶层目录）。
- 产物根：`dist/release-0.9.0/`（gitignored，不入 Git）。

## 清单

| 包 | 模型集合（`backend\model\`） | 默认模型 | 归档大小 | 归档 SHA256 |
|---|---|---|---|---|
| `llm-ime-0.9.0-x64-mnn.7z` | MNN-Pocket-0.3B-Instruct-Q4_1.gguf | MNN | 220,773,551 B | `2839e16603cfc020e044ad826be36cc9996452a9fbc7661b98ca336e4b707e58` |
| `llm-ime-0.9.0-x64-cpm5.7z` | MiniCPM5-1B-Q4_K_M.gguf | CPM5 | 715,847,225 B | `0bde931ba0ebbe61cb52dccecf59f98571b9e6ea6516bf1988daf624d83349e2` |
| `llm-ime-0.9.0-x64-dual.7z` | 两者 | CPM5（`LLM_IME_MODEL` 可切 MNN） | 892,909,243 B | `62ea4906f3f46fbf3a26092aba4c76013500e8cab6853c63aa44b312c65ecf5d` |

- 每包暂存 68/68/69 文件（mnn/cpm5 67 + dual 68 内容文件 + 包根 `checksums.txt`），解压后 `sha256sum -c checksums.txt` 全 OK。
- 汇总数值：`dist/release-0.9.0/release-summary.json`（含逐包 launch/切换 JSON）。

## 模型权重（复用，不入 Git）

| 权重 | 路径 | 大小 | SHA256 |
|---|---|---|---|
| MiniCPM5-1B-Q4_K_M.gguf | `<repo>\model-prep\MiniCPM5-1B\gguf\`（主 checkout，gitignored） | 688,065,920 B | `81b64d05a23b17b34c475f42b3e72fbde62d4b92cc34541f7a8031d0752deafa` |
| MNN-Pocket-0.3B-Instruct-Q4_1.gguf | `<repo>\.tower\worktrees\models\MNN-Pocket-0.3B-GGUF\`（worktrees 级共享缓存，与 0.8.0 包/live 安装同文件） | 191,896,672 B | `a281c127e388b16537fd3f5d31ab32d3f87739e6dc514ac1093c80d9eac8d097` |

## 包布局与 0.8.0 差异

沿用 0.8.0 full 布局（`frontend/`、`backend/`、包根安装/卸载脚本、VBS、README、checksums.txt），差异：

- **无 CUDA**：openvino 变体二进制（无 ggml-cuda 设备）、不拷 CUDA DLL；设备为 cpu（默认）/ igpu；
  **npu 请求由 VBS 映射为 cpu**（NPU 运行时不进包，见下）。
- **无 PDB**：不收 `*.pdb`。
- **模型矩阵机制（新增 `backend\model-default.txt`）**：单行写明默认模型 GGUF 文件名。
  `start-backend-hidden.vbs` 以其为 `LLM_IME_MODEL` 默认值（文件缺失时回退 0.8.0 的 MNN 文件名，向后兼容）；
  `install.ps1` required 清单与 OpenVINO igpu 预编译同读该文件（预编译仅 igpu），三包共用同一 install 脚本。
- 其余不变：OpenVINO 2026.5.1 运行时（`backend\openvino\`），**NPU 额外内容不进包**（评审 r1 后剔除
  `openvino_intel_npu_compiler/compiler_loader/plugin/vm_runtime` 四件与 TBB `*_debug.dll` 四件；
  该 toolkit 布局无 plugins.xml，无插件配置需同步；CPU/iGPU 实测证据见「逐包验证」节）。
  **评审 r2 补**：包内无 `openvino_intel_npu_plugin.dll` 时 VBS 将 `LLM_IME_DEVICE=npu` 映射为 cpu
  （后端正常启动并在其常规日志记 CPU 设备）；`install.ps1` 预编译仅 igpu；管理页仍列 NPU 选项
  （web/backend scope 外，见 tower finding），选 npu 后每次启动经映射仍跑 cpu。
  图缓存/预编译（`<数据目录>\ov-cache`，manifest 校验 buildNumber + 拓扑 + 权重指纹，驱动/编译器更新自动失效）、
  管理页（`backend\web\`，上下文长度 1024–8192 / 槽数 1–8 设置，M14）、25% 用户 token 保留策略、
  词典 `backend\assets\`、`backend-launch.env`（`LLM_IME_DEVICE=cpu`、`PORT=40001`）。

## 安装与模型切换

```powershell
pwsh -NoProfile -ExecutionPolicy Bypass -File .\install.ps1 -InstallDir "D:\Apps\llm-ime" -Execute
```

省略 `-InstallDir` 默认 `%ProgramFiles%\llm-ime`；省略 `-Execute` 为 dry-run。不设为默认输入法、不动其它 IME。
卸载：`uninstall.ps1 -InstallDir <dir> -Execute`（保留 `%LOCALAPPDATA%\llm-ime` 用户数据）。

**dual 切换 MNN**：在包级 `backend\backend-launch.env`（或会话数据目录 `sessions\<SessionId>\backend-launch.env`，后加载者优先）
写 `LLM_IME_MODEL=<完整路径>\backend\model\MNN-Pocket-0.3B-Instruct-Q4_1.gguf`，重启后端即切到 MNN。

**升级覆盖（per-session 覆盖优先）**：per-session `backend-launch.env` 最后加载且跨覆盖安装存活——当前 live
会话 env 持有 `LLM_IME_DEVICE=igpu` 与 `LLM_IME_MODEL=<repo>\model-prep\MiniCPM5-1B\gguf\MiniCPM5-1B-Q4_K_M.gguf`；
在 live 上覆盖安装 mnn 包仍会加载 model-prep 的 CPM5 而非包内 MNN。**装前需检查或清除该两行**（live 文件本任务不改）。

## 测试汇总（run8 共享构建，同 commit 同产物；run19 打包验证）

构建产物哈希：

- `LlmIme.dll`（ime，VS2022 Enterprise）：`fb96e145a55d0c96f663234c6d6b1337a679aa0c5101b3a9c0f54bc94e49a7f3`
- `llm_ime_backend.exe`（backend，openvino 变体）：`127f1aa0ed9658f448bce322d09ff835bb26957f6efb732f1331040d299cddec`

回归（全部 exit 0）：

- **前端 CTest 12/12**（202.63s；#10 upgrade_matrix 87.14s、#11 install_scripts 83.31s、#12 cancel 14.80s）
- **TextService 直跑 25/25**
- **run-existing-tests 5/5**：dict 708,370 词条 / 40,549 符号；cand（MNN-CPU）；probe；
  test_client nihao→28 候选 top-1 你好；ctx1 committed 今天天气很
- **ime_user_words T1–T8 全 PASS**（T8 cold 165.5ms、prompt 0.042ms/decision，0 failures）
- **ime_settings / ime_chat_template（124 tokens）/ ime_context（25% 保留，trimmed to 636）** 全过
- web dist 内容扫描：M14 标记（1024–8192、contextSize=True）命中；vite 7.3.2 / 1969 modules

构建口径：

- backend：cl VS2026 Community 14.52.37025（与 llama 预构建树同工具链）+
  `/utf-8 /arch:AVX2 /W4 /WX /EHsc /D_CRT_SECURE_NO_WARNINGS /wd4456`；llama 侧 `GGML_NATIVE=OFF + GGML_BACKEND_DL=ON + GGML_CPU_ALL_VARIANTS=ON`，运行时按 CPU 特性分派（x64 基线为上游 SSE2，AVX2 机器由 haswell 变体服务），分发含 app-local VC++ CRT。
  `/wd4456` 为全局 `CMAKE_CXX_FLAGS`：产品 TU（src/main.cpp + 全部 src/*.cpp）经 `cl /Zs /W4 /we4456` 核验 0 命中
  （评审 r1），抑制仅作用于 `test/mem_load.cpp`（dev-only，apps/backend-cpp scope），不遮蔽任何发布代码。
- ime：VS2022 Enterprise（CMakeLists 本底 `/W4 /WX`）
- OpenVINO runtime：`openvino.dll` FileVersion **2026.5.1.23908**（`LLM_IME_TOOLS_ROOT` final-deploy toolkit）

## 逐包验证（run19 最终运行，隔离目录，不动 live；每包 4 启动 = 主 + 含空格路径 + iGPU + npu→cpu 映射（dual 5，另含切 MNN），每次带 `/api/backend/restart` 往返 + loader 日志 loaded-model 断言；保留回归见 run20 段）

- **mnn**：OK=67 FAILED=0（暂存 68/364,345,565 B）；标记 0；模型集合/默认 = MNN ✓；
  主 17:17:00（43301）/ 空格 17:17:08（43305，restartNewPid 61664）/ iGPU 17:17:19（43303，51780）/
  npu→cpu 17:17:25（43307，46512）均 health ok + 28 候选 top-1 你好 + LoadedModel=MNN ✓（spaced/iGPU/npu 的 pid 见 driver.log）
- **cpm5**：OK=67（68/860,514,769 B）；标记 0；默认 = CPM5 ✓；主 17:17:44（43303）/ 空格 17:17:52（43307，12108）/
  iGPU 17:18:07（43305，45340）/ npu→cpu 17:18:14（43309，50152）均 LoadedModel=MiniCPM5 ✓
- **dual**：OK=68（69/1,052,411,663 B）；标记 0；默认 = CPM5 ✓；主 17:18:34（43305）/
  **切 MNN** 17:18:41（43306，LoadedModel=MNN 断言过）/ 空格 17:18:49（43309，50304）/ iGPU 17:19:04（43307，45856）/
  npu→cpu 17:19:11（43311，13564）全绿 ✓
- **保留回归（run20，不重建）**：r2 的单种子检查空洞（restart 时仅 2 日志 ≤ keep 5，守卫未执行）；
  修正版 verify 种 **5 个晚命名日志**（count 6 > 5，被持当前日志 = 最旧删除目标）+ 断言被持日志存活与后继启动——
  对 run19 三包独立复跑（run20，端口 43521-23）结果见时间线。

## 命令与时间线（北京时间，run19 = 最终打包运行）

- 17:16:13 driver 启动（`-SkipBuild -SkipTests`，共享构建产物复用 run8；run14–18 = r1/r2 修复迭代）
- 17:16:48 preflight ok（**基线守卫：工作区 apps/ == 82b79f5 + `git status --porcelain` 0 条**；CPM5/MNN 哈希尺寸；OV 版本）
- 17:16:49–17:17:25 mnn：暂存（68/364,345,565 B）→ 归档 → 验证 4 启动全绿（43301/43305/43303/43307 + restart×4）
- 17:17:25–17:18:14 cpm5：暂存（68/860,514,769 B）→ 归档 → 验证 4 启动全绿（43303/43307/43305/43309）
- 17:18:14–17:19:11 dual：暂存（69/1,052,411,663 B）→ 归档 → 验证 5 启动全绿（43305/43306 切 MNN/43309/43307/43311）→ **Summary written / DONE 17:19:11**
- 汇总：`dist/release-0.9.0/release-summary.json`（generatedBeijing 17:16:48）
- **run20（r3，不重建，17:29:09–17:31:56 全 EXIT=0）**：修正版 verify（5 种子保留回归 + 被持日志断言）对 run19 三包独立复跑——
  mnn 43521（successor 51296）/ cpm5 43522（55932）/ dual 43523（41848）：health ok、28 候选、LoadedModel 正确（mnn=MNN，cpm5/dual=MiniCPM5）、
  OldExited=true、被持日志存活断言通过；解压树复用 run19 verify/ 目录，未重建归档

过程迭代（run9–12，均同提交同构建产物）：run9 死于 cpm5 隔离启动 300s 超时 → 超时提至 900s；
run10 死于验证解压前 `Remove-Item` 撞手动调试后端锁定的 `openvino.dll`；run11/12 暴露 **VBS model-default
解析 bug**（`Trim()` 不剥 LF → `FileExists` 失败 → 回退 MNN 名 → cpm5/dual 默认启动错拿 MNN 秒退）——
修复为 Trim 后 Replace 剥 CR/LF/Tab，并给 VBS 加 `cmd /c` 重定向（后端输出落 `<dataDir>\backend-run.log`，兼作诊断）。
run13 一次通过。

**评审 r1（opus，16:40，fix-then-merge）**：P1-1 cmd 重定向未加引号（`C:\Program Files` 含空格安装即不启动）；
P1-2 固定名 `backend-run.log` 排他句柄使 restart/quit-for-update 后继启动争用失败；P2×7（/wd4456 范围注释、
build-full-package.ps1 退役、loaded-model 断言、driver 健壮性、升级遗留说明、NPU/TBB-debug 剔除、文档路径 nit）。
修复：VBS 每启动时间戳日志 + 保留 5 份旧日志+当前日志（稳态 6 文件；DeleteFile 加 On Error 守卫跳过被持日志）+
`cmd /d /s /c` 全引号；verify 增含空格路径启动、`/api/backend/restart`
往返、loader 日志 loaded-model 断言、iGPU 隔离启动；driver 构建输入 apps/（backend-cpp|ime|server|web）比对基线
82b79f5（不一致 throw；run14 首跑即被 HEAD=98927fa 触发修正）、checksum OK 数 == 内容文件数断言、
gguf 路径 New-Item 守卫、OV NPU/TBB-debug 剔除；build-full-package.ps1 退役 throw。
run15 死于 restart 端点需 `<dataDir>\runtime\backend-launch.txt`（verify 补写）；run16 死于
`[pscustomobject]` 新增属性（SpacedPathLaunch 预声明修复）；run16 已证空格路径启动 + restart 往返 +
loaded-model 断言全绿（43305，successor 35152）；run17 死于 dual 切换验证未传 `-ExpectLoadedModel`
（断言拿默认 CPM5 比 MNN 加载日志；修复后 run18 全链）。

复现：`pwsh -NoProfile -ExecutionPolicy Bypass -File scripts/build-release-matrix.ps1`
（全量：构建+回归+打包；`-SkipBuild -SkipTests` 复用已验证产物；`-SkipArchive`/`-SkipVerify` 分阶段）。

## 已知噪声

- **0.8.0/live 覆盖安装遗留**：`install.ps1` 以 `Copy-Item` 合并，升级覆盖时在 `backend\` 遗留
  `ggml-cuda.dll`、`cudart64_13.dll`、`cublas64_13.dll`、`cublasLt64_13.dll` 与旧模型文件——「无 CUDA」
  仅对全新安装成立；本任务不实现清理逻辑（评审 r1 P2-5）。
- zstd 归档非确定性：同一暂存树逐次重归档大小/SHA 漂移（mnn.7z：run8 253,351,926/`4f58507e…`、run9 …927/`6ae57c8a…`、
  run11 …923/`0b7424d8…`、run12 …053/`2e155dcc…`、run13 …122/`8405f22f…`、run17/18 ≈…22x/`c066a553…`、run19 …551/`2839e166…`；
  **run19 220,773,551/`2839e166…7e58` 为准**；cpm5/dual 同理以 run19 为准）。
- 验证收尾 `Remove-Item` dataDir 偶发 `.gclock` 锁报错（cosmetic，已加 `-ErrorAction SilentlyContinue`）。
- `test/mem_load.cpp` C4456 遮蔽（首 decl L472、遮蔽 decl L480）在 `/WX` 下阻断构建，以 `/wd4456` 抑制
  （全局 flag；产品 TU 经 `cl /Zs /W4 /we4456` 核验 0 命中，见「构建口径」）；
  apps/backend-cpp 不在 M17 scope，已报 tower finding 建议改名 `t0` 后撤销抑制。

## Follow-ups

- live 安装（PF、UAC）留待用户实机执行。
- `mem_load.cpp` 遮蔽改名（撤 `/wd4456`）：见 tower finding `20261216-release-model-matrix-bug-mem-load-cpp-c4456-shadow-breaks-global-w4-wx-backend-builds.md`。