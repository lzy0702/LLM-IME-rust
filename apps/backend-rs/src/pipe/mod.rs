pub mod security;
pub mod server;

pub use security::ClientTrust;
pub use server::{serve_lim2_connection, serve_lim2_connection_with_trust_fn, SessionCancelMap};

#[cfg(unix)]
pub mod unix_server;

#[cfg(unix)]
pub use unix_server::{
    bind_lim2_unix_listener, ensure_secure_socket_dir, peer_effective_uid, run_lim2_unix_listener,
    UnixLim2Server, MAX_UNIX_SOCKET_PATH_BYTES,
};

#[cfg(windows)]
pub use security::{
    build_lim2_pipe_sddl, build_lim2_pipe_security_descriptor, determine_client_trust,
    OwnedSecurityDescriptor,
};
#[cfg(windows)]
pub use server::{create_lim2_pipe_server, run_lim2_pipe_listener};
