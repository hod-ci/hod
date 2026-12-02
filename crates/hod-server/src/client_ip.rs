//! The client's IP address (design/public-exposure.md, section 1): the
//! connection's peer, or, when the peer is a proxy the admin trusts, the
//! address that proxy reports in `X-Forwarded-For` (walked from the right)
//! or in one header the edge always overwrites.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;

use axum::extract::{ConnectInfo, Request, State};
use axum::http::{HeaderMap, HeaderName};
use axum::middleware::Next;
use axum::response::Response;
use ipnet::{IpNet, Ipv4Net, Ipv6Net};

/// The request's client address, as an extension the middleware adds.
/// Requests that didn't come through a listener (router tests that call
/// the service directly) have none, and their IP is unknown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClientIp(pub IpAddr);

/// The keyword for the loopback and private ranges in `trusted_proxies`.
pub const PRIVATE_RANGES: &str = "private_ranges";

/// Proxies whose client-IP header is believed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TrustedProxies(Vec<IpNet>);

impl TrustedProxies {
    /// Reads addresses, CIDRs and the [`PRIVATE_RANGES`] keyword. The
    /// error names the entry that isn't one.
    pub fn parse<S: AsRef<str>>(entries: &[S]) -> Result<TrustedProxies, String> {
        let mut nets = Vec::new();
        for entry in entries {
            let entry = entry.as_ref().trim();
            if entry == PRIVATE_RANGES {
                nets.extend(private_ranges());
            } else if let Ok(net) = entry.parse::<IpNet>() {
                nets.push(normalize_net(net));
            } else if let Ok(ip) = entry.parse::<IpAddr>() {
                nets.push(IpNet::from(normalize(ip)));
            } else {
                return Err(format!(
                    "{entry:?} is not an address, a CIDR or {PRIVATE_RANGES}"
                ));
            }
        }
        Ok(TrustedProxies(nets))
    }

    /// Whether no proxy is trusted.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Whether `ip` is a trusted proxy.
    pub fn contains(&self, ip: IpAddr) -> bool {
        let ip = normalize(ip);
        self.0.iter().any(|n| n.contains(&ip))
    }

    /// The trusted ranges, for the start-up log.
    pub fn nets(&self) -> &[IpNet] {
        &self.0
    }
}

/// `127.0.0.0/8`, `10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`,
/// `::1/128` and `fc00::/7`.
fn private_ranges() -> [IpNet; 6] {
    let v4 = |a, b, len| IpNet::V4(Ipv4Net::new_assert(Ipv4Addr::new(a, b, 0, 0), len));
    [
        v4(127, 0, 8),
        v4(10, 0, 8),
        v4(172, 16, 12),
        v4(192, 168, 16),
        IpNet::V6(Ipv6Net::new_assert(Ipv6Addr::LOCALHOST, 128)),
        IpNet::V6(Ipv6Net::new_assert(
            Ipv6Addr::new(0xfc00, 0, 0, 0, 0, 0, 0, 0),
            7,
        )),
    ]
}

/// Where a trusted proxy puts the client's address.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Source {
    /// `X-Forwarded-For`, walked from the right past trusted proxies.
    #[default]
    XForwardedFor,
    /// A header the edge always overwrites with one address.
    Single(HeaderName),
}

impl Source {
    /// `X-Forwarded-For` (in any case) walks the list; any other name
    /// holds one address.
    pub fn parse(name: &str) -> Result<Source, String> {
        let name = HeaderName::try_from(name.trim())
            .map_err(|_| format!("{name:?} is not a header name"))?;
        Ok(if name == "x-forwarded-for" {
            Source::XForwardedFor
        } else {
            Source::Single(name)
        })
    }

    /// The header's name, for the start-up log.
    pub fn name(&self) -> &str {
        match self {
            Source::XForwardedFor => "x-forwarded-for",
            Source::Single(n) => n.as_str(),
        }
    }
}

/// The settings `client_ip` reads.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClientIpConfig {
    /// Proxies whose header is believed; none by default.
    pub proxies: TrustedProxies,
    /// The header they put the client's address in.
    pub source: Source,
}

impl ClientIpConfig {
    /// One line for the start-up log.
    pub fn describe(&self) -> String {
        if self.proxies.is_empty() {
            return "client IP: the peer address only (no trusted proxies)".into();
        }
        let nets: Vec<String> = self
            .proxies
            .nets()
            .iter()
            .map(ToString::to_string)
            .collect();
        format!(
            "client IP: {} from trusted proxies {}",
            self.source.name(),
            nets.join(", ")
        )
    }
}

/// The client's address: the peer's, unless the peer is a trusted proxy
/// and the configured header names someone else (design/public-exposure.md,
/// section 1, "How the address is found").
pub fn client_ip(peer: IpAddr, headers: &HeaderMap, config: &ClientIpConfig) -> IpAddr {
    let peer = normalize(peer);
    if !config.proxies.contains(peer) {
        return peer;
    }
    match &config.source {
        Source::XForwardedFor => walk(peer, headers, &config.proxies),
        Source::Single(name) => {
            let mut values = headers.get_all(name).iter();
            match (values.next(), values.next()) {
                (Some(v), None) => v.to_str().ok().and_then(parse_entry).unwrap_or(peer),
                _ => peer,
            }
        }
    }
}

/// Walks every `X-Forwarded-For` entry from the right: past trusted
/// proxies, to the first address that isn't one. An entry that doesn't
/// parse stops the walk, since nothing to its left can be vouched for.
fn walk(peer: IpAddr, headers: &HeaderMap, proxies: &TrustedProxies) -> IpAddr {
    let mut last = peer;
    for line in headers.get_all("x-forwarded-for").iter().rev() {
        let Ok(line) = line.to_str() else {
            return last;
        };
        for entry in line.rsplit(',') {
            // Empty list elements are ignored (RFC 9110, section 5.6.1).
            if entry.trim().is_empty() {
                continue;
            }
            let Some(ip) = parse_entry(entry) else {
                return last;
            };
            if !proxies.contains(ip) {
                return ip;
            }
            last = ip;
        }
    }
    last
}

/// One entry: an address, an address with a port (`192.0.2.1:4711`,
/// `[2001:db8::1]:4711`), or a bracketed IPv6 address.
fn parse_entry(entry: &str) -> Option<IpAddr> {
    let entry = entry.trim();
    let ip = entry
        .parse::<IpAddr>()
        .or_else(|_| entry.parse::<SocketAddr>().map(|s| s.ip()))
        .ok()
        .or_else(|| {
            entry
                .strip_prefix('[')?
                .strip_suffix(']')?
                .parse::<Ipv6Addr>()
                .ok()
                .map(IpAddr::V6)
        })?;
    Some(normalize(ip))
}

/// An IPv4 address in IPv6 form (`::ffff:192.0.2.1`, as a dual-stack
/// socket reports IPv4 peers) as the IPv4 address.
pub fn normalize(ip: IpAddr) -> IpAddr {
    ip.to_canonical()
}

fn normalize_net(net: IpNet) -> IpNet {
    match net {
        IpNet::V6(n) if n.prefix_len() >= 96 => match n.addr().to_ipv4_mapped() {
            Some(v4) => IpNet::V4(Ipv4Net::new_assert(v4, n.prefix_len() - 96)),
            None => net,
        },
        _ => net,
    }
}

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

#[cfg(test)]
mod tests;
