use std::process::ExitCode;

#[cfg(all(windows, feature = "llama-ffi"))]
const WAIT_PID_TIMEOUT_MS: u32 = 20_000;

/// Step 1: When `LLM_IME_WAIT_PID` is set, clears the one-shot env var immediately
/// and waits up to 20 seconds for the previous backend process to exit before
/// acquiring the first-instance named pipe and GPU.
#[cfg(all(windows, feature = "llama-ffi"))]
fn wait_for_previous_pid() {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE,
    };

    let raw = match std::env::var("LLM_IME_WAIT_PID") {
        Ok(v) => v,
        Err(_) => return,
    };
    // One-shot: prevent leaking the wait request into any child process spawned later.
    // SAFETY: runs single-threaded at process entry before the Tokio runtime or worker threads exist.
    unsafe {
        std::env::remove_var("LLM_IME_WAIT_PID");
    }
    let pid: u32 = match raw.trim().parse() {
        Ok(p) if p > 0 && p != std::process::id() => p,
        _ => return,
    };
    unsafe {
        let handle = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
        if !handle.is_null() {
            let _ = WaitForSingleObject(handle, WAIT_PID_TIMEOUT_MS);
            let _ = CloseHandle(handle);
        }
    }
}

#[cfg(all(unix, feature = "llama-ffi"))]
const STALE_RESTART_ENV_KEYS: &[&str] = &[
    "LLM_IME_MODEL",
    "LLM_IME_MODEL_PATH",
    "LLM_IME_DEVICE",
    "LLM_IME_BACKEND",
    "LLM_IME_CTX",
    "LLM_IME_CONTEXT_SIZE",
    "LLM_IME_SLOTS",
    "LLM_IME_PRECOMPILE",
];

#[cfg(all(unix, feature = "llama-ffi"))]
fn wait_for_previous_pid() {
    let raw = match std::env::var("LLM_IME_WAIT_PID") {
        Ok(v) => v,
        Err(_) => return,
    };
    // One-shot: prevent leaking the wait request into any child process spawned later.
    // SAFETY: runs single-threaded at process entry before the Tokio runtime or worker threads exist.
    unsafe {
        std::env::remove_var("LLM_IME_WAIT_PID");
    }
    let pid: libc::pid_t = match raw.trim().parse() {
        Ok(p) if p > 1 && (p as u32) != std::process::id() => p,
        _ => return,
    };
    // Poll kill(pid, 0) every 50ms up to 20s (400 iterations).
    for _ in 0..400 {
        // SAFETY: signal 0 only checks process existence without delivering a signal.
        let rc = unsafe { libc::kill(pid, 0) };
        if rc == 0 {
            std::thread::sleep(std::time::Duration::from_millis(50));
        } else {
            let errno = std::io::Error::last_os_error().raw_os_error();
            if matches!(errno, Some(libc::ESRCH) | Some(libc::EPERM)) {
                break;
            }
            break;
        }
    }
}

#[cfg(all(unix, feature = "llama-ffi"))]
fn spawn_macos_restart(
    cfg: &crate::http::state::LaunchConfig,
    data_dir: &std::path::Path,
    pipe: &str,
) -> bool {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};

    let mut cmd = Command::new("/bin/sh");
    cmd.arg(&cfg.script);
    for key in STALE_RESTART_ENV_KEYS {
        cmd.env_remove(key);
    }
    cmd.env("LLM_IME_WAIT_PID", std::process::id().to_string())
        .env("LLM_IME_DATA_DIR", data_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if !pipe.is_empty() {
        cmd.env("LLM_IME_PIPE", pipe);
    }
    if !cfg.cwd.is_empty() {
        cmd.current_dir(&cfg.cwd);
    }
    // SAFETY: setsid() is async-signal-safe and detaches the relaunched backend into a new session.
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    cmd.spawn().is_ok()
}

#[cfg(all(unix, feature = "llama-ffi"))]
async fn wait_unix_termination_signal() {
    use tokio::signal::unix::{signal, SignalKind};

    let mut sigterm = signal(SignalKind::terminate()).ok();
    let mut sigint = signal(SignalKind::interrupt()).ok();
    tokio::select! {
        _ = async {
            if let Some(ref mut s) = sigterm {
                s.recv().await;
            } else {
                std::future::pending::<()>().await;
            }
        } => {}
        _ = async {
            if let Some(ref mut s) = sigint {
                s.recv().await;
            } else {
                std::future::pending::<()>().await;
            }
        } => {}
    }
}

#[cfg(all(not(windows), not(unix), feature = "llama-ffi"))]
fn wait_for_previous_pid() {
    if std::env::var_os("LLM_IME_WAIT_PID").is_some() {
        // SAFETY: runs single-threaded at process entry before the Tokio runtime or worker threads exist.
        unsafe {
            std::env::remove_var("LLM_IME_WAIT_PID");
        }
    }
}

/// Launches `%SystemRoot%\System32\wscript.exe //B //Nologo "<cfg.script>"` hidden
/// (`CREATE_NO_WINDOW`) with `LLM_IME_WAIT_PID=<pid>`, `LLM_IME_DATA_DIR`, and `LLM_IME_PIPE`
/// in the child's environment block, matching `apps/backend-cpp/src/http_api.cpp:411-437`.
#[cfg(all(windows, feature = "llama-ffi"))]
fn spawn_windows_restart(
    cfg: &crate::http::state::LaunchConfig,
    data_dir: &std::path::Path,
    pipe: &str,
) -> bool {
    use std::ffi::OsString;
    use std::os::windows::process::CommandExt;
    use std::path::PathBuf;
    use std::process::{Command, Stdio};
    use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

    let system_root = std::env::var_os("SystemRoot")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| OsString::from(r"C:\Windows"));
    let wscript = PathBuf::from(system_root)
        .join("System32")
        .join("wscript.exe");

    let mut cmd = Command::new(wscript);
    cmd.arg("//B")
        .arg("//Nologo")
        .arg(&cfg.script)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .env("LLM_IME_WAIT_PID", std::process::id().to_string())
        .env("LLM_IME_DATA_DIR", data_dir);
    if !pipe.is_empty() {
        cmd.env("LLM_IME_PIPE", pipe);
    }
    if !cfg.cwd.is_empty() {
        cmd.current_dir(&cfg.cwd);
    }
    cmd.spawn().is_ok()
}

