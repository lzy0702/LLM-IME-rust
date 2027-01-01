use std::fs;
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use llm_ime_fe_core::{
    LAUNCH_COOLDOWN_FILENAME, LaunchAction, LaunchProbeInput, decide_launch_action,
    is_backend_image_name, is_launch_cooldown_active, parse_launch_cooldown_ms,
};
use llm_ime_proto::{
    BackendLaunchConfig, MAX_DISCOVERY_BYTES, ServerDiscovery, admin_page_url_from_discovery,
};
use windows::Win32::Foundation::{
    CloseHandle, E_FAIL, ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_TIMEOUT, HANDLE, S_OK,
    WAIT_ABANDONED, WAIT_OBJECT_0,
};
use windows::Win32::System::Environment::{FreeEnvironmentStringsW, GetEnvironmentStringsW};
use windows::Win32::System::LibraryLoader::GetModuleFileNameW;
use windows::Win32::System::ProcessStatus::EnumProcesses;
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::System::Threading::{
    CREATE_NO_WINDOW, CREATE_UNICODE_ENVIRONMENT, CreateMutexW, CreateProcessW,
    GetCurrentProcessId, OpenProcess, PROCESS_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, QueryFullProcessImageNameW, STARTF_USESHOWWINDOW,
    STARTUPINFOW, TerminateProcess, WaitForSingleObject,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{SW_HIDE, SW_SHOWNORMAL};
use windows::core::{HRESULT, HSTRING, PWSTR, w};

use crate::system::diagnostics::write_diagnostic;
use crate::system::runtime_paths::{
    backend_launch_config_path, current_process_session_id, default_session_pipe_path,
    server_discovery_path, session_data_dir,
};

pub const LAUNCH_THROTTLE: Duration = Duration::from_secs(15);
const TERMINATE_WAIT_MS: u32 = 5000;

/// In-process 15-second launch throttle.
pub struct LaunchThrottle {
    window: Duration,
    last: Mutex<Option<Instant>>,
}

impl LaunchThrottle {
    pub const fn new(window: Duration) -> Self {
        Self {
            window,
            last: Mutex::new(None),
        }
    }

    pub fn try_acquire(&self) -> bool {
        self.try_acquire_at(Instant::now())
    }

    pub fn try_acquire_at(&self, now: Instant) -> bool {
        let mut guard = self.last.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_some_and(|prev| now.duration_since(prev) < self.window) {
            return false;
        }
        *guard = Some(now);
        true
    }

    pub fn reset(&self) {
        let mut guard = self.last.lock().unwrap_or_else(|e| e.into_inner());
        *guard = None;
    }
}

static GLOBAL_LAUNCH_THROTTLE: LaunchThrottle = LaunchThrottle::new(LAUNCH_THROTTLE);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProcessState {
    Dead,
    Alive,
    AccessDenied,
}

fn read_bounded_bytes(path: &Path) -> Option<Vec<u8>> {
    let meta = fs::metadata(path).ok()?;
    if meta.len() as usize > MAX_DISCOVERY_BYTES {
        return None;
    }
    let data = fs::read(path).ok()?;
    if data.len() > MAX_DISCOVERY_BYTES {
        return None;
    }
    Some(data)
}

fn read_discovery() -> Option<ServerDiscovery> {
    let bytes = read_bounded_bytes(&server_discovery_path())?;
    let parsed = ServerDiscovery::parse_bytes(&bytes).ok()?;
    if parsed.pid.unwrap_or(0) == 0 {
        return None;
    }
    Some(parsed)
}

fn unix_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn read_cross_process_cooldown_ms(runtime_dir: &Path) -> Option<u64> {
    let path = runtime_dir.join(LAUNCH_COOLDOWN_FILENAME);
    let raw = fs::read_to_string(path).ok()?;
    parse_launch_cooldown_ms(&raw)
}

fn write_cross_process_cooldown_ms(runtime_dir: &Path, now_ms: u64) {
    if fs::create_dir_all(runtime_dir).is_err() {
        return;
    }
    let path = runtime_dir.join(LAUNCH_COOLDOWN_FILENAME);
    let _ = fs::write(path, now_ms.to_string());
}

fn dll_parent_launch_config_path() -> Option<std::path::PathBuf> {
    let hinst = crate::dll_state::dll_instance();
    if hinst.is_invalid() {
        return None;
    }
    let mut buf = vec![0u16; 1024];
    let len = unsafe { GetModuleFileNameW(Some(hinst), &mut buf) } as usize;
    if len == 0 || len >= buf.len() {
        return None;
    }
    let dll_path = std::path::PathBuf::from(String::from_utf16_lossy(&buf[..len]));
    let frontend_dir = dll_path.parent()?;
    let install_root = frontend_dir.parent()?;
    Some(install_root.join("backend-launch.txt"))
}

fn load_launch_config() -> BackendLaunchConfig {
    let sid = current_process_session_id();
    let mut cfg = fs::read_to_string(backend_launch_config_path())
        .ok()
        .and_then(|contents| BackendLaunchConfig::parse_and_retarget(&contents, sid).ok())
        .unwrap_or_default();

    if cfg.script_path.is_empty()
        && let Some(fallback_path) = dll_parent_launch_config_path()
        && let Ok(contents) = fs::read_to_string(fallback_path)
        && let Ok(parsed) = BackendLaunchConfig::parse_and_retarget(&contents, sid)
    {
        cfg = parsed;
    }

    if cfg.data_directory.is_empty() {
        cfg.data_directory = session_data_dir().to_string_lossy().into_owned();
    }
    if cfg.pipe_path.is_empty() {
        cfg.pipe_path = default_session_pipe_path();
    }
    if let Some(script) = std::env::var("LLM_IME_BACKEND_SCRIPT")
        .ok()
        .filter(|s| !s.is_empty())
    {
        cfg.script_path = script;
    }
    if let Some(repo) = std::env::var("LLM_IME_REPO_ROOT")
        .ok()
        .filter(|s| !s.is_empty())
    {
        cfg.working_directory = repo;
    }
    cfg
}

fn pid_in_session(pid: u32, my_sid: u32) -> bool {
    let mut pid_sid = 0u32;
    unsafe { ProcessIdToSessionId(pid, &mut pid_sid) }.is_ok() && pid_sid == my_sid
}

fn find_running_session_backend_pid() -> Option<u32> {
    let my_sid = current_process_session_id()?;
    let self_pid = unsafe { GetCurrentProcessId() };
    let mut pids = vec![0u32; 1024];
    loop {
        let mut bytes_returned = 0u32;
        let buf_bytes = (pids.len() * std::mem::size_of::<u32>()) as u32;
        if unsafe { EnumProcesses(pids.as_mut_ptr(), buf_bytes, &mut bytes_returned) }.is_err() {
            return None;
        }
        if bytes_returned < buf_bytes || pids.len() >= 65536 {
            let count = (bytes_returned as usize / std::mem::size_of::<u32>()).min(pids.len());
            pids.truncate(count);
            break;
        }
        pids.resize(pids.len() * 2, 0);
    }

    for pid in pids {
        if pid == 0 || pid == 4 || pid == self_pid {
            continue;
        }
        if !pid_in_session(pid, my_sid) {
            continue;
        }
        let (state, image) = query_process_state(pid);
        if state == ProcessState::Alive && is_backend_image_name(&image) {
            return Some(pid);
        }
    }
    None
}

fn query_process_state(pid: u32) -> (ProcessState, String) {
    if pid == 0 || pid == 4 || pid == unsafe { GetCurrentProcessId() } {
        return (ProcessState::Dead, String::new());
    }
    let access = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE;
    let process = match unsafe { OpenProcess(access, false, pid) } {
        Ok(h) if !h.is_invalid() => h,
        Ok(_) => return (ProcessState::Dead, String::new()),
        Err(e) => {
            if e.code() == ERROR_ACCESS_DENIED.to_hresult() {
                return (ProcessState::AccessDenied, String::new());
            }
            return (ProcessState::Dead, String::new());
        }
    };

    if unsafe { WaitForSingleObject(process, 0) } == WAIT_OBJECT_0 {
        unsafe {
            let _ = CloseHandle(process);
        }
        return (ProcessState::Dead, String::new());
    }

    let mut buf = vec![0u16; 1024];
    let mut size = buf.len() as u32;
    let image = if unsafe {
        QueryFullProcessImageNameW(
            process,
            windows::Win32::System::Threading::PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut size,
        )
    }
    .is_ok()
    {
        String::from_utf16_lossy(&buf[..size as usize])
    } else {
        String::new()
    };

    unsafe {
        let _ = CloseHandle(process);
    }
    (ProcessState::Alive, image)
}

fn in_current_session(pid: u32) -> bool {
    let Some(my_sid) = current_process_session_id() else {
        return true;
    };
    let mut pid_sid = 0u32;
    if unsafe { ProcessIdToSessionId(pid, &mut pid_sid) }.is_err() {
        return true;
    }
    pid_sid == my_sid
}

fn probe_pipe_exists(pipe_path: &str) -> bool {
    use windows::Win32::System::Pipes::WaitNamedPipeW;
    unsafe { WaitNamedPipeW(&HSTRING::from(pipe_path), 100).as_bool() }
}

fn stop_backend_process(pid: u32) -> Result<(), u32> {
    let access = PROCESS_TERMINATE | PROCESS_SYNCHRONIZE;
    let process = match unsafe { OpenProcess(access, false, pid) } {
        Ok(h) if !h.is_invalid() => h,
        Ok(_) => return Err(ERROR_ACCESS_DENIED.0),
        Err(e) => {
            if query_process_state(pid).0 == ProcessState::Dead {
                return Ok(());
            }
            return Err((e.code().0 & 0xFFFF) as u32);
        }
    };

    let terminated = unsafe { TerminateProcess(process, 1) };
    let res = if terminated.is_ok() {
        if unsafe { WaitForSingleObject(process, TERMINATE_WAIT_MS) } == WAIT_OBJECT_0 {
            Ok(())
        } else {
            Err(ERROR_TIMEOUT.0)
        }
    } else {
        Err(unsafe { windows::Win32::Foundation::GetLastError().0 })
    };

    unsafe {
        let _ = CloseHandle(process);
    }
    res
}

fn remove_stale_discovery_file(expected: &ServerDiscovery) {
    let path = server_discovery_path();
    let Some(current) = read_discovery() else {
        return;
    };
    if current.pid != expected.pid {
        return;
    }
    if expected.instance_id.is_some() && current.instance_id != expected.instance_id {
        return;
    }
    let ok = fs::remove_file(&path).is_ok();
    write_diagnostic(&format!(
        "backend event=discovery action=removed pid={} result={}",
        expected.pid.unwrap_or(0),
        if ok { "ok" } else { "failed" }
    ));
}

fn build_environment_block(cfg: &BackendLaunchConfig, wait_pid: u32) -> Vec<u16> {
    let mut env_utf16: Vec<u16> = Vec::new();
    let current = unsafe { GetEnvironmentStringsW() };
    if !current.0.is_null() {
        let mut p = current.0;
        unsafe {
            while *p != 0 {
                let mut len = 0usize;
                while *p.add(len) != 0 {
                    len += 1;
                }
                let slice = std::slice::from_raw_parts(p, len);
                let item = String::from_utf16_lossy(slice);
                if !item.starts_with("LLM_IME_DATA_DIR=")
                    && !item.starts_with("LLM_IME_PIPE=")
                    && !item.starts_with("LLM_IME_WAIT_PID=")
                {
                    env_utf16.extend_from_slice(slice);
                    env_utf16.push(0);
                }
                p = p.add(len + 1);
            }
            let _ = FreeEnvironmentStringsW(current);
        }
    }

    for (k, v) in [
        ("LLM_IME_DATA_DIR", cfg.data_directory.as_str()),
        ("LLM_IME_PIPE", cfg.pipe_path.as_str()),
    ] {
        env_utf16.extend(format!("{k}={v}").encode_utf16());
        env_utf16.push(0);
    }
    if wait_pid != 0 {
        env_utf16.extend(format!("LLM_IME_WAIT_PID={wait_pid}").encode_utf16());
        env_utf16.push(0);
    }
    env_utf16.push(0);
    env_utf16
}

fn system_root() -> String {
    std::env::var("SystemRoot")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| r"C:\Windows".to_string())
}

