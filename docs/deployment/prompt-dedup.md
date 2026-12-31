# LLM_IME_PROMPT_DEDUP 会话级启用记录（提示词去重）

- 任务：M11 enable-prompt-dedup（Tower worktree `wt-11`，分支 `feat/enable-prompt-dedup`，base `b858ead373d7f22c40b095a312fa6d454a7d7417`）
- 记录时间：2026-12-13 18:21 北京时间（UTC+8）；下文所有时间均为北京时间
- 状态：配置 ✓ 重启 ✓ 验证 ✓（health / nihao 候选 / 初始上下文减半 / 模型不变）；全程无 UAC，未触碰 apps/ime、已安装 DLL、模型与 assets

## 1. 动机与机制

用户明确指示设置 `LLM_IME_PROMPT_DEDUP=1`，并质疑重复提示词的价值。

- node 后端历史上启动时把系统提示词评估两次（`createImeEngine()` 与 `setPromptUserWords()` 各调一次 `initCtx()`），KV 上下文实际为两份提示词；C++ 后端为 parity 曾**默认同样评估两次并保留两份**（`apps/backend-cpp/src/backend.cpp`，行号已漂移）。设 `LLM_IME_PROMPT_DEDUP=1` 时只评估一次、上下文只保留一份。
- **2026-12-20 B3 起默认值已反转**：未设 `LLM_IME_PROMPT_DEDUP` 时默认单份注入（去重）；仅显式 `LLM_IME_PROMPT_DEDUP=0` 才复现历史的双份行为。
- 该变量仅在 `Backend::init` 读取进程环境变量，故**必须重启后端**才能生效。
- 生效链路：`start-backend-hidden.vbs` 先读包内 `backend\backend-launch.env`（cpu/40001），再读会话数据目录 `backend-launch.env`（后者覆盖前者）写入后端进程环境。
- 背景出处：`docs/backend-cpp.md`「node 差异根因」第 1 条（node 248 vs C++ 124，前后两半 token 完全相同）；`docs/generation-pipeline.md` C12 行（代价见 §5）。

## 2. 配置改动（唯一运行时文件改动）

`C:\Users\<user>\AppData\Local\llm-ime\sessions\1\backend-launch.env`（当前 Windows 会话的会话级配置）：

- 改前（20 B，LF、无 BOM，SHA256 `1E929CD77A2B5133B96C8D216E088026F85ED6A2D40FA8836008DE9AEC55C73B`）：

  ```
  LLM_IME_DEVICE=igpu
  ```

- 改后（43 B，同 LF/无 BOM，SHA256 `b72b3fb01a66953a1f3152724d191e98729320e4e3bd553b392149fc5d32d692`）：

  ```
  LLM_IME_DEVICE=igpu
  LLM_IME_PROMPT_DEDUP=1
  ```

未改动 / 未做：

- 包内 `C:\Program Files\llm-ime\backend\backend-launch.env` 保持 `LLM_IME_DEVICE=cpu` + `PORT=40001` 不变（SHA256 `C7CC99A824BFD5F3A440893E9730988F1545A9645130B0D0B0CC14A56E8E3DBC`，重启后复核内容一致）。
- 未设机器级/用户级环境变量：`[Environment]::GetEnvironmentVariable('LLM_IME_PROMPT_DEDUP', User/Machine)` 均为空；无 setx；源码默认当时未改（C++ 当时默认仍为「评估两次」；B3 后已反转为默认单份、`=0` 才双份）。
- `settings.json`（`device:"igpu"` 等）未动；重启处理器 `SyncDeviceEnv` 对设备行做行级合并，重启后 env 文件两行原样保留（实测内容同上）。

## 3. 重启（受支持路径，无 UAC）

- 18:16:40 `POST http://127.0.0.1:40001/api/backend/restart` → `{"restarting":true,"scriptPath":"C:\\Program Files\\llm-ime\\start-backend-hidden.vbs",…}`。
- 后端内置 `SpawnRestart` 以 `wscript.exe //B //Nologo` 运行该 VBS（与仓库 `apps/packaging/start-backend-hidden.vbs` 逐字一致），传 `LLM_IME_WAIT_PID` 令新进程等待旧进程退出；VBS 加载包 env → 会话 env（igpu + PROMPT_DEDUP=1 后写覆盖）→ 拉起 `llm_ime_backend.exe`。
- 旧 PID 8756 退出；新 PID **43048**（进程启动 18:16:40，`C:\Program Files\llm-ime\backend\llm_ime_backend.exe`）；18:16:43 新 discovery（`runtime/server.json`，同端口 40001、同管道 `\\.\pipe\llm_ime_s1`）；18:16:44 health ok。
- 无 UAC；apps/ime、`C:\Program Files\llm-ime\frontend\LlmIme.dll`（SHA256 `C50626ADE0E92F3FECB491DB0418F51FF9B43A5498B7489C6037C5067DFF469C`，mtime 2026-12-13 10:38:45，即 M8 安装产物）、模型与 assets 未触碰。
- M10 只读内存观察者在重启前经 tower inbox 收到通知（本次重启用户已授权、属预期）。

