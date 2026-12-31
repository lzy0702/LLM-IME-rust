# Web 上下文设置实施计划（M16）

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 在管理页（AdminPage）新增「上下文长度 contextSize（默认 4096，范围 1024–8192）与上下文槽数 contextSlots（默认 1，范围 1–8）」两项数字设置，走现有保存流程持久化，并明确提示重启后端后生效。

**Architecture:** 纯前端改动。`ImeSettings` 增加 `contextSize`/`contextSlots` 两个 number 字段，`ImeSettingsPatch` 经 `Partial` 自动获得同名字段；AdminPage「推理设备」卡片内新增「推理上下文」分区，控件完全复刻「每页候选数」的 type=number Input 模式（onChange 写 state，onBlur/Enter 提交：parseInt → NaN 恢复当前值 → clamp → 变化才 save）。保存/重启复用现有 `save()`、`confirmRestart` 面板、`restartBackend()` 轮询与 `refreshAll()`。后端契约由 M14 提供（POST /api/settings 同名字段、范围校验、持久化，重启后引擎按新值加载），本任务不改 C++。

**Tech Stack:** React 19 + TypeScript + Vite + Tailwind CSS 4 + shadcn/ui（Card/Input/Button），@tanstack/react-router；apps/web 无测试运行器。

**Spec:** M16 mission Context（用户原话）+ M14 契约：ImeSettings 新增 `contextSize:number`（默认 4096，1024–8192）与 `contextSlots:number`（默认 1，1–8），PATCH 同名字段，重启后生效。引擎侧对应 `apps/backend-cpp/src/engine.h` 的 `context_size = 4096`（`cparams.n_ctx`）。

## Global Constraints

- 只改 `apps/web` 与本计划文档；不改 C++（M14 负责）。
- 数字输入完全沿用「每页候选数」既有模式：parseInt 失败恢复当前值；`Math.min/max` clamp 到范围；与当前值相同则不保存。
- 上下文保存后的提示必须写「重启后端后生效」，不得写「立即生效」。
- 复用现有重启确认面板、`restartBackend()` 轮询（readyAt 前进）与 `refreshAll()`；设备选择、确认/取消按钮、轮询刷新流程不变，仅文案泛化为同时覆盖上下文。
- 设备/模型/PROMPT_DEDUP（`LLM_IME_PROMPT_DEDUP`，后端 env）等既有设置与交互不受影响。
- apps/web 无 test script、仓库无 vitest → 不新建测试设施；验证 = `pnpm --filter web typecheck`、`pnpm --filter web build`、`pnpm --filter web lint`。
- 所有 Bash 后台运行；PowerShell 一律 pwsh 且开头 `[Console]::OutputEncoding=[Text.Encoding]::UTF8`；时间用北京时间（UTC+8）。

## Review Focus

- 旧后端（settings 快照无 contextSize/contextSlots）→ 输入框回退默认 4096/1（`?? DEFAULT_*`），页面不报错，保存响应同步不崩。
- 越界/非法输入（0、99999、空串、abc）→ 与 pageSize 一致：NaN 恢复当前值，否则 clamp 到 1024–8192 / 1–8。
- 保存上下文后 notice 为「上下文设置已保存，重启后端后生效」；设备保存的 notice 文案不变。
- 确认面板 / 应用并重启按钮 / 轮询刷新流程不变（仅文案泛化）。
- loadSettings 与 save 响应回填后，两个输入框与服务端值一致。

---

### Task 1: 扩展类型（api-types.ts）

**Files:**

- Modify: `apps/web/src/lib/api-types.ts`（ImeSettings，约 26–41 行）

**Interfaces:**

- Produces: `ImeSettings.contextSize: number`、`ImeSettings.contextSlots: number`；`ImeSettingsPatch`（= `Partial<Omit<ImeSettings, "pageKeys">> & { pageKeys?: ... }`）自动获得 `contextSize?`/`contextSlots?`，Patch 定义本身无需改动。

- [ ] **Step 1:** 在 `ImeSettings.device` 字段后追加：

```ts
contextSize: number // LLM 上下文长度（引擎 n_ctx，token；重启后端后生效）
contextSlots: number // 引擎上下文槽数（重启后端后生效）
```

- [ ] **Step 2: 验证** `pnpm --filter web typecheck` 通过（纯增量，admin-page 尚未引用新字段）。
- [ ] **Step 3: Commit** `git add apps/web/src/lib/api-types.ts && git commit -m "feat(web): add contextSize/contextSlots to ImeSettings"`

### Task 2: AdminPage 上下文控件与保存/重启文案

**Files:**

- Modify: `apps/web/src/routes/admin-page.tsx`

**Interfaces:**

