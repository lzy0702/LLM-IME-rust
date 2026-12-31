# 管理页模型选择（admin-model-selector）实施计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 管理页新增「模型」选择：后端枚举安装包模型目录（`backend\model\*.gguf`）并经 `GET /api/models` 返回稳定 ID/显示名/大小/是否当前/是否包默认；管理页选择模型后写入 `settings.json`（`model` 字段）并把 `LLM_IME_MODEL=<完整路径>` 镜像进会话 `backend-launch.env`，走既有「应用并重启后端」流程生效；外部覆盖（model-prep 绝对路径）清楚显示、可清除或迁移为包内模型 ID。同步修正设备选项真实性：NPU 等不可用设备不再作为可保存选项，已保存的无效设备给出回退提示（CPU/iGPU 行为不变）。

**基线:** main `e519067`（wt-26，分支 `feat/admin-model-selector`）。计划时间：2026-12-16（北京时间）。

**Mission:** M26（用户原话「补充：管理页面没有模型选择的选项」+ 审查 finding「管理页仍提供已被分发包剔除的 NPU 选项」）。

## 现状链路（已系统阅读，实施依据）

1. **包布局（0.9.0，`scripts/build-release-matrix.ps1` Stage-Package）**：`<root>\backend\llm_ime_backend.exe`、`backend\model\*.gguf`（mnn=仅 MNN、cpm5=仅 CPM5、dual=两者）、`backend\model-default.txt`（单行默认模型叶子名，驱动写 `$spec.Default + "`n"`，UTF-8 无 BOM）、`backend\assets\`、`backend\web\`、`backend\openvino\`（**NPU 四件 + TBB debug 已剔除**）、`backend\backend-launch.env`（包级：`LLM_IME_DEVICE=cpu`、`PORT=40001`）、包根 `start-backend-hidden.vbs`、`install.ps1`/`uninstall.ps1`。
2. **VBS（`apps/packaging/start-backend-hidden.vbs`）模型解析**：默认 `model\MNN-Pocket-0.3B-Instruct-Q4_1.gguf`；`model-default.txt` 存在且 `model\<name>` 存在 → 用该 name（Trim 后剥 CR/LF/Tab）。随后 `shell.Environment` 设 `LLM_IME_MODEL`，再 LoadEnvFile **包级 env → 会话 env（后加载者优先，可覆盖 `LLM_IME_MODEL`）**——dual 切 MNN 即靠此。设备：包级/会话 env 的 `LLM_IME_DEVICE` 优先；无 NPU 插件 dll 时 `npu→cpu` 映射；每启动时间戳 `backend-run-<ts>.log`，保留 5 旧 + 当前。
3. **后端（`src/main.cpp`）**：`model = Env(LLM_IME_MODEL) → Env(LLM_IME_MODEL_PATH) → 仓库内默认`；argv[1] 再覆盖。`data_dir = Env(LLM_IME_DATA_DIR) → %LOCALAPPDATA%\llm-ime`。`llama_backend_init()` 先于 HTTP API 启动（设备探测可在请求期做）。
4. **HTTP API（`src/http_api.cpp`）**：`GET/POST /api/settings`（patch 校验 zod 语义、`SettingsStore` 持久化 settings.json、device→`LLM_IME_DEVICE` 行、context→`LLM_IME_CTX`/`LLM_IME_SLOTS` 行级合并进**会话** `backend-launch.env`，返回 `deviceSync`/`contextSync`）；`POST /api/backend/restart`（读 `runtime/backend-launch.txt` 5 行：script/cwd/标记/dataDir/pipe → 重同步 device+context env → wscript 拉起 VBS，`LLM_IME_WAIT_PID` 交接后自退）；`GET /api/devices`（cpu + active + OpenVINO 编译期 igpu/npu + CUDA dgpu，**全部 available=true，无探测** → NPU finding 根源）；`GET /api/status`（readyAt 等，管理页重启轮询用）。
5. **env 文件工具（`src/settings.cpp`）**：`MergeEnvFileLines`（首位置替换、去重、保 EOL/尾换行）已存在；**读取器与删除器缺失**（本次新增）。
6. **管理页（`apps/web/src/routes/admin-page.tsx` + `src/lib/api.ts`/`api-types.ts`）**：设备 select（auto/cpu/igpu/npu/dgpu 全列，仅后缀「本机可用/未检测到」）+ 上下文输入 + 「应用并重启后端」确认/轮询；契约手写于 `api-types.ts`（backend-cpp 为唯一实现方）。
7. **loaded-model 断言口径**：llama 自身日志行 `llama_model_loader: loaded meta data ... from <path>.gguf`（`apps/packaging/verify-full-package.ps1` 用同一正则取最新 `backend-run*.log`）。

## 与 M25 安装器的接口（不得修改 apps/packaging 与 apps/ime）

