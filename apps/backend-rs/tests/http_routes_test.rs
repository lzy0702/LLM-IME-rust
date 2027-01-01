use std::collections::HashMap;
use std::fs;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use llm_ime_backend::http::bind::bind_exclusive_loopback_range;
use llm_ime_backend::http::discovery::{remove_discovery_if_owned, write_discovery_atomic};
use llm_ime_backend::http::{build_http_router, AppState, HttpOptions, SettingsHub};
use llm_ime_be_core::test_support::ensure_linux_test_assets;
use llm_ime_be_core::{BackendCore, LinguisticAssets, MockInferenceEngine};
use llm_ime_proto::{BackendSettings, ServerDiscovery};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::Notify;

struct RawHttpResponse {
    status: u16,
    headers: HashMap<String, String>,
    body: String,
}

impl RawHttpResponse {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .get(&name.to_ascii_lowercase())
            .map(String::as_str)
    }

    fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or_else(|e| {
            panic!("invalid JSON body ({e}) for status {}: {}", self.status, self.body)
        })
    }
}

async fn send_raw_request(
    port: u16,
    method: &str,
    path: &str,
    extra_headers: &[(&str, &str)],
    body: &str,
) -> RawHttpResponse {
    let mut stream = TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("connect loopback test server");

    let mut req = format!("{method} {path} HTTP/1.1\r\n");
    req.push_str(&format!("Host: 127.0.0.1:{port}\r\n"));
    let has_ct = extra_headers
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("content-type"));
    if !body.is_empty() && !has_ct {
        req.push_str("Content-Type: application/json\r\n");
    }
    for (k, v) in extra_headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    if !body.is_empty() {
        req.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    req.push_str("Connection: close\r\n\r\n");
    req.push_str(body);

    stream.write_all(req.as_bytes()).await.expect("write request");

    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).await.expect("read response");
    let text = String::from_utf8(buf).expect("valid utf-8 HTTP response");

    let (head, resp_body) = text
        .split_once("\r\n\r\n")
        .expect("HTTP response header/body separator");
    let mut lines = head.split("\r\n");
    let status_line = lines.next().expect("HTTP status line");
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .expect("status code")
        .parse()
        .expect("numeric status code");

    let mut headers = HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
        }
    }

    RawHttpResponse {
        status,
        headers,
        body: resp_body.to_owned(),
    }
}

