use std::collections::HashMap;
use std::path::{Component, Path};
use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::header::CONTENT_TYPE;
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use llm_ime_be_core::{CommitReq, DeviceInfo, InferenceEngine, RankedCandidate};
use llm_ime_proto::{resolve_next_model, BackendSettingsPatch};
use serde_json::{json, Map, Value};

use crate::http::state::{
    read_launch_config, same_path_no_case, sync_env_entries, sync_env_removal, AppState,
    EnvSyncResult,
};

pub(crate) fn json_response(status: StatusCode, body: Value) -> Response {
    (status, Json(body)).into_response()
}

pub(crate) fn json_error(status: StatusCode, message: impl Into<String>) -> Response {
    json_response(status, json!({ "error": message.into() }))
}

pub(crate) fn parse_json_object(bytes: &[u8]) -> Result<Map<String, Value>, Response> {
    let val: Value = serde_json::from_slice(bytes)
        .map_err(|_| json_error(StatusCode::BAD_REQUEST, "请求体不是合法的 JSON"))?;
    match val {
        Value::Object(map) => Ok(map),
        _ => Err(json_error(StatusCode::BAD_REQUEST, "请求体必须是 JSON 对象")),
    }
}

pub(crate) fn field_string<'a>(obj: &'a Map<String, Value>, name: &str) -> &'a str {
    obj.get(name).and_then(Value::as_str).unwrap_or("")
}

pub(crate) fn field_bool(obj: &Map<String, Value>, name: &str, fallback: bool) -> bool {
    obj.get(name).and_then(Value::as_bool).unwrap_or(fallback)
}

fn device_to_json(d: &DeviceInfo) -> Value {
    let mut map = Map::new();
    map.insert("kind".to_owned(), Value::String(d.kind.as_str().to_owned()));
    map.insert("name".to_owned(), Value::String(d.name.clone()));
    map.insert(
        "backend".to_owned(),
        Value::String(d.backend.as_str().to_owned()),
    );
    map.insert("available".to_owned(), Value::Bool(d.available));
    if let Some(ref ov) = d.openvino_device {
        map.insert("openvinoDevice".to_owned(), Value::String(ov.clone()));
    }
    if let Some(ref note) = d.note {
        map.insert("note".to_owned(), Value::String(note.clone()));
    }
    Value::Object(map)
}

fn is_integer_value(v: &Value) -> bool {
    match v {
        Value::Number(n) => {
            if n.is_i64() || n.is_u64() {
                true
            } else {
                n.as_f64()
                    .map(|f| f.is_finite() && f.fract() == 0.0)
                    .unwrap_or(false)
            }
        }
        _ => false,
    }
}

fn numeric_value(v: &Value) -> Option<f64> {
    v.as_f64()
}

fn is_one_of(v: &Value, allowed: &[&str]) -> bool {
    match v.as_str() {
        Some(s) => allowed.contains(&s),
        None => false,
    }
}

