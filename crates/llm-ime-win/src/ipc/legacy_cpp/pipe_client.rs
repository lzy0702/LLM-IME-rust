use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use llm_ime_proto::legacy::json_rpc::{
    LegacyCandidatesResp, encode_legacy_json_line, encode_legacy_lim1_request,
    parse_legacy_candidates_response, validate_legacy_backend_response,
};
use llm_ime_proto::{MAX_FRAME_BYTES, ProtoError};
use windows::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_BROKEN_PIPE, ERROR_FILE_NOT_FOUND, ERROR_NO_DATA, ERROR_PIPE_BUSY,
    ERROR_PIPE_NOT_CONNECTED, ERROR_SEM_TIMEOUT, ERROR_TIMEOUT, HANDLE, INVALID_HANDLE_VALUE,
    WAIT_OBJECT_0, WAIT_TIMEOUT, WIN32_ERROR,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_OVERLAPPED, FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_SHARE_NONE,
    OPEN_EXISTING,
};
use windows::Win32::System::Pipes::{PIPE_READMODE_BYTE, SetNamedPipeHandleState, WaitNamedPipeW};
use windows::Win32::System::Threading::{ResetEvent, WaitForMultipleObjects};
use windows::core::HSTRING;

use crate::ipc::overlapped::{OverlappedReadOp, OverlappedWriteOp, OwnedHandle};

const LEGACY_CANDIDATE_PAGE_SIZE: usize = 512;
const LEGACY_IO_BUF_SIZE: usize = 65536;

static NEXT_LEGACY_SESSION_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LegacyPipeError {
    Transient(u32),
    AccessDenied,
    NonLim1Response,
    Cancelled,
    Protocol(ProtoError),
    Io(u32),
}

/// Returns `true` for transient Win32 pipe errors that must fail cleanly in
/// 1x timeout budget while keeping `binary_mode = true`.
pub fn is_transient_pipe_error(err: u32) -> bool {
    matches!(
        err,
        x if x == ERROR_BROKEN_PIPE.0
            || x == ERROR_PIPE_NOT_CONNECTED.0
            || x == ERROR_NO_DATA.0
            || x == ERROR_TIMEOUT.0
            || x == ERROR_SEM_TIMEOUT.0
            || x == ERROR_FILE_NOT_FOUND.0
    )
}

/// Returns `true` only when the error requires downgrading from `LIM1`
/// MessagePack framing to line-delimited JSON.
pub fn should_fallback_to_json(err: &LegacyPipeError) -> bool {
    matches!(
        err,
        LegacyPipeError::AccessDenied | LegacyPipeError::NonLim1Response
    )
}

pub type LegacyTransport = Box<dyn FnMut(&[u8], u32) -> Result<Vec<u8>, LegacyPipeError>>;

/// Cooperative cancellation handle for overlapped `candidates` queries.
///
/// When `wake_event` or `shutdown_event` fires and `is_cancelled()` returns `true`,
/// `LegacyPipeClient` cancels & drains pending overlapped I/O and closes the pipe
/// handle so `apps/backend-cpp`'s per-connection watcher aborts the stale decode epoch.
pub struct LegacyCancelToken<'a> {
    pub wake_event: HANDLE,
    pub shutdown_event: HANDLE,
    pub is_cancelled: &'a dyn Fn() -> bool,
}

/// Temporary Phase 1 half-duplex client for `apps/backend-cpp`.
///
/// Enforces exact `apps/backend-cpp/src/protocol.cpp:30-40` wire fields, the
/// transient-error non-downgrade invariant, full `LIM1` (`8 + be_u32_len`) / `\n`
/// JSON frame reads, overlapped cancel-on-newer-generation, and guarantees `commit`
/// never auto-retries within the same call.
pub struct LegacyPipeClient {
    pipe_path: String,
    session_id: String,
    timeout_ms: u32,
    binary_mode: bool,
    pipe: Option<OwnedHandle>,
    transport: Option<LegacyTransport>,
}

impl LegacyPipeClient {
    pub fn new(pipe_path: impl Into<String>, timeout_ms: u32) -> Self {
        let seq = NEXT_LEGACY_SESSION_ID.fetch_add(1, Ordering::Relaxed);
        let session_id = format!("tsf-{}-{seq}", std::process::id());
        Self {
            pipe_path: pipe_path.into(),
            session_id,
            timeout_ms: timeout_ms.max(1),
            binary_mode: true,
            pipe: None,
            transport: None,
        }
    }

