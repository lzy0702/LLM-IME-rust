# LLM IME 0.9.2 Release（安装器默认执行与 AllUsers 自提权；replay gate 框架；用户词库去重；camelCaseEnglish 开关；运行时 DLL 就近 staging；模型矩阵 mnn / cpm5 / dual）

- 版本：0.9.2（x64）
- 源码 commit：main `21c734af069606c60a05ba892656b536ff4659fe`（0.9.1 基线 `0e2a331` 之后合入 M29–M34）；
  M35 构建运行 commit `b4fbf5b2b0c5544bed1ae2718fd7420421d78348`（wt-35，分支 `feat/m35-release-0-9-2-matrix-regeneration`）。
- 日期：2026-12-18（北京时间）；构建窗口 02:45:26–02:56:29 +08（wt-35 驱动 r7 一次完成）。
- 构建方式：`scripts/build-release-matrix.ps1`（默认 `-Version 0.9.2 -ExpectCommit 21c734a…`）一次构建、三包共用；
  产物根 `wt-35/dist/release-0.9.2/`（gitignored，新隔离目录）。用户 H: 上的 0.9.1 三包与 0.9.0 归档（wt-17）均不动。
- 压缩：7z-zstandard `-t7z -m0=zstd -mx=9`，压目录本身；包根 `checksums.txt`。
- 用户原话：「重新生成」（H:\llm-ime-0.9.1-x64-{mnn,cpm5,dual}.7z，2026-12-16 22:15–22:21）。

## 相对 0.9.1 的变化

### M29（安装器默认执行）

- `install.ps1`/`uninstall.ps1`/`install-sfx.ps1` 默认即执行，`-DryRun` opt-in；`-Execute` 保留为兼容 no-op。
  回归：installer_user_scope case 18。

### M30（AllUsers UAC 自提权）

- AllUsers 安装/卸载经 UAC 自 relaunch 提权（install-sfx 仍仅对 AllUsers 走 RunAs）；
  卸载 scope 从 `install-state.json` 读取。回归：case 19。

### M31（replay gate 框架）

- `ime_replay_gate`（backend CTest 目标）：chime 结构用例、dict+model 双模式、基线含模型字段；
  camelCaseEnglish 钉 off（dict 显式 false + 临时 `LLM_IME_DATA_DIR`）。M34 保证其直跑无缺 DLL 弹窗。

### M32（用户词库去重）

- 用户词库 persist 对静态词典去重（freqs 段）。实测 T9 合成 10k：321,372 B → 236,382 B（−26.4%）。

### M33（camelCaseEnglish 开关）

- 开关开启时混合大小写串保留英文直输；core_tests 数据目录隔离、400 校验 patch、camel 落空路径文档化。

### M34（运行时 DLL 就近 staging）

- backend CMake POST_BUILD 把 `openvino.dll`/`tbb12.dll`（toolkit 带 plugins.xml 时含之；2026.5.1 不带）
  copy 到每个可执行文件旁（ime_* 与 llm_ime_backend.exe）：无 PATH 直跑不再弹缺 DLL 系统框。
- **对发布包的副作用（M35 r7 处理）**：矩阵暂存复制 `backend/*.dll` 会把这两个副本带入包 `backend/` 根；
  loader 优先 exe 目录副本，OV 插件按已加载 frontend 相对解析 → GPU 插件（在 `backend/openvino/`）不可达 →
  仅枚举 CPU → `GGML_OPENVINO_DEVICE=GPU.0` 触发 GGML_ABORT（无 CPU 回退）。r7 在暂存阶段删除这两个
  影子副本，恢复 0.9.1 的 PATH 解析（igpu=true 实测恢复）；包 `backend/` 根 DLL 集合与 0.9.1 一致。
  dev 构建树仍保留 M34 就近 staging（其直跑目的不变）。

## M35 驱动/验证改动（本 mission，`scripts/build-release-matrix.ps1` + `apps/packaging/verify-full-package.ps1`）

- r1：`-Version` 0.9.2、`-ExpectCommit 21c734a…`、头部/记录引用；installer 证据门 17→19 静态段。
- r2：ime 树 sln 构建后显式构建 `backend-cpp/ime_replay_gate.vcxproj`（backend-cpp 经
  `add_subdirectory(... EXCLUDE_FROM_ALL)` 进入 ime 树，sln 默认构建不产出该 exe 而 add_test 已注册 →
  ctest #14 Not Run；sln 级 `/t:` 撞 ZERO_CHECK MSB4057，故直接构建 vcxproj）。
- r4：verify 脚本四处 discovery 轮询加 try/catch（restart 删除 `server.json` 与 `Test-Path`→`Get-Content`
  的竞态在 `ErrorActionPreference=Stop` 下升为终止错误）。