fn validate_settings_patch(patch: &Map<String, Value>) -> Result<(), String> {
    for name in [
        "fuzzy",
        "jianpin",
        "autoCorrect",
        "shuangpin",
        "camelCaseEnglish",
    ] {
        if patch.get(name).is_some_and(|field| !field.is_boolean()) {
            return Err(format!("{name} 必须是布尔值"));
        }
    }
    if patch
        .get("charset")
        .is_some_and(|charset| !is_one_of(charset, &["off", "simplified", "traditional"]))
    {
        return Err("charset 必须是 off/simplified/traditional".to_owned());
    }
    if patch
        .get("punctStyle")
        .is_some_and(|punct| !is_one_of(punct, &["full", "half", "auto"]))
    {
        return Err("punctStyle 必须是 full/half/auto".to_owned());
    }
    if let Some(page_size) = patch.get("pageSize") {
        let ok = is_integer_value(page_size)
            && matches!(numeric_value(page_size), Some(v) if (1.0..=9.0).contains(&v));
        if !ok {
            return Err("pageSize 必须是 1–9 的整数".to_owned());
        }
    }
    if let Some(font_size) = patch.get("fontSize") {
        let ok = is_integer_value(font_size)
            && matches!(numeric_value(font_size), Some(v) if (8.0..=32.0).contains(&v));
        if !ok {
            return Err("fontSize 必须是 8–32 的整数".to_owned());
        }
    }
    if let Some(context_size) = patch.get("contextSize") {
        let ok = is_integer_value(context_size)
            && matches!(numeric_value(context_size), Some(v) if (1024.0..=8192.0).contains(&v));
        if !ok {
            return Err("contextSize 必须是 1024–8192 的整数".to_owned());
        }
    }
    if let Some(context_slots) = patch.get("contextSlots") {
        let val = numeric_value(context_slots);
        if !is_integer_value(context_slots)
            || !matches!(val, Some(v) if (1.0..=8.0).contains(&v))
        {
            return Err("contextSlots 必须是 1–8 的整数".to_owned());
        }
    }
    if patch
        .get("device")
        .is_some_and(|device| !is_one_of(device, &["auto", "cpu", "igpu", "npu", "dgpu"]))
    {
        return Err("device 必须是 auto/cpu/igpu/npu/dgpu".to_owned());
    }
    if patch.get("model").is_some_and(|model| !model.is_string()) {
        return Err("model 必须是字符串（模型目录中的文件名；空串 = 清除覆盖、用包默认）".to_owned());
    }
    if let Some(page_keys) = patch.get("pageKeys") {
        let Some(obj) = page_keys.as_object() else {
            return Err("pageKeys 必须是对象".to_owned());
        };
        for name in ["commaPeriod", "minusEqual", "brackets", "pageUpDown"] {
            if obj.get(name).is_some_and(|field| !field.is_boolean()) {
                return Err(format!("pageKeys.{name} 必须是布尔值"));
            }
        }
    }
    Ok(())
}

fn settings_state_json<E: InferenceEngine + 'static>(state: &AppState<E>) -> Map<String, Value> {
    let settings = state.settings_hub.snapshot();
    let cfg = read_launch_config(&state.options.data_dir);
    let mut map = Map::new();
    map.insert(
        "settings".to_owned(),
        serde_json::to_value(&settings).unwrap_or(Value::Null),
    );
    map.insert(
        "deviceEnvPath".to_owned(),
        Value::String(state.session_env_path().to_string_lossy().into_owned()),
    );
    map.insert(
        "restartScriptPath".to_owned(),
        if cfg.ok {
            Value::String(cfg.script)
        } else {
            Value::Null
        },
    );
    map
}

fn sync_json(sync: &EnvSyncResult, restart_required: bool, cleared: Option<bool>) -> Value {
    let mut map = Map::new();
    map.insert(
        "path".to_owned(),
        if sync.path.is_empty() {
            Value::Null
        } else {
            Value::String(sync.path.clone())
        },
    );
    map.insert("written".to_owned(), Value::Bool(sync.written));
    map.insert("changed".to_owned(), Value::Bool(sync.changed));
    if let Some(c) = cleared {
        map.insert("cleared".to_owned(), Value::Bool(c));
    }
    map.insert("restartRequired".to_owned(), Value::Bool(restart_required));
    if !sync.error.is_empty() {
        map.insert("error".to_owned(), Value::String(sync.error.clone()));
    }
    Value::Object(map)
}

