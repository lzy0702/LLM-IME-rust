use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use llm_ime_backend::http::SettingsHub;
use llm_ime_backend::pipe::{serve_lim2_connection, ClientTrust, SessionCancelMap};
use llm_ime_be_core::test_support::ensure_linux_test_assets;
use llm_ime_be_core::{BackendCore, InferenceEngine, LinguisticAssets, MockInferenceEngine};
use llm_ime_proto::{
    decode_lim2_header, decode_lim2_payload, encode_lim2_frame, BackendSettings, ClientFrame,
    ClientMsg, FrontendSettingsPatch, PunctStyle, RpcErrorCode, ServerFrame, ServerPush,
    ServerResp, LIM2_PROTO_VERSION,
};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

fn temp_test_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "llm_ime_pipe_t10_{label}_{}_{nanos}",
        std::process::id()
    ));
    let _ = std::fs::create_dir_all(&dir);
    dir
}

struct DirCleanup(PathBuf);

impl Drop for DirCleanup {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn build_test_engine() -> MockInferenceEngine {
    let mut engine = MockInferenceEngine::new(2048, 32);
    for token in [
        "你", "好", "你好", "世", "界", "世界", "中", "文", "中文", "测", "试", "新", "词",
        "测试新词",
    ] {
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
    let user_words_path = dir.join("user-words.json");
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

async fn read_response_for<R: AsyncRead + Unpin>(reader: &mut R, expected_req_id: u64) -> ServerFrame {
    loop {
        let frame = read_server_frame(reader).await;
        match frame {
            ServerFrame::Response { req_id, .. } if req_id == expected_req_id => return frame,
            ServerFrame::Push(_) => continue,
            other => panic!("unexpected frame while waiting for req_id {expected_req_id}: {other:?}"),
        }
    }
}

#[tokio::test]
async fn lim2_pipe_acl_has_no_wd_enforces_low_il_permission_denied_coalesces_watch_pushes_and_cancels_on_eof() {
    let dir = temp_test_dir("main");
    let _cleanup = DirCleanup(dir.clone());
    let (core, hub) = build_test_core(&dir, build_test_engine());
    let cancel_map = Arc::new(SessionCancelMap::new());

    // -----------------------------------------------------------------------
    // 1. ClientTrust permission matrix + SettingsChanged push broadcast
    // -----------------------------------------------------------------------
    let (low_client, low_server) = tokio::io::duplex(64 * 1024);
    let (low_sr, low_sw) = tokio::io::split(low_server);
    let (mut low_cr, mut low_cw) = tokio::io::split(low_client);

    let low_task = tokio::spawn(serve_lim2_connection(
        low_sr,
        low_sw,
        ClientTrust::LowOrAppContainer,
        Arc::clone(&core),
        Arc::clone(&hub),
        Arc::clone(&cancel_map),
    ));

    let (med_client, med_server) = tokio::io::duplex(64 * 1024);
    let (med_sr, med_sw) = tokio::io::split(med_server);
    let (mut med_cr, mut med_cw) = tokio::io::split(med_client);

    let med_task = tokio::spawn(serve_lim2_connection(
        med_sr,
        med_sw,
        ClientTrust::MediumOrHigher,
        Arc::clone(&core),
        Arc::clone(&hub),
        Arc::clone(&cancel_map),
    ));

    // LowOrAppContainer allowed: Hello, GetSettings, Ping, QueryCandidates, CancelGeneration, Commit(learn=true)
    send_client_frame(
        &mut low_cw,
        1,
        ClientMsg::Hello {
            proto_ver: LIM2_PROTO_VERSION,
            session_id: "s-low".to_owned(),
            warmup: true,
        },
    )
    .await;
    match read_response_for(&mut low_cr, 1).await {
        ServerFrame::Response {
            result: Ok(ServerResp::Welcome { proto_ver, session_id, .. }),
            ..
        } => {
            assert_eq!(proto_ver, LIM2_PROTO_VERSION);
            assert_eq!(session_id, "s-low");
        }
        other => panic!("expected Welcome, got {other:?}"),
    }

    send_client_frame(&mut low_cw, 2, ClientMsg::GetSettings).await;
    assert!(matches!(
        read_response_for(&mut low_cr, 2).await,
        ServerFrame::Response { result: Ok(ServerResp::Settings(_)), .. }
    ));

    send_client_frame(&mut low_cw, 3, ClientMsg::Ping).await;
    assert!(matches!(
        read_response_for(&mut low_cr, 3).await,
        ServerFrame::Response { result: Ok(ServerResp::Ack), .. }
    ));

    send_client_frame(
        &mut low_cw,
        4,
        ClientMsg::QueryCandidates {
            session_id: "s-low".to_owned(),
            generation: 1,
            raw_keys: "nihao".to_owned(),
            limit: 9,
        },
    )
    .await;
    assert!(matches!(
        read_response_for(&mut low_cr, 4).await,
        ServerFrame::Response { result: Ok(ServerResp::Candidates { generation: 1, .. }), .. }
    ));

    send_client_frame(
        &mut low_cw,
        5,
        ClientMsg::CancelGeneration {
            session_id: "s-low".to_owned(),
            up_to_generation: 1,
        },
    )
    .await;
    assert!(matches!(
        read_response_for(&mut low_cr, 5).await,
        ServerFrame::Response { result: Ok(ServerResp::Ack), .. }
    ));

    send_client_frame(
        &mut low_cw,
        6,
        ClientMsg::Commit {
            session_id: "s-low".to_owned(),
            text: "测试新词".to_owned(),
            is_new: true,
            update: true,
            learn: true,
        },
    )
    .await;
    assert!(matches!(
        read_response_for(&mut low_cr, 6).await,
        ServerFrame::Response { result: Ok(ServerResp::Committed { .. }), .. }
    ));
    assert!(
        core.user_data()
            .words
            .iter()
            .any(|w| w.word == "测试新词"),
        "LowOrAppContainer Commit(learn=true) must record new word in UserLexicon"
    );

    // Record state before denied calls
    let epoch_before = hub.current_epoch();
    let punct_before = hub.snapshot().punct_style;
    let ctx_before = core.context_snapshot().context.len();

    // LowOrAppContainer denied: PatchSettings and ResetSession
    send_client_frame(
        &mut low_cw,
        7,
        ClientMsg::PatchSettings(FrontendSettingsPatch {
            punct_style: Some(PunctStyle::Half),
            ..FrontendSettingsPatch::default()
        }),
    )
    .await;
    match read_response_for(&mut low_cr, 7).await {
        ServerFrame::Response { result: Err(err), .. } => {
            assert_eq!(err.code, RpcErrorCode::PermissionDenied);
        }
        other => panic!("expected PermissionDenied for PatchSettings, got {other:?}"),
    }

    send_client_frame(
        &mut low_cw,
        8,
        ClientMsg::ResetSession {
            session_id: "s-low".to_owned(),
        },
    )
    .await;
    match read_response_for(&mut low_cr, 8).await {
        ServerFrame::Response { result: Err(err), .. } => {
            assert_eq!(err.code, RpcErrorCode::PermissionDenied);
        }
        other => panic!("expected PermissionDenied for ResetSession, got {other:?}"),
    }

    assert_eq!(hub.current_epoch(), epoch_before);
    assert_eq!(hub.snapshot().punct_style, punct_before);
    assert_eq!(core.context_snapshot().context.len(), ctx_before);

    // MediumOrHigher PatchSettings succeeds and pushes SettingsChanged to low client
    send_client_frame(
        &mut med_cw,
        10,
        ClientMsg::PatchSettings(FrontendSettingsPatch {
            punct_style: Some(PunctStyle::Half),
            ..FrontendSettingsPatch::default()
        }),
    )
    .await;
    match read_response_for(&mut med_cr, 10).await {
        ServerFrame::Response {
            settings_epoch,
            result: Ok(ServerResp::Settings(s)),
            ..
        } => {
            assert_eq!(settings_epoch, epoch_before + 1);
            assert_eq!(s.punct_style, PunctStyle::Half);
        }
        other => panic!("expected MediumOrHigher PatchSettings Ok, got {other:?}"),
    }

    match tokio::time::timeout(Duration::from_secs(2), read_server_frame(&mut low_cr))
        .await
        .expect("timed out waiting for SettingsChanged push on low client")
    {
        ServerFrame::Push(ServerPush::SettingsChanged {
            settings_epoch,
            settings,
        }) => {
            assert_eq!(settings_epoch, epoch_before + 1);
            assert_eq!(settings.punct_style, PunctStyle::Half);
        }
        other => panic!("expected SettingsChanged push, got {other:?}"),
    }

    drop(low_cw);
    drop(low_cr);
    drop(med_cw);
    drop(med_cr);
    let _ = tokio::time::timeout(Duration::from_secs(2), low_task).await;
    let _ = tokio::time::timeout(Duration::from_secs(2), med_task).await;

    // -----------------------------------------------------------------------
    // 2. watch push coalescing & backpressure (stalled 1024-byte client A)
    // -----------------------------------------------------------------------
    let base_epoch = hub.current_epoch();
    let (stall_client, stall_server) = tokio::io::duplex(1024);
    let (stall_sr, stall_sw) = tokio::io::split(stall_server);
    let (mut stall_cr, mut stall_cw) = tokio::io::split(stall_client);
    let stall_task = tokio::spawn(serve_lim2_connection(
        stall_sr,
        stall_sw,
        ClientTrust::LowOrAppContainer,
        Arc::clone(&core),
        Arc::clone(&hub),
        Arc::clone(&cancel_map),
    ));

    // Confirm stalled client has subscribed to SettingsHub before firing 200 updates.
    send_client_frame(&mut stall_cw, 99, ClientMsg::Ping).await;
    assert!(matches!(
        read_response_for(&mut stall_cr, 99).await,
        ServerFrame::Response { result: Ok(ServerResp::Ack), .. }
    ));

    let (fast_client, fast_server) = tokio::io::duplex(64 * 1024);
    let (fast_sr, fast_sw) = tokio::io::split(fast_server);
    let (mut fast_cr, mut fast_cw) = tokio::io::split(fast_client);
    let fast_task = tokio::spawn(serve_lim2_connection(
        fast_sr,
        fast_sw,
        ClientTrust::MediumOrHigher,
        Arc::clone(&core),
        Arc::clone(&hub),
        Arc::clone(&cancel_map),
    ));

    // Fire 200 settings changes while stall_client does NOT read at all
    let total_updates = 200u64;
    for i in 1..=total_updates {
        let style = if i % 2 == 0 {
            PunctStyle::Full
        } else {
            PunctStyle::Half
        };
        hub.apply_frontend_patch(&FrontendSettingsPatch {
            punct_style: Some(style),
            page_size: Some(((i % 9) + 1) as u8),
            ..FrontendSettingsPatch::default()
        })
        .expect("apply_frontend_patch");
    }
    let target_epoch = base_epoch + total_updates;
    assert_eq!(hub.current_epoch(), target_epoch);

    // Fast client B must complete QueryCandidates + Commit + latest push well under 500ms
    let fast_start = Instant::now();
    send_client_frame(
        &mut fast_cw,
        101,
        ClientMsg::QueryCandidates {
            session_id: "s-fast".to_owned(),
            generation: 1,
            raw_keys: "nihao".to_owned(),
            limit: 5,
        },
    )
    .await;
    let fast_resp = read_response_for(&mut fast_cr, 101).await;
    assert!(matches!(
        fast_resp,
        ServerFrame::Response { result: Ok(ServerResp::Candidates { .. }), .. }
    ));
    let fast_elapsed = fast_start.elapsed();
    assert!(
        fast_elapsed < Duration::from_millis(500),
        "fast client QueryCandidates blocked by stalled client: {fast_elapsed:?}"
    );

    let commit_start = Instant::now();
    send_client_frame(
        &mut fast_cw,
        102,
        ClientMsg::Commit {
            session_id: "s-fast".to_owned(),
            text: "你好".to_owned(),
            is_new: true,
            update: true,
            learn: false,
        },
    )
    .await;
    assert!(matches!(
        read_response_for(&mut fast_cr, 102).await,
        ServerFrame::Response { result: Ok(ServerResp::Committed { .. }), .. }
    ));
    let commit_elapsed = commit_start.elapsed();
    assert!(
        commit_elapsed < Duration::from_millis(500),
        "fast client Commit blocked by stalled client: {commit_elapsed:?}"
    );

    // Resume reading on stalled client A: must coalesce and reach target_epoch
    let mut last_epoch = 0u64;
    let mut frame_count = 0usize;
    let drain_deadline = Instant::now() + Duration::from_secs(2);
    while last_epoch < target_epoch && Instant::now() < drain_deadline {
        let frame = tokio::time::timeout(Duration::from_millis(500), read_server_frame(&mut stall_cr))
            .await
            .expect("stalled client should receive coalesced latest snapshot");
        if let ServerFrame::Push(ServerPush::SettingsChanged { settings_epoch, .. }) = frame {
            assert!(settings_epoch > last_epoch);
            last_epoch = settings_epoch;
            frame_count += 1;
        }
    }
    assert_eq!(last_epoch, target_epoch);
    assert!(
        frame_count < total_updates as usize,
        "expected watch coalescing, got {frame_count} frames for {total_updates} updates"
    );

    drop(stall_cw);
    drop(stall_cr);
    drop(fast_cw);
    drop(fast_cr);
    let _ = tokio::time::timeout(Duration::from_secs(2), stall_task).await;
    let _ = tokio::time::timeout(Duration::from_secs(2), fast_task).await;

    // -----------------------------------------------------------------------
    // 3. In-band CancelGeneration & EOF zero-poll cancellation
    // -----------------------------------------------------------------------
    let cancel_dir = temp_test_dir("cancel");
    let _cancel_cleanup = DirCleanup(cancel_dir.clone());
    let mut slow_engine = build_test_engine();
    let entered_chunk = Arc::new(AtomicBool::new(false));
    let release_chunk = Arc::new(AtomicBool::new(false));
    let chunk_calls = Arc::new(AtomicUsize::new(0));
    {
        let entered = Arc::clone(&entered_chunk);
        let release = Arc::clone(&release_chunk);
        let calls = Arc::clone(&chunk_calls);
        slow_engine.set_on_chunk(move |_, _| {
            calls.fetch_add(1, Ordering::SeqCst);
            entered.store(true, Ordering::Release);
            let deadline = Instant::now() + Duration::from_secs(3);
            while !release.load(Ordering::Acquire) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(1));
            }
        });
    }
    let (slow_core, slow_hub) = build_test_core(&cancel_dir, slow_engine);
    let slow_cancel_map = Arc::new(SessionCancelMap::new());

