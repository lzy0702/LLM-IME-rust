//! Phase 2 Task 13: LIM2 cancellation race & post-IO tail-bound suite.
//!
//! Ported from `apps/ime/tests/cancellation_tests.cpp` to pure `LIM2`.
//! - `post_io_tail_bound` runs on all platforms with no external model.
//! - The 5 `#[ignore]` scenarios drive a real compiled `llm_ime_backend.exe`
//!   over named-pipe `LIM2` + loopback HTTP using:
//!   - `LLM_IME_GATE_MODEL`
//!   - `LLM_IME_GATE_ASSETS`
//!   - `LLM_IME_GATE_BACKEND_EXE`
//!   - optional `LLM_IME_GATE_DEVICE` (defaults to `"cpu"`).

use std::time::Instant;

use llm_ime_fe_core::{merge_inline_symbol_candidates, Candidate};
use llm_ime_proto::{
    decode_lim2_header, decode_lim2_payload, encode_lim2_frame, PunctStyle, ServerFrame,
    ServerResp, WireCandidate,
};

fn build_340_candidate_frame() -> Vec<u8> {
    let mut items = Vec::with_capacity(340);
    for i in 0..340 {
        items.push(WireCandidate {
            word: format!("word{i}"),
            consumed_keys: (2 + (i % 5)) as u16,
        });
    }
    let frame = ServerFrame::Response {
        req_id: 1,
        settings_epoch: 1,
        result: Ok(ServerResp::Candidates {
            generation: 1,
            total: 340,
            items,
            punct_style: PunctStyle::Full,
        }),
    };
    encode_lim2_frame(&frame).expect("encode 340-candidate LIM2 ServerFrame")
}

#[test]
fn post_io_tail_bound() {
    let raw = build_340_candidate_frame();
    assert!(raw.len() > 8, "LIM2 frame must contain header and payload");

    let rounds = 5usize;
    let started = Instant::now();
    for _ in 0..rounds {
        let mut hdr = [0u8; 8];
        hdr.copy_from_slice(&raw[..8]);
        let payload_len = decode_lim2_header(hdr).expect("valid LIM2 header");
        assert_eq!(8 + payload_len, raw.len());
        let decoded: ServerFrame =
            decode_lim2_payload(&raw[8..8 + payload_len]).expect("valid ServerFrame");
        let items = match decoded {
            ServerFrame::Response {
                result: Ok(ServerResp::Candidates { items, .. }),
                ..
            } => items,
            other => panic!("unexpected LIM2 frame: {other:?}"),
        };
        assert_eq!(items.len(), 340);

        let fe_cands: Vec<Candidate> = items
            .into_iter()
            .map(|c| Candidate::new(c.word, usize::from(c.consumed_keys)))
            .collect();
        let merged = merge_inline_symbol_candidates("jintiantianqi", fe_cands);
        assert!(!merged.is_empty(), "merge produced no candidates");
    }

    let per_round_ms = started.elapsed().as_secs_f64() * 1000.0 / (rounds as f64);
    println!("LIM2 post-IO tail (decode+merge, 340 candidates): {per_round_ms:.3} ms/round");
    assert!(
        per_round_ms <= 10.0,
        "post-IO tail exceeds 10ms bound: {per_round_ms:.3} ms/round"
    );
}

#[cfg(windows)]
mod win_harness {
    use std::fs::{self, File, OpenOptions};
    use std::io::{Read, Write};
    use std::net::TcpStream;
    use std::path::PathBuf;
    use std::process::{Child, Command, Stdio};
    use std::thread;
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    use llm_ime_proto::{
        decode_lim2_header, decode_lim2_payload, encode_lim2_frame, ClientFrame, ClientMsg,
        ServerFrame, ServerResp, WireCandidate, LIM2_PROTO_VERSION,
    };

    pub const LONG_KEY: &str = "jintiantianqihenhaoaoshengdegaoxuqidu";
    pub const SESSION: &str = "m21r";

    pub struct GateConfig {
        pub model: PathBuf,
        pub assets: PathBuf,
        pub backend_exe: PathBuf,
        pub device: String,
    }

