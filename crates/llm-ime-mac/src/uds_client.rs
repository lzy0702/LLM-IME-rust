use std::collections::{HashMap, VecDeque};
use std::io::{ErrorKind, Read, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use llm_ime_fe_core::{Candidate, merge_inline_symbol_candidates};
use llm_ime_proto::{
    ClientFrame, ClientMsg, FrontendSettings, FrontendSettingsPatch, LIM2_PROTO_VERSION,
    PunctStyle, RpcErrorCode, ServerFrame, ServerPush, ServerResp, decode_lim2_header,
    decode_lim2_payload, encode_lim2_frame,
};

const READER_POLL_TIMEOUT: Duration = Duration::from_millis(100);
const WRITER_POLL_TIMEOUT: Duration = Duration::from_millis(50);
const INITIAL_RECONNECT_BACKOFF: Duration = Duration::from_millis(20);
const MAX_RECONNECT_BACKOFF: Duration = Duration::from_millis(500);

/// Returns the current wall-clock Unix epoch timestamp in milliseconds.
pub fn current_unix_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

/// Maps per-process local generation numbers into a globally monotonic wire generation space
/// seeded with `(unix_epoch_ms << 20)` so frontend restarts never collide with warm backend
/// `SessionCancelMap` watermarks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WireGenMapper {
    base: u64,
}

impl WireGenMapper {
    pub fn new(unix_epoch_ms: u64) -> Self {
        Self {
            base: unix_epoch_ms << 20,
        }
    }

    pub fn base(&self) -> u64 {
        self.base
    }

    pub fn to_wire(&self, local_gen: u64) -> u64 {
        self.base.saturating_add(local_gen)
    }

    pub fn to_local(&self, wire_gen: u64) -> Option<u64> {
        wire_gen.checked_sub(self.base).filter(|&g| g > 0)
    }
}

#[derive(Debug, Clone)]
pub enum MacWorkerCommand {
    Hello {
        session_id: String,
        warmup: bool,
    },
    QueryCandidates {
        session_id: String,
        generation: u64,
        raw_keys: String,
        limit: u16,
    },
    CancelGeneration {
        session_id: String,
        up_to_generation: u64,
    },
    Commit {
        session_id: String,
        text: String,
        is_new: bool,
        update: bool,
        learn: bool,
    },
    ResetSession {
        session_id: String,
    },
    GetSettings,
    PatchSettings(FrontendSettingsPatch),
    Ping,
    Shutdown,
}

/// Thread-safe FIFO command queue for the UDS worker thread.
#[derive(Debug, Default)]
pub struct MacCommandQueue {
    inner: Mutex<VecDeque<MacWorkerCommand>>,
    notify: Condvar,
}

impl MacCommandQueue {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&self, cmd: MacWorkerCommand) {
        let mut guard = match self.inner.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.push_back(cmd);
        self.notify.notify_one();
    }

    pub fn pop_timeout(&self, timeout: Duration) -> Option<MacWorkerCommand> {
        let mut guard = match self.inner.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        if let Some(cmd) = guard.pop_front() {
            return Some(cmd);
        }
        let (mut guard, _) = match self.notify.wait_timeout(guard, timeout) {
            Ok(r) => r,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.pop_front()
    }

    pub fn is_empty(&self) -> bool {
        let guard = match self.inner.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.is_empty()
    }
}