#[cfg(any(feature = "llama-ffi", test))]
mod config_resolve {
    use std::path::{Path, PathBuf};

    use llm_ime_proto::{
        BackendSettings, DEFAULT_FALLBACK_MODEL_ID, DevicePreference, ModelCatalog,
        default_macos_data_dir, normalize_device_preference, scan_model_catalog,
        scan_model_catalog_multi,
    };

    pub(super) fn non_empty<F>(env_lookup: &F, key: &str) -> Option<String>
    where
        F: Fn(&str) -> Option<String>,
    {
        env_lookup(key).filter(|s| !s.trim().is_empty())
    }

    pub(super) fn resolve_data_dir_for_os<F>(env_lookup: &F, is_macos: bool) -> PathBuf
    where
        F: Fn(&str) -> Option<String>,
    {
        if let Some(explicit) = non_empty(env_lookup, "LLM_IME_DATA_DIR") {
            return PathBuf::from(explicit);
        }
        let mac_dir = if is_macos {
            default_macos_data_dir(non_empty(env_lookup, "HOME").as_deref())
        } else {
            None
        };
        if let Some(dir) = mac_dir {
            return dir;
        }
        non_empty(env_lookup, "LOCALAPPDATA")
            .map(|local| PathBuf::from(local).join("llm-ime"))
            .unwrap_or_else(|| PathBuf::from("data"))
    }

    pub(super) fn resolve_data_dir<F>(env_lookup: &F) -> PathBuf
    where
        F: Fn(&str) -> Option<String>,
    {
        resolve_data_dir_for_os(env_lookup, cfg!(target_os = "macos"))
    }

    pub(super) fn resolve_assets_dir<F>(
        args: &[String],
        env_lookup: &F,
        exe_dir: Option<&Path>,
    ) -> PathBuf
    where
        F: Fn(&str) -> Option<String>,
    {
        if let Some(arg2) = args.get(2).filter(|s| !s.trim().is_empty()) {
            return PathBuf::from(arg2);
        }
        if let Some(assets) = non_empty(env_lookup, "LLM_IME_ASSETS")
            .or_else(|| non_empty(env_lookup, "LLM_IME_ASSETS_DIR"))
        {
            return PathBuf::from(assets);
        }
        if let Some(dir) = exe_dir {
            if let Some(res_assets) = dir
                .parent()
                .map(|p| p.join("Resources").join("assets"))
                .filter(|p| p.is_dir())
            {
                return res_assets;
            }
            let packaged = dir.join("assets");
            if packaged.is_dir() {
                return packaged;
            }
            if let Some(repo) = dir
                .parent()
                .and_then(Path::parent)
                .and_then(Path::parent)
            {
                let dev_assets = repo.join("apps").join("server").join("assets");
                if dev_assets.is_dir() {
                    return dev_assets;
                }
            }
            return packaged;
        }
        PathBuf::from("assets")
    }

    pub(super) fn resolve_web_dist_dir<F>(
        env_lookup: &F,
        exe_dir: Option<&Path>,
        assets_dir: &Path,
    ) -> PathBuf
    where
        F: Fn(&str) -> Option<String>,
    {
        if let Some(explicit) = non_empty(env_lookup, "LLM_IME_WEB_DIST") {
            return PathBuf::from(explicit);
        }
        if let Some(dir) = exe_dir {
            if let Some(res_web) = dir
                .parent()
                .map(|p| p.join("Resources").join("web"))
                .filter(|p| p.is_dir())
            {
                return res_web;
            }
            let exe_web = dir.join("web");
            if exe_web.is_dir() {
                return exe_web;
            }
        }
        assets_dir.join("web")
    }

    pub(super) fn resolve_bundled_model_dir(exe_dir: Option<&Path>) -> Option<PathBuf> {
        let dir = exe_dir?;
        if let Some(res_model) = dir
            .parent()
            .map(|p| p.join("Resources").join("model"))
            .filter(|p| p.is_dir())
        {
            return Some(res_model);
        }
        let exe_model = dir.join("model");
        if exe_model.is_dir() {
            return Some(exe_model);
        }
        None
    }

