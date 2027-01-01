#![cfg(unix)]

use std::collections::HashMap;
use std::io::{Read, Write};
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use llm_ime_mac::{
    MacCommandQueue, MacWorkerCommand, UdsClientHandle, UdsWorkerEvent, WireGenMapper,
};
use llm_ime_proto::{
    ClientFrame, ClientMsg, FrontendSettings, LIM2_PROTO_VERSION, PunctStyle, ServerFrame,
    ServerPush, ServerResp, WireCandidate, decode_lim2_header, decode_lim2_payload,
    encode_lim2_frame,
};

fn unique_socket_path(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    std::env::temp_dir().join(format!("llm-ime-mac-{tag}-{}-{nanos}.sock", std::process::id()))
}

fn read_client_frame(stream: &mut impl Read) -> std::io::Result<ClientFrame> {
    let mut hdr = [0u8; 8];
    stream.read_exact(&mut hdr)?;
    let len = decode_lim2_header(hdr)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e.to_string()))?;
    let mut buf = vec![0u8; len];
    stream.read_exact(&mut buf)?;
    decode_lim2_payload(&buf)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e.to_string()))
}

fn write_server_frame(stream: &mut impl Write, frame: &ServerFrame) -> std::io::Result<()> {
    let bytes = encode_lim2_frame(frame)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e.to_string()))?;
    stream.write_all(&bytes)?;
    stream.flush()
}

#[derive(Debug, Clone)]
enum RecordedMsg {
    Hello { session_id: String, warmup: bool },
    Query { session_id: String, generation: u64, raw_keys: String },
    Cancel { session_id: String, up_to_generation: u64 },
    Commit { session_id: String, text: String },
    Ping,
}

#[test]
fn wire_gen_mapper_encodes_and_decodes_cleanly() {
    let mapper = WireGenMapper::new(1_700_000_000_000);
    let w = mapper.to_wire(42);
    assert_eq!(w, (1_700_000_000_000u64 << 20) + 42);
    assert_eq!(mapper.to_local(w), Some(42));
    assert_eq!(mapper.to_local(mapper.to_wire(0)), None);
    assert_eq!(mapper.to_local(123), None);
}

