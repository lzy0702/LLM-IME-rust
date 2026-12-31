# GUI 取消链 live 验证资产与方案（M23 gui-cancel-live-assets）

日期：2026-12-15（北京时间）。Mission M23，分支 `feat/gui-cancel-live-assets`（worktree wt-23，base main `e8cb94b` = M21 merge `e8cb94bb5eeccd7e7998e73131f723305173e046`）。
前置报告：`docs/deployments/2026-12-15-gui-tail-spike-fix.md`（M21）、`docs/deployments/2026-12-14-gui-latency-live-diagnosis.md`（M20）。

## 1. 背景与目标

用户原话要点：M21 已合并 `e8cb94bb…`，真实 Backend 回归与 CTest 13/13 通过，取消修复只改善部分 p99/max；用户优先削峰；之前允许专用测试宿主，但**本次 live 部署必须等主会话收到明确许可**。准备**后端-only 验证资产**：保留 live 前端与 CPM5 模型/上下文/提示词配置，**原 DLL 不动**。M22 词库阈值等待用户决定，不影响本离线资产准备。

M23 四项任务：① 离线构建 M21 后端 Release 资产并核验 AVX2 基线/运行时分派、测试与 SHA256（不引入新模型或配置变化）；② 准备 live 快照/部署/健康验证/回滚脚本（校验进程/文件所有权、保留用户数据与 CPM5 配置、失败显式非零）；③ 准备一次受控真实输入验证方案（取消链 p95/p99/max、>100ms 比例、候选一致性、用户体感、DWM 等不可测边界）；④ 仅提交离线资产与文档并保持等待用户许可（不替换 live 后端、不改 HKCU/env、不启动测试宿主、不触发 UAC）。

## 2. 离线构建与核验（T1，北京时间 2026-12-15 07:17–07:19）

构建驱动：`scripts/diagnostics/m23-build-assets.ps1`（新）。基线 = wt-23 HEAD `e8cb94b`（== main，manifest `sourceCommit` 记录）。注入沿用 M21 口径：VsDevCmd VS2022 Enterprise 钉扎（MSVC 14.44.35207）+ VS cmake/ninja；共享 `.tools` = wt-21 M21 树（stub `ggml-openvino.lib`（10 导出）与 PF `ggml-openvino.dll`/`OpenCL.dll` 已在位，零写入）；`-DCMAKE_BUILD_TYPE=Release -DCMAKE_CXX_FLAGS="/utf-8 /arch:AVX2"`、OPENVINO=ON/CUDA=OFF；ime 树注入 `-DLLM_IME_TEST_MODEL=<Q4_K_M> -DLLM_IME_TEST_ASSETS=<PF assets>`（取消回归真实栈门）。构建 07:17:43–07:18:00 builds OK（backend + ime 双树）。

| 核验项 | 结果（日志 `.local/m23/build.log`） |
| --- | --- |
| AVX2 基线 | 双树 CMakeCache `CMAKE_CXX_FLAGS:STRING=/utf-8 /arch:AVX2` assert PASS ×2 |
| 运行时分派 | `ime_probe <Q4_K_M> cpu` → `device: cpu [CPU (ggml runtime ISA dispatch)]`、`loaded: n_vocab=130560 n_ctx=4096`、`probe: OK` exit 0（device.cpp SelectDevice 命名 + ggml-cpu 运行时 ISA 分派；AVX2 仅为后端编译基线） |
| PF DLL 兼容（exe-only 前提，原 DLL 不动） | dumpbin 导出名集覆盖：PF(Dec 13) ⊇ 新(Dec 15) —— llama.dll n=240、ggml.dll n=16、ggml-base.dll n=697、ggml-cpu.dll n=64、ggml-openvino.dll n=10、OpenCL.dll n=123 全 PASS；干净目录（新 exe + PF 6 DLL + PF openvino PATH）probe OK exit 0 |
| backend 套件（Q4_K_M + PF assets + cpu） | ime_settings_test / ime_context_test / ime_dict_test / ime_cand_test / ime_chat_template_test 全部 built + exit 0（07:18:03–07:18:15） |
| ime CTest | **13/13 100%**，#13 `llm_ime_cancellation_tests` Passed 12.87s，总 55.06s（与 M21 清洁跑一致；`.local/m23/ctest.log`） |
| SHA256 | 后端资产 `llm_ime_backend.exe` = `9DC0B538B9396AFE5761C2EBB08095FAE5860336384DE50515D1B058F74E0D12`（948224B）；清单 `.local/m23/asset-manifest.json`（sourceCommit/flags/model/assets/全部 DLL 与前端 DLL 状态）+ `.local/m23/checksums.txt`（exe + 6 runtime DLL + LlmIme.dll 共 8 条） |
| 验证期诊断前端 DLL | ime 树 `apps/ime/build-m21/LlmIme.dll` = `ADD221596299CDF40C74ED1CBC069147F80400421346EF48C2349D585EDE5C97`（799744B；e8cb94b 源含 v10 5s 进程内 dump timer，text_service.cpp:896 `kLatencyDumpTimerId`/WM_TIMER→DumpNow） |