    // First commit some text so context has tokens, then trigger a query that hits eval_next
    let (c_client, c_server) = tokio::io::duplex(64 * 1024);
    let (c_sr, c_sw) = tokio::io::split(c_server);
    let (mut c_cr, mut c_cw) = tokio::io::split(c_client);
    let c_task = tokio::spawn(serve_lim2_connection(
        c_sr,
        c_sw,
        ClientTrust::LowOrAppContainer,
        Arc::clone(&slow_core),
        Arc::clone(&slow_hub),
        Arc::clone(&slow_cancel_map),
    ));

    // Seed session so complete_sentence runs eval_next during QueryCandidates
    slow_core.with_engine_for_test(|e, _, _, _| e.clear_on_chunk());
    slow_core.activate_session("s-cancel");
    let pre_kv_len = slow_core.with_engine_for_test(|e, _, _, _| e.kv_tokens().len());
    {
        let entered = Arc::clone(&entered_chunk);
        let release = Arc::clone(&release_chunk);
        let calls = Arc::clone(&chunk_calls);
        slow_core.with_engine_for_test(|e, _, _, _| {
            e.set_on_chunk(move |_, _| {
                calls.fetch_add(1, Ordering::SeqCst);
                entered.store(true, Ordering::Release);
                let deadline = Instant::now() + Duration::from_secs(3);
                while !release.load(Ordering::Acquire) && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(1));
                }
            });
        });
    }

    // Write gen 1 QueryCandidates (triggers slow on_chunk)
    send_client_frame(
        &mut c_cw,
        201,
        ClientMsg::QueryCandidates {
            session_id: "s-cancel".to_owned(),
            generation: 1,
            raw_keys: "nihao".to_owned(),
            limit: 9,
        },
    )
    .await;

    let wait_entered = Instant::now() + Duration::from_secs(2);
    while !entered_chunk.load(Ordering::Acquire) && Instant::now() < wait_entered {
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    let hit_chunk = entered_chunk.load(Ordering::Acquire);

    // Send in-band CancelGeneration(up_to=1) and gen 2 QueryCandidates while gen 1 is in-flight
    send_client_frame(
        &mut c_cw,
        202,
        ClientMsg::CancelGeneration {
            session_id: "s-cancel".to_owned(),
            up_to_generation: 1,
        },
    )
    .await;
    // Wait briefly so the server reader loop processes CancelGeneration before we release the chunk hook
    tokio::time::sleep(Duration::from_millis(20)).await;
    send_client_frame(
        &mut c_cw,
        203,
        ClientMsg::QueryCandidates {
            session_id: "s-cancel".to_owned(),
            generation: 2,
            raw_keys: "nihao".to_owned(),
            limit: 9,
        },
    )
    .await;
    release_chunk.store(true, Ordering::Release);

    let mut got_gen1_cancelled = false;
    let mut got_gen2_ok = false;
    let mut got_cancel_ack = false;
    let deadline = Instant::now() + Duration::from_secs(3);
    while (!got_gen1_cancelled || !got_gen2_ok || !got_cancel_ack) && Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_secs(1), read_server_frame(&mut c_cr))
            .await
            .expect("timed out waiting for cancel/gen2 responses")
        {
            ServerFrame::Response {
                req_id: 201,
                result: Ok(ServerResp::Cancelled { generation: 1 }),
                ..
            } => got_gen1_cancelled = true,
            ServerFrame::Response {
                req_id: 202,
                result: Ok(ServerResp::Ack),
                ..
            } => got_cancel_ack = true,
            ServerFrame::Response {
                req_id: 203,
                result: Ok(ServerResp::Candidates { generation: 2, .. }),
                ..
            } => got_gen2_ok = true,
            ServerFrame::Push(_) => {}
            other => panic!("unexpected frame in cancel test: {other:?}"),
        }
    }
    assert!(hit_chunk, "expected slow chunk hook to be entered during gen 1");
    assert!(got_cancel_ack, "expected Ack for CancelGeneration");
    assert!(got_gen1_cancelled, "expected Cancelled {{ generation: 1 }}");
    assert!(got_gen2_ok, "expected Candidates {{ generation: 2 }}");

    drop(c_cw);
    drop(c_cr);
    let _ = tokio::time::timeout(Duration::from_secs(2), c_task).await;

    // EOF cancellation test: drop client write end mid-decode and assert rollback
    entered_chunk.store(false, Ordering::Release);
    release_chunk.store(false, Ordering::Release);
    let (eof_client, eof_server) = tokio::io::duplex(64 * 1024);
    let (eof_sr, eof_sw) = tokio::io::split(eof_server);
    let (eof_cr, mut eof_cw) = tokio::io::split(eof_client);
    let eof_task = tokio::spawn(serve_lim2_connection(
        eof_sr,
        eof_sw,
        ClientTrust::LowOrAppContainer,
        Arc::clone(&slow_core),
        Arc::clone(&slow_hub),
        Arc::clone(&slow_cancel_map),
    ));

    send_client_frame(
        &mut eof_cw,
        301,
        ClientMsg::QueryCandidates {
            session_id: "s-cancel".to_owned(),
            generation: 10,
            raw_keys: "nihao".to_owned(),
            limit: 9,
        },
    )
    .await;
    let wait_eof = Instant::now() + Duration::from_secs(2);
    while !entered_chunk.load(Ordering::Acquire) && Instant::now() < wait_eof {
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    // Trigger EOF immediately by dropping client halves
    drop(eof_cw);
    drop(eof_cr);
    tokio::time::sleep(Duration::from_millis(20)).await;
    release_chunk.store(true, Ordering::Release);

    tokio::time::timeout(Duration::from_secs(2), eof_task)
        .await
        .expect("server task should exit promptly on EOF")
        .expect("server task join");
    let post_eof_kv_len = slow_core.with_engine_for_test(|e, _, _, _| e.kv_tokens().len());
    assert_eq!(
        post_eof_kv_len, pre_kv_len,
        "EOF must abort and roll back in-flight decode"
    );

    // -----------------------------------------------------------------------
    // 4. Pure LIM2 rejection: non-LIM2 magic (LIM1 / JSON) closes immediately
    // -----------------------------------------------------------------------
    for bad_bytes in [
        &b"LIM1\x00\x00\x00\x00"[..],
        &b"{\"op\":\"ping\"}\n"[..],
    ] {
        let (bad_client, bad_server) = tokio::io::duplex(1024);
        let (bad_sr, bad_sw) = tokio::io::split(bad_server);
        let (mut bad_cr, mut bad_cw) = tokio::io::split(bad_client);
        let bad_task = tokio::spawn(serve_lim2_connection(
            bad_sr,
            bad_sw,
            ClientTrust::MediumOrHigher,
            Arc::clone(&core),
            Arc::clone(&hub),
            Arc::clone(&cancel_map),
        ));
        bad_cw.write_all(bad_bytes).await.expect("write bad frame");
        let mut resp = Vec::new();
        bad_cr.read_to_end(&mut resp).await.expect("read eof");
        assert!(resp.is_empty(), "server must not send LIM1/JSON fallback response");
        let _ = tokio::time::timeout(Duration::from_secs(2), bad_task).await;
    }
}

