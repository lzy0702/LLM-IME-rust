import { useCallback, useEffect, useRef, useState, type ReactNode } from "react"
import { LoaderCircleIcon, RefreshCcwIcon } from "lucide-react"

import { Badge } from "@workspace/ui/components/badge"
import { Button } from "@workspace/ui/components/button"
import {
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
} from "@workspace/ui/components/card"
import { Input } from "@workspace/ui/components/input"
import { Switch } from "@workspace/ui/components/switch"

import {
  api,
  type CharsetMode,
  type DevicePreference,
  type DeviceStatus,
  type EngineStatus,
  type ImeSettings,
  type ImeSettingsPatch,
  type ModelsResponse,
  type PunctStyle,
} from "@/lib/api.ts"

const MIN_PAGE_SIZE = 1
const MAX_PAGE_SIZE = 9
const MIN_FONT_SIZE = 8
const MAX_FONT_SIZE = 32
const DEFAULT_FONT_SIZE = 14
const MIN_CONTEXT_SIZE = 1024
const MAX_CONTEXT_SIZE = 8192
const DEFAULT_CONTEXT_SIZE = 4096
const MIN_CONTEXT_SLOTS = 1
const MAX_CONTEXT_SLOTS = 8
const DEFAULT_CONTEXT_SLOTS = 4

const charsetOptions = [
  { value: "off", label: "关闭" },
  { value: "simplified", label: "简体" },
  { value: "traditional", label: "繁体" },
] as const satisfies ReadonlyArray<{ value: CharsetMode; label: string }>

const punctStyleOptions = [
  { value: "full", label: "全角" },
  { value: "half", label: "半角" },
  { value: "auto", label: "自动" },
] as const satisfies ReadonlyArray<{ value: PunctStyle; label: string }>

// 规范设备值与后端 settings.device / LLM_IME_DEVICE 对齐（cuda→dgpu、vulkan→igpu 由后端归一化）。
// auto 在后端映射为 Intel 核显（OpenVINO GPU.0），并不会优先 CUDA 独显；安装包默认 LLM_IME_DEVICE=cpu。
const deviceOptions = [
  { value: "auto", label: "自动选择", hint: "自动（映射为 Intel 核显 OpenVINO GPU.0）；安装包默认 CPU" },
  { value: "cpu", label: "CPU", hint: "通用性最好，无需附加包" },
  { value: "igpu", label: "核显 iGPU", hint: "OpenVINO / Vulkan 路径" },
  { value: "npu", label: "NPU", hint: "OpenVINO 路径，部分模型/平台可能无效" },
  { value: "dgpu", label: "独显 dGPU（CUDA）", hint: "需 NVIDIA 独显与 CUDA 附加包" },
] as const satisfies ReadonlyArray<{
  value: DevicePreference
  label: string
  hint: string
}>

const deviceKindLabels: Record<string, string> = {
  cpu: "CPU",
  igpu: "核显 iGPU",
  npu: "NPU",
  dgpu: "独显 dGPU",
}

function describeDevice(device: DeviceStatus) {
  const kind = deviceKindLabels[device.kind] ?? device.kind
  return `${kind} · ${device.name}（${device.backend}）`
}

// 推理设备 / 推理模型下拉共用的样式。
const selectClassName =
  "h-8 rounded-lg border border-input bg-transparent px-2.5 py-1 text-sm text-foreground transition-colors outline-none scheme-light focus-visible:border-ring focus-visible:ring-3 focus-visible:ring-ring/50 disabled:cursor-not-allowed disabled:opacity-50 dark:bg-input/30 dark:scheme-dark"

function formatModelSize(bytes: number) {
  if (!Number.isFinite(bytes) || bytes <= 0) return "-"
  const mb = bytes / (1024 * 1024)
  return mb >= 1024 ? `${(mb / 1024).toFixed(2)} GB` : `${mb.toFixed(1)} MB`
}

const hardSwitchOptions = [
  {
    key: "fuzzy",
    label: "模糊拼音",
    hint: "z / zh、c / ch、s / sh、an / ang 等混同",
    patch: (value: boolean): ImeSettingsPatch => ({ fuzzy: value }),
  },
  {
    key: "jianpin",
    label: "简拼",
    hint: "用首字母缩写输入词组",
    patch: (value: boolean): ImeSettingsPatch => ({ jianpin: value }),
  },
  {
    key: "autoCorrect",
    label: "自动拼音纠错",
    hint: "自动修正常见的拼音笔误",
    patch: (value: boolean): ImeSettingsPatch => ({ autoCorrect: value }),
  },
  {
    key: "shuangpin",
    label: "双拼",
    hint: "自然码双拼方案",
    patch: (value: boolean): ImeSettingsPatch => ({ shuangpin: value }),
  },
  {
    key: "camelCaseEnglish",
    label: "英文驼峰输入",
    hint: "开启后大小写混合的英文串（如 getUserName、XMLHttpRequest）整段保留为英文，不按大写边界转拼音",
    patch: (value: boolean): ImeSettingsPatch => ({ camelCaseEnglish: value }),
  },
] as const