#[test]
fn uds_client_survives_frontend_restart_against_warm_server_watermark_and_cancels_previous_session()
{
    let sock_path = unique_socket_path("watermark");
    let _ = std::fs::remove_file(&sock_path);
    let listener = UnixListener::bind(&sock_path).expect("bind mock unix socket");

    let recorded: Arc<Mutex<Vec<RecordedMsg>>> = Arc::new(Mutex::new(Vec::new()));
    let watermarks: Arc<Mutex<HashMap<String, u64>>> = Arc::new(Mutex::new(HashMap::new()));
    let rec_srv = Arc::clone(&recorded);
    let wm_srv = Arc::clone(&watermarks);

    let server = thread::spawn(move || {
        let mut settings_epoch = 1u64;
        for conn in listener.incoming().take(2) {
            let mut stream = conn.expect("accept client");
            let mut conn_id = 0usize;
            {
                let rec = rec_srv.lock().unwrap();
                if rec.iter().any(|m| matches!(m, RecordedMsg::Commit { .. })) {
                    conn_id = 1;
                }
            }
            while let Ok(frame) = read_client_frame(&mut stream) {
                match frame.msg {
                    ClientMsg::Hello {
                        proto_ver,
                        session_id,
                        warmup,
                    } => {
                        assert_eq!(proto_ver, LIM2_PROTO_VERSION);
                        rec_srv.lock().unwrap().push(RecordedMsg::Hello {
                            session_id: session_id.clone(),
                            warmup,
                        });
                        let _ = write_server_frame(
                            &mut stream,
                            &ServerFrame::Response {
                                req_id: frame.req_id,
                                settings_epoch,
                                result: Ok(ServerResp::Welcome {
                                    proto_ver: LIM2_PROTO_VERSION,
                                    session_id,
                                    settings: FrontendSettings::default(),
                                }),
                            },
                        );
                    }
                    ClientMsg::CancelGeneration {
                        session_id,
                        up_to_generation,
                    } => {
                        {
                            let mut wm = wm_srv.lock().unwrap();
                            let entry = wm.entry(session_id.clone()).or_insert(0);
                            if up_to_generation > *entry {
                                *entry = up_to_generation;
                            }
                        }
                        rec_srv.lock().unwrap().push(RecordedMsg::Cancel {
                            session_id,
                            up_to_generation,
                        });
                        let _ = write_server_frame(
                            &mut stream,
                            &ServerFrame::Response {
                                req_id: frame.req_id,
                                settings_epoch,
                                result: Ok(ServerResp::Ack),
                            },
                        );
                    }
                    ClientMsg::QueryCandidates {
                        session_id,
                        generation,
                        raw_keys,
                        ..
                    } => {
                        rec_srv.lock().unwrap().push(RecordedMsg::Query {
                            session_id: session_id.clone(),
                            generation,
                            raw_keys: raw_keys.clone(),
                        });
                        let wm = *wm_srv.lock().unwrap().get(&session_id).unwrap_or(&0);
                        let resp = if wm >= generation {
                            ServerResp::Cancelled { generation }
                        } else {
                            // On first connection keep Safari query in flight briefly to test cross-session cancel
                            if conn_id == 0 && raw_keys == "hold" {
                                thread::sleep(Duration::from_millis(80));
                            }
                            ServerResp::Candidates {
                                generation,
                                total: 1,
                                items: vec![WireCandidate {
                                    word: format!("ok:{raw_keys}"),
                                    consumed_keys: raw_keys.len() as u16,
                                }],
                                punct_style: PunctStyle::Full,
                            }
                        };
                        let _ = write_server_frame(
                            &mut stream,
                            &ServerFrame::Response {
                                req_id: frame.req_id,
                                settings_epoch,
                                result: Ok(resp),
                            },
                        );
                        if raw_keys == "push" {
                            settings_epoch += 1;
                            let updated = FrontendSettings {
                                page_size: 7,
                                ..FrontendSettings::default()
                            };
                            let _ = write_server_frame(
                                &mut stream,
                                &ServerFrame::Push(ServerPush::SettingsChanged {
                                    settings_epoch,
                                    settings: updated,
                                }),
                            );
                        }
                    }
                    ClientMsg::Commit {
                        session_id, text, ..
                    } => {
                        rec_srv.lock().unwrap().push(RecordedMsg::Commit {
                            session_id,
                            text: text.clone(),
                        });
                        let _ = write_server_frame(
                            &mut stream,
                            &ServerFrame::Response {
                                req_id: frame.req_id,
                                settings_epoch,
                                result: Ok(ServerResp::Committed {
                                    committed_text: Some(text),
                                    punct_style: PunctStyle::Full,
                                }),
                            },
                        );
                    }
                    ClientMsg::Ping => {
                        rec_srv.lock().unwrap().push(RecordedMsg::Ping);
                        let _ = write_server_frame(
                            &mut stream,
                            &ServerFrame::Response {
                                req_id: frame.req_id,
                                settings_epoch,
                                result: Ok(ServerResp::Ack),
                            },
                        );
                    }
                    _ => {
                        let _ = write_server_frame(
                            &mut stream,
                            &ServerFrame::Response {
                                req_id: frame.req_id,
                                settings_epoch,
                                result: Ok(ServerResp::Ack),
                            },
                        );
                    }
                }
            }
        }
    });

    // Client 1: epoch_ms = 1_700_000_000_000, advances Safari watermark via cancel at local_gen = 5
    let (tx1, rx1) = mpsc::channel::<UdsWorkerEvent>();
    let mut c1 = UdsClientHandle::spawn_with_epoch_ms(sock_path.clone(), 1_700_000_000_000, move |ev| {
        let _ = tx1.send(ev);
    });
    c1.query_candidates("com.apple.Safari", 1, "nihao", 5);
    let mut got_c1_cand = false;
    for _ in 0..10 {
        match rx1.recv_timeout(Duration::from_secs(2)).expect("c1 event") {
            UdsWorkerEvent::Candidates {
                session_id,
                generation,
                items,
                ..
            } => {
                assert_eq!(session_id, "com.apple.Safari");
                assert_eq!(generation, 1);
                assert_eq!(items[0].word, "ok:nihao");
                got_c1_cand = true;
                break;
            }
            _ => continue,
        }
    }
    assert!(got_c1_cand);

    // Cancel up to local_gen = 5 on Safari to bump warm server watermark
    c1.cancel_generation("com.apple.Safari", 5);
    c1.ping();
    let mut got_ping = false;
    for _ in 0..10 {
        if let Ok(UdsWorkerEvent::PingOk) = rx1.recv_timeout(Duration::from_secs(2)) {
            got_ping = true;
            break;
        }
    }
    assert!(got_ping);

    // Trigger session switch while Safari query is in flight
    c1.query_candidates("com.apple.Safari", 6, "hold", 5);
    thread::sleep(Duration::from_millis(10));
    c1.query_candidates("com.apple.Terminal", 7, "push", 5);
    let mut got_term = false;
    let mut got_settings_push = false;
    for _ in 0..20 {
        match rx1.recv_timeout(Duration::from_secs(2)).expect("switch event") {
            UdsWorkerEvent::Candidates {
                session_id,
                generation,
                items,
                ..
            } if session_id == "com.apple.Terminal" => {
                assert_eq!(generation, 7);
                assert_eq!(items[0].word, "ok:push");
                got_term = true;
            }
            UdsWorkerEvent::SettingsUpdated { settings, .. } if settings.page_size == 7 => {
                got_settings_push = true;
            }
            _ => {}
        }
        if got_term && got_settings_push {
            break;
        }
    }
    assert!(got_term);
    assert!(got_settings_push);

    c1.commit("com.apple.Terminal", "你好", true, true, true);
    let mut got_commit = false;
    for _ in 0..10 {
        if let Ok(UdsWorkerEvent::Committed {
            committed_text, ..
        }) = rx1.recv_timeout(Duration::from_secs(2))
        {
            assert_eq!(committed_text.as_deref(), Some("你好"));
            got_commit = true;
            break;
        }
    }
    assert!(got_commit);
    c1.shutdown();
    drop(c1);

    // Client 2: simulate restart 50ms later with local_gen starting back at 1
    let old_safari_wm = *watermarks
        .lock()
        .unwrap()
        .get("com.apple.Safari")
        .expect("safari watermark");
    let (tx2, rx2) = mpsc::channel::<UdsWorkerEvent>();
    let mut c2 = UdsClientHandle::spawn_with_epoch_ms(sock_path.clone(), 1_700_000_000_050, move |ev| {
        let _ = tx2.send(ev);
    });
    c2.query_candidates("com.apple.Safari", 1, "reborn", 5);
    let mut got_c2 = false;
    for _ in 0..10 {
        match rx2.recv_timeout(Duration::from_secs(2)).expect("c2 event") {
            UdsWorkerEvent::Candidates {
                session_id,
                generation,
                items,
                ..
            } => {
                assert_eq!(session_id, "com.apple.Safari");
                assert_eq!(generation, 1);
                assert_eq!(items[0].word, "ok:reborn");
                got_c2 = true;
                break;
            }
            UdsWorkerEvent::Cancelled { .. } => {
                panic!("frontend restart collided with old server watermark!");
            }
            _ => continue,
        }
    }
    assert!(got_c2);
    c2.shutdown();
    server.join().expect("server thread");

    let msgs = recorded.lock().unwrap();
    // Verify second client's wire_gen > old watermark
    let reborn_wire_gen = msgs
        .iter()
        .find_map(|m| match m {
            RecordedMsg::Query {
                session_id,
                generation,
                raw_keys,
            } if session_id == "com.apple.Safari" && raw_keys == "reborn" => Some(*generation),
            _ => None,
        })
        .expect("reborn query recorded");
    assert!(reborn_wire_gen > old_safari_wm);

    // Verify cross-session switch sent CancelGeneration for Safari(prev_wire_gen) and Hello(warmup=true) for Terminal before Terminal Query
    let hold_gen = msgs
        .iter()
        .find_map(|m| match m {
            RecordedMsg::Query {
                session_id,
                generation,
                raw_keys,
            } if session_id == "com.apple.Safari" && raw_keys == "hold" => Some(*generation),
            _ => None,
        })
        .expect("hold query");
    let cancel_idx = msgs
        .iter()
        .position(|m| {
            matches!(m, RecordedMsg::Cancel { session_id, up_to_generation } if session_id == "com.apple.Safari" && *up_to_generation == hold_gen)
        })
        .expect("cross-session cancel recorded");
    let term_hello_idx = msgs
        .iter()
        .position(|m| {
            matches!(m, RecordedMsg::Hello { session_id, warmup } if session_id == "com.apple.Terminal" && *warmup)
        })
        .expect("terminal warmup hello recorded");
    let term_query_idx = msgs
        .iter()
        .position(|m| {
            matches!(m, RecordedMsg::Query { session_id, raw_keys, .. } if session_id == "com.apple.Terminal" && raw_keys == "push")
        })
        .expect("terminal query recorded");
    assert!(cancel_idx < term_query_idx);
    assert!(term_hello_idx < term_query_idx);

    assert!(msgs.iter().any(|m| {
        matches!(m, RecordedMsg::Commit { session_id, text } if session_id == "com.apple.Terminal" && text == "你好")
    }));

    let _ = std::fs::remove_file(&sock_path);
}