    #[cfg(any(windows, test))]
    pub(super) fn resolve_pipe_name<F>(env_lookup: &F) -> String
    where
        F: Fn(&str) -> Option<String>,
    {
        match non_empty(env_lookup, "LLM_IME_PIPE") {
            Some(raw) if raw.starts_with(r"\\.\pipe\") || raw.starts_with(r"\\?\pipe\") => raw,
            Some(raw) => format!(r"\\.\pipe\{raw}"),
            None => r"\\.\pipe\llm_ime_s0".to_owned(),
        }
    }

    #[cfg(any(unix, test))]
    pub(super) fn resolve_unix_pipe_override<F>(env_lookup: &F) -> Option<String>
    where
        F: Fn(&str) -> Option<String>,
    {
        non_empty(env_lookup, "LLM_IME_PIPE")
            .or_else(|| non_empty(env_lookup, "LLM_IME_UNIX_SOCKET"))
    }

    pub(super) fn resolve_user_words_path<F>(data_dir: &Path, env_lookup: &F) -> PathBuf
    where
        F: Fn(&str) -> Option<String>,
    {
        non_empty(env_lookup, "LLM_IME_DYNAMIC_WORDS_PATH")
            .map(PathBuf::from)
            .unwrap_or_else(|| data_dir.join("user-words.json"))
    }

    pub(super) fn resolve_host_and_port<F>(env_lookup: &F) -> (String, u16)
    where
        F: Fn(&str) -> Option<String>,
    {
        let host = non_empty(env_lookup, "HOST")
            .or_else(|| non_empty(env_lookup, "LLM_IME_HOST"))
            .unwrap_or_else(|| "127.0.0.1".to_owned());
        let port = non_empty(env_lookup, "PORT")
            .and_then(|s| s.trim().parse::<u16>().ok())
            .filter(|&p| p > 0)
            .or_else(|| {
                non_empty(env_lookup, "LLM_IME_PORT")
                    .and_then(|s| s.trim().parse::<u16>().ok())
                    .filter(|&p| p > 0)
            })
            .unwrap_or(40001);
        (host, port)
    }

    pub(super) fn resolve_effective_device<F>(
        settings: &BackendSettings,
        env_lookup: &F,
    ) -> DevicePreference
    where
        F: Fn(&str) -> Option<String>,
    {
        non_empty(env_lookup, "LLM_IME_DEVICE")
            .and_then(|v| normalize_device_preference(v.trim()))
            .or_else(|| {
                non_empty(env_lookup, "LLM_IME_BACKEND")
                    .and_then(|v| normalize_device_preference(v.trim()))
            })
            .unwrap_or(settings.device)
    }

    fn parse_env_i64_saturating(raw: &str) -> Option<i64> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        if let Ok(v) = trimmed.parse::<i64>() {
            return Some(v);
        }
        if let Ok(v) = trimmed.parse::<u64>() {
            return Some(v.min(i64::MAX as u64) as i64);
        }
        if let Ok(v) = trimmed.parse::<f64>()
            && !v.is_nan()
        {
            if v >= i64::MAX as f64 {
                return Some(i64::MAX);
            } else if v <= i64::MIN as f64 {
                return Some(i64::MIN);
            } else {
                return Some(v as i64);
            }
        }
        None
    }

    pub(super) fn resolve_effective_context<F>(
        settings: &BackendSettings,
        env_lookup: &F,
    ) -> (u32, u8)
    where
        F: Fn(&str) -> Option<String>,
    {
        let context_size = non_empty(env_lookup, "LLM_IME_CTX")
            .and_then(|v| parse_env_i64_saturating(&v))
            .or_else(|| {
                non_empty(env_lookup, "LLM_IME_CONTEXT_SIZE")
                    .and_then(|v| parse_env_i64_saturating(&v))
            })
            .map(|n| n.clamp(1024, 8192) as u32)
            .unwrap_or(settings.context_size);

        let context_slots = non_empty(env_lookup, "LLM_IME_SLOTS")
            .and_then(|v| parse_env_i64_saturating(&v))
            .map(|n| n.clamp(1, 8) as u8)
            .unwrap_or(settings.context_slots);

        (context_size, context_slots)
    }

    pub(super) fn is_safe_model_leaf(id: &str) -> bool {
        !id.is_empty()
            && id != "."
            && id != ".."
            && !id.contains('/')
            && !id.contains('\\')
            && !id.contains(':')
    }

    pub(super) fn load_startup_catalog_for_os<F>(
        env_lookup: &F,
        exe_dir: Option<&Path>,
        data_dir: Option<&Path>,
        is_macos: bool,
    ) -> ModelCatalog
    where
        F: Fn(&str) -> Option<String>,
    {
        let env_dir = env_lookup("LLM_IME_MODEL_DIR")
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        if let Some(dir) = env_dir {
            let default_file = dir.parent().map(|p| p.join("model-default.txt"));
            return scan_model_catalog(Some(&dir), default_file.as_deref());
        }
        if is_macos {
            let user_dir = data_dir
                .map(|d| d.join("models"))
                .unwrap_or_else(|| resolve_data_dir_for_os(env_lookup, true).join("models"));
            let bundled = resolve_bundled_model_dir(exe_dir).filter(|p| p != &user_dir);
            let mut scan_dirs: Vec<&Path> = vec![user_dir.as_path()];
            let mut default_files: Vec<PathBuf> = vec![user_dir.join("model-default.txt")];
            if let Some(ref b) = bundled {
                scan_dirs.push(b.as_path());
                default_files.push(b.join("model-default.txt"));
                if let Some(parent) = b.parent() {
                    default_files.push(parent.join("model-default.txt"));
                }
            }
            let default_refs: Vec<&Path> = default_files.iter().map(PathBuf::as_path).collect();
            return scan_model_catalog_multi(&user_dir, &scan_dirs, &default_refs);
        }
        let dir = exe_dir.map(|d| d.join("model")).filter(|p| p.is_dir());
        let default_file = dir
            .as_deref()
            .and_then(Path::parent)
            .map(|p| p.join("model-default.txt"));
        scan_model_catalog(dir.as_deref(), default_file.as_deref())
    }

