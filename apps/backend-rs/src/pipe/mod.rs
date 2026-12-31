pub mod security;
pub mod server;

pub use security::ClientTrust;
pub use server::{serve_lim2_connection, serve_lim2_connection_with_trust_fn, SessionCancelMap};

#[cfg(windows)]
pub use security::{
    build_lim2_pipe_sddl, build_lim2_pipe_security_descriptor, determine_client_trust,
    OwnedSecurityDescriptor,
};
#[cfg(windows)]
pub use server::{create_lim2_pipe_server, run_lim2_pipe_listener};
