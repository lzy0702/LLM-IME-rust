use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::ProtoError;

pub const FALLBACK_ADMIN_URL: &str = "http://127.0.0.1:40001/admin";
pub const MAX_DISCOVERY_BYTES: usize = 16 * 1024;
pub const MAX_DISCOVERY_URL_LEN: usize = 2048;
pub const MAX_UNIX_SOCKET_PATH_BYTES: usize = 100;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ServerDiscovery {
    pub url: Option<String>,
    pub host: Option<String>,
    pub port: Option<u16>,
    pub pid: Option<u32>,
    pub instance_id: Option<String>,
    pub started_at: Option<String>,
}

impl ServerDiscovery {
    pub fn parse_bytes(bytes: &[u8]) -> Result<Self, ProtoError> {
        if bytes.len() > MAX_DISCOVERY_BYTES {
            return Err(ProtoError::InvalidJson(format!(
                "discovery payload exceeds {MAX_DISCOVERY_BYTES} bytes"
            )));
        }
        let text = std::str::from_utf8(bytes)
            .map_err(|e| ProtoError::InvalidJson(format!("invalid UTF-8: {e}")))?;
        serde_json::from_str(text).map_err(|e| ProtoError::InvalidJson(e.to_string()))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BackendLaunchConfig {
    pub script_path: String,
    pub working_directory: String,
    pub marker: String,
    pub data_directory: String,
    pub pipe_path: String,
}

impl BackendLaunchConfig {
    pub fn parse_and_retarget(
        contents: &str,
        session_id: Option<u32>,
    ) -> Result<Self, ProtoError> {
        if contents.len() > MAX_DISCOVERY_BYTES {
            return Err(ProtoError::InvalidLaunchConfig(format!(
                "launch config exceeds {MAX_DISCOVERY_BYTES} bytes"
            )));
        }
        let contents = contents.strip_prefix('\u{FEFF}').unwrap_or(contents);
        let mut lines = contents.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l));

        let script_path = lines.next().unwrap_or("").to_string();
        let working_directory = lines.next().unwrap_or("").to_string();
        let marker = lines.next().unwrap_or("").to_string();
        let raw_data_dir = lines.next().unwrap_or("");
        let raw_pipe = lines.next().unwrap_or("");

        let mut data_directory = if !raw_data_dir.is_empty() && !raw_data_dir.starts_with('#') {
            raw_data_dir.to_string()
        } else {
            String::new()
        };

        let mut pipe_path = if !raw_pipe.is_empty() {
            normalize_pipe_name(raw_pipe)
        } else {
            String::new()
        };

        if let Some(sid) = session_id
            && sid != 0
        {
            pipe_path = retarget_session_pipe(pipe_path, sid);
            data_directory = retarget_session_data_directory(data_directory, sid);
        }

        Ok(Self {
            script_path,
            working_directory,
            marker,
            data_directory,
            pipe_path,
        })
    }
}

/// Returns the default macOS application support directory for a non-empty `HOME` value.
pub fn default_macos_data_dir(home: Option<&str>) -> Option<PathBuf> {
    let trimmed = home?.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(PathBuf::from(trimmed).join("Library/Application Support/llm-ime"))
}

/// Resolves the Unix domain socket path for `lim2.sock`.
///
/// Honors a non-empty trimmed `env_override` directly. Otherwise prefers
/// `<data_dir>/runtime/lim2.sock` when its UTF-8/encoded byte length is at most
/// `MAX_UNIX_SOCKET_PATH_BYTES` (leaving headroom under macOS's 104-byte `sun_path`),
/// falling back to `/tmp/llm-ime-<uid>/lim2.sock`.
pub fn resolve_unix_socket_path(
    data_dir: &Path,
    uid: u32,
    env_override: Option<&str>,
) -> PathBuf {
    if let Some(raw) = env_override {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    let preferred = data_dir.join("runtime/lim2.sock");
    if preferred.as_os_str().as_encoded_bytes().len() <= MAX_UNIX_SOCKET_PATH_BYTES {
        preferred
    } else {
        PathBuf::from(format!("/tmp/llm-ime-{uid}/lim2.sock"))
    }
}

fn normalize_pipe_name(name: &str) -> String {
    if name.starts_with('/') || name.starts_with(r"\\.\pipe\") || name.starts_with(r"\\?\pipe\") {
        name.to_string()
    } else {
        format!(r"\\.\pipe\{name}")
    }
}

fn all_ascii_digits(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit())
}

fn retarget_session_pipe(pipe: String, session_id: u32) -> String {
    const PREFIX: &str = r"\\.\pipe\llm_ime_s";
    if pipe.len() <= PREFIX.len() {
        return pipe;
    }
    let lowered = pipe.to_ascii_lowercase();
    if !lowered.starts_with(PREFIX) {
        return pipe;
    }
    if !all_ascii_digits(&pipe[PREFIX.len()..]) {
        return pipe;
    }
    format!("{PREFIX}{session_id}")
}

