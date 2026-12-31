use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use llm_ime_fe_core::{Candidate, merge_inline_symbol_candidates};
use llm_ime_proto::{
    ClientFrame, ClientMsg, FrontendSettingsPatch, LIM2_PROTO_VERSION, ProtoError, ServerFrame,
    ServerPush, ServerResp, decode_lim2_header, decode_lim2_payload, encode_lim2_frame,
};
use windows::Win32::Foundation::{ERROR_PIPE_BUSY, INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WIN32_ERROR};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_OVERLAPPED, FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_SHARE_NONE,
    OPEN_EXISTING,
};
use windows::Win32::System::Pipes::WaitNamedPipeW;
use windows::Win32::System::Threading::WaitForMultipleObjects;
use windows::core::HSTRING;

use crate::ipc::overlapped::{OverlappedReadOp, OverlappedWriteOp, OwnedEvent, OwnedHandle};
use crate::ipc::worker::{WorkerEvent, WorkerMetrics};

pub const DEFAULT_LIM2_PIPE_NAME: &str = r"\\.\pipe\llm_ime";
pub const PIPE_IO_BUF_SIZE: usize = 65536;
pub const PIPE_WRITE_TIMEOUT_MS: u32 = 5000;
const WAIT_OBJECT_1: u32 = WAIT_OBJECT_0.0 + 1;
const WAIT_OBJECT_2: u32 = WAIT_OBJECT_0.0 + 2;

#[derive(Debug, Clone)]
pub enum WorkerCommand {
    Candidates {
        generation: u64,
        keys: String,
        limit: u16,
    },
    Commit {
        text: String,
        is_new: bool,
        update: bool,
        learn: bool,
    },
    Reset,
    GetSettings,
    PatchSettings(FrontendSettingsPatch),
    Warmup,
}

#[derive(Debug, Default)]
pub struct CommandQueue {
    candidates: VecDeque<(u64, String, u16)>,
    control: VecDeque<WorkerCommand>,
    pending_get_settings: bool,
}

impl CommandQueue {
    pub fn push(&mut self, cmd: WorkerCommand) -> u64 {
        let mut skipped = 0u64;
        match cmd {
            WorkerCommand::Candidates {
                generation,
                keys,
                limit,
            } => {
                // Keep only the latest generation candidate request in the queue.
                while let Some((old_gen, _, _)) = self.candidates.front() {
                    if *old_gen <= generation {
                        self.candidates.pop_front();
                        skipped += 1;
                    } else {
                        break;
                    }
                }
                self.candidates.push_back((generation, keys, limit));
            }
            WorkerCommand::GetSettings => {
                // Coalesce duplicate low-priority GetSettings requests in place.
                self.pending_get_settings = true;
            }
            other => {
                self.control.push_back(other);
            }
        }
        skipped
    }

    pub fn pop_next(&mut self) -> Option<WorkerCommand> {
        // Priority: Candidates -> transactional/control commands -> coalesced GetSettings.
        if let Some((generation, keys, limit)) = self.candidates.pop_back() {
            return Some(WorkerCommand::Candidates {
                generation,
                keys,
                limit,
            });
        }
        if let Some(cmd) = self.control.pop_front() {
            return Some(cmd);
        }
        if self.pending_get_settings {
            self.pending_get_settings = false;
            return Some(WorkerCommand::GetSettings);
        }
        None
    }

    pub fn is_empty(&self) -> bool {
        self.candidates.is_empty() && self.control.is_empty() && !self.pending_get_settings
    }
}

enum PendingRequest {
    Hello,
    QueryCandidates { generation: u64, keys: String },
    Commit,
    ResetSession,
    GetSettings,
    PatchSettings,
    Ping,
}

enum FrameDecoder {
    Header {
        filled: usize,
        buf: [u8; 8],
    },
    Payload {
        len: usize,
        filled: usize,
        buf: Vec<u8>,
    },
}