    impl GateConfig {
        pub fn from_env() -> Self {
            let model = std::env::var("LLM_IME_GATE_MODEL")
                .map(PathBuf::from)
                .unwrap_or_default();
            let assets = std::env::var("LLM_IME_GATE_ASSETS")
                .map(PathBuf::from)
                .unwrap_or_default();
            let backend_exe = std::env::var("LLM_IME_GATE_BACKEND_EXE")
                .map(PathBuf::from)
                .unwrap_or_default();
            let device = std::env::var("LLM_IME_GATE_DEVICE")
                .ok()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "cpu".to_owned());

            assert!(
                model.is_file(),
                "LLM_IME_GATE_MODEL missing or not a file: {}",
                model.display()
            );
            assert!(
                assets.is_dir(),
                "LLM_IME_GATE_ASSETS missing or not a directory: {}",
                assets.display()
            );
            assert!(
                backend_exe.is_file(),
                "LLM_IME_GATE_BACKEND_EXE missing or not a file: {}",
                backend_exe.display()
            );

            Self {
                model,
                assets,
                backend_exe,
                device,
            }
        }
    }

    pub fn build_big_text() -> String {
        let base = "今天天气很好我们去北京旅游看看国宝博物馆和长城还有吃炸酱面吃烤串再去后海吃海鲜\
还有出租车和高铁票都要提前买好酒店也要提前预定出行前查天气预报带雨衣防晒霜帽子和防晒衣\
都要带上给孩子带水带零食和湿巾记得带上身份证和充电卡手机充电器移动电源照片移动硬盘办公包\
笔记本水杯拿包雨伞雨鞋备用雨衣和雨鞋备用鞋套防晒霜和防晒服都要带上这些东西否则很麻烦";
        let mut s = base.to_owned();
        for _ in 0..5 {
            s.push_str(&s.clone());
        }
        s
    }

    pub struct BackendProc {
        pub pipe: String,
        pub port: u16,
        pub data_dir: PathBuf,
        child: Child,
    }

    impl Drop for BackendProc {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
            let _ = fs::remove_dir_all(&self.data_dir);
        }
    }

    fn unique_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "llm_ime_lim2_gate_{tag}_{}_{nanos}",
            std::process::id()
        ));
        let _ = fs::create_dir_all(&dir);
        dir
    }

    impl BackendProc {
        pub fn spawn(cfg: &GateConfig, tag: &str, base_port: u16, ctx: &str) -> Self {
            let pid = std::process::id();
            let pipe = format!(r"\\.\pipe\llm_ime_gate_{tag}_{pid}");
            let requested_port = base_port + (pid as u16 % 400);
            let data_dir = unique_dir(tag);
            let stdout_path = data_dir.join("backend-stdout.log");
            let stdout_file = File::create(&stdout_path).expect("create stdout log");
            let stderr_file = stdout_file.try_clone().expect("clone stdout log");

            let child = Command::new(&cfg.backend_exe)
                .env("LLM_IME_PIPE", &pipe)
                .env("LLM_IME_PORT", requested_port.to_string())
                .env("LLM_IME_DATA_DIR", &data_dir)
                .env("LLM_IME_MODEL_PATH", &cfg.model)
                .env("LLM_IME_MODEL", &cfg.model)
                .env("LLM_IME_ASSETS_DIR", &cfg.assets)
                .env("LLM_IME_DEVICE", &cfg.device)
                .env("LLM_IME_CTX", ctx)
                .env("LLM_IME_PROMPT_DEDUP", "1")
                .stdout(Stdio::from(stdout_file))
                .stderr(Stdio::from(stderr_file))
                .spawn()
                .expect("spawn llm_ime_backend.exe");

            let mut proc = Self {
                pipe,
                port: requested_port,
                data_dir,
                child,
            };
            proc.wait_ready();
            proc
        }

        fn wait_ready(&mut self) {
            let discovery_path = self.data_dir.join("runtime").join("server.json");
            let deadline = Instant::now() + Duration::from_secs(90);
            while Instant::now() < deadline {
                if let Ok(Some(status)) = self.child.try_wait() {
                    let log = fs::read_to_string(self.data_dir.join("backend-stdout.log"))
                        .unwrap_or_default();
                    panic!("backend exited early ({status}): {log}");
                }
                if let Some(val) = discovery_path
                    .is_file()
                    .then(|| fs::read_to_string(&discovery_path).ok())
                    .flatten()
                    .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
                {
                    if let Some(p) = val.get("port").and_then(|v| v.as_u64()) {
                        self.port = p as u16;
                    }
                    return;
                }
                thread::sleep(Duration::from_millis(100));
            }
            panic!("backend ready timeout waiting for {}", discovery_path.display());
        }
    }

    pub struct Lim2Conn {
        file: File,
        next_req_id: u64,
    }

    impl Lim2Conn {
        pub fn open(pipe_path: &str) -> Self {
            let deadline = Instant::now() + Duration::from_secs(15);
            loop {
                match OpenOptions::new().read(true).write(true).open(pipe_path) {
                    Ok(file) => {
                        return Self {
                            file,
                            next_req_id: 1,
                        };
                    }
                    Err(_) if Instant::now() < deadline => {
                        thread::sleep(Duration::from_millis(50));
                    }
                    Err(e) => panic!("failed to open LIM2 pipe {pipe_path}: {e}"),
                }
            }
        }

        pub fn send(&mut self, msg: ClientMsg) -> u64 {
            let req_id = self.next_req_id;
            self.next_req_id += 1;
            let frame = ClientFrame { req_id, msg };
            let bytes = encode_lim2_frame(&frame).expect("encode ClientFrame");
            self.file.write_all(&bytes).expect("write ClientFrame");
            self.file.flush().expect("flush ClientFrame");
            req_id
        }

        pub fn send_hello(&mut self, session_id: &str) {
            let req_id = self.send(ClientMsg::Hello {
                proto_ver: LIM2_PROTO_VERSION,
                session_id: session_id.to_owned(),
                warmup: false,
            });
            match self.read_response_for(req_id) {
                ServerResp::Welcome { .. } => {}
                other => panic!("expected Welcome, got {other:?}"),
            }
        }

        pub fn send_candidates(&mut self, session_id: &str, generation: u64, raw_keys: &str) -> u64 {
            self.send(ClientMsg::QueryCandidates {
                session_id: session_id.to_owned(),
                generation,
                raw_keys: raw_keys.to_owned(),
                limit: 340,
            })
        }

        pub fn send_cancel(&mut self, session_id: &str, up_to_generation: u64) -> u64 {
            self.send(ClientMsg::CancelGeneration {
                session_id: session_id.to_owned(),
                up_to_generation,
            })
        }

        pub fn send_commit(&mut self, session_id: &str, text: &str, learn: bool) -> u64 {
            self.send(ClientMsg::Commit {
                session_id: session_id.to_owned(),
                text: text.to_owned(),
                is_new: true,
                update: false,
                learn,
            })
        }

        pub fn read_response_for(&mut self, expected_req_id: u64) -> ServerResp {
            loop {
                let mut hdr = [0u8; 8];
                self.file.read_exact(&mut hdr).expect("read LIM2 header");
                let len = decode_lim2_header(hdr).expect("valid LIM2 header");
                let mut payload = vec![0u8; len];
                self.file
                    .read_exact(&mut payload)
                    .expect("read LIM2 payload");
                let frame: ServerFrame =
                    decode_lim2_payload(&payload).expect("valid ServerFrame");
                match frame {
                    ServerFrame::Push(_) => continue,
                    ServerFrame::Response { req_id, result, .. } if req_id == expected_req_id => {
                        return result.unwrap_or_else(|e| panic!("LIM2 RPC error: {e:?}"));
                    }
                    other => panic!(
                        "unexpected frame waiting for req_id {expected_req_id}: {other:?}"
                    ),
                }
            }
        }

        pub fn read_candidates(&mut self, req_id: u64) -> Vec<WireCandidate> {
            match self.read_response_for(req_id) {
                ServerResp::Candidates { items, .. } => items,
                other => panic!("expected Candidates, got {other:?}"),
            }
        }

        pub fn read_candidates_or_cancelled(&mut self, req_id: u64) -> Option<Vec<WireCandidate>> {
            match self.read_response_for(req_id) {
                ServerResp::Candidates { items, .. } => Some(items),
                ServerResp::Cancelled { .. } => None,
                other => panic!("expected Candidates or Cancelled, got {other:?}"),
            }
        }
    }

    pub fn http_raw(port: u16, method: &str, path: &str, body: &str) -> String {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("HTTP connect failed");
        stream
            .set_read_timeout(Some(Duration::from_secs(60)))
            .expect("set_read_timeout");
        let req = if body.is_empty() {
            format!(
                "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
            )
        } else {
            format!(
                "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
        };
        stream.write_all(req.as_bytes()).expect("HTTP write failed");
        let mut resp = Vec::new();
        stream.read_to_end(&mut resp).expect("HTTP read failed");
        let text = String::from_utf8_lossy(&resp).into_owned();
        let status: u16 = text
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        assert!(
            (200..300).contains(&status),
            "HTTP {method} {path} returned {status}: {}",
            &text[..text.len().min(300)]
        );
        let idx = text
            .find("\r\n\r\n")
            .expect("HTTP response missing header terminator");
        let out = text[idx + 4..].to_owned();
        assert!(!out.is_empty(), "HTTP {path} returned empty body");
        out
    }

    pub fn http_get(port: u16, path: &str) -> String {
        http_raw(port, "GET", path, "")
    }

    pub fn http_post(port: u16, path: &str, body: &str) -> String {
        http_raw(port, "POST", path, body)
    }

    pub fn ctx_tokens(port: u16) -> i64 {
        let body = http_get(port, "/api/status");
        let val: serde_json::Value = serde_json::from_str(&body).expect("parse /api/status");
        val.get("contextTokenCount")
            .and_then(|v| v.as_i64())
            .unwrap_or(-1)
    }

    pub fn last_candidates_words(inputlog_body: &str) -> Vec<String> {
        let val: serde_json::Value =
            serde_json::from_str(inputlog_body).expect("parse /api/inputlog");
        val.get("lastCandidates")
            .and_then(|v| v.get("candidates"))
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|item| {
                        item.as_str()
                            .map(ToOwned::to_owned)
                            .or_else(|| item.get("word").and_then(|w| w.as_str()).map(ToOwned::to_owned))
                    })
                    .collect()
            })
            .unwrap_or_default()
    }
}

