#![forbid(unsafe_code)]

pub mod discovery;
pub mod env_file;
pub mod settings;
pub mod utf16;

pub use discovery::{
    BackendLaunchConfig, FALLBACK_ADMIN_URL, MAX_DISCOVERY_BYTES, MAX_DISCOVERY_URL_LEN,
    ServerDiscovery, admin_page_url_from_discovery,
};
pub use env_file::{merge_env_file_lines, read_env_file_value, remove_env_file_entry};
pub use settings::{
    CharsetMode, FrontendSettings, FrontendSettingsPatch, PageKeySettings, PunctStyle,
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
}
