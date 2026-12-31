use std::process::ExitCode;

#[cfg(feature = "llama-ffi")]
const WAIT_PID_TIMEOUT_MS: u32 = 20_000;

/// Step 1: When `LLM_IME_WAIT_PID` is set, waits up to 20 seconds for the previous
/// backend process to exit before acquiring the first-instance named pipe and GPU.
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

#[cfg(all(not(windows), feature = "llama-ffi"))]
fn wait_for_previous_pid() {}

/// Full 5-step backend startup lifecycle:
/// 1. `LLM_IME_WAIT_PID` handoff (20s timeout on Windows).
/// 2. Load config/settings and run Option A two-phase llama.cpp init
///    (`prepare_device_env` -> `LlamaBackendGuard::init` -> `resolve_and_pin_device`),
///    handling `LLM_IME_PRECOMPILE=1` warmup + clean `LlamaEngine`/`LlamaBackendGuard` drop.
/// 3. Create the first-instance `LIM2` named pipe and bind the exclusive loopback HTTP listener.
/// 4. Atomically publish `runtime/server.json` discovery metadata AFTER the pipe is ready.
/// 5. Serve HTTP and `LIM2` named-pipe connections concurrently until shutdown.
#[cfg(feature = "llama-ffi")]
pub fn run_backend_main() -> ExitCode {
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

    // Step 1: Wait for previous backend instance if requested.
    wait_for_previous_pid();

    // Step 2: Resolve paths, load settings, initialize llama.cpp (Option A two-phase).
    let data_dir = std::env::var("LLM_IME_DATA_DIR")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("data"));
    let assets_dir = std::env::var("LLM_IME_ASSETS_DIR")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            std::env::current_exe()
                .ok()
                .and_then(|p| p.parent().map(|d| d.join("assets")))
                .unwrap_or_else(|| PathBuf::from("assets"))
        });
    let pipe_name = std::env::var("LLM_IME_PIPE")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| r"\\.\pipe\llm_ime_s0".to_owned());
    let model_path = std::env::var("LLM_IME_MODEL_PATH")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            std::env::var("LLM_IME_MODEL")
                .ok()
                .filter(|s| !s.trim().is_empty())
        })
        .map(PathBuf::from);
    let Some(model_path) = model_path else {
        eprintln!("llm-ime-backend: LLM_IME_MODEL_PATH is required");
        return ExitCode::FAILURE;
    };

    let settings_path = data_dir.join("settings.json");
    let settings = BackendSettings::load_lenient(&settings_path, |k| std::env::var(k).ok());
    let settings_hub = Arc::new(SettingsHub::new(settings_path, settings.clone()));

    prepare_device_env(settings.device);
    let backend_guard = LlamaBackendGuard::init();
    let resolved_device = resolve_and_pin_device(&backend_guard, settings.device);

    let engine = match LlamaEngine::load(LlamaEngineOptions {
        model_path: model_path.clone(),
        resolved_device,
        context_size: settings.context_size,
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

    let user_words_path = data_dir.join("user_words.json");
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

    let exit_code = rt.block_on(async move {
        // Step 3: Bind first-instance LIM2 named pipe BEFORE publishing discovery.
        #[cfg(windows)]
        let pipe_server = match crate::pipe::create_lim2_pipe_server(&pipe_name, true) {
            Ok(s) => s,
            Err(err) => {
                eprintln!("llm-ime-backend: failed to create LIM2 pipe {pipe_name}: {err}");
                return ExitCode::FAILURE;
            }
        };

        let host = std::env::var("LLM_IME_HOST").unwrap_or_else(|_| "127.0.0.1".to_owned());
        let start_port = std::env::var("LLM_IME_PORT")
            .ok()
            .and_then(|s| s.parse::<u16>().ok())
            .unwrap_or(40001);
        let (listener, bind_host, bound_port) = match bind_exclusive_loopback_range(&host, start_port) {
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

        // Step 4: Publish runtime/server.json only after the first-instance pipe is listening.
        if let Err(err) = write_discovery_atomic(&discovery_path, &discovery) {
            eprintln!("llm-ime-backend: failed to write discovery file: {err}");
            return ExitCode::FAILURE;
        }

        let web_dist = std::env::var("LLM_IME_WEB_DIST")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| assets_dir.join("web"));
        let shared_secret = std::env::var("LLM_IME_SECRET")
            .ok()
            .filter(|s| !s.trim().is_empty());

        let app_state = Arc::new(AppState::new(
            Arc::clone(&core),
            Arc::clone(&settings_hub),
            HttpOptions {
                data_dir,
                web_dist,
                discovery_path: Some(discovery_path),
                model_dir: None,
                package_env_path: None,
                loaded_model_path: model_path.to_string_lossy().into_owned(),
                instance_id,
                port: bound_port,
                url,
                shared_secret,
                session_ttl_ms: None,
                pipe_name: Some(pipe_name.clone()),
            },
        ));
        let router = build_http_router(app_state);
        let cancel_map = Arc::new(crate::pipe::SessionCancelMap::new());

        // Step 5: Serve HTTP and LIM2 named pipe concurrently.
        #[cfg(windows)]
        {
            tokio::select! {
                res = axum::serve(listener, router) => {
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
        #[cfg(not(windows))]
        {
            let _ = cancel_map;
            let _ = pipe_name;
            if let Err(err) = axum::serve(listener, router).await {
                eprintln!("llm-ime-backend: HTTP server error: {err}");
                return ExitCode::FAILURE;
            }
        }
        ExitCode::SUCCESS
    });

    drop(backend_guard);
    exit_code
}

#[cfg(not(feature = "llama-ffi"))]
pub fn run_backend_main() -> ExitCode {
    eprintln!("llm-ime-backend: built without 'llama-ffi' feature");
    ExitCode::FAILURE
}