#[tokio::test]
async fn deferred_trust_fn_runs_only_after_first_read_and_applies_to_first_message() {
    use llm_ime_backend::pipe::serve_lim2_connection_with_trust_fn;

    let dir = temp_test_dir("deferred_trust");
    let _cleanup = DirCleanup(dir.clone());
    let (core, hub) = build_test_core(&dir, build_test_engine());
    let cancel_map = Arc::new(SessionCancelMap::new());

    // Case 1: MediumOrHigher resolved after first read allows first-message PatchSettings
    let called_med = Arc::new(AtomicBool::new(false));
    let called_med_c = Arc::clone(&called_med);
    let (med_client, med_server) = tokio::io::duplex(16 * 1024);
    let (med_sr, med_sw) = tokio::io::split(med_server);
    let (mut med_cr, mut med_cw) = tokio::io::split(med_client);
    let med_task = tokio::spawn(serve_lim2_connection_with_trust_fn(
        med_sr,
        med_sw,
        move || {
            called_med_c.store(true, Ordering::Release);
            ClientTrust::MediumOrHigher
        },
        Arc::clone(&core),
        Arc::clone(&hub),
        Arc::clone(&cancel_map),
    ));

    // Give the server task a chance to park on read_exact(&mut hdr); trust_fn must NOT have run yet.
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(
        !called_med.load(Ordering::Acquire),
        "trust_fn must NOT be called before the first frame bytes arrive"
    );

    send_client_frame(
        &mut med_cw,
        1,
        ClientMsg::PatchSettings(FrontendSettingsPatch {
            punct_style: Some(PunctStyle::Half),
            ..FrontendSettingsPatch::default()
        }),
    )
    .await;
    match read_response_for(&mut med_cr, 1).await {
        ServerFrame::Response {
            result: Ok(ServerResp::Settings(s)),
            ..
        } => {
            assert_eq!(s.punct_style, PunctStyle::Half);
        }
        other => panic!("expected Ok(Settings) for deferred MediumOrHigher, got {other:?}"),
    }
    assert!(
        called_med.load(Ordering::Acquire),
        "trust_fn must have been called after first read"
    );
    drop(med_cw);
    drop(med_cr);
    let _ = tokio::time::timeout(Duration::from_secs(2), med_task).await;

    // Case 2: LowOrAppContainer resolved after first read rejects first-message PatchSettings
    let called_low = Arc::new(AtomicBool::new(false));
    let called_low_c = Arc::clone(&called_low);
    let (low_client, low_server) = tokio::io::duplex(16 * 1024);
    let (low_sr, low_sw) = tokio::io::split(low_server);
    let (mut low_cr, mut low_cw) = tokio::io::split(low_client);
    let low_task = tokio::spawn(serve_lim2_connection_with_trust_fn(
        low_sr,
        low_sw,
        move || {
            called_low_c.store(true, Ordering::Release);
            ClientTrust::LowOrAppContainer
        },
        Arc::clone(&core),
        Arc::clone(&hub),
        Arc::clone(&cancel_map),
    ));

    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(!called_low.load(Ordering::Acquire));

    send_client_frame(
        &mut low_cw,
        2,
        ClientMsg::PatchSettings(FrontendSettingsPatch {
            punct_style: Some(PunctStyle::Full),
            ..FrontendSettingsPatch::default()
        }),
    )
    .await;
    match read_response_for(&mut low_cr, 2).await {
        ServerFrame::Response {
            result: Err(err), ..
        } => assert_eq!(err.code, RpcErrorCode::PermissionDenied),
        other => panic!("expected PermissionDenied for deferred LowOrAppContainer, got {other:?}"),
    }
    assert!(called_low.load(Ordering::Acquire));
    drop(low_cw);
    drop(low_cr);
    let _ = tokio::time::timeout(Duration::from_secs(2), low_task).await;
}

