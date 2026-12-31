# 管理页模型选择（M26 admin-model-selector）部署记录

- 分支/工作区：`feat/admin-model-selector` / wt-26，基线 main `e519067`
- 日期：2026-12-16（北京时间）
- 用户原话：「补充：管理页面没有模型选择的选项」+ 审查 finding「管理页仍提供已被分发包剔除的 NPU 选项，选中后重启会让后端无法启动」
- 计划：`docs/superpowers/plans/2026-12-16-admin-model-selector.md`

## 变更摘要

### 后端（apps/backend-cpp）

- `settings.h/.cpp`：`Settings::model`（包内模型 ID = 模型目录下 gguf 文件名；`""` = 包默认）进 settings.json / wire（`model`）/ patch；新增 `ReadEnvFileValue`（复刻 VBS `LoadEnvFile` 语义：行 Trim、首 `=` 分割、后键覆盖、首行 BOM、值保留后续 `=`）与 `RemoveEnvFileEntry`（`MergeEnvFileLines` 的删除镜像，共享 `ParseEnvLines`）。
- `http_api.h/.cpp`：
  - `ResolveModelCatalogDir()`（`LLM_IME_MODEL_DIR` env → `<exedir>\model`）、`ScanModelCatalog(dir, default_file)`（`*.gguf` 枚举、按 ID 排序、显示名去扩展名、大小；默认解析复刻 VBS：model-default.txt Trim 叶子名，目标缺失回退 `MNN-Pocket-0.3B-Instruct-Q4_1.gguf`）、`IsModelId`（成员校验 + 拒绝 `/ \ :`，封死路径穿越）。
  - `GET /api/models`：`{catalogDir, models[{id,name,sizeBytes,isDefault,current}], defaultId, current{path,id}, next{path,id,source}, sessionEnvPath, packageEnvPath, error?}`。`current` = 进程 env `LLM_IME_MODEL`（回退 `LLM_IME_MODEL_PATH`）；`next` = 复刻 VBS 加载序（会话 env → 包 env → 包默认）；`id` 仅当规范化全路径 == `catalogDir\<id>`（同名外部文件 → null，model-prep 覆盖可见）。
  - `POST /api/settings` 增 `model`：非空须为目录成员 ID（否则 400，零写入）；写 settings.json + 会话 `backend-launch.env` 镜像 `LLM_IME_MODEL=<目录>\<id>`；空串 = 清除（删行）；返回 `modelSync{path,written,changed,cleared,restartRequired,error?}`（与 deviceSync 同形）。
  - `POST /api/backend/restart`：非空 `settings.model` 重同步镜像（幂等）；ID 已不在目录 → 跳过 + stderr 警告（后继按 VBS 默认可启动）；空选择不动 env（清除只经显式 UI 动作，避免静默破坏覆盖）。
  - `DevicesMsg`：igpu/npu 条目 `available` 改用 `OpenVinoKindAvailable` 运行时探测（ggml OPENVINO 设备描述含 GPU/NPU）；cpu/active/dgpu 不变。
- `device.h/.cpp`：`OpenVinoKindAvailable(DeviceKind)`（只读探测，不改 SelectDevice/ConfigureModelParams）。

### 前端（apps/web）

- `api-types.ts`：`ImeSettings.model?`、`ModelEntry/ModelRef/ModelsResponse/ModelSyncResult`、`SettingsUpdateResponse.modelSync`。
- `api.ts`：`api.models()` + 类型导出。
- `admin-page.tsx`：新「模型」卡（当前加载/包默认/外部覆盖徽标、模型下拉含大小/默认/当前标记、单模型包提示、下次启动覆盖面板 + 清除覆盖按钮、独立确认重启条）；设备下拉仅列运行时可用设备（auto/cpu 恒显，已保存的不可用值保留 + 「按启动配置回退（NPU→CPU 映射）」提示）；重启说明补「模型」。

## 关键决策

1. **镜像不变量**：`settings.model` 是唯一真相源，会话 env `LLM_IME_MODEL` 是镜像；保存即写镜像，restart 仅在非空时幂等重写，清除只删行。VBS 最后加载会话 env → 零启动器改动生效。
2. **ID 而非路径**：保存接口只收枚举 ID（成员校验 + 路径字符拒绝），env 里由后端拼完整路径——满足「禁止任意文件路径/路径穿越」。
3. **外部覆盖判定按全路径**（规范化 + 大小写不敏感）：model-prep 的同名 gguf（leaf 相同、目录不同）仍判 `id=null` 显示为外部覆盖。
4. **NPU 只做真实性修正**：探测失败仅影响 `/api/devices` 的 available 与前端选项过滤，选择/加载参数不变。