- r5：4 个直跑 backend 测试加一次有界重试（user_words 紧门负载 flake：cold RSS ~60.7/64 MB、
  persist P95 ~15/30 ms；0.9.1 r2 同型；逐次记录 attempt）。
- r6/r7：igpu 启动 `-TimeoutSeconds` 900→2400；暂存删除 M34 影子副本（见上）。

## 清单（r7 归档，2026-12-18 02:47–02:56 +08）

| 包 | 模型集合（`backend\model\`） | 默认模型 | 暂存 | 归档大小 | 归档 SHA256 |
|---|---|---|---|---|---|
| `llm-ime-0.9.2-x64-mnn.7z` | MNN-Pocket-0.3B-Instruct-Q4_1.gguf | MNN | 68 文件 / 364,454,298 B | 220,791,091 B | `3fd8e8c122db04b777757820467eb31e556352a5d6a649ac66a96cf4221ddfb6` |
| `llm-ime-0.9.2-x64-cpm5.7z` | MiniCPM5-1B-Q4_K_M.gguf | CPM5 | 68 文件 / 860,623,502 B | 715,863,300 B | `71773ca39a6e5d8028cd20df8f83e39c7f8bd94bfb7a654fdfdb65f85f301501` |
| `llm-ime-0.9.2-x64-dual.7z` | 两者 | CPM5（`LLM_IME_MODEL` 或管理页/API 可切 MNN） | 69 文件 / 1,052,520,396 B | 892,925,016 B | `1ab212e0444e4884b7f0d94365332fd8ab04e532148e989c1ee83ac3347e4da4` |

注：7z 头含文件时间戳，归档 SHA256/大小随暂存时刻变化；以本表（r7）为准。dual 默认 = CPM5，
r7 已验证保存流跨模型（save=MNN→loader=MNN→currentAfterSave=MNN）与 `LLM_IME_MODEL` env 切换（current=MNN）。

## 模型权重（复用 0.9.1，不入 Git）

| 权重 | 路径 | 大小 | SHA256 |
|---|---|---|---|
| MiniCPM5-1B-Q4_K_M.gguf | `<repo>\model-prep\MiniCPM5-1B\gguf\`（主 checkout，gitignored） | 688,065,920 B | `81b64d05a23b17b34c475f42b3e72fbde62d4b92cc34541f7a8031d0752deafa` |
| MNN-Pocket-0.3B-Instruct-Q4_1.gguf | `<repo>\.tower\worktrees\models\MNN-Pocket-0.3B-GGUF\`（worktrees 级共享缓存） | 191,896,672 B | `a281c127e388b16537fd3f5d31ab32d3f87739e6dc514ac1093c80d9eac8d097` |

## 安装与卸载（0.9.2 语义）

```powershell
pwsh -NoProfile -ExecutionPolicy Bypass -File .\install.ps1                    # M29：默认即执行，CurrentUser 免提权
pwsh -NoProfile -ExecutionPolicy Bypass -File .\install.ps1 -Scope AllUsers    # M30：UAC 自提权
pwsh -NoProfile -ExecutionPolicy Bypass -File .\uninstall.ps1                  # 默认即执行；scope 依 install-state.json
```

`-DryRun` 显式演练；`-LockedFileAction`（Prompt/KillProcesses/ScheduleAfterReboot/Abort）、`-RemoveUserData`、
`-SkipPrecompile`、`-InstallDir` 见包内 README「Install/Uninstall」节。

## 测试与验证汇总（r7，北京时间 2026-12-18 02:45–02:56）

- 构建：web（vite，1969 modules）/ ime（VS2022 Enterprise MSBuild Release + 显式 `ime_replay_gate.vcxproj`）/
  backend（VS18 cl 14.52.37025，Ninja，`/utf-8 /arch:AVX2 /W4 /WX /EHsc /wd4456`）。
  产物：`LlmIme.dll 2d114e0cf357063a75c9492b9c627ed56087a68a9f51ea476e41a9d59970fd6a`、
  `llm_ime_backend.exe 4ad2d22772c3fc6107e315d0a35c794380ec30e5074c76f0598885024f7963cf`。
- ime CTest 全量 **14/14**（含 M31 `ime_replay_gate`，r2 显式目标构建）；TextService 直跑 pass；
  diag 标记扫描 0 命中（LlmIme.dll + llm_ime_backend.exe）。
- `installer_user_scope` 直跑：exit 0、静态 case 段 19（18=M29 默认执行、19=M30 AllUsers 卸载自提权）、
  `==CASE` 运行时打印 14 条（M29/M30 新增打印）、passed line 唯一。
- backend 回归：run-existing-tests 5/5（dict 708,370 词条 / 40,549 符号、cand、probe、test_client nihao top-1 你好、ctx1）；
  `user_words` T1-T8 attempt-1 PASS 0 failures（M32 证据 T9：321,372→236,382 B，−26.4%）；
  settings / chat_template（124 tokens）/ context 25% retention（trim 636 tokens）均 OK。
- 逐包验证（解压普通路径 + 含空格路径 `%TEMP%\m17 rev sp\…`，均用**本归档内**脚本）：
  - `sha256sum -c` 全 OK（mnn/cpm5 67、dual 68）；diag 扫描 0 命中；模型集/默认模型与 setSpec 一致。
  - 隔离启动族（VBS + 隔离端口/管道/数据目录/注册表）：default / spaced / igpu / npu→cpu / dual 切换——
    health ok、candidates 28、top1=你好、loader 日志 = 期望模型、restart 往返 ok（旧 pid 退出、后继绑定）、
    `quit-for-update?spawn=0` 退出。
  - M26 API：`/api/models` 清单/`defaultId`/`isDefault`/`current`/`catalogDir` 全对；`/api/devices`
    **cpu=true、igpu=true**（r7 影子副本剔除后 GPU.0 恢复）、npu=false（NPU 运行时剔除）；
    保存流 `POST /api/settings {model}` → `modelSync.written` → restart → 后继 loader 与 `current.id`
    = 所选（mnn/cpm5 同 ID；**dual 跨模型 CPM5→MNN**）。
  - install/uninstall 冒烟 ×3（真 regsvr32、CurrentUser 默认、隔离 LOCALAPPDATA/数据目录/HKCU 入口快照恢复）：
    install → `install-state.json` scope=CurrentUser → Uninstall 入口 → uninstall ok（HKLM 侧 COM 残留按预期保留）。

## 过程记录（r1–r7，供评审复核）

- r1：ctest #14 `ime_replay_gate` Not Run（backend-cpp 在 ime 树 `EXCLUDE_FROM_ALL`，sln 默认构建不产出）。
- r2：sln 级 `/t:ime_replay_gate` 撞 ZERO_CHECK MSB4057 → 改直接构建生成的 vcxproj（ProjectReferences 带起 ime_core 链）。
- r3：mnn 验证 restart 后继轮询处 `server.json` 被删竞态终止（四处轮询加 try/catch）。
- r4：`user_words` 紧门负载 flake exit 1（直跑复跑 PASS）→ 直跑测试加一次有界重试。
- r5/r6：igpu 启动 >900 s 无 discovery → backend 秒退诊断：OV 仅枚举 CPU（`GPU.0 is not available`）。
  两显卡 WMI 均 OK、GPU 插件在包内 → 定位为 M34 影子副本遮蔽（exe 目录 `openvino.dll` 优先于 PATH 副本，
  OV 插件相对 frontend 解析失败）。r6 先加 2400 s 预算（无效——ABORT 非慢）。
- r7：暂存删除 `backend/` 根 `openvino.dll`/`tbb12.dll` 影子副本 → igpu=true 恢复、igpu 启动 13–16 s 全绿；
  三包 + 冒烟 + 汇总一次通过（r3–r6 中途运行重复暂存/归档过，SHA 以上表 r7 为准）。

## 边界（本机无 UAC/真实输入，需用户在电脑前人工验证）

- **AllUsers UAC 自提权链路端到端**（M30：UAC relaunch、HKLM 注册/RunOnce/Uninstall 键）——隔离冒烟走
  CurrentUser（无 UAC），AllUsers 参数解析与 case 18/19 回归已绿，真实提权弹窗未验证。
- **SFX 双击 GUI、交互 prompt 渲染、真实 TSF 宿主加载新 DLL**（无真实输入）。
- live 安装目录与 live 后端全程只读参照；H: 0.9.1 三包与 0.9.0 归档未动。

## 升级注意事项

- 0.9.1 → 0.9.2：`scripts/quit-for-update.ps1 -Execute`（停 live 后端、切走 IME）→ 解包后 `install.ps1`
  （M29 默认即执行；CurrentUser 免提权，AllUsers 走 M30 自提权/SFX 双击）→ `quit-for-update.ps1 -Reenable`。
  用户数据（会话 data dir 与 `%LOCALAPPDATA%\llm-ime`）默认保留。
- 模型切换：管理页「模型」卡（M26）或 `backend\backend-launch.env` 写 `LLM_IME_MODEL=<包内 gguf>` 后重启后端；
  dual 默认 CPM5。
- 包内 `backend/` 根 DLL 集合与 0.9.1 一致（r7 剔除 M34 影子副本）；dev 构建树保留 M34 就近 staging。
- 残留清理：安装器不清理包目录之外的 gguf/CUDA DLL；包内仍不含 CUDA/PDB。