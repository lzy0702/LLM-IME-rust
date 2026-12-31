use std::io;
use std::net::{Ipv4Addr, SocketAddr, TcpListener as StdTcpListener};

use socket2::{Domain, Protocol, Socket, Type};
use tokio::net::TcpListener;

use super::guard::loopback_bind_host;

#[cfg(windows)]
fn set_exclusive_addr_use(socket: &Socket) -> io::Result<()> {
    use std::os::windows::io::AsRawSocket;
    use windows_sys::Win32::Networking::WinSock::{
        setsockopt, SOCKET, SOL_SOCKET, SO_EXCLUSIVEADDRUSE,
    };

    let enable: i32 = 1;
    let rc = unsafe {
        setsockopt(
            socket.as_raw_socket() as SOCKET,
            SOL_SOCKET,
            SO_EXCLUSIVEADDRUSE,
            (&enable as *const i32).cast::<u8>(),
            std::mem::size_of::<i32>() as i32,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Scans `start_port..=min(start_port.saturating_add(100), 65535)` on the normalized loopback
/// host and returns the bound non-blocking `tokio::net::TcpListener`, the effective bind host,
/// and the actually bound port. On Windows, sets `SO_EXCLUSIVEADDRUSE = 1` before `bind` and
/// never sets `SO_REUSEADDR`.
pub fn bind_exclusive_loopback_range(
    requested_host: &str,
    start_port: u16,
) -> io::Result<(TcpListener, String, u16)> {
    let bind_host = loopback_bind_host(requested_host);
    let ip: Ipv4Addr = if bind_host == "localhost" {
        Ipv4Addr::LOCALHOST
    } else {
        bind_host.parse().unwrap_or(Ipv4Addr::LOCALHOST)
    };

    let first_port = if start_port == 0 { 40001 } else { start_port };
    let last_port = first_port.saturating_add(100);
    let mut last_err = None;

    for port in first_port..=last_port {
        let socket = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP))?;
        #[cfg(windows)]
        set_exclusive_addr_use(&socket)?;
        #[cfg(unix)]
        socket.set_reuse_address(true)?;
        socket.set_nonblocking(true)?;

        let addr = SocketAddr::from((ip, port));
        match socket.bind(&addr.into()) {
            Ok(()) => {
                socket.listen(128)?;
                let std_listener: StdTcpListener = socket.into();
                let listener = TcpListener::from_std(std_listener)?;
                return Ok((listener, bind_host, port));
            }
            Err(err) => {
                last_err = Some(err);
            }
        }
    }

    Err(last_err.unwrap_or_else(|| {
        io::Error::new(
            io::ErrorKind::AddrInUse,
            format!("no free loopback port in range {first_port}..={last_port}"),
        )
    }))
}
