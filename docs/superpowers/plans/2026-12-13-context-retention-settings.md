# 上下文保留设置（contextSize / contextSlots）实施计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 把上下文长度（contextSize 1024–8192，默认 4096）与槽数（contextSlots 1–8，默认 1）做成可配置设置（settings.json / HTTP API / `LLM_IME_CTX` / `LLM_IME_SLOTS`，重启生效），槽数接到 `llama_context_params.n_seq_max`，并把 90% 触发线后的上下文保留策略从「75% tail」改为「完整系统提示词 + 最近已提交用户 token（目标总量 = max_count 的 25%，用户 tail 至少 512 token，512 下限优先且不越过 max_count）」。

**Architecture:** settings.cpp 是唯一的设置真相源（env 打底、settings.json 覆盖、patch 夹取），沿用 device 的既有模式；http_api.cpp 把 `LLM_IME_CTX`/`LLM_IME_SLOTS` 行级同步进 `backend-launch.env` 并返回 `contextSync`（与 `deviceSync` 同形）；engine.cpp 只负责把 slots 写进 `n_seq_max`（推理仍在 sequence 0，不宣称并发）；backend.cpp 的 `trim_context_if_needed` 改用一个纯函数 `ComputeRetainedUserTokens` 计算保留量，触发线 90% 与 64 token 生成预留不变。

**Tech Stack:** C++20 / MSVC，llama.cpp（prebuilt，`.tools`），cpp-httplib，自研 MsgValue/JSON；测试为独立 exe（exit 0 = pass），构建走 `apps/backend-cpp/build.ps1`。

**Spec:** mission M14 Context（用户原话 + 主会话决定）；无独立 spec 文件。裁决点以 mission 原文为准：默认 4096/1、范围 1024–8192 / 1–8、slots→n_seq_max、max_count 预留 64、90% 触发不变、目标总量 max_count×25%、用户 tail ≥512（25% 容不下时 512 优先）、总量不越 max_count、重启生效、先计划后 TDD。

## Global Constraints

- 不改 live 后端（`C:\Program Files\llm-ime`）与安装目录；不动 MNN/CPM5 模型文件。
- 所有 Bash 后台运行（`run_in_background=true`）；PowerShell 一律 `pwsh` 且开头 `[Console]::OutputEncoding=[Text.Encoding]::UTF8`；文档/汇报时间用北京时间（UTC+8）。
- 设置层沿用既有语义：env 打底 → settings.json 覆盖；patch/加载按 `pageSize`/`fontSize` 模式夹取（越界夹到边界，类型不符回退）；HTTP 层越界/错型返回 400（zod 语义）。
- `LLM_IME_CTX` 兼容旧别名 `LLM_IME_CONTEXT_SIZE`（main.cpp 现行回退链）。
- 槽数只写 `n_seq_max`；解码/KV 快照/会话仍全部走 sequence 0，不宣称新增并发推理。
- M12 先行合并：`CMakeLists.txt` 的 DLL staging `foreach` 目标列表与 M12 分支同段，冲突由 tower 串行合并解决；本计划不 rebase 主分支。
- 测试构建：`$env:LLM_IME_TOOLS_ROOT='<verify-root>/final-deploy/tools'`，`pwsh -NoProfile -File apps/backend-cpp/build.ps1 -Variant openvino -Parallel 8`（worktree 内 `apps/backend-cpp/build`，产物在 build 根目录）。
- 测试模型：`C:/Program Files/llm-ime/backend/model/MNN-Pocket-0.3B-Instruct-Q4_1.gguf`（只读引用）。

## Review Focus

计划测试不直接覆盖、最可能咬人的输入类（每条都指回 owning task）：

1. **升级路径：既有 settings.json 无 contextSize/contextSlots 字段** → 必须保持 env/默认 4096/1，不得因缺字段回落异常（Task 1 `defaults_without_json` / `json_invalid_types`）。
2. **backend-launch.env 已有 `LLM_IME_MODEL`、`LLM_IME_PROMPT_DEDUP`、注释、CRLF、重复键** → 行级合并须原样保留其它行、按键去重、保 EOL 风格（Task 1 `merge_env_file_*`）。
3. **巨大/负 JSON 数值**（如 contextSize 1e18、-5）→ MSVC `static_cast<int>` 回绕后仍被夹回边界（≥ 界内值走 clamp，回绕负值夹到下限）；只以 100000/-5 两个清晰夹具入测，1e18 级回绕留此行备案（Task 1 `json_out_of_range_clamps`）。
4. **n_seq_max>1 时 KV 快照（seq 0 save/load）与解码仍正常**（llama.h 注明 n_seq_max>1 有性能注意事项，但语义必须不坏）（Task 2 `engine_kv_state_with_slots`）。
5. **HTTP 400 文案与 contextSync 块形状**（server 级，无单测；reviewer 对照 deviceSync 现有形状核 `path/written/changed/restartRequired/error?`）（Task 3）。

