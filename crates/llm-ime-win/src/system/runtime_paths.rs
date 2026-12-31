use std::path::PathBuf;

use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::Shell::{FOLDERID_LocalAppData, KF_FLAG_DEFAULT, SHGetKnownFolderPath};

/// Returns the current process's Windows terminal session ID, or `None` if unavailable.
pub fn current_process_session_id() -> Option<u32> {
    let mut session_id = 0u32;
    let res = unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut session_id) };
    if res.is_ok() {
        Some(session_id)
    } else {
        None
    }
}

/// Normalizes a pipe name to the `\\.\pipe\...` namespace.
pub fn normalize_pipe_name(name: &str) -> String {
    if name.starts_with(r"\\.\pipe\") || name.starts_with(r"\\?\pipe\") {
        name.to_string()
    } else {
        format!(r"\\.\pipe\{name}")
    }
}

/// Returns the per-session data directory, honoring `LLM_IME_DATA_DIR` when set.
pub fn session_data_dir() -> PathBuf {
    if let Some(override_dir) = std::env::var("LLM_IME_DATA_DIR")
        .ok()
        .filter(|s| !s.is_empty())
    {
        return PathBuf::from(override_dir);
    }

    let sid = current_process_session_id().unwrap_or(0);
    let base = local_app_data_dir().unwrap_or_else(|| {
        std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
    });
    base.join("llm-ime").join("sessions").join(sid.to_string())
}

pub fn runtime_dir() -> PathBuf {
    session_data_dir().join("runtime")
}

pub fn server_discovery_path() -> PathBuf {
    runtime_dir().join("server.json")
}

pub fn settings_file_path() -> PathBuf {
    session_data_dir().join("settings.json")
}

pub fn backend_launch_config_path() -> PathBuf {
    runtime_dir().join("backend-launch.txt")
}

pub fn diagnostics_dir() -> PathBuf {
    session_data_dir().join("diagnostics")
}

/// Returns the default per-session named pipe path, honoring `LLM_IME_PIPE` when set.
pub fn default_session_pipe_path() -> String {
    if let Some(override_pipe) = std::env::var("LLM_IME_PIPE")
        .ok()
        .filter(|s| !s.is_empty())
    {
        return normalize_pipe_name(&override_pipe);
    }
    let sid = current_process_session_id().unwrap_or(0);
    normalize_pipe_name(&format!("llm_ime_s{sid}"))
}

fn local_app_data_dir() -> Option<PathBuf> {
    let raw = unsafe { SHGetKnownFolderPath(&FOLDERID_LocalAppData, KF_FLAG_DEFAULT, None) }.ok()?;
    if raw.is_null() {
        return None;
    }
    let path_str = unsafe { raw.to_string() }.ok();
    unsafe { CoTaskMemFree(Some(raw.0.cast())) };
    path_str.map(PathBuf::from)
}
