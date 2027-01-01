#![cfg(unix)]

use std::collections::BTreeSet;
use std::ffi::{CStr, CString, c_char, c_void};
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use llm_ime_fe_core::Candidate;
use llm_ime_mac::{
    ACT_COMMIT, ACT_MODE_CHANGED, ACT_UPDATE_CANDIDATES, ACT_UPDATE_PREEDIT, BackendLauncher,
    HIT_MISS, HIT_NEXT_PAGE, HIT_PREV_PAGE, LauncherConfig, LauncherState, LlmImeBridge,
    LlmImeCallbacks, LlmImeHandle, MAC_MOD_SHIFT, has_usable_gguf_no_env, llm_ime_activate_session,
    llm_ime_commit_candidate, llm_ime_compute_layout_json, llm_ime_create,
    llm_ime_deactivate_session, llm_ime_destroy, llm_ime_flush_composition, llm_ime_handle_key,
    llm_ime_hit_test, llm_ime_get_state_json, llm_ime_reset_session, llm_ime_string_free,
    llm_ime_take_commit_text, llm_ime_turn_page, post_backend_restart_http,
};
use llm_ime_proto::{
    ClientFrame, ClientMsg, FrontendSettings, LIM2_PROTO_VERSION, ServerFrame, ServerResp,
    decode_lim2_header, decode_lim2_payload, encode_lim2_frame,
};
use serde_json::Value;

static NEXT_TMP_ID: AtomicU64 = AtomicU64::new(1);

fn make_temp_dir(label: &str) -> PathBuf {
    let id = NEXT_TMP_ID.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let dir = std::env::temp_dir().join(format!("llm-ime-mac-t6-{label}-{pid}-{id}"));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn write_valid_gguf(path: &Path) {
    let mut bytes = Vec::with_capacity(128);
    bytes.extend_from_slice(b"GGUF");
    bytes.extend_from_slice(&[0u8; 124]);
    fs::write(path, bytes).expect("write valid gguf");
}

fn write_start_stub(script_path: &Path, marker_path: &Path) {
    let script = format!(
        "#!/bin/sh\necho spawned >> \"{}\"\n",
        marker_path.display()
    );
    fs::write(script_path, script).expect("write stub script");
    let mut perms = fs::metadata(script_path).expect("stat stub").permissions();
    perms.set_mode(0o755);
    fs::set_permissions(script_path, perms).expect("chmod stub");
}

fn take_c_string(ptr: *mut c_char) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    let s = unsafe { CStr::from_ptr(ptr) }.to_string_lossy().into_owned();
    unsafe { llm_ime_string_free(ptr) };
    Some(s)
}

fn wait_for_file(path: &Path, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if path.exists() {
            return true;
        }
        thread::sleep(Duration::from_millis(20));
    }
    false
}