不引入新模型/配置：模型 = live 同路径 `model-prep/MiniCPM5-1B/gguf/MiniCPM5-1B-Q4_K_M.gguf`（688065920B，只读）；assets = PF `backend/assets`；launch env 全部只读引用。

## 3. 部署/健康/回滚/快照资产（T2）

四个新脚本（`scripts/diagnostics/`，全部 ASCII、Assert-Step 显式断言、失败非零退出、北京时间戳）：

| 脚本 | 职责（r1 返工后） |
| --- | --- |
| `m23-live-snapshot.ps1` | live 快照（backend 中心，补 M20 `snapshot-live-state.ps1` 前端中心视角）：PF 文件哈希（exe/6 DLL/前端 DLL/checksums.txt/launch env）、会话数据（backend-launch.env、settings/user-words、discovery、ov-cache、诊断日志）、CPM5 模型状态、后端进程（pid/path/start + **所有权** vs PF exe 路径）、HKCU COM 覆盖 + profile 状态 → JSON（默认 `llm-ime-verify\gui-cancel\snapshot-live.json`） |
| `m23-live-deploy.ps1` | **fail-closed** 部署（r1 P1-1/P1-2）：前置检查全部通过才进入变更——manifest/源哈希/快照子进程（显式 `-PfRoot/-SessionsDir`，P2-3）/redeploy 门（已有 deploy-state 拒绝盲目重部署，`-Redeploy` 显式放行）/备份槽/**scoped 所有权**（当前 session + discovery 目标；foreign 拒绝而不停止）/discovery 目标身份（PID 复用守卫）/vbs → 变更序：**备份（槽版本化：`pre-m23` 永不覆盖；槽1存在且 ≠ live 且无 state → 拒绝；`-Redeploy` → `.pre-m23.r<N>.exe`，历次基线全保留）→ 最小回滚状态持久化（phase=backed-up，先于覆盖）→ scoped 停止（停前重核 pid+Name+ExecutablePath+CreationDate）→ 覆盖 PF exe（提权）** → 短窗口 strict post 断言（exe == manifest；6 DLL/前端/PF env/会话 env/settings/user-words == pre）→ vbs 重启 + **instanceId 判 fresh**（P2-1，非仅 PID）→ health（显式路径）→ phase=deployed；**失败路径保留 backed-up 状态**（回滚输入始终存在） |
| `m23-live-health.ps1` | 健康验证（r1 P2-1/P2-2）：**当前 session 唯一后端实例**（多实例拒绝）+ discovery pid == 该实例 + exe == PF 路径 + **startedAt/instanceId 前缀/文件 mtime × 进程 CreationDate 交叉校验**（PID 复用安全）+ HTTP `/api/ime/health` 200（专属端点；裸 `/health` 落 SPA catch-all，web_dist 缺失即 503）+ 命名管道 + exe 哈希 == 期望（参数或 deploy-state）+ 包不变量 strict（前端 DLL/PF env/CPM5 模型大小）+ **用户数据演进容忍**（settings/user-words = 合法 JSON + 记录当前哈希，验证期真实输入学习不假失败）+ CPM5 配置（`-ExpectDevice` 可指定，selftest 用 cpu） |
| `m23-live-rollback.ps1` | **fail-closed** 回滚（r1 P1-1/P1-3/P2-2）：前置——deploy-state 字段/备份双哈希（== backupSha256 == preExeSha256）/**current live == deployedSha256（外部更新拒绝，`-Force` 显式放行）**/scoped 所有权/discovery 身份 → 变更——verified stop → 恢复备份 exe → 包不变量 strict 复断言 + **用户数据演进容忍**（最新数据保留，不恢复旧副本）→ vbs 重启（instanceId 判 fresh）+ health（期望 = pre-deploy 哈希，显式路径）→ **rollback-state 不可静默覆盖**（`.prev-<ts>.json` 归档） |