---

### Task 1: 设置层 contextSize / contextSlots + env 文件行级合并

**Files:**
- Modify: `apps/backend-cpp/src/settings.h`（`Settings` 字段 + `MergeEnvFileLines` 声明）
- Modify: `apps/backend-cpp/src/settings.cpp`（EnvDefaults / LoadSettings / ApplySettingsPatch / SettingsToMsg / MergeEnvFileLines 实现）
- Modify: `apps/backend-cpp/src/http_api.cpp`（`MergeDeviceEnv` 改为委托 `MergeEnvFileLines`，device 行为不变）
- Modify: `apps/backend-cpp/CMakeLists.txt`（新增 `ime_settings_test` 目标 + DLL staging 列表）
- Test: `apps/backend-cpp/test/settings_test.cpp`（新建）

**Interfaces:**
- Consumes: 现有 `MsgValue`（`Find/UInt/Int/Bool/String`）、`ParseJson/SerializeJson`、`ReadInt` 模式。
- Produces:
  - `Settings::context_size`（int，默认 4096，合法 1024–8192）、`Settings::context_slots`（int，默认 1，合法 1–8）；
  - wire 名 `contextSize` / `contextSlots`（UInt）；
  - env：`LLM_IME_CTX`（回退 `LLM_IME_CONTEXT_SIZE`）、`LLM_IME_SLOTS`，越界夹取；
  - `std::string MergeEnvFileLines(const std::string& content, const std::vector<std::pair<std::string, std::string>>& entries);`（settings.h，namespace llm_ime）。

- [ ] **Step 1: 写失败测试 `test/settings_test.cpp`**

自研 exe 约定（exit 0=pass，`Check(...)` 宏累计失败，风格对照 `test/chat_template_test.cpp`）。夹具用 `LLM_IME_DATA_DIR` 无关的临时目录 + `_putenv_s`（空值删除变量）。用例：

- `defaults_without_json`：无 env、无文件 → `LoadSettings` 得 4096/1。
- `env_override`：`LLM_IME_CTX=2048`、`LLM_IME_SLOTS=4` → 2048/4。
- `env_legacy_alias`：仅 `LLM_IME_CONTEXT_SIZE=1536` → 1536。
- `env_clamps`：`LLM_IME_CTX=999→8192`、`=7→1024`、`LLM_IME_SLOTS=0→1`、`=99→8`、`=abc→1024`（atoi 0 夹下限）。
- `json_roundtrip`：`SaveSettings`{3072,3} → `LoadSettings` → 3072/3。
- `json_out_of_range_clamps`：文件 `contextSize:512→1024`、`99999→8192`、`contextSlots:0→1`、`99→8`、`-5→1024`。
- `json_invalid_types`：`contextSize:"4096"`（字符串）、`contextSlots:true`、`contextSize:null` → 保持 env/默认回退。
- `json_garbage`：`{not json` → 默认值、不崩溃。
- `patch_rules`：`ApplySettingsPatch`{contextSize:2048,contextSlots:2} → 生效；无字段 patch → 不变；{contextSize:12345} → 夹 8192。
- `wire_names`：`SettingsToMsg` 含 `contextSize`/`contextSlots` UInt 且值正确。
- `merge_env_file_*`：含 `LLM_IME_MODEL=x`、`LLM_IME_PROMPT_DEDUP=1`、注释行、CRLF 的内容 + entries{LLM_IME_CTX,2048},{LLM_IME_SLOTS,4} → 原行全保留、新键追加、CRLF 保持；已有 `LLM_IME_CTX=1024` 与重复行 → 首位置替换、重复行删除；空内容 → 仅 entries 行。

- [ ] **Step 2: 构建跑红**

Run: 构建后 `apps/backend-cpp/build/ime_settings_test.exe`
Expected: 编译失败（`Settings` 无 `context_size`、`MergeEnvFileLines` 未声明）——RED 即缺实现。

- [ ] **Step 3: 实现**