#[test]
fn launcher_checks_gguf_magic_skips_partial_and_recovers_on_dir_mtime() {
    let root = make_temp_dir("launcher");
    let data_dir = root.join("data");
    let models_dir = data_dir.join("models");
    let bundled_dir = root.join("bundled");
    let script_path = root.join("start-backend.sh");
    let marker_path = root.join("spawned.log");

    fs::create_dir_all(&models_dir).unwrap();
    fs::create_dir_all(&bundled_dir).unwrap();
    write_start_stub(&script_path, &marker_path);

    // Empty models directory -> no usable GGUF.
    assert!(!has_usable_gguf_no_env(&data_dir, Some(&bundled_dir)));

    // Invalid HTML file, too-short file, and partial file with valid GGUF magic -> still false.
    fs::write(models_dir.join("bad.gguf"), b"<html>404</html>").unwrap();
    fs::write(models_dir.join("tiny.gguf"), b"GGUF1234").unwrap();
    write_valid_gguf(&models_dir.join("Qwen.gguf.partial"));
    write_valid_gguf(&models_dir.join("Qwen.gguf.crdownload"));
    write_valid_gguf(&models_dir.join("Qwen.gguf.download"));
    assert!(!has_usable_gguf_no_env(&data_dir, Some(&bundled_dir)));

    // Launcher starts in MissingModel, refuses to spawn, and returns admin_url() == None.
    let cfg = LauncherConfig {
        data_dir: data_dir.clone(),
        bundled_model_dir: Some(bundled_dir.clone()),
        start_script: script_path.clone(),
        cooldown: Duration::from_secs(3),
        models_poll_interval: Duration::from_secs(2),
        ignore_process_env: true,
    };
    let mut launcher = BackendLauncher::new(cfg.clone());
    assert_eq!(launcher.state(), &LauncherState::MissingModel);
    assert!(launcher.admin_url().is_none());
    assert_eq!(launcher.ensure_started(), LauncherState::MissingModel);
    assert!(!marker_path.exists());

    // Valid GGUF in bundled_dir makes has_usable_gguf_no_env return true.
    write_valid_gguf(&bundled_dir.join("bundled.gguf"));
    assert!(has_usable_gguf_no_env(&data_dir, Some(&bundled_dir)));
    fs::remove_file(bundled_dir.join("bundled.gguf")).unwrap();

    // Sleep briefly so directory mtime advances on filesystems with coarse timestamps.
    thread::sleep(Duration::from_millis(50));
    let t0 = Instant::now();
    // Prime last_mtime_check.
    assert!(!launcher.poll_models_dir(t0));

    write_valid_gguf(&models_dir.join("valid.gguf"));
    assert!(has_usable_gguf_no_env(&data_dir, Some(&bundled_dir)));

    // Before 2s interval -> no poll trigger.
    assert!(!launcher.poll_models_dir(t0 + Duration::from_millis(500)));
    // After 2s interval -> detects mtime change and spawns stub script.
    assert!(launcher.poll_models_dir(t0 + Duration::from_secs(3)));
    assert_eq!(launcher.state(), &LauncherState::Starting);
    assert!(wait_for_file(&marker_path, Duration::from_secs(2)));

    // Verify raw HTTP POST /api/backend/restart includes exact Host: 127.0.0.1:<port>\r\n header.
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock http");
    let port = listener.local_addr().unwrap().port();
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
        let mut buf = [0u8; 2048];
        let n = stream.read(&mut buf).expect("read request");
        let req = String::from_utf8_lossy(&buf[..n]).into_owned();
        let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
        let _ = stream.flush();
        req
    });
    let code = post_backend_restart_http("127.0.0.1", port, Duration::from_secs(2))
        .expect("post restart");
    assert_eq!(code, 200);
    let captured = server.join().expect("join mock http");
    assert!(captured.starts_with("POST /api/backend/restart HTTP/1.1\r\n"));
    let expected_host = format!("Host: 127.0.0.1:{port}\r\n");
    assert!(
        captured.contains(&expected_host),
        "missing expected Host header in request:\n{captured}"
    );

    // restart_or_spawn falls back to spawning start-backend.sh when server.json is absent.
    let marker2 = root.join("spawned2.log");
    let script2 = root.join("start-backend-2.sh");
    write_start_stub(&script2, &marker2);
    let mut launcher2 = BackendLauncher::new(LauncherConfig {
        start_script: script2,
        ..cfg
    });
    assert_eq!(launcher2.restart_or_spawn(), LauncherState::Starting);
    assert!(wait_for_file(&marker2, Duration::from_secs(2)));

    let _ = fs::remove_dir_all(&root);
}

static CALLBACK_COUNT: AtomicUsize = AtomicUsize::new(0);

unsafe extern "C" fn test_on_state_changed(_user_data: *mut c_void) {
    CALLBACK_COUNT.fetch_add(1, Ordering::Relaxed);
}

fn send_key(handle: *mut LlmImeHandle, key_code: u16, flags: u64, chars: Option<&str>) -> u8 {
    let cstr = chars.map(|s| CString::new(s).unwrap());
    let ptr = cstr.as_ref().map(|c| c.as_ptr()).unwrap_or(std::ptr::null());
    unsafe { llm_ime_handle_key(handle, key_code, flags, 0, ptr, false) }
}