pub async fn get_status<E: InferenceEngine + 'static>(
    State(state): State<Arc<AppState<E>>>,
) -> Response {
    let st = Arc::clone(&state);
    let res = tokio::task::spawn_blocking(move || {
        let status = st.backend.status();
        let device = st.backend.device_info();
        (status, device)
    })
    .await;
    let Ok((status, device)) = res else {
        return json_error(StatusCode::INTERNAL_SERVER_ERROR, "状态读取失败");
    };
    json_response(
        StatusCode::OK,
        json!({
            "readyAt": status.ready_at,
            "userWordCount": status.user_word_count,
            "contextTokenCount": status.context_token_count,
            "lastCandidateCount": status.last_candidate_count,
            "ziCount": status.zi_count,
            "port": state.options.port,
            "url": state.options.url,
            "pid": std::process::id(),
            "instanceId": state.options.instance_id,
            "device": device_to_json(&device),
        }),
    )
}

pub async fn get_devices<E: InferenceEngine + 'static>(
    State(state): State<Arc<AppState<E>>>,
) -> Response {
    let st = Arc::clone(&state);
    let res = tokio::task::spawn_blocking(move || {
        let active = st.backend.device_info();
        (st.devices_provider)(&active)
    })
    .await;
    let Ok(devices) = res else {
        return json_error(StatusCode::INTERNAL_SERVER_ERROR, "设备枚举失败");
    };
    let arr: Vec<Value> = devices.iter().map(device_to_json).collect();
    json_response(StatusCode::OK, Value::Array(arr))
}

pub async fn get_models<E: InferenceEngine + 'static>(
    State(state): State<Arc<AppState<E>>>,
) -> Response {
    let st = Arc::clone(&state);
    let res = tokio::task::spawn_blocking(move || {
        let catalog = st.load_catalog();
        let package_env = st.package_env_path();
        let session_env = st.session_env_path();
        let current_path = st.current_model_path();
        let current_id = catalog.catalog_id_for_path(&current_path);
        let next = resolve_next_model(&catalog, package_env.as_deref(), Some(&session_env));
        let next_id = catalog.catalog_id_for_path(&next.path);

        let models: Vec<Value> = catalog
            .entries
            .iter()
            .map(|entry| {
                let is_current = current_id.as_deref() == Some(entry.id.as_str());
                json!({
                    "id": entry.id,
                    "name": entry.name,
                    "sizeBytes": entry.size_bytes,
                    "isDefault": entry.is_default,
                    "current": is_current,
                })
            })
            .collect();

        let mut body = Map::new();
        body.insert(
            "catalogDir".to_owned(),
            if catalog.dir.is_empty() {
                Value::Null
            } else {
                Value::String(catalog.dir)
            },
        );
        body.insert("models".to_owned(), Value::Array(models));
        body.insert(
            "defaultId".to_owned(),
            if catalog.default_id.is_empty() {
                Value::Null
            } else {
                Value::String(catalog.default_id)
            },
        );
        body.insert(
            "current".to_owned(),
            json!({
                "path": if current_path.is_empty() { Value::Null } else { Value::String(current_path) },
                "id": current_id.map(Value::String).unwrap_or(Value::Null),
            }),
        );
        body.insert(
            "next".to_owned(),
            json!({
                "path": if next.path.is_empty() { Value::Null } else { Value::String(next.path) },
                "id": next_id.map(Value::String).unwrap_or(Value::Null),
                "source": next.source.as_str(),
            }),
        );
        body.insert(
            "sessionEnvPath".to_owned(),
            Value::String(session_env.to_string_lossy().into_owned()),
        );
        body.insert(
            "packageEnvPath".to_owned(),
            Value::String(
                package_env
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_default(),
            ),
        );
        if !catalog.error.is_empty() {
            body.insert("error".to_owned(), Value::String(catalog.error));
        }
        Value::Object(body)
    })
    .await;
    match res {
        Ok(body) => json_response(StatusCode::OK, body),
        Err(_) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "模型目录读取失败"),
    }
}

pub async fn get_settings<E: InferenceEngine + 'static>(
    State(state): State<Arc<AppState<E>>>,
) -> Response {
    let st = Arc::clone(&state);
    let res = tokio::task::spawn_blocking(move || Value::Object(settings_state_json(&st))).await;
    match res {
        Ok(body) => json_response(StatusCode::OK, body),
        Err(_) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "设置读取失败"),
    }
}