#[cfg(windows)]
#[tokio::test]
async fn windows_lim2_acl_has_no_wd_exact_appcontainer_mask_and_rejects_second_instance() {
    use llm_ime_backend::pipe::{
        build_lim2_pipe_sddl, build_lim2_pipe_security_descriptor, create_lim2_pipe_server,
    };
    use windows_sys::Win32::Foundation::ERROR_ACCESS_DENIED;
    use windows_sys::Win32::Storage::FileSystem::{FILE_GENERIC_READ, FILE_GENERIC_WRITE};

    let sddl = build_lim2_pipe_sddl().expect("build_lim2_pipe_sddl");
    assert!(sddl.contains("S:(ML;;NW;;;LW)"), "missing LW SACL: {sddl}");
    assert!(!sddl.contains(";;;WD)"), "WD (Everyone) ACE is forbidden: {sddl}");
    let expected_mask = format!("0x{:x}", FILE_GENERIC_READ | FILE_GENERIC_WRITE);
    assert!(
        sddl.contains(&format!("(A;;{expected_mask};;;S-1-15-2-1)")),
        "S-1-15-2-1 ACE must have exact FILE_GENERIC_READ|FILE_GENERIC_WRITE ({expected_mask}): {sddl}"
    );
    assert!(sddl.contains("(A;;GA;;;SY)"), "missing SYSTEM GA ACE: {sddl}");
    let dacl_part = sddl.split("S:").next().unwrap_or(&sddl);
    let ace_count = dacl_part.matches("(A;;").count();
    assert_eq!(ace_count, 3, "DACL must contain exactly 3 ACEs: {sddl}");

    let _sd = build_lim2_pipe_security_descriptor().expect("build_lim2_pipe_security_descriptor");

    let pipe_name = format!(r"\\.\pipe\llm_ime_t10_test_{}", std::process::id());
    let first = create_lim2_pipe_server(&pipe_name, true).expect("first instance");
    let second_err = create_lim2_pipe_server(&pipe_name, true)
        .expect_err("second first_pipe_instance(true) must fail");
    assert_eq!(second_err.raw_os_error(), Some(ERROR_ACCESS_DENIED as i32));
    drop(first);
}