实测（离线阶段，后端当前未运行）：
- snapshot 07:19:14 exit 0（r1 后 07:48 复跑仍 exit 0）：live exe `7EBB373213F8952B4E16E1D48B9B09C729111A273E29A8850B8276D93D6AD94C`（941568B）、前端 DLL `C50626AD…469C`（748032B，== M20 快照）、procs=0、discovery pid 22748（mtime 00:08:21，stale）、pipe `\\.\pipe\llm_ime_s1`、会话 env = igpu/PROMPT_DEDUP=1/CPM5 Q4_K_M、profileEnabled=True、HKCU 覆盖 absent、effective=PF。
- health dry-run（r1 后版本，07:48:21–23）：PASS 9 / FAILURES=4 **全部为"后端未运行"类**（session 唯一实例 n=0、health 200 连接拒绝、pipe 缺失、期望哈希无 deploy-state），配置/保留/CPM5 类断言全 PASS，exit 1 —— 部署前基线符合预期。
- deploy/rollback 本轮不执行（live 阶段，等许可；UAC 提权运行）；离线验证走 §3.1 selftest。

### 3.1 返工 r1（评审 p1-3items → fix-then-merge，reviewedCommit `b00d458`）

评审：`.tower/comms/reviews/review-feat-gui-cancel-live-assets-gui-cancel-assets-review-r1.md`（tower 指令 07:33 转达）。P1×3 + P2×3 全部落地：

- **P1-1 fail-closed + scoped stop**：deploy/rollback 前置检查（manifest/源哈希/快照子进程/redeploy 门/备份槽/scoped 所有权/discovery 身份/vbs）全部通过才进变更，任一失败立即 exit 1；停止范围 = 当前 session 实例 + discovery 目标（非机器范围进程名），foreign 拒绝而不停止；停前重核 pid+Name+ExecutablePath+CreationDate（PID 复用守卫）。
- **P1-2 备份/状态序与版本化**：备份 live exe → 验证哈希 → **最小回滚状态持久化（phase=backed-up，先于覆盖）** → 停止 → 覆盖；`pre-m23` 槽永不覆盖（幂等重试=哈希一致复用；槽1 ≠ live 且无 state → 拒绝；`-Redeploy` → `.pre-m23.r<N>.exe`，历次基线全保留）；失败路径保留 backed-up 状态（回滚输入始终存在）。
- **P1-3 外部更新拒绝**：rollback 恢复前断言 current live == `deployedSha256`，不匹配非零退出，仅显式 `-Force` 放行。
- **P2-1 唯一实例 + 交叉校验**：health 要求当前 session 唯一后端实例；discovery pid/instanceId 前缀/文件 mtime × 进程 CreationDate/startedAt 交叉校验；deploy/rollback 重启 fresh 判据 = **新 instanceId**（非仅 PID）。
- **P2-2 用户数据演进容忍**：deploy 短窗口（后端停止跨窗）strict；health/rollback 长期 = 合法 JSON + 记录当前哈希（验证期真实输入学习不假失败），最新数据保留不恢复旧副本；包不变量（前端 DLL/6 DLL/PF env/模型大小）仍 strict。
- **P2-3 显式路径传递**：deploy→snapshot/health、rollback→health 显式传 `-PfRoot/-SessionsDir/-StateDir`；SessionsDir 默认从 backend-launch.txt[3] 解析。

返工期间修复的自身 bug：① `[string]$Manifest` 参数 + `$manifest` 同名赋值强转回 String（改名 `$manObj`）；② snapshot 无显式退出码（新 `-File` 进程 `$LASTEXITCODE=$null` → 检查恒 FAIL；加 `exit 0`）；③ `/health` 无专属路由（SPA catch-all，web_dist 缺失 503）→ `/api/ime/health`；④ selftest 跨 run/跨 case 中止残留假后端（异树路径 → foreign 级联）→ `Stop-AllBackends`（开头 + E1/A2 前）。

