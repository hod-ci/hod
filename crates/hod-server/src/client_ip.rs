//! The client's IP address on each request (design/public-exposure.md,
//! section 1), found by hod-client-ip from the connection's peer and the
//! headers of trusted proxies.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::{ConnectInfo, Request, State};
use axum::middleware::Next;
use axum::response::Response;
pub use hod_client_ip::{ClientIpConfig, PRIVATE_RANGES, Source, TrustedProxies, client_ip};

/// The request's client address, as an extension the middleware adds.
/// Requests that didn't come through a listener (router tests that call
/// the service directly) have none, and their IP is unknown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClientIp(pub std::net::IpAddr);

/// Adds [`ClientIp`] to each request that came through a listener.
pub async fn layer(
    State(config): State<Arc<ClientIpConfig>>,
    mut req: Request,
    next: Next,
) -> Response {
    if let Some(ConnectInfo(peer)) = req.extensions().get::<ConnectInfo<SocketAddr>>().copied() {
        let ip = client_ip(peer.ip(), req.headers(), &config);
        req.extensions_mut().insert(ClientIp(ip));
    }
    next.run(req).await
}