fn send_flags(handle: *mut LlmImeHandle, key_code: u16, flags: u64) -> u8 {
    unsafe { llm_ime_handle_key(handle, key_code, flags, 0, std::ptr::null(), true) }
}

#[test]
fn ffi_partial_commit_drains_commit_text_and_updates_remaining_preedit() {
    CALLBACK_COUNT.store(0, Ordering::Relaxed);
    let root = make_temp_dir("ffi");
    let cfg = LauncherConfig {
        data_dir: root.join("data"),
        bundled_model_dir: None,
        start_script: root.join("missing.sh"),
        cooldown: Duration::from_secs(3),
        models_poll_interval: Duration::from_secs(2),
        ignore_process_env: true,
    };
    let handle = Box::into_raw(Box::new(LlmImeHandle {
        bridge: LlmImeBridge::with_config(cfg, std::ptr::null_mut(), Some(test_on_state_changed), false),
    }));

    let sid = CString::new("sess-1").unwrap();
    unsafe { llm_ime_activate_session(handle, sid.as_ptr(), 0) };

    // 1. V-mode division: v, 1, 0, /, 2 (no backend needed!)
    send_key(handle, 9, 0, Some("v")); // kVK_ANSI_V = 9
    send_key(handle, 18, 0, Some("1")); // 1
    send_key(handle, 29, 0, Some("0")); // 0
    send_key(handle, 44, 0, Some("/")); // /
    send_key(handle, 19, 0, Some("2")); // 2
    let st_json: Value =
        serde_json::from_str(&take_c_string(unsafe { llm_ime_get_state_json(handle) }).unwrap())
            .unwrap();
    assert_eq!(st_json["preedit"], "v10/2");
    assert_eq!(st_json["special_mode"], 2);
    let cands = st_json["candidates"].as_array().unwrap();
    assert!(
        cands.iter().any(|c| c["word"].as_str() == Some("5")),
        "expected division result 5 in {cands:?}"
    );
    // Flush composition drains preedit cleanly.
    let flushed = take_c_string(unsafe { llm_ime_flush_composition(handle) });
    assert_eq!(flushed.as_deref(), Some("v10/2"));
    assert!(take_c_string(unsafe { llm_ime_flush_composition(handle) }).is_none());

    // 2. V-mode time: v, 1, 2, :, 3, 4
    send_key(handle, 9, 0, Some("v"));
    send_key(handle, 18, 0, Some("1"));
    send_key(handle, 19, 0, Some("2"));
    send_key(handle, 41, MAC_MOD_SHIFT, Some(":")); // ; + Shift = :
    send_key(handle, 20, 0, Some("3"));
    send_key(handle, 21, 0, Some("4"));
    let st_time: Value =
        serde_json::from_str(&take_c_string(unsafe { llm_ime_get_state_json(handle) }).unwrap())
            .unwrap();
    assert_eq!(st_time["preedit"], "v12:34");
    assert!(
        !st_time["candidates"].as_array().unwrap().is_empty(),
        "expected local time candidates"
    );
    // Release Shift after typing `:` -> must NOT toggle ascii_mode!
    let rel_colon = send_flags(handle, 56, 0);
    assert_eq!(rel_colon & ACT_MODE_CHANGED, 0);
    let _ = take_c_string(unsafe { llm_ime_flush_composition(handle) });

    // 3. Shift+/ outputs full-width "？" and releasing Shift does NOT toggle ascii_mode.
    send_flags(handle, 56, MAC_MOD_SHIFT);
    let q_mask = send_key(handle, 44, MAC_MOD_SHIFT, Some("?"));
    assert_ne!(q_mask & ACT_COMMIT, 0);
    assert_eq!(
        take_c_string(unsafe { llm_ime_take_commit_text(handle) }).as_deref(),
        Some("？")
    );
    let rel_q = send_flags(handle, 56, 0);
    assert_eq!(rel_q & ACT_MODE_CHANGED, 0);
    let st_after_q: Value =
        serde_json::from_str(&take_c_string(unsafe { llm_ime_get_state_json(handle) }).unwrap())
            .unwrap();
    assert_eq!(st_after_q["ascii_mode"], false);

    // 4. Shift+LeftArrow (unmapped keyCode 123) and releasing Shift does NOT toggle ascii_mode.
    send_flags(handle, 56, MAC_MOD_SHIFT);
    send_key(handle, 123, MAC_MOD_SHIFT, None);
    let rel_arrow = send_flags(handle, 56, 0);
    assert_eq!(rel_arrow & ACT_MODE_CHANGED, 0);
    let st_after_arrow: Value =
        serde_json::from_str(&take_c_string(unsafe { llm_ime_get_state_json(handle) }).unwrap())
            .unwrap();
    assert_eq!(st_after_arrow["ascii_mode"], false);

    // 5. Partial prefix commit: nihaoshijie with consumed_keys=5 ("你好").
    unsafe {
        (*handle).bridge.inject_test_candidates(
            "nihaoshijie",
            &[
                Candidate::new("你好", 5),
                Candidate::new("你好世界", 11),
            ],
        );
    }
    let commit_mask = unsafe { llm_ime_commit_candidate(handle, 0) };
    assert_ne!(commit_mask & ACT_COMMIT, 0);
    assert_ne!(commit_mask & ACT_UPDATE_PREEDIT, 0);
    assert_ne!(commit_mask & ACT_UPDATE_CANDIDATES, 0);
    assert_eq!(
        take_c_string(unsafe { llm_ime_take_commit_text(handle) }).as_deref(),
        Some("你好")
    );
    assert!(take_c_string(unsafe { llm_ime_take_commit_text(handle) }).is_none());
    let st_partial: Value =
        serde_json::from_str(&take_c_string(unsafe { llm_ime_get_state_json(handle) }).unwrap())
            .unwrap();
    assert_eq!(st_partial["preedit"], "shijie");

    // 6. Page-2 click: 12 candidates (page_size=9), turn to page 2, click page item 0 -> commits index 9 ("cand9").
    let twelve: Vec<Candidate> = (0..12)
        .map(|i| Candidate::new(format!("cand{i}"), 4))
        .collect();
    unsafe { (*handle).bridge.inject_test_candidates("abcd", &twelve) };
    let page_mask = unsafe { llm_ime_turn_page(handle, 1) };
    assert_ne!(page_mask & ACT_UPDATE_CANDIDATES, 0);
    let commit_p2 = unsafe { llm_ime_commit_candidate(handle, 0) };
    assert_ne!(commit_p2 & ACT_COMMIT, 0);
    assert_eq!(
        take_c_string(unsafe { llm_ime_take_commit_text(handle) }).as_deref(),
        Some("cand9")
    );

    // 7. Layout JSON + hit_test: candidate center -> 0..count, prev/next -> -1/-2, empty -> -3.
    let widths = [40.0_f32, 60.0_f32, 50.0_f32];
    let layout_json: Value = serde_json::from_str(
        &take_c_string(unsafe {
            llm_ime_compute_layout_json(
                handle,
                false,
                80.0,
                40.0,
                widths.as_ptr(),
                widths.len(),
                720.0,
            )
        })
        .unwrap(),
    )
    .unwrap();
    assert!(layout_json["width"].as_f64().unwrap() > 0.0);
    assert!(layout_json["height"].as_f64().unwrap() > 0.0);
    let items = layout_json["items"].as_array().unwrap();
    assert_eq!(items.len(), 3);
    for (i, item) in items.iter().enumerate() {
        let b = &item["bounds"];
        let cx = ((b["left"].as_f64().unwrap() + b["right"].as_f64().unwrap()) * 0.5) as f32;
        let cy = ((b["top"].as_f64().unwrap() + b["bottom"].as_f64().unwrap()) * 0.5) as f32;
        assert_eq!(unsafe { llm_ime_hit_test(handle, cx, cy) }, i as i32);
    }
    let prev = &layout_json["previous_page_button"];
    let prev_x = ((prev["left"].as_f64().unwrap() + prev["right"].as_f64().unwrap()) * 0.5) as f32;
    let prev_y = ((prev["top"].as_f64().unwrap() + prev["bottom"].as_f64().unwrap()) * 0.5) as f32;
    assert_eq!(unsafe { llm_ime_hit_test(handle, prev_x, prev_y) }, HIT_PREV_PAGE);

    let next = &layout_json["next_page_button"];
    let next_x = ((next["left"].as_f64().unwrap() + next["right"].as_f64().unwrap()) * 0.5) as f32;
    let next_y = ((next["top"].as_f64().unwrap() + next["bottom"].as_f64().unwrap()) * 0.5) as f32;
    assert_eq!(unsafe { llm_ime_hit_test(handle, next_x, next_y) }, HIT_NEXT_PAGE);

    assert_eq!(unsafe { llm_ime_hit_test(handle, 1.0, 1.0) }, HIT_MISS);

    // 8. Deactivate another session does not clear current; deactivate current does.
    let other_sid = CString::new("sess-other").unwrap();
    unsafe { llm_ime_deactivate_session(handle, other_sid.as_ptr()) };
    let st_keep: Value =
        serde_json::from_str(&take_c_string(unsafe { llm_ime_get_state_json(handle) }).unwrap())
            .unwrap();
    assert_eq!(st_keep["session_id"], "sess-1");
    unsafe { llm_ime_deactivate_session(handle, sid.as_ptr()) };
    let st_cleared: Value =
        serde_json::from_str(&take_c_string(unsafe { llm_ime_get_state_json(handle) }).unwrap())
            .unwrap();
    assert_eq!(st_cleared["session_id"], "");

    // Clean destroy without deadlock.
    unsafe { llm_ime_destroy(handle) };
    assert!(CALLBACK_COUNT.load(Ordering::Relaxed) > 0);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn ffi_header_and_rust_exports_are_in_sync() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let header = fs::read_to_string(manifest_dir.join("include/llm_ime_mac.h"))
        .expect("read llm_ime_mac.h");
    let lib_rs = fs::read_to_string(manifest_dir.join("src/lib.rs")).expect("read src/lib.rs");

    let mut header_syms = BTreeSet::new();
    for line in header.lines() {
        let trimmed = line.trim();
        if let Some(pos) = trimmed.find("llm_ime_") {
            let rest = &trimmed[pos..];
            let end = rest
                .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                .unwrap_or(rest.len());
            if rest[end..].starts_with('(') {
                header_syms.insert(rest[..end].to_string());
            }
        }
    }

    let mut rust_syms = BTreeSet::new();
    let mut saw_no_mangle = false;
    for line in lib_rs.lines() {
        let trimmed = line.trim();
        if trimmed == "#[unsafe(no_mangle)]" {
            saw_no_mangle = true;
            continue;
        }
        if saw_no_mangle {
            if let Some(pos) = trimmed.find("pub unsafe extern \"C\" fn ") {
                let rest = &trimmed[pos + "pub unsafe extern \"C\" fn ".len()..];
                let end = rest
                    .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                    .unwrap_or(rest.len());
                rust_syms.insert(rest[..end].to_string());
            }
            saw_no_mangle = false;
        }
    }

    assert!(!header_syms.is_empty(), "parsed zero symbols from header");
    assert_eq!(
        header_syms, rust_syms,
        "mismatch between include/llm_ime_mac.h and src/lib.rs exports"
    );
}

