use std::fs;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use llm_ime_be_core::test_support::ensure_linux_test_assets;
use llm_ime_be_core::{
    BackendCore, COMPLETE_SENTENCE_BUDGET, COMPLETE_SENTENCE_MAX_STEPS, CancelToken, CommitReq,
    DoubleRingBuffer, InferenceEngine, LinguisticAssets, MAX_INACTIVE_SESSIONS, MAX_KV_SNAPSHOTS,
    MAX_PERSIST_FAILURES, MockInferenceEngine, ModelMatch, PersistConfig, SESSION_TTL_MS,
    ZiIndAndKey, compute_retained_user_tokens,
};
use llm_ime_proto::BackendSettings;

fn load_assets() -> Arc<LinguisticAssets> {
    let dir = ensure_linux_test_assets();
    Arc::new(LinguisticAssets::load(&dir).expect("load linguistic assets"))
}

fn build_mock_engine(n_ctx: u32, n_batch: u32) -> MockInferenceEngine {
    let mut engine = MockInferenceEngine::new(n_ctx, n_batch);
    // Register common ASCII and Chinese tokens so tokenize/detokenize produce realistic tokens.
    for ch in [
        '你', '好', '世', '界', '中', '文', '测', '试', '我', '是', '在', '不', '的', '了', '啊',
        '呀', '呢', '吗', '吧', '和', '词', '库', '非', '常', '错', '失', '败', '恢', '复',
    ] {
        engine.register_token_str(&ch.to_string());
    }
    for word in ["你好", "世界", "中文", "测试", "我们", "不在", "不再", "非常", "不错"] {
        engine.register_token_str(word);
    }
    for b in b'a'..=b'z' {
        engine.register_token_bytes(vec![b]);
    }
    for b in b'0'..=b'9' {
        engine.register_token_bytes(vec![b]);
    }
    engine.register_token_str(" ");
    engine.register_token_str("\n");
    engine
}

fn unique_temp_path(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    std::env::temp_dir().join(format!(
        "llm_ime_be_core_{tag}_{}_{nanos}.json",
        std::process::id()
    ))
}

fn make_cancel_token() -> (CancelToken, Arc<AtomicU64>, Arc<AtomicBool>) {
    let watermark = Arc::new(AtomicU64::new(0));
    let disconnected = Arc::new(AtomicBool::new(false));
    let token = CancelToken::new(Arc::clone(&watermark), 1, Arc::clone(&disconnected));
    (token, watermark, disconnected)
}