**离线失败注入 selftest**：`scripts/diagnostics/m23-deploy-selftest.ps1` —— 唯一临时目录树（fake PF/sessions/state + 真实构建 exe，无 live 写/无 UAC/无真实重启），r1 17 case 全 PASS（07:47:37–07:48:03，`.local/m23/selftest.log`）：D1-D6 负 gauntlet（缺 manifest/错源哈希/缺源 exe/缺 live exe/foreign 进程/错备份，严格负对照 = exit 码 + 无变更效应）、P1 部署成功 + 自定义路径达子脚本、D7 盲目重部署拒绝、D8 `-Redeploy`（state 归档 + 备份版本化 + 原备份保留）、B1 中断保留 backed-up、B2 外部更新拒绝→`-Force` 恢复、B3 rollback-state 归档、C1 PID 复用、D9 launchTxt[3] 解析、E1 双实例唯一性拒绝、A2 真后端健康 + 用户词演进容忍/损坏拒绝、P0 Parser 0 错误 ×6。

### 3.2 返工 r2（评审 p1-2items → fix-then-merge，reviewedCommit `cbb3748`）

评审：`.tower/comms/reviews/review-feat-gui-cancel-live-assets-gui-cancel-assets-review-r2-r1.md`。

- **P1-1 清理边界**：`Stop-AllBackends`（机器范围强杀）→ `Stop-RegisteredFakes`：仅停 `Start-FakeBackend` 登记 PID 且 pid+Name+ExecutablePath+CreationDate 复核通过者（复用守卫：身份不符保留）；前轮残留按 `%TEMP%\m23-selftest-*` 路径模式（测试自有）停；foreign 保留不停。开头守卫：非测试后端在场 → **拒绝运行**（exit 2）而非停止。全部 case 包 try/finally，finally 内清理。**F1 负对照**：未登记 foreign 后端（树外 `m23-foreign-*`）被 deploy 所有权拒绝（exit 1）且穿越 finally 清理存活（日志实证 preserved），case 级收尾终止。
- **P1-2 原子状态**：deploy minimal/full 与 rollback-state 全部「同目录 tmp 写入 + 回读校验 + `Move-Item` 原子替换」；minimal 写失败发生在归档**之前** → 旧 deploy-state 零触碰；归档后 promote 失败 → 归档移回；full 写失败 → minimal `backed-up` 保留（回滚输入完整）；rollback-state 同型（tmp+校验+归档+promote+移回）。
- **I1/I2/I3 注入**（RootG 树）：I1 minimal 写失败（`.min.tmp` 目录占位）→ 旧状态字节级一致 + 无归档窗口 + live 未动 + rollback 可用；I2 full 写失败（`.full.tmp` 占位，`-Redeploy`）→ state=minimal backed-up + 旧状态归档 `.prev-*` + live=deployed + rollback 可用；I3 rollback-state 写失败（`.tmp` 占位）→ restore 完成 + 旧记录完好 + 无新归档 + 移除占位后 rollback exit 0。
- selftest r2：**21 case 全 PASS**（最终轮 08:05:25–08:06:02，`.local/m23/selftest-r2.log`；实证日志：`cleanup: stopped identity-verified pid=…` ×3（登记规则停进程）+ 负对照 `non-test backend pid=60204 preserved through cleanup`）。r2 期间修复：I1 seed 前清登记残留（A2 假后端对 G 树为 foreign）、F1 移至 G 注入之后、I3 `rolledBackAt` 字符串→bool 转换、登记 CreationDate 改 CIM 源（与复核同源，Get-Process/CIM tick 差会致身份不符走树模式兜底）。

### 3.3 返工 r3（评审 p1-2items → fix-then-merge，reviewedCommit `4c52d76`）

评审：`.tower/comms/reviews/review-feat-gui-cancel-live-assets-gui-cancel-assets-review-r3-r1.md`。

