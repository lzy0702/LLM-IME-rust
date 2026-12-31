use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use llm_ime_proto::ServerDiscovery;

fn temp_sibling_path(path: &Path) -> PathBuf {
    let mut tmp = OsString::from(path.as_os_str());
    tmp.push(".tmp");
    PathBuf::from(tmp)
}

/// Atomically writes `contents` to `path` via a sibling `.tmp` file and rename.
pub fn write_bytes_atomic(path: &Path, contents: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    let tmp = temp_sibling_path(path);
    fs::write(&tmp, contents)?;
    if let Err(err) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(())
}

/// Atomically writes `runtime/server.json` discovery metadata.
pub fn write_discovery_atomic(path: &Path, discovery: &ServerDiscovery) -> io::Result<()> {
    if path.as_os_str().is_empty() {
        return Ok(());
    }
    let mut payload = serde_json::to_string(discovery)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    payload.push('\n');
    write_bytes_atomic(path, payload.as_bytes())
}

/// Deletes `path` only when it parses as a `ServerDiscovery` owned by `instance_id`.
/// Unreadable, malformed, or foreign discovery files are left untouched.
pub fn remove_discovery_if_owned(path: &Path, instance_id: &str) -> io::Result<bool> {
    if path.as_os_str().is_empty() || instance_id.is_empty() {
        return Ok(false);
    }
    let bytes = match fs::read(path) {
        Ok(data) => data,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(_) => return Ok(false),
    };
    let parsed = match ServerDiscovery::parse_bytes(&bytes) {
        Ok(d) => d,
        Err(_) => return Ok(false),
    };
    if parsed.instance_id.as_deref() != Some(instance_id) {
        return Ok(false);
    }
    match fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err),
    }
}