- 后端以 **exe 相对路径**定位包内模型目录（`<exedir>\model`）与 `model-default.txt`（`<exedir>\model-default.txt`），零启动器改动即可在 mnn/cpm5/dual 三包工作。
- 模型镜像写入**会话** `backend-launch.env`（`LLM_IME_DATA_DIR` 下）——现行 VBS 最后加载该文件，`LLM_IME_MODEL` 覆盖天然生效；`/api/backend/restart` 复用现行 `runtime/backend-launch.txt`（IME 安装器写，M25 不动其格式）。
- 开发态兜底：`LLM_IME_MODEL_DIR` env 可显式指定模型目录（隔离验证/测试用），优先级最高。
- `docs/deployment/**` 与 M25 重叠：本任务只新增 `docs/deployment/admin-model-selector.md`，不改 M25 文件。

## Global Constraints

- 不改 live 后端（pid 6088，`C:\Program Files\llm-ime`）、不触发 UAC、无真实输入；验证全部隔离端口/管道/数据目录。
- 所有 Bash 后台（`run_in_background=true`）；PowerShell 一律 `pwsh` 且 `[Console]::OutputEncoding=[Text.Encoding]::UTF8` 开头；时间标注北京时间。
- 路径安全硬要求：保存接口**只接受枚举得到的模型 ID（叶子文件名）**，拒绝含 `/ \ :` 或不在目录清单内的值（天然封死路径穿越）；env 里写完整路径由后端用目录+ID 拼。
- 单模型包（mnn/cpm5）也要清楚展示；无模型/目录缺失给明确错误。
- NPU 修正只动「可用性展示」，不改 SelectDevice/ConfigureModelParams 的 CPU/iGPU 行为。
- 测试 exe ASCII-only（无 /utf-8 编译）；web 走 `tsc -b && vite build`。
- 测试构建：`$env:LLM_IME_TOOLS_ROOT='<verify-root>/final-deploy/tools'`，`pwsh -NoProfile -File apps/backend-cpp/build.ps1 -Variant openvino -Parallel 8`（wt-26 内 `apps/backend-cpp/build`）。

## Review Focus（计划测试不直接覆盖、最可能咬人的输入）

1. **旧后端（live，未含本改动）**：`GET /api/models` 404 → 管理页模型卡必须优雅降级（错误徽标/提示重启），不白屏。
2. **model-default.txt 缺失（0.8.0 包形态）**：默认解析回退 MNN 叶子名（与 VBS 一致），`isDefault` 标记随实际回退。
3. **会话 env 的 CRLF/BOM/重复键/带空格键**：读取器与镜像写入须与 VBS `LoadEnvFile`、`MergeEnvFileLines` 语义一致。
4. **穿越/异形 ID**（`..\x.gguf`、`C:\x.gguf`、空串）：400 文案明确；空串 = 清除。
5. **同名外部覆盖**（model-prep 的 `MiniCPM5-1B-Q4_K_M.gguf` 与包内同名不同目录）：`id=null`、显示为外部路径、可清除。
6. **restart 时 settings.model 的 ID 已不在目录**（包被换）：跳过镜像写入（stderr 警告），后端按 VBS 默认可启动——「不能把后端留在无法启动的配置」。
7. **NPU 探测**：OpenVINO 未编译 → false；ggml 设备表无 NPU 描述 → false；CPU/iGPU 条目与行为不变。
8. **单模型包保存/清除往返**：select 仅 1 项，save→env 行→restart→loader 日志断言。

---

### Task 1: 设置层 `model` 字段 + env 读取/删除工具（TDD）

**Files:**
- Modify: `apps/backend-cpp/src/settings.h`（`Settings::model`、`ReadEnvFileValue`、`RemoveEnvFileEntry` 声明）
- Modify: `apps/backend-cpp/src/settings.cpp`（LoadSettings/ApplySettingsPatch/SettingsToMsg 增 `model`；新增两工具实现）
- Test: `apps/backend-cpp/test/settings_test.cpp`（追加用例）

**Interfaces:**
- `Settings::model`（std::string，默认 `""` = 包默认；wire 名 `model`；LoadSettings 读字符串、类型不符回退；patch 接受任意字符串含空串=清除）。
- `std::string ReadEnvFileValue(const std::string& path, const std::string& key)`：复刻 VBS `LoadEnvFile`（逐行 Trim、首个 `=` 分割、**后出现的键覆盖先前的**、无 `=` 行跳过、首行剥 BOM；文件缺失/无键 → `""`）。
- `std::string RemoveEnvFileEntry(const std::string& content, const std::string& key)`：`MergeEnvFileLines` 的镜像——删除该键全部行（首位置+重复），其余行/EOL 风格/尾换行约定原样保留。