#[derive(Debug, Clone)]
pub enum UdsWorkerEvent {
    Connected {
        session_id: String,
        settings: FrontendSettings,
        settings_epoch: u64,
    },
    Disconnected,
    Candidates {
        session_id: String,
        generation: u64,
        total: u32,
        items: Vec<Candidate>,
        punct_style: PunctStyle,
        settings_epoch: u64,
    },
    Cancelled {
        session_id: String,
        generation: u64,
    },
    Committed {
        session_id: String,
        committed_text: Option<String>,
        punct_style: PunctStyle,
    },
    SettingsUpdated {
        settings_epoch: u64,
        settings: FrontendSettings,
    },
    PingOk,
    Ack,
    Error {
        code: Option<RpcErrorCode>,
        message: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReqKind {
    Hello,
    QueryCandidates,
    CancelGeneration,
    Commit,
    ResetSession,
    GetSettings,
    PatchSettings,
    Ping,
}

#[derive(Debug, Clone)]
struct PendingReq {
    kind: ReqKind,
    session_id: String,
    raw_keys: String,
}

struct ConnState {
    pending: Mutex<HashMap<u64, PendingReq>>,
    in_flight: Mutex<Option<(String, u64)>>,
    reader_done: AtomicBool,
    reader_stop: AtomicBool,
}

impl ConnState {
    fn new() -> Self {
        Self {
            pending: Mutex::new(HashMap::new()),
            in_flight: Mutex::new(None),
            reader_done: AtomicBool::new(false),
            reader_stop: AtomicBool::new(false),
        }
    }

    fn clear_in_flight_if_matches(&self, session_id: &str, wire_gen: u64) {
        let mut guard = match self.in_flight.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        if matches!(guard.as_ref(), Some((sid, g)) if sid == session_id && *g == wire_gen) {
            *guard = None;
        }
    }

    fn take_in_flight(&self) -> Option<(String, u64)> {
        let mut guard = match self.in_flight.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        guard.take()
    }

    fn set_in_flight(&self, session_id: String, wire_gen: u64) {
        let mut guard = match self.in_flight.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        *guard = Some((session_id, wire_gen));
    }

    fn insert_pending(&self, req_id: u64, req: PendingReq) {
        let mut guard = match self.pending.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        guard.insert(req_id, req);
    }

    fn remove_pending(&self, req_id: u64) -> Option<PendingReq> {
        let mut guard = match self.pending.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        guard.remove(&req_id)
    }
}

type EventCallback = Arc<dyn Fn(UdsWorkerEvent) + Send + Sync + 'static>;

fn write_client_frame(stream: &mut UnixStream, req_id: u64, msg: ClientMsg) -> std::io::Result<()> {
    let frame = ClientFrame { req_id, msg };
    let bytes = encode_lim2_frame(&frame)
        .map_err(|e| std::io::Error::new(ErrorKind::InvalidData, e.to_string()))?;
    stream.write_all(&bytes)?;
    stream.flush()
}

fn read_exact_with_timeout(
    stream: &mut UnixStream,
    buf: &mut [u8],
    stop: &AtomicBool,
) -> std::io::Result<bool> {
    let mut offset = 0;
    while offset < buf.len() {
        if stop.load(Ordering::Acquire) {
            return Ok(false);
        }
        match stream.read(&mut buf[offset..]) {
            Ok(0) => return Err(std::io::Error::from(ErrorKind::UnexpectedEof)),
            Ok(n) => offset += n,
            Err(e) if e.kind() == ErrorKind::WouldBlock || e.kind() == ErrorKind::TimedOut => {
                continue;
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(true)
}

fn run_reader_loop(
    mut read_stream: UnixStream,
    conn: Arc<ConnState>,
    mapper: WireGenMapper,
    on_event: EventCallback,
) {
    let _ = read_stream.set_read_timeout(Some(READER_POLL_TIMEOUT));
    let mut hdr = [0u8; 8];
    loop {
        if conn.reader_stop.load(Ordering::Acquire) {
            break;
        }
        match read_exact_with_timeout(&mut read_stream, &mut hdr, &conn.reader_stop) {
            Ok(true) => {}
            Ok(false) => break,
            Err(_) => {
                on_event(UdsWorkerEvent::Disconnected);
                break;
            }
        }
        let payload_len = match decode_lim2_header(hdr) {
            Ok(len) => len,
            Err(e) => {
                on_event(UdsWorkerEvent::Error {
                    code: None,
                    message: format!("LIM2 header error: {e}"),
                });
                on_event(UdsWorkerEvent::Disconnected);
                break;
            }
        };
        let mut payload = vec![0u8; payload_len];
        match read_exact_with_timeout(&mut read_stream, &mut payload, &conn.reader_stop) {
            Ok(true) => {}
            Ok(false) => break,
            Err(_) => {
                on_event(UdsWorkerEvent::Disconnected);
                break;
            }
        }
        let frame: ServerFrame = match decode_lim2_payload(&payload) {
            Ok(f) => f,
            Err(e) => {
                on_event(UdsWorkerEvent::Error {
                    code: None,
                    message: format!("LIM2 payload error: {e}"),
                });
                on_event(UdsWorkerEvent::Disconnected);
                break;
            }
        };

        match frame {
            ServerFrame::Push(ServerPush::SettingsChanged {
                settings_epoch,
                settings,
            }) => {
                on_event(UdsWorkerEvent::SettingsUpdated {
                    settings_epoch,
                    settings,
                });
            }
            ServerFrame::Response {
                req_id,
                settings_epoch,
                result,
            } => {
                let req = conn.remove_pending(req_id);
                let session_id = req.as_ref().map(|r| r.session_id.clone()).unwrap_or_default();
                let raw_keys = req.as_ref().map(|r| r.raw_keys.as_str()).unwrap_or("");
                let kind = req.as_ref().map(|r| r.kind);

                match result {
                    Ok(ServerResp::Welcome {
                        session_id: sid,
                        settings,
                        ..
                    }) => {
                        on_event(UdsWorkerEvent::Connected {
                            session_id: sid,
                            settings,
                            settings_epoch,
                        });
                    }
                    Ok(ServerResp::Candidates {
                        generation,
                        total,
                        items,
                        punct_style,
                    }) => {
                        conn.clear_in_flight_if_matches(&session_id, generation);
                        let local_gen = mapper.to_local(generation).unwrap_or(generation);
                        let base_cands: Vec<Candidate> = items
                            .into_iter()
                            .map(|wc| Candidate::new(wc.word, wc.consumed_keys as usize))
                            .collect();
                        let merged = merge_inline_symbol_candidates(raw_keys, base_cands);
                        on_event(UdsWorkerEvent::Candidates {
                            session_id,
                            generation: local_gen,
                            total,
                            items: merged,
                            punct_style,
                            settings_epoch,
                        });
                    }
                    Ok(ServerResp::Cancelled { generation }) => {
                        conn.clear_in_flight_if_matches(&session_id, generation);
                        let local_gen = mapper.to_local(generation).unwrap_or(generation);
                        on_event(UdsWorkerEvent::Cancelled {
                            session_id,
                            generation: local_gen,
                        });
                    }
                    Ok(ServerResp::Committed {
                        committed_text,
                        punct_style,
                    }) => {
                        on_event(UdsWorkerEvent::Committed {
                            session_id,
                            committed_text,
                            punct_style,
                        });
                    }
                    Ok(ServerResp::Settings(settings)) => {
                        on_event(UdsWorkerEvent::SettingsUpdated {
                            settings_epoch,
                            settings,
                        });
                    }
                    Ok(ServerResp::Ack) => {
                        if kind == Some(ReqKind::Ping) {
                            on_event(UdsWorkerEvent::PingOk);
                        } else {
                            on_event(UdsWorkerEvent::Ack);
                        }
                    }
                    Err(err) => {
                        on_event(UdsWorkerEvent::Error {
                            code: Some(err.code),
                            message: err.message,
                        });
                    }
                }
            }
        }
    }
    conn.reader_done.store(true, Ordering::Release);
}

fn sleep_with_shutdown(mut remaining: Duration, shutdown: &AtomicBool) {
    let slice = Duration::from_millis(20);
    while !remaining.is_zero() && !shutdown.load(Ordering::Acquire) {
        let step = remaining.min(slice);
        thread::sleep(step);
        remaining = remaining.saturating_sub(step);
    }
}

fn run_worker_loop(
    socket_path: PathBuf,
    queue: Arc<MacCommandQueue>,
    mapper: WireGenMapper,
    shutdown: Arc<AtomicBool>,
    on_event: EventCallback,
) {
    let mut next_req_id = 1u64;
    let mut backoff = INITIAL_RECONNECT_BACKOFF;
    let mut carried_cmd: Option<MacWorkerCommand> = None;

    while !shutdown.load(Ordering::Acquire) {
        let stream = match UnixStream::connect(&socket_path) {
            Ok(s) => {
                backoff = INITIAL_RECONNECT_BACKOFF;
                s
            }
            Err(_) => {
                sleep_with_shutdown(backoff, &shutdown);
                backoff = (backoff * 2).min(MAX_RECONNECT_BACKOFF);
                continue;
            }
        };

        let read_stream = match stream.try_clone() {
            Ok(s) => s,
            Err(_) => {
                sleep_with_shutdown(backoff, &shutdown);
                backoff = (backoff * 2).min(MAX_RECONNECT_BACKOFF);
                continue;
            }
        };
        let mut write_stream = stream;
        let conn = Arc::new(ConnState::new());
        let reader_conn = Arc::clone(&conn);
        let reader_cb = Arc::clone(&on_event);
        let reader_handle = thread::spawn(move || {
            run_reader_loop(read_stream, reader_conn, mapper, reader_cb);
        });

        let mut current_session: Option<String> = None;

        loop {
            if shutdown.load(Ordering::Acquire) || conn.reader_done.load(Ordering::Acquire) {
                break;
            }
            let cmd = match carried_cmd.take() {
                Some(c) => c,
                None => match queue.pop_timeout(WRITER_POLL_TIMEOUT) {
                    Some(c) => c,
                    None => continue,
                },
            };

            let write_result: std::io::Result<()> = match cmd {
                MacWorkerCommand::Shutdown => {
                    shutdown.store(true, Ordering::Release);
                    break;
                }
                MacWorkerCommand::Hello { session_id, warmup } => {
                    let switching = current_session.as_deref() != Some(session_id.as_str());
                    if let Some((prev_sid, prev_wire_gen)) =
                        switching.then(|| conn.take_in_flight()).flatten()
                    {
                        let req_id = next_req_id;
                        next_req_id += 1;
                        conn.insert_pending(
                            req_id,
                            PendingReq {
                                kind: ReqKind::CancelGeneration,
                                session_id: prev_sid.clone(),
                                raw_keys: String::new(),
                            },
                        );
                        if write_client_frame(
                            &mut write_stream,
                            req_id,
                            ClientMsg::CancelGeneration {
                                session_id: prev_sid,
                                up_to_generation: prev_wire_gen,
                            },
                        )
                        .is_err()
                        {
                            carried_cmd = Some(MacWorkerCommand::Hello { session_id, warmup });
                            break;
                        }
                    }
                    let req_id = next_req_id;
                    next_req_id += 1;
                    conn.insert_pending(
                        req_id,
                        PendingReq {
                            kind: ReqKind::Hello,
                            session_id: session_id.clone(),
                            raw_keys: String::new(),
                        },
                    );
                    current_session = Some(session_id.clone());
                    write_client_frame(
                        &mut write_stream,
                        req_id,
                        ClientMsg::Hello {
                            proto_ver: LIM2_PROTO_VERSION,
                            session_id,
                            warmup,
                        },
                    )
                }
                MacWorkerCommand::QueryCandidates {
                    session_id,
                    generation,
                    raw_keys,
                    limit,
                } => {
                    let switching = current_session.as_deref() != Some(session_id.as_str());
                    if switching {
                        if let Some((prev_sid, prev_wire_gen)) = conn.take_in_flight() {
                            let cancel_id = next_req_id;
                            next_req_id += 1;
                            conn.insert_pending(
                                cancel_id,
                                PendingReq {
                                    kind: ReqKind::CancelGeneration,
                                    session_id: prev_sid.clone(),
                                    raw_keys: String::new(),
                                },
                            );
                            if write_client_frame(
                                &mut write_stream,
                                cancel_id,
                                ClientMsg::CancelGeneration {
                                    session_id: prev_sid,
                                    up_to_generation: prev_wire_gen,
                                },
                            )
                            .is_err()
                            {
                                carried_cmd = Some(MacWorkerCommand::QueryCandidates {
                                    session_id,
                                    generation,
                                    raw_keys,
                                    limit,
                                });
                                break;
                            }
                        }
                        let hello_id = next_req_id;
                        next_req_id += 1;
                        conn.insert_pending(
                            hello_id,
                            PendingReq {
                                kind: ReqKind::Hello,
                                session_id: session_id.clone(),
                                raw_keys: String::new(),
                            },
                        );
                        if write_client_frame(
                            &mut write_stream,
                            hello_id,
                            ClientMsg::Hello {
                                proto_ver: LIM2_PROTO_VERSION,
                                session_id: session_id.clone(),
                                warmup: true,
                            },
                        )
                        .is_err()
                        {
                            carried_cmd = Some(MacWorkerCommand::QueryCandidates {
                                session_id,
                                generation,
                                raw_keys,
                                limit,
                            });
                            break;
                        }
                        current_session = Some(session_id.clone());
                    }

                    let wire_gen = mapper.to_wire(generation);
                    conn.set_in_flight(session_id.clone(), wire_gen);
                    let req_id = next_req_id;
                    next_req_id += 1;
                    conn.insert_pending(
                        req_id,
                        PendingReq {
                            kind: ReqKind::QueryCandidates,
                            session_id: session_id.clone(),
                            raw_keys: raw_keys.clone(),
                        },
                    );
                    write_client_frame(
                        &mut write_stream,
                        req_id,
                        ClientMsg::QueryCandidates {
                            session_id,
                            generation: wire_gen,
                            raw_keys,
                            limit,
                        },
                    )
                }
                MacWorkerCommand::CancelGeneration {
                    session_id,
                    up_to_generation,
                } => {
                    let wire_gen = mapper.to_wire(up_to_generation);
                    conn.clear_in_flight_if_matches(&session_id, wire_gen);
                    let req_id = next_req_id;
                    next_req_id += 1;
                    conn.insert_pending(
                        req_id,
                        PendingReq {
                            kind: ReqKind::CancelGeneration,
                            session_id: session_id.clone(),
                            raw_keys: String::new(),
                        },
                    );
                    write_client_frame(
                        &mut write_stream,
                        req_id,
                        ClientMsg::CancelGeneration {
                            session_id,
                            up_to_generation: wire_gen,
                        },
                    )
                }
                MacWorkerCommand::Commit {
                    session_id,
                    text,
                    is_new,
                    update,
                    learn,
                } => {
                    let req_id = next_req_id;
                    next_req_id += 1;
                    conn.insert_pending(
                        req_id,
                        PendingReq {
                            kind: ReqKind::Commit,
                            session_id: session_id.clone(),
                            raw_keys: String::new(),
                        },
                    );
                    write_client_frame(
                        &mut write_stream,
                        req_id,
                        ClientMsg::Commit {
                            session_id,
                            text,
                            is_new,
                            update,
                            learn,
                        },
                    )
                }
                MacWorkerCommand::ResetSession { session_id } => {
                    let req_id = next_req_id;
                    next_req_id += 1;
                    conn.insert_pending(
                        req_id,
                        PendingReq {
                            kind: ReqKind::ResetSession,
                            session_id: session_id.clone(),
                            raw_keys: String::new(),
                        },
                    );
                    write_client_frame(
                        &mut write_stream,
                        req_id,
                        ClientMsg::ResetSession { session_id },
                    )
                }
                MacWorkerCommand::GetSettings => {
                    let req_id = next_req_id;
                    next_req_id += 1;
                    conn.insert_pending(
                        req_id,
                        PendingReq {
                            kind: ReqKind::GetSettings,
                            session_id: String::new(),
                            raw_keys: String::new(),
                        },
                    );
                    write_client_frame(&mut write_stream, req_id, ClientMsg::GetSettings)
                }
                MacWorkerCommand::PatchSettings(patch) => {
                    let req_id = next_req_id;
                    next_req_id += 1;
                    conn.insert_pending(
                        req_id,
                        PendingReq {
                            kind: ReqKind::PatchSettings,
                            session_id: String::new(),
                            raw_keys: String::new(),
                        },
                    );
                    write_client_frame(&mut write_stream, req_id, ClientMsg::PatchSettings(patch))
                }
                MacWorkerCommand::Ping => {
                    let req_id = next_req_id;
                    next_req_id += 1;
                    conn.insert_pending(
                        req_id,
                        PendingReq {
                            kind: ReqKind::Ping,
                            session_id: String::new(),
                            raw_keys: String::new(),
                        },
                    );
                    write_client_frame(&mut write_stream, req_id, ClientMsg::Ping)
                }
            };

            if write_result.is_err() {
                break;
            }
        }

        conn.reader_stop.store(true, Ordering::Release);
        let _ = write_stream.shutdown(Shutdown::Both);
        let _ = reader_handle.join();
    }
}

/// Handle to the background pure-`std` `LIM2` Unix domain socket client.
pub struct UdsClientHandle {
    queue: Arc<MacCommandQueue>,
    mapper: WireGenMapper,
    shutdown: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl UdsClientHandle {
    pub fn spawn(
        socket_path: PathBuf,
        on_event: impl Fn(UdsWorkerEvent) + Send + Sync + 'static,
    ) -> Self {
        Self::spawn_with_epoch_ms(socket_path, current_unix_epoch_ms(), on_event)
    }

    pub fn spawn_with_epoch_ms(
        socket_path: PathBuf,
        unix_epoch_ms: u64,
        on_event: impl Fn(UdsWorkerEvent) + Send + Sync + 'static,
    ) -> Self {
        let queue = Arc::new(MacCommandQueue::new());
        let mapper = WireGenMapper::new(unix_epoch_ms);
        let shutdown = Arc::new(AtomicBool::new(false));
        let worker_queue = Arc::clone(&queue);
        let worker_shutdown = Arc::clone(&shutdown);
        let cb: EventCallback = Arc::new(on_event);
        let worker = thread::spawn(move || {
            run_worker_loop(socket_path, worker_queue, mapper, worker_shutdown, cb);
        });
        Self {
            queue,
            mapper,
            shutdown,
            worker: Some(worker),
        }
    }

    pub fn mapper(&self) -> &WireGenMapper {
        &self.mapper
    }

    pub fn send(&self, cmd: MacWorkerCommand) {
        self.queue.push(cmd);
    }

    pub fn hello(&self, session_id: impl Into<String>, warmup: bool) {
        self.send(MacWorkerCommand::Hello {
            session_id: session_id.into(),
            warmup,
        });
    }

    pub fn query_candidates(
        &self,
        session_id: impl Into<String>,
        local_gen: u64,
        raw_keys: impl Into<String>,
        limit: u16,
    ) {
        self.send(MacWorkerCommand::QueryCandidates {
            session_id: session_id.into(),
            generation: local_gen,
            raw_keys: raw_keys.into(),
            limit,
        });
    }

    pub fn cancel_generation(&self, session_id: impl Into<String>, local_gen: u64) {
        self.send(MacWorkerCommand::CancelGeneration {
            session_id: session_id.into(),
            up_to_generation: local_gen,
        });
    }

    pub fn commit(
        &self,
        session_id: impl Into<String>,
        text: impl Into<String>,
        is_new: bool,
        update: bool,
        learn: bool,
    ) {
        self.send(MacWorkerCommand::Commit {
            session_id: session_id.into(),
            text: text.into(),
            is_new,
            update,
            learn,
        });
    }

    pub fn reset_session(&self, session_id: impl Into<String>) {
        self.send(MacWorkerCommand::ResetSession {
            session_id: session_id.into(),
        });
    }

    pub fn get_settings(&self) {
        self.send(MacWorkerCommand::GetSettings);
    }

    pub fn patch_settings(&self, patch: FrontendSettingsPatch) {
        self.send(MacWorkerCommand::PatchSettings(patch));
    }

    pub fn ping(&self) {
        self.send(MacWorkerCommand::Ping);
    }

    pub fn shutdown(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        self.queue.push(MacWorkerCommand::Shutdown);
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for UdsClientHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}