#[test]
#[ignore = "requires Windows real model, assets, and compiled llm_ime_backend.exe"]
fn stale_disconnect_and_generation_isolation() {
    #[cfg(not(windows))]
    {
        eprintln!("skipping Windows LIM2 real-model gate on non-Windows host");
    }
    #[cfg(windows)]
    {
        use std::thread;
        use std::time::{Duration, Instant};
        use win_harness::{BackendProc, GateConfig, Lim2Conn, LONG_KEY, SESSION};

        let cfg = GateConfig::from_env();
        let primary = BackendProc::spawn(&cfg, "stale_pri", 41711, "1024");
        let reference = BackendProc::spawn(&cfg, "stale_ref", 41712, "1024");

        let mut base = Lim2Conn::open(&primary.pipe);
        base.send_hello(SESSION);
        let req = base.send_candidates(SESSION, 1, LONG_KEY);
        let baseline = base.read_candidates(req);
        assert!(!baseline.is_empty(), "baseline candidates empty");
        drop(base);

        let mut warm = Lim2Conn::open(&primary.pipe);
        warm.send_hello(SESSION);
        let warm_start = Instant::now();
        let wreq = warm.send_candidates(SESSION, 2, LONG_KEY);
        let _ = warm.read_candidates(wreq);
        let warm_ms = warm_start.elapsed().as_secs_f64() * 1000.0;
        drop(warm);

        let mut ref_base = Lim2Conn::open(&reference.pipe);
        ref_base.send_hello(SESSION);
        let rreq = ref_base.send_candidates(SESSION, 1, LONG_KEY);
        let ref_baseline = ref_base.read_candidates(rreq);
        assert_eq!(ref_baseline, baseline, "reference baseline diverged");
        drop(ref_base);

        // Phase A: disconnect gen1 mid-decode; early cancel must not poison later connections.
        let mut conn1 = Lim2Conn::open(&primary.pipe);
        conn1.send_hello(SESSION);
        let _ = conn1.send_candidates(SESSION, 3, LONG_KEY);
        thread::sleep(Duration::from_millis(20));
        drop(conn1);
        thread::sleep(Duration::from_millis(250));

        // Phase B: gen1b finishes on conn1b (kept open); gen2 runs on conn2 while conn1b closes
        // and stale CancelGeneration(up_to: 4) fires. gen2 (generation 5) must match baseline.
        let mut conn1b = Lim2Conn::open(&primary.pipe);
        conn1b.send_hello(SESSION);
        let g1b = conn1b.send_candidates(SESSION, 4, LONG_KEY);
        let _ = conn1b.read_candidates(g1b);

        let mut conn2 = Lim2Conn::open(&primary.pipe);
        conn2.send_hello(SESSION);
        let g2 = conn2.send_candidates(SESSION, 5, LONG_KEY);
        let close_after_ms = if warm_ms > 1.0 {
            (warm_ms * 0.5) as u64
        } else {
            150
        };
        thread::sleep(Duration::from_millis(close_after_ms));
        let _ = conn1b.send_cancel(SESSION, 4);
        drop(conn1b);

        let gen2 = conn2.read_candidates(g2);
        drop(conn2);
        assert_eq!(
            gen2, baseline,
            "stale disconnect or older generation cancel truncated active gen2"
        );

        // Reconnect: fresh conn3 serves cleanly.
        let mut conn3 = Lim2Conn::open(&primary.pipe);
        conn3.send_hello(SESSION);
        let g3 = conn3.send_candidates(SESSION, 6, LONG_KEY);
        let gen3 = conn3.read_candidates(g3);
        drop(conn3);
        assert_eq!(gen3, baseline, "reconnect gen3 candidate list diverged");
    }
}