    pub fn with_transport(timeout_ms: u32, transport: LegacyTransport) -> Self {
        Self {
            pipe_path: String::new(),
            session_id: String::from("default"),
            timeout_ms: timeout_ms.max(1),
            binary_mode: true,
            pipe: None,
            transport: Some(transport),
        }
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    pub fn set_session_id(&mut self, session_id: impl Into<String>) {
        self.session_id = session_id.into();
    }

    pub fn is_binary_mode(&self) -> bool {
        self.binary_mode
    }

    pub fn close_pipe(&mut self) {
        self.pipe = None;
    }

    pub fn create_session(&mut self) -> Result<(), LegacyPipeError> {
        self.simple_control("session")
    }

    pub fn warmup(&mut self) -> Result<(), LegacyPipeError> {
        self.simple_control("warmup")
    }

    pub fn reset(&mut self) -> Result<(), LegacyPipeError> {
        self.simple_control("reset")
    }

    pub fn query_candidates(
        &mut self,
        keys: &str,
        limit: usize,
    ) -> Result<LegacyCandidatesResp, LegacyPipeError> {
        self.query_candidates_with_cancel(keys, limit, None)
    }

    pub fn query_candidates_with_cancel(
        &mut self,
        keys: &str,
        limit: usize,
        cancel: Option<&LegacyCancelToken<'_>>,
    ) -> Result<LegacyCandidatesResp, LegacyPipeError> {
        let page_size = if limit == 0 {
            LEGACY_CANDIDATE_PAGE_SIZE
        } else {
            limit
        };
        let payload = self.encode_request("candidates", Some((keys, page_size)), None)?;

        let resp = match self.exchange_once(&payload, self.timeout_ms, cancel) {
            Ok(bytes) => bytes,
            Err(err) => {
                if should_fallback_to_json(&err) {
                    self.binary_mode = false;
                }
                return Err(err);
            }
        };

        if self.binary_mode && (resp.len() < 4 || &resp[..4] != b"LIM1") {
            self.binary_mode = false;
            self.close_pipe();
            return Err(LegacyPipeError::NonLim1Response);
        }

        parse_legacy_candidates_response(&resp).map_err(|e| {
            self.close_pipe();
            LegacyPipeError::Protocol(e)
        })
    }

    /// Sends a transactional `commit` frame exactly once. Never auto-retries.
    pub fn commit(
        &mut self,
        text: &str,
        is_new: bool,
        update: bool,
        learn: bool,
    ) -> Result<(), LegacyPipeError> {
        let payload = self.encode_request("commit", None, Some((text, is_new, update, learn)))?;

        match self.exchange_once(&payload, self.timeout_ms, None) {
            Ok(resp) => {
                if self.binary_mode && (resp.len() < 4 || &resp[..4] != b"LIM1") {
                    self.binary_mode = false;
                    self.close_pipe();
                    return Err(LegacyPipeError::NonLim1Response);
                }
                validate_legacy_backend_response(&resp).map_err(|e| {
                    self.close_pipe();
                    LegacyPipeError::Protocol(e)
                })
            }
            Err(err) => {
                if should_fallback_to_json(&err) {
                    self.binary_mode = false;
                }
                Err(err)
            }
        }
    }

    fn simple_control(&mut self, req_type: &str) -> Result<(), LegacyPipeError> {
        let payload = self.encode_request(req_type, None, None)?;
        match self.exchange_once(&payload, self.timeout_ms, None) {
            Ok(resp) => {
                if self.binary_mode && (resp.len() < 4 || &resp[..4] != b"LIM1") {
                    self.binary_mode = false;
                    self.close_pipe();
                    return Err(LegacyPipeError::NonLim1Response);
                }
                validate_legacy_backend_response(&resp).map_err(|e| {
                    self.close_pipe();
                    LegacyPipeError::Protocol(e)
                })
            }
            Err(err) => {
                if should_fallback_to_json(&err) {
                    self.binary_mode = false;
                }
                Err(err)
            }
        }
    }

    fn encode_request(
        &self,
        req_type: &str,
        keys: Option<(&str, usize)>,
        commit: Option<(&str, bool, bool, bool)>,
    ) -> Result<Vec<u8>, LegacyPipeError> {
        if self.binary_mode {
            encode_legacy_lim1_request(req_type, &self.session_id, keys, commit)
                .map_err(LegacyPipeError::Protocol)
        } else {
            Ok(encode_legacy_json_line(req_type, &self.session_id, keys, commit).into_bytes())
        }
    }

    fn exchange_once(
        &mut self,
        payload: &[u8],
        timeout_ms: u32,
        cancel: Option<&LegacyCancelToken<'_>>,
    ) -> Result<Vec<u8>, LegacyPipeError> {
        if let Some(transport) = self.transport.as_mut() {
            return transport(payload, timeout_ms);
        }
        let deadline = Instant::now() + Duration::from_millis(u64::from(timeout_ms.max(1)));
        let res = self.exchange_overlapped_pipe(payload, deadline, cancel);
        if res.is_err() {
            // Always close pipe on failure or cancellation so stream framing never desyncs
            // and `apps/backend-cpp` aborts any in-flight decode epoch immediately.
            self.close_pipe();
        }
        res
    }

    fn ensure_connected(&mut self, deadline: Instant) -> Result<HANDLE, LegacyPipeError> {
        if let Some(ref p) = self.pipe {
            return Ok(p.raw());
        }
        let wide = HSTRING::from(self.pipe_path.as_str());
        loop {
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
                Ok(h) if !h.is_invalid() && h != INVALID_HANDLE_VALUE => {
                    let owned = OwnedHandle::new(h);
                    let mode = PIPE_READMODE_BYTE;
                    let _ =
                        unsafe { SetNamedPipeHandleState(owned.raw(), Some(&mode), None, None) };
                    let raw = owned.raw();
                    self.pipe = Some(owned);
                    return Ok(raw);
                }
                Ok(_) => return Err(LegacyPipeError::Transient(ERROR_FILE_NOT_FOUND.0)),
                Err(e) if WIN32_ERROR::from_error(&e) == Some(ERROR_PIPE_BUSY) => {
                    let rem = remaining_ms(deadline);
                    if rem == 0 {
                        return Err(LegacyPipeError::Transient(ERROR_SEM_TIMEOUT.0));
                    }
                    let waited = unsafe { WaitNamedPipeW(&wide, rem) };
                    if !waited.as_bool() {
                        let wait_err = unsafe { windows::Win32::Foundation::GetLastError().0 };
                        let code = if wait_err == 0 {
                            ERROR_SEM_TIMEOUT.0
                        } else {
                            wait_err
                        };
                        return Err(map_win32_code(code));
                    }
                }
                Err(e) => return Err(map_win32_error(&e)),
            }
        }
    }