impl FrameDecoder {
    fn new() -> Self {
        Self::Header {
            filled: 0,
            buf: [0u8; 8],
        }
    }

    /// Consumes arbitrary stream bytes and pushes decoded `ServerFrame`s to `out`.
    fn feed(&mut self, mut input: &[u8], out: &mut Vec<ServerFrame>) -> Result<(), ProtoError> {
        while !input.is_empty() {
            match self {
                Self::Header { filled, buf } => {
                    let take = (8 - *filled).min(input.len());
                    buf[*filled..*filled + take].copy_from_slice(&input[..take]);
                    *filled += take;
                    input = &input[take..];

                    if *filled == 8 {
                        let len = decode_lim2_header(*buf)?;
                        if len == 0 {
                            let frame = decode_lim2_payload::<ServerFrame>(&[])?;
                            out.push(frame);
                            *self = Self::Header {
                                filled: 0,
                                buf: [0u8; 8],
                            };
                        } else {
                            *self = Self::Payload {
                                len,
                                filled: 0,
                                buf: vec![0u8; len],
                            };
                        }
                    }
                }
                Self::Payload { len, filled, buf } => {
                    let take = (*len - *filled).min(input.len());
                    buf[*filled..*filled + take].copy_from_slice(&input[..take]);
                    *filled += take;
                    input = &input[take..];

                    if *filled == *len {
                        let frame = decode_lim2_payload::<ServerFrame>(buf)?;
                        out.push(frame);
                        *self = Self::Header {
                            filled: 0,
                            buf: [0u8; 8],
                        };
                    }
                }
            }
        }
        Ok(())
    }
}

pub fn connect_overlapped_pipe(
    pipe_path: &str,
    timeout_ms: u32,
) -> windows_core::Result<OwnedHandle> {
    let wide = HSTRING::from(pipe_path);
    let handle = loop {
        let res = unsafe {
            CreateFileW(
                &wide,
                FILE_GENERIC_READ.0 | FILE_GENERIC_WRITE.0,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                None,
            )
        };
        match res {
            Ok(h) if h != INVALID_HANDLE_VALUE => break h,
            Ok(_) => {
                return Err(windows_core::Error::from(
                    windows::Win32::Foundation::ERROR_FILE_NOT_FOUND,
                ));
            }
            Err(e) if WIN32_ERROR::from_error(&e) == Some(ERROR_PIPE_BUSY) => {
                let waited = unsafe { WaitNamedPipeW(&wide, timeout_ms) };
                if !waited.as_bool() {
                    return Err(e);
                }
            }
            Err(e) => return Err(e),
        }
    };
    Ok(OwnedHandle::new(handle))
}

pub(crate) fn wire_to_candidates(
    keys: &str,
    items: Vec<llm_ime_proto::WireCandidate>,
) -> Vec<Candidate> {
    let base: Vec<Candidate> = items
        .into_iter()
        .map(|w| Candidate {
            word: w.word,
            consumed_keys: w.consumed_keys as usize,
            informational: false,
            local: false,
        })
        .collect();
    merge_inline_symbol_candidates(keys, base)
}

pub struct Lim2SessionContext<'a> {
    pub pipe_path: &'a str,
    pub queue: &'a Mutex<CommandQueue>,
    pub queue_event: &'a OwnedEvent,
    pub shutdown: &'a AtomicBool,
    pub shutdown_event: &'a OwnedEvent,
    pub metrics: &'a Mutex<WorkerMetrics>,
    pub emit_event: &'a mut dyn FnMut(WorkerEvent),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisconnectReason {
    ConnectFailed,
    Io,
    Protocol,
}