#[test]
#[ignore = "requires Windows real model, assets, and compiled llm_ime_backend.exe"]
fn http_parallel_unaffected_by_pipe_cancel() {
    #[cfg(not(windows))]
    {
        eprintln!("skipping Windows LIM2 real-model gate on non-Windows host");
    }
    #[cfg(windows)]
    {
        use std::thread;
        use std::time::Duration;
        use win_harness::{http_post, BackendProc, GateConfig, Lim2Conn, LONG_KEY, SESSION};

        let cfg = GateConfig::from_env();
        let primary = BackendProc::spawn(&cfg, "httppar_pri", 41721, "1024");
        let reference = BackendProc::spawn(&cfg, "httppar_ref", 41722, "1024");

        let mut conn = Lim2Conn::open(&primary.pipe);
        conn.send_hello(SESSION);
        let _ = conn.send_candidates(SESSION, 1, LONG_KEY);
        thread::sleep(Duration::from_millis(20));
        let _ = conn.send_cancel(SESSION, 1);
        drop(conn);

        let body = format!("{{\"sessionId\":\"{SESSION}\",\"keys\":\"{LONG_KEY}\"}}");
        let primary_http = http_post(primary.port, "/api/ime/candidates", &body);

        let mut ref_conn = Lim2Conn::open(&reference.pipe);
        ref_conn.send_hello(SESSION);
        let rreq = ref_conn.send_candidates(SESSION, 1, LONG_KEY);
        let _ = ref_conn.read_candidates(rreq);
        drop(ref_conn);
        let ref_http = http_post(reference.port, "/api/ime/candidates", &body);

        assert_eq!(
            primary_http, ref_http,
            "HTTP /api/ime/candidates diverged under concurrent pipe cancel/disconnect"
        );
    }
}