- [ ] **Step 1: 写失败测试**（settings_test.cpp 追加，ASCII-only）：
  - `model_field_defaults`：无 json/env → `""`；`SettingsToMsg` 含 `model`。
  - `model_json_roundtrip` / `model_json_invalid_type`（`{"model":5}` → 回退）/ `model_patch_sets_and_clears`（`{"model":"a.gguf"}` → 生效；`{"model":""}` → 清除）。
  - `read_env_value_*`：缺失文件、无键、CRLF、重复键（后者胜）、带空格键、首行 BOM、值含 `=`。
  - `remove_env_entry_*`：删首行、删重复、无该键原样、CRLF/LF/尾换行保持、空内容。
- [ ] **Step 2: 构建跑红 → 实现 → 跑绿**（`ime_settings_test` exit 0）。

### Task 2: 模型目录枚举 + `GET /api/models`（TDD）

**Files:**
- Modify: `apps/backend-cpp/src/http_api.h`（`ModelCatalogEntry`/`ModelCatalog`/`ScanModelCatalog`/`ResolveModelCatalogDir`/`IsModelId` 声明）
- Modify: `apps/backend-cpp/src/http_api.cpp`（实现 + 路由）
- Modify: `apps/backend-cpp/src/device.h` / `device.cpp`（`OpenVinoKindAvailable(DeviceKind)` 探测）
- Test: `apps/backend-cpp/test/settings_test.cpp`（catalog 用例；include `http_api.h`/`device.h`）

**Interfaces:**
- `struct ModelCatalogEntry { std::string id; std::string name; std::uint64_t size_bytes; bool is_default; }`（id=叶子文件名；name=去扩展名；is_default=default_id 命中）。
- `struct ModelCatalog { std::string dir; std::string error; std::vector<ModelCatalogEntry> entries; std::string default_id; }`。
- `ModelCatalog ScanModelCatalog(const std::string& model_dir, const std::string& default_file)`：目录扫描 `*.gguf`（大小写不敏感扩展名、仅普通文件、按 id 排序）；`default_id` = `default_file` Trim 剥 CR/LF/Tab 后的叶子名，`model_dir\<name>` 不存在则回退 `MNN-Pocket-0.3B-Instruct-Q4_1.gguf`（复刻 VBS）；dir 缺失/无 gguf → `error` 非空（明确中文文案）、entries 空。
- `std::string ResolveModelCatalogDir()`：`LLM_IME_MODEL_DIR` env → `<exedir>\model`（GetModuleFileNameA）→ `""`。
- `bool IsModelId(const ModelCatalog&, const std::string& id)`：非空、不含 `/ \ :`、命中 entries（穿越/异形 ID 全拒）。
- `GET /api/models` → `{catalogDir, models[], defaultId, current:{path,id}, next:{path,id,source}, sessionEnvPath, packageEnvPath, error?}`：
  - `current` = 进程 env `LLM_IME_MODEL`（回退 `LLM_IME_MODEL_PATH`）；`id` 仅当完整路径（规范化+大小写不敏感）== `catalogDir\<id>` 才非 null（同名外部覆盖 → null）。
  - `next` = 文件链复刻 VBS：会话 env `LLM_IME_MODEL`（source `session-env`）→ 包 env（`package-env`）→ 默认解析（`model-default`）；`source` 四态含 `none`。
  - `packageEnvPath` = `<exedir>\backend-launch.env`；`sessionEnvPath` = `<data_dir>\backend-launch.env`。
- `OpenVinoKindAvailable(DeviceKind)`：ggml 设备表中 `OPENVINO` 前缀设备的 description 含 `GPU`/`NPU`（按 kind）；未编译 OpenVINO 或无设备 → false。`DevicesMsg` 的 igpu/npu 条目 `available` 改用该探测（cpu/active/dgpu 不变）。