/// Runs a single full-duplex overlapped `LIM2` connection loop until disconnect
/// or shutdown.
///
/// Field drop ordering: `reader` and `writer` are declared *after* `pipe` in
/// locals (so Rust drops them in reverse order: `writer` -> `reader` -> `pipe`),
/// guaranteeing both overlapped ops drain kernel I/O before `CloseHandle(pipe)`.
pub fn run_lim2_connection(ctx: &mut Lim2SessionContext<'_>) -> Result<(), DisconnectReason> {
    let pipe =
        connect_overlapped_pipe(ctx.pipe_path, 500).map_err(|_| DisconnectReason::ConnectFailed)?;
    let mut reader =
        OverlappedReadOp::new(pipe.raw(), PIPE_IO_BUF_SIZE).map_err(|_| DisconnectReason::Io)?;
    let mut writer =
        OverlappedWriteOp::new(pipe.raw(), PIPE_IO_BUF_SIZE).map_err(|_| DisconnectReason::Io)?;

    let mut decoder = FrameDecoder::new();
    let mut pending: HashMap<u64, PendingRequest> = HashMap::new();
    let mut next_req_id = 1u64;
    let mut session_id = String::from("default");
    let mut active_candidate_gen: Option<u64> = None;
    let mut decoded_frames = Vec::with_capacity(8);

    // Send initial Hello handshake frame.
    let hello_req_id = next_req_id;
    next_req_id += 1;
    let hello = ClientFrame {
        req_id: hello_req_id,
        msg: ClientMsg::Hello {
            proto_ver: LIM2_PROTO_VERSION,
            session_id: session_id.clone(),
            warmup: false,
        },
    };
    let hello_bytes = encode_lim2_frame(&hello).map_err(|_| DisconnectReason::Protocol)?;
    writer
        .write_all_blocking(&hello_bytes, Some(ctx.shutdown_event.raw()), PIPE_WRITE_TIMEOUT_MS)
        .map_err(|_| DisconnectReason::Io)?;
    pending.insert(hello_req_id, PendingRequest::Hello);
    record_metric(ctx.metrics, |m| m.requests_sent += 1);

    // Drain any commands already queued before entering WaitForMultipleObjects.
    flush_queued_commands(
        ctx,
        &mut writer,
        &mut pending,
        &mut next_req_id,
        &session_id,
        &mut active_candidate_gen,
    )?;

    // Start the single resident overlapped read. Never CancelIoEx on keystrokes.
    match reader.start_read(0, PIPE_IO_BUF_SIZE) {
        Ok(Some(0)) => return Err(DisconnectReason::Io),
        Ok(Some(n)) => {
            process_read_bytes(
                ctx,
                &reader.buffer()[..n],
                &mut decoder,
                &mut decoded_frames,
                &mut pending,
                &mut session_id,
                &mut active_candidate_gen,
            )?;
        }
        Ok(None) => {}
        Err(_) => return Err(DisconnectReason::Io),
    }

    let base_read_cancels = ctx
        .metrics
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .read_cancel_io_ex_count;

    let wait_handles = [
        reader.event(),
        ctx.queue_event.raw(),
        ctx.shutdown_event.raw(),
    ];

    loop {
        record_metric(ctx.metrics, |m| {
            m.read_cancel_io_ex_count =
                base_read_cancels.saturating_add(reader.cancel_io_ex_count());
        });
        if ctx.shutdown.load(Ordering::Acquire) {
            return Ok(());
        }

        // Ensure the resident read is always armed.
        if !reader.is_pending() {
            match reader.start_read(0, PIPE_IO_BUF_SIZE) {
                Ok(Some(0)) => {
                    record_metric(ctx.metrics, |m| {
                        m.read_cancel_io_ex_count =
                            base_read_cancels.saturating_add(reader.cancel_io_ex_count());
                    });
                    return Err(DisconnectReason::Io);
                }
                Ok(Some(n)) => {
                    process_read_bytes(
                        ctx,
                        &reader.buffer()[..n],
                        &mut decoder,
                        &mut decoded_frames,
                        &mut pending,
                        &mut session_id,
                        &mut active_candidate_gen,
                    )?;
                    continue;
                }
                Ok(None) => {}
                Err(_) => {
                    record_metric(ctx.metrics, |m| {
                        m.read_cancel_io_ex_count =
                            base_read_cancels.saturating_add(reader.cancel_io_ex_count());
                    });
                    return Err(DisconnectReason::Io);
                }
            }
        }

        let wait = unsafe { WaitForMultipleObjects(&wait_handles, false, 1000) };
        record_metric(ctx.metrics, |m| {
            m.read_cancel_io_ex_count =
                base_read_cancels.saturating_add(reader.cancel_io_ex_count());
        });
        match wait.0 {
            x if x == WAIT_OBJECT_0.0 => {
                // Read completed.
                match reader.complete_if_ready(true) {
                    Ok(Some(0)) => return Err(DisconnectReason::Io),
                    Ok(Some(n)) => {
                        process_read_bytes(
                            ctx,
                            &reader.buffer()[..n],
                            &mut decoder,
                            &mut decoded_frames,
                            &mut pending,
                            &mut session_id,
                            &mut active_candidate_gen,
                        )?;
                    }
                    Ok(None) => {}
                    Err(_) => return Err(DisconnectReason::Io),
                }
            }
            x if x == WAIT_OBJECT_1 => {
                // Outbound queue woke us — DO NOT touch the resident OverlappedReadOp!
                let _ = ctx.queue_event.reset();
                flush_queued_commands(
                    ctx,
                    &mut writer,
                    &mut pending,
                    &mut next_req_id,
                    &session_id,
                    &mut active_candidate_gen,
                )?;
            }
            x if x == WAIT_OBJECT_2 => {
                return Ok(());
            }
            x if x == windows::Win32::Foundation::WAIT_TIMEOUT.0 => {
                continue;
            }
            _ => return Err(DisconnectReason::Io),
        }
    }
}

