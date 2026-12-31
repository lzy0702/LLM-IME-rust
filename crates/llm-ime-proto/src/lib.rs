#![forbid(unsafe_code)]

pub mod discovery;
pub mod env_file;
pub mod lim2;
pub mod model_catalog;
pub mod settings;
pub mod utf16;

pub use discovery::{
    BackendLaunchConfig, FALLBACK_ADMIN_URL, FALLBACK_SERVER_HOST, FALLBACK_SERVER_PORT,
    MAX_DISCOVERY_BYTES, MAX_DISCOVERY_URL_LEN, MAX_UNIX_SOCKET_PATH_BYTES, ServerDiscovery,
    admin_page_url_from_discovery, default_macos_data_dir, resolve_unix_socket_path,
    server_host_port_from_discovery,
};
pub use env_file::{merge_env_file_lines, read_env_file_value, remove_env_file_entry};
pub use lim2::{
    ClientFrame, ClientMsg, LIM2_MAGIC, LIM2_PROTO_VERSION, MAX_FRAME_BYTES, RpcError,
    RpcErrorCode, ServerFrame, ServerPush, ServerResp, WireCandidate, decode_lim2_header,
    decode_lim2_payload, encode_lim2_frame,
};
pub use model_catalog::{
    DEFAULT_FALLBACK_MODEL_ID, ModelCatalog, ModelCatalogEntry, NextModelResolution,
    NextModelSource, resolve_next_model, scan_model_catalog, scan_model_catalog_multi,
};
pub use settings::{
    BackendSettings, BackendSettingsPatch, CharsetMode, DevicePreference, FrontendSettings,
    FrontendSettingsPatch, PageKeySettings, PageKeySettingsPatch, PunctStyle,
    normalize_device_preference,
};
pub use utf16::{utf8_to_wide_strict, wide_to_utf8_strict};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProtoError {
    #[error("invalid JSON: {0}")]
    InvalidJson(String),
    #[error("invalid setting: {0}")]
    InvalidSetting(String),
    #[error("backend error: {0}")]
    BackendError(String),
    #[error("invalid launch config: {0}")]
    InvalidLaunchConfig(String),
    #[error("invalid UTF-16: {0}")]
    InvalidUtf16(String),
    #[error("bad LIM2 magic")]
    BadMagic,
    #[error("LIM2 frame exceeds maximum size")]
    FrameTooLarge,
    #[error("postcard error: {0}")]
    Postcard(String),
    #[error("legacy wire error: {0}")]
    LegacyWire(String),
    #[error("I/O error: {0}")]
    Io(String),
}