pub async fn post_settings<E: InferenceEngine + 'static>(
    State(state): State<Arc<AppState<E>>>,
    body_bytes: axum::body::Bytes,
) -> Response {
    let patch_obj = match parse_json_object(&body_bytes) {
        Ok(obj) => obj,
        Err(resp) => return resp,
    };
    if let Err(err) = validate_settings_patch(&patch_obj) {
        return json_error(StatusCode::BAD_REQUEST, err);
    }

    let has_device = patch_obj.contains_key("device");
    let has_context =
        patch_obj.contains_key("contextSize") || patch_obj.contains_key("contextSlots");
    let has_model = patch_obj.contains_key("model");
    let wanted_model = field_string(&patch_obj, "model").to_owned();

    let patch: BackendSettingsPatch = match serde_json::from_value(Value::Object(patch_obj)) {
        Ok(p) => p,
        Err(err) => return json_error(StatusCode::BAD_REQUEST, err.to_string()),
    };

    let st = Arc::clone(&state);
    let res = tokio::task::spawn_blocking(move || -> Result<Value, (StatusCode, String)> {
        let model_catalog = if has_model && !wanted_model.is_empty() {
            let catalog = st.load_catalog();
            if !catalog.is_model_id(&wanted_model) {
                let message = if !catalog.error.is_empty() {
                    format!("model 必须是模型目录中的文件名：{}", catalog.error)
                } else {
                    let ids: Vec<&str> = catalog.entries.iter().map(|e| e.id.as_str()).collect();
                    format!("model 必须是模型目录中的文件名（可用：{}）", ids.join("、"))
                };
                return Err((StatusCode::BAD_REQUEST, message));
            }
            Some(catalog)
        } else {
            None
        };

        let snap = st
            .settings_hub
            .apply_backend_patch(&patch)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
        st.backend.apply_settings(&snap.backend);

        let mut body = settings_state_json(&st);
        let applied = snap.backend;

        if has_device {
            let dev_str = applied.device.as_str();
            let sync = sync_env_entries(&st.options.data_dir, &[("LLM_IME_DEVICE", dev_str)]);
            let active_kind = st.backend.device_info().kind;
            let pending = dev_str != "auto" && dev_str != active_kind.as_str();
            body.insert(
                "deviceSync".to_owned(),
                sync_json(&sync, sync.changed || pending, None),
            );
        }

        if has_context {
            let ctx_str = applied.context_size.to_string();
            let slots_str = applied.context_slots.to_string();
            let sync = sync_env_entries(
                &st.options.data_dir,
                &[("LLM_IME_CTX", &ctx_str), ("LLM_IME_SLOTS", &slots_str)],
            );
            let pending = applied.context_size != st.backend.context_size()
                || u32::from(applied.context_slots) != st.backend.context_slots();
            body.insert(
                "contextSync".to_owned(),
                sync_json(&sync, sync.changed || pending, None),
            );
        }

        if has_model {
            let sync = if applied.model.is_empty() {
                sync_env_removal(&st.options.data_dir, "LLM_IME_MODEL")
            } else {
                let full_path = model_catalog
                    .as_ref()
                    .and_then(|c| c.resolved_path_for_id(&applied.model))
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_else(|| {
                        let catalog_dir = model_catalog
                            .as_ref()
                            .map(|c| c.dir.clone())
                            .unwrap_or_default();
                        Path::new(&catalog_dir)
                            .join(&applied.model)
                            .to_string_lossy()
                            .into_owned()
                    });
                sync_env_entries(&st.options.data_dir, &[("LLM_IME_MODEL", &full_path)])
            };
            let current_path = st.current_model_path();
            let package_env = st.package_env_path();
            let next = resolve_next_model(
                &st.load_catalog(),
                package_env.as_deref(),
                Some(Path::new(&sync.path)),
            );
            let restart_required = sync.changed || !same_path_no_case(&next.path, &current_path);
            body.insert(
                "modelSync".to_owned(),
                sync_json(&sync, restart_required, Some(applied.model.is_empty())),
            );
        }

        Ok(Value::Object(body))
    })
    .await;

    match res {
        Ok(Ok(body)) => json_response(StatusCode::OK, body),
        Ok(Err((status, msg))) => json_error(status, msg),
        Err(_) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "设置保存失败"),
    }
}