struct LaunchMutexGuard(HANDLE);

impl LaunchMutexGuard {
    fn try_acquire() -> Option<Self> {
        let sid = current_process_session_id().unwrap_or(0);
        let name = HSTRING::from(format!(r"Local\llm_ime_backend_launch_s{sid}"));
        let handle = unsafe { CreateMutexW(None, false, &name) }.ok()?;
        if handle.is_invalid() {
            return None;
        }
        let wait = unsafe { WaitForSingleObject(handle, 0) };
        if wait != WAIT_OBJECT_0 && wait != WAIT_ABANDONED {
            unsafe {
                let _ = CloseHandle(handle);
            }
            return None;
        }
        Some(Self(handle))
    }
}

impl Drop for LaunchMutexGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = windows::Win32::System::Threading::ReleaseMutex(self.0);
            let _ = CloseHandle(self.0);
        }
    }
}

/// Evaluates the 5-state backend launch decision with a 15s throttle and launches
/// the backend process via `wscript.exe //B //Nologo <script>` when needed.
pub fn launch_backend_process() -> HRESULT {
    if !GLOBAL_LAUNCH_THROTTLE.try_acquire() {
        return S_OK;
    }
    let Some(_mutex) = LaunchMutexGuard::try_acquire() else {
        return S_OK;
    };

    let cfg = load_launch_config();
    let discovery = read_discovery();
    let mut facts = LaunchProbeInput::default();

    if let Some(ref d) = discovery {
        let pid = d.pid.unwrap_or(0);
        facts.discovery_present = true;
        let (state, image_path) = query_process_state(pid);
        let same_session = in_current_session(pid);
        facts.pid_alive = state != ProcessState::Dead;
        facts.image_matches = match state {
            ProcessState::Alive => same_session && is_backend_image_name(&image_path),
            ProcessState::AccessDenied => same_session,
            ProcessState::Dead => false,
        };
        if facts.pid_alive && facts.image_matches {
            facts.healthy = probe_pipe_exists(&cfg.pipe_path);
        }
    }

    let action = decide_launch_action(&facts);
    write_diagnostic(&format!(
        "backend event=launch-decision action={} pid={} alive={} image={} healthy={}",
        action.as_str(),
        discovery.as_ref().and_then(|d| d.pid).unwrap_or(0),
        u8::from(facts.pid_alive),
        u8::from(facts.image_matches),
        u8::from(facts.healthy),
    ));

    if action == LaunchAction::Skip {
        return S_OK;
    }

    let runtime_dir = Path::new(&cfg.data_directory).join("runtime");
    if action != LaunchAction::KillThenLaunch {
        let now_ms = unix_epoch_ms();
        if is_launch_cooldown_active(
            read_cross_process_cooldown_ms(&runtime_dir),
            now_ms,
            LAUNCH_THROTTLE.as_millis() as u64,
        ) {
            write_diagnostic("backend event=launch-throttled scope=cross-process");
            return S_OK;
        }
        if let Some(existing_pid) = find_running_session_backend_pid() {
            write_diagnostic(&format!(
                "backend event=launch-skipped reason=session-process-exists pid={existing_pid}"
            ));
            write_cross_process_cooldown_ms(&runtime_dir, now_ms);
            return S_OK;
        }
    }

    let mut wait_pid = 0u32;
    if let Some(ref d) = discovery {
        match action {
            LaunchAction::CleanThenLaunch => remove_stale_discovery_file(d),
            LaunchAction::KillThenLaunch => {
                let pid = d.pid.unwrap_or(0);
                if let Err(err) = stop_backend_process(pid) {
                    write_diagnostic(&format!(
                        "backend event=launch result=blocked pid={pid} error={err}"
                    ));
                    return windows::Win32::Foundation::WIN32_ERROR(err).to_hresult();
                }
                write_diagnostic(&format!("backend event=stop result=stopped pid={pid}"));
                remove_stale_discovery_file(d);
                wait_pid = pid;
                GLOBAL_LAUNCH_THROTTLE.reset();
            }
            LaunchAction::Launch | LaunchAction::Skip => {}
        }
    }

    if cfg.script_path.is_empty() || !Path::new(&cfg.script_path).is_file() {
        return ERROR_FILE_NOT_FOUND.to_hresult();
    }

    write_cross_process_cooldown_ms(&runtime_dir, unix_epoch_ms());

    let host = format!(r"{}\System32\wscript.exe", system_root());
    let mut cmd_utf16: Vec<u16> = format!("\"{host}\" //B //Nologo \"{}\"", cfg.script_path)
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let mut env_block = build_environment_block(&cfg, wait_pid);
    let working_dir = if cfg.working_directory.is_empty() {
        None
    } else {
        Some(HSTRING::from(&cfg.working_directory))
    };

    let startup = STARTUPINFOW {
        cb: std::mem::size_of::<STARTUPINFOW>() as u32,
        dwFlags: STARTF_USESHOWWINDOW,
        wShowWindow: SW_HIDE.0 as u16,
        ..Default::default()
    };
    let mut process = PROCESS_INFORMATION::default();

    let working_dir_ptr = working_dir
        .as_ref()
        .map_or(windows::core::PCWSTR::null(), |s| windows::core::PCWSTR(s.as_ptr()));
    let created = unsafe {
        CreateProcessW(
            &HSTRING::from(&host),
            Some(PWSTR(cmd_utf16.as_mut_ptr())),
            None,
            None,
            false,
            CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT,
            Some(env_block.as_mut_ptr().cast()),
            working_dir_ptr,
            &startup,
            &mut process,
        )
    };
    match created {
        Ok(()) => {
            unsafe {
                let _ = CloseHandle(process.hThread);
                let _ = CloseHandle(process.hProcess);
            }
            S_OK
        }
        Err(e) => e.code(),
    }
}

/// Opens the local backend Web admin page derived from `runtime/server.json`,
/// falling back to `http://127.0.0.1:40001/admin`.
pub fn open_admin_page() -> HRESULT {
    let bytes = read_bounded_bytes(&server_discovery_path());
    let url = admin_page_url_from_discovery(bytes.as_deref());
    let res = unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            &HSTRING::from(&url),
            None,
            None,
            SW_SHOWNORMAL,
        )
    };
    if (res.0 as isize) > 32 { S_OK } else { E_FAIL }
}