- **P1-1 兜底删除**：`Stop-RegisteredFakes` 的机器范围路径扫描兜底（`%TEMP%\m23-selftest-*` 模式停进程）**彻底移除** → 登记制：仅停 `Start-FakeBackend` 登记（CIM 源 CreationDate）且 pid+Name+ExecutablePath+CreationDate 复核通过者；未登记/身份不符/其他轮次进程一律保留并仅报告（`UNREGISTERED backend preserved` 日志）。开头守卫严格化：机器范围**任何**后端在场 → exit 2 拒绝运行（无路径模式宽容）。负对照：**N1** 树内未登记 foreign（`$Root\N1-foreign`）保留 / **N2** 登记但 CreationDate 故意错误 → 身份复核保留 / **N3** 并发轮次树（`m23-selftest-parallel-*`）未登记保留——清理无任何路径分支，兜底不复活。
- **P1-2 File.Replace 原子性**：deploy minimal/full 与 rollback-state 全部改「tmp+回读校验 → `[IO.File]::Replace(tmp, canonical, .prev-<ticks>归档)`」单步原子交换（首次无 canonical 才 Move）；post-archive/pre-promote 窗口消除——任意中断点 canonical 保持最后一个有效状态（Replace 失败 → canonical 原样 + tmp 删除）。注入：**I4** 锁 canonical（FileShare.ReadWrite 挡 DELETE 不挡读）→ deploy exit 1 + canonical 字节级一致 + 有效 JSON + 无孤儿 tmp + rollback 可用；**I5** rollback-state 同型（restore 完成 + 记录完好 + 无新归档）。I1 断言改「注入前后 prev 计数不变」（seed full 更新合法产生归档）。
- selftest r3：**26 case 全 PASS**（最终轮 08:24:00–08:24:41，`.local/m23/selftest-r3.log`；负对照日志：`non-test backend pid=50452 preserved through cleanup`）。r3 期间修复：I1 过时断言（级联 I2/I3）、I4/I5 锁 share（None→ReadWrite，挡 DELETE 不挡读）、I4/I5 次序（移至 F1 前——F1 的 fo 存活至 finally，会被 G 树 rollback 的 scoped ownership 当 foreign 拒绝）。

事实备案（r5 历史/当前分列）：部署前（≤22:04）live exe `7EBB3732…` ≠ 仓库包 `llm-ime-0.8.0-x64-full` exe `f4a8afa3…`（PF 安装后有更新，PF 根 checksums.txt 已含 7EBB3732）→ 回滚基线 = `pre-m23` 备份（7EBB3732…）；**当前 live exe = `9DC0B538…`（22:04:36 部署）**。

## 4. 受控真实输入验证方案（T3）

前提：用户许可 → （提权）`m23-live-deploy.ps1` → `m23-live-health.ps1` 全 PASS。