pub async fn post_backend_restart<E: InferenceEngine + 'static>(
    State(state): State<Arc<AppState<E>>>,
) -> Response {
    let st = Arc::clone(&state);
    let res = tokio::task::spawn_blocking(move || -> Result<Value, (StatusCode, String)> {
        let cfg = read_launch_config(&st.options.data_dir);
        if !cfg.ok {
            return Err((
                StatusCode::CONFLICT,
                "未找到后端启动配置（runtime/backend-launch.txt）或启动脚本不存在，无法自动重启；请手动重启后端服务".to_owned(),
            ));
        }
        let settings = st.settings_hub.snapshot();
        let _ = sync_env_entries(
            &st.options.data_dir,
            &[("LLM_IME_DEVICE", settings.device.as_str())],
        );
        let ctx_str = settings.context_size.to_string();
        let slots_str = settings.context_slots.to_string();
        let _ = sync_env_entries(
            &st.options.data_dir,
            &[("LLM_IME_CTX", &ctx_str), ("LLM_IME_SLOTS", &slots_str)],
        );
        if !settings.model.is_empty() {
            let catalog = st.load_catalog();
            if let Some(resolved) = catalog.resolved_path_for_id(&settings.model) {
                let full_path = resolved.to_string_lossy().into_owned();
                let _ = sync_env_entries(&st.options.data_dir, &[("LLM_IME_MODEL", &full_path)]);
            }
        } else {
            let _ = sync_env_removal(&st.options.data_dir, "LLM_IME_MODEL");
        }
        let pipe = st
            .options
            .pipe_name
            .clone()
            .filter(|p| !p.is_empty())
            .or_else(|| {
                std::env::var("LLM_IME_PIPE")
                    .ok()
                    .filter(|p| !p.is_empty())
            })
            .unwrap_or_else(|| cfg.pipe.clone());

        let spawned = st
            .restart_spawner
            .as_ref()
            .map(|spawner| spawner(&cfg, &st.options.data_dir, &pipe))
            .unwrap_or(false);
        if !spawned {
            return Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("无法启动后端启动脚本：{}", cfg.script),
            ));
        }
        Ok(json!({
            "restarting": true,
            "scriptPath": cfg.script,
            "message": "后端正在按启动配置重启，请稍候刷新状态",
        }))
    })
    .await;

    match res {
        Ok(Ok(body)) => {
            state.schedule_quit();
            json_response(StatusCode::OK, body)
        }
        Ok(Err((status, msg))) => json_error(status, msg),
        Err(_) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "重启请求失败"),
    }
}

pub async fn post_quit_for_update<E: InferenceEngine + 'static>(
    State(state): State<Arc<AppState<E>>>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let spawn_param = query.get("spawn").map(String::as_str).unwrap_or("");
    let respawn = spawn_param.is_empty() || (spawn_param != "0" && spawn_param != "false");

    let relaunched = if respawn {
        let st = Arc::clone(&state);
        tokio::task::spawn_blocking(move || {
            let cfg = read_launch_config(&st.options.data_dir);
            if !cfg.ok {
                return false;
            }
            let pipe = st
                .options
                .pipe_name
                .clone()
                .filter(|p| !p.is_empty())
                .or_else(|| {
                    std::env::var("LLM_IME_PIPE")
                        .ok()
                        .filter(|p| !p.is_empty())
                })
                .unwrap_or_else(|| cfg.pipe.clone());
            st.restart_spawner
                .as_ref()
                .map(|spawner| spawner(&cfg, &st.options.data_dir, &pipe))
                .unwrap_or(false)
        })
        .await
        .unwrap_or(false)
    } else {
        false
    };

    state.schedule_quit();
    json_response(
        StatusCode::OK,
        json!({
            "quitting": true,
            "spawn": respawn,
            "relaunched": relaunched,
        }),
    )
}