fn process_read_bytes(
    ctx: &mut Lim2SessionContext<'_>,
    bytes: &[u8],
    decoder: &mut FrameDecoder,
    frames: &mut Vec<ServerFrame>,
    pending: &mut HashMap<u64, PendingRequest>,
    session_id: &mut String,
    active_candidate_gen: &mut Option<u64>,
) -> Result<(), DisconnectReason> {
    frames.clear();
    if decoder.feed(bytes, frames).is_err() {
        record_metric(ctx.metrics, |m| m.errors += 1);
        return Err(DisconnectReason::Protocol);
    }

    for frame in frames.drain(..) {
        match frame {
            ServerFrame::Push(ServerPush::SettingsChanged { settings, .. }) => {
                record_metric(ctx.metrics, |m| m.push_events_received += 1);
                (ctx.emit_event)(WorkerEvent::SettingsUpdated(settings));
            }
            ServerFrame::Response { req_id, result, .. } => {
                record_metric(ctx.metrics, |m| m.responses_received += 1);
                let Some(entry) = pending.remove(&req_id) else {
                    continue;
                };
                match (entry, result) {
                    (
                        PendingRequest::Hello,
                        Ok(ServerResp::Welcome {
                            session_id: sid,
                            settings,
                            ..
                        }),
                    ) => {
                        *session_id = sid;
                        (ctx.emit_event)(WorkerEvent::SettingsUpdated(settings));
                        (ctx.emit_event)(WorkerEvent::SessionReady);
                    }
                    (
                        PendingRequest::QueryCandidates { generation, keys },
                        Ok(ServerResp::Candidates {
                            generation: resp_gen,
                            total,
                            items,
                            punct_style,
                        }),
                    ) => {
                        if *active_candidate_gen == Some(generation) {
                            *active_candidate_gen = None;
                        }
                        let candidates = wire_to_candidates(&keys, items);
                        (ctx.emit_event)(WorkerEvent::CandidatesReady {
                            generation: resp_gen,
                            keys,
                            candidates,
                            punct_style,
                            total_count: total as usize,
                        });
                    }
                    (
                        PendingRequest::QueryCandidates { generation, .. },
                        Ok(ServerResp::Cancelled { .. }),
                    ) => {
                        if *active_candidate_gen == Some(generation) {
                            *active_candidate_gen = None;
                        }
                        record_metric(ctx.metrics, |m| m.cancelled += 1);
                    }
                    (PendingRequest::QueryCandidates { generation, keys }, Err(_)) => {
                        if *active_candidate_gen == Some(generation) {
                            *active_candidate_gen = None;
                        }
                        record_metric(ctx.metrics, |m| m.errors += 1);
                        (ctx.emit_event)(WorkerEvent::Offline { generation, keys });
                    }
                    (PendingRequest::Commit, Ok(ServerResp::Committed { .. })) => {
                        (ctx.emit_event)(WorkerEvent::Committed);
                    }
                    (PendingRequest::GetSettings, Ok(ServerResp::Settings(settings)))
                    | (PendingRequest::PatchSettings, Ok(ServerResp::Settings(settings))) => {
                        (ctx.emit_event)(WorkerEvent::SettingsUpdated(settings));
                    }
                    (PendingRequest::ResetSession, Ok(_))
                    | (PendingRequest::Ping, Ok(_))
                    | (PendingRequest::Commit, Ok(_))
                    | (PendingRequest::PatchSettings, Ok(_)) => {}
                    (_, Err(_)) => {
                        record_metric(ctx.metrics, |m| m.errors += 1);
                    }
                    _ => {}
                }
            }
        }
    }
    Ok(())
}