1. **诊断前端（PF 文件不动）**：`set-com-clsid-override.ps1 -Mode Set -DllPath <wt-23>/apps/ime/build-m21/LlmIme.dll`（ADD22159…，含 v10 timer）——HKCU 覆盖、新进程生效；验证后 `-Mode Clear` 恢复。（`run-v10-capture.ps1` 的硬编码 `$DiagnosticsDir/LlmIme.dll` 已不存在，本轮按 run-v10-capture 模式直接走 override + 启动器。）
2. **启动器 env（run-v10-capture 模式）**：启动 `dedicated-host.ps1` 前置 `LLM_IME_LATENCY_DUMP=both` + `LLM_IME_DATA_DIR=<verify>\data-host`（settings/user-words 副本保真）+ `LLM_IME_PIPE=llm_ime_s1`（裸名，接 live 后端）；宿主 pid 记 pidfile 供回滚。M20 教训：`LatencyDumpModeFromEnv` static 缓存 → 必须 setx/覆盖生效后**新启动**的进程。
3. **宿主与输入**：`dedicated-host.ps1 -EventLog <verify>\host-events.log`（v10 timer 在 M23 DLL 内，5s 进程内落盘，无需外部 dump-monitor）或用户常驻记事本；用户硬件打字拼音流 5–8 键/秒 + 空格/数字选词 + 退格 + ≥2 轮焦点切换（M20 R3 矩阵；SendInput 不达 TSF 键击 sink，硬件键击唯一可达）。
4. **采集**：v10 5s 进程内 dump 落盘 → 保全 `data-host\diagnostics\frontend.log`（256KiB 滚动，首段保全 cp）→ `analyze-gui-latency.py <log> --json/--md`。
5. **指标与基线**：
   - **取消链**（cancelled 集合单列，analyzer `phases_cancelled`）：worker_round_trip p95/p99/max。M20 v10 基线：cancelled n=33、worker p50=72.53/p95=223.95/max=237.04ms（无 total 相位）。M21 修复目标 = 被取消请求解码尾巴；M21 离线 R3/R4：cancel 回放 OFF p99/max=197.61 → ON=188.13（n=27）、37B 长键 max −24%、hits ON=3/OFF=0。
   - **current 链**：total/worker p99/max + `tail_current_over_100ms`（>100ms 比例）。基线：total p50=24.284/p95=89.670/p99=245.832/max=355.266ms、worker p99=240.123/max=345.009ms、10/292 >100ms。
   - **候选一致性**：部署后 exe 走隔离回放（`start-replay-backend.ps1 -Form pf -ExeDir "C:/Program Files/llm-ime/backend" -Device igpu -PipeName llm_ime_m23 -Port 40021 -DataDir <wt-23>/.local/m23-replay-data`，父 shell `LLM_IME_CANCEL_TRACE=1`）→ `replay-tail-latency.py --scenario fingerprint|cancel --pipe llm_ime_m23 --port 40021 --out <csv>` → `compare-replays.py fingerprint <M21离线ON.csv> <部署后.csv>`：top1/count mismatch=0 期望（M21 离线 416 行 mismatch=0）+ 逐键分层 + cancel_hits（backend-replay.log；live vbs 隐藏启动无 stdout → trace 面 = 隔离回放后端）。
   - **用户体感**：tower 主观询问（对比 v10"没有卡顿"反馈）+ 日志 `show=1`/candidates/无 error 行。
6. **判读口径（削峰，沿用 M21 R1–R4 限定语）**：取消链 p99/max 下降 + 逐键长尾缩短；current >100ms 比例不升；候选 top1 mismatch=0；体感不回退。p50/p95 小样本噪声带 → **不宣称全面削峰**。
7. **不可测边界**：EndDraw 之后 DWM 合成→扫描线（M20 同）；KeyDown 之前硬件→TSF 投递；真实键击流 ≈ 合成回放近似（v10 逐键 keys 未落盘）；首推理 warmup 一次性（CPU 500ms/igpu 237–268ms）；igpu ov-cache 热（sessions\1\ov-cache）→ 首轮快于冷启动；消息窗 DumpNow 盲点由 v10 timer 消除（DLL 内 5s 落盘）。

### 4.1 live 轮执行记录（北京时间 2026-12-15 22:04–22:15）