#[test]
#[ignore = "requires Windows real model, assets, and compiled llm_ime_backend.exe"]
fn commit_and_trim_transactional_under_disconnect() {
    #[cfg(not(windows))]
    {
        eprintln!("skipping Windows LIM2 real-model gate on non-Windows host");
    }
    #[cfg(windows)]
    {
        use std::thread;
        use std::time::Duration;
        use win_harness::{
            build_big_text, ctx_tokens, http_post, BackendProc, GateConfig, Lim2Conn, LONG_KEY,
            SESSION,
        };

        let cfg = GateConfig::from_env();
        let primary = BackendProc::spawn(&cfg, "commit_pri", 41731, "1024");
        let reference = BackendProc::spawn(&cfg, "commit_ref", 41732, "1024");
        let big_text = build_big_text();

        let mut conn = Lim2Conn::open(&primary.pipe);
        conn.send_hello(SESSION);
        let _ = conn.send_commit(SESSION, &big_text, true);
        let _ = conn.send_cancel(SESSION, u64::MAX);
        drop(conn);
        thread::sleep(Duration::from_millis(300));

        let mut conn2 = Lim2Conn::open(&primary.pipe);
        conn2.send_hello(SESSION);
        let req = conn2.send_candidates(SESSION, 2, LONG_KEY);
        let after = conn2.read_candidates(req);
        drop(conn2);

        let mut ref_conn = Lim2Conn::open(&reference.pipe);
        ref_conn.send_hello(SESSION);
        let creq = ref_conn.send_commit(SESSION, &big_text, true);
        match ref_conn.read_response_for(creq) {
            llm_ime_proto::ServerResp::Committed { committed_text, .. } => {
                assert_eq!(committed_text.as_deref(), Some(big_text.as_str()));
            }
            other => panic!("expected Committed, got {other:?}"),
        }
        drop(ref_conn);

        let mut ref_conn2 = Lim2Conn::open(&reference.pipe);
        ref_conn2.send_hello(SESSION);
        let rreq = ref_conn2.send_candidates(SESSION, 2, LONG_KEY);
        let ref_after = ref_conn2.read_candidates(rreq);
        drop(ref_conn2);

        assert_eq!(
            after, ref_after,
            "commit/trim under disconnect diverged from reference"
        );

        let body_s2 = "{\"sessionId\":\"m21-s2\"}";
        let body_back = format!("{{\"sessionId\":\"{SESSION}\"}}");
        let body_cand = format!("{{\"sessionId\":\"{SESSION}\",\"keys\":\"nihao\"}}");
        let _ = http_post(primary.port, "/api/ime/session", body_s2);
        let _ = http_post(primary.port, "/api/ime/session", &body_back);
        let primary_session = http_post(primary.port, "/api/ime/candidates", &body_cand);

        let _ = http_post(reference.port, "/api/ime/session", body_s2);
        let _ = http_post(reference.port, "/api/ime/session", &body_back);
        let ref_session = http_post(reference.port, "/api/ime/candidates", &body_cand);
        assert_eq!(
            primary_session, ref_session,
            "session snapshot round trip diverged after disconnected commit"
        );

        let p_ctx = ctx_tokens(primary.port);
        let r_ctx = ctx_tokens(reference.port);
        assert!(
            p_ctx >= 0 && p_ctx == r_ctx,
            "post-trim context mismatch: primary={p_ctx} reference={r_ctx}"
        );
    }
}

