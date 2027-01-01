use std::collections::HashMap;
use std::io;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use llm_ime_be_core::{BackendCore, CancelToken, CommitReq, InferenceEngine};
use llm_ime_proto::{
    decode_lim2_header, decode_lim2_payload, encode_lim2_frame, ClientFrame, ClientMsg, RpcError,
    RpcErrorCode, ServerFrame, ServerPush, ServerResp, LIM2_PROTO_VERSION,
};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::mpsc;

use crate::http::SettingsHub;
use crate::pipe::security::ClientTrust;

const RESPONSE_CHANNEL_CAPACITY: usize = 64;
const MAX_SESSION_CANCEL_ENTRIES: usize = 256;

fn normalize_session_id(raw: &str) -> &str {
    if raw.is_empty() {
        "default"
    } else {
        raw
    }
}

struct WatermarkEntry {
    watermark: Arc<AtomicU64>,
    last_touch: u64,
}

#[derive(Default)]
struct CancelMapInner {
    clock: u64,
    entries: HashMap<String, WatermarkEntry>,
}

/// Shared per-session generation cancellation watermark map for in-band `CancelGeneration`.
///
/// Bounded to `MAX_SESSION_CANCEL_ENTRIES` (`256`) via LRU eviction that prefers entries with
/// `Arc::strong_count == 1` (no in-flight `CancelToken` holders), preventing unbounded growth
/// across ephemeral `tsf-{pid}-{addr:x}` desktop sessions while never orphaning active queries.
#[derive(Default)]
pub struct SessionCancelMap {
    inner: Mutex<CancelMapInner>,
}

impl SessionCancelMap {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entries
            .len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn watermark_for(&self, session_id: &str) -> Arc<AtomicU64> {
        let key = normalize_session_id(session_id);
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.clock = guard.clock.saturating_add(1);
        let touch = guard.clock;
        if let Some(existing) = guard.entries.get_mut(key) {
            existing.last_touch = touch;
            return Arc::clone(&existing.watermark);
        }
        while guard.entries.len() >= MAX_SESSION_CANCEL_ENTRIES {
            let victim = guard
                .entries
                .iter()
                .filter(|(_, e)| Arc::strong_count(&e.watermark) == 1)
                .min_by_key(|(k, e)| (e.last_touch, k.as_str()))
                .or_else(|| {
                    guard
                        .entries
                        .iter()
                        .min_by_key(|(k, e)| (e.last_touch, k.as_str()))
                })
                .map(|(k, _)| k.clone());
            match victim {
                Some(v) => {
                    guard.entries.remove(&v);
                }
                None => break,
            }
        }
        let wm = Arc::new(AtomicU64::new(0));
        guard.entries.insert(
            key.to_owned(),
            WatermarkEntry {
                watermark: Arc::clone(&wm),
                last_touch: touch,
            },
        );
        wm
    }

    pub fn advance_watermark(&self, session_id: &str, up_to_generation: u64) {
        let wm = self.watermark_for(session_id);
        wm.fetch_max(up_to_generation, Ordering::Release);
    }
}

struct DisconnectGuard(Arc<AtomicBool>);