const pageKeyOptions = [
  {
    key: "commaPeriod",
    label: "逗号 / 句号",
    keys: "， 。",
    patch: (value: boolean): ImeSettingsPatch => ({
      pageKeys: { commaPeriod: value },
    }),
  },
  {
    key: "minusEqual",
    label: "减号 / 等号",
    keys: "- =",
    patch: (value: boolean): ImeSettingsPatch => ({
      pageKeys: { minusEqual: value },
    }),
  },
  {
    key: "brackets",
    label: "方括号",
    keys: "[ ]",
    patch: (value: boolean): ImeSettingsPatch => ({
      pageKeys: { brackets: value },
    }),
  },
  {
    key: "pageUpDown",
    label: "PageUp / PageDown",
    keys: "PgUp PgDn",
    patch: (value: boolean): ImeSettingsPatch => ({
      pageKeys: { pageUpDown: value },
    }),
  },
] as const

function getErrorMessage(error: unknown) {
  return error instanceof Error ? error.message : String(error)
}

function formatDateTime(timestamp: number) {
  return new Date(timestamp).toLocaleString()
}

export function AdminPage() {
  const [status, setStatus] = useState<EngineStatus | null>(null)
  const [settings, setSettings] = useState<ImeSettings | null>(null)
  const [pageSizeInput, setPageSizeInput] = useState(String(MAX_PAGE_SIZE))
  const [fontSizeInput, setFontSizeInput] = useState(String(DEFAULT_FONT_SIZE))
  const [contextSizeInput, setContextSizeInput] = useState(
    String(DEFAULT_CONTEXT_SIZE)
  )
  const [contextSlotsInput, setContextSlotsInput] = useState(
    String(DEFAULT_CONTEXT_SLOTS)
  )
  const [devices, setDevices] = useState<DeviceStatus[] | null>(null)
  const [deviceEnvPath, setDeviceEnvPath] = useState<string | null>(null)
  const [restartScriptPath, setRestartScriptPath] = useState<string | null>(null)
  const [models, setModels] = useState<ModelsResponse | null>(null)
  const [modelsError, setModelsError] = useState<string | null>(null)
  const [isLoading, setIsLoading] = useState(false)
  const [isSaving, setIsSaving] = useState(false)
  const [isRestarting, setIsRestarting] = useState(false)
  const [confirmRestart, setConfirmRestart] = useState(false)
  const [confirmRestartModel, setConfirmRestartModel] = useState(false)
  const [notice, setNotice] = useState<string | null>(null)
  const [error, setError] = useState<string | null>(null)
  const unmountedRef = useRef(false)

  useEffect(() => {
    unmountedRef.current = false
    return () => {
      unmountedRef.current = true
    }
  }, [])

  const loadStatus = useCallback(async () => {
    setError(null)

    try {
      setStatus(await api.status())
    } catch (requestError) {
      setStatus(null)
      setError(getErrorMessage(requestError))
    }
  }, [])

  const loadSettings = useCallback(async () => {
    setError(null)

    try {
      const result = await api.settings()
      const next = result.settings
      if (
        !next ||
        !next.charset ||
        !next.punctStyle ||
        typeof next.fontSize !== "number"
      ) {
        throw new Error(
          "当前后端进程仍在运行旧版本，未提供候选字号/标点风格设置；请重启后端服务"
        )
      }
      setSettings(next)
      setDeviceEnvPath(result.deviceEnvPath ?? null)
      setRestartScriptPath(result.restartScriptPath ?? null)
      setPageSizeInput(String(next.pageSize))
      setFontSizeInput(String(next.fontSize))
      setContextSizeInput(String(next.contextSize ?? DEFAULT_CONTEXT_SIZE))
      setContextSlotsInput(String(next.contextSlots ?? DEFAULT_CONTEXT_SLOTS))
    } catch (requestError) {
      setError(getErrorMessage(requestError))
    }
  }, [])

  // 设备探测可能较慢/失败（无 CUDA/OpenVINO 环境），失败时仅降级为「未检测」，不阻塞页面。
  const loadDevices = useCallback(async () => {
    try {
      const list = await api.devices()
      setDevices(Array.isArray(list) ? list : null)
    } catch {
      setDevices(null)
    }
  }, [])

  // 模型枚举可能失败（旧版后端无 /api/models、模型目录缺失），失败时仅降级模型卡。
  const loadModels = useCallback(async () => {
    try {
      const result = await api.models()
      setModels(result)
      setModelsError(result.error ?? null)
    } catch (requestError) {
      setModels(null)
      setModelsError(getErrorMessage(requestError))
    }
  }, [])

  const refreshAll = useCallback(async () => {
    setIsLoading(true)
    try {
      await Promise.all([loadStatus(), loadSettings(), loadDevices(), loadModels()])
    } finally {
      setIsLoading(false)
    }
  }, [loadStatus, loadSettings, loadDevices, loadModels])

  useEffect(() => {
    void refreshAll()
  }, [refreshAll])

  const save = useCallback(async (patch: ImeSettingsPatch) => {
    setIsSaving(true)
    setError(null)
    setNotice(null)

    try {
      const result = await api.updateSettings(patch)
      const next = result.settings
      if (!next) {
        throw new Error(
          "当前后端进程仍在运行旧版本，未提供输入法设置接口；请重启后端服务"
        )
      }
      setSettings(next)
      setDeviceEnvPath(result.deviceEnvPath ?? null)
      setRestartScriptPath(result.restartScriptPath ?? null)
      setPageSizeInput(String(next.pageSize))
      setFontSizeInput(String(next.fontSize))
      setContextSizeInput(String(next.contextSize ?? DEFAULT_CONTEXT_SIZE))
      setContextSlotsInput(String(next.contextSlots ?? DEFAULT_CONTEXT_SLOTS))
      setNotice("设置已保存并立即生效")
      if (patch.device !== undefined) {
        const deviceSync = result.deviceSync
        if (deviceSync?.error) {
          setNotice(`设备偏好已保存，但写入启动 env 失败：${deviceSync.error}`)
        } else if (deviceSync?.restartRequired) {
          setNotice(
            `设备偏好已保存并写入 ${deviceSync.path ?? "backend-launch.env"}，重启后端后生效`
          )
        } else {
          setNotice("设备偏好已保存，与当前生效设备一致")
        }
      }
      if (patch.contextSize !== undefined || patch.contextSlots !== undefined) {
        const contextSync = result.contextSync
        if (contextSync?.error) {
          setNotice(`上下文设置已保存，但写入启动 env 失败：${contextSync.error}`)
        } else if (contextSync?.restartRequired) {
          setNotice(
            `上下文设置已保存并写入 ${contextSync.path ?? "backend-launch.env"}，重启后端后生效`
          )
        } else {
          setNotice("上下文设置已保存，与当前生效值一致")
        }
      }
      if (patch.model !== undefined) {
        const modelSync = result.modelSync
        if (modelSync?.error) {
          setNotice(`模型选择已保存，但写入启动 env 失败：${modelSync.error}`)
        } else if (modelSync?.cleared) {
          setNotice(
            modelSync.changed
              ? "模型覆盖已清除，重启后端后使用包默认模型"
              : "模型覆盖已清除，与当前启动配置一致"
          )
        } else if (modelSync?.restartRequired) {
          setNotice(
            `模型已选择并写入 ${modelSync.path ?? "backend-launch.env"}，重启后端后生效`
          )
        } else {
          setNotice("模型与当前启动配置一致")
        }
        void loadModels()
      }
    } catch (requestError) {
      setError(getErrorMessage(requestError))
    } finally {
      setIsSaving(false)
    }
  }, [loadModels])

  const submitPageSize = useCallback(() => {
    const parsed = Number.parseInt(pageSizeInput, 10)
    const current = settings?.pageSize ?? MAX_PAGE_SIZE
    if (!Number.isFinite(parsed)) {
      setPageSizeInput(String(current))
      return
    }

    const next = Math.min(MAX_PAGE_SIZE, Math.max(MIN_PAGE_SIZE, parsed))
    setPageSizeInput(String(next))
    if (next !== current) {
      void save({ pageSize: next })
    }
  }, [pageSizeInput, settings?.pageSize, save])

  const submitFontSize = useCallback(() => {
    const parsed = Number.parseInt(fontSizeInput, 10)
    const current = settings?.fontSize ?? DEFAULT_FONT_SIZE
    if (!Number.isFinite(parsed)) {
      setFontSizeInput(String(current))
      return
    }

    const next = Math.min(MAX_FONT_SIZE, Math.max(MIN_FONT_SIZE, parsed))
    setFontSizeInput(String(next))
    if (next !== current) {
      void save({ fontSize: next })
    }
  }, [fontSizeInput, settings?.fontSize, save])

  const submitContextSize = useCallback(() => {
    const parsed = Number.parseInt(contextSizeInput, 10)
    const current = settings?.contextSize ?? DEFAULT_CONTEXT_SIZE
    if (!Number.isFinite(parsed)) {
      setContextSizeInput(String(current))
      return
    }

    const next = Math.min(MAX_CONTEXT_SIZE, Math.max(MIN_CONTEXT_SIZE, parsed))
    setContextSizeInput(String(next))
    if (next !== current) {
      void save({ contextSize: next })
    }
  }, [contextSizeInput, settings?.contextSize, save])

  const submitContextSlots = useCallback(() => {
    const parsed = Number.parseInt(contextSlotsInput, 10)
    const current = settings?.contextSlots ?? DEFAULT_CONTEXT_SLOTS
    if (!Number.isFinite(parsed)) {
      setContextSlotsInput(String(current))
      return
    }

    const next = Math.min(MAX_CONTEXT_SLOTS, Math.max(MIN_CONTEXT_SLOTS, parsed))
    setContextSlotsInput(String(next))
    if (next !== current) {
      void save({ contextSlots: next })
    }
  }, [contextSlotsInput, settings?.contextSlots, save])

  // 应用已保存设置（设备偏好、上下文）并重启后端：POST 后旧进程自行退出，新进程按启动配置加载模型，
  // 这里轮询 /api/status 直到新进程就绪（readyAt 前进），再整体刷新。
  const restartBackend = useCallback(async () => {
    setConfirmRestart(false)
    setConfirmRestartModel(false)
    setIsRestarting(true)
    setError(null)
    setNotice("后端重启中，等待新进程就绪…")
    const prevReadyAt = status?.readyAt ?? 0
    try {
      await api.restartBackend()
      const deadline = Date.now() + 90_000
      let ready = false
      while (!unmountedRef.current && Date.now() < deadline) {
        await new Promise((resolve) => setTimeout(resolve, 2000))
        try {
          const next = await api.status()
          if (next && typeof next.readyAt === "number" && next.readyAt > prevReadyAt) {
            ready = true
            break
          }
        } catch {
          // 新进程尚未就绪，继续等待
        }
      }
      if (unmountedRef.current) return
      await refreshAll()
      if (unmountedRef.current) return
      if (ready) {
        setNotice("后端已重启，设置已生效")
      } else {
        setError("等待后端重启超时（90 秒），请手动刷新状态；若仍离线请检查后端日志")
      }
    } catch (requestError) {
      setError(getErrorMessage(requestError))
    } finally {
      if (!unmountedRef.current) setIsRestarting(false)
    }
  }, [status?.readyAt, refreshAll])

  const deviceSupported = typeof settings?.device === "string"
  const activeDevice = status?.device ?? null
  const devicePending = Boolean(
    deviceSupported &&
      settings &&
      settings.device !== "auto" &&
      activeDevice &&
      settings.device !== activeDevice.kind
  )
  const selectedDeviceOption = deviceOptions.find(
    (option) => option.value === (settings?.device ?? "auto")
  )
  const selectedDeviceInfo =
    settings && settings.device !== "auto"
      ? (devices?.find((device) => device.kind === settings.device) ?? null)
      : null
  const deviceAvailability = (kind: DevicePreference) => {
    if (kind === "auto" || !devices) return ""
    const info = devices.find((device) => device.kind === kind)
    return info?.available ? "（本机可用）" : "（本机未检测到）"
  }
  // M26：设备选项只列运行时实际可用者（auto/cpu 恒可用；已保存值保留展示 + 回退提示）。
  const deviceOptionVisible = (value: DevicePreference) =>
    value === "auto" ||
    value === "cpu" ||
    settings?.device === value ||
    Boolean(devices?.some((device) => device.kind === value && device.available))
  const selectedDeviceUnavailable =
    Boolean(settings) &&
    settings !== null &&
    settings.device !== "auto" &&
    Boolean(devices) &&
    !devices!.some((device) => device.kind === settings!.device && device.available)

  // M26 模型：当前选择、包内/外部标识、下次启动与选择的差异（覆盖面板/徽标依据）。
  const selectedModelId = settings?.model ?? ""
  const expectedModelSource = selectedModelId ? "session-env" : "model-default"
  const expectedModelId = selectedModelId || models?.defaultId || null
  const modelOverride = models?.next ?? null
  const modelDiffersFromSelection = Boolean(modelOverride?.path) && (
    modelOverride!.source !== expectedModelSource || modelOverride!.id !== expectedModelId
  )
  const currentModelLabel = (() => {
    const current = models?.current
    if (!current?.path) return "-"
    const entry = current.id
      ? models?.models.find((item) => item.id === current.id)
      : undefined
    return entry ? entry.name : current.path
  })()

  return (
    <div className="space-y-6">
      <Card>
        <CardHeader className="gap-4">
          <div className="flex items-center justify-between gap-3">
            <div className="space-y-2">
              <CardTitle>服务状态</CardTitle>
              <CardDescription>
                当前统一服务的引擎可用性和运行计数。
              </CardDescription>
            </div>
            <Button
              variant="outline"
              size="sm"
              onClick={() => void refreshAll()}
              disabled={isLoading}
            >
              {isLoading ? (
                <LoaderCircleIcon className="size-4 animate-spin" />
              ) : (
                <RefreshCcwIcon className="size-4" />
              )}
              刷新
            </Button>
          </div>
          <div className="flex flex-wrap items-center gap-2">
            <Badge variant={status ? "default" : "destructive"}>
              {status ? "在线" : "离线"}
            </Badge>
            {isLoading ? (
              <Badge variant="secondary" className="gap-1">
                <LoaderCircleIcon className="size-3.5 animate-spin" />
                检查中
              </Badge>
            ) : null}
            {error ? <Badge variant="destructive">{error}</Badge> : null}
          </div>
        </CardHeader>
        <CardContent className="grid gap-4 md:grid-cols-2 xl:grid-cols-4">
          <AdminMetric
            label="就绪时间"
            value={status ? formatDateTime(status.readyAt) : "-"}
          />
          <AdminMetric
            label="用户词数"
            value={status ? String(status.userWordCount) : "-"}
          />
          <AdminMetric
            label="上下文 token"
            value={status ? String(status.contextTokenCount) : "-"}
          />
          <AdminMetric
            label="累计输入字数"
            value={status ? String(status.ziCount) : "-"}
          />
          <AdminMetric label="监听地址" value={status?.url ?? "-"} />
        </CardContent>
      </Card>

      <Card>
        <CardHeader className="gap-3">
          <div className="space-y-2">
            <CardTitle>输入法设置</CardTitle>
            <CardDescription>
              所有选项保存后立即生效：输入选项（模糊拼音、简拼、简繁转换、英文驼峰输入等）由引擎消费；
              每页候选数、翻页键、候选字号与标点风格由原生 TSF 前端（LlmIme.dll）直接读取。
            </CardDescription>
          </div>
          {notice ? (
            <p className="rounded-lg bg-muted px-3 py-2 text-xs text-muted-foreground">
              {notice}
            </p>
          ) : null}
        </CardHeader>
        <CardContent className="grid gap-6 lg:grid-cols-2">
          <section className="space-y-3">
            <SectionTitle
              title="输入选项"
              description="保存后立即写入后端设置，无需重新部署。"
            />
            {hardSwitchOptions.map((option) => (
              <SettingRow
                key={option.key}
                label={option.label}
                hint={option.hint}
                control={
                  <Switch
                    checked={settings?.[option.key] ?? false}
                    disabled={!settings || isSaving}
                    onCheckedChange={(checked) =>
                      void save(option.patch(checked))
                    }
                  />
                }
              />
            ))}
            <SettingRow
              label="简繁转换"
              hint="简体 / 繁体统一转换候选并去重，关闭时保持原样"
              control={
                <SegmentedControl
                  label="简繁转换"
                  value={settings?.charset}
                  options={charsetOptions}
                  disabled={!settings || isSaving}
                  onChange={(charset) => void save({ charset })}
                />
              }
            />
            <SettingRow
              label="标点风格"
              hint="全角：中英混排一律全角，数字之间的 . 仍是半角小数点；半角：全部 ASCII；自动：跟随上文，英文/数字后半角"
              control={
                <SegmentedControl
                  label="标点风格"
                  value={settings?.punctStyle}
                  options={punctStyleOptions}
                  disabled={!settings || isSaving}
                  onChange={(punctStyle) => void save({ punctStyle })}
                />
              }
            />
          </section>

          <section className="space-y-3">
            <SectionTitle
              title="候选与显示"
              description="模仿微软拼音：默认每页 9 个候选，翻页键可分别开关，全部由 TSF 前端直接消费。"
            />
            <SettingRow
              label="每页候选数"
              hint="每页候选数，范围 1–9"
              control={
                <Input
                  type="number"
                  min={MIN_PAGE_SIZE}
                  max={MAX_PAGE_SIZE}
                  value={pageSizeInput}
                  disabled={!settings}
                  onChange={(event) => setPageSizeInput(event.target.value)}
                  onBlur={submitPageSize}
                  onKeyDown={(event) => {
                    if (event.key === "Enter") {
                      event.currentTarget.blur()
                    }
                  }}
                  className="w-20 text-center"
                />
              }
            />
            <SettingRow
              label="候选字号"
              hint={`范围 ${MIN_FONT_SIZE}–${MAX_FONT_SIZE}：候选窗经设置同步实时生效`}
              control={
                <div className="flex items-center gap-3">
                  <input
                    type="range"
                    aria-label="候选字号"
                    min={MIN_FONT_SIZE}
                    max={MAX_FONT_SIZE}
                    value={Math.min(
                      MAX_FONT_SIZE,
                      Math.max(
                        MIN_FONT_SIZE,
                        Number(fontSizeInput) || DEFAULT_FONT_SIZE
                      )
                    )}
                    disabled={!settings}
                    onChange={(event) => setFontSizeInput(event.target.value)}
                    onPointerUp={submitFontSize}
                    onKeyUp={submitFontSize}
                    className="h-2 w-28 cursor-pointer accent-primary disabled:cursor-not-allowed disabled:opacity-50"
                  />
                  <Input
                    type="number"
                    min={MIN_FONT_SIZE}
                    max={MAX_FONT_SIZE}
                    value={fontSizeInput}
                    disabled={!settings}
                    onChange={(event) => setFontSizeInput(event.target.value)}
                    onBlur={submitFontSize}
                    onKeyDown={(event) => {
                      if (event.key === "Enter") {
                        event.currentTarget.blur()
                      }
                    }}
                    className="w-20 text-center"
                  />
                </div>
              }
            />
            {pageKeyOptions.map((option) => (
              <SettingRow
                key={option.key}
                label={option.label}
                hint={`翻页键：${option.keys}`}
                control={
                  <div className="flex items-center gap-3">
                    <KeyHint keys={option.keys} />
                    <Switch
                      checked={settings?.pageKeys[option.key] ?? false}
                      disabled={!settings || isSaving}
                      onCheckedChange={(checked) =>
                        void save(option.patch(checked))
                      }
                    />
                  </div>
                }
              />
            ))}
          </section>
        </CardContent>
      </Card>

      <Card>
        <CardHeader className="gap-3">
          <div className="space-y-2">
            <CardTitle>推理设备</CardTitle>
            <CardDescription>
              LLM 推理设备在后端启动时加载，切换设备需重启后端生效；重启只影响本会话后端，
              不影响其它登录会话。
            </CardDescription>
          </div>
          <div className="flex flex-wrap items-center gap-2">
            <Badge variant="secondary">
              当前生效：{activeDevice ? describeDevice(activeDevice) : "-"}
            </Badge>
            {devicePending && selectedDeviceOption ? (
              <Badge variant="outline">
                偏好「{selectedDeviceOption.label}」待重启生效
              </Badge>
            ) : null}
            {isRestarting ? (
              <Badge variant="secondary" className="gap-1">
                <LoaderCircleIcon className="size-3.5 animate-spin" />
                重启中
              </Badge>
            ) : null}
          </div>
        </CardHeader>
        <CardContent className="space-y-4">
          {!deviceSupported ? (
            <p className="text-xs text-muted-foreground">
              当前后端进程未提供设备设置（旧版本），请重启或升级后端服务。
            </p>
          ) : (
            <>
              <SettingRow
                label="推理设备"
                hint={selectedDeviceOption?.hint ?? ""}
                control={
                  <select
                    aria-label="推理设备"
                    value={settings?.device ?? "auto"}
                    disabled={!settings || isSaving || isRestarting}
                    onChange={(event) =>
                      void save({
                        device: event.target.value as DevicePreference,
                      })
                    }
                    className={selectClassName}
                  >
                    {deviceOptions
                      .filter((option) => deviceOptionVisible(option.value))
                      .map((option) => (
                        <option
                          key={option.value}
                          value={option.value}
                          className="bg-background text-foreground"
                        >
                          {option.label}
                          {deviceAvailability(option.value)}
                        </option>
                      ))}
                  </select>
                }
              />
              {selectedDeviceInfo ? (
                <p className="text-xs text-muted-foreground">
                  本机检测：{describeDevice(selectedDeviceInfo)}
                  {selectedDeviceInfo.note ? `；${selectedDeviceInfo.note}` : ""}
                </p>
              ) : settings && settings.device !== "auto" && devices ? (
                <p className="text-xs text-muted-foreground">
                  本机未检测到该设备，启动时将回退到自动选择（映射为 Intel 核显，安装包默认 CPU）。
                </p>
              ) : null}
              {selectedDeviceUnavailable && selectedDeviceOption ? (
                <p className="text-xs text-muted-foreground">
                  已保存的「{selectedDeviceOption.label}」本机未检测到，重启后将按启动配置回退
                  （0.9.0 启动脚本把 NPU 映射为 CPU）。
                </p>
              ) : null}
              <section className="space-y-3">
                <SectionTitle
                  title="推理上下文"
                  description="上下文长度与槽数由后端启动时加载引擎，修改并保存后需重启后端生效。"
                />
                <SettingRow
                  label="上下文长度"
                  hint={`引擎上下文窗口（token），范围 ${MIN_CONTEXT_SIZE}–${MAX_CONTEXT_SIZE}`}
                  control={
                    <Input
                      aria-label="上下文长度"
                      type="number"
                      min={MIN_CONTEXT_SIZE}
                      max={MAX_CONTEXT_SIZE}
                      value={contextSizeInput}
                      disabled={!settings || isSaving || isRestarting}
                      onChange={(event) =>
                        setContextSizeInput(event.target.value)
                      }
                      onBlur={submitContextSize}
                      onKeyDown={(event) => {
                        if (event.key === "Enter") {
                          event.currentTarget.blur()
                        }
                      }}
                      className="w-24 text-center"
                    />
                  }
                />
                <SettingRow
                  label="上下文槽数"
                  hint={`多窗口独立常驻上下文槽数，范围 ${MIN_CONTEXT_SLOTS}–${MAX_CONTEXT_SLOTS}（默认 ${DEFAULT_CONTEXT_SLOTS}）；总 KV 池上限 32768 token，超出时自动按槽数收窄单槽长度`}
                  control={
                    <Input
                      aria-label="上下文槽数"
                      type="number"
                      min={MIN_CONTEXT_SLOTS}
                      max={MAX_CONTEXT_SLOTS}
                      step={1}
                      value={contextSlotsInput}
                      disabled={!settings || isSaving || isRestarting}
                      onChange={(event) =>
                        setContextSlotsInput(event.target.value)
                      }
                      onBlur={submitContextSlots}
                      onKeyDown={(event) => {
                        if (event.key === "Enter") {
                          event.currentTarget.blur()
                        }
                      }}
                      className="w-20 text-center"
                    />
                  }
                />
              </section>
              {restartScriptPath ? (
                confirmRestart ? (
                  <div className="flex flex-wrap items-center justify-between gap-3 rounded-xl border bg-card p-4">
                    <p className="text-xs text-muted-foreground">
                      重启将中断当前后端数秒（重新加载模型），确认应用已保存的设置并重启？
                    </p>
                    <div className="flex shrink-0 items-center gap-2">
                      <Button
                        size="sm"
                        disabled={isRestarting}
                        onClick={() => void restartBackend()}
                      >
                        确认重启
                      </Button>
                      <Button
                        size="sm"
                        variant="outline"
                        disabled={isRestarting}
                        onClick={() => setConfirmRestart(false)}
                      >
                        取消
                      </Button>
                    </div>
                  </div>
                ) : (
                  <div className="flex flex-wrap items-center gap-3">
                    <Button
                      variant="outline"
                      size="sm"
                      disabled={isSaving || isRestarting}
                      onClick={() => setConfirmRestart(true)}
                    >
                      应用并重启后端
                    </Button>
                    <p className="text-xs text-muted-foreground">
                      重启后按最新保存的设置（设备偏好、模型、上下文长度与槽数）重新加载模型。
                    </p>
                  </div>
                )
              ) : (
                <p className="text-xs text-muted-foreground">
                  未找到后端启动配置（runtime/backend-launch.txt），无法自动重启；
                  已保存的设置请手动重启后端生效。
                </p>
              )}
            </>
          )}
          {deviceEnvPath ? (
            <p className="text-xs break-all text-muted-foreground">
              设备启动 env：{deviceEnvPath}
            </p>
          ) : null}
        </CardContent>
      </Card>

      <Card>
        <CardHeader className="gap-3">
          <div className="space-y-2">
            <CardTitle>模型</CardTitle>
            <CardDescription>
              包内模型（backend\model）由后端枚举；选择后写入会话设置与
              backend-launch.env，经「应用并重启后端」生效。重启只影响本会话后端，
              不影响其它登录会话。
            </CardDescription>
          </div>
          <div className="flex flex-wrap items-center gap-2">
            <Badge variant="secondary">当前加载：{currentModelLabel}</Badge>
            {models?.current.id === null && models?.current.path ? (
              <Badge variant="outline">外部路径覆盖</Badge>
            ) : null}
            {models?.defaultId ? (
              <Badge variant="outline">包默认：{models.defaultId}</Badge>
            ) : null}
            {modelDiffersFromSelection ? (
              <Badge variant="outline">模型待重启生效</Badge>
            ) : null}
          </div>
        </CardHeader>
        <CardContent className="space-y-4">
          {modelsError ? (
            <p className="text-xs text-muted-foreground">
              模型枚举不可用：{modelsError}。旧版后端（无 /api/models）请重启后端服务后重试。
            </p>
          ) : null}
          {models && !modelsError ? (
            <>
              <SettingRow
                label="推理模型"
                hint={
                  models.models.length === 1
                    ? "本包仅含 1 个模型；保存后需重启后端生效"
                    : `共 ${models.models.length} 个包内模型可选；保存后需重启后端生效`
                }
                control={
                  <select
                    aria-label="推理模型"
                    value={selectedModelId}
                    disabled={
                      !settings || isSaving || isRestarting || models.models.length === 0
                    }
                    onChange={(event) => void save({ model: event.target.value })}
                    className={selectClassName}
                  >
                    <option value="" className="bg-background text-foreground">
                      包默认{models.defaultId ? `（${models.defaultId}）` : ""}
                    </option>
                    {models.models.map((entry) => (
                      <option
                        key={entry.id}
                        value={entry.id}
                        className="bg-background text-foreground"
                      >
                        {entry.name} · {formatModelSize(entry.sizeBytes)}
                        {entry.isDefault ? "（默认）" : ""}
                        {entry.current ? "（当前加载）" : ""}
                      </option>
                    ))}
                  </select>
                }
              />
              <p className="text-xs break-all text-muted-foreground">
                模型目录：{models.catalogDir ?? "-"}
              </p>
              {modelDiffersFromSelection && modelOverride?.path ? (
                <div className="flex flex-wrap items-center justify-between gap-3 rounded-xl border bg-card p-4">
                  <p className="text-xs break-all text-muted-foreground">
                    下次启动实际使用：{modelOverride.path}
                    {modelOverride.id ? `（${modelOverride.id}）` : "（外部路径）"}——来源：
                    {modelOverride.source === "session-env"
                      ? "会话 backend-launch.env"
                      : modelOverride.source === "package-env"
                        ? "包级 backend-launch.env"
                        : "包默认"}
                  </p>
                  {modelOverride.source === "session-env" ? (
                    <Button
                      size="sm"
                      variant="outline"
                      disabled={!settings || isSaving || isRestarting}
                      onClick={() => void save({ model: "" })}
                    >
                      清除覆盖
                    </Button>
                  ) : null}
                </div>
              ) : null}
              {restartScriptPath ? (
                confirmRestartModel ? (
                  <div className="flex flex-wrap items-center justify-between gap-3 rounded-xl border bg-card p-4">
                    <p className="text-xs text-muted-foreground">
                      重启将中断当前后端数秒（重新加载模型），确认应用已保存的设置并重启？
                    </p>
                    <div className="flex shrink-0 items-center gap-2">
                      <Button
                        size="sm"
                        disabled={isRestarting}
                        onClick={() => void restartBackend()}
                      >
                        确认重启
                      </Button>
                      <Button
                        size="sm"
                        variant="outline"
                        disabled={isRestarting}
                        onClick={() => setConfirmRestartModel(false)}
                      >
                        取消
                      </Button>
                    </div>
                  </div>
                ) : (
                  <div className="flex flex-wrap items-center gap-3">
                    <Button
                      variant="outline"
                      size="sm"
                      disabled={isSaving || isRestarting}
                      onClick={() => setConfirmRestartModel(true)}
                    >
                      应用并重启后端
                    </Button>
                    <p className="text-xs text-muted-foreground">
                      重启后按最新保存的设置（设备偏好、模型、上下文长度与槽数）重新加载模型。
                    </p>
                  </div>
                )
              ) : (
                <p className="text-xs text-muted-foreground">
                  未找到后端启动配置（runtime/backend-launch.txt），无法自动重启；
                  已保存的模型选择请手动重启后端生效。
                </p>
              )}
            </>
          ) : null}
        </CardContent>
      </Card>
    </div>
  )
}