#[test]
fn complete_sentence_raii_rollback_cancel_isolation_and_hysteresis_degenerate_trim() {
    assert_eq!(COMPLETE_SENTENCE_MAX_STEPS, 6);
    assert_eq!(COMPLETE_SENTENCE_BUDGET, Duration::from_millis(100));

    let assets = load_assets();
    let settings = BackendSettings::default();

    // ------------------------------------------------------------------
    // 1. complete_sentence: max 6 steps, RAII rollback on normal return,
    //    cancel at step 3, and eval_next failure.
    // ------------------------------------------------------------------
    let mut engine = build_mock_engine(4096, 512);
    let ni_tok = engine.register_token_str("你");
    let hao_tok = engine.register_token_str("好");
    // Give "好" dominant probability so filter_by_pinyin picks it on every step.
    let mut probs = vec![0.0001_f32; engine.n_vocab()];
    probs[hao_tok as usize] = 0.99_f32;
    engine.set_next_probs(probs);

    let core = BackendCore::new(engine, Arc::clone(&assets), &settings, None)
        .expect("create BackendCore");

    // Seed with a token and 10 remaining syllables of "hao" (> 6 steps).
    let seed = ModelMatch {
        token: ni_tok,
        text: "你".to_string(),
        pinyin: vec!["ni".to_string()],
        prob: 0.9,
    };
    let rest: Vec<Vec<ZiIndAndKey>> = (0..10)
        .map(|_| {
            vec![ZiIndAndKey {
                ind: "hao".to_string(),
                key: "hao".to_string(),
                jianpin: false,
                fuzzy: false,
                corrected: false,
            }]
        })
        .collect();

    let (pos_before, prior_before) =
        core.with_engine_for_test(|e, lr, _, _| (e.n_past(), lr.clone()));
    let eval_calls = Arc::new(AtomicUsize::new(0));
    let eval_calls_hook = Arc::clone(&eval_calls);
    core.with_engine_for_test(|e, _, _, _| {
        e.set_on_chunk(move |_idx, _chunk| {
            eval_calls_hook.fetch_add(1, Ordering::SeqCst);
        });
    });

    // Normal completion: capped at COMPLETE_SENTENCE_MAX_STEPS (6).
    let comp_res = core.complete_sentence_for_test(&seed, &rest, None);
    let comp = comp_res
        .expect("should not cancel")
        .expect("should produce completion");
    assert_eq!(eval_calls.load(Ordering::SeqCst), COMPLETE_SENTENCE_MAX_STEPS);
    assert_eq!(comp.pinyin.len(), 1 + COMPLETE_SENTENCE_MAX_STEPS);

    let (pos_after, prior_after) =
        core.with_engine_for_test(|e, lr, _, _| (e.n_past(), lr.clone()));
    assert_eq!(pos_after, pos_before, "RAII guard must rewind n_past");
    assert_eq!(prior_after, prior_before, "RAII guard must restore last_result");

    // Cancel on step 3: query_candidates_wire returns Ok(None) and RAII rolls back.
    let (cancel_tok, watermark, _disc) = make_cancel_token();
    let cancel_calls = Arc::new(AtomicUsize::new(0));
    let cancel_calls_hook = Arc::clone(&cancel_calls);
    let watermark_hook = Arc::clone(&watermark);
    core.with_engine_for_test(|e, _, _, _| {
        e.set_on_chunk(move |_idx, _chunk| {
            let n = cancel_calls_hook.fetch_add(1, Ordering::SeqCst) + 1;
            if n == 3 {
                watermark_hook.store(1, Ordering::Release);
            }
        });
    });

    let cancelled_comp = core.complete_sentence_for_test(&seed, &rest, Some(&cancel_tok));
    assert!(cancelled_comp.is_none(), "expected cancellation on step 3");
    assert_eq!(cancel_calls.load(Ordering::SeqCst), 3);

    let (pos_after_cancel, prior_after_cancel) =
        core.with_engine_for_test(|e, lr, _, _| (e.n_past(), lr.clone()));
    assert_eq!(pos_after_cancel, pos_before);
    assert_eq!(prior_after_cancel, prior_before);

    // Also verify query_candidates_wire returns Ok(None) when CancelToken is tripped
    // during complete_sentence (input longer than any single model token).
    core.with_engine_for_test(|e, _, _, _| e.clear_on_chunk());
    let wire_cancelled = core
        .query_candidates_wire("default", "nihaohaohao", 9, Some(&cancel_tok))
        .expect("wire query should not error");
    assert!(wire_cancelled.is_none(), "tripped cancel token must return Ok(None)");

    // Injected eval_next failure: RAII guard still restores n_past & last_result.
    core.with_engine_for_test(|e, _, _, _| e.set_fail_eval_next(true));
    let fail_comp = core.complete_sentence_for_test(&seed, &rest, None);
    assert!(
        matches!(fail_comp, Some(None)),
        "eval_next failure without cancel must return Ok(None) completion"
    );
    let (pos_after_fail, prior_after_fail) =
        core.with_engine_for_test(|e, lr, _, _| (e.n_past(), lr.clone()));
    assert_eq!(pos_after_fail, pos_before);
    assert_eq!(prior_after_fail, prior_before);
    core.with_engine_for_test(|e, _, _, _| e.set_fail_eval_next(false));

    // ------------------------------------------------------------------
    // 2. CancelToken isolation: commit, candidates_full (HTTP),
    //    trim_context_if_needed, activate_session/replay_session ignore
    //    a tripped CancelToken.
    // ------------------------------------------------------------------
    assert!(cancel_tok.is_cancelled());
    let commit_out = core.commit(CommitReq {
        session_id: "default".to_string(),
        text: "你好世界".to_string(),
        is_new: true,
        update: false,
        learn: false,
    });
    assert_eq!(commit_out.committed_text.as_deref(), Some("你好世界"));
    let http_cands = core.candidates_full("default", "nihao");
    assert!(!http_cands.is_empty(), "HTTP candidates_full must ignore cancel");

    // ------------------------------------------------------------------
    // 3. Multi-session switching: max 32 inactive + 15 min TTL,
    //    max 4 KV snapshots, immediate Vec<u8> clear on load_seq_state,
    //    and corrupt snapshot fallback to replay_session.
    // ------------------------------------------------------------------
    let sw_b = core.activate_session("sess-b");
    assert!(sw_b.created && sw_b.activated && !sw_b.from_snapshot);
    core.commit(CommitReq {
        session_id: "sess-b".to_string(),
        text: "中文测试".to_string(),
        is_new: true,
        update: false,
        learn: false,
    });
    // Switch away -> "sess-b" gets a cached KV snapshot.
    let sw_def = core.activate_session("default");
    assert!(sw_def.from_snapshot);
    assert_eq!(core.session_kv_len("default"), Some(0));
    assert_eq!(core.session_has_kv("default"), Some(false));
    assert_eq!(core.session_has_kv("sess-b"), Some(true));
    assert!(core.session_kv_len("sess-b").unwrap_or(0) > 0);

    // Switch back to "sess-b": loads from snapshot and immediately clears cached Vec<u8>.
    let sw_b_back = core.activate_session("sess-b");
    assert!(sw_b_back.from_snapshot);
    assert_eq!(core.session_has_kv("sess-b"), Some(false));
    assert_eq!(core.session_kv_len("sess-b"), Some(0));

    // Corrupt snapshot bytes: must clear memory and fall back to replay_session.
    core.activate_session("default");
    core.corrupt_session_kv_for_test("sess-b", vec![0xDE, 0xAD, 0xBE, 0xEF]);
    let sw_corrupt = core.activate_session("sess-b");
    assert!(!sw_corrupt.from_snapshot, "corrupt snapshot must fall back to replay");
    assert_eq!(core.session_has_kv("sess-b"), Some(false));
    assert_eq!(core.session_kv_len("sess-b"), Some(0));
    core.with_engine_for_test(|e, _, tail, _| {
        assert_eq!(tail, "中文测试", "replay_session must preserve committed tail");
        assert!(e.n_past() > 0, "replay_session must rebuild KV");
    });

    // Cap KV snapshots at 4.
    for i in 0..8 {
        core.activate_session(&format!("snap-{i}"));
    }
    let snapshot_total = (0..8)
        .filter(|i| core.session_has_kv(&format!("snap-{i}")) == Some(true))
        .count();
    assert!(
        snapshot_total <= MAX_KV_SNAPSHOTS,
        "snapshot count {snapshot_total} exceeded {MAX_KV_SNAPSHOTS}"
    );

    // TTL expiry (15 min) + max 32 inactive sessions.
    for i in 0..40 {
        core.activate_session(&format!("many-{i}"));
    }
    assert!(
        core.session_count() <= MAX_INACTIVE_SESSIONS + 1,
        "active + inactive sessions must not exceed {}",
        MAX_INACTIVE_SESSIONS + 1
    );
    core.expire_session_for_test("many-30", SESSION_TTL_MS + 1000);
    core.activate_session("ttl-trigger");
    assert_eq!(core.session_has_kv("many-30"), None, "expired session must be evicted");

    // ------------------------------------------------------------------
    // 4. compute_retained_user_tokens: normal 25% hysteresis + degenerate window,
    //    and update=true rollback on eval_next failure.
    // ------------------------------------------------------------------
    let max_count_4096 = 4096usize - 64;
    let trigger_4096 = (max_count_4096 as f64 * 0.9) as usize;
    let hyst_4096 = 128usize.max(max_count_4096 / 5);
    let safe_ceiling_4096 = trigger_4096 - hyst_4096;

    let keep_normal = compute_retained_user_tokens(120, 4096);
    let expected_normal = (max_count_4096 / 4)
        .max(120 + 512)
        .min(safe_ceiling_4096)
        - 120;
    assert_eq!(keep_normal, expected_normal);
    assert!(
        120 + keep_normal <= safe_ceiling_4096,
        "post-trim context must stay below hysteresis ceiling"
    );
    assert!(
        120 + keep_normal < trigger_4096,
        "next commit must not immediately re-trigger trim"
    );

    // Degenerate window: prompt_len > safe_ceiling returns room / 2 and never truncates prompt.
    let degen_prompt = 3900;
    let keep_degen = compute_retained_user_tokens(degen_prompt, 4096);
    assert_eq!(keep_degen, (max_count_4096 - degen_prompt) / 2);

    // update = true commit failure rolls back last_context.
    let ok_upd = core.commit(CommitReq {
        session_id: "ttl-trigger".to_string(),
        text: "你好".to_string(),
        is_new: false,
        update: true,
        learn: false,
    });
    assert_eq!(ok_upd.committed_text.as_deref(), Some("你好"));
    let ctx_before_fail = core.with_engine_for_test(|_, _, _, last_ctx| last_ctx.to_string());
    assert_eq!(ctx_before_fail, "你好");

    core.with_engine_for_test(|e, _, _, _| e.set_fail_eval_next(true));
    let fail_upd = core.commit(CommitReq {
        session_id: "ttl-trigger".to_string(),
        text: "你好世界".to_string(),
        is_new: false,
        update: true,
        learn: false,
    });
    assert!(fail_upd.committed_text.is_none());
    let ctx_after_fail = core.with_engine_for_test(|_, _, _, last_ctx| last_ctx.to_string());
    assert_eq!(
        ctx_after_fail, ctx_before_fail,
        "failed update=true commit must roll back last_context"
    );
    core.with_engine_for_test(|e, _, _, _| e.set_fail_eval_next(false));

    // DoubleRingBuffer smoke check.
    let mut ring: DoubleRingBuffer<3> = DoubleRingBuffer::new();
    for v in [1.0, 2.0, 3.0, 4.0] {
        ring.push(v);
    }
    assert_eq!(ring.to_vec(), vec![2.0, 3.0, 4.0]);

    // ------------------------------------------------------------------
    // 5. Oversized single commit pre-truncates cleanly on UTF-8 boundary.
    // ------------------------------------------------------------------
    let small_engine = build_mock_engine(128, 64);
    let small_core = BackendCore::new(small_engine, Arc::clone(&assets), &settings, None)
        .expect("create small BackendCore");
    let big_text = "你好世界".repeat(120);
    let big_commit = small_core.commit(CommitReq {
        session_id: "default".to_string(),
        text: big_text,
        is_new: true,
        update: false,
        learn: false,
    });
    assert!(
        big_commit.committed_text.is_some(),
        "oversized commit should pre-truncate and succeed"
    );
    small_core.with_engine_for_test(|_, _, tail, _| {
        assert!(!tail.contains('\u{FFFD}'), "tail must stay UTF-8 aligned");
    });
}

