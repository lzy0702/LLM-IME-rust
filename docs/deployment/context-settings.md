# 上下文长度与槽数设置记录（contextSize / contextSlots）

> **Rust 二期更新（2026-12-31）**：下方为原 C++ 基线（`contextSlots` 固定为 1）的 M14 记录。当前 Rust 后端（`apps/backend-rs` + `crates/llm-ime-llama`）已启用统一 KV 池与多槽焦点上下文，`contextSlots` 默认值为 **`4`**（范围 `1–8`），且 Web 管理页 `/admin` 已开放编辑（重启生效）。

- 任务：M14 context-retention-settings（Tower worktree `wt-14`，分支 `feat/context-retention-settings`，base `90fd189`）
- 记录时间：2026-12-13 15:10 北京时间（UTC+8）；下文所有时间均为北京时间
- 状态：设置 ✓ 校验 ✓ 测试绿（settings_test / context_test / 全目标构建）；未触碰 live 后端、模型与 assets

## 1. 设置与范围

| 字段 | 含义 | 默认 | 范围 | 越界行为 |
| --- | --- | --- | --- | --- |
| `contextSize` | KV 窗口（`llama_context_params.n_ctx` / `n_batch`） | 4096 | 1024–8192 | 设置层夹取；HTTP 校验层 400 |
| `contextSlots` | `llama_context_params.n_seq_max` | 1 | 1–8 | 同上 |

- 槽数只接 `n_seq_max`：解码、KV 快照与会话仍全部走 sequence 0，**不宣称新增并发推理**（llama.h 对 `n_seq_max>1` 仅有性能注意事项，语义不变）。
- 两项均为**重启生效**：引擎参数只在 `Backend::init` 读取一次。

## 2. 来源与优先级（与其它设置一致）

1. 进程 env 打底（`settings.cpp` `EnvDefaults`）：`LLM_IME_CTX`（兼容旧别名 `LLM_IME_CONTEXT_SIZE`）、`LLM_IME_SLOTS`，越界即夹取。
2. `settings.json` 的 `contextSize`/`contextSlots`（camelCase，与 `pageSize` 同规约）覆盖 env。
3. `POST /api/settings` 补丁经 `ApplySettingsPatch` 夹取后写回 `settings.json`，并由 `SyncContextEnv` 对会话数据目录 `backend-launch.env` 做**行级合并**：仅替换/追加 `LLM_IME_CTX`、`LLM_IME_SLOTS` 行，保留 `LLM_IME_MODEL`、`LLM_IME_PROMPT_DEDUP` 等既有行、注释与 EOL 风格（`MergeEnvFileLines`，与 device 行共用同一实现）。
4. 重启链路与 device 相同：`start-backend-hidden.vbs` 读包内 → 会话 `backend-launch.env`（后者覆盖）写入进程 env → `EnvDefaults` → `Backend::init`。

## 3. API / Web 契约

- `GET /api/settings` → `settings.contextSize` / `settings.contextSlots`（settings.json 同源）。
- `POST /api/settings`：
  - 类型/范围不符 → 400：`contextSize 必须是 1024–8192 的整数`、`contextSlots 必须是 1–8 的整数`（zod 语义，同 `pageSize`/`fontSize`）。
  - 补丁含 `contextSize`/`contextSlots` 时响应新增 `contextSync` 块，与 `deviceSync` 同形：`{path, written, changed, restartRequired, error?}`；`restartRequired = 文件有变更 || 应用值 ≠ 运行值`（运行值取引擎 `n_ctx`/`n_seq_max`）。Web 设置页据此提示「重启后端后生效」（`feat/web-context-settings` 分支消费）。
- `POST /api/backend/restart` 在 spawn 前与 device 并列同步 context env 行，保证手动重启路径同样拿到最新值。

## 4. 截断策略（90% 触发线后）

