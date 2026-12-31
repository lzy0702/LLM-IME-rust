use llm_ime_proto::legacy::json_rpc::{
    LegacyCandidatesResp, encode_legacy_json_line, parse_legacy_candidates_response,
};
use llm_ime_proto::legacy::lim1::encode_lim1_frame;
use llm_ime_proto::legacy::msgpack::MsgValue;
use llm_ime_proto::ProtoError;
use windows::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_BROKEN_PIPE, ERROR_FILE_NOT_FOUND, ERROR_NO_DATA,
    ERROR_PIPE_NOT_CONNECTED, ERROR_SEM_TIMEOUT, ERROR_TIMEOUT, WIN32_ERROR,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_SHARE_NONE, OPEN_EXISTING, ReadFile,
    WriteFile,
};
use windows::Win32::System::Pipes::{PIPE_READMODE_BYTE, SetNamedPipeHandleState, WaitNamedPipeW};
use windows::core::HSTRING;

use crate::ipc::overlapped::OwnedHandle;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LegacyPipeError {
    Transient(u32),
    AccessDenied,
    NonLim1Response,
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

/// Temporary Phase 1 half-duplex client for `apps/backend-cpp`.
///
/// Enforces the transient-error non-downgrade invariant and guarantees `commit`
/// never auto-retries within the same call.
pub struct LegacyPipeClient {
    pipe_path: String,
    timeout_ms: u32,
    binary_mode: bool,
    transport: Option<LegacyTransport>,
}

impl LegacyPipeClient {
    pub fn new(pipe_path: impl Into<String>, timeout_ms: u32) -> Self {
        Self {
            pipe_path: pipe_path.into(),
            timeout_ms: timeout_ms.max(1),
            binary_mode: true,
            transport: None,
        }
    }

    pub fn with_transport(timeout_ms: u32, transport: LegacyTransport) -> Self {
        Self {
            pipe_path: String::new(),
            timeout_ms: timeout_ms.max(1),
            binary_mode: true,
            transport: Some(transport),
        }
    }

    pub fn is_binary_mode(&self) -> bool {
        self.binary_mode
    }

    pub fn query_candidates(
        &mut self,
        keys: &str,
        limit: usize,
    ) -> Result<LegacyCandidatesResp, LegacyPipeError> {
        let payload = if self.binary_mode {
            let msg = MsgValue::Map(vec![
                ("type".into(), MsgValue::String("candidates".into())),
                ("keys".into(), MsgValue::String(keys.to_owned())),
                ("limit".into(), MsgValue::UInt(limit as u64)),
            ]);
            encode_lim1_frame(&msg).map_err(LegacyPipeError::Protocol)?
        } else {
            encode_legacy_json_line("candidates", "default", Some(keys), None).into_bytes()
        };

        let resp = match self.exchange_once(&payload) {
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
            return Err(LegacyPipeError::NonLim1Response);
        }

        parse_legacy_candidates_response(&resp).map_err(LegacyPipeError::Protocol)
    }

    /// Sends a transactional `commit` frame exactly once. Never auto-retries.
    pub fn commit(
        &mut self,
        text: &str,
        is_new: bool,
        update: bool,
        learn: bool,
    ) -> Result<(), LegacyPipeError> {
        let payload = if self.binary_mode {
            let msg = MsgValue::Map(vec![
                ("type".into(), MsgValue::String("commit".into())),
                ("text".into(), MsgValue::String(text.to_owned())),
                ("isNew".into(), MsgValue::Bool(is_new)),
                ("update".into(), MsgValue::Bool(update)),
                ("learn".into(), MsgValue::Bool(learn)),
            ]);
            encode_lim1_frame(&msg).map_err(LegacyPipeError::Protocol)?
        } else {
            encode_legacy_json_line("commit", "default", None, Some((text, is_new, update)))
                .into_bytes()
        };

        match self.exchange_once(&payload) {
            Ok(_) => Ok(()),
            Err(err) => {
                if should_fallback_to_json(&err) {
                    self.binary_mode = false;
                }
                Err(err)
            }
        }
    }

    fn exchange_once(&mut self, payload: &[u8]) -> Result<Vec<u8>, LegacyPipeError> {
        if let Some(transport) = self.transport.as_mut() {
            return transport(payload, self.timeout_ms);
        }
        send_pipe_once(&self.pipe_path, payload, self.timeout_ms)
    }
}

fn map_win32_error(err: &windows_core::Error) -> LegacyPipeError {
    let code = WIN32_ERROR::from_error(err).map(|w| w.0).unwrap_or(0);
    if code == ERROR_ACCESS_DENIED.0 {
        LegacyPipeError::AccessDenied
    } else if is_transient_pipe_error(code) {
        LegacyPipeError::Transient(code)
    } else {
        LegacyPipeError::Io(code)
    }
}

fn send_pipe_once(
    pipe_path: &str,
    payload: &[u8],
    timeout_ms: u32,
) -> Result<Vec<u8>, LegacyPipeError> {
    let wide = HSTRING::from(pipe_path);
    let handle = unsafe {
        CreateFileW(
            &wide,
            FILE_GENERIC_READ.0 | FILE_GENERIC_WRITE.0,
            FILE_SHARE_NONE,
            None,
            OPEN_EXISTING,
            windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )
    }
    .map_err(|e| {
        if WIN32_ERROR::from_error(&e) == Some(windows::Win32::Foundation::ERROR_PIPE_BUSY) {
            let _ = unsafe { WaitNamedPipeW(&wide, timeout_ms) };
            LegacyPipeError::Transient(ERROR_SEM_TIMEOUT.0)
        } else {
            map_win32_error(&e)
        }
    })?;

    let owned = OwnedHandle::new(handle);
    let mode = PIPE_READMODE_BYTE;
    let _ = unsafe { SetNamedPipeHandleState(owned.raw(), Some(&mode), None, None) };

    let mut written = 0u32;
    unsafe { WriteFile(owned.raw(), Some(payload), Some(&mut written), None) }
        .map_err(|e| map_win32_error(&e))?;

    let mut buf = vec![0u8; 65536];
    let mut read = 0u32;
    unsafe { ReadFile(owned.raw(), Some(&mut buf), Some(&mut read), None) }
        .map_err(|e| map_win32_error(&e))?;
    buf.truncate(read as usize);
    Ok(buf)
}