- `settings.h`：`Settings` 加 `int context_size = 4096; int context_slots = 1;`（注释含范围）；声明 `MergeEnvFileLines`。
- `settings.cpp`：
  - `EnvDefaults()`：`LLM_IME_CTX`（空则 `LLM_IME_CONTEXT_SIZE`）非空 → `std::clamp(std::atoi(...),1024,8192)`；`LLM_IME_SLOTS` 同法夹 1–8。
  - `LoadSettings()`：`context_size = std::clamp(ReadInt(v,"contextSize",…),1024,8192)`；slots 同法（照 pageSize 行）。
  - `ApplySettingsPatch()`：`patch.Find("contextSize")!=nullptr` 时才夹取赋值（照 pageSize 行）。
  - `SettingsToMsg()`：追加 `contextSize`/`contextSlots` UInt。
  - `MergeEnvFileLines`：从 http_api.cpp `MergeDeviceEnv` 泛化——多键、每键替换首个 `KEY=` 行并删除其余同名行、其它行/注释原样、CRLF/结尾换行风格保持（逻辑逐行搬移，勿改行为）。
- `http_api.cpp`：`MergeDeviceEnv(content, device)` 改为 `MergeEnvFileLines(content, {{"LLM_IME_DEVICE", device}})`，`SyncDeviceEnv` 不变。
- `CMakeLists.txt`：`add_executable(ime_settings_test test/settings_test.cpp)` + link ime_core + 加入 DLL staging foreach 列表（`ime_chat_template_test` 之后）。

- [ ] **Step 4: 构建跑绿**

Run: 构建 + `ime_settings_test.exe`
Expected: exit 0，全部断言通过；无警告新增。

- [ ] **Step 5: 提交**

```bash
git add apps/backend-cpp/src/settings.h apps/backend-cpp/src/settings.cpp \
  apps/backend-cpp/src/http_api.cpp apps/backend-cpp/CMakeLists.txt \
  apps/backend-cpp/test/settings_test.cpp
git commit -m "feat(backend-cpp): contextSize/contextSlots settings and env-file line merge"
```

---

### Task 2: engine 槽数接线 + 保留策略纯函数 + 截断改造 + main 接线

**Files:**
- Modify: `apps/backend-cpp/src/engine.h`（`EngineOptions.context_slots`、`Engine::n_seq_max()`）
- Modify: `apps/backend-cpp/src/engine.cpp`（`cparams.n_seq_max`）
- Modify: `apps/backend-cpp/src/backend.h`（`init` 增参、`ComputeRetainedUserTokens`、`prompt_token_count()`）
- Modify: `apps/backend-cpp/src/backend.cpp`（init 透传、`trim_context_if_needed` 改用纯函数、访问器）
- Modify: `apps/backend-cpp/src/main.cpp`（删除直接 env 解析，改用 settings 快照值）
- Modify: `apps/backend-cpp/CMakeLists.txt`（新增 `ime_context_test`）
- Test: `apps/backend-cpp/test/context_test.cpp`（新建）

**Interfaces:**
- Consumes: Task 1 的 `Settings::context_size/context_slots`（main.cpp 用）。
- Produces:
  - `EngineOptions::context_slots`（int，默认 1）；`Engine::n_seq_max() const -> std::uint32_t`；
  - `bool Backend::init(model_path, device, assets_dir, std::uint32_t context_size = 4096, int context_slots = 1);`
  - `std::size_t ComputeRetainedUserTokens(std::size_t prompt_len, std::uint32_t n_ctx);`（backend.h，namespace llm_ime）：
    `max_count = n_ctx>64 ? n_ctx-64 : n_ctx`；`target = max(max_count/4, prompt_len+512)`；`capped = min(target, max_count)`；返回 `capped>prompt_len ? capped-prompt_len : 0`；
  - `Backend::prompt_token_count() const -> std::size_t`（测试与 contextSync 用）。

- [ ] **Step 1: 写失败测试 `test/context_test.cpp`**

`usage: ime_context_test <model.gguf> [device]`（缺参 exit 2，风格对照 chat_template_test）。

纯策略夹具（无模型，先跑）——`retention_fixtures`，断言 `ComputeRetainedUserTokens`：
`(300,1024)=512`（25%=240 < prompt+512 → 下限生效）、`(448,1024)=512`（prompt+512=960=max_count，恰好不越界）、`(449,1024)=511`（prompt+512=961>960 → cap 压制下限）、`(600,1024)=360`（cap 分支）、`(960,1024)=0`（prompt 吃满预算）、`(0,1024)=512`、`(300,4096)=708`（max 4032，25%=1008>812 → 25% 目标生效）、`(300,8192)=1732`（8128/4=2032）、`(2000,4096)=512`（prompt+512=2512>1008 → 下限生效）、`(5000,8192)=512`（cap 分支）、`(100,64)=0`（n_ctx≤64：max_count=64，cap 后 prompt 已超）。