- `max_count = n_ctx − 64`（生成预留，不变）；触发线 `90% × max_count`（不变）。
- 触发后重建为「**完整系统提示词 + 最近已提交用户 token**」：保留总量目标 `max(max_count/4, prompt_len + 512)`，再封顶到触发线以下一个滞回余量 `max(128, max_count/5)`（保证 trim 后不会在下次提交立即再次触发）；prompt 本身越过该上限的退化窗口保留 `room/2`（`room = max_count − prompt_len`），系统提示词永不截断，因此此时每次提交仍可能再次 trim；不做语义压缩（`ComputeRetainedUserTokens`，`backend.cpp`）。
- 数值例（MNN-Pocket-0.3B，实测 prompt=124 token）：
  - ctx 1024：目标 max(240, 636)=636 ≤ 672（滞回后上限）→ 保留 512 用户 token，稳态 636（下限分支，context_test 实测「context trimmed to 636 tokens」）；
  - ctx 4096：目标 max(1008, 636)=1008 → 保留 884（25% 目标分支）；
  - ctx 8192：目标 max(2032, 636)=2032 → 保留 1908（25% 目标分支）；
  - ctx 1024 且 prompt 较大（如 480）：目标 max(240, 992)=992 被封顶到 672 → 保留 192（滞回分支）。

## 5. 验证（2026-12-13 15:0x 北京时间，worktree `wt-14`）

| 项目 | 命令 | 结果 |
| --- | --- | --- |
| 设置层 | `build.ps1 -Variant openvino` + `build/ime_settings_test.exe` | `settings_test: all checks passed`（默认/env/旧别名/夹取/round-trip/非法类型/垃圾 JSON/patch/wire 名/env 文件合并共 14 组断言） |
| 保留策略与引擎 | `build/ime_context_test.exe "C:/Program Files/llm-ime/backend/model/MNN-Pocket-0.3B-Instruct-Q4_1.gguf" cpu` | `context_test: OK`（纯策略夹具 11 组含 1024/4096/8192 与长短提示词；slots 1/2/8 `n_seq_max` + seq-0 解码 + KV 快照往返；4096 触发线下无线性截断；1024 稳态 = 124+512=636；会话保存/恢复） |
| 构建 | `build.ps1 -Variant openvino -Parallel 8`（`LLM_IME_TOOLS_ROOT=llm-ime-verify/final-deploy/tools`） | 全目标通过，含新增 `ime_settings_test`/`ime_context_test` |

- 测试运行需 OpenVINO 运行库在 PATH：`pwsh` 内先 `. scripts/npu-env.ps1`（构建/测试脚本同此）。
- live 后端（`C:\Program Files\llm-ime`）、模型与 assets 未动；本记录不含 live 重启验证（设置类改动，重启即生效）。

## 6. 回退方法

- 数值回退：`settings.json` 删除 `contextSize`/`contextSlots`（或写入界内值）+ 会话 `backend-launch.env` 删除对应两行 → 重启回 4096/1。
- 截断策略（25%/512 目标 + 滞回上限 `max(128, max_count/5)` + 退化窗口 `room/2`）为代码行为，回退需 revert 本分支 `backend.cpp` 的 `ComputeRetainedUserTokens` 改动。

## 7. 本分支 Git 改动

- `apps/backend-cpp/src/settings.{h,cpp}`：字段、env、JSON、patch、wire、`MergeEnvFileLines`。
- `apps/backend-cpp/src/engine.{h,cpp}`：`EngineOptions::context_slots` → `n_seq_max`；`Engine::n_seq_max()`。
- `apps/backend-cpp/src/backend.{h,cpp}`：`init` 增 slots 参；`ComputeRetainedUserTokens` + 截断改造；`context_size()/context_slots()/prompt_token_count()` 访问器。
- `apps/backend-cpp/src/main.cpp`：ctx/slots 改由 settings 快照驱动。
- `apps/backend-cpp/src/http_api.cpp`：400 校验、`contextSync` 块、restart 同步、env 合并抽公用。
- `apps/backend-cpp/CMakeLists.txt`、`test/settings_test.cpp`、`test/context_test.cpp`：测试与构建目标。
- `docs/backend-cpp.md`、`docs/deployment/context-settings.md`、`docs/superpowers/plans/2026-12-13-context-retention-settings.md`：文档与计划。