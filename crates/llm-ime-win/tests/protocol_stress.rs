#![cfg(windows)]

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use llm_ime_proto::{
    encode_lim2_frame, ClientFrame, ClientMsg, FrontendSettings, PunctStyle, ServerFrame,
    ServerPush, ServerResp, WireCandidate, LIM2_PROTO_VERSION,
};
use llm_ime_win::ipc::overlapped::{OverlappedReadOp, OverlappedWriteOp, OwnedEvent, OwnedHandle};
use llm_ime_win::ipc::worker::{BackendWorker, WorkerEvent};
use llm_ime_win::ipc::WM_BACKEND_RESULT;
use llm_ime_win::{module_ref_count, ModuleRefGuard};
use windows::core::HSTRING;
use windows::Win32::Foundation::{ERROR_IO_PENDING, ERROR_PIPE_CONNECTED, INVALID_HANDLE_VALUE, WIN32_ERROR};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_OVERLAPPED, FILE_GENERIC_READ, FILE_GENERIC_WRITE, OPEN_EXISTING,
    PIPE_ACCESS_DUPLEX,
};
use windows::Win32::System::IO::{GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE,
    PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows::Win32::UI::WindowsAndMessaging::WM_APP;

static NEXT_PIPE_ID: AtomicU32 = AtomicU32::new(1);

fn unique_pipe_name(tag: &str) -> String {
    let pid = std::process::id();
    let id = NEXT_PIPE_ID.fetch_add(1, Ordering::Relaxed);
    format!(r"\\.\pipe\llm_ime_test_{tag}_{pid}_{id}")
}

fn create_overlapped_server_pipe(pipe_name: &str) -> OwnedHandle {
    let wide = HSTRING::from(pipe_name);
    let handle = unsafe {
        CreateNamedPipeW(
            &wide,
            PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_REJECT_REMOTE_CLIENTS | PIPE_WAIT,
            1,
            65536,
            65536,
            5000,
            None,
        )
    };
    assert_ne!(handle, INVALID_HANDLE_VALUE, "CreateNamedPipeW failed");
    OwnedHandle::new(handle)
}

fn wait_for_client_connection(pipe: &OwnedHandle, timeout_ms: u32) -> bool {
    let event = OwnedEvent::create_manual_reset().expect("create event");
    let mut ov = Box::new(OVERLAPPED::default());
    ov.hEvent = event.raw();
    let res = unsafe { ConnectNamedPipe(pipe.raw(), Some(&mut *ov)) };
    match res {
        Ok(()) => true,
        Err(e) => {
            let code = WIN32_ERROR::from_error(&e);
            if code == Some(ERROR_PIPE_CONNECTED) {
                true
            } else if code == Some(ERROR_IO_PENDING) {
                let wait = unsafe {
                    windows::Win32::System::Threading::WaitForSingleObject(event.raw(), timeout_ms)
                };
                if wait == windows::Win32::Foundation::WAIT_OBJECT_0 {
                    let mut transferred = 0u32;
                    unsafe { GetOverlappedResult(pipe.raw(), &*ov, &mut transferred, true) }.is_ok()
                } else {
                    false
                }
            } else {
                false
            }
        }
    }
}

fn read_exact_overlapped(op: &mut OverlappedReadOp, out: &mut [u8]) -> bool {
    let mut filled = 0usize;
    while filled < out.len() {
        let want = (out.len() - filled).min(op.capacity());
        match op.start_read(0, want) {
            Ok(Some(n)) if n > 0 => {
                out[filled..filled + n].copy_from_slice(&op.buffer()[..n]);
                filled += n;
            }
            Ok(Some(_)) => return false,
            Ok(None) => {
                let wait = unsafe {
                    windows::Win32::System::Threading::WaitForSingleObject(op.event(), 5000)
                };
                if wait != windows::Win32::Foundation::WAIT_OBJECT_0 {
                    return false;
                }
                match op.complete_if_ready(true) {
                    Ok(Some(n)) if n > 0 => {
                        out[filled..filled + n].copy_from_slice(&op.buffer()[..n]);
                        filled += n;
                    }
                    _ => return false,
                }
            }
            Err(_) => return false,
        }
    }
    true
}

fn read_lim2_client_frame(op: &mut OverlappedReadOp) -> Option<ClientFrame> {
    let mut hdr = [0u8; 8];
    if !read_exact_overlapped(op, &mut hdr) {
        return None;
    }
    let len = llm_ime_proto::decode_lim2_header(hdr).ok()?;
    let mut payload = vec![0u8; len];
    if len > 0 && !read_exact_overlapped(op, &mut payload) {
        return None;
    }
    llm_ime_proto::decode_lim2_payload(&payload).ok()
}

#[test]
fn wm_backend_result_constant_matches_contract() {
    assert_eq!(WM_BACKEND_RESULT, WM_APP + 41);
}

#[test]
fn lim2_30_generation_rapid_cancel_never_desyncs_read_stream() {
    let pipe_name = unique_pipe_name("rapid_cancel");
    let server_pipe = create_overlapped_server_pipe(&pipe_name);
    let pushed_count = Arc::new(AtomicUsize::new(0));
    let pushed_clone = Arc::clone(&pushed_count);
    let server_done = Arc::new(AtomicBool::new(false));
    let done_clone = Arc::clone(&server_done);

    let server_thread = thread::spawn(move || {
        assert!(wait_for_client_connection(&server_pipe, 5000));
        let mut reader = OverlappedReadOp::new(server_pipe.raw(), 65536).expect("server reader");
        let mut writer = OverlappedWriteOp::new(server_pipe.raw(), 65536).expect("server writer");

        let mut cancel_watermark = 0u64;
        let mut epoch = 1u64;
        let mut seen_gen30 = false;

        while let Some(frame) = read_lim2_client_frame(&mut reader) {
            match frame.msg {
                ClientMsg::Hello { session_id, .. } => {
                    let resp = ServerFrame::Response {
                        req_id: frame.req_id,
                        settings_epoch: epoch,
                        result: Ok(ServerResp::Welcome {
                            proto_ver: LIM2_PROTO_VERSION,
                            session_id,
                            settings: FrontendSettings::default(),
                        }),
                    };
                    let bytes = encode_lim2_frame(&resp).unwrap();
                    writer.write_all_blocking(&bytes, None, 5000).unwrap();
                }
                ClientMsg::CancelGeneration {
                    up_to_generation, ..
                } => {
                    cancel_watermark = cancel_watermark.max(up_to_generation);
                }
                ClientMsg::QueryCandidates {
                    generation,
                    raw_keys,
                    ..
                } => {
                    // Periodically interleave ServerPush::SettingsChanged frames.
                    if generation % 10 == 0 || generation == 1 {
                        epoch += 1;
                        let s = FrontendSettings {
                            page_size: ((epoch % 9) as u8).max(1),
                            ..Default::default()
                        };
                        let push = ServerFrame::Push(ServerPush::SettingsChanged {
                            settings_epoch: epoch,
                            settings: s,
                        });
                        let bytes = encode_lim2_frame(&push).unwrap();
                        writer.write_all_blocking(&bytes, None, 5000).unwrap();
                        pushed_clone.fetch_add(1, Ordering::Release);
                    }

                    if generation <= cancel_watermark {
                        let resp = ServerFrame::Response {
                            req_id: frame.req_id,
                            settings_epoch: epoch,
                            result: Ok(ServerResp::Cancelled { generation }),
                        };
                        let bytes = encode_lim2_frame(&resp).unwrap();
                        writer.write_all_blocking(&bytes, None, 5000).unwrap();
                    } else {
                        if generation == 30 {
                            seen_gen30 = true;
                        }
                        let resp = ServerFrame::Response {
                            req_id: frame.req_id,
                            settings_epoch: epoch,
                            result: Ok(ServerResp::Candidates {
                                generation,
                                total: 1,
                                items: vec![WireCandidate {
                                    word: format!("cand_{raw_keys}_{generation}"),
                                    consumed_keys: raw_keys.len() as u16,
                                }],
                                punct_style: PunctStyle::Full,
                            }),
                        };
                        let bytes = encode_lim2_frame(&resp).unwrap();
                        writer.write_all_blocking(&bytes, None, 5000).unwrap();
                    }
                    if seen_gen30 {
                        break;
                    }
                }
                _ => {}
            }
        }

        let _ = unsafe { DisconnectNamedPipe(server_pipe.raw()) };
        done_clone.store(true, Ordering::Release);
    });

    let mut worker = BackendWorker::start(pipe_name, None);
    for generation in 1u64..=30 {
        worker.request_candidates(generation, format!("k{generation}"), 9);
    }

    let deadline = Instant::now() + Duration::from_secs(10);
    let mut got_gen30 = false;
    let mut settings_updates = 0usize;
    let mut seq = 0u64;
    while Instant::now() < deadline && !got_gen30 {
        for ev in worker.drain_events() {
            match ev {
                WorkerEvent::CandidatesReady {
                    generation: 30,
                    candidates,
                    ..
                } => {
                    assert_eq!(candidates.first().map(|c| c.word.as_str()), Some("cand_k30_30"));
                    got_gen30 = true;
                }
                WorkerEvent::SettingsUpdated(_) => {
                    settings_updates += 1;
                }
                _ => {}
            }
        }
        if !got_gen30 {
            seq = worker.wait_since(seq, Duration::from_millis(50));
        }
    }

    let metrics = worker.metrics();
    worker.stop();
    let _ = server_thread.join();

    assert!(got_gen30, "did not receive final generation 30 candidates");
    assert_eq!(
        metrics.read_cancel_io_ex_count, 0,
        "read channel must never call CancelIoEx during active generation cancellation"
    );
    assert!(
        settings_updates >= pushed_count.load(Ordering::Acquire),
        "all pushed SettingsChanged frames must be delivered cleanly"
    );
    assert!(server_done.load(Ordering::Acquire));
}

#[test]
fn overlapped_drop_drains_pending_kernel_io_on_abrupt_eof() {
    let pipe_name = unique_pipe_name("abrupt_eof");
    let server_pipe = create_overlapped_server_pipe(&pipe_name);
    let server_thread = thread::spawn(move || {
        assert!(wait_for_client_connection(&server_pipe, 5000));
        let mut writer = OverlappedWriteOp::new(server_pipe.raw(), 64).expect("server writer");
        // Send only a 4-byte partial header, then delay before disconnecting.
        let _ = writer.write_all_blocking(b"LIM2", None, 2000);
        thread::sleep(Duration::from_millis(120));
        let _ = unsafe { DisconnectNamedPipe(server_pipe.raw()) };
    });

    let wide = HSTRING::from(pipe_name.as_str());
    let client_handle = unsafe {
        CreateFileW(
            &wide,
            FILE_GENERIC_READ.0 | FILE_GENERIC_WRITE.0,
            windows::Win32::Storage::FileSystem::FILE_SHARE_NONE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_OVERLAPPED,
            None,
        )
    }
    .expect("CreateFileW client failed");
    let client = OwnedHandle::new(client_handle);
    {
        let mut reader = OverlappedReadOp::new(client.raw(), 64).expect("client reader");
        // Start an overlapped read of 8 bytes; only 4 arrive, then we drop while IO is pending.
        let _ = reader.start_read(0, 8);
        thread::sleep(Duration::from_millis(20));
        // Drop must CancelIoEx + blocking GetOverlappedResult(..., true) without crashing/UB.
    }
    drop(client);
    let _ = server_thread.join();
}

#[test]
fn worker_joins_before_module_ref_reaches_zero() {
    struct Host {
        _worker: BackendWorker,
        _module_ref: ModuleRefGuard,
    }

    let before = module_ref_count();
    let pipe_name = unique_pipe_name("module_ref");
    let host = Host {
        _worker: BackendWorker::start(pipe_name, None),
        _module_ref: ModuleRefGuard::new(),
    };
    assert_eq!(module_ref_count(), before + 1);
    drop(host);
    assert_eq!(module_ref_count(), before);
}

#[cfg(feature = "legacy-cpp-backend")]
mod legacy_tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use llm_ime_win::ipc::legacy_cpp::pipe_client::{
        is_transient_pipe_error, should_fallback_to_json, LegacyPipeClient, LegacyPipeError,
    };
    use windows::Win32::Foundation::{
        ERROR_BROKEN_PIPE, ERROR_FILE_NOT_FOUND, ERROR_NO_DATA, ERROR_PIPE_NOT_CONNECTED,
        ERROR_SEM_TIMEOUT, ERROR_TIMEOUT,
    };

    #[test]
    fn transient_pipe_errors_keep_binary_mode_and_commit_never_retries() {
        for code in [
            ERROR_BROKEN_PIPE.0,
            ERROR_PIPE_NOT_CONNECTED.0,
            ERROR_NO_DATA.0,
            ERROR_TIMEOUT.0,
            ERROR_SEM_TIMEOUT.0,
            ERROR_FILE_NOT_FOUND.0,
        ] {
            assert!(is_transient_pipe_error(code), "expected transient: {code}");
            let err = LegacyPipeError::Transient(code);
            assert!(!should_fallback_to_json(&err));

            let calls = Rc::new(Cell::new(0usize));
            let calls_clone = Rc::clone(&calls);
            let mut client = LegacyPipeClient::with_transport(
                200,
                Box::new(move |_payload, _timeout| {
                    calls_clone.set(calls_clone.get() + 1);
                    Err(LegacyPipeError::Transient(code))
                }),
            );
            assert!(client.is_binary_mode());
            assert!(client.query_candidates("ni", 5).is_err());
            assert!(client.is_binary_mode(), "transient error {code} must not downgrade");
            assert_eq!(calls.get(), 1, "transient error {code} must fail in 1x budget");

            let commit_calls = calls.get();
            assert!(client.commit("你", true, true, true).is_err());
            assert_eq!(
                calls.get(),
                commit_calls + 1,
                "commit must never auto-retry within the same call"
            );
        }

        // ERROR_ACCESS_DENIED falls back to line-delimited JSON.
        let mut client = LegacyPipeClient::with_transport(
            200,
            Box::new(|_payload, _timeout| Err(LegacyPipeError::AccessDenied)),
        );
        assert!(should_fallback_to_json(&LegacyPipeError::AccessDenied));
        assert!(client.query_candidates("ni", 5).is_err());
        assert!(!client.is_binary_mode(), "access denied must downgrade to JSON mode");
    }
}