    pub(super) fn resolve_startup_model_path_for_os<F>(
        args: &[String],
        env_lookup: &F,
        settings: &BackendSettings,
        exe_dir: Option<&Path>,
        data_dir: Option<&Path>,
        is_macos: bool,
    ) -> Option<PathBuf>
    where
        F: Fn(&str) -> Option<String>,
    {
        // 1. argv[1] (CLI / dev override)
        if let Some(arg1) = args.get(1).filter(|s| !s.trim().is_empty()) {
            return Some(PathBuf::from(arg1));
        }
        // 2. LLM_IME_MODEL > 3. LLM_IME_MODEL_PATH
        if let Some(env_model) = non_empty(env_lookup, "LLM_IME_MODEL")
            .or_else(|| non_empty(env_lookup, "LLM_IME_MODEL_PATH"))
        {
            return Some(PathBuf::from(env_model));
        }
        let catalog = load_startup_catalog_for_os(env_lookup, exe_dir, data_dir, is_macos);
        // 4. Validated leaf settings.model against catalog (user dir first, bundled fallback on macOS)
        if !settings.model.is_empty() {
            if !is_safe_model_leaf(&settings.model) {
                eprintln!(
                    "llm-ime-backend: settings.model '{}' is not a plain model file name; falling back to default",
                    settings.model
                );
            } else if let Some(selected) = catalog.resolved_path_for_id(&settings.model) {
                if selected.is_file() {
                    return Some(selected);
                }
            } else if !catalog.dir.is_empty() {
                eprintln!(
                    "llm-ime-backend: settings.model '{}' not found in '{}'; falling back to default",
                    settings.model, catalog.dir
                );
            }
        }
        // 5. Catalog default fallback
        let default_candidate = (!catalog.default_id.is_empty())
            .then(|| catalog.resolved_path_for_id(&catalog.default_id))
            .flatten()
            .filter(|p| p.is_file());
        if let Some(candidate) = default_candidate {
            return Some(candidate);
        }
        // Dev checkout fallback matching apps/backend-cpp/src/main.cpp:122-123
        let deploy_dir = exe_dir
            .and_then(Path::parent)
            .and_then(Path::parent)
            .and_then(Path::parent)
            .and_then(Path::parent);
        if let Some(deploy) = deploy_dir {
            let dev_default = deploy
                .join("models")
                .join("MNN-Pocket-0.3B-GGUF")
                .join(DEFAULT_FALLBACK_MODEL_ID);
            if dev_default.is_file() {
                return Some(dev_default);
            }
        }
        None
    }

    pub(super) fn resolve_startup_model_path<F>(
        args: &[String],
        env_lookup: &F,
        settings: &BackendSettings,
        exe_dir: Option<&Path>,
        data_dir: Option<&Path>,
    ) -> Option<PathBuf>
    where
        F: Fn(&str) -> Option<String>,
    {
        resolve_startup_model_path_for_os(
            args,
            env_lookup,
            settings,
            exe_dir,
            data_dir,
            cfg!(target_os = "macos"),
        )
    }
}

