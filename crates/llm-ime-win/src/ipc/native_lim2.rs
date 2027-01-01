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
const READ_PIPELINE_DEPTH: usize = 4;
const READ_SLOT_BUF_SIZE: usize = PIPE_IO_BUF_SIZE / READ_PIPELINE_DEPTH;
const WAIT_OBJECT_1: u32 = WAIT_OBJECT_0.0 + 1;
const WAIT_OBJECT_2: u32 = WAIT_OBJECT_0.0 + 2;

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReadSlotState {
    Disarmed,
    Pending,
    Ready(usize),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesiredSession {
    pub session_id: String,
    pub warmup: bool,
}

impl Default for DesiredSession {
    fn default() -> Self {
        Self {
            session_id: String::from("default"),
            warmup: false,
        }
    }
}

pub(crate) fn normalize_session_id(raw: &str) -> String {
    if raw.is_empty() {
        String::from("default")
    } else {
        raw.to_owned()
    }
}

#[derive(Debug, Clone)]
pub enum WorkerCommand {
    SwitchSession {
        session_id: String,
        warmup: bool,
    },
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
            WorkerCommand::SwitchSession {
                session_id,
                warmup,
            } => {
                let session_id = normalize_session_id(&session_id);
                if let Some(WorkerCommand::SwitchSession {
                    session_id: prev_sid,
                    warmup: prev_warmup,
                }) = self.control.back_mut()
                    && *prev_sid == session_id
                {
                    *prev_warmup |= warmup;
                    return 0;
                }
                self.control.push_back(WorkerCommand::SwitchSession {
                    session_id,
                    warmup,
                });
            }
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
        // Drain any control commands ordered at or before a pending session switch first
        // so commits/resets execute under their originating session and new candidate
        // queries never jump ahead of `SwitchSession`.
        let has_pending_session_switch = self
            .control
            .iter()
            .any(|cmd| matches!(cmd, WorkerCommand::SwitchSession { .. }));
        if has_pending_session_switch
            && let Some(cmd) = self.control.pop_front()
        {
            return Some(cmd);
        }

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
    Hello { initial: bool },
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
    pub desired_session: &'a Mutex<DesiredSession>,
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
/// Field drop ordering: `readers` and `writer` are declared *after* `pipe` in
/// locals (so Rust drops them in reverse order: `writer` -> `readers` -> `pipe`),
/// guaranteeing all overlapped ops drain kernel I/O before `CloseHandle(pipe)`.
pub fn run_lim2_connection(ctx: &mut Lim2SessionContext<'_>) -> Result<(), DisconnectReason> {
    let pipe =
        connect_overlapped_pipe(ctx.pipe_path, 500).map_err(|_| DisconnectReason::ConnectFailed)?;
    let mut readers = [
        OverlappedReadOp::new(pipe.raw(), READ_SLOT_BUF_SIZE).map_err(|_| DisconnectReason::Io)?,
        OverlappedReadOp::new(pipe.raw(), READ_SLOT_BUF_SIZE).map_err(|_| DisconnectReason::Io)?,
        OverlappedReadOp::new(pipe.raw(), READ_SLOT_BUF_SIZE).map_err(|_| DisconnectReason::Io)?,
        OverlappedReadOp::new(pipe.raw(), READ_SLOT_BUF_SIZE).map_err(|_| DisconnectReason::Io)?,
    ];
    let mut writer =
        OverlappedWriteOp::new(pipe.raw(), PIPE_IO_BUF_SIZE).map_err(|_| DisconnectReason::Io)?;

    let mut slot_states = [ReadSlotState::Disarmed; READ_PIPELINE_DEPTH];
    let mut read_head = 0usize;
    let mut read_count = 0usize;
    let mut saw_disconnect = false;

    let mut decoder = FrameDecoder::new();
    let mut pending: HashMap<u64, PendingRequest> = HashMap::new();
    let mut next_req_id = 1u64;
    let initial_desired = ctx
        .desired_session
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let mut session_id = normalize_session_id(&initial_desired.session_id);
    let mut session_warmed = initial_desired.warmup;
    let hello_req_id = next_req_id;
    next_req_id += 1;
    let mut latest_hello_req_id = hello_req_id;
    let mut last_settings_epoch: Option<u64> = None;
    let mut active_candidate_gen: Option<u64> = None;
    let mut decoded_frames = Vec::with_capacity(8);

    // Pre-arm the FIFO overlapped read pipeline before sending outbound frames so multi-frame
    // server bursts (e.g. Welcome + Push + Candidates) followed by immediate `DisconnectNamedPipe`
    // always land in already-posted kernel read IRPs without ever calling `CancelIoEx`.
    arm_read_pipeline(
        &mut readers,
        &mut slot_states,
        read_head,
        &mut read_count,
        &mut saw_disconnect,
    );

    // Send initial Hello handshake frame using the latest desired session state.
    let hello = ClientFrame {
        req_id: hello_req_id,
        msg: ClientMsg::Hello {
            proto_ver: LIM2_PROTO_VERSION,
            session_id: session_id.clone(),
            warmup: session_warmed,
        },
    };
    let hello_bytes = encode_lim2_frame(&hello).map_err(|_| DisconnectReason::Protocol)?;
    pending.insert(hello_req_id, PendingRequest::Hello { initial: true });
    writer
        .write_all_blocking(&hello_bytes, Some(ctx.shutdown_event.raw()), PIPE_WRITE_TIMEOUT_MS)
        .map_err(|_| DisconnectReason::Io)?;
    record_metric(ctx.metrics, |m| m.requests_sent += 1);

    // Drain any commands already queued before entering WaitForMultipleObjects.
    flush_queued_commands(
        ctx,
        &mut writer,
        &mut pending,
        &mut next_req_id,
        &mut session_id,
        &mut session_warmed,
        &mut latest_hello_req_id,
        &mut active_candidate_gen,
    )?;

    let base_read_cancels = ctx
        .metrics
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .read_cancel_io_ex_count;
    let total_cancels = |rs: &[OverlappedReadOp; READ_PIPELINE_DEPTH]| -> u64 {
        rs.iter().map(OverlappedReadOp::cancel_io_ex_count).sum()
    };

    loop {
        record_metric(ctx.metrics, |m| {
            m.read_cancel_io_ex_count = base_read_cancels.saturating_add(total_cancels(&readers));
        });
        if ctx.shutdown.load(Ordering::Acquire) {
            return Ok(());
        }

        // Drain all completed read slots in strict FIFO submission order, then refill the pipeline.
        loop {
            drain_completed_reads(
                ctx,
                &mut readers,
                &mut slot_states,
                &mut read_head,
                &mut read_count,
                &mut saw_disconnect,
                &mut decoder,
                &mut decoded_frames,
                &mut pending,
                &mut session_id,
                &latest_hello_req_id,
                &mut last_settings_epoch,
                &mut active_candidate_gen,
            )?;

            let prev_count = read_count;
            arm_read_pipeline(
                &mut readers,
                &mut slot_states,
                read_head,
                &mut read_count,
                &mut saw_disconnect,
            );

            // If newly armed slot(s) completed synchronously at the head, drain them immediately.
            let head_ready = read_count > 0
                && matches!(slot_states[read_head], ReadSlotState::Ready(_));
            if !head_ready && (read_count == prev_count || read_count > 0) {
                break;
            }
        }

        if read_count == 0 && saw_disconnect {
            record_metric(ctx.metrics, |m| {
                m.read_cancel_io_ex_count =
                    base_read_cancels.saturating_add(total_cancels(&readers));
            });
            return Err(DisconnectReason::Io);
        }

        let wait_handles = [
            readers[read_head].event(),
            ctx.queue_event.raw(),
            ctx.shutdown_event.raw(),
        ];

        let wait = unsafe { WaitForMultipleObjects(&wait_handles, false, 1000) };
        record_metric(ctx.metrics, |m| {
            m.read_cancel_io_ex_count = base_read_cancels.saturating_add(total_cancels(&readers));
        });
        match wait.0 {
            x if x == WAIT_OBJECT_0.0 => {
                // Head read slot event signaled; top-of-loop `drain_completed_reads` will harvest it.
                continue;
            }
            x if x == WAIT_OBJECT_1 => {
                // Outbound queue woke us — DO NOT touch any resident OverlappedReadOp!
                let _ = ctx.queue_event.reset();
                flush_queued_commands(
                    ctx,
                    &mut writer,
                    &mut pending,
                    &mut next_req_id,
                    &mut session_id,
                    &mut session_warmed,
                    &mut latest_hello_req_id,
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

fn arm_read_pipeline(
    readers: &mut [OverlappedReadOp; READ_PIPELINE_DEPTH],
    slot_states: &mut [ReadSlotState; READ_PIPELINE_DEPTH],
    read_head: usize,
    read_count: &mut usize,
    saw_disconnect: &mut bool,
) {
    while !*saw_disconnect && *read_count < READ_PIPELINE_DEPTH {
        let tail = (read_head + *read_count) % READ_PIPELINE_DEPTH;
        debug_assert!(slot_states[tail] == ReadSlotState::Disarmed);
        match readers[tail].start_read(0, READ_SLOT_BUF_SIZE) {
            Ok(None) => {
                slot_states[tail] = ReadSlotState::Pending;
                *read_count += 1;
            }
            Ok(Some(0)) => {
                *saw_disconnect = true;
                break;
            }
            Ok(Some(n)) => {
                slot_states[tail] = ReadSlotState::Ready(n);
                *read_count += 1;
            }
            Err(_) => {
                *saw_disconnect = true;
                break;
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn drain_completed_reads(
    ctx: &mut Lim2SessionContext<'_>,
    readers: &mut [OverlappedReadOp; READ_PIPELINE_DEPTH],
    slot_states: &mut [ReadSlotState; READ_PIPELINE_DEPTH],
    read_head: &mut usize,
    read_count: &mut usize,
    saw_disconnect: &mut bool,
    decoder: &mut FrameDecoder,
    decoded_frames: &mut Vec<ServerFrame>,
    pending: &mut HashMap<u64, PendingRequest>,
    session_id: &mut String,
    latest_hello_req_id: &u64,
    last_settings_epoch: &mut Option<u64>,
    active_candidate_gen: &mut Option<u64>,
) -> Result<(), DisconnectReason> {
    while *read_count > 0 {
        let slot = *read_head;
        let n = match slot_states[slot] {
            ReadSlotState::Ready(n) => {
                slot_states[slot] = ReadSlotState::Disarmed;
                *read_count -= 1;
                *read_head = (*read_head + 1) % READ_PIPELINE_DEPTH;
                n
            }
            ReadSlotState::Pending => match readers[slot].complete_if_ready(false) {
                Ok(Some(0)) => {
                    slot_states[slot] = ReadSlotState::Disarmed;
                    *read_count -= 1;
                    *read_head = (*read_head + 1) % READ_PIPELINE_DEPTH;
                    *saw_disconnect = true;
                    continue;
                }
                Ok(Some(n)) => {
                    slot_states[slot] = ReadSlotState::Disarmed;
                    *read_count -= 1;
                    *read_head = (*read_head + 1) % READ_PIPELINE_DEPTH;
                    n
                }
                Ok(None) => break,
                Err(_) => {
                    slot_states[slot] = ReadSlotState::Disarmed;
                    *read_count -= 1;
                    *read_head = (*read_head + 1) % READ_PIPELINE_DEPTH;
                    *saw_disconnect = true;
                    continue;
                }
            },
            ReadSlotState::Disarmed => break,
        };

        process_read_bytes(
            ctx,
            &readers[slot].buffer()[..n],
            decoder,
            decoded_frames,
            pending,
            session_id,
            latest_hello_req_id,
            last_settings_epoch,
            active_candidate_gen,
        )?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn process_read_bytes(
    ctx: &mut Lim2SessionContext<'_>,
    bytes: &[u8],
    decoder: &mut FrameDecoder,
    frames: &mut Vec<ServerFrame>,
    pending: &mut HashMap<u64, PendingRequest>,
    session_id: &mut String,
    latest_hello_req_id: &u64,
    last_settings_epoch: &mut Option<u64>,
    active_candidate_gen: &mut Option<u64>,
) -> Result<(), DisconnectReason> {
    frames.clear();
    if decoder.feed(bytes, frames).is_err() {
        record_metric(ctx.metrics, |m| m.errors += 1);
        return Err(DisconnectReason::Protocol);
    }

    for frame in frames.drain(..) {
        match frame {
            ServerFrame::Push(ServerPush::SettingsChanged {
                settings_epoch,
                settings,
            }) => {
                record_metric(ctx.metrics, |m| m.push_events_received += 1);
                *last_settings_epoch = Some(settings_epoch);
                (ctx.emit_event)(WorkerEvent::SettingsUpdated(settings));
            }
            ServerFrame::Response {
                req_id,
                settings_epoch,
                result,
            } => {
                record_metric(ctx.metrics, |m| m.responses_received += 1);
                let Some(entry) = pending.remove(&req_id) else {
                    continue;
                };
                match (entry, result) {
                    (
                        PendingRequest::Hello { initial },
                        Ok(ServerResp::Welcome {
                            session_id: sid,
                            settings,
                            ..
                        }),
                    ) => {
                        if req_id == *latest_hello_req_id {
                            *session_id = normalize_session_id(&sid);
                        }
                        if initial {
                            *last_settings_epoch = Some(settings_epoch);
                            (ctx.emit_event)(WorkerEvent::SettingsUpdated(settings));
                            (ctx.emit_event)(WorkerEvent::SessionReady);
                        } else if *last_settings_epoch != Some(settings_epoch) {
                            *last_settings_epoch = Some(settings_epoch);
                            (ctx.emit_event)(WorkerEvent::SettingsUpdated(settings));
                        }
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
                        *last_settings_epoch = Some(settings_epoch);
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

#[allow(clippy::too_many_arguments)]
fn flush_queued_commands(
    ctx: &Lim2SessionContext<'_>,
    writer: &mut OverlappedWriteOp,
    pending: &mut HashMap<u64, PendingRequest>,
    next_req_id: &mut u64,
    session_id: &mut String,
    session_warmed: &mut bool,
    latest_hello_req_id: &mut u64,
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
            WorkerCommand::SwitchSession {
                session_id: target_sid,
                warmup,
            } => {
                let next_sid = normalize_session_id(&target_sid);
                {
                    let mut ds = ctx
                        .desired_session
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    ds.session_id = next_sid.clone();
                    ds.warmup = warmup;
                }
                if next_sid == *session_id && (!warmup || *session_warmed) {
                    continue;
                }

                // If switching sessions while a candidate query is still in flight on the
                // old session, advance the old session's cancel watermark before switching.
                if next_sid != *session_id
                    && let Some(prev_gen) = active_candidate_gen.take()
                {
                    let cancel_id = *next_req_id;
                    *next_req_id += 1;
                    let cancel_frame = ClientFrame {
                        req_id: cancel_id,
                        msg: ClientMsg::CancelGeneration {
                            session_id: session_id.clone(),
                            up_to_generation: prev_gen,
                        },
                    };
                    let bytes = encode_lim2_frame(&cancel_frame)
                        .map_err(|_| DisconnectReason::Protocol)?;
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

                *session_id = next_sid.clone();
                *session_warmed = warmup;

                let req_id = *next_req_id;
                *next_req_id += 1;
                *latest_hello_req_id = req_id;
                let frame = ClientFrame {
                    req_id,
                    msg: ClientMsg::Hello {
                        proto_ver: LIM2_PROTO_VERSION,
                        session_id: next_sid,
                        warmup,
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
                pending.insert(req_id, PendingRequest::Hello { initial: false });
                record_metric(ctx.metrics, |m| m.requests_sent += 1);
            }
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
                            session_id: session_id.clone(),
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
                        session_id: session_id.clone(),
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
                        session_id: session_id.clone(),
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
                        session_id: session_id.clone(),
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