#[cfg(windows)]
#[tokio::test]
async fn windows_lim2_named_pipe_allows_medium_il_patch_settings_after_first_read() {
    use llm_ime_backend::pipe::{create_lim2_pipe_server, run_lim2_pipe_listener};
    use tokio::net::windows::named_pipe::ClientOptions;

    let dir = temp_test_dir("win_pipe_trust");
    let _cleanup = DirCleanup(dir.clone());
    let (core, hub) = build_test_core(&dir, build_test_engine());
    let cancel_map = Arc::new(SessionCancelMap::new());

    let pipe_name = format!(r"\\.\pipe\llm_ime_t10_trust_{}", std::process::id());
    let first = create_lim2_pipe_server(&pipe_name, true).expect("first pipe instance");
    let listener_task = tokio::spawn(run_lim2_pipe_listener(
        pipe_name.clone(),
        first,
        Arc::clone(&core),
        Arc::clone(&hub),
        Arc::clone(&cancel_map),
    ));

    let client = ClientOptions::new().open(&pipe_name).expect("open client pipe");
    let (mut cr, mut cw) = tokio::io::split(client);
    send_client_frame(
        &mut cw,
        1,
        ClientMsg::PatchSettings(FrontendSettingsPatch {
            punct_style: Some(PunctStyle::Half),
            ..FrontendSettingsPatch::default()
        }),
    )
    .await;
    match tokio::time::timeout(Duration::from_secs(2), read_response_for(&mut cr, 1))
        .await
        .expect("timed out waiting for named-pipe PatchSettings response")
    {
        ServerFrame::Response {
            result: Ok(ServerResp::Settings(s)),
            ..
        } => {
            assert_eq!(s.punct_style, PunctStyle::Half);
        }
        other => panic!("expected MediumOrHigher PatchSettings Ok after first read, got {other:?}"),
    }

    drop(cw);
    drop(cr);
    listener_task.abort();
}