- **部署/健康**：提权 `m23-live-deploy` exit 0（22:04:36；exe 7EBB3732…→9DC0B538…、备份 `pre-m23` 941568B、保留项全 == pre、后端 6088、phase=deployed）；提权 `m23-live-health` exit 0 全 PASS（22:05:12）。非提权 standalone health 的 FAIL = 提权后端 ExecutablePath/pipe DACL 伪影（提权证据为准）。
- **宿主轮**：`run-v10-capture`（override=build-m21 `LlmIme.dll` ADD22159…；宿主 pid 23296；env both + `gui-latency\data-host` + 裸名 `llm_ime_s1`）；TSF attach 22:09:11（gotfocus → text len 5→21 用户真实输入）；5s dump id 28–51（n=24）+ chain 42 行保全为 `frontend-m23-live-01.log`（sha256 0cd624e0…326d3；256KiB roll 后本轮段；首行 22:11:29+08 gen=754 current）+ `host-events-m23-live-01.log`（sha256 c2a55ab0…4e07，tail 22:13:30）。
- **分析**（`analyze-gui-latency.py` → `analyze-m23-live.json/md`）：pooled 40 = current 32 + cancelled 8。current worker_round_trip p50/p95/p99/max = **46.468/106.300/173.046/173.046 ms**；total（keydown_to_enddraw）= 52.098/111.854/178.418/178.418 ms；>100ms **5/32**（worker 主导 5，top gen=827 total 178.4ms）；cancelled n=8 worker p50/p95/max = 109.881/169.031/169.031 ms（无 total 相位）。基线对照（M20 v10，n=292/33）：worker p99 240.123→173.046、max 345.009→173.046；total p99 245.832→178.418、max 355.266→178.418；cancelled p95 223.950→169.031、max 237.035→169.031 → **尾部（p99/max）下降实证**。**未满足判据（r5 P2-1）**：>100ms 比例本轮 5/32 = **15.625%** vs M20 10/292 = **3.425%**（比例上移，§4「current >100ms 比例不升」未满足）；同一分析器口径 current worker p95 82.510→106.300ms、total p95 89.670→111.854ms 均上移（p95 带判据未满足）。p50 上移（worker 2.551→46.468）与上述比例/p95 上移同受输入组合差异（本轮短突发 + Alt+Tab，长完形占比高）+ n=32/8 小样本限定 → **不概括本轮为全部削峰判据通过**（维持 M21 限定语）。**体感（r5 P2-2）**：本轮未采集到可归属的真实用户体感（输入轮后用户回复"完成"，主观询问未发出）→ **未采集/该判据未评估**，不以旧版本体感代入。**DWM 合成/KeyDown 前 TSF 投递仍未测（不列为已测）**。candidates op 行 n=71 p50=37/max=361（本轮输入组合；M20 基线 p50=45/max=516）；top1 文本不入 dump → 候选一致性以 M21 离线回放 top1 mismatch=0 为参照。
- **收尾**：`rollback-v10-capture` exit 0 全断言（22:13:47：宿主 23296 停（身份校验）、override=PF C50626AD…、env 删除、WM 广播、profile enabled、前端 sha/size == 期望、HKCU absent、health 200）；user-words 合法演进保留（20622→20944B、22:11:37、sha256 15AE430B…、valid JSON，未恢复旧副本）；提权 health 复跑全 PASS（22:15:32）——首跑 unique FAILURES=1 = quit-for-update Reenable 爆发 straggler（38096/13268，22:13:46，PF 路径）停后复跑通过（6088 保留）；RunAs `-PassThru` ExitCode 伪影一次（22:14 跑 HEALTH_EXIT=0 而日志 FAILURES=1 → 以日志为准）。
- **证据路径（r5 P2-3 修正）**：`gui-cancel/{preserved-m23-live-checksums.txt,discovery-m23-live.json,deploy-state-m23-live.json,live-deploy-m23.log,live-health-m23.log,rollback-v10-m23-live.log}`（rollback-v10 22:13:47 逐条断言原始输出保全副本，sha256 23bd1bada…62ed，已并入 preserved checksums）；final/final2 提权 health 日志实际路径 = **wt-23 `.local/m23/{live-health-final.log,live-health-final2.log}`**（非 gui-cancel）；`gui-latency/{frontend-m23-live-01.log,host-events-m23-live-01.log,analyze-m23-live.json,analyze-m23-live.md}`。

## 5. 边界与残留

- exe-only 部署前提 = PF DLL 导出覆盖 + 运行时加载验证（§2）；若后续 llama 树再变需重验。
- stub `ggml-openvino.lib`/OV 工具链缺失残留同 M21 §5（ggml-openvino 未重编，PF dll 内置形态 vs worktree 导入形态差异已在 M21 §4.2 归因）。
- 后端状态（r5 P2-3 历史/当前分列）：部署前（≤22:04）pid 22748 dead、discovery stale（mtime 00:08:21）、无后端进程；**当前终态 = pid 6088**（22:04:32 vbs 重启，instanceId 6088-1797343475935）health 200 + 唯一实例 PASS（22:15:32 final2；straggler 38096/13268 已停）。
- 验证期 COM 覆盖 + env 均为 HKCU/进程级，PF 文件与 HKLM 注册零改动；回滚 = `-Mode Clear` + exe 回滚。
- M22 词库阈值独立（用户决定），不阻塞本资产。

## 6. 产物与复现（北京时间）

