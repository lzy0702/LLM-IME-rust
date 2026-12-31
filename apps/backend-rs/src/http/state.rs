use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use llm_ime_be_core::{BackendCore, DeviceBackend, DeviceInfo, DeviceKind, InferenceEngine};
use llm_ime_proto::{
    BackendSettings, BackendSettingsPatch, FrontendSettings, FrontendSettingsPatch, ModelCatalog,
    merge_env_file_lines, remove_env_file_entry, scan_model_catalog, scan_model_catalog_multi,
};
use tokio::sync::watch;

use crate::http::discovery::{remove_discovery_if_owned, write_bytes_atomic};

pub const DEFAULT_SESSION_TTL_MS: u64 = 15 * 60 * 1000;
pub const QUIT_FLUSH_DELAY: Duration = Duration::from_millis(25);
pub const QUIT_FLUSH_BOUND: Duration = Duration::from_millis(250);

/// Broadcast snapshot delivered by [`SettingsHub`] on every persisted settings mutation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsSnapshot {
    pub epoch: u64,
    pub backend: BackendSettings,
    pub frontend: FrontendSettings,
}

struct SettingsHubInner {
    settings: BackendSettings,
    epoch: u64,
}

/// Thread-safe owner of `settings.json` state, monotonic epoch, and `watch` broadcast channel.
/// Both HTTP `POST /api/settings` and pipe `PatchSettings` mutate settings through this hub.
pub struct SettingsHub {
    settings_path: PathBuf,
    inner: Mutex<SettingsHubInner>,
    tx: watch::Sender<SettingsSnapshot>,
}

impl SettingsHub {
    pub fn new(settings_path: PathBuf, initial: BackendSettings) -> Self {
        let snapshot = SettingsSnapshot {
            epoch: 0,
            frontend: initial.to_frontend_settings(),
            backend: initial.clone(),
        };
        let (tx, _rx) = watch::channel(snapshot);
        Self {
            settings_path,
            inner: Mutex::new(SettingsHubInner {
                settings: initial,
                epoch: 0,
            }),
            tx,
        }
    }

    pub fn settings_path(&self) -> &Path {
        &self.settings_path
    }

    pub fn subscribe(&self) -> watch::Receiver<SettingsSnapshot> {
        self.tx.subscribe()
    }

    pub fn snapshot(&self) -> BackendSettings {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .settings
            .clone()
    }

    pub fn current_epoch(&self) -> u64 {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).epoch
    }

    /// Persists a backend patch atomically to `settings.json`, increments `epoch`, and broadcasts.
    pub fn apply_backend_patch(
        &self,
        patch: &BackendSettingsPatch,
    ) -> Result<SettingsSnapshot, String> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut next = guard.settings.clone();
        next.apply_backend_patch(patch);
        let json = serde_json::to_string_pretty(&next)
            .map_err(|e| format!("无法序列化设置：{e}"))?;
        let mut bytes = json.into_bytes();
        bytes.push(b'\n');
        write_bytes_atomic(&self.settings_path, &bytes)
            .map_err(|e| format!("无法写入设置文件：{e}"))?;
        guard.epoch = guard.epoch.saturating_add(1);
        guard.settings = next.clone();
        let snap = SettingsSnapshot {
            epoch: guard.epoch,
            frontend: next.to_frontend_settings(),
            backend: next,
        };
        let _ = self.tx.send(snap.clone());
        Ok(snap)
    }

    /// Persists a frontend patch atomically to `settings.json`, increments `epoch`, and broadcasts.
    pub fn apply_frontend_patch(
        &self,
        patch: &FrontendSettingsPatch,
    ) -> Result<SettingsSnapshot, String> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut next = guard.settings.clone();
        next.apply_frontend_patch(patch);
        let json = serde_json::to_string_pretty(&next)
            .map_err(|e| format!("无法序列化设置：{e}"))?;
        let mut bytes = json.into_bytes();
        bytes.push(b'\n');
        write_bytes_atomic(&self.settings_path, &bytes)
            .map_err(|e| format!("无法写入设置文件：{e}"))?;
        guard.epoch = guard.epoch.saturating_add(1);
        guard.settings = next.clone();
        let snap = SettingsSnapshot {
            epoch: guard.epoch,
            frontend: next.to_frontend_settings(),
            backend: next,
        };
        let _ = self.tx.send(snap.clone());
        Ok(snap)
    }
}

