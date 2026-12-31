use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime};

use llm_ime_proto::{
    admin_page_url_from_discovery, default_macos_data_dir, read_env_file_value,
    resolve_unix_socket_path, server_host_port_from_discovery,
};

pub const MIN_GGUF_SIZE_BYTES: u64 = 64;
pub const GGUF_MAGIC: &[u8; 4] = b"GGUF";
pub const DEFAULT_SPAWN_COOLDOWN: Duration = Duration::from_secs(3);
pub const DEFAULT_MODELS_POLL_INTERVAL: Duration = Duration::from_secs(2);
pub const MISSING_MODEL_STATUS_TEXT: &str = "未找到模型文件（请拖入 .gguf 后重试）";

const PARTIAL_SUFFIXES: &[&str] = &[".partial", ".crdownload", ".download"];

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum LauncherState {
    #[default]
    Idle,
    Starting,
    Running,
    MissingModel,
    Failed(String),
}

impl LauncherState {
    pub fn status_text(&self) -> &str {
        match self {
            LauncherState::Idle => "",
            LauncherState::Starting => "正在启动后端…",
            LauncherState::Running => "",
            LauncherState::MissingModel => MISSING_MODEL_STATUS_TEXT,
            LauncherState::Failed(msg) => msg.as_str(),
        }
    }

    pub fn is_missing_model(&self) -> bool {
        matches!(self, LauncherState::MissingModel)
    }
}

/// Checks whether `path` is a complete, non-partial GGUF file (>= 64 bytes with `b"GGUF"` magic).
pub fn is_valid_gguf_file(path: &Path) -> bool {
    let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let lower_name = file_name.to_ascii_lowercase();
    for suffix in PARTIAL_SUFFIXES {
        if lower_name.ends_with(suffix) {
            return false;
        }
    }
    let has_gguf_ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case("gguf"))
        .unwrap_or(false);
    if !has_gguf_ext {
        return false;
    }

    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() || meta.len() < MIN_GGUF_SIZE_BYTES {
        return false;
    }

    let Ok(mut file) = File::open(path) else {
        return false;
    };
    let mut magic = [0u8; 4];
    if file.read_exact(&mut magic).is_err() {
        return false;
    }
    &magic == GGUF_MAGIC
}

pub fn dir_contains_valid_gguf(dir: &Path) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if is_valid_gguf_file(&path) {
            return true;
        }
    }
    false
}

fn check_env_model_value(raw: &str) -> bool {
    let trimmed = raw.trim().trim_matches('"').trim_matches('\'');
    if trimmed.is_empty() {
        return false;
    }
    is_valid_gguf_file(Path::new(trimmed))
}

fn check_env_file_for_model(path: &Path) -> bool {
    let Ok(contents) = fs::read_to_string(path) else {
        return false;
    };
    for key in ["LLM_IME_MODEL", "LLM_IME_MODEL_PATH"] {
        let val = read_env_file_value(&contents, key);
        if check_env_model_value(&val) {
            return true;
        }
    }
    false
}

/// Checks GGUF availability in precedence order:
/// 1. `LLM_IME_MODEL*` environment variables
/// 2. `backend-launch.env` (in `data_dir` or `data_dir/runtime`)
/// 3. `data_dir/models/*.gguf`
/// 4. `bundled_model_dir/*.gguf`
pub fn has_usable_gguf(data_dir: &Path, bundled_model_dir: Option<&Path>) -> bool {
    for (k, v) in std::env::vars() {
        if k.starts_with("LLM_IME_MODEL") && check_env_model_value(&v) {
            return true;
        }
    }
    has_usable_gguf_no_env(data_dir, bundled_model_dir)
}

/// Same as [`has_usable_gguf`] without inspecting process environment variables.
pub fn has_usable_gguf_no_env(data_dir: &Path, bundled_model_dir: Option<&Path>) -> bool {
    for env_path in [
        data_dir.join("backend-launch.env"),
        data_dir.join("runtime").join("backend-launch.env"),
    ] {
        if check_env_file_for_model(&env_path) {
            return true;
        }
    }
    if dir_contains_valid_gguf(&data_dir.join("models")) {
        return true;
    }
    bundled_model_dir.is_some_and(dir_contains_valid_gguf)
}

/// Sends a raw HTTP/1.1 `POST /api/backend/restart` request with an explicit
/// `Host: <host>:<port>` header required by `http/guard.rs` Stage 2.
pub fn post_backend_restart_http(host: &str, port: u16, timeout: Duration) -> std::io::Result<u16> {
    let addr_str = format!("{host}:{port}");
    let addrs: Vec<SocketAddr> = addr_str.to_socket_addrs()?.collect();
    let mut last_err = None;
    let mut stream_opt = None;
    for addr in addrs {
        match TcpStream::connect_timeout(&addr, timeout) {
            Ok(s) => {
                stream_opt = Some(s);
                break;
            }
            Err(e) => last_err = Some(e),
        }
    }
    let mut stream = match stream_opt {
        Some(s) => s,
        None => {
            return Err(last_err.unwrap_or_else(|| {
                std::io::Error::new(std::io::ErrorKind::AddrNotAvailable, "no resolved address")
            }));
        }
    };

    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));

    let req = format!(
        "POST /api/backend/restart HTTP/1.1\r\nHost: {host}:{port}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(req.as_bytes())?;
    stream.flush()?;

    let mut reader = BufReader::new(stream);
    let mut status_line = String::new();
    reader.read_line(&mut status_line)?;
    let code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    Ok(code)
}