- 脚本（本轮新增，入 Git）：`m23-build-assets.ps1`、`m23-live-snapshot.ps1`、`m23-live-deploy.ps1`、`m23-live-health.ps1`、`m23-live-rollback.ps1`、`m23-deploy-selftest.ps1`（r1 返工 + 失败注入）。
- 离线产物（不进 Git）：wt-23 `.local/m23/{build.log,ctest.log,ime_*.log,asset-manifest.json,checksums.txt,pfdll-compat/,selftest.log,selftest-r2.log,selftest-r3.log,snapshot-r1.log,health-r1.log}`、构建树 `apps/{backend-cpp,ime}/build-m21`、临时注入树 `%TEMP%\m23-selftest-*`；verify 目录 `<verify-root>\gui-cancel\snapshot-live.json`（deploy/rollback 阶段追加 `snapshot-pre-deploy.json`/`llm_ime_backend.exe.pre-m23(.r<N>.exe)`/`deploy-state.json(.prev-*.json)`/`rollback-state.json(.prev-*.json)`）。
- 时间线：07:17:43–07:18:00 双树构建 OK → 07:18:00–07:18:15 AVX2/probe/PF 兼容/套件全 PASS → 07:19:10 ctest 13/13 + manifest/checksums → 07:19:14 snapshot exit 0 → 07:19:40–43 health dry-run（r0 版本）→ **r1**：07:33 评审 p1-3items 转达 → 07:35–07:47 deploy/rollback/health 重写 + selftest 五轮迭代（修 $manObj 强转/snapshot exit 0//api\/ime\/health/残留清理）→ 07:47:37–07:48:03 **selftest 17/17 PASS** → 07:48:21–23 snapshot/health dry-run 复跑（exit 0 / FAILURES=4 全后端未运行类）→ **r2**：07:57 评审 p1-2items 转达 → 08:00–08:06 登记式清理/拒绝守卫/原子状态写 + selftest 四轮迭代（修 I1 seed 残留/F1 次序/I3 bool 转换/CIM 登记源）→ **selftest r2 21/21 PASS**（08:05:25–08:06:02；含 F1 foreign 存活负对照 + I1/I2/I3 状态写注入 + 登记规则 identity-verified 停进程实证）→ **r3**：08:12 评审 p1-2items 转达 → 08:15–08:25 登记制清理（兜底删除）/严格守卫/File.Replace 单步原子交换 + selftest 三轮迭代（修 I1 过时断言/I4-I5 锁 share/I4-I5 次序）→ **selftest r3 26/26 PASS**（08:24:00–08:24:41；N1-N3 存活负对照 + I4/I5 Replace 失败注入 + 拒绝运行守卫实证）→ **live 轮**：22:04:04 重快照 → 22:04:36 提权 deploy exit 0 → 22:05:12 提权 health 全 PASS → 22:05:38 宿主 23296 起（override=ADD22159…）→ 22:09:11 attach + 用户真实输入 → 22:09:37 dump 增长实证 → 22:13:31 保全（dump 28–51 + 哈希）→ 22:13:47 rollback-v10 全断言（宿主停 + 撤覆盖）→ 22:13–22:15 analyze（§4.1）→ 22:15:32 提权 health 复跑全 PASS（straggler 清理后）。
- 复现命令（worktree 根）：
  - 构建+核验：`pwsh -NoProfile -File scripts/diagnostics/m23-build-assets.ps1`（-SkipCtest/-ToolsRoot/-Model 可选）
  - 快照：`pwsh -NoProfile -File scripts/diagnostics/m23-live-snapshot.ps1`
  - 部署（提权）：`pwsh -NoProfile -File scripts/diagnostics/m23-live-deploy.ps1`（-Redeploy 显式重部署；失败路径保留 backed-up 状态）
  - 健康：`pwsh -NoProfile -File scripts/diagnostics/m23-live-health.ps1`（-ExpectDevice 非 live 树用）
  - 回滚（提权）：`pwsh -NoProfile -File scripts/diagnostics/m23-live-rollback.ps1`（外部更新拒绝，-Force 显式放行）
  - 离线失败注入 selftest（无 live/无 UAC）：`pwsh -NoProfile -File scripts/diagnostics/m23-deploy-selftest.ps1`
- **状态：r3 返工完成（selftest 26/26）；live 轮部署 + 真实输入轮 + 保全分析 + 撤覆盖 + 复查完成（§4.1；体感未采集/判据未评估，r5 P2-2）；r5 返工（P2×3：判据未满足明示 + 体感未采集 + 证据路径/rollback 索引/§5 历史当前）完成，提交后请求独立复审。**