pub(crate) fn ranked_candidates_to_json(cands: &[RankedCandidate]) -> Value {
    let items: Vec<Value> = cands
        .iter()
        .map(|c| {
            let mut map = Map::new();
            map.insert("word".to_owned(), Value::String(c.word.clone()));
            map.insert("score".to_owned(), json!(c.score));
            map.insert("pinyin".to_owned(), json!(c.pinyin));
            map.insert("remainkeys".to_owned(), json!(c.remain_keys));
            map.insert("preedit".to_owned(), Value::String(c.preedit.clone()));
            map.insert("consumedkeys".to_owned(), json!(c.consumed_keys));
            if let Some(p) = c.model_prob {
                map.insert("modelProb".to_owned(), json!(p));
            }
            if c.model_sentence {
                map.insert("modelSentence".to_owned(), Value::Bool(true));
            }
            Value::Object(map)
        })
        .collect();
    json!({ "candidates": items })
}

pub async fn post_candidates<E: InferenceEngine + 'static>(
    State(state): State<Arc<AppState<E>>>,
    body_bytes: axum::body::Bytes,
) -> Response {
    let obj = match parse_json_object(&body_bytes) {
        Ok(o) => o,
        Err(resp) => return resp,
    };
    let keys = field_string(&obj, "keys").to_owned();
    let st = Arc::clone(&state);
    let res = tokio::task::spawn_blocking(move || st.backend.candidates_full("", &keys)).await;
    match res {
        Ok(cands) => json_response(StatusCode::OK, ranked_candidates_to_json(&cands)),
        Err(_) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "候选生成失败"),
    }
}

pub async fn post_commit<E: InferenceEngine + 'static>(
    State(state): State<Arc<AppState<E>>>,
    body_bytes: axum::body::Bytes,
) -> Response {
    let obj = match parse_json_object(&body_bytes) {
        Ok(o) => o,
        Err(resp) => return resp,
    };
    let text = field_string(&obj, "text").to_owned();
    if text.is_empty() {
        return json_error(StatusCode::BAD_REQUEST, "未提供文本内容");
    }
    let is_new = field_bool(&obj, "new", true);
    let update = field_bool(&obj, "update", false);
    let learn = field_bool(&obj, "learn", true);
    let st = Arc::clone(&state);
    let res = tokio::task::spawn_blocking(move || {
        st.backend.commit(CommitReq {
            session_id: String::new(),
            text,
            is_new,
            update,
            learn,
        })
    })
    .await;
    match res {
        Ok(outcome) => json_response(
            StatusCode::OK,
            json!({
                "message": "文本提交成功",
                "committedText": outcome.committed_text,
            }),
        ),
        Err(_) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "提交失败"),
    }
}

pub async fn get_userdata<E: InferenceEngine + 'static>(
    State(state): State<Arc<AppState<E>>>,
) -> Response {
    let st = Arc::clone(&state);
    let res = tokio::task::spawn_blocking(move || st.backend.user_data()).await;
    match res {
        Ok(data) => json_response(
            StatusCode::OK,
            serde_json::to_value(data).unwrap_or(Value::Null),
        ),
        Err(_) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "用户数据读取失败"),
    }
}