模型段（MNN-Pocket-0.3B）：
- `engine_seq_max`：`EngineOptions{model, device, context_size=512, context_slots=1/2/8}` → `n_seq_max()==slots`，且 `eval_next({token})` 概率非空（seq 0 解码仍工作）。
- `engine_kv_state_with_slots`：slots=2 时 eval 后 `save_seq_state()` 非空 → `load_seq_state` 回读 true。
- `backend_trim_e2e`：`_putenv_s("LLM_IME_PROMPT_DEDUP","1")`；`Backend::init(model, cpu, assets, 1024, 1)`；循环 dispatch commit 长文直到过触发线；断言 `status().contextTokenCount == prompt_token_count() + ComputeRetainedUserTokens(prompt_token_count(), 1024)`，且 `/api/context` 数组长度 == contextTokenCount（`user_data()` 的 context 长度）。
- `backend_no_trim_below_trigger`：ctx=4096，少量 commit（<90% 线）→ contextTokenCount 线性增长不重建。
- `session_save_restore`：trim 后 `activate_session("b")` → 回 `"default"` → contextTokenCount 与切换前一致（快照恢复）。

- [ ] **Step 2: 构建跑红**

Expected: 编译失败（`ComputeRetainedUserTokens`/`context_slots`/`n_seq_max`/`prompt_token_count` 未定义）。

- [ ] **Step 3: 实现**

- `engine.h/cpp`：`EngineOptions.context_slots = 1`；load 里 `cparams.n_seq_max = options.context_slots > 0 ? options.context_slots : 1;`；`n_seq_max()` 用 `llama_n_seq_max(ctx_)`（无 ctx 返回 0）。
- `backend.h/cpp`：`init` 增 `int context_slots = 1` → `opt.context_slots`；新增 `ComputeRetainedUserTokens`（公式见 Interfaces，注释写明 25% 目标 / 512 下限优先 / max_count 封顶）；`trim_context_if_needed` 保留 `trigger = max_count*0.9` 判断，`target/keep` 改调纯函数，其余 tail 重建（seq_rm(0,-1) → eval prompt → eval tail → committed_tail_ = detokenize(tail)、last_context_ 清空、printf）不变；更新函数头注释（75% → 25%/512 规则）；加 `prompt_token_count()`。
- `main.cpp`：删除 `LLM_IME_CTX` 直接解析块；`backend.init(model, device, assets, static_cast<std::uint32_t>(settings.context_size), settings.context_slots)`（settings 快照已在 init 前取好；env 经 Task 1 EnvDefaults 进入 settings）。
- `CMakeLists.txt`：`ime_context_test` 目标 + staging 列表。

- [ ] **Step 4: 构建跑绿**

Run: 构建 + `ime_context_test.exe "<MNN-Pocket gguf>" cpu`
Expected: exit 0（纯夹具 + 模型段全过）。

- [ ] **Step 5: 提交**

```bash
git add apps/backend-cpp/src/engine.h apps/backend-cpp/src/engine.cpp \
  apps/backend-cpp/src/backend.h apps/backend-cpp/src/backend.cpp \
  apps/backend-cpp/src/main.cpp apps/backend-cpp/CMakeLists.txt \
  apps/backend-cpp/test/context_test.cpp
git commit -m "feat(backend-cpp): n_seq_max slots, 25%/512 retention policy, settings-driven ctx"
```

---

### Task 3: HTTP 校验 + contextSync + 重启同步 + 文档

**Files:**
- Modify: `apps/backend-cpp/src/http_api.cpp`（ValidateSettingsPatch、POST /api/settings、/api/backend/restart）
- Modify: `docs/backend-cpp.md`（截断策略行、设置与 env 说明、API 校验注记）
- Create: `docs/deployment/context-settings.md`（部署链路与重启契约，风格对照 `docs/deployment/prompt-dedup.md`）

**Interfaces:**
- Consumes: Task 1 `MergeEnvFileLines`、`Settings` 字段；Task 2 `Backend::prompt_token_count()`、`init` 新签名。
- Produces: `POST /api/settings` 响应新增 `contextSync: {path, written, changed, restartRequired, error?}`（patch 含 contextSize/contextSlots 时）；`ValidateSettingsPatch` 对 `contextSize`（1024–8192 整数）/`contextSlots`（1–8 整数）越界/错型返回 400，文案照 pageSize 风格（`contextSize 必须是 1024–8192 的整数`）。