#[test]
fn persist_lock_order_persist_write_before_core_and_backoff_rearm() {
    let assets = load_assets();
    let settings = BackendSettings::default();
    let path = unique_temp_path("persist_test");
    let _ = fs::remove_file(&path);

    let engine = build_mock_engine(4096, 512);
    let core = BackendCore::new(engine, Arc::clone(&assets), &settings, Some(path.clone()))
        .expect("create BackendCore with persistence");

    // ------------------------------------------------------------------
    // 1. Lock ordering: while disk write hook holds persist_write_mu,
    //    commit & query_candidates_wire still run without blocking (< 5ms),
    //    and flush_user_words_bounded(30ms) returns false without deadlock.
    // ------------------------------------------------------------------
    let gate = Arc::new((Mutex::new((false, false)), Condvar::new()));
    let gate_hook = Arc::clone(&gate);
    core.set_persist_write_hook(Some(Arc::new(move || {
        let (mu, cv) = &*gate_hook;
        let mut st = mu.lock().unwrap_or_else(|e| e.into_inner());
        st.0 = true; // entered hook while holding persist_write_mu
        cv.notify_all();
        let (guard, _) = cv
            .wait_timeout_while(st, Duration::from_secs(5), |s| !s.1)
            .unwrap_or_else(|e| e.into_inner());
        drop(guard);
    })));

    // Trigger a learnable commit so the background writer enters the hook.
    let learn_out = core.commit(CommitReq {
        session_id: "default".to_string(),
        text: "测试词库".to_string(),
        is_new: true,
        update: false,
        learn: true,
    });
    assert_eq!(learn_out.committed_text.as_deref(), Some("测试词库"));

    // Wait until the background thread is inside the write hook.
    {
        let (mu, cv) = &*gate;
        let st = mu.lock().unwrap_or_else(|e| e.into_inner());
        let (st, wait_res) = cv
            .wait_timeout_while(st, Duration::from_secs(3), |s| !s.0)
            .unwrap_or_else(|e| e.into_inner());
        assert!(!wait_res.timed_out() && st.0, "writer must enter hook");
    }

    // Main thread commit & query_candidates_wire MUST NOT block on persist_write_mu.
    let t_commit = Instant::now();
    let concurrent_commit = core.commit(CommitReq {
        session_id: "default".to_string(),
        text: "非常不错".to_string(),
        is_new: true,
        update: false,
        learn: true,
    });
    let commit_elapsed = t_commit.elapsed();
    assert_eq!(concurrent_commit.committed_text.as_deref(), Some("非常不错"));
    assert!(
        commit_elapsed < Duration::from_millis(5),
        "commit blocked for {commit_elapsed:?} while persist_write_mu was held"
    );

    let t_query = Instant::now();
    let concurrent_query = core
        .query_candidates_wire("default", "nihao", 9, None)
        .expect("query succeeds");
    let query_elapsed = t_query.elapsed();
    assert!(concurrent_query.is_some());
    assert!(
        query_elapsed < Duration::from_millis(5),
        "query_candidates_wire blocked for {query_elapsed:?} while persist_write_mu was held"
    );

    // Bounded flush times out cleanly without deadlocking.
    let flushed = core.flush_user_words_bounded(Duration::from_millis(30));
    assert!(
        !flushed,
        "flush_user_words_bounded must return false when persist_write_mu is blocked"
    );

    // Release the hook and clear it.
    {
        let (mu, cv) = &*gate;
        let mut st = mu.lock().unwrap_or_else(|e| e.into_inner());
        st.1 = true;
        cv.notify_all();
    }
    core.set_persist_write_hook(None);
    assert!(
        core.flush_user_words_bounded(Duration::from_secs(2)),
        "flush should succeed after hook releases"
    );

    // ------------------------------------------------------------------
    // 2. After 8 consecutive write failures, writer pauses; learning a
    //    new word clears failure count and re-arms flush; Drop flushes.
    // ------------------------------------------------------------------
    core.set_persist_config(PersistConfig {
        max_failures: MAX_PERSIST_FAILURES,
        backoff_base: Some(Duration::from_millis(1)),
        idle_poll: Duration::from_millis(50),
    });

    let fail_writes = Arc::new(AtomicBool::new(true));
    let attempts = Arc::new(AtomicU32::new(0));
    let fail_writes_fn = Arc::clone(&fail_writes);
    let attempts_fn = Arc::clone(&attempts);
    let real_path = path.clone();
    core.set_persist_writer_fn(Some(Arc::new(move |p, data| {
        attempts_fn.fetch_add(1, Ordering::SeqCst);
        if fail_writes_fn.load(Ordering::Acquire) {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "injected"));
        }
        assert_eq!(p, real_path.as_path());
        fs::write(p, data)
    })));

    core.commit(CommitReq {
        session_id: "default".to_string(),
        text: "失败测试".to_string(),
        is_new: true,
        update: false,
        learn: true,
    });

    let deadline = Instant::now() + Duration::from_secs(5);
    while core.persist_failures() < MAX_PERSIST_FAILURES && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        core.persist_failures(),
        MAX_PERSIST_FAILURES,
        "writer must stop after {MAX_PERSIST_FAILURES} consecutive failures"
    );
    let paused_attempts = attempts.load(Ordering::SeqCst);
    assert!(paused_attempts >= MAX_PERSIST_FAILURES as u32);
    std::thread::sleep(Duration::from_millis(80));
    assert_eq!(
        attempts.load(Ordering::SeqCst),
        paused_attempts,
        "writer must stay paused after reaching MAX_PERSIST_FAILURES"
    );

    // Allow writes again, learn a new word -> clears failures and re-arms writer.
    fail_writes.store(false, Ordering::Release);
    core.commit(CommitReq {
        session_id: "default".to_string(),
        text: "恢复词库".to_string(),
        is_new: true,
        update: false,
        learn: true,
    });

    // Drop performs final flush cleanly.
    drop(core);
    let saved = fs::read_to_string(&path).expect("user-words file should exist after Drop");
    assert!(
        saved.contains("恢复词库"),
        "final flush on Drop must persist re-armed learned word, got: {saved}"
    );
    let _ = fs::remove_file(&path);
}