fn retarget_session_data_directory(directory: String, session_id: u32) -> String {
    const MARKER: &str = r"\llm-ime\sessions\";
    let normalized = directory.replace('/', "\\");
    let lowered = normalized.to_ascii_lowercase();
    let Some(pos) = lowered.rfind(MARKER) else {
        return directory;
    };
    let leaf = pos + MARKER.len();
    if !all_ascii_digits(&lowered[leaf..]) {
        return directory;
    }
    format!("{}{session_id}", &normalized[..leaf])
}

fn is_valid_web_url(url: &str) -> bool {
    if url.len() > MAX_DISCOVERY_URL_LEN || url.chars().count() > MAX_DISCOVERY_URL_LEN {
        return false;
    }
    if !url.starts_with("http://") && !url.starts_with("https://") {
        return false;
    }
    !url.chars().any(|ch| (ch as u32) <= 0x20 || ch as u32 == 0x7f)
}

pub fn admin_page_url_from_discovery(bytes: Option<&[u8]>) -> String {
    let Some(bytes) = bytes else {
        return FALLBACK_ADMIN_URL.to_string();
    };
    let Ok(discovery) = ServerDiscovery::parse_bytes(bytes) else {
        return FALLBACK_ADMIN_URL.to_string();
    };
    let Some(mut url) = discovery.url else {
        return FALLBACK_ADMIN_URL.to_string();
    };
    if !is_valid_web_url(&url) {
        return FALLBACK_ADMIN_URL.to_string();
    }
    while url.len() > 1 && url.ends_with('/') {
        url.pop();
    }
    if !url.ends_with("/admin") {
        url.push_str("/admin");
    }
    url
}

pub const FALLBACK_SERVER_HOST: &str = "127.0.0.1";
pub const FALLBACK_SERVER_PORT: u16 = 40001;

fn is_valid_host(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= 255
        && !host
            .chars()
            .any(|ch| (ch as u32) <= 0x20 || ch as u32 == 0x7f || ch == '/' || ch == '\\')
}

fn parse_host_port_from_url(url: &str) -> Option<(String, u16)> {
    if !is_valid_web_url(url) {
        return None;
    }
    let rest = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))?;
    let authority = rest.split('/').next()?;
    let (host, port_str) = authority.rsplit_once(':')?;
    let host = host.trim_start_matches('[').trim_end_matches(']');
    if !is_valid_host(host) {
        return None;
    }
    let port: u16 = port_str.parse().ok()?;
    if port == 0 {
        return None;
    }
    Some((host.to_string(), port))
}

