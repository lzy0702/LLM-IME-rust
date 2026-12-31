// HTTP API contract for the C++ backend (apps/backend-cpp/src/http_api.cpp).
//
// These types are hand-written and are the single source of truth for the admin
// UI. They used to be inferred from a Hono virtual-route table in apps/server;
// keeping them here removes hono/zod from the build entirely.
//
// When you add or change a field, update the matching handler in
// apps/backend-cpp/src/http_api.cpp in the same change.

export type PageKeySettings = {
  commaPeriod: boolean // 逗号 / 句号（， 。）
  minusEqual: boolean // 减号 / 等号（- =）
  brackets: boolean // 左右方括号（[ ]）
  pageUpDown: boolean // PageUp / PageDown
}

// 候选字符集：off 原样（简/繁/异体混合），simplified 统一转简体，traditional 统一转繁体。
export type CharsetMode = "off" | "simplified" | "traditional"

// 标点风格：full 全角（默认）；half 半角（适合写代码）；auto 跟随上文。
export type PunctStyle = "full" | "half" | "auto"

// 推理设备偏好（旧别名 cuda→dgpu、gpu→igpu 在读取时归一化，API 只接受规范值）。
export type DevicePreference = "auto" | "cpu" | "igpu" | "npu" | "dgpu"

export type ImeSettings = {
  fuzzy: boolean // 模糊拼音
  jianpin: boolean // 简拼（首字母缩写）
  autoCorrect: boolean // 自动拼音纠错
  shuangpin: boolean // 双拼
  // M33 英文驼峰输入：大小写混合的英文串（getUserName、XMLHttpRequest）整段保留为
  // 英文候选，不按大写边界转拼音。旧版后端可能缺省该字段（按 false 处理）。
  camelCaseEnglish?: boolean
  charset: CharsetMode // 候选简繁转换
  punctStyle: PunctStyle // 标点风格（由 TSF 前端消费）
  pageSize: number // 每页候选数（由 TSF 前端消费）
  pageKeys: PageKeySettings // 翻页键开关（由 TSF 前端消费）
  fontSize: number // 候选区字号（经设置同步实时生效）
  device: DevicePreference // 推理设备偏好（持久化，重启后端后生效）
  // M26 模型选择：包内模型 ID（模型目录下的 gguf 文件名）；"" = 包默认
  // （backend/model-default.txt）。镜像进会话 backend-launch.env 的 LLM_IME_MODEL，
  // 重启后端后生效。旧版后端可能缺省该字段（按 "" 处理）。
  model?: string
  contextSize: number // LLM 上下文长度（引擎 n_ctx，token；重启后端后生效）
  // 引擎上下文槽数。当前引擎为单序列实现，实际固定为 1，该字段仅为兼容保留。
  contextSlots: number
}

export type ImeSettingsPatch = Partial<Omit<ImeSettings, "pageKeys">> & {
  pageKeys?: Partial<PageKeySettings>
}

export type Candidate = {
  word: string
  score: number
  pinyin: string[]
  remainkeys: string[]
  preedit: string
  consumedkeys: number
}

export type CandidatesResult = {
  candidates: Candidate[]
}

export type UserData = {
  words: Array<{ word: string; count: number }>
  context: Array<{ t: string; token: number }>
}

/** 当前活跃输入会话的快照（上下文页轮询） */
export type ContextSnapshot = UserData & {
  sessionId: string | null
}

export type InputLog = {
  keyDeltaTimes: number[]
  lastKeyTime: number | null
  ziDeltaTimes: number[]
  lastZiTime: number | null
  ziCount: number
  lastCandidates: {
    time: number
    candidates: string[]
  }
  offsetTimes: Record<number, number[]>
}

export type DeviceStatus = {
  kind: string
  name: string
  backend: string
  available: boolean
  openvinoDevice?: string
  note?: string
}

export type EngineStatus = {
  readyAt: number
  userWordCount: number
  contextTokenCount: number
  lastCandidateCount: number
  ziCount: number
  port?: number
  url?: string
  device?: DeviceStatus
}

export type CommitResponse = {
  message: string
  committedText: string | null
}

export type LearnTextResponse = {
  message: string
}

export type DeviceSyncResult = {
  path: string | null
  written: boolean
  /** env 文件内容变化（下次启动后端才会按新设备加载） */
  changed: boolean
  restartRequired: boolean
  error?: string
}

export type SettingsStateResponse = {
  settings: ImeSettings
  /** backend-launch.env 路径，设备偏好持久化到这里 */
  deviceEnvPath: string
  /** 自动重启可用的启动脚本；null 表示只能手动重启 */
  restartScriptPath: string | null
}

export type SettingsUpdateResponse = SettingsStateResponse & {
  /** 仅当本次 patch 带 device 时返回 */
  deviceSync?: DeviceSyncResult
  /** 仅当本次 patch 带 contextSize/contextSlots 时返回 */
  contextSync?: DeviceSyncResult
  /** 仅当本次 patch 带 model 时返回 */
  modelSync?: ModelSyncResult
}

/** 包内模型（GET /api/models）：id 为模型目录下的 gguf 文件名（稳定 ID） */
export type ModelEntry = {
  id: string
  /** 显示名（id 去扩展名） */
  name: string
  sizeBytes: number
  isDefault: boolean
  current: boolean
}

/** 模型引用：id 仅当完整路径就是 模型目录\<id> 时非 null（同名外部文件 → null） */
export type ModelRef = {
  path: string | null
  id: string | null
}

export type ModelsResponse = {
  /** 模型目录（安装包 backend\model）；未解析到时为 null */
  catalogDir: string | null
  models: ModelEntry[]
  /** 包默认模型 ID（model-default.txt 解析，含 VBS 回退） */
  defaultId: string | null
  /** 当前进程已加载的模型（启动时 env LLM_IME_MODEL） */
  current: ModelRef
  /** 下次启动将解析到的模型及来源（复刻 VBS env 加载顺序） */
  next: ModelRef & {
    source: "none" | "model-default" | "package-env" | "session-env"
  }
  /** 会话 backend-launch.env 路径（模型镜像写入处） */
  sessionEnvPath: string
  /** 包级 backend-launch.env 路径 */
  packageEnvPath: string
  /** 模型目录缺失/无模型时的明确错误 */
  error?: string
}

export type ModelSyncResult = {
  path: string | null
  written: boolean
  changed: boolean
  /** 本次为清除覆盖（删除 LLM_IME_MODEL 行） */
  cleared: boolean
  restartRequired: boolean
  error?: string
}

export type BackendRestartResponse = {
  restarting: boolean
  scriptPath: string
  message: string
}