function SectionTitle({
  title,
  description,
}: {
  title: string
  description: string
}) {
  return (
    <div className="space-y-1">
      <h3 className="text-sm font-semibold">{title}</h3>
      <p className="text-xs text-muted-foreground">{description}</p>
    </div>
  )
}

function SegmentedControl<T extends string>({
  label,
  value,
  options,
  disabled,
  onChange,
}: {
  label: string
  value: T | undefined
  options: ReadonlyArray<{ value: T; label: string }>
  disabled: boolean
  onChange: (value: T) => void
}) {
  return (
    <div
      className="inline-flex rounded-lg border border-input bg-muted/40 p-0.5"
      role="group"
      aria-label={label}
    >
      {options.map((option) => {
        const active = value === option.value
        return (
          <Button
            key={option.value}
            type="button"
            size="sm"
            variant={active ? "default" : "ghost"}
            aria-pressed={active}
            disabled={disabled}
            onClick={() => {
              if (!active) onChange(option.value)
            }}
          >
            {option.label}
          </Button>
        )
      })}
    </div>
  )
}

function SettingRow({
  label,
  hint,
  control,
}: {
  label: string
  hint: string
  control: ReactNode
}) {
  return (
    <div className="flex items-center justify-between gap-4 rounded-xl border bg-card p-4">
      <div className="space-y-1">
        <p className="text-sm font-medium">{label}</p>
        <p className="text-xs text-muted-foreground">{hint}</p>
      </div>
      <div className="flex shrink-0 items-center gap-3">{control}</div>
    </div>
  )
}

function KeyHint({ keys }: { keys: string }) {
  return (
    <kbd className="rounded-md border bg-muted px-1.5 py-0.5 font-mono text-xs text-muted-foreground">
      {keys}
    </kbd>
  )
}

function AdminMetric({ label, value }: { label: string; value: string }) {
  return (
    <div className="rounded-xl border bg-card p-4">
      <p className="text-sm text-muted-foreground">{label}</p>
      <p className="mt-3 text-xl font-semibold tracking-tight">{value}</p>
    </div>
  )
}