/// Resolves `(host, port)` from `runtime/server.json`, falling back to `127.0.0.1:40001`.
pub fn server_host_port_from_discovery(bytes: Option<&[u8]>) -> (String, u16) {
    let Some(bytes) = bytes else {
        return (FALLBACK_SERVER_HOST.to_string(), FALLBACK_SERVER_PORT);
    };
    let Ok(discovery) = ServerDiscovery::parse_bytes(bytes) else {
        return (FALLBACK_SERVER_HOST.to_string(), FALLBACK_SERVER_PORT);
    };
    let explicit_host = discovery.host.filter(|h| is_valid_host(h));
    let explicit_port = discovery.port.filter(|&p| p > 0);
    if let (Some(host), Some(port)) = (explicit_host.clone(), explicit_port) {
        return (host, port);
    }
    if let Some(url) = discovery.url.as_deref()
        && let Some((u_host, u_port)) = parse_host_port_from_url(url)
    {
        return (
            explicit_host.unwrap_or(u_host),
            explicit_port.unwrap_or(u_port),
        );
    }
    (
        explicit_host.unwrap_or_else(|| FALLBACK_SERVER_HOST.to_string()),
        explicit_port.unwrap_or(FALLBACK_SERVER_PORT),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_and_retarget_updates_numeric_session_suffixes_and_strips_bom() {
        let contents = "\u{FEFF}C:\\app\\start-backend-hidden.vbs\r\n\
                        C:\\app\\backend\r\n\
                        # llm-ime-installer\r\n\
                        C:\\Users\\u\\AppData\\Local\\llm-ime\\sessions\\1\r\n\
                        \\\\.\\pipe\\llm_ime_s1\r\n";
        let cfg = BackendLaunchConfig::parse_and_retarget(contents, Some(7)).unwrap();
        assert_eq!(cfg.script_path, "C:\\app\\start-backend-hidden.vbs");
        assert_eq!(cfg.working_directory, "C:\\app\\backend");
        assert_eq!(cfg.marker, "# llm-ime-installer");
        assert_eq!(
            cfg.data_directory,
            "C:\\Users\\u\\AppData\\Local\\llm-ime\\sessions\\7"
        );
        assert_eq!(cfg.pipe_path, "\\\\.\\pipe\\llm_ime_s7");
    }

    #[test]
    fn parse_and_retarget_normalizes_forward_slashes_in_session_dir() {
        let contents = "C:\\app\\start-backend-hidden.vbs\n\
                        C:\\app\\backend\n\
                        # llm-ime-installer\n\
                        C:\\Users\\alice\\AppData\\Local\\llm-ime/sessions/2\n\
                        \\\\.\\pipe\\llm_ime_s2\n";
        let cfg = BackendLaunchConfig::parse_and_retarget(contents, Some(1)).unwrap();
        assert_eq!(
            cfg.data_directory,
            "C:\\Users\\alice\\AppData\\Local\\llm-ime\\sessions\\1"
        );
        assert_eq!(cfg.pipe_path, "\\\\.\\pipe\\llm_ime_s1");
    }

    #[test]
    fn parse_and_retarget_preserves_non_numeric_suffix_and_custom_paths() {
        let contents = "C:\\app\\start.vbs\n\
                        C:\\app\\backend\n\
                        # llm-ime-installer\n\
                        C:\\Users\\u\\AppData\\Local\\llm-ime\\sessions\\1custom\n\
                        \\\\.\\pipe\\llm_ime_s99x\n";
        let cfg = BackendLaunchConfig::parse_and_retarget(contents, Some(3)).unwrap();
        assert_eq!(
            cfg.data_directory,
            "C:\\Users\\u\\AppData\\Local\\llm-ime\\sessions\\1custom"
        );
        assert_eq!(cfg.pipe_path, "\\\\.\\pipe\\llm_ime_s99x");
    }

    #[test]
    fn parse_and_retarget_rejects_oversized_config() {
        let huge = "a".repeat(MAX_DISCOVERY_BYTES + 1);
        assert!(BackendLaunchConfig::parse_and_retarget(&huge, Some(1)).is_err());
    }

    #[test]
    fn parse_and_retarget_normalizes_bare_pipe_and_ignores_comment_data_dir() {
        let contents = "s.vbs\nw\n# marker\n# commented\nllm_ime_s12\n";
        let cfg = BackendLaunchConfig::parse_and_retarget(contents, Some(4)).unwrap();
        assert_eq!(cfg.data_directory, "");
        assert_eq!(cfg.pipe_path, "\\\\.\\pipe\\llm_ime_s4");
    }

    #[test]
    fn admin_page_url_from_discovery_normalizes_valid_urls() {
        let a = br#"{"url":"http://127.0.0.1:41234/"}"#;
        assert_eq!(
            admin_page_url_from_discovery(Some(a)),
            "http://127.0.0.1:41234/admin"
        );
        let b = br#"{"url":"https://127.0.0.1:41234/admin/"}"#;
        assert_eq!(
            admin_page_url_from_discovery(Some(b)),
            "https://127.0.0.1:41234/admin"
        );
    }

    #[test]
    fn admin_page_url_from_discovery_falls_back_on_invalid_inputs() {
        assert_eq!(admin_page_url_from_discovery(None), FALLBACK_ADMIN_URL);
        let too_big = vec![b' '; MAX_DISCOVERY_BYTES + 1];
        assert_eq!(
            admin_page_url_from_discovery(Some(&too_big)),
            FALLBACK_ADMIN_URL
        );
        let ftp = br#"{"url":"ftp://127.0.0.1:41234"}"#;
        assert_eq!(
            admin_page_url_from_discovery(Some(ftp)),
            FALLBACK_ADMIN_URL
        );
        let ctrl = br#"{"url":"http://127.0.0.1:41234/\nadmin"}"#;
        assert_eq!(
            admin_page_url_from_discovery(Some(ctrl)),
            FALLBACK_ADMIN_URL
        );
        let space = br#"{"url":"http://127.0.0.1:41234/my admin"}"#;
        assert_eq!(
            admin_page_url_from_discovery(Some(space)),
            FALLBACK_ADMIN_URL
        );
        let long_url = format!(
            r#"{{"url":"http://127.0.0.1:41234/{}"}}"#,
            "a".repeat(MAX_DISCOVERY_URL_LEN)
        );
        assert_eq!(
            admin_page_url_from_discovery(Some(long_url.as_bytes())),
            FALLBACK_ADMIN_URL
        );
    }

    #[test]
    fn server_host_port_from_discovery_resolves_explicit_url_and_fallback() {
        assert_eq!(
            server_host_port_from_discovery(None),
            ("127.0.0.1".into(), 40001)
        );
        assert_eq!(
            server_host_port_from_discovery(Some(
                br#"{"host":"127.0.0.1","port":45123,"url":"http://127.0.0.1:45123"}"#
            )),
            ("127.0.0.1".into(), 45123)
        );
        assert_eq!(
            server_host_port_from_discovery(Some(br#"{"url":"http://localhost:49000/admin"}"#)),
            ("localhost".into(), 49000)
        );
        assert_eq!(
            server_host_port_from_discovery(Some(br#"{"port":0}"#)),
            ("127.0.0.1".into(), 40001)
        );
    }
}