#[derive(Debug, Clone)]
pub struct LauncherConfig {
    pub data_dir: PathBuf,
    pub bundled_model_dir: Option<PathBuf>,
    pub start_script: PathBuf,
    pub cooldown: Duration,
    pub models_poll_interval: Duration,
    pub ignore_process_env: bool,
}

fn read_start_script_from_launch_txt(data_dir: &Path) -> Option<PathBuf> {
    let path = data_dir.join("runtime").join("backend-launch.txt");
    let raw = fs::read_to_string(path).ok()?;
    let first_line = raw.lines().next()?;
    let trimmed = first_line
        .strip_prefix('\u{FEFF}')
        .unwrap_or(first_line)
        .trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }
    Some(PathBuf::from(trimmed))
}

impl LauncherConfig {
    pub fn from_env() -> Self {
        let current_exe = std::env::current_exe().ok();
        Self::from_env_with(|k| std::env::var(k).ok(), current_exe.as_deref())
    }

    pub fn from_env_with<F>(env_lookup: F, current_exe: Option<&Path>) -> Self
    where
        F: Fn(&str) -> Option<String>,
    {
        let non_empty = |key: &str| -> Option<String> {
            env_lookup(key)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        };

        let home = non_empty("HOME");
        let data_dir = non_empty("LLM_IME_DATA_DIR")
            .map(PathBuf::from)
            .or_else(|| default_macos_data_dir(home.as_deref()))
            .unwrap_or_else(|| PathBuf::from("/tmp/llm-ime"));

        let bundle_resources_dir = current_exe
            .and_then(Path::parent)
            .and_then(Path::parent)
            .map(|contents| contents.join("Resources"));

        let bundled_model_dir = non_empty("LLM_IME_BUNDLED_MODEL_DIR")
            .map(PathBuf::from)
            .or_else(|| {
                bundle_resources_dir
                    .as_ref()
                    .map(|res| res.join("model"))
                    .filter(|dir| dir.is_dir())
            });

        let start_script = non_empty("LLM_IME_START_SCRIPT")
            .map(PathBuf::from)
            .or_else(|| {
                bundle_resources_dir
                    .as_ref()
                    .map(|res| res.join("start-backend.sh"))
                    .filter(|p| p.is_file())
            })
            .or_else(|| {
                read_start_script_from_launch_txt(&data_dir)
                    .filter(|p| p.is_file() || !data_dir.join("start-backend.sh").is_file())
            })
            .unwrap_or_else(|| data_dir.join("start-backend.sh"));

        Self {
            data_dir,
            bundled_model_dir,
            start_script,
            cooldown: DEFAULT_SPAWN_COOLDOWN,
            models_poll_interval: DEFAULT_MODELS_POLL_INTERVAL,
            ignore_process_env: false,
        }
    }

    pub fn resolve_socket_path(&self) -> PathBuf {
        if self.ignore_process_env {
            let uid = unsafe { libc::geteuid() };
            return resolve_unix_socket_path(&self.data_dir, uid, None);
        }
        self.resolve_socket_path_with(|k| std::env::var(k).ok())
    }

    pub fn resolve_socket_path_with<F>(&self, env_lookup: F) -> PathBuf
    where
        F: Fn(&str) -> Option<String>,
    {
        let uid = unsafe { libc::geteuid() };
        let env_override = env_lookup("LLM_IME_PIPE")
            .filter(|s| !s.trim().is_empty())
            .or_else(|| env_lookup("LLM_IME_UNIX_SOCKET").filter(|s| !s.trim().is_empty()));
        resolve_unix_socket_path(&self.data_dir, uid, env_override.as_deref())
    }
}

pub struct BackendLauncher {
    config: LauncherConfig,
    state: LauncherState,
    last_spawn_at: Option<Instant>,
    last_models_mtime: Option<SystemTime>,
    last_mtime_check: Option<Instant>,
}

impl BackendLauncher {
    pub fn new(config: LauncherConfig) -> Self {
        let last_models_mtime = fs::metadata(config.data_dir.join("models"))
            .and_then(|m| m.modified())
            .ok();
        let mut launcher = Self {
            config,
            state: LauncherState::Idle,
            last_spawn_at: None,
            last_models_mtime,
            last_mtime_check: None,
        };
        if !launcher.server_json_path().exists() && !launcher.has_model() {
            launcher.state = LauncherState::MissingModel;
        }
        launcher
    }

    pub fn config(&self) -> &LauncherConfig {
        &self.config
    }

    pub fn state(&self) -> &LauncherState {
        &self.state
    }

    pub fn models_dir(&self) -> PathBuf {
        self.config.data_dir.join("models")
    }