## 4. 验证（18:08:25 基线 / 18:16:40–18:18:31 重启后）

| 项目 | 重启前（基线） | 重启后 | 结论 |
| --- | --- | --- | --- |
| 初始提示词 token | 498 = 2×249：17:46 `precompile-igpu.log` 记 `prompt=498 device=igpu`；基线 `/api/context` 638 token = 两份提示词（2×249）+ 会话历史 140；首 token（65511）出现于 0/246/249/495，偏移 249 起的副本与偏移 0 起逐 token 相同 | **246，单份**：`/api/status` `contextTokenCount=246`；首 token 仅出现于 0/243；系统提示词首句标记「你是中英文输入法引擎」出现次数 2→1 | 去重生效；498→246 ≈ 减半（49.4%）；对当前用户词表恰为减半（2×246=492 → 246） |
| 249 与 246 之差归因 | — | 基线单份副本（249）与重启后单份（246）最长公共前缀 **135 token**（chat 模板 + 系统提示词 + 用户词库列表头完全一致），分歧点仅在 top-50 词表内部（`刷新、后端、当前…` vs `当前、刷新、模型…`） | `user-words.json` 于 18:03（重启前）被更新，学习词计数变化改变了 top-50 排序；3 token 之差与去重开关无关 |
| health | ok（tsf 会话活动中） | ok（`default`，sessionCount=1）；内存会话随重启重置属预期，TSF 自动重建（`frontend.log` 18:17:05–08 `offline=0`） | ✓ |
| nihao 候选 | — | 28 个候选，top-1 `你好`（与 M8 包内验证「28 个、top-1 你好」一致） | ✓ |
| device | igpu / openvino GPU.0 | igpu / openvino GPU.0 | 保留 |
| 模型 | MNN-Pocket-0.3B-Instruct-Q4_1.gguf | 同一文件（SHA256 `A281C127E388B16537FD3F5D31AB32D3F87739E6DC514AC1093C80D9EAC8D097`，与 M8 记录一致；model 目录仅此一个文件；VBS 硬编码 `LLM_IME_MODEL`；exe SHA256 `7EBB373213F8952B4E16E1D48B9B09C729111A273E29A8850B8276D93D6AD94C` 未变） | 模型未变，未跑 MiniCPM 推理 |
| 用户数据 | user-words.json `86F01327…`、settings.json `4DDD1678…` | 重启前后哈希逐一相同 | 保留 |
| 会话 env（重启后） | — | `LLM_IME_DEVICE=igpu\nLLM_IME_PROMPT_DEDUP=1\n` | 配置持久生效，未被重启同步覆盖 |

候选验证使用会话 `prompt-dedup-verify`（15 分钟 TTL 自动过期），验证后切回 `default`。

## 5. 已知代价（仓库文档在案，非本次引入）

`docs/generation-pipeline.md` C12：去重把提示词强度减半，实测曾把 4 个同音词场景的首选翻掉（同一模型/输入：双份「不在」0.9973 /「不再」0.0017，单份 0.9136 / 0.0381）；收益仅为一次性预填省一半，不改善每键延迟。用户知悉后仍明确选择启用；如需重评估，重跑 46 场景套件并考虑重调提示词。

## 6. 回退方法

从会话 env 文件删除 `LLM_IME_PROMPT_DEDUP=1` 行（恢复单行 `LLM_IME_DEVICE=igpu`；B3 后未设即单份），再 `POST /api/backend/restart`（或等待下次自然重启）。若要恢复历史双份提示词行为，改为写入 `LLM_IME_PROMPT_DEDUP=0` 后重启。

## 7. 外部产物（不在 Git 内）

`<verify-root>\final-deploy\prompt-dedup\`：`baseline.ps1`、`baseline.log`、`baseline-status.json`、`baseline-health.json`、`baseline-context.json`、`baseline-analysis.txt`、`analyze-baseline.ps1`、`write-env.ps1`、`restart-verify.ps1`、`restart-verify.log`、`restart-response.json`、`post-server.json`、`post-status.json`、`post-health.json`、`post-context.json`、`post-candidates-nihao.json`、`post-session-env.txt`、`extra-evidence.ps1`、`extra-evidence.log`。

## 8. 本分支 Git 改动

- `docs/deployment/prompt-dedup.md`：本记录（唯一提交文件）。
