//! The job's TCP connections, redirected here by the firewall: each one's
//! name (TLS SNI or HTTP `Host`) and address checked, then spliced to
//! where it was going.

use std::net::{Ipv4Addr, SocketAddrV4};
use std::os::fd::AsRawFd as _;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};

use crate::State;
use crate::peek::{self, Peek};

/// How long a client may take to send its first bytes.
const FIRST_BYTES: Duration = Duration::from_secs(10);

/// Handles connections until the guard stops.
pub async fn serve(listener: TcpListener, state: Arc<State>) {
    while let Ok((conn, _)) = listener.accept().await {
        tokio::spawn(handle(conn, state.clone()));
    }
}

async fn handle(mut conn: TcpStream, state: Arc<State>) {
    let Some(dst) = original_dst(&conn) else {
        return;
    };
    // Made straight to the proxy, not redirected: splicing it on would
    // connect the proxy to itself.
    if conn.local_addr().ok() == Some(std::net::SocketAddr::V4(dst)) {
        let _ = conn.set_zero_linger();
        return;
    }
    let (ip, port) = (*dst.ip(), dst.port());
    let mut buf = Vec::new();
    let named = if port == 443 || port == 80 {
        first_name(&mut conn, &mut buf, port).await
    } else {
        None
    };
    let learnt = state.names_of(ip);
    let allowed = !state.block
        || match (&named, port) {
            // The name it asks for must be allowed, and the address one an
            // allowed name resolved to: so neither a raw address nor a
            // shared one's other site gets through.
            (Some(n), _) => state.allow.allows(n) && learnt.is_some(),
            (None, 80 | 443) => false,
            (None, _) => learnt.is_some(),
        };
    let shown = named
        .clone()
        .or_else(|| learnt.and_then(|l| l.into_iter().next()))
        .unwrap_or_default();
    state.log("tcp", &shown, &ip.to_string(), port, allowed);
    if !allowed {
        // A reset, so the tool fails at once.
        let _ = conn.set_zero_linger();
        return;
    }
    let Ok(Ok(mut up)) =
        tokio::time::timeout(Duration::from_secs(15), TcpStream::connect(dst)).await
    else {
        let _ = conn.set_zero_linger();
        return;
    };
    if up.write_all(&buf).await.is_err() {
        return;
    }
    let _ = tokio::io::copy_bidirectional(&mut conn, &mut up).await;
}

/// Reads until the SNI or `Host` can be read, keeping the bytes to send on.
async fn first_name(conn: &mut TcpStream, buf: &mut Vec<u8>, port: u16) -> Option<String> {
    let read = async {
        let mut chunk = [0u8; 4096];
        loop {
            let parsed = if port == 443 {
                peek::sni(buf)
            } else {
                peek::host(buf)
            };
            match parsed {
                Peek::Name(n) => return Some(n.to_ascii_lowercase()),
                Peek::NoName => return None,
                Peek::More if buf.len() >= 64 * 1024 => return None,
                Peek::More => {}
            }
            let n = conn.read(&mut chunk).await.ok()?;
            if n == 0 {
                return None;
            }
            buf.extend_from_slice(&chunk[..n]);
        }
    };
    tokio::time::timeout(FIRST_BYTES, read).await.ok().flatten()
}

/// Where a redirected connection was going (`SO_ORIGINAL_DST`).
fn original_dst(conn: &TcpStream) -> Option<SocketAddrV4> {
    const SO_ORIGINAL_DST: libc::c_int = 80;
    let mut addr: libc::sockaddr_in = unsafe { std::mem::zeroed() };
    let mut len = libc::socklen_t::try_from(std::mem::size_of::<libc::sockaddr_in>()).ok()?;
    // SAFETY: `addr` and `len` are valid for writes and sized as the
    // option expects; the fd is the connection's, open while it lives.
    let rc = unsafe {
        libc::getsockopt(
            conn.as_raw_fd(),
            libc::SOL_IP,
            SO_ORIGINAL_DST,
            (&raw mut addr).cast(),
            &raw mut len,
        )
    };
    if rc != 0 {
        return None;
    }
    let ip = Ipv4Addr::from(u32::from_be(addr.sin_addr.s_addr));
    Some(SocketAddrV4::new(ip, u16::from_be(addr.sin_port)))
}