fn unique_temp_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "llm_ime_http_routes_{tag}_{}_{nanos}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn build_mock_engine() -> MockInferenceEngine {
    let mut engine = MockInferenceEngine::new(4096, 512);
    for ch in [
        '你', '好', '世', '界', '中', '文', '测', '试', '我', '是', '在', '不', '的', '了', '啊',
        '词', '库', '北', '京',
    ] {
        engine.register_token_str(&ch.to_string());
    }
    for word in ["你好", "世界", "中文", "测试", "我们", "北京"] {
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_all_17_routes_hidden_status_fields_and_250ms_quit_flush() {
    let root = unique_temp_dir("all17");
    let data_dir = root.join("data");
    let web_dist = root.join("web_dist");
    let model_dir = root.join("model");
    let runtime_dir = data_dir.join("runtime");
    fs::create_dir_all(&runtime_dir).expect("create runtime dir");
    fs::create_dir_all(&web_dist).expect("create web_dist");
    fs::create_dir_all(&model_dir).expect("create model_dir");

    let model_a = model_dir.join("alpha.gguf");
    let model_b = model_dir.join("beta.gguf");
    fs::write(&model_a, b"gguf-alpha").expect("write alpha.gguf");
    fs::write(&model_b, b"gguf-beta-payload").expect("write beta.gguf");
    fs::write(root.join("model-default.txt"), b"alpha.gguf\n").expect("write model-default.txt");

    let user_words_path = data_dir.join("user-words.json");
    let settings_path = data_dir.join("settings.json");
    let session_env_path = data_dir.join("backend-launch.env");
    let discovery_path = runtime_dir.join("server.json");
    let foreign_discovery_path = runtime_dir.join("foreign.json");
    let instance_id = "inst-t8-test-001".to_owned();

    let assets_dir = ensure_linux_test_assets();
    let assets = Arc::new(LinguisticAssets::load(&assets_dir).expect("load assets"));
    let settings = BackendSettings::default();
    let backend = Arc::new(
        BackendCore::new(
            build_mock_engine(),
            assets,
            &settings,
            Some(user_words_path.clone()),
        )
        .expect("create BackendCore"),
    );

    let (tokio_listener, _host, port) =
        bind_exclusive_loopback_range("127.0.0.1", 0).expect("bind port");

    let settings_hub = Arc::new(SettingsHub::new(settings_path.clone(), settings));
    let mut settings_rx = settings_hub.subscribe();
    let initial_epoch = settings_rx.borrow().epoch;

    let options = HttpOptions {
        data_dir: data_dir.clone(),
        web_dist: web_dist.clone(),
        discovery_path: Some(discovery_path.clone()),
        model_dir: Some(model_dir.clone()),
        extra_model_dirs: Vec::new(),
        package_env_path: Some(root.join("package.env")),
        loaded_model_path: model_a.to_string_lossy().into_owned(),
        instance_id: instance_id.clone(),
        port,
        url: format!("http://127.0.0.1:{port}"),
        shared_secret: Some("t8-secret".to_owned()),
        session_ttl_ms: Some(123_456),
        pipe_name: None,
    };

    let exited = Arc::new(AtomicBool::new(false));
    let exit_notify = Arc::new(Notify::new());
    let exited_cb = Arc::clone(&exited);
    let notify_cb = Arc::clone(&exit_notify);

    let mut state = AppState::new(Arc::clone(&backend), Arc::clone(&settings_hub), options);
    state.exit_callback = Arc::new(move || {
        exited_cb.store(true, Ordering::Release);
        notify_cb.notify_waiters();
    });
    let state = Arc::new(state);

    // Discovery atomic write + foreign owner guard check.
    write_discovery_atomic(
        &discovery_path,
        &ServerDiscovery {
            url: Some(format!("http://127.0.0.1:{port}")),
            host: Some("127.0.0.1".to_owned()),
            port: Some(port),
            pid: Some(std::process::id()),
            instance_id: Some(instance_id.clone()),
            started_at: Some("1".to_owned()),
        },
    )
    .expect("write owned discovery");
    write_discovery_atomic(
        &foreign_discovery_path,
        &ServerDiscovery {
            url: Some("http://127.0.0.1:49999".to_owned()),
            host: Some("127.0.0.1".to_owned()),
            port: Some(49999),
            pid: Some(99999),
            instance_id: Some("other-instance".to_owned()),
            started_at: Some("1".to_owned()),
        },
    )
    .expect("write foreign discovery");
    assert!(
        !remove_discovery_if_owned(&foreign_discovery_path, &instance_id)
            .expect("foreign removal check")
    );
    assert!(foreign_discovery_path.exists());

    let app = build_http_router(Arc::clone(&state));
    let server_task = tokio::spawn(async move {
        let _ = axum::serve(
            tokio_listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });

    let auth = ("Authorization", "Bearer t8-secret");

    // 1. GET /api/status (open even when shared secret is configured)
    let resp = send_raw_request(port, "GET", "/api/status", &[], "").await;
    assert_eq!(resp.status, 200);
    let st = resp.json();
    assert!(st.get("readyAt").is_some());
    assert!(st.get("userWordCount").is_some());
    assert!(st.get("contextTokenCount").is_some());
    assert!(st.get("lastCandidateCount").is_some());
    assert!(st.get("ziCount").is_some());
    assert_eq!(st["port"].as_u64(), Some(u64::from(port)));
    assert_eq!(st["url"].as_str(), Some(format!("http://127.0.0.1:{port}").as_str()));
    assert!(st["pid"].as_u64().unwrap_or(0) > 0);
    assert_eq!(st["instanceId"].as_str(), Some(instance_id.as_str()));
    assert_eq!(st["device"]["kind"].as_str(), Some("cpu"));
    assert_eq!(st["device"]["backend"].as_str(), Some("cpu"));
    assert_eq!(st["device"]["available"].as_bool(), Some(true));

    // 2. GET /api/devices (Option A 4-entry array)
    let resp = send_raw_request(port, "GET", "/api/devices", &[], "").await;
    assert_eq!(resp.status, 200);
    let devices = resp.json();
    let arr = devices.as_array().expect("devices array");
    assert_eq!(arr.len(), 4);
    assert_eq!(arr[0]["kind"], "cpu");
    assert_eq!(arr[0]["available"], true);
    assert_eq!(arr[1]["kind"], "igpu");
    assert_eq!(arr[2]["kind"], "npu");
    assert_eq!(arr[2]["available"], false);
    assert_eq!(arr[2]["note"], "暂不支持 NPU 推理");
    assert_eq!(arr[3]["kind"], "dgpu");

    // 3. GET /api/models
    let resp = send_raw_request(port, "GET", "/api/models", &[], "").await;
    assert_eq!(resp.status, 200);
    let models = resp.json();
    assert_eq!(models["defaultId"], "alpha.gguf");
    assert_eq!(models["current"]["id"], "alpha.gguf");
    assert_eq!(models["next"]["source"], "model-default");
    assert_eq!(models["models"].as_array().unwrap().len(), 2);
    assert!(models.get("sessionEnvPath").is_some());
    assert!(models.get("packageEnvPath").is_some());

    // 4. GET /api/settings
    let resp = send_raw_request(port, "GET", "/api/settings", &[], "").await;
    assert_eq!(resp.status, 200);
    assert!(resp.json().get("settings").is_some());

    // 5. POST /api/settings invalid patches -> 400 and disk untouched
    for bad in [
        json!({ "contextSlots": 0 }),
        json!({ "contextSlots": 9 }),
        json!({ "pageSize": 0 }),
        json!({ "model": "ghost.gguf" }),
    ] {
        let resp = send_raw_request(port, "POST", "/api/settings", &[], &bad.to_string()).await;
        assert_eq!(resp.status, 400, "bad patch should fail: {bad}");
    }
    assert!(!settings_path.exists());
    assert!(!session_env_path.exists());
    assert_eq!(settings_rx.borrow().epoch, initial_epoch);

    // Valid POST /api/settings updates device, contextSize, contextSlots (1..=8), model and bumps watch epoch
    let resp = send_raw_request(
        port,
        "POST",
        "/api/settings",
        &[],
        &json!({
            "device": "igpu",
            "contextSize": 2048,
            "contextSlots": 6,
            "model": "beta.gguf"
        })
        .to_string(),
    )
    .await;
    assert_eq!(resp.status, 200, "body: {}", resp.body);
    let saved = resp.json();
    assert_eq!(saved["settings"]["contextSlots"], 6);
    assert_eq!(saved["deviceSync"]["changed"], true);
    assert_eq!(saved["contextSync"]["changed"], true);
    assert_eq!(saved["contextSync"]["restartRequired"], true);
    assert_eq!(saved["modelSync"]["changed"], true);
    assert_eq!(saved["modelSync"]["cleared"], false);
    assert!(settings_path.exists());
    let env_text = fs::read_to_string(&session_env_path).expect("read backend-launch.env");
    assert!(env_text.contains("LLM_IME_DEVICE=igpu"));
    assert!(env_text.contains("LLM_IME_CTX=2048"));
    assert!(env_text.contains("LLM_IME_SLOTS=6"));
    assert!(env_text.contains("LLM_IME_MODEL="));
    assert!(env_text.contains("beta.gguf"));
    assert!(settings_rx.changed().await.is_ok());
    let epoch_after_set = settings_rx.borrow_and_update().epoch;
    assert!(epoch_after_set > initial_epoch);

    // Re-applying contextSlots=6 keeps env unchanged (changed=false) while restartRequired stays true
    // because running mock engine has context_slots() == 1 != applied (6).
    let resp = send_raw_request(
        port,
        "POST",
        "/api/settings",
        &[],
        &json!({ "contextSlots": 6 }).to_string(),
    )
    .await;
    assert_eq!(resp.status, 200);
    let repeat_pending = resp.json();
    assert_eq!(repeat_pending["contextSync"]["changed"], false);
    assert_eq!(repeat_pending["contextSync"]["restartRequired"], true);
    assert!(settings_rx.changed().await.is_ok());
    let epoch_after_repeat = settings_rx.borrow_and_update().epoch;
    assert!(epoch_after_repeat > epoch_after_set);

    // Restoring running values (4096, 1) and repeating once yields changed=false, restartRequired=false.
    let resp = send_raw_request(
        port,
        "POST",
        "/api/settings",
        &[],
        &json!({ "contextSize": 4096, "contextSlots": 1 }).to_string(),
    )
    .await;
    assert_eq!(resp.status, 200);
    assert!(settings_rx.changed().await.is_ok());
    let _ = settings_rx.borrow_and_update().epoch;

    let resp = send_raw_request(
        port,
        "POST",
        "/api/settings",
        &[],
        &json!({ "contextSize": 4096, "contextSlots": 1 }).to_string(),
    )
    .await;
    assert_eq!(resp.status, 200);
    let synced_running = resp.json();
    assert_eq!(synced_running["contextSync"]["changed"], false);
    assert_eq!(synced_running["contextSync"]["restartRequired"], false);
    assert!(settings_rx.changed().await.is_ok());
    let epoch_after_set = settings_rx.borrow_and_update().epoch;

    // model: "" clears LLM_IME_MODEL line
    let resp = send_raw_request(
        port,
        "POST",
        "/api/settings",
        &[],
        &json!({ "model": "" }).to_string(),
    )
    .await;
    assert_eq!(resp.status, 200);
    let cleared = resp.json();
    assert_eq!(cleared["modelSync"]["cleared"], true);
    let env_text = fs::read_to_string(&session_env_path).expect("read env after clear");
    assert!(!env_text.contains("LLM_IME_MODEL="));
    assert!(settings_rx.changed().await.is_ok());
    assert!(settings_rx.borrow_and_update().epoch > epoch_after_set);

    // 6. POST /api/backend/restart without runtime/backend-launch.txt -> 409
    let resp = send_raw_request(port, "POST", "/api/backend/restart", &[], "{}").await;
    assert_eq!(resp.status, 409);

    // 7. POST /api/candidates & /api/commit (empty text -> 400) & /api/learntext
    let resp = send_raw_request(port, "POST", "/api/commit", &[], r#"{"text":""}"#).await;
    assert_eq!(resp.status, 400);
    assert_eq!(resp.json()["error"], "未提供文本内容");

    let resp = send_raw_request(
        port,
        "POST",
        "/api/commit",
        &[],
        &json!({ "text": "临时上文词", "new": true, "update": false, "learn": false }).to_string(),
    )
    .await;
    assert_eq!(resp.status, 200);
    assert!(resp.json().get("committedText").is_some());

    let resp = send_raw_request(
        port,
        "POST",
        "/api/commit",
        &[],
        &json!({ "text": "你好", "new": true, "update": false }).to_string(),
    )
    .await;
    assert_eq!(resp.status, 200);
    assert!(resp.json().get("committedText").is_some());

    let resp = send_raw_request(port, "POST", "/api/candidates", &[], r#"{"keys":"nihao"}"#).await;
    assert_eq!(resp.status, 200);
    let cand_body = resp.json();
    let cand_arr = cand_body["candidates"]
        .as_array()
        .expect("POST /api/candidates must return { candidates: [...] }");
    assert!(!cand_arr.is_empty());
    assert!(cand_arr[0].get("remainkeys").is_some());
    assert!(cand_arr[0].get("consumedkeys").is_some());
    assert!(cand_arr[0].get("remainKeys").is_none());
    assert!(cand_arr[0].get("consumedKeys").is_none());

    let resp = send_raw_request(port, "POST", "/api/learntext", &[], r#"{"text":"世界"}"#).await;
    assert_eq!(resp.status, 200);

    // 8. GET /api/userdata, /api/context, /api/inputlog
    let resp = send_raw_request(port, "GET", "/api/userdata", &[], "").await;
    assert_eq!(resp.status, 200);
    let userdata = resp.json();
    let learned_words = userdata["words"].as_array().expect("userdata words array");
    assert!(
        !learned_words.iter().any(|w| w["word"] == "临时上文词"),
        "learn=false commit must not pollute UserLexicon"
    );

    let resp = send_raw_request(port, "GET", "/api/context", &[], "").await;
    assert_eq!(resp.status, 200);
    let ctx = resp.json();
    assert!(ctx.get("sessionId").is_some());
    assert!(ctx.get("words").is_some());
    assert!(ctx.get("context").is_some());

    let resp = send_raw_request(port, "GET", "/api/inputlog", &[], "").await;
    assert_eq!(resp.status, 200);

    // 9. /api/ime/* routes (missing Bearer -> 401; missing sessionId -> 400)
    let resp = send_raw_request(port, "GET", "/api/ime/health", &[], "").await;
    assert_eq!(resp.status, 401);

    let resp = send_raw_request(port, "GET", "/api/ime/health", &[auth], "").await;
    assert_eq!(resp.status, 200);
    let health = resp.json();
    assert_eq!(health["status"], "ok");
    assert_eq!(health["sessionTtlMs"], 123_456);
    assert!(health.get("activeSessionId").is_some());
    assert!(health.get("sessionCount").is_some());

    let resp = send_raw_request(port, "POST", "/api/ime/session", &[auth], r#"{"sessionId":"s1"}"#).await;
    assert_eq!(resp.status, 200);
    let sess = resp.json();
    assert_eq!(sess["sessionId"], "s1");
    assert!(sess["expiresAt"].is_null());

    let resp = send_raw_request(port, "POST", "/api/ime/warmup", &[auth], r#"{"sessionId":"s2"}"#).await;
    assert_eq!(resp.status, 200);
    let warm = resp.json();
    assert_eq!(warm["sessionId"], "s2");
    assert!(warm["activated"].is_boolean());
    assert!(warm["restoredFromSnapshot"].is_boolean());
    assert!(warm["tookMs"].is_number());
    assert!(warm["totalMs"].is_number());
    assert!(warm["activeSessionId"].is_string());
    assert!(warm["sessionCount"].is_number());
    assert!(warm["expiresAt"].is_null());

    for path in ["/api/ime/candidates", "/api/ime/commit", "/api/ime/reset"] {
        let resp = send_raw_request(port, "POST", path, &[auth], r#"{}"#).await;
        assert_eq!(resp.status, 400, "missing sessionId on {path}");
        assert_eq!(resp.json()["error"], "sessionId 必填");
    }

    let resp = send_raw_request(
        port,
        "POST",
        "/api/ime/candidates",
        &[auth],
        r#"{"sessionId":"s2","keys":"ni"}"#,
    )
    .await;
    assert_eq!(resp.status, 200);
    let ime_cand_body = resp.json();
    let ime_cand_arr = ime_cand_body["candidates"]
        .as_array()
        .expect("POST /api/ime/candidates must return { candidates: [...] }");
    assert!(!ime_cand_arr.is_empty());
    assert!(ime_cand_arr[0].get("remainkeys").is_some());
    assert!(ime_cand_arr[0].get("consumedkeys").is_some());

    let resp = send_raw_request(
        port,
        "POST",
        "/api/ime/commit",
        &[auth],
        r#"{"sessionId":"s2","text":"不入词库","learn":false}"#,
    )
    .await;
    assert_eq!(resp.status, 200);
    let resp_ud = send_raw_request(port, "GET", "/api/userdata", &[], "").await;
    assert!(
        !resp_ud.json()["words"]
            .as_array()
            .expect("words array")
            .iter()
            .any(|w| w["word"] == "不入词库"),
        "/api/ime/commit learn=false must not pollute UserLexicon"
    );

    let resp = send_raw_request(
        port,
        "POST",
        "/api/ime/commit",
        &[auth],
        r#"{"sessionId":"s2","text":"北京"}"#,
    )
    .await;
    assert_eq!(resp.status, 200);

    let resp = send_raw_request(
        port,
        "POST",
        "/api/ime/reset",
        &[auth],
        r#"{"sessionId":"s2"}"#,
    )
    .await;
    assert_eq!(resp.status, 200);

    // 10. Static assets: missing index.html -> 503 plain text; present -> 200
    let resp = send_raw_request(port, "GET", "/", &[], "").await;
    assert_eq!(resp.status, 503);
    assert!(
        resp.header("content-type")
            .unwrap_or("")
            .starts_with("text/plain")
    );

    fs::create_dir_all(web_dist.join("assets")).expect("create assets dir");
    fs::write(web_dist.join("index.html"), "<html><body>ok</body></html>")
        .expect("write index.html");
    fs::write(web_dist.join("assets").join("app.js"), "console.log('ok');")
        .expect("write app.js");

    let resp = send_raw_request(port, "GET", "/", &[], "").await;
    assert_eq!(resp.status, 200);
    assert!(resp.body.contains("ok"));

    let resp = send_raw_request(port, "GET", "/assets/app.js", &[], "").await;
    assert_eq!(resp.status, 200);
    assert!(resp.body.contains("console.log"));

    // 11. POST /api/quit-for-update?spawn=0 -> bounded 250ms user-word flush + discovery cleanup + exit callback within 500ms
    backend.commit(llm_ime_be_core::CommitReq {
        session_id: "s2".to_owned(),
        text: "测试".to_owned(),
        is_new: true,
        update: true,
        learn: true,
    });
    let resp = send_raw_request(port, "POST", "/api/quit-for-update?spawn=0", &[], "{}").await;
    assert_eq!(resp.status, 200);
    assert_eq!(
        resp.json(),
        json!({ "quitting": true, "spawn": false, "relaunched": false })
    );

    tokio::time::timeout(Duration::from_millis(500), exit_notify.notified())
        .await
        .expect("exit callback must fire within 500ms window");
    assert!(exited.load(Ordering::Acquire));
    assert!(user_words_path.exists(), "user-words.json must be flushed before exit");
    assert!(!discovery_path.exists(), "owned discovery file must be removed before exit");
    assert!(foreign_discovery_path.exists(), "foreign discovery file must remain untouched");

    server_task.abort();
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn startup_and_admin_routes_switch_across_user_and_bundled_models_and_scrub_restart_env() {
    use std::sync::Mutex;

    let root = unique_temp_dir("dual_dir");
    let data_dir = root.join("data");
    let user_models = data_dir.join("models");
    let bundled_dir = root.join("bundle/Contents/Resources/model");
    let runtime_dir = data_dir.join("runtime");
    let web_dist = root.join("web");
    let assets_dir = ensure_linux_test_assets();

    fs::create_dir_all(&user_models).expect("create user models dir");
    fs::create_dir_all(&bundled_dir).expect("create bundled model dir");
    fs::create_dir_all(&runtime_dir).expect("create runtime dir");
    fs::create_dir_all(&web_dist).expect("create web dist");

    let user_custom = user_models.join("user-custom.gguf");
    let bundled_default = bundled_dir.join("bundled-default.gguf");
    fs::write(&user_custom, b"user").expect("write user-custom.gguf");
    fs::write(&bundled_default, b"bundled").expect("write bundled-default.gguf");
    fs::write(bundled_dir.join("model-default.txt"), "bundled-default.gguf\n")
        .expect("write bundled model-default.txt");

    let restart_script = root.join("restart.sh");
    fs::write(&restart_script, "#!/bin/sh\nexit 0\n").expect("write restart.sh");
    fs::write(
        runtime_dir.join("backend-launch.txt"),
        format!(
            "{}\n{}\n\n\n\\\\.\\pipe\\llm_ime_s0\n",
            restart_script.display(),
            root.display()
        ),
    )
    .expect("write backend-launch.txt");

    let assets = Arc::new(LinguisticAssets::load(&assets_dir).expect("load assets"));
    let settings = BackendSettings::default();
    let backend = Arc::new(
        BackendCore::new(
            build_mock_engine(),
            assets,
            &settings,
            Some(data_dir.join("user-words.json")),
        )
        .expect("create BackendCore"),
    );

    let (tokio_listener, _host, port) =
        bind_exclusive_loopback_range("127.0.0.1", 0).expect("bind port");
    let settings_hub = Arc::new(SettingsHub::new(data_dir.join("settings.json"), settings));

    let uds_pipe = "/tmp/llm-ime-test/lim2.sock".to_owned();
    let options = HttpOptions {
        data_dir: data_dir.clone(),
        web_dist,
        discovery_path: None,
        model_dir: Some(user_models.clone()),
        extra_model_dirs: vec![bundled_dir.clone()],
        package_env_path: Some(root.join("package.env")),
        loaded_model_path: bundled_default.to_string_lossy().into_owned(),
        instance_id: "dual-dir-test".to_owned(),
        port,
        url: format!("http://127.0.0.1:{port}"),
        shared_secret: None,
        session_ttl_ms: Some(123_456),
        pipe_name: Some(uds_pipe.clone()),
    };

    let captured_pipe: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let captured_pipe_cb = Arc::clone(&captured_pipe);
    let exit_notify = Arc::new(Notify::new());
    let notify_cb = Arc::clone(&exit_notify);

    let mut state = AppState::new(Arc::clone(&backend), Arc::clone(&settings_hub), options);
    state.restart_spawner = Some(Arc::new(move |_cfg, _data, pipe| {
        *captured_pipe_cb.lock().expect("lock pipe") = Some(pipe.to_owned());
        true
    }));
    state.exit_callback = Arc::new(move || {
        notify_cb.notify_waiters();
    });
    let state = Arc::new(state);
    let router = build_http_router(state);
    let server_task = tokio::spawn(async move {
        let _ = axum::serve(
            tokio_listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });

    // 1. GET /api/models returns merged 2 entries with catalogDir == data_dir/models
    let resp = send_raw_request(port, "GET", "/api/models", &[], "").await;
    assert_eq!(resp.status, 200);
    let body = resp.json();
    assert_eq!(
        body["catalogDir"].as_str(),
        Some(user_models.to_string_lossy().as_ref())
    );
    assert_eq!(body["defaultId"].as_str(), Some("bundled-default.gguf"));
    assert_eq!(body["current"]["id"].as_str(), Some("bundled-default.gguf"));
    let models = body["models"].as_array().expect("models array");
    assert_eq!(models.len(), 2);

    let env_path = data_dir.join("backend-launch.env");

    // 2. POST /api/settings selecting bundled-default.gguf writes the bundled absolute path
    let resp = send_raw_request(
        port,
        "POST",
        "/api/settings",
        &[],
        &json!({ "model": "bundled-default.gguf" }).to_string(),
    )
    .await;
    assert_eq!(resp.status, 200);
    let env_text = fs::read_to_string(&env_path).expect("read backend-launch.env");
    assert!(
        env_text.contains(&format!("LLM_IME_MODEL={}", bundled_default.display())),
        "expected bundled path in env file, got: {env_text}"
    );

    // 3. POST /api/settings selecting user-custom.gguf writes the user absolute path
    let resp = send_raw_request(
        port,
        "POST",
        "/api/settings",
        &[],
        &json!({ "model": "user-custom.gguf" }).to_string(),
    )
    .await;
    assert_eq!(resp.status, 200);
    let env_text = fs::read_to_string(&env_path).expect("read backend-launch.env");
    assert!(
        env_text.contains(&format!("LLM_IME_MODEL={}", user_custom.display())),
        "expected user path in env file, got: {env_text}"
    );

    // 4. POST /api/settings clearing model removes LLM_IME_MODEL; restart passes UDS pipe path
    let resp = send_raw_request(
        port,
        "POST",
        "/api/settings",
        &[],
        &json!({ "model": "" }).to_string(),
    )
    .await;
    assert_eq!(resp.status, 200);
    let env_text = fs::read_to_string(&env_path).expect("read backend-launch.env");
    assert!(
        !env_text.contains("LLM_IME_MODEL="),
        "expected LLM_IME_MODEL removed, got: {env_text}"
    );

    let resp = send_raw_request(port, "POST", "/api/backend/restart", &[], "{}").await;
    assert_eq!(resp.status, 200);
    assert_eq!(
        captured_pipe.lock().expect("lock pipe").as_deref(),
        Some(uds_pipe.as_str()),
        "restart_spawner must receive Unix socket path, never Windows named pipe"
    );
    tokio::time::timeout(Duration::from_millis(500), exit_notify.notified())
        .await
        .expect("exit callback after restart");

    server_task.abort();

    // 5. User-dir-only catalog when Contents/Resources/model is absent (macOS policy)
    let user_only_data = root.join("user-only-data");
    let user_only_models = user_only_data.join("models");
    fs::create_dir_all(&user_only_models).expect("create user-only models dir");
    let user_only_gguf = user_only_models.join("user-only.gguf");
    fs::write(&user_only_gguf, b"only").expect("write user-only.gguf");

    let user_only_state = AppState::new(
        backend,
        settings_hub,
        HttpOptions {
            data_dir: user_only_data,
            web_dist: root.join("web"),
            discovery_path: None,
            model_dir: None,
            extra_model_dirs: Vec::new(),
            package_env_path: None,
            loaded_model_path: user_only_gguf.to_string_lossy().into_owned(),
            instance_id: "user-only-test".to_owned(),
            port: 0,
            url: String::new(),
            shared_secret: None,
            session_ttl_ms: None,
            pipe_name: Some(uds_pipe),
        },
    );
    let catalog = user_only_state.load_catalog_for_os(true);
    assert!(
        catalog.error.is_empty(),
        "expected no catalog error when only user dir exists, got: {}",
        catalog.error
    );
    assert_eq!(
        catalog.dir,
        user_only_models.to_string_lossy().as_ref()
    );
    assert_eq!(
        catalog.resolved_path_for_id("user-only.gguf"),
        Some(user_only_gguf)
    );

    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn post_backend_restart_clears_stale_llm_ime_model_when_model_empty() {
    let root = unique_temp_dir("restart_env_clean");
    let data_dir = root.join("data");
    let runtime_dir = data_dir.join("runtime");
    let web_dist = root.join("web");
    fs::create_dir_all(&runtime_dir).expect("create runtime dir");
    fs::create_dir_all(&web_dist).expect("create web dir");

    let script_path = root.join("start-backend.vbs");
    fs::write(&script_path, "' stub vbs\n").expect("write stub script");
    fs::write(
        runtime_dir.join("backend-launch.txt"),
        format!("{}\n{}\n", script_path.display(), root.display()),
    )
    .expect("write backend-launch.txt");

    // Pre-populate a stale LLM_IME_MODEL entry while settings.model is empty ("").
    let env_path = data_dir.join("backend-launch.env");
    fs::write(&env_path, "LLM_IME_MODEL=/stale/old.gguf\n").expect("seed stale env");

    let assets_dir = ensure_linux_test_assets();
    let assets = Arc::new(LinguisticAssets::load(&assets_dir).expect("load assets"));
    let settings = BackendSettings::default(); // model == ""
    let backend = Arc::new(
        BackendCore::new(build_mock_engine(), assets, &settings, None).expect("create core"),
    );
    let (tokio_listener, _host, port) =
        bind_exclusive_loopback_range("127.0.0.1", 0).expect("bind port");
    let settings_hub = Arc::new(SettingsHub::new(data_dir.join("settings.json"), settings));

    let mut state = AppState::new(
        backend,
        settings_hub,
        HttpOptions {
            data_dir: data_dir.clone(),
            web_dist,
            discovery_path: None,
            model_dir: None,
            extra_model_dirs: Vec::new(),
            package_env_path: None,
            loaded_model_path: String::new(),
            instance_id: "inst-restart-test".to_owned(),
            port,
            url: format!("http://127.0.0.1:{port}"),
            shared_secret: None,
            session_ttl_ms: None,
            pipe_name: Some(r"\\.\pipe\llm_ime_restart_test".to_owned()),
        },
    );
    let spawned_flag = Arc::new(AtomicBool::new(false));
    let spawned_cb = Arc::clone(&spawned_flag);
    state.restart_spawner = Some(Arc::new(move |_cfg, _dir, _pipe| {
        spawned_cb.store(true, Ordering::Release);
        true
    }));
    state.exit_callback = Arc::new(|| {});
    let router = build_http_router(Arc::new(state));
    let server_task = tokio::spawn(async move {
        let _ = axum::serve(
            tokio_listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });

    let resp = send_raw_request(port, "POST", "/api/backend/restart", &[], "{}").await;
    assert_eq!(resp.status, 200);
    assert!(spawned_flag.load(Ordering::Acquire));

    let synced_env = fs::read_to_string(&env_path).expect("read synced env");
    assert!(
        !synced_env.contains("LLM_IME_MODEL="),
        "post_backend_restart must remove stale LLM_IME_MODEL when settings.model is empty: {synced_env}"
    );
    assert!(synced_env.contains("LLM_IME_CTX="));
    assert!(synced_env.contains("LLM_IME_SLOTS="));

    server_task.abort();
    let _ = fs::remove_dir_all(&root);
}
