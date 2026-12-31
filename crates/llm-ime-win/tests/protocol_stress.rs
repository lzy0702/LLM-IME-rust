#![cfg(windows)]

use std::sync::atomic::{AtomicU32, Ordering};
use std::thread;
use std::time::Duration;

use llm_ime_win::ipc::WM_BACKEND_RESULT;
use llm_ime_win::ipc::overlapped::{OverlappedReadOp, OverlappedWriteOp, OwnedEvent, OwnedHandle};
use llm_ime_win::ipc::worker::BackendWorker;
use llm_ime_win::{ModuleRefGuard, module_ref_count};
use windows::Win32::Foundation::{
    ERROR_IO_PENDING, ERROR_PIPE_CONNECTED, INVALID_HANDLE_VALUE, WIN32_ERROR,
};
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
use windows::core::HSTRING;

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
            4,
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

#[test]
fn wm_backend_result_constant_matches_contract() {
    assert_eq!(WM_BACKEND_RESULT, WM_APP + 41);
}

#[cfg(not(feature = "legacy-cpp-backend"))]
mod lim2_tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::thread;
    use std::time::{Duration, Instant};

    use llm_ime_proto::{
        ClientFrame, ClientMsg, FrontendSettings, LIM2_PROTO_VERSION, PunctStyle, ServerFrame,
        ServerPush, ServerResp, WireCandidate, encode_lim2_frame,
    };
    use llm_ime_win::ipc::overlapped::{OverlappedReadOp, OverlappedWriteOp};
    use llm_ime_win::ipc::worker::{BackendWorker, WorkerEvent};
    use windows::Win32::System::Pipes::DisconnectNamedPipe;

    use super::{
        create_overlapped_server_pipe, read_exact_overlapped, unique_pipe_name,
        wait_for_client_connection,
    };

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
    fn lim2_30_generation_rapid_cancel_never_desyncs_read_stream() {
        let pipe_name = unique_pipe_name("rapid_cancel");
        let server_pipe = create_overlapped_server_pipe(&pipe_name);
        let pushed_count = Arc::new(AtomicUsize::new(0));
        let pushed_clone = Arc::clone(&pushed_count);
        let server_done = Arc::new(AtomicBool::new(false));
        let done_clone = Arc::clone(&server_done);

        let server_thread = thread::spawn(move || {
            assert!(wait_for_client_connection(&server_pipe, 5000));
            let mut reader =
                OverlappedReadOp::new(server_pipe.raw(), 65536).expect("server reader");
            let mut writer =
                OverlappedWriteOp::new(server_pipe.raw(), 65536).expect("server writer");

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
                        assert_eq!(
                            candidates.first().map(|c| c.word.as_str()),
                            Some("cand_k30_30")
                        );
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
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread;
    use std::time::{Duration, Instant};

    use llm_ime_proto::legacy::{
        MsgValue, decode_lim1_header, decode_msgpack, encode_lim1_frame, msg_string, msg_unsigned,
    };
    use llm_ime_win::ipc::legacy_cpp::pipe_client::{
        LegacyCancelToken, LegacyPipeClient, LegacyPipeError, is_transient_pipe_error,
        should_fallback_to_json,
    };
    use llm_ime_win::ipc::overlapped::{OverlappedReadOp, OverlappedWriteOp, OwnedEvent};
    use llm_ime_win::ipc::worker::{BackendWorker, WorkerEvent};
    use windows::Win32::Foundation::{
        ERROR_BROKEN_PIPE, ERROR_FILE_NOT_FOUND, ERROR_NO_DATA, ERROR_PIPE_NOT_CONNECTED,
        ERROR_SEM_TIMEOUT, ERROR_TIMEOUT,
    };
    use windows::Win32::System::Pipes::DisconnectNamedPipe;

    use super::{
        create_overlapped_server_pipe, read_exact_overlapped, unique_pipe_name,
        wait_for_client_connection,
    };

    fn read_lim1_client_frame(op: &mut OverlappedReadOp) -> Option<MsgValue> {
        let mut hdr = [0u8; 8];
        if !read_exact_overlapped(op, &mut hdr) {
            return None;
        }
        let len = decode_lim1_header(hdr).ok()?;
        let mut payload = vec![0u8; len];
        if len > 0 && !read_exact_overlapped(op, &mut payload) {
            return None;
        }
        decode_msgpack(&payload).ok()
    }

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
            assert!(
                client.is_binary_mode(),
                "transient error {code} must not downgrade"
            );
            assert_eq!(
                calls.get(),
                1,
                "transient error {code} must fail in 1x budget"
            );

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
        assert!(
            !client.is_binary_mode(),
            "access denied must downgrade to JSON mode"
        );
    }

    #[test]
    fn lim1_overlapped_backend_worker_verifies_cpp_wire_fields_and_multi_chunk_framing() {
        let pipe_name = unique_pipe_name("lim1_worker_e2e");
        let server_pipe = create_overlapped_server_pipe(&pipe_name);
        let saw_commit = Arc::new(AtomicBool::new(false));
        let saw_commit_clone = Arc::clone(&saw_commit);

        let server_thread = thread::spawn(move || {
            assert!(wait_for_client_connection(&server_pipe, 5000));
            let mut reader =
                OverlappedReadOp::new(server_pipe.raw(), 65536).expect("server reader");
            let mut writer =
                OverlappedWriteOp::new(server_pipe.raw(), 65536).expect("server writer");

            while let Some(req) = read_lim1_client_frame(&mut reader) {
                let req_type = msg_string(req.find("type"), "type").unwrap().to_owned();
                let session_id = msg_string(req.find("sessionId"), "sessionId")
                    .unwrap()
                    .to_owned();
                assert!(!session_id.is_empty());

                match req_type.as_str() {
                    "session" => {
                        let resp = encode_lim1_frame(&MsgValue::Map(vec![
                            ("sessionId".into(), MsgValue::String(session_id)),
                            ("ok".into(), MsgValue::Bool(true)),
                        ]))
                        .unwrap();
                        writer.write_all_blocking(&resp, None, 5000).unwrap();
                    }
                    "candidates" => {
                        let keys = msg_string(req.find("keys"), "keys").unwrap().to_owned();
                        assert_eq!(msg_string(req.find("format"), "format").unwrap(), "packed");
                        assert_eq!(msg_unsigned(req.find("page"), "page").unwrap(), 1);
                        assert!(msg_unsigned(req.find("pageSize"), "pageSize").unwrap() >= 512);
                        assert!(req.find("limit").is_none());

                        let resp = encode_lim1_frame(&MsgValue::Map(vec![
                            ("punctStyle".into(), MsgValue::String("full".into())),
                            ("total".into(), MsgValue::UInt(1)),
                            (
                                "cand".into(),
                                MsgValue::String(format!("你好_{keys}\x1f{}\x1e", keys.len())),
                            ),
                        ]))
                        .unwrap();
                        // Deliberately split the LIM1 response across two writes (partial header + body)
                        // to exercise LegacyPipeClient's multi-chunk ReadFile framing loop.
                        writer.write_all_blocking(&resp[..5], None, 5000).unwrap();
                        thread::sleep(Duration::from_millis(5));
                        writer.write_all_blocking(&resp[5..], None, 5000).unwrap();
                    }
                    "commit" => {
                        assert_eq!(msg_string(req.find("text"), "text").unwrap(), "你好");
                        assert_eq!(req.find("new"), Some(&MsgValue::Bool(false)));
                        assert!(req.find("isNew").is_none());
                        assert_eq!(req.find("update"), Some(&MsgValue::Bool(true)));
                        assert_eq!(req.find("learn"), Some(&MsgValue::Bool(true)));

                        let resp = encode_lim1_frame(&MsgValue::Map(vec![
                            ("punctStyle".into(), MsgValue::String("full".into())),
                            ("committedText".into(), MsgValue::String("你好".into())),
                        ]))
                        .unwrap();
                        writer.write_all_blocking(&resp, None, 5000).unwrap();
                        saw_commit_clone.store(true, Ordering::Release);
                        break;
                    }
                    _ => {}
                }
            }
            let _ = unsafe { DisconnectNamedPipe(server_pipe.raw()) };
        });

        let mut worker = BackendWorker::start(pipe_name, None);
        worker.request_candidates(1, "nihao", 9);

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut got_cands = false;
        let mut seq = 0u64;
        while Instant::now() < deadline && !got_cands {
            for ev in worker.drain_events() {
                if let WorkerEvent::CandidatesReady {
                    generation: 1,
                    candidates,
                    ..
                } = ev
                {
                    assert!(candidates.iter().any(|c| c.word == "你好_nihao"));
                    got_cands = true;
                }
            }
            if !got_cands {
                seq = worker.wait_since(seq, Duration::from_millis(50));
            }
        }
        assert!(got_cands, "expected LIM1 candidates from BackendWorker");

        worker.commit("你好", false, true, true);
        let mut got_commit = false;
        while Instant::now() < deadline && !got_commit {
            for ev in worker.drain_events() {
                if matches!(ev, WorkerEvent::Committed) {
                    got_commit = true;
                }
            }
            if !got_commit {
                seq = worker.wait_since(seq, Duration::from_millis(50));
            }
        }

        worker.stop();
        let _ = server_thread.join();
        assert!(got_commit && saw_commit.load(Ordering::Acquire));
    }

    #[test]
    fn pre_signaled_wake_event_resets_without_busy_spin() {
        let pipe_name = unique_pipe_name("lim1_wake_no_spin");
        let server_pipe = create_overlapped_server_pipe(&pipe_name);

        let server_thread = thread::spawn(move || {
            assert!(wait_for_client_connection(&server_pipe, 5000));
            let mut reader =
                OverlappedReadOp::new(server_pipe.raw(), 65536).expect("server reader");
            let mut writer =
                OverlappedWriteOp::new(server_pipe.raw(), 65536).expect("server writer");

            let _req = read_lim1_client_frame(&mut reader).expect("candidates req");
            thread::sleep(Duration::from_millis(60));
            let resp = encode_lim1_frame(&MsgValue::Map(vec![
                ("punctStyle".into(), MsgValue::String("full".into())),
                ("total".into(), MsgValue::UInt(1)),
                ("cand".into(), MsgValue::String("你\x1f2\x1e".into())),
            ]))
            .unwrap();
            writer.write_all_blocking(&resp, None, 5000).unwrap();
            let _ = unsafe { DisconnectNamedPipe(server_pipe.raw()) };
        });

        let wake_event = OwnedEvent::create_manual_reset().unwrap();
        let shutdown_event = OwnedEvent::create_manual_reset().unwrap();
        // Pre-signal manual-reset wake_event while `is_cancelled` remains false.
        wake_event.set().unwrap();

        let checks = Cell::new(0usize);
        let is_cancelled = || {
            checks.set(checks.get() + 1);
            false
        };
        let cancel = LegacyCancelToken {
            wake_event: wake_event.raw(),
            shutdown_event: shutdown_event.raw(),
            is_cancelled: &is_cancelled,
        };

        let mut client = LegacyPipeClient::new(&pipe_name, 1500);
        let resp = client
            .query_candidates_with_cancel("ni", 9, Some(&cancel))
            .expect("query_candidates_with_cancel");
        let _ = server_thread.join();

        assert_eq!(resp.candidates.len(), 1);
        assert!(
            checks.get() <= 16,
            "expected bounded wake checks instead of busy-spin, got {}",
            checks.get()
        );
    }
}