impl Drop for DisconnectGuard {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

async fn write_lim2_frame<W: AsyncWrite + Unpin>(
    writer: &mut W,
    frame: &ServerFrame,
) -> io::Result<()> {
    let encoded = encode_lim2_frame(frame)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
    writer.write_all(&encoded).await?;
    writer.flush().await
}

fn permission_denied(op: &str) -> RpcError {
    RpcError {
        code: RpcErrorCode::PermissionDenied,
        message: format!("permission denied: {op} requires MediumOrHigher integrity"),
    }
}

async fn send_response(
    tx: &mpsc::Sender<ServerFrame>,
    req_id: u64,
    settings_epoch: u64,
    result: Result<ServerResp, RpcError>,
) -> bool {
    tx.send(ServerFrame::Response {
        req_id,
        settings_epoch,
        result,
    })
    .await
    .is_ok()
}

/// Serves a single pure-`LIM2` full-duplex connection over generic async reader/writer halves,
/// resolving [`ClientTrust`] lazily immediately after the first frame header bytes are read.
///
/// On Windows, `ImpersonateNamedPipeClient` fails with `ERROR_CANNOT_IMPERSONATE` (1368) until
/// at least one `ReadFile` succeeds on the named pipe, so trust evaluation must be deferred
/// until after the first `read_exact` completes.
///
/// No `LIM1`, MessagePack, or line-JSON fallback exists. Non-`LIM2` headers close the
/// connection immediately.
///
/// Backpressure & coalescing: settings pushes are delivered via `tokio::sync::watch` inside
/// this connection's own writer task, so a stalled client can never block `SettingsHub` or
/// other connections and receives only the latest coalesced snapshot when it resumes reading.
pub async fn serve_lim2_connection_with_trust_fn<E, R, W, F>(
    mut reader: R,
    mut writer: W,
    trust_fn: F,
    core: Arc<BackendCore<E>>,
    settings_hub: Arc<SettingsHub>,
    cancel_map: Arc<SessionCancelMap>,
) where
    E: InferenceEngine + 'static,
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
    F: FnOnce() -> ClientTrust + Send + 'static,
{
    let disconnected = Arc::new(AtomicBool::new(false));
    let _disconnect_guard = DisconnectGuard(Arc::clone(&disconnected));

    let (resp_tx, mut resp_rx) = mpsc::channel::<ServerFrame>(RESPONSE_CHANNEL_CAPACITY);
    let mut settings_rx = settings_hub.subscribe();
    let mut last_sent_epoch = settings_rx.borrow_and_update().epoch;

    let writer_task = tokio::spawn(async move {
        loop {
            tokio::select! {
                biased;
                maybe_resp = resp_rx.recv() => {
                    match maybe_resp {
                        Some(frame) => {
                            if write_lim2_frame(&mut writer, &frame).await.is_err() {
                                break;
                            }
                        }
                        None => break,
                    }
                }
                changed = settings_rx.changed() => {
                    if changed.is_err() {
                        break;
                    }
                    let snap = settings_rx.borrow_and_update().clone();
                    if snap.epoch <= last_sent_epoch {
                        continue;
                    }
                    last_sent_epoch = snap.epoch;
                    let push = ServerFrame::Push(ServerPush::SettingsChanged {
                        settings_epoch: snap.epoch,
                        settings: snap.frontend,
                    });
                    if write_lim2_frame(&mut writer, &push).await.is_err() {
                        break;
                    }
                }
            }
        }
    });

    let mut trust_fn = Some(trust_fn);
    let mut trust = ClientTrust::LowOrAppContainer;

    loop {
        let mut hdr = [0u8; 8];
        if reader.read_exact(&mut hdr).await.is_err() {
            break;
        }
        if let Some(resolve_trust) = trust_fn.take() {
            trust = resolve_trust();
        }
        let payload_len = match decode_lim2_header(hdr) {
            Ok(len) => len,
            Err(_) => break,
        };
        let mut payload = vec![0u8; payload_len];
        if reader.read_exact(&mut payload).await.is_err() {
            break;
        }
        let frame: ClientFrame = match decode_lim2_payload(&payload) {
            Ok(f) => f,
            Err(_) => break,
        };

        let req_id = frame.req_id;
        match frame.msg {
            ClientMsg::Hello {
                proto_ver,
                session_id,
                warmup,
            } => {
                let epoch = settings_hub.current_epoch();
                if proto_ver != LIM2_PROTO_VERSION {
                    let err = RpcError {
                        code: RpcErrorCode::VersionMismatch,
                        message: format!(
                            "unsupported LIM2 protocol version {proto_ver}, expected {LIM2_PROTO_VERSION}"
                        ),
                    };
                    if !send_response(&resp_tx, req_id, epoch, Err(err)).await {
                        break;
                    }
                    continue;
                }
                let normalized_sid = normalize_session_id(&session_id).to_owned();
                if warmup {
                    let core_c = Arc::clone(&core);
                    let sid = normalized_sid.clone();
                    let _ = tokio::task::spawn_blocking(move || {
                        core_c.activate_session(&sid);
                    })
                    .await;
                }
                let settings = settings_hub.snapshot().to_frontend_settings();
                let epoch = settings_hub.current_epoch();
                let resp = ServerResp::Welcome {
                    proto_ver: LIM2_PROTO_VERSION,
                    session_id: normalized_sid,
                    settings,
                };
                if !send_response(&resp_tx, req_id, epoch, Ok(resp)).await {
                    break;
                }
            }
            ClientMsg::CancelGeneration {
                session_id,
                up_to_generation,
            } => {
                // Processed inline on the reader task so it preempts any in-flight QueryCandidates.
                cancel_map.advance_watermark(&session_id, up_to_generation);
                let epoch = settings_hub.current_epoch();
                if !send_response(&resp_tx, req_id, epoch, Ok(ServerResp::Ack)).await {
                    break;
                }
            }
            ClientMsg::QueryCandidates {
                session_id,
                generation,
                raw_keys,
                limit,
            } => {
                let core_c = Arc::clone(&core);
                let hub_c = Arc::clone(&settings_hub);
                let tx_c = resp_tx.clone();
                let watermark = cancel_map.watermark_for(&session_id);
                let disc_c = Arc::clone(&disconnected);
                tokio::spawn(async move {
                    let token = CancelToken::new(watermark, generation, disc_c);
                    let outcome = tokio::task::spawn_blocking(move || {
                        core_c.query_candidates_wire(&session_id, &raw_keys, limit, Some(&token))
                    })
                    .await;
                    let epoch = hub_c.current_epoch();
                    let result = match outcome {
                        Ok(Ok(Some((items, total, punct_style)))) => Ok(ServerResp::Candidates {
                            generation,
                            total,
                            items,
                            punct_style,
                        }),
                        Ok(Ok(None)) => Ok(ServerResp::Cancelled { generation }),
                        Ok(Err(err)) => Err(RpcError {
                            code: RpcErrorCode::EngineFailure,
                            message: err.to_string(),
                        }),
                        Err(join_err) => Err(RpcError {
                            code: RpcErrorCode::Internal,
                            message: format!("query task failed: {join_err}"),
                        }),
                    };
                    let _ = send_response(&tx_c, req_id, epoch, result).await;
                });
            }
            ClientMsg::Commit {
                session_id,
                text,
                is_new,
                update,
                learn,
            } => {
                // Processed inline on the reader loop (still transactional on disconnect since
                // `spawn_blocking` runs to completion with `cancel = None`) so pipelined
                // `Commit -> QueryCandidates` or `Commit -> Hello(warmup)` strictly preserve
                // commit-before-query causality on `core_mu`.
                let core_c = Arc::clone(&core);
                let outcome = tokio::task::spawn_blocking(move || {
                    core_c.commit(CommitReq {
                        session_id,
                        text,
                        is_new,
                        update,
                        learn,
                    })
                })
                .await;
                let epoch = settings_hub.current_epoch();
                let result = match outcome {
                    Ok(o) => Ok(ServerResp::Committed {
                        committed_text: o.committed_text,
                        punct_style: o.punct_style,
                    }),
                    Err(join_err) => Err(RpcError {
                        code: RpcErrorCode::Internal,
                        message: format!("commit task failed: {join_err}"),
                    }),
                };
                if !send_response(&resp_tx, req_id, epoch, result).await {
                    break;
                }
            }
            ClientMsg::ResetSession { session_id } => {
                let epoch = settings_hub.current_epoch();
                if trust == ClientTrust::LowOrAppContainer {
                    let err = permission_denied("ResetSession");
                    if !send_response(&resp_tx, req_id, epoch, Err(err)).await {
                        break;
                    }
                    continue;
                }
                let core_c = Arc::clone(&core);
                let res = tokio::task::spawn_blocking(move || {
                    let _ = core_c.reset_session(&session_id);
                })
                .await;
                let result = match res {
                    Ok(()) => Ok(ServerResp::Ack),
                    Err(join_err) => Err(RpcError {
                        code: RpcErrorCode::Internal,
                        message: format!("reset task failed: {join_err}"),
                    }),
                };
                if !send_response(&resp_tx, req_id, epoch, result).await {
                    break;
                }
            }
            ClientMsg::GetSettings => {
                let epoch = settings_hub.current_epoch();
                let settings = settings_hub.snapshot().to_frontend_settings();
                if !send_response(&resp_tx, req_id, epoch, Ok(ServerResp::Settings(settings))).await
                {
                    break;
                }
            }
            ClientMsg::PatchSettings(patch) => {
                let epoch = settings_hub.current_epoch();
                if trust == ClientTrust::LowOrAppContainer {
                    let err = permission_denied("PatchSettings");
                    if !send_response(&resp_tx, req_id, epoch, Err(err)).await {
                        break;
                    }
                    continue;
                }
                match settings_hub.apply_frontend_patch(&patch) {
                    Ok(snap) => {
                        core.apply_settings(&snap.backend);
                        if !send_response(
                            &resp_tx,
                            req_id,
                            snap.epoch,
                            Ok(ServerResp::Settings(snap.frontend)),
                        )
                        .await
                        {
                            break;
                        }
                    }
                    Err(msg) => {
                        let err = RpcError {
                            code: RpcErrorCode::InvalidSettingsPatch,
                            message: msg,
                        };
                        if !send_response(&resp_tx, req_id, epoch, Err(err)).await {
                            break;
                        }
                    }
                }
            }
            ClientMsg::Ping => {
                let epoch = settings_hub.current_epoch();
                if !send_response(&resp_tx, req_id, epoch, Ok(ServerResp::Ack)).await {
                    break;
                }
            }
        }
    }

    // Signal EOF immediately to any in-flight QueryCandidates decodes.
    disconnected.store(true, Ordering::Release);
    drop(resp_tx);
    // Abort the writer task so a stalled client cannot keep the task alive after EOF.
    writer_task.abort();
    let _ = writer_task.await;
}

#[cfg(windows)]
mod win_listener {
    use std::io;
    use std::os::windows::io::AsRawHandle;
    use std::sync::Arc;