    fn exchange_overlapped_pipe(
        &mut self,
        payload: &[u8],
        deadline: Instant,
        cancel: Option<&LegacyCancelToken<'_>>,
    ) -> Result<Vec<u8>, LegacyPipeError> {
        if cancel.is_some_and(|c| (c.is_cancelled)()) {
            return Err(LegacyPipeError::Cancelled);
        }

        let raw_pipe = self.ensure_connected(deadline)?;
        let mut writer = OverlappedWriteOp::new(raw_pipe, LEGACY_IO_BUF_SIZE)
            .map_err(|e| map_win32_error(&e))?;
        let write_timeout = remaining_ms(deadline);
        if write_timeout == 0 {
            return Err(LegacyPipeError::Transient(ERROR_TIMEOUT.0));
        }
        writer
            .write_all_blocking(
                payload,
                cancel.map(|c| c.shutdown_event),
                write_timeout,
            )
            .map_err(|e| {
                if cancel.is_some_and(|c| (c.is_cancelled)()) {
                    LegacyPipeError::Cancelled
                } else {
                    map_win32_error(&e)
                }
            })?;

        let mut reader =
            OverlappedReadOp::new(raw_pipe, LEGACY_IO_BUF_SIZE).map_err(|e| map_win32_error(&e))?;
        let mut acc: Vec<u8> = Vec::with_capacity(512);
        let mut expected_lim1_total: Option<usize> = None;

        loop {
            if cancel.is_some_and(|c| (c.is_cancelled)()) {
                let _ = reader.cancel_and_drain();
                return Err(LegacyPipeError::Cancelled);
            }

            // Check whether `acc` already holds a complete frame before issuing another ReadFile.
            if let Some(total) = expected_lim1_total {
                if acc.len() >= total {
                    acc.truncate(total);
                    return Ok(acc);
                }
            } else if self.binary_mode {
                if acc.len() >= 4 && &acc[..4] != b"LIM1" {
                    return Err(LegacyPipeError::NonLim1Response);
                }
                if acc.len() < 4 && acc.contains(&b'\n') {
                    return Err(LegacyPipeError::NonLim1Response);
                }
                if acc.len() >= 8 {
                    let payload_len =
                        u32::from_be_bytes([acc[4], acc[5], acc[6], acc[7]]) as usize;
                    if payload_len > MAX_FRAME_BYTES as usize {
                        return Err(LegacyPipeError::Protocol(ProtoError::FrameTooLarge));
                    }
                    let total = 8 + payload_len;
                    acc.reserve(total.saturating_sub(acc.len()));
                    expected_lim1_total = Some(total);
                    if acc.len() >= total {
                        acc.truncate(total);
                        return Ok(acc);
                    }
                }
            } else {
                if let Some(nl) = acc.iter().position(|&b| b == b'\n') {
                    if nl > MAX_FRAME_BYTES as usize {
                        return Err(LegacyPipeError::Protocol(ProtoError::FrameTooLarge));
                    }
                    acc.truncate(nl);
                    if acc.last() == Some(&b'\r') {
                        acc.pop();
                    }
                    if acc.is_empty() {
                        return Err(LegacyPipeError::Protocol(ProtoError::InvalidJson(
                            "empty pipe response".into(),
                        )));
                    }
                    return Ok(acc);
                }
                if acc.len() > MAX_FRAME_BYTES as usize {
                    return Err(LegacyPipeError::Protocol(ProtoError::FrameTooLarge));
                }
            }

            let want = match expected_lim1_total {
                Some(total) => (total - acc.len()).min(LEGACY_IO_BUF_SIZE),
                None => LEGACY_IO_BUF_SIZE,
            };

            let read_len = match reader.start_read(0, want) {
                Ok(Some(0)) => return Err(LegacyPipeError::Transient(ERROR_BROKEN_PIPE.0)),
                Ok(Some(n)) => n,
                Ok(None) => wait_for_read_chunk(&mut reader, deadline, cancel)?,
                Err(e) => return Err(map_win32_error(&e)),
            };
            acc.extend_from_slice(&reader.buffer()[..read_len]);
        }
    }
}