#[tokio::test]
async fn empty_session_id_normalizes_to_default_in_welcome_and_cancel_map() {
    let dir = temp_test_dir("empty_sid");
    let _cleanup = DirCleanup(dir.clone());
    let (core, hub) = build_test_core(&dir, build_test_engine());
    let cancel_map = Arc::new(SessionCancelMap::new());

    // SessionCancelMap unifies "" and "default".
    cancel_map.advance_watermark("", 7);
    assert_eq!(
        cancel_map.watermark_for("default").load(Ordering::Acquire),
        7
    );
    cancel_map.advance_watermark("default", 9);
    assert_eq!(cancel_map.watermark_for("").load(Ordering::Acquire), 9);

    let (client, server) = tokio::io::duplex(64 * 1024);
    let (sr, sw) = tokio::io::split(server);
    let (mut cr, mut cw) = tokio::io::split(client);

    let server_task = tokio::spawn(serve_lim2_connection(
        sr,
        sw,
        ClientTrust::MediumOrHigher,
        Arc::clone(&core),
        Arc::clone(&hub),
        Arc::clone(&cancel_map),
    ));

    send_client_frame(
        &mut cw,
        1,
        ClientMsg::Hello {
            proto_ver: LIM2_PROTO_VERSION,
            session_id: String::new(),
            warmup: true,
        },
    )
    .await;
    match read_response_for(&mut cr, 1).await {
        ServerFrame::Response {
            result: Ok(ServerResp::Welcome { session_id, .. }),
            ..
        } => {
            assert_eq!(session_id, "default");
        }
        other => panic!("expected Welcome with session_id == 'default', got {other:?}"),
    }

    // Generation <= 9 on "default" (set via "" watermark) is pre-cancelled.
    send_client_frame(
        &mut cw,
        2,
        ClientMsg::QueryCandidates {
            session_id: "default".to_owned(),
            generation: 9,
            raw_keys: "nihao".to_owned(),
            limit: 9,
        },
    )
    .await;
    assert!(matches!(
        read_response_for(&mut cr, 2).await,
        ServerFrame::Response {
            result: Ok(ServerResp::Cancelled { generation: 9 }),
            ..
        }
    ));

    drop(cw);
    drop(cr);
    let _ = server_task.await;
}

