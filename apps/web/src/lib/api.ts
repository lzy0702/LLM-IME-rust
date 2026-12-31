import type {
  BackendRestartResponse,
  CandidatesResult,
  CommitResponse,
  ContextSnapshot,
  DeviceStatus,
  EngineStatus,
  ImeSettingsPatch,
  InputLog,
  LearnTextResponse,
  ModelsResponse,
  SettingsStateResponse,
  SettingsUpdateResponse,
  UserData,
} from "./api-types.ts"

export type {
  BackendRestartResponse,
  Candidate,
  CandidatesResult,
  CharsetMode,
  CommitResponse,
  ContextSnapshot,
  DevicePreference,
  DeviceStatus,
  DeviceSyncResult,
  EngineStatus,
  ImeSettings,
  ImeSettingsPatch,
  InputLog,
  LearnTextResponse,
  ModelEntry,
  ModelRef,
  ModelSyncResult,
  ModelsResponse,
  PageKeySettings,
  PunctStyle,
  SettingsStateResponse,
  SettingsUpdateResponse,
  UserData,
} from "./api-types.ts"

async function parseResponse<T>(response: Response): Promise<T> {
  if (!response.ok) {
    const payload = await response
      .json()
      .catch(() => ({ error: `Request failed with status ${response.status}` }))
    const message =
      payload &&
      typeof payload === "object" &&
      "error" in payload &&
      typeof payload.error === "string"
        ? payload.error
        : `Request failed with status ${response.status}`
    throw new Error(message)
  }

  return (await response.json()) as T
}

function get<T>(path: string, signal?: AbortSignal): Promise<T> {
  return fetch(path, { signal }).then((r) => parseResponse<T>(r))
}

function post<T>(path: string, body: unknown, signal?: AbortSignal): Promise<T> {
  return fetch(path, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(body),
    signal,
  }).then((r) => parseResponse<T>(r))
}

export const api = {
  status() {
    return get<EngineStatus>("/api/status")
  },
  settings() {
    return get<SettingsStateResponse>("/api/settings")
  },
  updateSettings(patch: ImeSettingsPatch) {
    return post<SettingsUpdateResponse>("/api/settings", patch)
  },
  devices() {
    return get<DeviceStatus[]>("/api/devices")
  },
  // M26 模型枚举：包内模型目录扫描 + 当前/下次启动模型解析（旧版后端 404）。
  models() {
    return get<ModelsResponse>("/api/models")
  },
  restartBackend() {
    return post<BackendRestartResponse>("/api/backend/restart", {})
  },
  candidates(keys: string, signal?: AbortSignal) {
    return post<CandidatesResult>("/api/candidates", { keys }, signal)
  },
  commit(payload: { text: string; isNew?: boolean; update?: boolean }) {
    return post<CommitResponse>("/api/commit", {
      text: payload.text,
      new: payload.isNew,
      update: payload.update,
    })
  },
  userData() {
    return get<UserData>("/api/userdata")
  },
  // 当前活跃输入会话的上下文（真实输入法会话，不是 web-default）
  context() {
    return get<ContextSnapshot>("/api/context")
  },
  inputLog() {
    return get<InputLog>("/api/inputlog")
  },
  learnText(text: string) {
    return post<LearnTextResponse>("/api/learntext", { text })
  },
}