fn wait_for_read_chunk(
    reader: &mut OverlappedReadOp,
    deadline: Instant,
    cancel: Option<&LegacyCancelToken<'_>>,
) -> Result<usize, LegacyPipeError> {
    loop {
        if cancel.is_some_and(|c| (c.is_cancelled)()) {
            let _ = reader.cancel_and_drain();
            return Err(LegacyPipeError::Cancelled);
        }
        let rem = remaining_ms(deadline);
        if rem == 0 {
            let _ = reader.cancel_and_drain();
            return Err(LegacyPipeError::Transient(ERROR_TIMEOUT.0));
        }

        if let Some(c) = cancel {
            // Wake every <=25ms or immediately when `wake_event`/`shutdown_event` fires.
            let slice_ms = rem.min(25);
            let handles = [reader.event(), c.wake_event, c.shutdown_event];
            let wait = unsafe { WaitForMultipleObjects(&handles, false, slice_ms) };
            match wait.0 {
                x if x == WAIT_OBJECT_0.0 => match reader.complete_if_ready(true) {
                    Ok(Some(0)) => return Err(LegacyPipeError::Transient(ERROR_BROKEN_PIPE.0)),
                    Ok(Some(n)) => return Ok(n),
                    Ok(None) => continue,
                    Err(e) => return Err(map_win32_error(&e)),
                },
                x if x == WAIT_OBJECT_0.0 + 1 || x == WAIT_OBJECT_0.0 + 2 => {
                    if x == WAIT_OBJECT_0.0 + 1 {
                        let _ = unsafe { ResetEvent(c.wake_event) };
                    }
                    if (c.is_cancelled)() {
                        let _ = reader.cancel_and_drain();
                        return Err(LegacyPipeError::Cancelled);
                    }
                    // Unrelated queue wakeup; keep waiting on the same pending read without
                    // calling CancelIoEx unless `is_cancelled()` became true!
                }
                x if x == WAIT_TIMEOUT.0 => continue,
                _ => {
                    let _ = reader.cancel_and_drain();
                    return Err(LegacyPipeError::Transient(ERROR_BROKEN_PIPE.0));
                }
            }
        } else {
            let handles = [reader.event()];
            let wait = unsafe { WaitForMultipleObjects(&handles, false, rem) };
            if wait == WAIT_OBJECT_0 {
                return match reader.complete_if_ready(true) {
                    Ok(Some(0)) => Err(LegacyPipeError::Transient(ERROR_BROKEN_PIPE.0)),
                    Ok(Some(n)) => Ok(n),
                    Ok(None) => Err(LegacyPipeError::Transient(ERROR_TIMEOUT.0)),
                    Err(e) => Err(map_win32_error(&e)),
                };
            }
            let _ = reader.cancel_and_drain();
            let err = if wait == WAIT_TIMEOUT {
                ERROR_TIMEOUT.0
            } else {
                ERROR_BROKEN_PIPE.0
            };
            return Err(LegacyPipeError::Transient(err));
        }
    }
}

fn remaining_ms(deadline: Instant) -> u32 {
    deadline
        .checked_duration_since(Instant::now())
        .map(|d| d.as_millis().min(u128::from(u32::MAX)) as u32)
        .unwrap_or(0)
}

fn map_win32_code(code: u32) -> LegacyPipeError {
    if code == ERROR_ACCESS_DENIED.0 {
        LegacyPipeError::AccessDenied
    } else if is_transient_pipe_error(code) {
        LegacyPipeError::Transient(code)
    } else {
        LegacyPipeError::Io(code)
    }
}

fn map_win32_error(err: &windows_core::Error) -> LegacyPipeError {
    let code = WIN32_ERROR::from_error(err).map(|w| w.0).unwrap_or(0);
    map_win32_code(code)
}
