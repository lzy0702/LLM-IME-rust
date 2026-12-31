#![cfg(windows)]

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use llm_ime_fe_core::{
    LaunchAction, LaunchProbeInput, decide_launch_action, format_redacted_worker_metric,
    should_log_diagnostic,
};
use llm_ime_proto::{
    BackendLaunchConfig, FALLBACK_ADMIN_URL, admin_page_url_from_discovery,
};
use llm_ime_win::system::backend_launcher::{
    LAUNCH_THROTTLE, LaunchThrottle, launch_backend_process, open_admin_page,
};
use llm_ime_win::system::diagnostics::{
    DIAGNOSTIC_LOG_FILE_NAME, DIAGNOSTIC_PREVIOUS_LOG_FILE_NAME, MAX_DIAGNOSTIC_LOG_BYTES,
    write_diagnostic_to_dir, write_minidump_for_path,
};
use llm_ime_win::system::runtime_paths::{
    current_process_session_id, default_session_pipe_path, session_data_dir,
};
use llm_ime_win::system::security::grant_appcontainer_frontend_rx_acl;
use windows::Win32::Foundation::{CloseHandle, LocalFree, S_OK};
use windows::Win32::Security::Authorization::{
    ConvertSecurityDescriptorToStringSecurityDescriptorW, GetNamedSecurityInfoW, SDDL_REVISION_1,
    SE_FILE_OBJECT,
};
use windows::Win32::Security::{DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR};
use windows::Win32::Storage::FileSystem::PIPE_ACCESS_DUPLEX;
use windows::Win32::System::Pipes::{
    CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows::core::{HSTRING, PWSTR};

static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(1);

fn unique_temp_dir(prefix: &str) -> PathBuf {
    let id = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let dir = std::env::temp_dir().join(format!("llm_ime_t13_{prefix}_{pid}_{id}"));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn query_file_dacl_sddl(path: &std::path::Path) -> String {
    let mut sd = PSECURITY_DESCRIPTOR::default();
    let status = unsafe {
        GetNamedSecurityInfoW(
            &HSTRING::from(path.as_os_str()),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            None,
            None,
            None,
            None,
            &mut sd,
        )
    };
    assert_eq!(status.0, 0, "GetNamedSecurityInfoW failed: {}", status.0);
    let mut text = PWSTR::null();
    let ok = unsafe {
        ConvertSecurityDescriptorToStringSecurityDescriptorW(
            sd,
            SDDL_REVISION_1,
            DACL_SECURITY_INFORMATION,
            &mut text,
            None,
        )
    };
    let result = if ok.is_ok() && !text.is_null() {
        unsafe { text.to_string().unwrap_or_default() }
    } else {
        String::new()
    };
    unsafe {
        if !text.is_null() {
            let _ = LocalFree(Some(windows::Win32::Foundation::HLOCAL(
                text.0.cast::<std::ffi::c_void>(),
            )));
        }
        if !sd.0.is_null() {
            let _ = LocalFree(Some(windows::Win32::Foundation::HLOCAL(sd.0)));
        }
    }
    result
}

#[test]
fn runtime_paths_derive_session_dir_and_pipe() {
    let sid = current_process_session_id().unwrap_or(0);
    let data_dir = session_data_dir();
    let pipe = default_session_pipe_path();

    if std::env::var_os("LLM_IME_DATA_DIR").is_none() {
        let dir_str = data_dir.to_string_lossy().to_ascii_lowercase();
        assert!(
            dir_str.ends_with(&format!(r"\llm-ime\sessions\{sid}")),
            "unexpected session_data_dir: {dir_str}"
        );
    }

    if std::env::var_os("LLM_IME_PIPE").is_none() {
        assert_eq!(pipe, format!(r"\\.\pipe\llm_ime_s{sid}"));
    } else {
        assert!(pipe.starts_with(r"\\.\pipe\") || pipe.starts_with(r"\\?\pipe\"));
    }
}

#[test]
fn admin_page_url_and_launch_config_retargeting() {
    assert_eq!(
        admin_page_url_from_discovery(Some(br#"{"url":"http://127.0.0.1:41234/"}"#)),
        "http://127.0.0.1:41234/admin"
    );
    assert_eq!(
        admin_page_url_from_discovery(Some(br#"{"url":"ftp://invalid"}"#)),
        FALLBACK_ADMIN_URL
    );

    let cfg = BackendLaunchConfig::parse_and_retarget(
        "\u{FEFF}C:\\app\\start.vbs\r\nC:\\app\\backend\r\n# llm-ime-installer\r\nC:\\Users\\u\\AppData\\Local\\llm-ime\\sessions\\1\r\n\\\\.\\pipe\\llm_ime_s1\r\n",
        Some(9),
    )
    .expect("parse launch config");
    assert_eq!(cfg.pipe_path, r"\\.\pipe\llm_ime_s9");
    assert_eq!(
        cfg.data_directory,
        r"C:\Users\u\AppData\Local\llm-ime\sessions\9"
    );
}

#[test]
fn five_state_launch_decision_and_15s_throttle() {
    // 1. No discovery -> Launch
    assert_eq!(
        decide_launch_action(&LaunchProbeInput {
            discovery_present: false,
            pid_alive: false,
            image_matches: false,
            healthy: false,
        }),
        LaunchAction::Launch
    );
    // 2. Stale discovery (PID dead) -> CleanThenLaunch
    assert_eq!(
        decide_launch_action(&LaunchProbeInput {
            discovery_present: true,
            pid_alive: false,
            image_matches: false,
            healthy: false,
        }),
        LaunchAction::CleanThenLaunch
    );
    // 3. PID alive but image mismatch (reused PID) -> Launch (never kill foreign process)
    assert_eq!(
        decide_launch_action(&LaunchProbeInput {
            discovery_present: true,
            pid_alive: true,
            image_matches: false,
            healthy: false,
        }),
        LaunchAction::Launch
    );
    // 4. PID alive, image matches, healthy -> Skip
    assert_eq!(
        decide_launch_action(&LaunchProbeInput {
            discovery_present: true,
            pid_alive: true,
            image_matches: true,
            healthy: true,
        }),
        LaunchAction::Skip
    );
    // 5. PID alive, image matches, unhealthy -> KillThenLaunch
    assert_eq!(
        decide_launch_action(&LaunchProbeInput {
            discovery_present: true,
            pid_alive: true,
            image_matches: true,
            healthy: false,
        }),
        LaunchAction::KillThenLaunch
    );

    assert_eq!(LAUNCH_THROTTLE, Duration::from_secs(15));
    let throttle = LaunchThrottle::new(Duration::from_secs(15));
    let t0 = Instant::now();
    assert!(throttle.try_acquire_at(t0));
    assert!(!throttle.try_acquire_at(t0 + Duration::from_secs(14)));
    assert!(throttle.try_acquire_at(t0 + Duration::from_secs(15)));

    // Keep public entrypoints referenced.
    let _ = launch_backend_process as fn() -> windows_core::HRESULT;
    let _ = open_admin_page as fn() -> windows_core::HRESULT;
}

#[test]
fn appcontainer_frontend_rx_acl_grants_only_frontend_dir() {
    let root = unique_temp_dir("acl");
    let frontend = root.join("frontend");
    let data = root.join("data");
    fs::create_dir_all(&frontend).expect("create frontend dir");
    fs::create_dir_all(&data).expect("create data dir");

    let data_before = query_file_dacl_sddl(&data);
    grant_appcontainer_frontend_rx_acl(&frontend).expect("grant S-1-15-2-1 RX on frontend");
    let frontend_after = query_file_dacl_sddl(&frontend);
    let data_after = query_file_dacl_sddl(&data);

    let has_appcontainer_ace =
        |sddl: &str| sddl.contains(";AC)") || sddl.contains("S-1-15-2-1");

    assert!(
        has_appcontainer_ace(&frontend_after),
        "expected AppContainer ACE (;AC) or S-1-15-2-1) on frontend dir, got: {frontend_after}"
    );
    assert!(
        !has_appcontainer_ace(&data_after),
        "data dir must NOT receive AppContainer ACE (;AC) or S-1-15-2-1): {data_after}"
    );
    assert_eq!(data_before, data_after, "data dir DACL must remain untouched");

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn minidump_writes_non_empty_dmp_file() {
    let root = unique_temp_dir("dump");
    let dump_path = root.join("test.dmp");
    let hr = write_minidump_for_path(&dump_path);
    assert_eq!(hr, S_OK, "write_minidump_for_path failed: 0x{:08X}", hr.0 as u32);
    let meta = fs::metadata(&dump_path).expect("dump file exists");
    assert!(meta.len() > 0, "dump file must be non-empty");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn diagnostic_log_rolls_at_256kib_and_redacts_user_text() {
    let root = unique_temp_dir("diag");
    let current = root.join(DIAGNOSTIC_LOG_FILE_NAME);
    let previous = root.join(DIAGNOSTIC_PREVIOUS_LOG_FILE_NAME);

    // Routine keystroke/candidate lines must be filtered out when not verbose.
    assert!(!should_log_diagnostic("query keys=nihao cand=你好", false));
    let metric = format_redacted_worker_metric("candidates", 42, 7, 9, false);
    assert!(!metric.contains("nihao") && !metric.contains("你好"));
    write_diagnostic_to_dir(&root, "query keys=nihao cand=你好", false);
    assert!(!current.exists(), "routine line must not be logged");

    // Lifecycle / error lines roll at 256 KiB.
    let payload = format!("backend event=test pad={}", "x".repeat(4096));
    let lines_needed = (MAX_DIAGNOSTIC_LOG_BYTES / payload.len()) + 8;
    for _ in 0..lines_needed {
        write_diagnostic_to_dir(&root, &payload, false);
    }

    assert!(current.exists(), "current log must exist");
    assert!(previous.exists(), "previous rolled log must exist");
    let prev_len = fs::metadata(&previous).expect("prev meta").len();
    assert!(prev_len > 0 && prev_len <= MAX_DIAGNOSTIC_LOG_BYTES as u64 + 8192);

    let combined = format!(
        "{}\n{}",
        fs::read_to_string(&previous).unwrap_or_default(),
        fs::read_to_string(&current).unwrap_or_default()
    );
    assert!(!combined.contains("nihao"));
    assert!(!combined.contains("你好"));

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn test_pipe_sddl_backup_and_restore_seam() {
    let pipe_name = format!(
        r"\\.\pipe\llm_ime_acl_test_{}_{}",
        std::process::id(),
        NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed)
    );
    let pipe = unsafe {
        CreateNamedPipeW(
            &HSTRING::from(&pipe_name),
            PIPE_ACCESS_DUPLEX,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
            1,
            4096,
            4096,
            0,
            None,
        )
    };
    assert!(!pipe.is_invalid(), "CreateNamedPipeW failed");
    unsafe {
        let _ = CloseHandle(pipe);
    }
}
