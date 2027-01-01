#![cfg(windows)]

#[path = "common/mock_tsf.rs"]
mod mock_tsf;

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use llm_ime_fe_core::{Candidate, RectI};
use llm_ime_proto::{
    ClientFrame, ClientMsg, FrontendSettings, LIM2_PROTO_VERSION, PunctStyle, ServerFrame,
    ServerResp, WireCandidate, decode_lim2_header, decode_lim2_payload, encode_lim2_frame,
};
use llm_ime_win::com::class_factory::dll_can_unload_now;
use llm_ime_win::ipc::overlapped::{OverlappedReadOp, OverlappedWriteOp, OwnedEvent, OwnedHandle};
use llm_ime_win::ipc::worker::{BackendWorker, WorkerEvent};
use llm_ime_win::tsf::text_service::{TextService, derive_focus_session_id};
use mock_tsf::MockTsfHost;
use windows::Win32::Foundation::{
    ERROR_IO_PENDING, ERROR_PIPE_CONNECTED, INVALID_HANDLE_VALUE, LPARAM, RECT, S_OK,
    WAIT_OBJECT_0, WIN32_ERROR, WPARAM,
};
use windows::Win32::Storage::FileSystem::{FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX};
use windows::Win32::System::IO::{GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE,
    PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows::Win32::System::Threading::WaitForSingleObject;
use windows::Win32::UI::TextServices::{
    ITfContextView, ITfKeyEventSink, ITfTextInputProcessorEx, ITfTextLayoutSink,
    ITfThreadFocusSink, ITfThreadMgrEventSink, TF_E_NOLAYOUT, TF_LC_CHANGE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage,
};
use windows::core::HSTRING;
use windows_core::{ComObject, Interface};

static NEXT_FOCUS_PIPE: AtomicU32 = AtomicU32::new(1);

fn unique_pipe_name(tag: &str) -> String {
    let pid = std::process::id();
    let id = NEXT_FOCUS_PIPE.fetch_add(1, Ordering::Relaxed);
    format!(r"\\.\pipe\llm_ime_focus_test_{tag}_{pid}_{id}")
}

fn create_overlapped_server_pipe(pipe_name: &str, max_instances: u32) -> OwnedHandle {
    let wide = HSTRING::from(pipe_name);
    let handle = unsafe {
        CreateNamedPipeW(
            &wide,
            PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_REJECT_REMOTE_CLIENTS | PIPE_WAIT,
            max_instances,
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
                let wait = unsafe { WaitForSingleObject(event.raw(), timeout_ms) };
                if wait == WAIT_OBJECT_0 {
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
                let wait = unsafe { WaitForSingleObject(op.event(), 5000) };
                if wait != WAIT_OBJECT_0 {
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
    let len = decode_lim2_header(hdr).ok()?;
    let mut payload = vec![0u8; len];
    if len > 0 && !read_exact_overlapped(op, &mut payload) {
        return None;
    }
    decode_lim2_payload(&payload).ok()
}

fn pump_sta_messages() {
    let mut msg = MSG::default();
    while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

#[test]
fn derive_focus_session_id_is_deterministic_and_distinct_per_document_mgr() {
    let pid = std::process::id();
    let host_a = MockTsfHost::new();
    let host_b = MockTsfHost::new();

    let sid_none = derive_focus_session_id(None);
    assert_eq!(sid_none, format!("tsf-{pid}"));

    let sid_a1 = derive_focus_session_id(Some(&host_a.document_mgr));
    let sid_a2 = derive_focus_session_id(Some(&host_a.document_mgr));
    let sid_b = derive_focus_session_id(Some(&host_b.document_mgr));

    assert_eq!(sid_a1, sid_a2, "same ITfDocumentMgr must derive stable session_id");
    assert_ne!(sid_a1, sid_b, "distinct ITfDocumentMgr instances must derive distinct session_ids");
    assert!(sid_a1.starts_with(&format!("tsf-{pid}-")));
    assert!(sid_b.starts_with(&format!("tsf-{pid}-")));
}

#[test]
fn focus_switch_between_document_mgrs_sends_hello_on_single_persistent_pipe_and_deduplicates() {
    let pipe_name = unique_pipe_name("tsf_focus_switch");
    // Enforce max_instances = 1 and a single ConnectNamedPipe accept so any client
    // disconnect/reconnect would fail immediately.
    let server_pipe = create_overlapped_server_pipe(&pipe_name, 1);
    let recorded = Arc::new(Mutex::new(Vec::<ClientMsg>::new()));
    let recorded_server = Arc::clone(&recorded);

    let server_thread = thread::spawn(move || {
        assert!(wait_for_client_connection(&server_pipe, 5000));
        let mut reader = OverlappedReadOp::new(server_pipe.raw(), 65536).expect("server reader");
        let mut writer = OverlappedWriteOp::new(server_pipe.raw(), 65536).expect("server writer");

        while let Some(frame) = read_lim2_client_frame(&mut reader) {
            recorded_server
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(frame.msg.clone());

            let resp_result = match frame.msg {
                ClientMsg::Hello {
                    proto_ver,
                    session_id,
                    ..
                } => {
                    assert_eq!(proto_ver, LIM2_PROTO_VERSION);
                    Ok(ServerResp::Welcome {
                        proto_ver: LIM2_PROTO_VERSION,
                        session_id,
                        settings: FrontendSettings::default(),
                    })
                }
                ClientMsg::GetSettings => Ok(ServerResp::Settings(FrontendSettings::default())),
                ClientMsg::QueryCandidates {
                    generation,
                    raw_keys,
                    ..
                } => Ok(ServerResp::Candidates {
                    generation,
                    total: 1,
                    items: vec![WireCandidate {
                        word: format!("词_{raw_keys}"),
                        consumed_keys: raw_keys.len() as u16,
                    }],
                    punct_style: PunctStyle::Full,
                }),
                ClientMsg::Commit { text, .. } => Ok(ServerResp::Committed {
                    committed_text: Some(text),
                    punct_style: PunctStyle::Full,
                }),
                ClientMsg::CancelGeneration { .. }
                | ClientMsg::ResetSession { .. }
                | ClientMsg::Ping => Ok(ServerResp::Ack),
                ClientMsg::PatchSettings(_) => {
                    Ok(ServerResp::Settings(FrontendSettings::default()))
                }
            };

            let resp = ServerFrame::Response {
                req_id: frame.req_id,
                settings_epoch: 1,
                result: resp_result,
            };
            let bytes = encode_lim2_frame(&resp).expect("encode server frame");
            if writer.write_all_blocking(&bytes, None, 5000).is_err() {
                break;
            }
        }
        let _ = unsafe { DisconnectNamedPipe(server_pipe.raw()) };
    });

    let host_a = MockTsfHost::new();
    let host_b = MockTsfHost::new();
    let sid_a = derive_focus_session_id(Some(&host_a.document_mgr));
    let sid_b = derive_focus_session_id(Some(&host_b.document_mgr));
    assert_ne!(sid_a, sid_b);

    let svc_obj = ComObject::new(TextService::with_pipe_path(&pipe_name));
    let tip: ITfTextInputProcessorEx = svc_obj.to_interface();
    let event_sink: ITfThreadMgrEventSink = tip.cast().expect("ITfThreadMgrEventSink");
    let focus_sink: ITfThreadFocusSink = tip.cast().expect("ITfThreadFocusSink");
    let key_sink: ITfKeyEventSink = tip.cast().expect("ITfKeyEventSink");

    let wait_for_recorded = |pred: &dyn Fn(&[ClientMsg]) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            pump_sta_messages();
            {
                let guard = recorded.lock().unwrap_or_else(|e| e.into_inner());
                if pred(&guard) {
                    return;
                }
            }
            thread::sleep(Duration::from_millis(10));
        }
        let guard = recorded.lock().unwrap_or_else(|e| e.into_inner());
        panic!("timed out waiting for expected LIM2 messages; recorded so far: {guard:?}");
    };

    // 1. ActivateEx with initial focus on `host_a.document_mgr` -> switches & warms `sid_a`.
    unsafe { tip.ActivateEx(&host_a.thread_mgr, 51, 0) }.expect("ActivateEx");
    assert_eq!(svc_obj.active_session_id().as_deref(), Some(sid_a.as_str()));

    wait_for_recorded(&|msgs| {
        msgs.iter().any(|m| {
            matches!(
                m,
                ClientMsg::Hello {
                    proto_ver: LIM2_PROTO_VERSION,
                    session_id,
                    warmup: true,
                } if session_id == &sid_a
            )
        })
    });

    // 2. Repeated focus events on the SAME document manager must be deduplicated.
    unsafe {
        event_sink
            .OnSetFocus(&host_a.document_mgr, &host_a.document_mgr)
            .expect("redundant OnSetFocus 1");
        event_sink
            .OnSetFocus(
                &host_a.document_mgr,
                None::<&windows::Win32::UI::TextServices::ITfDocumentMgr>,
            )
            .expect("redundant OnSetFocus 2");
        focus_sink
            .OnSetThreadFocus()
            .expect("redundant OnSetThreadFocus 1");
        focus_sink
            .OnSetThreadFocus()
            .expect("redundant OnSetThreadFocus 2");
    }

    // Start composing in `host_a` so we verify both `QueryCandidates` routing and
    // `cancel_input()` behavior when focus moves to `host_b`.
    let _ = unsafe { key_sink.OnKeyDown(&host_a.context, WPARAM(b'N' as usize), LPARAM(0)) };
    assert_eq!(host_a.document_text(), "n");

    wait_for_recorded(&|msgs| {
        msgs.iter().any(|m| {
            matches!(
                m,
                ClientMsg::QueryCandidates { session_id, raw_keys, .. }
                    if session_id == &sid_a && raw_keys == "n"
            )
        })
    });

    // 3. Switch focus from `host_a.document_mgr` to `host_b.document_mgr`.
    unsafe {
        host_a
            .thread_mgr
            .SetFocus(&host_b.document_mgr)
            .expect("MockThreadMgr::SetFocus(host_b)");
        event_sink
            .OnSetFocus(&host_b.document_mgr, &host_a.document_mgr)
            .expect("OnSetFocus(host_b, host_a)");
    }
    assert_eq!(
        host_a.document_text(),
        "",
        "switching between distinct document managers must cancel active preedit"
    );
    assert_eq!(svc_obj.active_session_id().as_deref(), Some(sid_b.as_str()));

    // Repeated focus notifications on `host_b.document_mgr` must also be deduplicated.
    unsafe {
        event_sink
            .OnSetFocus(&host_b.document_mgr, &host_b.document_mgr)
            .expect("redundant OnSetFocus on host_b");
        focus_sink
            .OnSetThreadFocus()
            .expect("redundant OnSetThreadFocus on host_b");
    }

    // Type and commit in `host_b` over the real persistent pipe + STA HWND_MESSAGE loop.
    let _ = unsafe { key_sink.OnKeyDown(&host_b.context, WPARAM(b'W' as usize), LPARAM(0)) };
    assert_eq!(host_b.document_text(), "w");

    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        pump_sta_messages();
        let eaten =
            unsafe { key_sink.OnTestKeyDown(&host_b.context, WPARAM(b'1' as usize), LPARAM(0)) }
                .expect("OnTestKeyDown 1");
        if eaten.as_bool() {
            let _ =
                unsafe { key_sink.OnKeyDown(&host_b.context, WPARAM(b'1' as usize), LPARAM(0)) };
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(host_b.document_text(), "词_w");

    wait_for_recorded(&|msgs| {
        msgs.iter().any(|m| {
            matches!(
                m,
                ClientMsg::Commit { session_id, text, .. }
                    if session_id == &sid_b && text == "词_w"
            )
        })
    });

    // 4. Switch thread focus back to `host_a.document_mgr` via `OnSetThreadFocus()`.
    unsafe {
        host_a
            .thread_mgr
            .SetFocus(&host_a.document_mgr)
            .expect("MockThreadMgr::SetFocus(host_a)");
        focus_sink
            .OnSetThreadFocus()
            .expect("OnSetThreadFocus -> host_a");
        focus_sink
            .OnSetThreadFocus()
            .expect("redundant OnSetThreadFocus -> host_a");
    }
    assert_eq!(svc_obj.active_session_id().as_deref(), Some(sid_a.as_str()));

    wait_for_recorded(&|msgs| {
        let warm_hellos: Vec<&str> = msgs
            .iter()
            .filter_map(|m| match m {
                ClientMsg::Hello {
                    session_id,
                    warmup: true,
                    ..
                } => Some(session_id.as_str()),
                _ => None,
            })
            .collect();
        warm_hellos.len() >= 3
    });

    unsafe { tip.Deactivate() }.expect("Deactivate");
    assert_eq!(svc_obj.active_session_id(), None);
    let _ = server_thread.join();

    let final_msgs = recorded.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let warm_hello_sids: Vec<&str> = final_msgs
        .iter()
        .filter_map(|m| match m {
            ClientMsg::Hello {
                proto_ver: LIM2_PROTO_VERSION,
                session_id,
                warmup: true,
            } => Some(session_id.as_str()),
            _ => None,
        })
        .collect();

    assert_eq!(
        warm_hello_sids,
        vec![sid_a.as_str(), sid_b.as_str(), sid_a.as_str()],
        "expected exact deduplicated warmup Hello sequence across single persistent pipe; all msgs: {final_msgs:?}"
    );
}

#[test]
fn backend_worker_switch_session_updates_all_requests_and_persists_across_reconnect() {
    let pipe_name = unique_pipe_name("worker_reconnect_sid");
    let server_pipe_1 = create_overlapped_server_pipe(&pipe_name, 2);
    let server_pipe_2 = create_overlapped_server_pipe(&pipe_name, 2);

    let conn1_msgs = Arc::new(Mutex::new(Vec::<ClientMsg>::new()));
    let conn2_msgs = Arc::new(Mutex::new(Vec::<ClientMsg>::new()));
    let conn1_clone = Arc::clone(&conn1_msgs);
    let conn2_clone = Arc::clone(&conn2_msgs);

    let server_thread = thread::spawn(move || {
        // Connection 1: serves initial Hello, SwitchSession Hello, 2 QueryCandidates
        // (with CancelGeneration), Commit, and ResetSession — then drops pipe to test reconnect.
        assert!(wait_for_client_connection(&server_pipe_1, 5000));
        {
            let mut reader = OverlappedReadOp::new(server_pipe_1.raw(), 65536).unwrap();
            let mut writer = OverlappedWriteOp::new(server_pipe_1.raw(), 65536).unwrap();

            while let Some(frame) = read_lim2_client_frame(&mut reader) {
                let is_reset = matches!(frame.msg, ClientMsg::ResetSession { .. });
                conn1_clone
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(frame.msg.clone());

                match frame.msg {
                    ClientMsg::Hello { session_id, .. } => {
                        let resp = ServerFrame::Response {
                            req_id: frame.req_id,
                            settings_epoch: 1,
                            result: Ok(ServerResp::Welcome {
                                proto_ver: LIM2_PROTO_VERSION,
                                session_id,
                                settings: FrontendSettings::default(),
                            }),
                        };
                        writer
                            .write_all_blocking(&encode_lim2_frame(&resp).unwrap(), None, 5000)
                            .unwrap();
                    }
                    ClientMsg::QueryCandidates { generation: 1, .. } => {
                        // Hold generation 1 unanswered briefly so generation 2 triggers CancelGeneration!
                        continue;
                    }
                    ClientMsg::CancelGeneration {
                        up_to_generation, ..
                    } => {
                        let resp = ServerFrame::Response {
                            req_id: frame.req_id,
                            settings_epoch: 1,
                            result: Ok(ServerResp::Ack),
                        };
                        writer
                            .write_all_blocking(&encode_lim2_frame(&resp).unwrap(), None, 5000)
                            .unwrap();
                        let _ = up_to_generation;
                    }
                    ClientMsg::QueryCandidates {
                        generation,
                        raw_keys,
                        ..
                    } => {
                        let resp = ServerFrame::Response {
                            req_id: frame.req_id,
                            settings_epoch: 1,
                            result: Ok(ServerResp::Candidates {
                                generation,
                                total: 1,
                                items: vec![WireCandidate {
                                    word: format!("ok_{raw_keys}"),
                                    consumed_keys: raw_keys.len() as u16,
                                }],
                                punct_style: PunctStyle::Full,
                            }),
                        };
                        writer
                            .write_all_blocking(&encode_lim2_frame(&resp).unwrap(), None, 5000)
                            .unwrap();
                    }
                    ClientMsg::Commit { text, .. } => {
                        let resp = ServerFrame::Response {
                            req_id: frame.req_id,
                            settings_epoch: 1,
                            result: Ok(ServerResp::Committed {
                                committed_text: Some(text),
                                punct_style: PunctStyle::Full,
                            }),
                        };
                        writer
                            .write_all_blocking(&encode_lim2_frame(&resp).unwrap(), None, 5000)
                            .unwrap();
                    }
                    ClientMsg::ResetSession { .. } => {
                        let resp = ServerFrame::Response {
                            req_id: frame.req_id,
                            settings_epoch: 1,
                            result: Ok(ServerResp::Ack),
                        };
                        writer
                            .write_all_blocking(&encode_lim2_frame(&resp).unwrap(), None, 5000)
                            .unwrap();
                    }
                    _ => {}
                }

                if is_reset {
                    break;
                }
            }
            let _ = unsafe { DisconnectNamedPipe(server_pipe_1.raw()) };
        }
        drop(server_pipe_1);

        // Connection 2: verifies reconnect automatically sends latest desired `session_id`.
        assert!(wait_for_client_connection(&server_pipe_2, 5000));
        {
            let mut reader = OverlappedReadOp::new(server_pipe_2.raw(), 65536).unwrap();
            let mut writer = OverlappedWriteOp::new(server_pipe_2.raw(), 65536).unwrap();

            while let Some(frame) = read_lim2_client_frame(&mut reader) {
                let is_query = matches!(frame.msg, ClientMsg::QueryCandidates { .. });
                conn2_clone
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(frame.msg.clone());

                match frame.msg {
                    ClientMsg::Hello { session_id, .. } => {
                        let resp = ServerFrame::Response {
                            req_id: frame.req_id,
                            settings_epoch: 1,
                            result: Ok(ServerResp::Welcome {
                                proto_ver: LIM2_PROTO_VERSION,
                                session_id,
                                settings: FrontendSettings::default(),
                            }),
                        };
                        writer
                            .write_all_blocking(&encode_lim2_frame(&resp).unwrap(), None, 5000)
                            .unwrap();
                    }
                    ClientMsg::QueryCandidates {
                        generation,
                        raw_keys,
                        ..
                    } => {
                        let resp = ServerFrame::Response {
                            req_id: frame.req_id,
                            settings_epoch: 1,
                            result: Ok(ServerResp::Candidates {
                                generation,
                                total: 1,
                                items: vec![WireCandidate {
                                    word: format!("reconn_{raw_keys}"),
                                    consumed_keys: raw_keys.len() as u16,
                                }],
                                punct_style: PunctStyle::Full,
                            }),
                        };
                        writer
                            .write_all_blocking(&encode_lim2_frame(&resp).unwrap(), None, 5000)
                            .unwrap();
                    }
                    _ => {}
                }

                if is_query {
                    break;
                }
            }
            let _ = unsafe { DisconnectNamedPipe(server_pipe_2.raw()) };
        }
    });

    let mut worker = BackendWorker::start(pipe_name, None);

    // Wait for initialSessionReady on Connection 1.
    let mut seq = 0u64;
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut ready = false;
    while Instant::now() < deadline && !ready {
        for ev in worker.drain_events() {
            if ev == WorkerEvent::SessionReady {
                ready = true;
            }
        }
        if !ready {
            seq = worker.wait_since(seq, Duration::from_millis(50));
        }
    }
    assert!(ready, "initial SessionReady not received");

    let target_sid = "tsf-4242-editbox1";
    worker.switch_session(target_sid, true);
    worker.request_candidates(1, "ni", 9);

    // Ensure generation 1 was actually written to Connection 1 before sending generation 2,
    // so in-band CancelGeneration is exercised with the switched `session_id`.
    let wait_gen1_deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < wait_gen1_deadline {
        let seen_gen1 = conn1_msgs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .any(|m| matches!(m, ClientMsg::QueryCandidates { generation: 1, .. }));
        if seen_gen1 {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }

    worker.request_candidates(2, "nihao", 9);
    worker.commit("你好", true, true, true);
    worker.reset();

    // Wait for Connection 2 to accept the reconnected worker, then issue generation 3.
    let reconn_deadline = Instant::now() + Duration::from_secs(5);
    let mut reconnected = false;
    while Instant::now() < reconn_deadline && !reconnected {
        for ev in worker.drain_events() {
            if ev == WorkerEvent::SessionReady && worker.metrics().reconnects >= 1 {
                reconnected = true;
            }
        }
        if !reconnected {
            seq = worker.wait_since(seq, Duration::from_millis(50));
        }
    }
    assert!(reconnected, "worker did not reconnect to server_pipe_2");

    worker.request_candidates(3, "zaijian", 9);
    let mut got_gen3 = false;
    let gen3_deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < gen3_deadline && !got_gen3 {
        for ev in worker.drain_events() {
            if let WorkerEvent::CandidatesReady {
                generation: 3,
                candidates,
                ..
            } = ev
            {
                assert_eq!(candidates.first().map(|c| c.word.as_str()), Some("reconn_zaijian"));
                got_gen3 = true;
            }
        }
        if !got_gen3 {
            seq = worker.wait_since(seq, Duration::from_millis(50));
        }
    }
    assert!(got_gen3, "did not receive CandidatesReady after reconnect");

    worker.stop();
    let _ = server_thread.join();

    let c1 = conn1_msgs.lock().unwrap_or_else(|e| e.into_inner()).clone();
    assert!(
        matches!(
            c1.first(),
            Some(ClientMsg::Hello {
                session_id,
                warmup: false,
                ..
            }) if session_id == "default"
        ),
        "initial Hello before SwitchSession must default to \"default\": {c1:?}"
    );
    assert!(
        c1.iter().any(|m| matches!(
            m,
            ClientMsg::Hello {
                session_id,
                warmup: true,
                ..
            } if session_id == target_sid
        )),
        "SwitchSession must send warm Hello on the same pipe: {c1:?}"
    );
    assert!(
        c1.iter().any(|m| matches!(
            m,
            ClientMsg::QueryCandidates { session_id, generation: 1, .. } if session_id == target_sid
        )),
        "QueryCandidates must use switched session_id: {c1:?}"
    );
    assert!(
        c1.iter().any(|m| matches!(
            m,
            ClientMsg::CancelGeneration { session_id, up_to_generation: 1 } if session_id == target_sid
        )),
        "CancelGeneration must use switched session_id: {c1:?}"
    );
    assert!(
        c1.iter().any(|m| matches!(
            m,
            ClientMsg::Commit { session_id, text, .. } if session_id == target_sid && text == "你好"
        )),
        "Commit must use switched session_id: {c1:?}"
    );
    assert!(
        c1.iter().any(|m| matches!(
            m,
            ClientMsg::ResetSession { session_id } if session_id == target_sid
        )),
        "ResetSession must use switched session_id: {c1:?}"
    );

    let c2 = conn2_msgs.lock().unwrap_or_else(|e| e.into_inner()).clone();
    assert!(
        matches!(
            c2.first(),
            Some(ClientMsg::Hello {
                session_id,
                warmup: true,
                ..
            }) if session_id == target_sid
        ),
        "reconnect Hello must preserve latest desired session_id and warmup: {c2:?}"
    );
    assert!(
        c2.iter().any(|m| matches!(
            m,
            ClientMsg::QueryCandidates { session_id, generation: 3, .. } if session_id == target_sid
        )),
        "post-reconnect QueryCandidates must use preserved session_id: {c2:?}"
    );
}

#[test]
fn electron_caret_follow_does_not_poison_center_fallback_and_clears_on_focus_or_hide() {
    let before_refs = llm_ime_win::module_ref_count();
    {
        let pipe_name = unique_pipe_name("electron_caret_follow");
        let svc_obj = ComObject::new(TextService::with_pipe_path(&pipe_name));
        let tip: ITfTextInputProcessorEx = svc_obj.to_interface();
        let key_sink: ITfKeyEventSink = tip.cast().expect("ITfKeyEventSink");
        let event_sink: ITfThreadMgrEventSink = tip.cast().expect("ITfThreadMgrEventSink");
        let focus_sink: ITfThreadFocusSink = tip.cast().expect("ITfThreadFocusSink");
        let layout_sink: ITfTextLayoutSink = tip.cast().expect("ITfTextLayoutSink");

        let host = MockTsfHost::new();
        // Sub-context inside the same Electron process passed directly to `OnKeyDown`
        // without a separate `OnSetFocus` event.
        let sub_host = MockTsfHost::new();

        unsafe { tip.ActivateEx(&host.thread_mgr, 88, 0) }.expect("ActivateEx");
        assert_eq!(sub_host.context_sink_count(), 0);

        // 1. Simulate Chromium/Electron first-frame `TS_E_NOLAYOUT` + collapsed `{0,0,0,0}` selection:
        // Tier-4 center fallback positions temporarily, MUST NOT poison `last_caret_rect`, and
        // `ITfTextLayoutSink` must automatically advise onto `sub_host.context`.
        {
            let mut doc = sub_host.doc().borrow_mut();
            doc.caret_hr = TF_E_NOLAYOUT;
            doc.selection_caret = Some(RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            });
        }
        let _ = unsafe { key_sink.OnKeyDown(&sub_host.context, WPARAM(b'C' as usize), LPARAM(0)) };
        assert_eq!(sub_host.document_text(), "c");
        assert_eq!(
            sub_host.context_sink_count(),
            1,
            "ITfTextLayoutSink must be advised onto candidate_context even without OnSetFocus"
        );
        assert_eq!(
            svc_obj.last_caret_rect_for_test(),
            None,
            "Tier-4 center fallback must NEVER poison ui.last_caret_rect"
        );

        // 2. Renderer finishes layout at the bottom of the Electron window (`{380, 910, 408, 934}`),
        // while `GetSelection` remains collapsed/0-width `{0, 0, 0, 0}`. Firing `OnLayoutChange`
        // must resolve via active `ITfComposition::GetRange()` and cache the live bottom rect!
        {
            let mut doc = sub_host.doc().borrow_mut();
            doc.caret_hr = S_OK;
            doc.caret = RECT {
                left: 380,
                top: 910,
                right: 408,
                bottom: 934,
            };
        }
        unsafe {
            layout_sink
                .OnLayoutChange(
                    &sub_host.context,
                    TF_LC_CHANGE,
                    None::<&ITfContextView>,
                )
                .expect("OnLayoutChange");
        }
        pump_sta_messages();

        let expected_bottom = RectI {
            left: 380,
            top: 910,
            right: 408,
            bottom: 934,
        };
        assert_eq!(svc_obj.last_caret_rect_for_test(), Some(expected_bottom));

        // 3. Typing `'E'` (`"ce"`) with a 0-width vertical caret `{412, 910, 412, 934}` updates
        // `last_caret_rect` cleanly to `{412, 910, 413, 934}` instead of falling back to center.
        {
            let mut doc = sub_host.doc().borrow_mut();
            doc.caret = RECT {
                left: 412,
                top: 910,
                right: 412,
                bottom: 934,
            };
        }
        let _ = unsafe { key_sink.OnKeyDown(&sub_host.context, WPARAM(b'E' as usize), LPARAM(0)) };
        assert_eq!(sub_host.document_text(), "ce");
        let gen_id = svc_obj.current_generation();
        svc_obj.apply_worker_event_for_test(
            &sub_host.context,
            88,
            WorkerEvent::CandidatesReady {
                generation: gen_id,
                keys: "ce".into(),
                candidates: vec![Candidate::new("测", 2)],
                punct_style: PunctStyle::Full,
                total_count: 1,
            },
        );
        assert_eq!(
            svc_obj.last_caret_rect_for_test(),
            Some(RectI {
                left: 412,
                top: 910,
                right: 413,
                bottom: 934,
            })
        );

        // 4. Same-DocumentMgr DOM focus switches (`OnSetFocus`, `OnPushContext`, `OnPopContext`,
        // `OnSetThreadFocus`) and committing/hiding MUST clear `ui.last_caret_rect` while
        // preserving `ITfTextLayoutSink` on `sub_host.context` (`composition.active_context()`).
        unsafe {
            event_sink
                .OnSetFocus(&host.document_mgr, &host.document_mgr)
                .expect("same-doc OnSetFocus");
        }
        assert_eq!(
            svc_obj.last_caret_rect_for_test(),
            None,
            "OnSetFocus within same Electron ITfDocumentMgr must clear stale last_caret_rect"
        );
        assert_eq!(
            sub_host.context_sink_count(),
            1,
            "P2-FE1: same-doc OnSetFocus while composing must keep layout sink on active composition context"
        );
        assert_eq!(host.context_sink_count(), 0);

        // Re-populate `last_caret_rect` via layout update, then commit `'1'` -> `!show` clears it.
        unsafe {
            layout_sink
                .OnLayoutChange(
                    &sub_host.context,
                    TF_LC_CHANGE,
                    None::<&ITfContextView>,
                )
                .expect("OnLayoutChange after same-doc OnSetFocus");
        }
        pump_sta_messages();
        assert!(svc_obj.last_caret_rect_for_test().is_some());

        let _ = unsafe { key_sink.OnKeyDown(&sub_host.context, WPARAM(b'1' as usize), LPARAM(0)) };
        assert_eq!(sub_host.document_text(), "测");
        assert_eq!(
            svc_obj.last_caret_rect_for_test(),
            None,
            "hiding candidate UI after commit must clear last_caret_rect"
        );

        // Also verify `OnPushContext`, `OnPopContext`, and `OnSetThreadFocus` clear stale caret
        // AND keep `ITfTextLayoutSink` bound to `sub_host.context` while composing.
        let _ = unsafe { key_sink.OnKeyDown(&sub_host.context, WPARAM(b'C' as usize), LPARAM(0)) };
        assert!(svc_obj.last_caret_rect_for_test().is_some());
        unsafe {
            event_sink
                .OnPushContext(&host.context)
                .expect("OnPushContext");
        }
        assert_eq!(svc_obj.last_caret_rect_for_test(), None);
        assert_eq!(sub_host.context_sink_count(), 1);
        assert_eq!(host.context_sink_count(), 0);

        let _ = unsafe { key_sink.OnKeyDown(&sub_host.context, WPARAM(b'E' as usize), LPARAM(0)) };
        assert!(svc_obj.last_caret_rect_for_test().is_some());
        unsafe {
            event_sink
                .OnPopContext(&host.context)
                .expect("OnPopContext");
        }
        assert_eq!(svc_obj.last_caret_rect_for_test(), None);
        assert_eq!(sub_host.context_sink_count(), 1);
        assert_eq!(host.context_sink_count(), 0);

        let _ = unsafe { key_sink.OnKeyDown(&sub_host.context, WPARAM(b'A' as usize), LPARAM(0)) };
        assert!(svc_obj.last_caret_rect_for_test().is_some());
        unsafe {
            focus_sink.OnSetThreadFocus().expect("OnSetThreadFocus");
        }
        assert_eq!(svc_obj.last_caret_rect_for_test(), None);
        assert_eq!(sub_host.context_sink_count(), 1);
        assert_eq!(host.context_sink_count(), 0);

        unsafe { tip.Deactivate() }.expect("Deactivate");
        assert_eq!(
            sub_host.context_sink_count(),
            0,
            "Deactivate must unadvise ITfTextLayoutSink cleanly (zero COM ref-count cycle)"
        );
    }
    if before_refs == 0 {
        assert_eq!(dll_can_unload_now(), S_OK);
    } else {
        assert_eq!(llm_ime_win::module_ref_count(), before_refs);
    }
}