/// Full 5-step backend startup lifecycle:
/// 1. `LLM_IME_WAIT_PID` handoff (20s timeout on Windows) + immediate clear.
/// 2. Load config/settings and run Option A two-phase llama.cpp init
///    (`prepare_device_env` -> `LlamaBackendGuard::init` -> `resolve_and_pin_device`),
///    handling `LLM_IME_PRECOMPILE=1` warmup + clean `LlamaEngine`/`LlamaBackendGuard` drop.
/// 3. Create the first-instance `LIM2` named pipe and bind the exclusive loopback HTTP listener.
/// 4. Atomically publish `runtime/server.json` discovery metadata AFTER the pipe is ready.
/// 5. Serve HTTP (with `ConnectInfo<SocketAddr>`) and `LIM2` named-pipe connections concurrently.
#[cfg(feature = "llama-ffi")]
pub fn run_backend_main() -> ExitCode {
    use std::net::SocketAddr;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::{SystemTime, UNIX_EPOCH};

    use llm_ime_be_core::{BackendCore, CommitReq, LinguisticAssets};
    use llm_ime_llama::{
        prepare_device_env, resolve_and_pin_device, LlamaBackendGuard, LlamaEngine,
        LlamaEngineOptions,
    };
    use llm_ime_proto::{BackendSettings, ServerDiscovery};

    use crate::http::bind::bind_exclusive_loopback_range;
    use crate::http::discovery::write_discovery_atomic;
    use crate::http::{build_http_router, AppState, HttpOptions, SettingsHub};
    #[cfg(windows)]
    use config_resolve::resolve_pipe_name;
    #[cfg(unix)]
    use config_resolve::resolve_unix_pipe_override;
    use config_resolve::{
        non_empty, resolve_assets_dir, resolve_bundled_model_dir, resolve_data_dir,
        resolve_effective_context, resolve_effective_device, resolve_host_and_port,
        resolve_startup_model_path, resolve_user_words_path, resolve_web_dist_dir,
    };

    // Step 1: Wait for previous backend instance if requested (and clear LLM_IME_WAIT_PID).
    wait_for_previous_pid();

    // Step 2: Resolve paths, load settings, initialize llama.cpp (Option A two-phase).
    let args: Vec<String> = std::env::args().collect();
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(PathBuf::from));
    let env_lookup = |k: &str| std::env::var(k).ok();

    let data_dir = resolve_data_dir(&env_lookup);
    let assets_dir = resolve_assets_dir(&args, &env_lookup, exe_dir.as_deref());
    #[cfg(unix)]
    let pipe_name = {
        // SAFETY: geteuid() is always safe to call and has no preconditions.
        let uid = unsafe { libc::geteuid() };
        llm_ime_proto::resolve_unix_socket_path(
            &data_dir,
            uid,
            resolve_unix_pipe_override(&env_lookup).as_deref(),
        )
        .to_string_lossy()
        .into_owned()
    };
    #[cfg(windows)]
    let pipe_name = resolve_pipe_name(&env_lookup);
    #[cfg(all(not(unix), not(windows)))]
    let pipe_name = String::new();

    let settings_path = data_dir.join("settings.json");
    let settings = BackendSettings::load_lenient(&settings_path, env_lookup);
    let settings_hub = Arc::new(SettingsHub::new(settings_path, settings.clone()));

    let Some(model_path) = resolve_startup_model_path(
        &args,
        &env_lookup,
        &settings,
        exe_dir.as_deref(),
        Some(&data_dir),
    ) else {
        eprintln!(
            "llm-ime-backend: model path not configured (pass argv[1], set LLM_IME_MODEL / LLM_IME_MODEL_PATH, or place a .gguf in backend/model)"
        );
        return ExitCode::FAILURE;
    };

    let effective_device = resolve_effective_device(&settings, &env_lookup);
    let (effective_context_size, effective_context_slots) =
        resolve_effective_context(&settings, &env_lookup);
    prepare_device_env(effective_device);
    let backend_guard = Arc::new(LlamaBackendGuard::init());
    let resolved_device = resolve_and_pin_device(&backend_guard, effective_device);

    let engine = match LlamaEngine::load(LlamaEngineOptions {
        model_path: model_path.clone(),
        resolved_device,
        context_size: effective_context_size,
        context_slots: effective_context_slots,
        threads: 0,
    }) {
        Ok(eng) => eng,
        Err(err) => {
            eprintln!("llm-ime-backend: failed to load model: {err}");
            return ExitCode::FAILURE;
        }
    };

    let assets = match LinguisticAssets::load(&assets_dir) {
        Ok(a) => Arc::new(a),
        Err(err) => {
            eprintln!("llm-ime-backend: failed to load assets: {err}");
            return ExitCode::FAILURE;
        }
    };

    let user_words_path = resolve_user_words_path(&data_dir, &env_lookup);
    let core = match BackendCore::new(engine, assets, &settings, Some(user_words_path)) {
        Ok(c) => Arc::new(c),
        Err(err) => {
            eprintln!("llm-ime-backend: failed to initialize core: {err}");
            return ExitCode::FAILURE;
        }
    };

    // Precompile / warmup mode: commit("你好", learn=false) + candidates("nihao"), then drop cleanly.
    if std::env::var("LLM_IME_PRECOMPILE").ok().as_deref() == Some("1") {
        let _ = core.commit(CommitReq {
            session_id: "precompile".to_owned(),
            text: "你好".to_owned(),
            is_new: true,
            update: true,
            learn: false,
        });
        let _ = core.candidates_full("precompile", "nihao");
        drop(core);
        drop(backend_guard);
        return ExitCode::SUCCESS;
    }

    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            eprintln!("llm-ime-backend: failed to build tokio runtime: {err}");
            return ExitCode::FAILURE;
        }
    };

    let guard_for_devices = Arc::clone(&backend_guard);
    let exit_code = rt.block_on(async move {
        // Step 3: Bind first-instance LIM2 transport BEFORE publishing discovery.
        #[cfg(windows)]
        let pipe_server = match crate::pipe::create_lim2_pipe_server(&pipe_name, true) {
            Ok(s) => s,
            Err(err) => {
                eprintln!("llm-ime-backend: failed to create LIM2 pipe {pipe_name}: {err}");
                return ExitCode::FAILURE;
            }
        };
        #[cfg(unix)]
        let unix_server =
            match crate::pipe::bind_lim2_unix_listener(std::path::Path::new(&pipe_name)) {
                Ok(s) => s,
                Err(err) => {
                    eprintln!(
                        "llm-ime-backend: failed to bind LIM2 unix socket {pipe_name}: {err}"
                    );
                    return ExitCode::FAILURE;
                }
            };

        let (host, start_port) = resolve_host_and_port(&env_lookup);
        let (listener, bind_host, bound_port) =
            match bind_exclusive_loopback_range(&host, start_port) {
                Ok(res) => res,
                Err(err) => {
                    eprintln!("llm-ime-backend: failed to bind HTTP loopback port: {err}");
                    return ExitCode::FAILURE;
                }
            };

        let url = format!("http://{bind_host}:{bound_port}");
        let pid = std::process::id();
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let instance_id = format!("{pid}-{nanos}");
        let discovery_path = data_dir.join("runtime").join("server.json");
        let discovery = ServerDiscovery {
            url: Some(url.clone()),
            host: Some(bind_host),
            port: Some(bound_port),
            pid: Some(pid),
            instance_id: Some(instance_id.clone()),
            started_at: Some(nanos.to_string()),
        };

        // Step 4: Publish runtime/server.json only after the first-instance listener is ready.
        if let Err(err) = write_discovery_atomic(&discovery_path, &discovery) {
            eprintln!("llm-ime-backend: failed to write discovery file: {err}");
            return ExitCode::FAILURE;
        }

        let web_dist = resolve_web_dist_dir(&env_lookup, exe_dir.as_deref(), &assets_dir);
        let extra_model_dirs = if cfg!(target_os = "macos") {
            resolve_bundled_model_dir(exe_dir.as_deref())
                .into_iter()
                .collect()
        } else {
            Vec::new()
        };
        let shared_secret = non_empty(&env_lookup, "LLM_IME_SECRET");
        #[cfg(unix)]
        let discovery_for_signal = discovery_path.clone();
        #[cfg(unix)]
        let instance_for_signal = instance_id.clone();

        let mut raw_state = AppState::new(
            Arc::clone(&core),
            Arc::clone(&settings_hub),
            HttpOptions {
                data_dir,
                web_dist,
                discovery_path: Some(discovery_path),
                model_dir: None,
                extra_model_dirs,
                package_env_path: None,
                loaded_model_path: model_path.to_string_lossy().into_owned(),
                instance_id,
                port: bound_port,
                url,
                shared_secret,
                session_ttl_ms: None,
                pipe_name: Some(pipe_name.clone()),
            },
        );
        raw_state.devices_provider = Arc::new(move |active| {
            llm_ime_llama::enumerate_device_statuses(&guard_for_devices, active).to_vec()
        });
        #[cfg(windows)]
        {
            raw_state.restart_spawner = Some(Arc::new(spawn_windows_restart));
        }
        #[cfg(unix)]
        {
            raw_state.restart_spawner = Some(Arc::new(spawn_macos_restart));
        }
        let app_state = Arc::new(raw_state);
        let router = build_http_router(app_state);
        let cancel_map = Arc::new(crate::pipe::SessionCancelMap::new());

        // Step 5: Serve HTTP (with ConnectInfo<SocketAddr>) and LIM2 transport concurrently.
        #[cfg(windows)]
        {
            tokio::select! {
                res = axum::serve(
                    listener,
                    router.into_make_service_with_connect_info::<SocketAddr>(),
                ) => {
                    if let Err(err) = res {
                        eprintln!("llm-ime-backend: HTTP server error: {err}");
                        return ExitCode::FAILURE;
                    }
                }
                res = crate::pipe::run_lim2_pipe_listener(
                    pipe_name,
                    pipe_server,
                    Arc::clone(&core),
                    Arc::clone(&settings_hub),
                    cancel_map,
                ) => {
                    if let Err(err) = res {
                        eprintln!("llm-ime-backend: LIM2 pipe error: {err}");
                        return ExitCode::FAILURE;
                    }
                }
            }
        }
        #[cfg(unix)]
        {
            let _ = pipe_name;
            let core_for_signal = Arc::clone(&core);
            tokio::select! {
                res = axum::serve(
                    listener,
                    router.into_make_service_with_connect_info::<SocketAddr>(),
                ) => {
                    if let Err(err) = res {
                        eprintln!("llm-ime-backend: HTTP server error: {err}");
                        return ExitCode::FAILURE;
                    }
                }
                res = crate::pipe::run_lim2_unix_listener(
                    unix_server,
                    Arc::clone(&core),
                    Arc::clone(&settings_hub),
                    cancel_map,
                ) => {
                    if let Err(err) = res {
                        eprintln!("llm-ime-backend: LIM2 unix socket error: {err}");
                        return ExitCode::FAILURE;
                    }
                }
                () = wait_unix_termination_signal() => {
                    let _ = tokio::task::spawn_blocking(move || {
                        let _ = core_for_signal.flush_user_words_bounded(
                            crate::http::state::QUIT_FLUSH_BOUND,
                        );
                        let _ = crate::http::discovery::remove_discovery_if_owned(
                            &discovery_for_signal,
                            &instance_for_signal,
                        );
                    })
                    .await;
                }
            }
        }
        #[cfg(all(not(windows), not(unix)))]
        {
            let _ = cancel_map;
            let _ = pipe_name;
            if let Err(err) = axum::serve(
                listener,
                router.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            {
                eprintln!("llm-ime-backend: HTTP server error: {err}");
                return ExitCode::FAILURE;
            }
        }
        ExitCode::SUCCESS
    });

    // Drop the Tokio runtime and BackendCore before the final LlamaBackendGuard reference drops.
    drop(rt);
    drop(backend_guard);
    exit_code
}