/// Callback fired after response flush, bounded user-word flush, and owned discovery cleanup.
pub type ExitCallback = Arc<dyn Fn() + Send + Sync>;

/// Provider returning the Option A 4-entry device list (`cpu`, `igpu`, `npu`, `dgpu`).
pub type DevicesProvider = Arc<dyn Fn(&DeviceInfo) -> Vec<DeviceInfo> + Send + Sync>;

/// Optional launcher hook used by `POST /api/backend/restart` and `POST /api/quit-for-update`.
pub type RestartSpawner = Arc<dyn Fn(&LaunchConfig, &Path, &str) -> bool + Send + Sync>;

#[derive(Debug, Clone, Default)]
pub struct LaunchConfig {
    pub ok: bool,
    pub script: String,
    pub cwd: String,
    pub pipe: String,
}

pub fn read_launch_config(data_dir: &Path) -> LaunchConfig {
    let mut cfg = LaunchConfig::default();
    let path = data_dir.join("runtime").join("backend-launch.txt");
    let Ok(raw) = fs::read_to_string(&path) else {
        return cfg;
    };
    let lines: Vec<&str> = raw
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect();
    if lines.is_empty() {
        return cfg;
    }
    let mut script = lines[0].trim();
    if let Some(stripped) = script.strip_prefix('\u{FEFF}') {
        script = stripped.trim();
    }
    if script.is_empty() {
        return cfg;
    }
    cfg.script = script.to_owned();
    if lines.len() > 1 {
        cfg.cwd = lines[1].trim().to_owned();
    }
    if lines.len() > 4 {
        cfg.pipe = lines[4].trim().to_owned();
    }
    cfg.ok = Path::new(&cfg.script).exists();
    cfg
}

#[derive(Debug, Clone, Default)]
pub struct EnvSyncResult {
    pub written: bool,
    pub changed: bool,
    pub path: String,
    pub error: String,
}

pub fn sync_env_entries(data_dir: &Path, entries: &[(&str, &str)]) -> EnvSyncResult {
    let path = data_dir.join("backend-launch.env");
    let mut result = EnvSyncResult {
        path: path.to_string_lossy().into_owned(),
        ..EnvSyncResult::default()
    };
    if let Err(err) = fs::create_dir_all(data_dir) {
        result.error = err.to_string();
        return result;
    }
    let existing = fs::read_to_string(&path).unwrap_or_default();
    let content = merge_env_file_lines(&existing, entries);
    if existing == content {
        return result;
    }
    if let Err(err) = write_bytes_atomic(&path, content.as_bytes()) {
        result.error = format!("无法写入文件：{}（{err}）", result.path);
        return result;
    }
    result.written = true;
    result.changed = true;
    result
}

pub fn sync_env_removal(data_dir: &Path, key: &str) -> EnvSyncResult {
    let path = data_dir.join("backend-launch.env");
    let mut result = EnvSyncResult {
        path: path.to_string_lossy().into_owned(),
        ..EnvSyncResult::default()
    };
    if let Err(err) = fs::create_dir_all(data_dir) {
        result.error = err.to_string();
        return result;
    }
    let existing = fs::read_to_string(&path).unwrap_or_default();
    let content = remove_env_file_entry(&existing, key);
    if existing == content {
        return result;
    }
    if let Err(err) = write_bytes_atomic(&path, content.as_bytes()) {
        result.error = format!("无法写入文件：{}（{err}）", result.path);
        return result;
    }
    result.written = true;
    result.changed = true;
    result
}