#[test]
#[ignore = "requires Windows real model, assets, and compiled llm_ime_backend.exe"]
fn monotonic_cancel_watermark_race() {
    #[cfg(not(windows))]
    {
        eprintln!("skipping Windows LIM2 real-model gate on non-Windows host");
    }
    #[cfg(windows)]
    {
        use std::thread;
        use std::time::Duration;
        use win_harness::{
            http_get, last_candidates_words, BackendProc, GateConfig, Lim2Conn, LONG_KEY,
        };

        let cfg = GateConfig::from_env();
        let primary = BackendProc::spawn(&cfg, "race_pri", 41741, "1024");
        let reference = BackendProc::spawn(&cfg, "race_ref", 41742, "1024");
        let race_session = "m21-race";

        // Out-of-order CancelGeneration watermarks: up_to=5 first, stale up_to=2 after.
        let mut conn_old = Lim2Conn::open(&primary.pipe);
        conn_old.send_hello(race_session);
        let req_x = conn_old.send_candidates(race_session, 2, LONG_KEY);
        let x_items = conn_old.read_candidates(req_x);
        assert!(!x_items.is_empty(), "watermark race: gen2 candidates empty");

        let mut conn_keep = Lim2Conn::open(&primary.pipe);
        conn_keep.send_hello(race_session);
        let _ = conn_keep.send_cancel(race_session, 5);
        thread::sleep(Duration::from_millis(5));
        let _ = conn_old.send_cancel(race_session, 2);

        // Generation 5 must remain cancelled because atomic watermark keeps max(5, 2) = 5.
        let req_5 = conn_keep.send_candidates(race_session, 5, LONG_KEY);
        let res_5 = conn_keep.read_candidates_or_cancelled(req_5);
        assert!(
            res_5.is_none(),
            "stale watermark 2 overwrote watermark 5 and resurrected gen5"
        );
        drop(conn_keep);
        drop(conn_old);
        thread::sleep(Duration::from_millis(100));

        let mut ref_old = Lim2Conn::open(&reference.pipe);
        ref_old.send_hello(race_session);
        let r1 = ref_old.send_candidates(race_session, 2, LONG_KEY);
        let _ = ref_old.read_candidates(r1);
        let r2 = ref_old.send_candidates(race_session, 5, LONG_KEY);
        let _ = ref_old.read_candidates(r2);
        drop(ref_old);

        let ref_last = last_candidates_words(&http_get(reference.port, "/api/inputlog"));
        let primary_last = last_candidates_words(&http_get(primary.port, "/api/inputlog"));
        assert!(!ref_last.is_empty(), "reference /api/inputlog empty");
        assert!(
            !primary_last.is_empty(),
            "primary /api/inputlog lastCandidates empty after watermark race"
        );
        assert_ne!(
            primary_last, ref_last,
            "stale watermark overwrote max=5 and allowed gen5 to match uncancelled reference"
        );
    }
}