#[cfg(not(feature = "llama-ffi"))]
pub fn run_backend_main() -> ExitCode {
    eprintln!("llm-ime-backend: built without 'llama-ffi' feature");
    ExitCode::FAILURE
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::fs;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    use llm_ime_proto::{BackendSettings, DevicePreference};

    use super::config_resolve::{
        load_startup_catalog_for_os, resolve_assets_dir, resolve_data_dir,
        resolve_data_dir_for_os, resolve_effective_context, resolve_effective_device,
        resolve_host_and_port, resolve_pipe_name, resolve_startup_model_path,
        resolve_startup_model_path_for_os, resolve_unix_pipe_override, resolve_user_words_path,
        resolve_web_dist_dir,
    };

    fn map_lookup<'a>(map: &'a HashMap<&'a str, &'a str>) -> impl Fn(&str) -> Option<String> + 'a {
        move |k: &str| map.get(k).map(|v| (*v).to_owned())
    }

    fn temp_startup_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "llm_ime_startup_test_{tag}_{}_{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn data_dir_and_user_words_precedence() {
        let empty = HashMap::new();
        let d0 = resolve_data_dir(&map_lookup(&empty));
        assert_eq!(d0, PathBuf::from("data"));
        assert_eq!(
            resolve_user_words_path(&d0, &map_lookup(&empty)),
            PathBuf::from("data").join("user-words.json")
        );

        let with_local = HashMap::from([("LOCALAPPDATA", "/tmp/localappdata")]);
        let d1 = resolve_data_dir(&map_lookup(&with_local));
        assert_eq!(d1, PathBuf::from("/tmp/localappdata").join("llm-ime"));

        let with_explicit = HashMap::from([
            ("LOCALAPPDATA", "/tmp/localappdata"),
            ("LLM_IME_DATA_DIR", "/tmp/custom-data"),
            ("LLM_IME_DYNAMIC_WORDS_PATH", "/tmp/override/words.json"),
        ]);
        let d2 = resolve_data_dir(&map_lookup(&with_explicit));
        assert_eq!(d2, PathBuf::from("/tmp/custom-data"));
        assert_eq!(
            resolve_user_words_path(&d2, &map_lookup(&with_explicit)),
            PathBuf::from("/tmp/override/words.json")
        );
    }

    #[test]
    fn assets_host_port_pipe_and_device_precedence() {
        let dir = temp_startup_dir("env");
        let exe_assets = dir.join("assets");
        fs::create_dir_all(&exe_assets).expect("create exe assets");

        // Default to exe_dir/assets
        let empty = HashMap::new();
        assert_eq!(
            resolve_assets_dir(&["exe".into()], &map_lookup(&empty), Some(&dir)),
            exe_assets
        );
        // LLM_IME_ASSETS_DIR < LLM_IME_ASSETS < argv[2]
        let env_only_dir = HashMap::from([("LLM_IME_ASSETS_DIR", "/opt/assets_dir")]);
        assert_eq!(
            resolve_assets_dir(&["exe".into()], &map_lookup(&env_only_dir), Some(&dir)),
            PathBuf::from("/opt/assets_dir")
        );
        let env_both = HashMap::from([
            ("LLM_IME_ASSETS", "/opt/vbs_assets"),
            ("LLM_IME_ASSETS_DIR", "/opt/assets_dir"),
        ]);
        assert_eq!(
            resolve_assets_dir(&["exe".into()], &map_lookup(&env_both), Some(&dir)),
            PathBuf::from("/opt/vbs_assets")
        );
        assert_eq!(
            resolve_assets_dir(
                &["exe".into(), "m.gguf".into(), "/opt/argv_assets".into()],
                &map_lookup(&env_both),
                Some(&dir)
            ),
            PathBuf::from("/opt/argv_assets")
        );

        // HOST/PORT vs LLM_IME_HOST/LLM_IME_PORT
        assert_eq!(
            resolve_host_and_port(&map_lookup(&empty)),
            ("127.0.0.1".to_owned(), 40001)
        );
        let llm_hp = HashMap::from([("LLM_IME_HOST", "localhost"), ("LLM_IME_PORT", "42100")]);
        assert_eq!(
            resolve_host_and_port(&map_lookup(&llm_hp)),
            ("localhost".to_owned(), 42100)
        );
        let std_hp = HashMap::from([
            ("HOST", "127.0.0.2"),
            ("LLM_IME_HOST", "localhost"),
            ("PORT", "43301"),
            ("LLM_IME_PORT", "42100"),
        ]);
        assert_eq!(
            resolve_host_and_port(&map_lookup(&std_hp)),
            ("127.0.0.2".to_owned(), 43301)
        );

        // Pipe normalization
        assert_eq!(resolve_pipe_name(&map_lookup(&empty)), r"\\.\pipe\llm_ime_s0");
        assert_eq!(
            resolve_pipe_name(&map_lookup(&HashMap::from([("LLM_IME_PIPE", "custom_p")]))),
            r"\\.\pipe\custom_p"
        );
        assert_eq!(resolve_unix_pipe_override(&map_lookup(&empty)), None);
        assert_eq!(
            resolve_unix_pipe_override(&map_lookup(&HashMap::from([(
                "LLM_IME_UNIX_SOCKET",
                "/tmp/from_unix_socket.sock"
            )]))),
            Some("/tmp/from_unix_socket.sock".to_owned())
        );
        assert_eq!(
            resolve_unix_pipe_override(&map_lookup(&HashMap::from([
                ("LLM_IME_PIPE", "/tmp/from_pipe.sock"),
                ("LLM_IME_UNIX_SOCKET", "/tmp/from_unix_socket.sock"),
            ]))),
            Some("/tmp/from_pipe.sock".to_owned())
        );

        // Explicit process env overrides settings.device / context_size / context_slots loaded from disk
        let settings = BackendSettings {
            device: DevicePreference::Cpu,
            context_size: 2048,
            context_slots: 2,
            ..BackendSettings::default()
        };
        assert_eq!(
            resolve_effective_device(&settings, &map_lookup(&empty)),
            DevicePreference::Cpu
        );
        assert_eq!(
            resolve_effective_context(&settings, &map_lookup(&empty)),
            (2048, 2)
        );
        assert_eq!(
            resolve_effective_context(
                &settings,
                &map_lookup(&HashMap::from([
                    ("LLM_IME_CONTEXT_SIZE", "6144"),
                    ("LLM_IME_SLOTS", "6"),
                ]))
            ),
            (6144, 6)
        );
        assert_eq!(
            resolve_effective_context(
                &settings,
                &map_lookup(&HashMap::from([
                    ("LLM_IME_CTX", "4096"),
                    ("LLM_IME_CONTEXT_SIZE", "8192"),
                    ("LLM_IME_SLOTS", "8"),
                ]))
            ),
            (4096, 8)
        );
        assert_eq!(
            resolve_effective_context(
                &settings,
                &map_lookup(&HashMap::from([
                    ("LLM_IME_CTX", "128"),
                    ("LLM_IME_SLOTS", "99"),
                ]))
            ),
            (1024, 8)
        );
        assert_eq!(
            resolve_effective_context(
                &settings,
                &map_lookup(&HashMap::from([
                    ("LLM_IME_CTX", "not-a-number"),
                    ("LLM_IME_SLOTS", "0"),
                ]))
            ),
            (2048, 1)
        );
        assert_eq!(
            resolve_effective_device(
                &settings,
                &map_lookup(&HashMap::from([("LLM_IME_BACKEND", "vulkan")]))
            ),
            DevicePreference::IGpu
        );
        assert_eq!(
            resolve_effective_device(
                &settings,
                &map_lookup(&HashMap::from([
                    ("LLM_IME_DEVICE", "npu"),
                    ("LLM_IME_BACKEND", "cuda"),
                ]))
            ),
            DevicePreference::Npu
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn startup_model_path_precedence_and_leaf_validation() {
        let dir = temp_startup_dir("models");
        let model_dir = dir.join("model");
        fs::create_dir_all(&model_dir).expect("create model dir");
        let alpha = model_dir.join("alpha.gguf");
        let beta = model_dir.join("beta.gguf");
        fs::write(&alpha, b"gguf-a").expect("write alpha");
        fs::write(&beta, b"gguf-b").expect("write beta");
        fs::write(dir.join("model-default.txt"), "beta.gguf\n").expect("write model-default.txt");

        let empty = HashMap::new();
        let mut settings = BackendSettings::default();

        // 5. Catalog default fallback
        assert_eq!(
            resolve_startup_model_path(
                &["exe".into()],
                &map_lookup(&empty),
                &settings,
                Some(&dir),
                None,
            ),
            Some(beta.clone())
        );

        // 4. Validated leaf settings.model overrides catalog default; traversal leaf rejected
        settings.model = "alpha.gguf".to_owned();
        assert_eq!(
            resolve_startup_model_path(
                &["exe".into()],
                &map_lookup(&empty),
                &settings,
                Some(&dir),
                None,
            ),
            Some(alpha)
        );
        settings.model = "../evil.gguf".to_owned();
        assert_eq!(
            resolve_startup_model_path(
                &["exe".into()],
                &map_lookup(&empty),
                &settings,
                Some(&dir),
                None,
            ),
            Some(beta)
        );

        // 3. LLM_IME_MODEL_PATH > settings.model
        settings.model = "alpha.gguf".to_owned();
        let env_mp = HashMap::from([("LLM_IME_MODEL_PATH", "/models/from_model_path.gguf")]);
        assert_eq!(
            resolve_startup_model_path(
                &["exe".into()],
                &map_lookup(&env_mp),
                &settings,
                Some(&dir),
                None,
            ),
            Some(PathBuf::from("/models/from_model_path.gguf"))
        );

        // 2. LLM_IME_MODEL > LLM_IME_MODEL_PATH
        let env_both = HashMap::from([
            ("LLM_IME_MODEL", "/models/from_model.gguf"),
            ("LLM_IME_MODEL_PATH", "/models/from_model_path.gguf"),
        ]);
        assert_eq!(
            resolve_startup_model_path(
                &["exe".into()],
                &map_lookup(&env_both),
                &settings,
                Some(&dir),
                None,
            ),
            Some(PathBuf::from("/models/from_model.gguf"))
        );

        // 1. argv[1] > LLM_IME_MODEL
        assert_eq!(
            resolve_startup_model_path(
                &["exe".into(), "/models/from_argv1.gguf".into()],
                &map_lookup(&env_both),
                &settings,
                Some(&dir),
                None,
            ),
            Some(PathBuf::from("/models/from_argv1.gguf"))
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn macos_bundle_paths_data_dir_and_dual_dir_catalog() {
        let with_home = HashMap::from([("HOME", "/Users/alice")]);
        assert_eq!(
            resolve_data_dir_for_os(&map_lookup(&with_home), true),
            PathBuf::from("/Users/alice/Library/Application Support/llm-ime")
        );
        assert_eq!(
            resolve_data_dir_for_os(&map_lookup(&with_home), false),
            PathBuf::from("data")
        );
        let with_override = HashMap::from([
            ("HOME", "/Users/alice"),
            ("LLM_IME_DATA_DIR", "/tmp/mac-data-override"),
        ]);
        assert_eq!(
            resolve_data_dir_for_os(&map_lookup(&with_override), true),
            PathBuf::from("/tmp/mac-data-override")
        );

        let root = temp_startup_dir("macos_bundle");
        let helpers_dir = root.join("LlmIme.app/Contents/Helpers");
        let res_dir = root.join("LlmIme.app/Contents/Resources");
        let res_assets = res_dir.join("assets");
        let res_web = res_dir.join("web");
        let res_model = res_dir.join("model");
        let data_dir = root.join("user-data");
        let user_models = data_dir.join("models");
        fs::create_dir_all(&helpers_dir).expect("create helpers dir");
        fs::create_dir_all(&res_assets).expect("create res assets");
        fs::create_dir_all(&res_web).expect("create res web");
        fs::create_dir_all(&user_models).expect("create user models");

        let empty = HashMap::new();
        assert_eq!(
            resolve_assets_dir(&["exe".into()], &map_lookup(&empty), Some(&helpers_dir)),
            res_assets
        );
        assert_eq!(
            resolve_web_dist_dir(&map_lookup(&empty), Some(&helpers_dir), &res_assets),
            res_web
        );

        // User-dir-only catalog when Contents/Resources/model is absent (bundle_default_model=false)
        let user_only = user_models.join("user-only.gguf");
        fs::write(&user_only, b"u").expect("write user-only.gguf");
        let user_only_catalog = load_startup_catalog_for_os(
            &map_lookup(&empty),
            Some(&helpers_dir),
            Some(&data_dir),
            true,
        );
        assert!(user_only_catalog.error.is_empty(), "unexpected error: {}", user_only_catalog.error);
        assert_eq!(user_only_catalog.dir, user_models.to_string_lossy());
        assert_eq!(
            user_only_catalog.resolved_path_for_id("user-only.gguf"),
            Some(user_only.clone())
        );

        let mut settings = BackendSettings::default();
        assert_eq!(
            resolve_startup_model_path_for_os(
                &["exe".into()],
                &map_lookup(&empty),
                &settings,
                Some(&helpers_dir),
                Some(&data_dir),
                true,
            ),
            Some(user_only.clone())
        );

        // Now add bundled Contents/Resources/model with a default and a colliding filename
        fs::create_dir_all(&res_model).expect("create res model");
        let bundled_default = res_model.join("bundled-default.gguf");
        let bundled_dup = res_model.join("user-only.gguf");
        fs::write(&bundled_default, b"b").expect("write bundled-default.gguf");
        fs::write(&bundled_dup, b"dup").expect("write bundled dup");
        fs::write(res_model.join("model-default.txt"), "bundled-default.gguf\n")
            .expect("write bundled model-default.txt");

        let dual_catalog = load_startup_catalog_for_os(
            &map_lookup(&empty),
            Some(&helpers_dir),
            Some(&data_dir),
            true,
        );
        assert!(dual_catalog.error.is_empty());
        assert_eq!(dual_catalog.entries.len(), 2);
        // User directory wins on duplicate filename
        assert_eq!(
            dual_catalog.resolved_path_for_id("user-only.gguf"),
            Some(user_only.clone())
        );
        assert_eq!(
            dual_catalog.resolved_path_for_id("bundled-default.gguf"),
            Some(bundled_default.clone())
        );
        assert_eq!(dual_catalog.default_id, "bundled-default.gguf");

        settings.model = "bundled-default.gguf".to_owned();
        assert_eq!(
            resolve_startup_model_path_for_os(
                &["exe".into()],
                &map_lookup(&empty),
                &settings,
                Some(&helpers_dir),
                Some(&data_dir),
                true,
            ),
            Some(bundled_default)
        );

        let _ = fs::remove_dir_all(&root);
    }
}