pub async fn get_context<E: InferenceEngine + 'static>(
    State(state): State<Arc<AppState<E>>>,
) -> Response {
    let st = Arc::clone(&state);
    let res = tokio::task::spawn_blocking(move || st.backend.context_snapshot()).await;
    match res {
        Ok(ctx) => json_response(
            StatusCode::OK,
            serde_json::to_value(ctx).unwrap_or(Value::Null),
        ),
        Err(_) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "上下文读取失败"),
    }
}

pub async fn get_inputlog<E: InferenceEngine + 'static>(
    State(state): State<Arc<AppState<E>>>,
) -> Response {
    let st = Arc::clone(&state);
    let res = tokio::task::spawn_blocking(move || st.backend.input_log()).await;
    match res {
        Ok(log) => json_response(
            StatusCode::OK,
            serde_json::to_value(log).unwrap_or(Value::Null),
        ),
        Err(_) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "输入日志读取失败"),
    }
}

pub async fn post_learntext<E: InferenceEngine + 'static>(
    State(state): State<Arc<AppState<E>>>,
    body_bytes: axum::body::Bytes,
) -> Response {
    let obj = match parse_json_object(&body_bytes) {
        Ok(o) => o,
        Err(resp) => return resp,
    };
    let text = field_string(&obj, "text").to_owned();
    let st = Arc::clone(&state);
    let res = tokio::task::spawn_blocking(move || {
        st.backend.commit(CommitReq {
            session_id: String::new(),
            text,
            is_new: true,
            update: true,
            learn: true,
        });
    })
    .await;
    match res {
        Ok(()) => json_response(StatusCode::OK, json!({ "message": "文本提交成功" })),
        Err(_) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "学习文本失败"),
    }
}

fn content_type_for(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("js") | Some("mjs") => "application/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("html") | Some("htm") => "text/html; charset=utf-8",
        Some("json") => "application/json; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("ico") => "image/x-icon",
        Some("wasm") => "application/wasm",
        _ => "application/octet-stream",
    }
}

pub async fn get_asset<E: InferenceEngine + 'static>(
    State(state): State<Arc<AppState<E>>>,
    AxumPath(rel): AxumPath<String>,
) -> Response {
    if rel.is_empty() || rel.contains('\\') || rel.contains('\0') {
        return StatusCode::NOT_FOUND.into_response();
    }
    let rel_path = Path::new(&rel);
    for comp in rel_path.components() {
        match comp {
            Component::Normal(_) => {}
            _ => return StatusCode::NOT_FOUND.into_response(),
        }
    }
    let target = state.options.web_dist.join("assets").join(rel_path);
    let mime = content_type_for(&target);
    let res = tokio::task::spawn_blocking(move || std::fs::read(&target)).await;
    match res {
        Ok(Ok(bytes)) => {
            let mut resp = Response::new(Body::from(bytes));
            *resp.status_mut() = StatusCode::OK;
            resp.headers_mut()
                .insert(CONTENT_TYPE, HeaderValue::from_static(mime));
            resp
        }
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

pub async fn get_index_fallback<E: InferenceEngine + 'static>(
    State(state): State<Arc<AppState<E>>>,
) -> Response {
    let index = state.options.web_dist.join("index.html");
    let res = tokio::task::spawn_blocking(move || std::fs::read_to_string(&index)).await;
    match res {
        Ok(Ok(html)) => {
            let mut resp = Response::new(Body::from(html));
            *resp.status_mut() = StatusCode::OK;
            resp.headers_mut().insert(
                CONTENT_TYPE,
                HeaderValue::from_static("text/html; charset=utf-8"),
            );
            resp
        }
        _ => {
            let mut resp = Response::new(Body::from(
                "Web UI not built. Run `pnpm --filter web build` in llm-ime first.",
            ));
            *resp.status_mut() = StatusCode::SERVICE_UNAVAILABLE;
            resp.headers_mut().insert(
                CONTENT_TYPE,
                HeaderValue::from_static("text/plain; charset=utf-8"),
            );
            resp
        }
    }
}