pub fn default_devices(active: &DeviceInfo) -> Vec<DeviceInfo> {
    let cpu = if active.kind == DeviceKind::Cpu {
        active.clone()
    } else {
        DeviceInfo {
            kind: DeviceKind::Cpu,
            backend: DeviceBackend::Cpu,
            name: "CPU (ggml runtime ISA dispatch)".to_owned(),
            openvino_device: None,
            note: None,
            available: true,
        }
    };
    let igpu = if active.kind == DeviceKind::IGpu {
        active.clone()
    } else {
        DeviceInfo {
            kind: DeviceKind::IGpu,
            backend: DeviceBackend::Vulkan,
            name: "Integrated GPU (Vulkan)".to_owned(),
            openvino_device: None,
            note: None,
            available: false,
        }
    };
    let npu = DeviceInfo {
        kind: DeviceKind::Npu,
        backend: DeviceBackend::Cpu,
        name: "NPU".to_owned(),
        openvino_device: None,
        note: Some("暂不支持 NPU 推理".to_owned()),
        available: false,
    };
    let dgpu = if active.kind == DeviceKind::DGpu {
        active.clone()
    } else {
        DeviceInfo {
            kind: DeviceKind::DGpu,
            backend: DeviceBackend::Cuda,
            name: "Discrete GPU (CUDA/Vulkan)".to_owned(),
            openvino_device: None,
            note: None,
            available: false,
        }
    };
    vec![cpu, igpu, npu, dgpu]
}

fn normalize_path_key(raw: &str) -> String {
    let unified = raw.replace('\\', "/");
    let mut parts: Vec<String> = Vec::new();
    let is_abs = unified.starts_with('/');
    for comp in Path::new(&unified).components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(parts.last(), Some(last) if last != "..") {
                    parts.pop();
                } else if !is_abs {
                    parts.push("..".to_owned());
                }
            }
            Component::Normal(seg) => parts.push(seg.to_string_lossy().to_ascii_lowercase()),
            Component::RootDir => {}
            Component::Prefix(p) => parts.push(p.as_os_str().to_string_lossy().to_ascii_lowercase()),
        }
    }
    if is_abs {
        format!("/{}", parts.join("/"))
    } else {
        parts.join("/")
    }
}