- [ ] **Step 1: 失败测试**：临时目录夹具——双 gguf + `model-default.txt`（含尾 LF）→ 排序/id/name/size/default 命中；default 指向缺失文件 → MNN 回退；default 文件缺失 → MNN 回退；空目录/缺失目录 → error；`IsModelId`（`..`、`\`、`:`、未知名、空串、合法名）；`ReadEnvFileValue` 读 model-default（同 Task 1 口径）。
- [ ] **Step 2: 跑红 → 实现 → 跑绿**。设备探测单测：未 `llama_backend_init` 时 igpu/npu 均 false（确定性）。

### Task 3: 模型保存/重启镜像（http_api.cpp，server 级验证）

**Files:** Modify: `apps/backend-cpp/src/http_api.cpp`（POST /api/settings 增 `model` 分支；restart 处理器增模型镜像同步）

**Interfaces:**
- patch `model`：字符串；`ValidateSettingsPatch` 增类型校验；处理器内 `IsModelId` 校验目录成员（非法 → 400，文案列出合法 ID）。
- 应用：`settings.model = id`；env 镜像——非空 → `MergeEnvFileLines(LLM_IME_MODEL=<catalogDir>\<id>)`；空 → `RemoveEnvFileEntry(LLM_IME_MODEL)`（显式清除才删行；restart 仅在非空时重写镜像，**不清除**，避免静默破坏用户覆盖）。
- 返回 `modelSync {path, written, changed, restartRequired, cleared?, error?}`（与 deviceSync 同形）；`restartRequired = changed || 同步后 next ≠ current`（路径规范化比较）。
- restart 处理器：`settings.model` 非空且 `IsModelId` → 重写镜像；ID 已不在目录 → 跳过 + stderr 警告（后端按 VBS 默认启动，绝不不可启动）。
- 「切换失败不留无法启动配置」：env 写失败 → `modelSync.error`（settings 已存、env 旧值仍在）；ID 非法 → 400 零写入。

### Task 4: web 契约 + 管理页模型卡 + 设备真实性

**Files:**
- Modify: `apps/web/src/lib/api-types.ts`（`ImeSettings.model`、`ModelEntry`/`ModelsResponse`/`ModelSyncResult`、`SettingsUpdateResponse.modelSync`）
- Modify: `apps/web/src/lib/api.ts`（`api.models()`、类型导出）
- Modify: `apps/web/src/routes/admin-page.tsx`（模型卡 + 设备 select 可用性过滤）

**行为:**
- 模型卡（新 Card，置于「推理设备」后）：当前加载徽标（包内 → 名称；外部 → 路径 +「外部覆盖」徽标）；模型目录与列表（名称/大小/默认/当前标记）；选择即 `save({model:id})`，通知按 `modelSync`（error/changed/cleared 三分支）；`next.id==null && source=="session-env"` → 覆盖行 + 「清除覆盖」按钮（`save({model:""})`）；`source=="package-env"` → 文案说明包级 env 持有；单模型包 → 仅 1 项 + 说明；`error` → 卡内错误文案（含旧后端 404 降级提示「请重启后端」）。
- 设备 select：`auto`/`cpu` 恒显；`igpu`/`npu`/`dgpu` 仅当 `/api/devices` 报 available（或等于已保存值——保留为禁用项 + 「本机不可用，重启后按启动配置回退」提示）。CPU/iGPU 既有行为不动。
- 「应用并重启后端」说明文案补「模型」。

### Task 5: 隔离验证（mnn/cpm5/dual 假包 + 回归）

- [ ] wt-26 构建（openvino 变体，`LLM_IME_TOOLS_ROOT=final-deploy/tools`）。
- [ ] `ime_settings_test`（新用例全绿 + 既有用例不回归）、`ime_context_test`；`scripts` 侧适用回归（run-existing-tests 如可行）。
- [ ] web：`pnpm install --frozen-lockfile`（worktree 无 node_modules 时）→ `pnpm --filter web build`（tsc -b && vite build）。
- [ ] 假包脚本（隔离 `dist` 或临时目录）：exe+DLL（wt-26 build）+ OV 运行时（toolkit，NPU 件剔除模拟 0.9.0 包）+ assets（junction）+ 模型（硬链接 MNN/CPM5）+ `model-default.txt` + 包级/会话 env + `backend-launch.txt`（根与 `<dataDir>\runtime\` 双写，5 行格式）+ VBS 拷贝；逐包：
  - **mnn**：`/api/models` 仅 MNN、default=MNN；save MNN → env 行 → restart → 后继 loader 日志 = MNN。
  - **cpm5**：仅 CPM5、default=CPM5；同上往返。
  - **dual**：default=CPM5；save MNN → restart → loader 日志 = MNN；再清除（`model:""`）→ restart → 回 CPM5；`..\` 穿越 ID → 400；会话 env 预置 model-prep 绝对路径（CPM5 同名）→ current.id=null + source=session-env → 清除生效。
  - 每包 `/api/devices`：npu available=false（NPU dll 剔除）+ cpu/igpu 行为不变。
- [ ] 记录边界（未动 packaging/ime、live 6088 未扰动），提交，`docs/deployment/admin-model-selector.md` 记录验证，tower.complete 请求评审。

## 验证命令（北京时间记录于 deployment 文档）

```
pwsh -NoProfile -Command "[Console]::OutputEncoding=[Text.Encoding]::UTF8; $env:LLM_IME_TOOLS_ROOT='<verify-root>/final-deploy/tools'; pwsh -NoProfile -File apps/backend-cpp/build.ps1 -Variant openvino -Parallel 8"
apps/backend-cpp/build/ime_settings_test.exe <tmp>   # exit 0
apps/backend-cpp/build/ime_context_test.exe          # exit 0（回归）
pnpm --filter web build                              # tsc -b && vite build
```