    use llm_ime_be_core::{BackendCore, InferenceEngine};
    use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};

    use crate::http::SettingsHub;
    use crate::pipe::security::{build_lim2_pipe_security_descriptor, determine_client_trust};
    use crate::pipe::server::{serve_lim2_connection_with_trust_fn, SessionCancelMap};

    const PIPE_BUFFER_BYTES: u32 = 64 * 1024;

    /// Creates a `LIM2` Windows named-pipe server instance secured with the
    /// `S-1-15-2-1` + `LW` security descriptor (zero `WD` ACE).
    pub fn create_lim2_pipe_server(
        pipe_name: &str,
        first_instance: bool,
    ) -> io::Result<NamedPipeServer> {
        let sd = build_lim2_pipe_security_descriptor()?;
        let mut sa = sd.as_security_attributes();
        unsafe {
            ServerOptions::new()
                .first_pipe_instance(first_instance)
                .reject_remote_clients(true)
                .in_buffer_size(PIPE_BUFFER_BYTES)
                .out_buffer_size(PIPE_BUFFER_BYTES)
                .create_with_security_attributes_raw(
                    pipe_name,
                    std::ptr::addr_of_mut!(sa).cast(),
                )
        }
    }

    /// Runs the accept loop starting from an already-bound first-instance pipe server.
    ///
    /// Client impersonation (`determine_client_trust`) is intentionally deferred until
    /// after the first frame header bytes are read from the pipe, because Windows returns
    /// `ERROR_CANNOT_IMPERSONATE` (1368) before the first `ReadFile`.
    pub async fn run_lim2_pipe_listener<E: InferenceEngine + 'static>(
        pipe_name: String,
        mut server: NamedPipeServer,
        core: Arc<BackendCore<E>>,
        settings_hub: Arc<SettingsHub>,
        cancel_map: Arc<SessionCancelMap>,
    ) -> io::Result<()> {
        loop {
            server.connect().await?;
            let connected = server;
            let next = create_lim2_pipe_server(&pipe_name, false)?;
            server = next;

            // The split reader/writer hold Arc<NamedPipeServer> alive for the full connection,
            // and trust_fn runs inside the reader loop immediately after the first read_exact.
            let raw_pipe_handle = connected.as_raw_handle() as isize;
            let (reader, writer) = tokio::io::split(connected);
            let core_c = Arc::clone(&core);
            let hub_c = Arc::clone(&settings_hub);
            let cancel_c = Arc::clone(&cancel_map);
            tokio::spawn(serve_lim2_connection_with_trust_fn(
                reader,
                writer,
                move || determine_client_trust(raw_pipe_handle as *mut _),
                core_c,
                hub_c,
                cancel_c,
            ));
        }
    }
}

#[cfg(windows)]
pub use win_listener::{create_lim2_pipe_server, run_lim2_pipe_listener};

/// Thin wrapper over [`serve_lim2_connection_with_trust_fn`] for callers with a precomputed
/// [`ClientTrust`] (such as cross-platform `tokio::io::duplex` tests).
pub async fn serve_lim2_connection<E, R, W>(
    reader: R,
    writer: W,
    trust: ClientTrust,
    core: Arc<BackendCore<E>>,
    settings_hub: Arc<SettingsHub>,
    cancel_map: Arc<SessionCancelMap>,
) where
    E: InferenceEngine + 'static,
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    serve_lim2_connection_with_trust_fn(reader, writer, move || trust, core, settings_hub, cancel_map)
        .await;
}