fn flush_queued_commands(
    ctx: &Lim2SessionContext<'_>,
    writer: &mut OverlappedWriteOp,
    pending: &mut HashMap<u64, PendingRequest>,
    next_req_id: &mut u64,
    session_id: &str,
    active_candidate_gen: &mut Option<u64>,
) -> Result<(), DisconnectReason> {
    loop {
        let next = {
            let mut q = ctx.queue.lock().unwrap_or_else(|e| e.into_inner());
            q.pop_next()
        };
        let Some(cmd) = next else {
            break;
        };

        match cmd {
            WorkerCommand::Candidates {
                generation,
                keys,
                limit,
            } => {
                // If an older generation is still in flight, send in-band CancelGeneration
                // over the independent write channel WITHOUT touching OverlappedReadOp.
                if let Some(prev_gen) = active_candidate_gen.filter(|&p| p < generation) {
                    let cancel_id = *next_req_id;
                    *next_req_id += 1;
                    let cancel_frame = ClientFrame {
                        req_id: cancel_id,
                        msg: ClientMsg::CancelGeneration {
                            session_id: session_id.to_owned(),
                            up_to_generation: prev_gen,
                        },
                    };
                    let bytes =
                        encode_lim2_frame(&cancel_frame).map_err(|_| DisconnectReason::Protocol)?;
                    writer
                        .write_all_blocking(
                            &bytes,
                            Some(ctx.shutdown_event.raw()),
                            PIPE_WRITE_TIMEOUT_MS,
                        )
                        .map_err(|_| DisconnectReason::Io)?;
                    record_metric(ctx.metrics, |m| {
                        m.requests_sent += 1;
                        m.cancelled += 1;
                    });
                }

                let req_id = *next_req_id;
                *next_req_id += 1;
                let frame = ClientFrame {
                    req_id,
                    msg: ClientMsg::QueryCandidates {
                        session_id: session_id.to_owned(),
                        generation,
                        raw_keys: keys.clone(),
                        limit,
                    },
                };
                let bytes = encode_lim2_frame(&frame).map_err(|_| DisconnectReason::Protocol)?;
                writer
                    .write_all_blocking(
                        &bytes,
                        Some(ctx.shutdown_event.raw()),
                        PIPE_WRITE_TIMEOUT_MS,
                    )
                    .map_err(|_| DisconnectReason::Io)?;
                pending.insert(req_id, PendingRequest::QueryCandidates { generation, keys });
                *active_candidate_gen = Some(generation);
                record_metric(ctx.metrics, |m| m.requests_sent += 1);
            }
            WorkerCommand::Commit {
                text,
                is_new,
                update,
                learn,
            } => {
                let req_id = *next_req_id;
                *next_req_id += 1;
                let frame = ClientFrame {
                    req_id,
                    msg: ClientMsg::Commit {
                        session_id: session_id.to_owned(),
                        text,
                        is_new,
                        update,
                        learn,
                    },
                };
                let bytes = encode_lim2_frame(&frame).map_err(|_| DisconnectReason::Protocol)?;
                writer
                    .write_all_blocking(
                        &bytes,
                        Some(ctx.shutdown_event.raw()),
                        PIPE_WRITE_TIMEOUT_MS,
                    )
                    .map_err(|_| DisconnectReason::Io)?;
                pending.insert(req_id, PendingRequest::Commit);
                record_metric(ctx.metrics, |m| m.requests_sent += 1);
            }
            WorkerCommand::Reset => {
                let req_id = *next_req_id;
                *next_req_id += 1;
                let frame = ClientFrame {
                    req_id,
                    msg: ClientMsg::ResetSession {
                        session_id: session_id.to_owned(),
                    },
                };
                let bytes = encode_lim2_frame(&frame).map_err(|_| DisconnectReason::Protocol)?;
                writer
                    .write_all_blocking(
                        &bytes,
                        Some(ctx.shutdown_event.raw()),
                        PIPE_WRITE_TIMEOUT_MS,
                    )
                    .map_err(|_| DisconnectReason::Io)?;
                pending.insert(req_id, PendingRequest::ResetSession);
                record_metric(ctx.metrics, |m| m.requests_sent += 1);
            }
            WorkerCommand::GetSettings => {
                let req_id = *next_req_id;
                *next_req_id += 1;
                let frame = ClientFrame {
                    req_id,
                    msg: ClientMsg::GetSettings,
                };
                let bytes = encode_lim2_frame(&frame).map_err(|_| DisconnectReason::Protocol)?;
                writer
                    .write_all_blocking(
                        &bytes,
                        Some(ctx.shutdown_event.raw()),
                        PIPE_WRITE_TIMEOUT_MS,
                    )
                    .map_err(|_| DisconnectReason::Io)?;
                pending.insert(req_id, PendingRequest::GetSettings);
                record_metric(ctx.metrics, |m| m.requests_sent += 1);
            }
            WorkerCommand::PatchSettings(patch) => {
                let req_id = *next_req_id;
                *next_req_id += 1;
                let frame = ClientFrame {
                    req_id,
                    msg: ClientMsg::PatchSettings(patch),
                };
                let bytes = encode_lim2_frame(&frame).map_err(|_| DisconnectReason::Protocol)?;
                writer
                    .write_all_blocking(
                        &bytes,
                        Some(ctx.shutdown_event.raw()),
                        PIPE_WRITE_TIMEOUT_MS,
                    )
                    .map_err(|_| DisconnectReason::Io)?;
                pending.insert(req_id, PendingRequest::PatchSettings);
                record_metric(ctx.metrics, |m| m.requests_sent += 1);
            }
            WorkerCommand::Warmup => {
                let req_id = *next_req_id;
                *next_req_id += 1;
                let frame = ClientFrame {
                    req_id,
                    msg: ClientMsg::Ping,
                };
                let bytes = encode_lim2_frame(&frame).map_err(|_| DisconnectReason::Protocol)?;
                writer
                    .write_all_blocking(
                        &bytes,
                        Some(ctx.shutdown_event.raw()),
                        PIPE_WRITE_TIMEOUT_MS,
                    )
                    .map_err(|_| DisconnectReason::Io)?;
                pending.insert(req_id, PendingRequest::Ping);
                record_metric(ctx.metrics, |m| m.requests_sent += 1);
            }
        }
    }
    Ok(())
}

fn record_metric(metrics: &Mutex<WorkerMetrics>, f: impl FnOnce(&mut WorkerMetrics)) {
    let mut guard = metrics.lock().unwrap_or_else(|e| e.into_inner());
    f(&mut guard);
}