- [ ] **Step 1: http_api 校验与同步**

- `ValidateSettingsPatch`：加 contextSize/contextSlots 整数范围校验（`IsIntegerValue` + `NumericValue`，照 pageSize/fontSize）。
- 新增 `SyncContextEnv(data_dir, ctx, slots)`：复用泛化后的 env 文件写入（Task 1 已把合并抽到 `MergeEnvFileLines`；写入/临时文件/改名逻辑照 `SyncDeviceEnv`，键为 `LLM_IME_CTX`/`LLM_IME_SLOTS`）。
- POST handler：`has_context = patch 含 contextSize 或 contextSlots` → `settings_store.apply` 后 `SyncContextEnv(..., applied.context_size, applied.context_slots)`，`restartRequired = changed || (applied.context_size != 运行值 || applied.context_slots != 运行值)`（运行值经 `engine_.n_ctx()`/`n_seq_max`——需要 `Backend` 访问器 `context_size()`/`context_slots()`，Task 2 一并加），响应体挂 `contextSync` 块。
- `/api/backend/restart`：spawn 前补 `SyncContextEnv(settings_store.snapshot()…)`（与 device 同步并列），保证手动重启也拿到最新 env。

- [ ] **Step 2: 构建**

Run: build.ps1（全目标）
Expected: 全目标编译通过、`ime_settings_test`/`ime_context_test` 重跑仍绿。

- [ ] **Step 3: 文档**

- `docs/backend-cpp.md`：
  - 「会话与上下文」第 55 行「90% 时重建为提示词 + 最近 75% tail」改为：90% 触发、保留完整系统提示词 + 最近已提交用户 token，目标总量 max_count 的 25%、用户 tail 至少 512 token（512 下限优先、总量不越 max_count）。
  - 新增小节「上下文长度与槽数设置」：默认 4096/1、范围 1024–8192 / 1–8、settings.json 字段、`LLM_IME_CTX`/`LLM_IME_SLOTS`、HTTP 400 校验、`contextSync` 块、重启生效链（settings.json + backend-launch.env → VBS → 进程 env → EnvDefaults）。
  - `settings.cpp` 模块表行注记含 contextSize/contextSlots。
- `docs/deployment/context-settings.md`（新建，北京时间标注）：生效链路图、env 文件示例（保留 LLM_IME_MODEL/LLM_IME_PROMPT_DEDUP 行）、API 契约（400 语义、contextSync、restartRequired）、截断策略数值例（1024/4096/8192 各一行）。

- [ ] **Step 4: 提交**

```bash
git add apps/backend-cpp/src/http_api.cpp apps/backend-cpp/src/backend.h \
  apps/backend-cpp/src/backend.cpp docs/backend-cpp.md \
  docs/deployment/context-settings.md
git commit -m "feat(backend-cpp): context settings API validation, contextSync and docs"
```

---

### Task 4（Rework R1）：64 位夹取修复（review P2）

**Files:** Modify `apps/backend-cpp/src/settings.cpp`、`apps/backend-cpp/test/settings_test.cpp`

- [x] **Step 1: 失败夹具** — `JsonExtremeValues`/`EnvExtremeValues`/`PatchExtremeValues`：`4294967296`/`18446744073709551615` → 8192/8，`-4294967296` → 1024/1。RED 实测 6 处失败（全部正向极值；env 路径因 Windows `strtol` ERANGE 饱和本已正确，夹具固化该行为）。
- [x] **Step 2: 实现** — `Numeric64`（UInt/Int/Double 饱和到 int64）+ `Clamp64`（64 位域比较后窄化）；`LoadSettings`/`ApplySettingsPatch` 的 contextSize/contextSlots 改走该路径（pageSize/fontSize 不在本 finding 范围）。
- [x] **Step 3: GREEN + 回归** — settings_test 全过；构建 + context_test 顺序回归（见 ledger）。

## 完成判据

- `ime_settings_test.exe`、`ime_context_test.exe <model> cpu` exit 0；`build.ps1 -Variant openvino` 全目标通过。
- mission 任务逐项对账（见 tower mission tasks）；文档三件齐（plan / backend-cpp.md / context-settings.md）。
- 全部改动已提交；live 后端与模型未动。