#[test]
fn command_queue_coalesces_only_adjacent_same_session_queries() {
    let q = MacCommandQueue::new();
    q.push(MacWorkerCommand::QueryCandidates {
        session_id: "mac-100-w1".into(),
        generation: 1,
        raw_keys: "n".into(),
        limit: 5,
    });
    q.push(MacWorkerCommand::QueryCandidates {
        session_id: "mac-100-w1".into(),
        generation: 2,
        raw_keys: "ni".into(),
        limit: 5,
    });
    // Barrier: Commit(w1) -> Hello(w2) -> Query(w2)
    q.push(MacWorkerCommand::Commit {
        session_id: "mac-100-w1".into(),
        text: "你".into(),
        is_new: true,
        update: true,
        learn: true,
    });
    q.push(MacWorkerCommand::Hello {
        session_id: "mac-200-w2".into(),
        warmup: false,
    });
    q.push(MacWorkerCommand::Hello {
        session_id: "mac-200-w2".into(),
        warmup: true,
    });
    q.push(MacWorkerCommand::QueryCandidates {
        session_id: "mac-200-w2".into(),
        generation: 3,
        raw_keys: "ha".into(),
        limit: 5,
    });

    match q.pop_timeout(Duration::from_millis(10)) {
        Some(MacWorkerCommand::QueryCandidates {
            session_id,
            generation,
            raw_keys,
            ..
        }) => {
            assert_eq!(session_id, "mac-100-w1");
            assert_eq!(generation, 2);
            assert_eq!(raw_keys, "ni");
        }
        other => panic!("expected coalesced Query(w1, gen=2), got {other:?}"),
    }
    assert!(matches!(
        q.pop_timeout(Duration::from_millis(10)),
        Some(MacWorkerCommand::Commit { session_id, .. }) if session_id == "mac-100-w1"
    ));
    assert!(matches!(
        q.pop_timeout(Duration::from_millis(10)),
        Some(MacWorkerCommand::Hello { session_id, warmup: true }) if session_id == "mac-200-w2"
    ));
    assert!(matches!(
        q.pop_timeout(Duration::from_millis(10)),
        Some(MacWorkerCommand::QueryCandidates { session_id, generation: 3, .. }) if session_id == "mac-200-w2"
    ));
    assert!(q.is_empty());
}