#[test]
fn ffi_create_and_destroy_with_background_worker_exits_cleanly() {
    let handle = unsafe {
        llm_ime_create(LlmImeCallbacks {
            user_data: std::ptr::null_mut(),
            on_state_changed: Some(test_on_state_changed),
        })
    };
    assert!(!handle.is_null());
    let sid = CString::new("live-worker").unwrap();
    unsafe { llm_ime_activate_session(handle, sid.as_ptr(), 0) };
    unsafe { llm_ime_destroy(handle) };
}

#[test]
fn launcher_bundle_fallbacks_pipe_propagation_and_mid_session_respawn() {
    let root = make_temp_dir("bundle-pipe");
    let home_dir = root.join("home");
    let data_dir = home_dir.join("Library/Application Support/llm-ime");
    let runtime_dir = data_dir.join("runtime");
    fs::create_dir_all(&runtime_dir).unwrap();

    // 1. Bundle layout: <app>/Contents/MacOS/LlmIme + Contents/Resources/{start-backend.sh, model/bundled.gguf}
    let app_contents = root.join("LlmIme.app/Contents");
    let macos_exe = app_contents.join("MacOS/LlmIme");
    let res_dir = app_contents.join("Resources");
    let res_script = res_dir.join("start-backend.sh");
    let res_model_dir = res_dir.join("model");
    fs::create_dir_all(macos_exe.parent().unwrap()).unwrap();
    fs::create_dir_all(&res_model_dir).unwrap();
    fs::write(&macos_exe, b"exe").unwrap();
    write_valid_gguf(&res_model_dir.join("bundled.gguf"));

    let pipe_capture = root.join("pipe_env.txt");
    let capture_script = format!(
        "#!/bin/sh\nprintf '%s\\n%s\\n' \"$LLM_IME_PIPE\" \"$LLM_IME_DATA_DIR\" >> \"{}\"\n",
        pipe_capture.display()
    );
    fs::write(&res_script, capture_script).unwrap();
    let mut perms = fs::metadata(&res_script).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&res_script, perms).unwrap();

    let home_str = home_dir.to_string_lossy().into_owned();
    let env_home_only = |k: &str| -> Option<String> {
        if k == "HOME" {
            Some(home_str.clone())
        } else {
            None
        }
    };

    // With no LLM_IME_* env vars, probes <current_exe>/../../Resources/{start-backend.sh, model}
    let mut bundle_cfg = LauncherConfig::from_env_with(env_home_only, Some(&macos_exe));
    bundle_cfg.ignore_process_env = true;
    assert_eq!(bundle_cfg.data_dir, data_dir);
    assert_eq!(bundle_cfg.start_script, res_script);
    assert_eq!(
        bundle_cfg.bundled_model_dir.as_deref(),
        Some(res_model_dir.as_path())
    );

    // Bundled model prevents false MissingModel even when data_dir/models is empty
    let mut bundle_launcher = BackendLauncher::new(bundle_cfg.clone());
    assert_ne!(bundle_launcher.state(), &LauncherState::MissingModel);
    assert!(bundle_launcher.has_model());

    // Spawning exports LLM_IME_PIPE and LLM_IME_DATA_DIR to start-backend.sh
    let expected_sock = bundle_cfg.resolve_socket_path();
    assert_eq!(bundle_launcher.ensure_started(), LauncherState::Starting);
    assert!(wait_for_file(&pipe_capture, Duration::from_secs(2)));
    // Wait slightly for both lines to flush
    thread::sleep(Duration::from_millis(50));
    let captured_lines: Vec<String> = fs::read_to_string(&pipe_capture)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    assert_eq!(
        captured_lines.first().map(String::as_str),
        Some(expected_sock.to_string_lossy().as_ref())
    );
    assert_eq!(
        captured_lines.get(1).map(String::as_str),
        Some(data_dir.to_string_lossy().as_ref())
    );

    // 2. Fallback to line 0 of <data_dir>/runtime/backend-launch.txt when outside bundle
    let non_bundle_exe = root.join("bin/dev-runner");
    fs::create_dir_all(non_bundle_exe.parent().unwrap()).unwrap();
    let launch_txt_script = root.join("installed-start-backend.sh");
    write_start_stub(&launch_txt_script, &root.join("unused.log"));
    fs::write(
        runtime_dir.join("backend-launch.txt"),
        format!(
            "\u{FEFF}{}\n{}\n# llm-ime-installer\n{}\n{}\n",
            launch_txt_script.display(),
            root.display(),
            data_dir.display(),
            expected_sock.display()
        ),
    )
    .unwrap();

    let launch_txt_cfg = LauncherConfig::from_env_with(env_home_only, Some(&non_bundle_exe));
    assert_eq!(launch_txt_cfg.start_script, launch_txt_script);
    assert!(launch_txt_cfg.bundled_model_dir.is_none());

    // 3. Final fallback to <data_dir>/start-backend.sh when backend-launch.txt is absent
    fs::remove_file(runtime_dir.join("backend-launch.txt")).unwrap();
    let data_fallback_cfg = LauncherConfig::from_env_with(env_home_only, Some(&non_bundle_exe));
    assert_eq!(
        data_fallback_cfg.start_script,
        data_dir.join("start-backend.sh")
    );

    // 4. Socket override precedence: LLM_IME_PIPE > LLM_IME_UNIX_SOCKET
    assert_eq!(
        data_fallback_cfg.resolve_socket_path_with(|k| match k {
            "LLM_IME_UNIX_SOCKET" => Some("/tmp/legacy-unix.sock".to_string()),
            _ => None,
        }),
        PathBuf::from("/tmp/legacy-unix.sock")
    );
    assert_eq!(
        data_fallback_cfg.resolve_socket_path_with(|k| match k {
            "LLM_IME_PIPE" => Some("/tmp/preferred-pipe.sock".to_string()),
            "LLM_IME_UNIX_SOCKET" => Some("/tmp/legacy-unix.sock".to_string()),
            _ => None,
        }),
        PathBuf::from("/tmp/preferred-pipe.sock")
    );

    // 5. Bridge: activate_session skips spawn when connected; Append auto-respawns when disconnected (with cooldown)
    let respawn_log = root.join("respawn.log");
    let respawn_script = root.join("respawn-start.sh");
    write_start_stub(&respawn_script, &respawn_log);
    let bridge_cfg = LauncherConfig {
        data_dir: data_dir.clone(),
        bundled_model_dir: Some(res_model_dir),
        start_script: respawn_script,
        cooldown: Duration::from_secs(3),
        models_poll_interval: Duration::from_secs(2),
        ignore_process_env: true,
    };
    let handle = Box::into_raw(Box::new(LlmImeHandle {
        bridge: LlmImeBridge::with_config(bridge_cfg, std::ptr::null_mut(), None, false),
    }));

    unsafe { (*handle).bridge.set_connected_for_test(true) };
    let sid = CString::new("sess-connected").unwrap();
    unsafe { llm_ime_activate_session(handle, sid.as_ptr(), 0) };
    thread::sleep(Duration::from_millis(50));
    assert!(
        !respawn_log.exists(),
        "activate_session must skip on_activate_session when already connected"
    );

    // Simulate mid-session backend disconnect -> typing 'n' ('Append') triggers ensure_started()
    unsafe { (*handle).bridge.set_connected_for_test(false) };
    send_key(handle, 45, 0, Some("n")); // kVK_ANSI_N = 45
    assert!(
        wait_for_file(&respawn_log, Duration::from_secs(2)),
        "KeyAction::Append must auto-respawn backend when disconnected"
    );
    // Immediate second keystroke 'i' within 3s cooldown must NOT spawn a duplicate process
    send_key(handle, 34, 0, Some("i")); // kVK_ANSI_I = 34
    thread::sleep(Duration::from_millis(80));
    let spawn_count = fs::read_to_string(&respawn_log).unwrap().lines().count();
    assert_eq!(spawn_count, 1, "cooldown must throttle repeated spawns");

    unsafe { llm_ime_destroy(handle) };
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn deactivate_session_preserves_backend_slot_and_explicit_reset_clears_active_slot() {
    use std::os::unix::net::UnixListener;
    use std::sync::{Arc, Mutex, mpsc};

    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let root = PathBuf::from("/tmp").join(format!("lime-ks-{}-{nanos}", std::process::id()));
    fs::create_dir_all(&root).expect("create short /tmp dir for keep-slot test");
    let data_dir = root.join("data");
    let bundled_dir = root.join("bundled");
    fs::create_dir_all(&bundled_dir).unwrap();
    write_valid_gguf(&bundled_dir.join("test.gguf"));
    let mut cfg = LauncherConfig::from_env_with(
        |k| match k {
            "LLM_IME_DATA_DIR" => Some(data_dir.to_string_lossy().into_owned()),
            _ => None,
        },
        None,
    );
    cfg.bundled_model_dir = Some(bundled_dir);
    cfg.ignore_process_env = true;

    let local_sock = cfg.resolve_socket_path();
    if let Some(parent) = local_sock.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    let _ = fs::remove_file(&local_sock);
    let listener = UnixListener::bind(&local_sock).expect("bind local socket");
    let recorded: Arc<Mutex<Vec<ClientMsg>>> = Arc::new(Mutex::new(Vec::new()));
    let rec_srv = Arc::clone(&recorded);
    let (done_tx, done_rx) = mpsc::channel::<()>();

    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept bridge client");
        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
        loop {
            let mut hdr = [0u8; 8];
            if stream.read_exact(&mut hdr).is_err() {
                break;
            }
            let Ok(len) = decode_lim2_header(hdr) else {
                break;
            };
            let mut payload = vec![0u8; len];
            if stream.read_exact(&mut payload).is_err() {
                break;
            }
            let Ok(frame): Result<ClientFrame, _> = decode_lim2_payload(&payload) else {
                break;
            };
            let is_reset = matches!(frame.msg, ClientMsg::ResetSession { .. });
            let resp = match &frame.msg {
                ClientMsg::Hello { session_id, .. } => ServerResp::Welcome {
                    proto_ver: LIM2_PROTO_VERSION,
                    session_id: session_id.clone(),
                    settings: FrontendSettings::default(),
                },
                _ => ServerResp::Ack,
            };
            rec_srv.lock().unwrap().push(frame.msg);
            let encoded = encode_lim2_frame(&ServerFrame::Response {
                req_id: frame.req_id,
                settings_epoch: 1,
                result: Ok(resp),
            })
            .expect("encode resp");
            if stream.write_all(&encoded).is_err() || stream.flush().is_err() {
                break;
            }
            if is_reset {
                let _ = done_tx.send(());
                break;
            }
        }
    });

    let handle = Box::into_raw(Box::new(LlmImeHandle {
        bridge: LlmImeBridge::with_config(cfg, std::ptr::null_mut(), None, true),
    }));

    let w1 = CString::new("mac-100-w1").unwrap();
    let w2 = CString::new("mac-200-w2").unwrap();
    unsafe {
        llm_ime_activate_session(handle, w1.as_ptr(), 0);
        llm_ime_deactivate_session(handle, w1.as_ptr());
        llm_ime_activate_session(handle, w2.as_ptr(), 0);
        llm_ime_deactivate_session(handle, w2.as_ptr());
        llm_ime_activate_session(handle, w1.as_ptr(), 0);
    }
    thread::sleep(Duration::from_millis(80));
    unsafe { llm_ime_reset_session(handle) };

    done_rx
        .recv_timeout(Duration::from_secs(3))
        .expect("server should receive explicit ResetSession");
    unsafe { llm_ime_destroy(handle) };
    server.join().expect("server join");

    let msgs = recorded.lock().unwrap();
    let reset_msgs: Vec<_> = msgs
        .iter()
        .filter_map(|m| match m {
            ClientMsg::ResetSession { session_id } => Some(session_id.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        reset_msgs,
        vec!["mac-100-w1"],
        "deactivate_session must NEVER send ResetSession; only explicit reset_session may: {msgs:?}"
    );
    assert!(msgs.iter().any(|m| matches!(
        m,
        ClientMsg::Hello { session_id, .. } if session_id == "mac-100-w1"
    )));
    assert!(msgs.iter().any(|m| matches!(
        m,
        ClientMsg::Hello { session_id, .. } if session_id == "mac-200-w2"
    )));

    let _ = fs::remove_file(&local_sock);
    let _ = fs::remove_dir_all(&root);
}