- Consumes: Task 1 的 `ImeSettings.contextSize/contextSlots`（Patch 中为可选）。
- Produces: 常量 `MIN_CONTEXT_SIZE=1024`/`MAX_CONTEXT_SIZE=8192`/`DEFAULT_CONTEXT_SIZE=4096`、`MIN_CONTEXT_SLOTS=1`/`MAX_CONTEXT_SLOTS=8`/`DEFAULT_CONTEXT_SLOTS=1`；state `contextSizeInput`/`contextSlotsInput`；回调 `submitContextSize`/`submitContextSlots`；「推理上下文」section（位于「推理设备」卡片 deviceSupported 分支内、设备信息行之后、restartScriptPath 块之前）。

- [ ] **Step 1: 常量与 state**：在 `MAX_FONT_SIZE` 常量块后追加上述 6 个常量；组件内在 `fontSizeInput` state 后追加 `contextSizeInput`/`contextSlotsInput`（初始 `String(DEFAULT_CONTEXT_SIZE)`/`String(DEFAULT_CONTEXT_SLOTS)`）。
- [ ] **Step 2: 响应同步**：`loadSettings` 与 `save` 中 `setFontSizeInput(...)` 之后各追加 `setContextSizeInput(String(next.contextSize ?? DEFAULT_CONTEXT_SIZE))` 与 `setContextSlotsInput(String(next.contextSlots ?? DEFAULT_CONTEXT_SLOTS))`（旧后端缺字段时回退默认）。
- [ ] **Step 3: save() 提示**：在 device 文案块之后追加：`patch.contextSize !== undefined || patch.contextSlots !== undefined` 时 `setNotice("上下文设置已保存，重启后端后生效")`。
- [ ] **Step 4: 提交回调**：仿 `submitPageSize`/`submitFontSize` 写 `submitContextSize`/`submitContextSlots`：parseInt 失败 → `set*(String(current))` 返回；否则 clamp 后回填输入框，`next !== current` 才 `void save({ contextSize: next })`（槽数同理 `contextSlots`）。current 回退 `settings?.contextSize ?? DEFAULT_CONTEXT_SIZE`、`settings?.contextSlots ?? DEFAULT_CONTEXT_SLOTS`。
- [ ] **Step 5: UI**：在「推理设备」卡片 deviceSupported 分支内、设备信息行之后与 `restartScriptPath` 块之前插入：

```tsx
<section className="space-y-3">
  <SectionTitle
    title="推理上下文"
    description="上下文长度与槽数由后端启动时加载引擎，修改并保存后需重启后端生效。"
  />
  <SettingRow
    label="上下文长度"
    hint={`引擎上下文窗口（token），范围 ${MIN_CONTEXT_SIZE}–${MAX_CONTEXT_SIZE}`}
    control={<Input type="number" min={MIN_CONTEXT_SIZE} max={MAX_CONTEXT_SIZE} … />}
  />
  <SettingRow
    label="上下文槽数"
    hint={`引擎上下文槽数，范围 ${MIN_CONTEXT_SLOTS}–${MAX_CONTEXT_SLOTS}`}
    control={<Input type="number" min={MIN_CONTEXT_SLOTS} max={MAX_CONTEXT_SLOTS} … />}
  />
</section>
```

两个 Input 的 value/onChange/onBlur/onKeyDown(Enter→blur)/`disabled={!settings}` 与「每页候选数」逐项一致；长度输入框 `className="w-24 text-center"`（4 位数），槽数 `w-20`。

- [ ] **Step 6: 重启文案泛化**（交互与流程不变）：确认面板「确认应用设备偏好并重启？」→「确认应用已保存的设置并重启？」；按钮下提示「设备偏好已写入启动 env，重启后按新设备加载模型。」→「重启后按最新保存的设置（设备偏好、上下文长度/槽数）重新加载模型。」；重启成功 notice「后端已重启，设备偏好已生效」→「后端已重启，设置已生效」；无启动脚本回退文案「设备偏好已保存，请手动重启后端生效」→「已保存的设置请手动重启后端生效」。
- [ ] **Step 7: 验证** `pnpm --filter web typecheck`、`pnpm --filter web build`、`pnpm --filter web lint` 全部通过。
- [ ] **Step 8: Commit** `git add apps/web/src/routes/admin-page.tsx && git commit -m "feat(web): context size and slots settings in admin page"`

### Task 3: 收尾核对

- [ ] 通读 admin-page.tsx：上下文相关提示无「立即生效」残留；设备 select、确认/取消、重启轮询、deviceEnvPath 展示均未改动。
- [ ] `git status` 干净（仅本任务文件）；tower.complete 汇报（北京时间）。