#[test]
fn uds_client_reconnect_preserves_desired_session_and_cancels_same_session_in_flight() {
    let sock_path = unique_socket_path("reconn-cancel");
    let _ = std::fs::remove_file(&sock_path);
    let listener = UnixListener::bind(&sock_path).expect("bind mock unix socket");

    let conn1_msgs: Arc<Mutex<Vec<RecordedMsg>>> = Arc::new(Mutex::new(Vec::new()));
    let conn2_msgs: Arc<Mutex<Vec<RecordedMsg>>> = Arc::new(Mutex::new(Vec::new()));
    let c1_srv = Arc::clone(&conn1_msgs);
    let c2_srv = Arc::clone(&conn2_msgs);

    let (drop_tx, drop_rx) = mpsc::channel::<()>();
    let server = thread::spawn(move || {
        // Connection 1
        let (mut stream1, _) = listener.accept().expect("accept conn1");
        let _ = stream1.set_read_timeout(Some(Duration::from_secs(2)));
        while let Ok(frame) = read_client_frame(&mut stream1) {
            match frame.msg {
                ClientMsg::Hello {
                    session_id, warmup, ..
                } => {
                    c1_srv.lock().unwrap().push(RecordedMsg::Hello {
                        session_id: session_id.clone(),
                        warmup,
                    });
                    let _ = write_server_frame(
                        &mut stream1,
                        &ServerFrame::Response {
                            req_id: frame.req_id,
                            settings_epoch: 1,
                            result: Ok(ServerResp::Welcome {
                                proto_ver: LIM2_PROTO_VERSION,
                                session_id: session_id.clone(),
                                settings: FrontendSettings::default(),
                            }),
                        },
                    );
                    if session_id == "mac-200-w2" {
                        let _ = drop_tx.send(());
                        break;
                    }
                }
                ClientMsg::QueryCandidates {
                    session_id,
                    generation,
                    raw_keys,
                    ..
                } => {
                    c1_srv.lock().unwrap().push(RecordedMsg::Query {
                        session_id: session_id.clone(),
                        generation,
                        raw_keys: raw_keys.clone(),
                    });
                    if raw_keys == "hold" {
                        // Do not reply yet so next same-session query triggers CancelGeneration.
                        continue;
                    }
                    let _ = write_server_frame(
                        &mut stream1,
                        &ServerFrame::Response {
                            req_id: frame.req_id,
                            settings_epoch: 1,
                            result: Ok(ServerResp::Candidates {
                                generation,
                                total: 1,
                                items: vec![WireCandidate {
                                    word: format!("ok:{raw_keys}"),
                                    consumed_keys: raw_keys.len() as u16,
                                }],
                                punct_style: PunctStyle::Full,
                            }),
                        },
                    );
                }
                ClientMsg::CancelGeneration {
                    session_id,
                    up_to_generation,
                } => {
                    c1_srv.lock().unwrap().push(RecordedMsg::Cancel {
                        session_id,
                        up_to_generation,
                    });
                    let _ = write_server_frame(
                        &mut stream1,
                        &ServerFrame::Response {
                            req_id: frame.req_id,
                            settings_epoch: 1,
                            result: Ok(ServerResp::Ack),
                        },
                    );
                }
                ClientMsg::Commit {
                    session_id, text, ..
                } => {
                    c1_srv.lock().unwrap().push(RecordedMsg::Commit {
                        session_id,
                        text: text.clone(),
                    });
                    let _ = write_server_frame(
                        &mut stream1,
                        &ServerFrame::Response {
                            req_id: frame.req_id,
                            settings_epoch: 1,
                            result: Ok(ServerResp::Committed {
                                committed_text: Some(text),
                                punct_style: PunctStyle::Full,
                            }),
                        },
                    );
                }
                _ => {}
            }
        }
        drop(stream1);

        // Connection 2: must immediately receive Hello("mac-200-w2", warmup=true)
        let (mut stream2, _) = listener.accept().expect("accept conn2");
        let _ = stream2.set_read_timeout(Some(Duration::from_secs(2)));
        if let Ok(ClientFrame {
            req_id,
            msg: ClientMsg::Hello {
                session_id, warmup, ..
            },
        }) = read_client_frame(&mut stream2)
        {
            c2_srv.lock().unwrap().push(RecordedMsg::Hello {
                session_id: session_id.clone(),
                warmup,
            });
            let _ = write_server_frame(
                &mut stream2,
                &ServerFrame::Response {
                    req_id,
                    settings_epoch: 1,
                    result: Ok(ServerResp::Welcome {
                        proto_ver: LIM2_PROTO_VERSION,
                        session_id,
                        settings: FrontendSettings::default(),
                    }),
                },
            );
        }
    });

    let (tx, rx) = mpsc::channel::<UdsWorkerEvent>();
    let mut client =
        UdsClientHandle::spawn_with_epoch_ms(sock_path.clone(), 1_700_000_001_000, move |ev| {
            let _ = tx.send(ev);
        });

    client.hello("mac-100-w1", true);
    client.query_candidates("mac-100-w1", 1, "hold", 5);
    thread::sleep(Duration::from_millis(20));
    client.query_candidates("mac-100-w1", 2, "nihao", 5);

    let mut got_gen2 = false;
    for _ in 0..10 {
        if let Ok(UdsWorkerEvent::Candidates {
            session_id,
            generation: 2,
            ..
        }) = rx.recv_timeout(Duration::from_secs(2))
        {
            assert_eq!(session_id, "mac-100-w1");
            got_gen2 = true;
            break;
        }
    }
    assert!(got_gen2, "expected Candidates for gen=2");

    client.commit("mac-100-w1", "你好", true, true, true);
    client.hello("mac-200-w2", true);
    drop_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("conn1 should switch to mac-200-w2 and close");

    let mut got_reconnected = false;
    for _ in 0..10 {
        if matches!(
            rx.recv_timeout(Duration::from_secs(2)),
            Ok(UdsWorkerEvent::Connected { ref session_id, .. }) if session_id == "mac-200-w2"
        ) {
            got_reconnected = true;
            break;
        }
    }
    assert!(
        got_reconnected,
        "reconnect must emit Connected for desired session mac-200-w2"
    );

    client.shutdown();
    server.join().expect("server thread");

    let c1 = conn1_msgs.lock().unwrap();
    let hold_wire = c1
        .iter()
        .find_map(|m| match m {
            RecordedMsg::Query {
                session_id,
                generation,
                raw_keys,
            } if session_id == "mac-100-w1" && raw_keys == "hold" => Some(*generation),
            _ => None,
        })
        .expect("hold query recorded");
    let cancel_idx = c1
        .iter()
        .position(|m| {
            matches!(
                m,
                RecordedMsg::Cancel { session_id, up_to_generation }
                    if session_id == "mac-100-w1" && *up_to_generation == hold_wire
            )
        })
        .expect("same-session CancelGeneration must preempt stale in-flight query");
    let q2_idx = c1
        .iter()
        .position(|m| {
            matches!(m, RecordedMsg::Query { session_id, raw_keys, .. } if session_id == "mac-100-w1" && raw_keys == "nihao")
        })
        .expect("gen=2 query recorded");
    assert!(cancel_idx < q2_idx);

    let c2 = conn2_msgs.lock().unwrap();
    assert!(matches!(
        c2.first(),
        Some(RecordedMsg::Hello { session_id, warmup: true }) if session_id == "mac-200-w2"
    ));

    let _ = std::fs::remove_file(&sock_path);
}
