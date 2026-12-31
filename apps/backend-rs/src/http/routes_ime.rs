use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::Response;
use llm_ime_be_core::{CommitReq, InferenceEngine};
use serde_json::{json, Value};

use crate::http::routes_admin::{
    field_bool, field_string, json_error, json_response, parse_json_object,
    ranked_candidates_to_json,
};
use crate::http::state::{now_ms, AppState};

fn require_session_id(obj: &serde_json::Map<String, Value>) -> Result<String, Response> {
    let sid = field_string(obj, "sessionId");
    if sid.is_empty() {
        return Err(json_error(StatusCode::BAD_REQUEST, "sessionId 必填"));
    }
    Ok(sid.to_owned())
}

pub async fn post_ime_session<E: InferenceEngine + 'static>(
    State(state): State<Arc<AppState<E>>>,
    body_bytes: axum::body::Bytes,
) -> Response {
    let obj = match parse_json_object(&body_bytes) {
        Ok(o) => o,
        Err(resp) => return resp,
    };
    let session_id = field_string(&obj, "sessionId").to_owned();
    let st = Arc::clone(&state);
    let res = tokio::task::spawn_blocking(move || st.backend.activate_session(&session_id)).await;
    match res {
        Ok(session) => json_response(
            StatusCode::OK,
            json!({
                "sessionId": session.id,
                "created": session.created,
                "expiresAt": Value::Null,
            }),
        ),
        Err(_) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "会话激活失败"),
    }
}

pub async fn post_ime_warmup<E: InferenceEngine + 'static>(
    State(state): State<Arc<AppState<E>>>,
    body_bytes: axum::body::Bytes,
) -> Response {
    let obj = match parse_json_object(&body_bytes) {
        Ok(o) => o,
        Err(resp) => return resp,
    };
    let session_id = field_string(&obj, "sessionId").to_owned();
    let started = now_ms();
    let st = Arc::clone(&state);
    let res = tokio::task::spawn_blocking(move || {
        let session = st.backend.activate_session(&session_id);
        let active = st.backend.active_session_id();
        let count = st.backend.session_count();
        (session, active, count)
    })
    .await;
    match res {
        Ok((session, active_session_id, session_count)) => {
            let total_ms = now_ms().saturating_sub(started) as f64;
            json_response(
                StatusCode::OK,
                json!({
                    "sessionId": session.id,
                    "created": session.created,
                    "activated": session.activated,
                    "restoredFromSnapshot": session.from_snapshot,
                    "tookMs": session.took_ms,
                    "totalMs": total_ms,
                    "activeSessionId": active_session_id,
                    "sessionCount": session_count,
                    "expiresAt": Value::Null,
                }),
            )
        }
        Err(_) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "会话预热失败"),
    }
}

pub async fn post_ime_candidates<E: InferenceEngine + 'static>(
    State(state): State<Arc<AppState<E>>>,
    body_bytes: axum::body::Bytes,
) -> Response {
    let obj = match parse_json_object(&body_bytes) {
        Ok(o) => o,
        Err(resp) => return resp,
    };
    let session_id = match require_session_id(&obj) {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    let keys = field_string(&obj, "keys").to_owned();
    let st = Arc::clone(&state);
    let res =
        tokio::task::spawn_blocking(move || st.backend.candidates_full(&session_id, &keys)).await;
    match res {
        Ok(cands) => json_response(StatusCode::OK, ranked_candidates_to_json(&cands)),
        Err(_) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "候选生成失败"),
    }
}

pub async fn post_ime_commit<E: InferenceEngine + 'static>(
    State(state): State<Arc<AppState<E>>>,
    body_bytes: axum::body::Bytes,
) -> Response {
    let obj = match parse_json_object(&body_bytes) {
        Ok(o) => o,
        Err(resp) => return resp,
    };
    let session_id = match require_session_id(&obj) {
        Ok(s) => s,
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
            session_id,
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

pub async fn post_ime_reset<E: InferenceEngine + 'static>(
    State(state): State<Arc<AppState<E>>>,
    body_bytes: axum::body::Bytes,
) -> Response {
    let obj = match parse_json_object(&body_bytes) {
        Ok(o) => o,
        Err(resp) => return resp,
    };
    let session_id = match require_session_id(&obj) {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    let st = Arc::clone(&state);
    let res = tokio::task::spawn_blocking(move || {
        let _ = st.backend.reset_session(&session_id);
    })
    .await;
    match res {
        Ok(()) => json_response(StatusCode::OK, json!({ "message": "输入会话已重置" })),
        Err(_) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "会话重置失败"),
    }
}

pub async fn get_ime_health<E: InferenceEngine + 'static>(
    State(state): State<Arc<AppState<E>>>,
) -> Response {
    let st = Arc::clone(&state);
    let res = tokio::task::spawn_blocking(move || {
        let active = st.backend.active_session_id();
        let count = st.backend.session_count();
        let ttl = st.session_ttl_ms();
        (active, count, ttl)
    })
    .await;
    match res {
        Ok((active_session_id, session_count, session_ttl_ms)) => json_response(
            StatusCode::OK,
            json!({
                "status": "ok",
                "activeSessionId": active_session_id,
                "sessionCount": session_count,
                "sessionTtlMs": session_ttl_ms,
            }),
        ),
        Err(_) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "健康检查失败"),
    }
}