    pub fn server_json_path(&self) -> PathBuf {
        self.config.data_dir.join("runtime").join("server.json")
    }

    pub fn has_model(&self) -> bool {
        if self.config.ignore_process_env {
            has_usable_gguf_no_env(
                &self.config.data_dir,
                self.config.bundled_model_dir.as_deref(),
            )
        } else {
            has_usable_gguf(
                &self.config.data_dir,
                self.config.bundled_model_dir.as_deref(),
            )
        }
    }

    pub fn current_models_mtime(&self) -> Option<SystemTime> {
        fs::metadata(self.models_dir())
            .and_then(|m| m.modified())
            .ok()
    }

    pub fn admin_url(&self) -> Option<String> {
        let discovery_bytes = fs::read(self.server_json_path()).ok();
        if self.state.is_missing_model() && discovery_bytes.is_none() {
            return None;
        }
        Some(admin_page_url_from_discovery(discovery_bytes.as_deref()))
    }

    pub fn mark_running(&mut self) {
        self.state = LauncherState::Running;
    }

    /// Re-checks `models/` directory mtime every `models_poll_interval` (default 2s)
    /// while in `MissingModel` state. If a valid GGUF appears, transitions out of
    /// `MissingModel` and attempts to spawn the backend.
    pub fn poll_models_dir(&mut self, now: Instant) -> bool {
        if !self.state.is_missing_model() {
            return false;
        }
        if self
            .last_mtime_check
            .is_some_and(|last| now.saturating_duration_since(last) < self.config.models_poll_interval)
        {
            return false;
        }
        self.last_mtime_check = Some(now);
        let current = self.current_models_mtime();
        if current == self.last_models_mtime {
            return false;
        }
        self.last_models_mtime = current;
        if self.has_model() {
            self.last_spawn_at = None;
            let next = self.ensure_started_at(now);
            return matches!(next, LauncherState::Starting | LauncherState::Running);
        }
        false
    }

    /// Re-probes model availability when a session activates.
    pub fn on_activate_session(&mut self) -> LauncherState {
        self.last_models_mtime = self.current_models_mtime();
        if self.state.is_missing_model() {
            if !self.has_model() {
                return self.state.clone();
            }
            self.last_spawn_at = None;
        }
        self.ensure_started_at(Instant::now())
    }

    pub fn ensure_started(&mut self) -> LauncherState {
        self.ensure_started_at(Instant::now())
    }

    pub fn ensure_started_at(&mut self, now: Instant) -> LauncherState {
        if self
            .last_spawn_at
            .is_some_and(|last| now.saturating_duration_since(last) < self.config.cooldown)
        {
            return self.state.clone();
        }

        if self.server_json_path().exists() {
            let bytes = fs::read(self.server_json_path()).ok();
            let (host, port) = server_host_port_from_discovery(bytes.as_deref());
            if format!("{host}:{port}")
                .parse::<SocketAddr>()
                .is_ok_and(|addr| TcpStream::connect_timeout(&addr, Duration::from_millis(80)).is_ok())
            {
                self.state = LauncherState::Running;
                return self.state.clone();
            }
        }

        if !self.has_model() {
            self.state = LauncherState::MissingModel;
            self.last_models_mtime = self.current_models_mtime();
            return self.state.clone();
        }

        self.spawn_start_script(now)
    }

    /// Restarts a live backend via `POST /api/backend/restart` (with `Host: <host>:<port>`),
    /// or resets cooldown and directly spawns `start-backend.sh` if no live server responds.
    pub fn restart_or_spawn(&mut self) -> LauncherState {
        if let Ok(bytes) = fs::read(self.server_json_path()) {
            let (host, port) = server_host_port_from_discovery(Some(&bytes));
            if post_backend_restart_http(&host, port, Duration::from_secs(2)).is_ok() {
                self.state = LauncherState::Running;
                return self.state.clone();
            }
        }
        self.last_spawn_at = None;
        if !self.has_model() {
            self.state = LauncherState::MissingModel;
            self.last_models_mtime = self.current_models_mtime();
            return self.state.clone();
        }
        self.spawn_start_script(Instant::now())
    }

    fn spawn_start_script(&mut self, now: Instant) -> LauncherState {
        if !self.config.start_script.exists() {
            self.last_spawn_at = Some(now);
            self.state = LauncherState::Failed(format!(
                "启动脚本不存在：{}",
                self.config.start_script.display()
            ));
            return self.state.clone();
        }

        let socket_path = self.config.resolve_socket_path();
        let mut cmd = Command::new("/bin/sh");
        cmd.arg(&self.config.start_script)
            .env("LLM_IME_DATA_DIR", &self.config.data_dir)
            .env("LLM_IME_PIPE", &socket_path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        unsafe {
            cmd.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }

        self.last_spawn_at = Some(now);
        match cmd.spawn() {
            Ok(_child) => {
                self.state = LauncherState::Starting;
            }
            Err(e) => {
                self.state = LauncherState::Failed(format!("启动后端失败：{e}"));
            }
        }
        self.state.clone()
    }
}
