#![cfg(unix)]

use std::fs;
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use llm_ime_backend::http::bind::bind_exclusive_loopback_range;
use llm_ime_backend::http::SettingsHub;
use llm_ime_backend::pipe::{
    bind_lim2_unix_listener, ensure_secure_socket_dir, peer_effective_uid, run_lim2_unix_listener,
    SessionCancelMap, MAX_UNIX_SOCKET_PATH_BYTES,
};
use llm_ime_be_core::test_support::ensure_linux_test_assets;
use llm_ime_be_core::{BackendCore, InferenceEngine, LinguisticAssets, MockInferenceEngine};
use llm_ime_proto::{
    decode_lim2_header, decode_lim2_payload, encode_lim2_frame, BackendSettings, ClientFrame,
    ClientMsg, ServerFrame, ServerResp, LIM2_PROTO_VERSION,
};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::UnixStream;

fn short_tmp_root(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    // Intentionally live under /tmp to verify ancestor symlinks (e.g. macOS /tmp -> /private/tmp)
    // are never rejected.
    PathBuf::from(format!(
        "/tmp/llm-ime-uds-{label}-{}-{nanos}",
        std::process::id()
    ))
}

struct DirCleanup(PathBuf);

impl Drop for DirCleanup {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn build_test_engine() -> MockInferenceEngine {
    let mut engine = MockInferenceEngine::new(2048, 32);
    for token in ["你", "好", "你好", "世", "界", "世界", "中", "文", "中文"] {
        engine.register_token_str(token);
    }
    let mut probs = vec![0.01_f32; engine.n_vocab()];
    if probs.len() >= 2 {
        probs[0] = 0.5;
        probs[1] = 0.4;
    }
    engine.set_next_probs(probs);
    engine
}

fn build_test_core(
    dir: &Path,
    engine: MockInferenceEngine,
) -> (Arc<BackendCore<MockInferenceEngine>>, Arc<SettingsHub>) {
    let assets_dir = ensure_linux_test_assets();
    let assets = Arc::new(LinguisticAssets::load(&assets_dir).expect("load test assets"));
    let settings = BackendSettings::default();
    let settings_path = dir.join("settings.json");
    let user_words_path = dir.join("user_words.json");
    let core = Arc::new(
        BackendCore::new(engine, assets, &settings, Some(user_words_path))
            .expect("create BackendCore"),
    );
    let hub = Arc::new(SettingsHub::new(settings_path, settings));
    (core, hub)
}

async fn send_client_frame<W: AsyncWrite + Unpin>(writer: &mut W, req_id: u64, msg: ClientMsg) {
    let frame = ClientFrame { req_id, msg };
    let bytes = encode_lim2_frame(&frame).expect("encode ClientFrame");
    writer.write_all(&bytes).await.expect("write ClientFrame");
    writer.flush().await.expect("flush ClientFrame");
}

async fn read_server_frame<R: AsyncRead + Unpin>(reader: &mut R) -> ServerFrame {
    let mut hdr = [0u8; 8];
    reader
        .read_exact(&mut hdr)
        .await
        .expect("read LIM2 header");
    let len = decode_lim2_header(hdr).expect("valid LIM2 header");
    let mut payload = vec![0u8; len];
    reader
        .read_exact(&mut payload)
        .await
        .expect("read LIM2 payload");
    decode_lim2_payload(&payload).expect("valid ServerFrame payload")
}

async fn read_response_for<R: AsyncRead + Unpin>(
    reader: &mut R,
    expected_req_id: u64,
) -> ServerFrame {
    loop {
        let frame = read_server_frame(reader).await;
        match frame {
            ServerFrame::Response { req_id, .. } if req_id == expected_req_id => return frame,
            ServerFrame::Push(_) => continue,
            other => {
                panic!("unexpected frame while waiting for req_id {expected_req_id}: {other:?}")
            }
        }
    }
}

#[tokio::test]
async fn unix_uds_flock_cloexec_leaf_lstat_peercred_and_http_time_wait_rebind() {
    let root = short_tmp_root("t3");
    let _cleanup = DirCleanup(root.clone());
    let sock_dir = root.join("rt");
    let sock_path = sock_dir.join("lim2.sock");
    let lock_path = sock_path.with_extension("lock");

    // Reject paths exceeding MAX_UNIX_SOCKET_PATH_BYTES.
    let too_long_name = format!("{}.sock", "a".repeat(MAX_UNIX_SOCKET_PATH_BYTES + 1));
    let too_long_path = sock_dir.join(too_long_name);
    let err = match bind_lim2_unix_listener(&too_long_path) {
        Ok(_) => panic!("expected >{MAX_UNIX_SOCKET_PATH_BYTES} byte socket path to be rejected"),
        Err(err) => err,
    };
    assert_eq!(err.kind(), io::ErrorKind::InvalidInput);

    // 1. Bind first instance, verify permissions, FD_CLOEXEC, and flock single-instance guard.
    let server1 = bind_lim2_unix_listener(&sock_path).expect("bind first unix listener");
    assert_eq!(server1.socket_path(), sock_path.as_path());

    let dir_mode = fs::symlink_metadata(&sock_dir)
        .expect("stat sock_dir")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(dir_mode, 0o700, "socket dir mode must be 0o700");

    let sock_mode = fs::symlink_metadata(&sock_path)
        .expect("stat sock_path")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(sock_mode, 0o600, "socket file mode must be 0o600");

    let fd_flags = unsafe { libc::fcntl(server1.lock_raw_fd(), libc::F_GETFD) };
    assert!(fd_flags >= 0, "fcntl(F_GETFD) must succeed");
    assert_ne!(
        fd_flags & libc::FD_CLOEXEC,
        0,
        "lock fd must have FD_CLOEXEC set"
    );

    // Second bind on same path must fail with WouldBlock WITHOUT removing active socket.
    let dup_err = match bind_lim2_unix_listener(&sock_path) {
        Ok(_) => panic!("second bind must fail while first holds flock"),
        Err(err) => err,
    };
    assert_eq!(dup_err.kind(), io::ErrorKind::WouldBlock);
    assert!(
        sock_path.exists(),
        "failed second bind must not unlink active listener socket"
    );

    // Start listener and verify peer_effective_uid + full LIM2 roundtrip.
    let (core, hub) = build_test_core(&root, build_test_engine());
    let cancel_map = Arc::new(SessionCancelMap::new());
    let listener_task = tokio::spawn(run_lim2_unix_listener(
        server1,
        Arc::clone(&core),
        Arc::clone(&hub),
        Arc::clone(&cancel_map),
    ));

    let client = UnixStream::connect(&sock_path)
        .await
        .expect("connect to active unix listener");
    let expected_uid = unsafe { libc::geteuid() };
    assert_eq!(
        peer_effective_uid(&client).expect("peer_effective_uid"),
        expected_uid
    );

    let (mut cr, mut cw) = client.into_split();

    // Ping -> Ack
    send_client_frame(&mut cw, 1, ClientMsg::Ping).await;
    match read_response_for(&mut cr, 1).await {
        ServerFrame::Response {
            result: Ok(ServerResp::Ack),
            ..
        } => {}
        other => panic!("expected Ack for Ping, got {other:?}"),
    }

    // Hello -> Welcome
    send_client_frame(
        &mut cw,
        2,
        ClientMsg::Hello {
            proto_ver: LIM2_PROTO_VERSION,
            session_id: "uds-test".to_owned(),
            warmup: true,
        },
    )
    .await;
    match read_response_for(&mut cr, 2).await {
        ServerFrame::Response {
            result:
                Ok(ServerResp::Welcome {
                    proto_ver,
                    session_id,
                    ..
                }),
            ..
        } => {
            assert_eq!(proto_ver, LIM2_PROTO_VERSION);
            assert_eq!(session_id, "uds-test");
        }
        other => panic!("expected Welcome for Hello, got {other:?}"),
    }

    // QueryCandidates -> Candidates
    send_client_frame(
        &mut cw,
        3,
        ClientMsg::QueryCandidates {
            session_id: "uds-test".to_owned(),
            generation: 1,
            raw_keys: "nihao".to_owned(),
            limit: 5,
        },
    )
    .await;
    match read_response_for(&mut cr, 3).await {
        ServerFrame::Response {
            result: Ok(ServerResp::Candidates { generation, .. }),
            ..
        } => {
            assert_eq!(generation, 1);
        }
        other => panic!("expected Candidates, got {other:?}"),
    }

    // CancelGeneration -> Ack
    send_client_frame(
        &mut cw,
        4,
        ClientMsg::CancelGeneration {
            session_id: "uds-test".to_owned(),
            up_to_generation: 2,
        },
    )
    .await;
    match read_response_for(&mut cr, 4).await {
        ServerFrame::Response {
            result: Ok(ServerResp::Ack),
            ..
        } => {}
        other => panic!("expected Ack for CancelGeneration, got {other:?}"),
    }

    // Commit -> Committed
    send_client_frame(
        &mut cw,
        5,
        ClientMsg::Commit {
            session_id: "uds-test".to_owned(),
            text: "你好".to_owned(),
            is_new: false,
            update: true,
            learn: false,
        },
    )
    .await;
    match read_response_for(&mut cr, 5).await {
        ServerFrame::Response {
            result: Ok(ServerResp::Committed { committed_text, .. }),
            ..
        } => {
            assert_eq!(committed_text.as_deref(), Some("你好"));
        }
        other => panic!("expected Committed, got {other:?}"),
    }

    drop(cr);
    drop(cw);

    // 2. Drop server1 (abort listener task so Drop runs), ensure .lock stays, and verify stale
    //    socket recovery after simulated crash.
    listener_task.abort();
    let _ = listener_task.await;
    assert!(
        !sock_path.exists(),
        "Drop should remove socket file when shutting down cleanly"
    );
    assert!(
        lock_path.exists(),
        "Drop must never unlink the sibling .lock file"
    );

    // Simulate a leftover stale socket file after SIGKILL where Drop did not run.
    fs::write(&sock_path, b"stale").expect("create stale socket placeholder");
    let server2 = bind_lim2_unix_listener(&sock_path).expect("rebind over stale socket");
    assert_eq!(
        fs::symlink_metadata(&sock_path)
            .expect("stat rebound sock")
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    drop(server2);

    // 3. Leaf directory symlink rejection and permissive mode tightening via fchmod.
    let target_dir = root.join("real_target");
    fs::create_dir_all(&target_dir).expect("create target_dir");
    let link_dir = root.join("sym_dir");
    symlink(&target_dir, &link_dir).expect("create symlink leaf dir");
    let sym_err = ensure_secure_socket_dir(&link_dir, expected_uid)
        .expect_err("symlink leaf dir must be rejected");
    assert_eq!(sym_err.kind(), io::ErrorKind::PermissionDenied);

    let loose_dir = root.join("loose_dir");
    fs::create_dir(&loose_dir).expect("create loose_dir");
    fs::set_permissions(&loose_dir, fs::Permissions::from_mode(0o755))
        .expect("set loose_dir 0o755");
    ensure_secure_socket_dir(&loose_dir, expected_uid).expect("tighten loose_dir");
    let tightened_mode = fs::symlink_metadata(&loose_dir)
        .expect("stat loose_dir")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(tightened_mode, 0o700, "loose dir must be fchmod'd to 0o700");

    // 4. Unix HTTP SO_REUSEADDR is enabled and a live listener still forces port rollover.
    let (listener1, _host1, p1) =
        bind_exclusive_loopback_range("127.0.0.1", 43100).expect("bind first http listener");
    let mut reuse: libc::c_int = 0;
    let mut len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
    let rc = unsafe {
        libc::getsockopt(
            listener1.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_REUSEADDR,
            (&mut reuse as *mut libc::c_int).cast::<libc::c_void>(),
            &mut len,
        )
    };
    assert_eq!(rc, 0, "getsockopt(SO_REUSEADDR) must succeed");
    assert_ne!(reuse, 0, "SO_REUSEADDR must be enabled on Unix");

    let (_listener2, _host2, p2) =
        bind_exclusive_loopback_range("127.0.0.1", p1).expect("bind second http listener");
    assert!(
        p2 > p1,
        "live listener on {p1} must not be hijacked; expected p2 > p1, got {p2}"
    );
}

#[tokio::test]
async fn unix_uds_multislot_focus_switch_isolates_and_preserves_context() {
    let root = short_tmp_root("mslot");
    let _cleanup = DirCleanup(root.clone());
    let sock_path = root.join("rt").join("lim2.sock");

    let server = bind_lim2_unix_listener(&sock_path).expect("bind multislot unix listener");
    let engine = build_test_engine().with_slots(4, 32);
    let (core, hub) = build_test_core(&root, engine);
    assert_eq!(core.context_slots(), 4);

    let cancel_map = Arc::new(SessionCancelMap::new());
    let listener_task = tokio::spawn(run_lim2_unix_listener(
        server,
        Arc::clone(&core),
        Arc::clone(&hub),
        Arc::clone(&cancel_map),
    ));

    let client = UnixStream::connect(&sock_path)
        .await
        .expect("connect to multislot unix listener");
    let (mut cr, mut cw) = client.into_split();

    // Window 1: mac-100-w1 -> Hello(warmup=true) + Commit
    send_client_frame(
        &mut cw,
        1,
        ClientMsg::Hello {
            proto_ver: LIM2_PROTO_VERSION,
            session_id: "mac-100-w1".to_owned(),
            warmup: true,
        },
    )
    .await;
    match read_response_for(&mut cr, 1).await {
        ServerFrame::Response {
            result: Ok(ServerResp::Welcome { session_id, .. }),
            ..
        } => assert_eq!(session_id, "mac-100-w1"),
        other => panic!("expected Welcome for mac-100-w1, got {other:?}"),
    }
    let slot_w1 = core
        .session_resident_slot("mac-100-w1")
        .expect("mac-100-w1 must occupy a resident slot");

    send_client_frame(
        &mut cw,
        2,
        ClientMsg::Commit {
            session_id: "mac-100-w1".to_owned(),
            text: "今天天气不错".to_owned(),
            is_new: true,
            update: true,
            learn: false,
        },
    )
    .await;
    match read_response_for(&mut cr, 2).await {
        ServerFrame::Response {
            result: Ok(ServerResp::Committed { .. }),
            ..
        } => {}
        other => panic!("expected Committed for mac-100-w1, got {other:?}"),
    }

    // Window 2: mac-200-w2 -> Hello(warmup=true) + Commit
    send_client_frame(
        &mut cw,
        3,
        ClientMsg::Hello {
            proto_ver: LIM2_PROTO_VERSION,
            session_id: "mac-200-w2".to_owned(),
            warmup: true,
        },
    )
    .await;
    match read_response_for(&mut cr, 3).await {
        ServerFrame::Response {
            result: Ok(ServerResp::Welcome { session_id, .. }),
            ..
        } => assert_eq!(session_id, "mac-200-w2"),
        other => panic!("expected Welcome for mac-200-w2, got {other:?}"),
    }
    let slot_w2 = core
        .session_resident_slot("mac-200-w2")
        .expect("mac-200-w2 must occupy a resident slot");
    assert_ne!(
        slot_w1, slot_w2,
        "distinct macOS windows must occupy distinct resident KV slots"
    );

    send_client_frame(
        &mut cw,
        4,
        ClientMsg::Commit {
            session_id: "mac-200-w2".to_owned(),
            text: "重构架构设计".to_owned(),
            is_new: true,
            update: true,
            learn: false,
        },
    )
    .await;
    match read_response_for(&mut cr, 4).await {
        ServerFrame::Response {
            result: Ok(ServerResp::Committed { .. }),
            ..
        } => {}
        other => panic!("expected Committed for mac-200-w2, got {other:?}"),
    }

    // Switch back to Window 1: BOTH windows remain resident in their original slots!
    send_client_frame(
        &mut cw,
        5,
        ClientMsg::Hello {
            proto_ver: LIM2_PROTO_VERSION,
            session_id: "mac-100-w1".to_owned(),
            warmup: true,
        },
    )
    .await;
    match read_response_for(&mut cr, 5).await {
        ServerFrame::Response {
            result: Ok(ServerResp::Welcome { session_id, .. }),
            ..
        } => assert_eq!(session_id, "mac-100-w1"),
        other => panic!("expected Welcome returning to mac-100-w1, got {other:?}"),
    }
    assert_eq!(core.session_resident_slot("mac-100-w1"), Some(slot_w1));
    assert_eq!(core.session_resident_slot("mac-200-w2"), Some(slot_w2));
    assert_eq!(core.active_slot(), slot_w1);
    assert_eq!(core.active_session_id(), "mac-100-w1");

    // Explicit ResetSession clears mac-200-w2 without disturbing mac-100-w1's resident slot.
    send_client_frame(
        &mut cw,
        6,
        ClientMsg::ResetSession {
            session_id: "mac-200-w2".to_owned(),
        },
    )
    .await;
    match read_response_for(&mut cr, 6).await {
        ServerFrame::Response {
            result: Ok(ServerResp::Ack),
            ..
        } => {}
        other => panic!("expected Ack for ResetSession, got {other:?}"),
    }
    assert_eq!(core.session_resident_slot("mac-100-w1"), Some(slot_w1));

    listener_task.abort();
}