## 与 M25 的接口

- 未改 `apps/packaging/**`、`apps/ime/**`：模型目录/默认文件按 exe 相对定位，镜像写会话 env（现行 VBS 已最后加载），重启复用现行 `runtime/backend-launch.txt`。
- `docs/deployment/**` 与 M25 重叠面：本记录为新增文件，未改 M25 文档。

## 验证（隔离端口/管道/数据目录，未触 live）

构建/测试（wt-26，`LLM_IME_TOOLS_ROOT=<verify-root>/final-deploy/tools`，openvino 变体）：

- 后端构建 41/41 目标（VS2026 14.52.37025 + llama-cpp-openvino-build 预构建树）。
- `ime_settings_test`：**all checks passed（exit 0）**——新增 M26 用例全绿：model 字段默认/wire/roundtrip/异形类型/patch 设置与清除；`ReadEnvFileValue` 8 例（缺失文件、重复键后胜、BOM、值含 `=`、无尾换行等）；`RemoveEnvFileEntry` 8 例（首行/重复/无键/空内容/CRLF/LF/无尾换行/注释/带空格键）；`CatalogScan`（排序/显示名/大小/默认标记/缺失回退/CRLF-空格 Trim/空目录与缺失目录报错）；`IsModelId`（穿越/盘符/未知/空）；`OpenVinoKindAvailable` 与 ggml 注册表扫描一致。既有用例（M14 上下文、env 合并）无回归。
- `ime_context_test`（MNN + cpu）：exit 0。
- `run-existing-tests`（-Label m26，隔离实例）：**5/5 passed**——dict 708,370 词条/40,549 符号、cand、probe、test_client nihao 28 候选 top-1 你好、ctx1。
- web：`pnpm install --frozen-lockfile`（659 包）+ `pnpm --filter web build`（tsc -b && vite build，1969 modules）✓；`pnpm --filter web lint`（eslint）exit 0。prettier --check 对 3 个改动文件不通过，但基线 HEAD 同样不通过（原有 230 字符 className 长行），仓库无 prettier 门禁 → 不整文件重排、保持 diff 收敛。

假包隔离验证（`dist/m26-verify/m26-verify.ps1`，mnn/cpm5/dual 各一套：wt-26 构建 exe+DLL、NPU 件剔除的 OV 运行时、gguf 复制、packaging VBS、独立端口 43601-3/管道/数据目录），19:52:03–19:52:50 +08，**114 断言 0 失败**：

- 每包：`/api/models` 目录=包内 model、清单/大小/默认/当前/next 全对；`/api/devices` npu available=false（NPU 运行时剔除）、igpu/cpu available=true；`/api/status` device=cpu。
- `model:"..\evil.gguf"` 与包外 ID → 400 且会话 env 零写入；保存 → settings.json + env 镜像 → `/api/backend/restart` → 后继 loader 日志（`llama_model_loader: loaded meta data ... from *.gguf`）为所选模型；dual 切 MNN、clear 后回 CPM5/MNN 默认。
- 外部覆盖：会话 env 写入 model-prep 绝对路径（与包内 CPM5 同 leaf）→ restart → `current.id=null`、`next.source=session-env` → 清除 → restart → 回包默认。
- live 只读探测：`127.0.0.1:40001`（PF 安装，pid 15524，19:12:33 启动，早于本任务）对 `/api/models` 返回 SPA 兜底 HTML（旧契约）——前端 json 解析失败路径即「旧版后端」降级提示。任务交接所称 pid 6088 已在 19:12 前被更早的 live 重启取代；本任务未触碰任何 live 进程（假包进程按 exe 路径过滤清理）。

## 边界

- 未改：`apps/packaging/**`、`apps/ime/**`、`apps/server/**`（纯资产，无测试适用项）、`packages/ui/**`、live 安装目录、M25 文件。
- `GET /api/models` 的 current 取进程 env（VBS 链路结果）；dev 态 argv[1] 直传模型不经 env 时 current 为空（管理页显示 `-`），包路径不受影响。
- 重启确认条在模型卡为独立 state（`confirmRestartModel`），与设备卡确认条互不干扰。

## Follow-ups

- live 覆盖安装 0.9.0+ 后，管理页模型卡/设备过滤在真实包上复核（本任务为假包隔离验证）。
- 0.8.0 形态包（无 model-default.txt）依赖 MNN 回退名——已在目录扫描单测覆盖；真实 0.8.0 覆盖安装场景未跑。