#[test]
#[ignore = "requires Windows real model, assets, and compiled llm_ime_backend.exe"]
fn http_first_not_truncated_by_queued_pipe_cancel() {
    #[cfg(not(windows))]
    {
        eprintln!("skipping Windows LIM2 real-model gate on non-Windows host");
    }
    #[cfg(windows)]
    {
        use std::thread;
        use std::time::Duration;
        use win_harness::{http_post, BackendProc, GateConfig, Lim2Conn, LONG_KEY, SESSION};

        let cfg = GateConfig::from_env();
        let primary = BackendProc::spawn(&cfg, "httpord_pri", 41751, "1024");
        let reference = BackendProc::spawn(&cfg, "httpord_ref", 41752, "1024");

        let body = format!("{{\"sessionId\":\"{SESSION}\",\"keys\":\"{LONG_KEY}\"}}");
        let port = primary.port;
        let body_clone = body.clone();
        let http_thread = thread::spawn(move || http_post(port, "/api/ime/candidates", &body_clone));

        thread::sleep(Duration::from_millis(10));
        let mut conn = Lim2Conn::open(&primary.pipe);
        conn.send_hello(SESSION);
        let _ = conn.send_candidates(SESSION, 1, LONG_KEY);
        let _ = conn.send_cancel(SESSION, 1);
        drop(conn);

        let primary_http = http_thread.join().expect("HTTP thread panicked");
        let ref_http = http_post(reference.port, "/api/ime/candidates", &body);
        assert_eq!(
            primary_http, ref_http,
            "HTTP /api/ime/candidates truncated by queued pipe cancel/disconnect"
        );
    }
}