pub fn same_path_no_case(a: &str, b: &str) -> bool {
    normalize_path_key(a) == normalize_path_key(b)
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[derive(Debug, Clone)]
pub struct HttpOptions {
    pub data_dir: PathBuf,
    pub web_dist: PathBuf,
    pub discovery_path: Option<PathBuf>,
    pub model_dir: Option<PathBuf>,
    pub extra_model_dirs: Vec<PathBuf>,
    pub package_env_path: Option<PathBuf>,
    pub loaded_model_path: String,
    pub instance_id: String,
    pub port: u16,
    pub url: String,
    pub shared_secret: Option<String>,
    pub session_ttl_ms: Option<u64>,
    pub pipe_name: Option<String>,
}

/// Shared Axum state for all 17 HTTP routes.
pub struct AppState<E: InferenceEngine> {
    pub backend: Arc<BackendCore<E>>,
    pub settings_hub: Arc<SettingsHub>,
    pub options: HttpOptions,
    pub devices_provider: DevicesProvider,
    pub exit_callback: ExitCallback,
    pub restart_spawner: Option<RestartSpawner>,
}

impl<E: InferenceEngine + 'static> AppState<E> {
    pub fn new(
        backend: Arc<BackendCore<E>>,
        settings_hub: Arc<SettingsHub>,
        options: HttpOptions,
    ) -> Self {
        Self {
            backend,
            settings_hub,
            options,
            devices_provider: Arc::new(default_devices),
            exit_callback: Arc::new(|| std::process::exit(0)),
            restart_spawner: None,
        }
    }

    pub fn session_env_path(&self) -> PathBuf {
        self.options.data_dir.join("backend-launch.env")
    }

    pub fn package_env_path(&self) -> Option<PathBuf> {
        if let Some(ref p) = self.options.package_env_path {
            return Some(p.clone());
        }
        std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(|dir| dir.join("backend-launch.env")))
    }

    pub fn load_catalog(&self) -> ModelCatalog {
        self.load_catalog_for_os(cfg!(target_os = "macos"))
    }

    pub fn load_catalog_for_os(&self, is_macos: bool) -> ModelCatalog {
        let env_dir = std::env::var("LLM_IME_MODEL_DIR")
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        let has_explicit_dir = self.options.model_dir.is_some() || env_dir.is_some();
        if has_explicit_dir && self.options.extra_model_dirs.is_empty() {
            let dir = self.options.model_dir.clone().or(env_dir);
            let default_file = dir
                .as_deref()
                .and_then(Path::parent)
                .map(|p| p.join("model-default.txt"));
            return scan_model_catalog(dir.as_deref(), default_file.as_deref());
        }

        if is_macos || !self.options.extra_model_dirs.is_empty() {
            let user_dir = self
                .options
                .model_dir
                .clone()
                .or(env_dir)
                .unwrap_or_else(|| self.options.data_dir.join("models"));
            let mut extra_dirs: Vec<PathBuf> = self.options.extra_model_dirs.clone();
            let exe_dir = if is_macos {
                std::env::current_exe()
                    .ok()
                    .and_then(|exe| exe.parent().map(PathBuf::from))
            } else {
                None
            };
            if let Some(exe_dir) = exe_dir {
                if let Some(res_model) = exe_dir
                    .parent()
                    .map(|p| p.join("Resources").join("model"))
                    .filter(|p| p.is_dir() && p != &user_dir && !extra_dirs.contains(p))
                {
                    extra_dirs.push(res_model);
                }
                let exe_model = exe_dir.join("model");
                if exe_model.is_dir() && exe_model != user_dir && !extra_dirs.contains(&exe_model) {
                    extra_dirs.push(exe_model);
                }
            }
            let mut scan_dirs: Vec<&Path> = Vec::with_capacity(1 + extra_dirs.len());
            scan_dirs.push(user_dir.as_path());
            for extra in &extra_dirs {
                scan_dirs.push(extra.as_path());
            }
            let mut default_files: Vec<PathBuf> = Vec::with_capacity(1 + extra_dirs.len() * 2);
            default_files.push(user_dir.join("model-default.txt"));
            for extra in &extra_dirs {
                default_files.push(extra.join("model-default.txt"));
                if let Some(parent) = extra.parent() {
                    default_files.push(parent.join("model-default.txt"));
                }
            }
            let default_refs: Vec<&Path> = default_files.iter().map(PathBuf::as_path).collect();
            return scan_model_catalog_multi(&user_dir, &scan_dirs, &default_refs);
        }

        let dir = std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(|p| p.join("model")))
            .filter(|p| p.is_dir());
        let default_file = dir
            .as_deref()
            .and_then(Path::parent)
            .map(|p| p.join("model-default.txt"));
        scan_model_catalog(dir.as_deref(), default_file.as_deref())
    }

    pub fn current_model_path(&self) -> String {
        if let Some(model) = std::env::var("LLM_IME_MODEL").ok().filter(|s| !s.is_empty()) {
            return model;
        }
        if let Some(path) = std::env::var("LLM_IME_MODEL_PATH")
            .ok()
            .filter(|s| !s.is_empty())
        {
            return path;
        }
        self.options.loaded_model_path.clone()
    }

    pub fn session_ttl_ms(&self) -> u64 {
        if let Some(ttl) = self.options.session_ttl_ms.filter(|&v| v > 0) {
            return ttl;
        }
        let raw = std::env::var("LLM_IME_SESSION_TTL_MS")
            .ok()
            .filter(|s| !s.is_empty())
            .or_else(|| {
                std::env::var("LIME_SESSION_TTL_MS")
                    .ok()
                    .filter(|s| !s.is_empty())
            });
        match raw.and_then(|s| s.trim().parse::<f64>().ok()) {
            Some(v) if v.is_finite() && v > 0.0 => v as u64,
            _ => DEFAULT_SESSION_TTL_MS,
        }
    }

    pub fn schedule_quit(&self) {
        let backend = Arc::clone(&self.backend);
        let discovery_path = self.options.discovery_path.clone();
        let instance_id = self.options.instance_id.clone();
        let exit_callback = Arc::clone(&self.exit_callback);
        tokio::spawn(async move {
            // Brief yield so the HTTP response finishes flushing before bounded cleanup runs.
            tokio::time::sleep(QUIT_FLUSH_DELAY).await;
            let _ = tokio::task::spawn_blocking(move || {
                let _ = backend.flush_user_words_bounded(QUIT_FLUSH_BOUND);
                if let Some(path) = discovery_path.as_deref() {
                    let _ = remove_discovery_if_owned(path, &instance_id);
                }
            })
            .await;
            (exit_callback)();
        });
    }
}
