#![cfg(unix)]

use std::fs::{self, DirBuilder, File, OpenOptions, Permissions};
use std::io;
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use llm_ime_be_core::{BackendCore, InferenceEngine};
use tokio::net::{UnixListener, UnixStream};

use crate::http::SettingsHub;
use crate::pipe::security::ClientTrust;
use crate::pipe::server::{serve_lim2_connection, SessionCancelMap};

/// Conservative maximum byte length for a Unix domain socket path (`sun_path` is 104 bytes on
/// macOS and 108 bytes on Linux, including the trailing NUL).
pub const MAX_UNIX_SOCKET_PATH_BYTES: usize = 100;

/// Owns a bound `LIM2` Unix domain socket listener together with its advisory `flock` lock file.
///
/// Dropping this value unlinks the socket path (never the sibling `.lock` file, so concurrent
/// waiters always synchronize on the same inode).
pub struct UnixLim2Server {
    listener: UnixListener,
    socket_path: PathBuf,
    _lock_file: File,
}

impl UnixLim2Server {
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    pub fn lock_raw_fd(&self) -> RawFd {
        self._lock_file.as_raw_fd()
    }
}

impl Drop for UnixLim2Server {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.socket_path);
    }
}

/// Ensures `sock_dir` exists as a non-symlink directory owned by `expected_euid` with mode `0o700`.
///
/// Only the leaf directory is inspected with `symlink_metadata` so ancestor symlinks such as
/// `/tmp -> /private/tmp` on macOS remain allowed.
pub fn ensure_secure_socket_dir(sock_dir: &Path, expected_euid: u32) -> io::Result<()> {
    if let Some(parent) = sock_dir.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }

    match DirBuilder::new().mode(0o700).create(sock_dir) {
        Ok(()) => {}
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
        Err(err) => return Err(err),
    }

    let meta = fs::symlink_metadata(sock_dir)?;
    if meta.file_type().is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "socket directory must not be a symlink: {}",
                sock_dir.display()
            ),
        ));
    }
    if !meta.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("socket directory path is not a directory: {}", sock_dir.display()),
        ));
    }
    if meta.uid() != expected_euid {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "socket directory owned by uid {}, expected {expected_euid}: {}",
                meta.uid(),
                sock_dir.display()
            ),
        ));
    }

    if (meta.mode() & 0o777) != 0o700 {
        let dir_file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY | libc::O_CLOEXEC)
            .open(sock_dir)?;
        let rc = unsafe { libc::fchmod(dir_file.as_raw_fd(), 0o700) };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
    }

    Ok(())
}

/// Returns the peer's effective UID for a connected Unix domain stream socket.
#[cfg(target_os = "macos")]
pub fn peer_effective_uid(stream: &UnixStream) -> io::Result<u32> {
    let mut cred: libc::xucred = unsafe { std::mem::zeroed() };
    let mut len = std::mem::size_of::<libc::xucred>() as libc::socklen_t;
    // CRITICAL: level MUST be SOL_LOCAL (0), NEVER SOL_SOCKET (0xffff)!
    let rc = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_LOCAL,
            libc::LOCAL_PEERCRED,
            (&mut cred as *mut libc::xucred).cast::<libc::c_void>(),
            &mut len,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    if len as usize != std::mem::size_of::<libc::xucred>()
        || cred.cr_version != libc::XUCRED_VERSION
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "invalid xucred",
        ));
    }
    Ok(cred.cr_uid)
}

/// Returns the peer's effective UID for a connected Unix domain stream socket.
#[cfg(target_os = "linux")]
pub fn peer_effective_uid(stream: &UnixStream) -> io::Result<u32> {
    let mut cred: libc::ucred = unsafe { std::mem::zeroed() };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let rc = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut cred as *mut libc::ucred).cast::<libc::c_void>(),
            &mut len,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    if len as usize != std::mem::size_of::<libc::ucred>() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "invalid ucred",
        ));
    }
    Ok(cred.uid)
}

/// Acquires an exclusive non-blocking `flock` on the sibling `.lock` file, removes any stale
/// socket left behind by a previous crashed instance, and binds a `0o600` `UnixListener`.
pub fn bind_lim2_unix_listener(socket_path: &Path) -> io::Result<UnixLim2Server> {
    let path_len = socket_path.as_os_str().as_bytes().len();
    if path_len > MAX_UNIX_SOCKET_PATH_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "unix socket path length {path_len} exceeds max {MAX_UNIX_SOCKET_PATH_BYTES} bytes: {}",
                socket_path.display()
            ),
        ));
    }

    let sock_dir = socket_path.parent().filter(|p| !p.as_os_str().is_empty()).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "unix socket path must include a parent directory: {}",
                socket_path.display()
            ),
        )
    })?;

    let self_euid = unsafe { libc::geteuid() };
    ensure_secure_socket_dir(sock_dir, self_euid)?;

    let lock_path = socket_path.with_extension("lock");
    let lock_file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&lock_path)?;

    let rc = unsafe { libc::flock(lock_file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc != 0 {
        let err = io::Error::last_os_error();
        if matches!(
            err.raw_os_error(),
            Some(code) if code == libc::EWOULDBLOCK || code == libc::EAGAIN
        ) {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                format!("another instance holds lock {}", lock_path.display()),
            ));
        }
        return Err(err);
    }

    // Only unlink a stale socket AFTER acquiring the exclusive lock so we never clobber an
    // active listener.
    match fs::remove_file(socket_path) {
        Ok(()) => {}
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }

    let listener = UnixListener::bind(socket_path)?;
    fs::set_permissions(socket_path, Permissions::from_mode(0o600))?;

    Ok(UnixLim2Server {
        listener,
        socket_path: socket_path.to_path_buf(),
        _lock_file: lock_file,
    })
}

/// Runs the `LIM2` Unix domain socket accept loop, verifying peer effective UID on every
/// connection before spawning [`serve_lim2_connection`].
pub async fn run_lim2_unix_listener<E: InferenceEngine + 'static>(
    server: UnixLim2Server,
    core: Arc<BackendCore<E>>,
    settings_hub: Arc<SettingsHub>,
    cancel_map: Arc<SessionCancelMap>,
) -> io::Result<()> {
    let expected_euid = unsafe { libc::geteuid() };
    loop {
        match server.listener.accept().await {
            Ok((stream, _addr)) => {
                if peer_effective_uid(&stream).ok() != Some(expected_euid) {
                    drop(stream);
                    continue;
                }
                let (reader, writer) = stream.into_split();
                tokio::spawn(serve_lim2_connection(
                    reader,
                    writer,
                    ClientTrust::MediumOrHigher,
                    Arc::clone(&core),
                    Arc::clone(&settings_hub),
                    Arc::clone(&cancel_map),
                ));
            }
            Err(err) => match err.raw_os_error() {
                Some(libc::EINTR | libc::ECONNABORTED | libc::EAGAIN) => continue,
                Some(libc::EMFILE | libc::ENFILE) => {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                }
                _ => return Err(err),
            },
        }
    }
}