#[tokio::test]
async fn pipelined_commit_precedes_query_and_cancel_map_caps_at_256_preserving_inflight() {
    let dir = temp_test_dir("commit_order_and_cap");
    let _cleanup = DirCleanup(dir.clone());
    let (core, hub) = build_test_core(&dir, build_test_engine());
    let cancel_map = Arc::new(SessionCancelMap::new());

    // 1. Hold an active `Arc<AtomicU64>` (simulating an in-flight `CancelToken`) on `tsf-inflight`,
    // then touch 300 distinct ephemeral `tsf-1000-{i:x}` sessions: map size must cap at 256 while
    // `tsf-inflight` (strong_count == 2) is NEVER evicted!
    let pinned_wm = cancel_map.watermark_for("tsf-inflight");
    assert_eq!(cancel_map.len(), 1);
    for i in 0..300_u32 {
        cancel_map.advance_watermark(&format!("tsf-1000-{i:04x}"), 1);
    }
    assert_eq!(cancel_map.len(), 256, "SessionCancelMap must cap at 256 entries");
    cancel_map.advance_watermark("tsf-inflight", 42);
    assert_eq!(
        pinned_wm.load(Ordering::Acquire),
        42,
        "in-flight session watermark (strong_count > 1) must not be evicted under churn"
    );
    drop(pinned_wm);

    // 2. Write pipelined `Commit("测试新词", learn=true)` + `QueryCandidates("ceshixinci")` back-to-back
    // into a single buffer flush before reading any responses: inline `Commit` must execute first
    // so `QueryCandidates` observes the newly committed word and responses arrive in req_id order!
    let (client, server) = tokio::io::duplex(64 * 1024);
    let (sr, sw) = tokio::io::split(server);
    let (mut cr, mut cw) = tokio::io::split(client);
    let server_task = tokio::spawn(serve_lim2_connection(
        sr,
        sw,
        ClientTrust::MediumOrHigher,
        Arc::clone(&core),
        Arc::clone(&hub),
        Arc::clone(&cancel_map),
    ));

    let mut pipelined = encode_lim2_frame(&ClientFrame {
        req_id: 10,
        msg: ClientMsg::Commit {
            session_id: "s-pipe".to_owned(),
            text: "测试新词".to_owned(),
            is_new: true,
            update: false,
            learn: true,
        },
    })
    .unwrap();
    pipelined.extend_from_slice(
        &encode_lim2_frame(&ClientFrame {
            req_id: 11,
            msg: ClientMsg::QueryCandidates {
                session_id: "s-pipe".to_owned(),
                generation: 1,
                raw_keys: "nihao".to_owned(),
                limit: 5,
            },
        })
        .unwrap(),
    );
    cw.write_all(&pipelined).await.expect("write pipelined frames");
    cw.flush().await.expect("flush pipelined frames");

    let first = read_response_for(&mut cr, 10).await;
    assert!(matches!(
        first,
        ServerFrame::Response {
            req_id: 10,
            result: Ok(ServerResp::Committed { .. }),
            ..
        }
    ));
    let second = read_response_for(&mut cr, 11).await;
    assert!(matches!(
        second,
        ServerFrame::Response {
            req_id: 11,
            result: Ok(ServerResp::Candidates { generation: 1, .. }),
            ..
        }
    ));

    drop(cw);
    drop(cr);
    let _ = server_task.await;
}

