use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::{FrontendSettings, FrontendSettingsPatch, ProtoError, PunctStyle};

pub const LIM2_MAGIC: [u8; 4] = *b"LIM2";
pub const LIM2_PROTO_VERSION: u16 = 1;
pub const MAX_FRAME_BYTES: u32 = 4 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ClientFrame {
    pub req_id: u64,
    pub msg: ClientMsg,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum ClientMsg {
    /// Initial handshake after connection; returns server snapshot settings and optionally warms the session.
    Hello {
        proto_ver: u16,
        session_id: String,
        warmup: bool,
    },
    /// Request candidates (the only request type cancellable by `CancelGeneration`).
    QueryCandidates {
        session_id: String,
        generation: u64,
        raw_keys: String,
        limit: u16,
    },
    /// In-band generation watermark cancellation without disconnecting the pipe.
    CancelGeneration {
        session_id: String,
        up_to_generation: u64,
    },
    /// Commit text (`is_new=false, update=true` for partial prefix; `is_new=true, update=true` for final commit).
    /// Transactional: backend never aborts `Commit` on `CancelGeneration`.
    Commit {
        session_id: String,
        text: String,
        is_new: bool,
        update: bool,
        learn: bool,
    },
    /// Clear session context and KV history (`MediumOrHigher` only; `LowOrAppContainer` gets `PermissionDenied`).
    ResetSession { session_id: String },
    /// Read frontend live settings snapshot.
    GetSettings,
    /// Lightweight settings patch from language bar menu (`MediumOrHigher` only; `LowOrAppContainer` gets `PermissionDenied`).
    PatchSettings(FrontendSettingsPatch),
    /// Launcher health probe.
    Ping,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum ServerFrame {
    Response {
        req_id: u64,
        settings_epoch: u64,
        result: Result<ServerResp, RpcError>,
    },
    /// Server-initiated push frame broadcast to active pipe connections on settings change.
    Push(ServerPush),
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum ServerResp {
    Welcome {
        proto_ver: u16,
        session_id: String,
        settings: FrontendSettings,
    },
    Candidates {
        generation: u64,
        total: u32,
        items: Vec<WireCandidate>,
        punct_style: PunctStyle,
    },
    /// Lightweight acknowledgement for a `QueryCandidates` terminated early by `CancelGeneration`.
    Cancelled { generation: u64 },
    Committed {
        committed_text: Option<String>,
        punct_style: PunctStyle,
    },
    Settings(FrontendSettings),
    Ack,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WireCandidate {
    pub word: String,
    pub consumed_keys: u16,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum ServerPush {
    SettingsChanged {
        settings_epoch: u64,
        settings: FrontendSettings,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RpcError {
    pub code: RpcErrorCode,
    pub message: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum RpcErrorCode {
    InvalidRequest,
    VersionMismatch,
    InvalidSettingsPatch,
    /// Rejected when a Low-IL or AppContainer client invokes restricted control-plane ops.
    PermissionDenied,
    EngineFailure,
    Internal,
}

/// Encodes a message into a `LIM2` framed buffer: `[b"LIM2", payload_len_le, postcard_payload]`.
pub fn encode_lim2_frame<T: Serialize>(msg: &T) -> Result<Vec<u8>, ProtoError> {
    let payload = postcard::to_allocvec(msg).map_err(|e| ProtoError::Postcard(e.to_string()))?;
    let payload_len = u32::try_from(payload.len()).map_err(|_| ProtoError::FrameTooLarge)?;
    if payload_len > MAX_FRAME_BYTES {
        return Err(ProtoError::FrameTooLarge);
    }
    let mut frame = Vec::with_capacity(8 + payload.len());
    frame.extend_from_slice(&LIM2_MAGIC);
    frame.extend_from_slice(&payload_len.to_le_bytes());
    frame.extend_from_slice(&payload);
    Ok(frame)
}

/// Validates an 8-byte `LIM2` frame header before any payload buffer allocation.
pub fn decode_lim2_header(hdr: [u8; 8]) -> Result<usize, ProtoError> {
    if hdr[..4] != LIM2_MAGIC {
        return Err(ProtoError::BadMagic);
    }
    let len = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]);
    if len > MAX_FRAME_BYTES {
        return Err(ProtoError::FrameTooLarge);
    }
    usize::try_from(len).map_err(|_| ProtoError::FrameTooLarge)
}

/// Decodes a `postcard` v1 payload buffer, enforcing `MAX_FRAME_BYTES` and rejecting trailing bytes.
pub fn decode_lim2_payload<T: DeserializeOwned>(buf: &[u8]) -> Result<T, ProtoError> {
    if buf.len() > MAX_FRAME_BYTES as usize {
        return Err(ProtoError::FrameTooLarge);
    }
    let (msg, rest) =
        postcard::take_from_bytes(buf).map_err(|e| ProtoError::Postcard(e.to_string()))?;
    if !rest.is_empty() {
        return Err(ProtoError::Postcard(
            "trailing bytes in LIM2 payload".into(),
        ));
    }
    Ok(msg)
}
