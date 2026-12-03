//! The SSRF guard for URLs org members supply (design/public-exposure.md,
//! section 7): such a URL may reach only public addresses, those the admin
//! allows (`HOD_OUTBOUND_ALLOW`), and never cloud metadata.
//!
//! The check is on the addresses connected to, not on the URL: [`Guard`]
//! is the client's DNS resolver, and returns only the addresses it allows,
//! so a name that resolves differently the second time (DNS rebinding)
//! gains nothing. Clients skip the resolver for IP-literal hosts, so those
//! are checked up front with [`Guard::check_url`]. Redirects are new URLs
//! the caller must refuse to follow.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Mutex};

use ipnet::{IpNet, Ipv4Net, Ipv6Net};

/// The keyword for the loopback and private ranges, as in
/// `HOD_TRUSTED_PROXIES`.
pub const PRIVATE_RANGES: &str = "private_ranges";

/// Cloud metadata services, refused even when allowlisted (as GitLab
/// does): AWS, GCP and Azure (`169.254.169.254`), AWS over IPv6
/// (`fd00:ec2::254`), Alibaba (`100.100.100.200`) and Oracle
/// (`192.0.0.192`).
pub const METADATA: [IpAddr; 4] = [
    IpAddr::V4(Ipv4Addr::new(169, 254, 169, 254)),
    IpAddr::V6(Ipv6Addr::new(0xfd00, 0xec2, 0, 0, 0, 0, 0, 0x254)),
    IpAddr::V4(Ipv4Addr::new(100, 100, 100, 200)),
    IpAddr::V4(Ipv4Addr::new(192, 0, 0, 192)),
];

/// Whether `ip` is reachable on the public internet: not in any range the
/// IANA special-purpose registries mark "globally reachable: false", nor
/// multicast, broadcast, reserved or outside IPv6's global unicast
/// `2000::/3`. An IPv6 address that embeds an IPv4 one (IPv4-mapped,
/// IPv4-compatible, NAT64, 6to4, Teredo) is global only if the IPv4 inside
/// is.
pub fn is_global(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(a) => v4_global(a),
        IpAddr::V6(a) => v6_global(a),
    }
}

fn v4_global(a: Ipv4Addr) -> bool {
    let [a0, a1, a2, _] = a.octets();
    let local = a0 == 0 // "this network"
        || a0 == 10
        || (a0 == 100 && a1 & 0xc0 == 64) // CGNAT 100.64.0.0/10
        || a0 == 127
        || (a0 == 169 && a1 == 254) // link-local
        || (a0 == 172 && a1 & 0xf0 == 16)
        || (a0 == 192 && a1 == 0 && a2 == 0) // IETF protocol assignments
        || (a0 == 192 && a1 == 0 && a2 == 2) // documentation
        || (a0 == 192 && a1 == 88 && a2 == 99) // 6to4 relay anycast (deprecated)
        || (a0 == 192 && a1 == 168)
        || (a0 == 198 && a1 & 0xfe == 18) // benchmarking 198.18.0.0/15
        || (a0 == 198 && a1 == 51 && a2 == 100) // documentation
        || (a0 == 203 && a1 == 0 && a2 == 113) // documentation
        || a0 >= 224; // multicast, 240.0.0.0/4, broadcast
    !local
}

fn v6_global(a: Ipv6Addr) -> bool {
    if let Some(v4) = embedded_v4(a) {
        return v4_global(v4);
    }
    // Teredo, 2001::/32: the server's address, and the client's,
    // obfuscated (inverted).
    if let Some((server, client)) = teredo_v4(a) {
        return v4_global(server) && v4_global(client);
    }
    let s = a.segments();
    // Outside global unicast: `::/8` (loopback, unspecified, the
    // discard prefix `100::/64`), NAT64's local-use `64:ff9b:1::/48`,
    // `fc00::/7`, `fe80::/10`, `fec0::/10`, multicast `ff00::/8`, SRv6
    // `5f00::/16` and everything unassigned.
    if s[0] & 0xe000 != 0x2000 {
        return false;
    }
    let local = (s[0] == 0x2001 && s[1] < 0x0200) // IETF protocol assignments 2001::/23
        || (s[0] == 0x2001 && s[1] == 0x0db8) // documentation
        || (s[0] == 0x3fff && s[1] < 0x1000); // documentation 3fff::/20
    !local
}

/// The IPv4 address an IPv6 one carries: IPv4-mapped `::ffff:0:0/96`,
/// IPv4-compatible `::/96` (which holds `::` and `::1` too), NAT64
/// `64:ff9b::/96` and 6to4 `2002::/16`. Teredo is handled apart: it
/// carries two.
fn embedded_v4(a: Ipv6Addr) -> Option<Ipv4Addr> {
    let s = a.segments();
    let v4 = |hi: u16, lo: u16| Ipv4Addr::from((u32::from(hi) << 16) | u32::from(lo));
    match s {
        [0, 0, 0, 0, 0, 0xffff, hi, lo] | [0, 0, 0, 0, 0, 0, hi, lo] => Some(v4(hi, lo)),
        [0x64, 0xff9b, 0, 0, 0, 0, hi, lo] => Some(v4(hi, lo)),
        [0x2002, hi, lo, ..] => Some(v4(hi, lo)),
        _ => None,
    }
}

/// Whether `ip` is a metadata service, in any form that embeds one.
pub fn is_metadata(ip: IpAddr) -> bool {
    if METADATA.contains(&ip) {
        return true;
    }
    match ip {
        IpAddr::V6(a) => {
            let meta = |v4: Ipv4Addr| METADATA.contains(&IpAddr::V4(v4));
            embedded_v4(a).is_some_and(meta)
                || teredo_v4(a).is_some_and(|(s, c)| meta(s) || meta(c))
        }
        IpAddr::V4(_) => false,
    }
}

/// The server's and the client's IPv4 address in a Teredo one,
/// `2001::/32`.
fn teredo_v4(a: Ipv6Addr) -> Option<(Ipv4Addr, Ipv4Addr)> {
    let s = a.segments();
    (s[0] == 0x2001 && s[1] == 0).then(|| {
        let server = Ipv4Addr::from((u32::from(s[2]) << 16) | u32::from(s[3]));
        let client = Ipv4Addr::from(!((u32::from(s[6]) << 16) | u32::from(s[7])));
        (server, client)
    })
}

/// An allowlist entry that isn't one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error(pub String);

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{:?} is not an address, a CIDR, a host name or {PRIVATE_RANGES}",
            self.0
        )
    }
}

impl std::error::Error for Error {}

/// What member-supplied URLs may reach beyond public addresses: the
/// parsed `HOD_OUTBOUND_ALLOW`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Policy {
    nets: Vec<IpNet>,
    hosts: Vec<String>,
}

impl Policy {
    /// Reads addresses, CIDRs, host names (matched exactly, ignoring case)
    /// and [`PRIVATE_RANGES`]. The error names the entry that is none of
    /// them.
    pub fn parse<S: AsRef<str>>(entries: &[S]) -> Result<Policy, Error> {
        let mut policy = Policy::default();
        for entry in entries {
            let entry = entry.as_ref().trim();
            if entry == PRIVATE_RANGES {
                policy.nets.extend(private_ranges());
            } else if let Ok(net) = entry.parse::<IpNet>() {
                policy.nets.push(net.trunc());
            } else if let Ok(ip) = entry.parse::<IpAddr>() {
                policy.nets.push(IpNet::from(ip));
            } else if let Some(name) = host_name(entry) {
                policy.hosts.push(name);
            } else {
                return Err(Error(entry.to_string()));
            }
        }
        Ok(policy)
    }

    /// Allows the outbound proxy named in `proxy_url` (`HTTPS_PROXY` and
    /// the like, with or without a scheme), so its own name passes the
    /// resolver: with a proxy, the resolver sees the proxy's name, not the
    /// target's, and the proxy decides. An IP-literal proxy needs nothing:
    /// clients don't resolve it. Returns the name added, if any.
    pub fn allow_proxy(&mut self, proxy_url: &str) -> Option<String> {
        let proxy_url = proxy_url.trim();
        let parsed = url::Url::parse(proxy_url)
            .ok()
            .filter(|u| u.host().is_some())
            .or_else(|| url::Url::parse(&format!("http://{proxy_url}")).ok())?;
        let Some(url::Host::Domain(name)) = parsed.host() else {
            return None;
        };
        let name = host_name(name)?;
        if !self.hosts.contains(&name) {
            self.hosts.push(name.clone());
        }
        Some(name)
    }

    /// Whether nothing beyond public addresses is allowed.
    pub fn is_empty(&self) -> bool {
        self.nets.is_empty() && self.hosts.is_empty()
    }

    /// The allowed ranges and names, for the start-up log.
    pub fn entries(&self) -> impl Iterator<Item = String> + '_ {
        self.nets
            .iter()
            .map(ToString::to_string)
            .chain(self.hosts.iter().cloned())
    }

    /// Whether `ip` may be connected to: never metadata; otherwise a
    /// public address or one in an allowed range (also when an IPv6 form
    /// embeds it).
    pub fn allows_addr(&self, ip: IpAddr) -> bool {
        if is_metadata(ip) {
            return false;
        }
        if is_global(ip) {
            return true;
        }
        let v4 = match ip {
            IpAddr::V6(a) => embedded_v4(a).map(IpAddr::V4),
            IpAddr::V4(_) => None,
        };
        self.nets
            .iter()
            .any(|n| n.contains(&ip) || v4.is_some_and(|v4| n.contains(&v4)))
    }

    /// Whether `name` is allowlisted: its addresses pass, whatever they
    /// are, except metadata.
    pub fn allows_host(&self, name: &str) -> bool {
        let name = name.trim_end_matches('.').to_ascii_lowercase();
        self.hosts.contains(&name)
    }

    /// A guard with this policy, for one request or one fetch: its
    /// refusal note is its own.
    pub fn guard(&self) -> Guard {
        Guard(Arc::new(Inner {
            policy: self.clone(),
            refused: Mutex::new(None),
        }))
    }
}

/// `entry` as a host name, lowercase and without a trailing dot, if it is
/// one: dot-separated labels of letters, digits and `-`.
fn host_name(entry: &str) -> Option<String> {
    let name = entry
        .strip_suffix('.')
        .unwrap_or(entry)
        .to_ascii_lowercase();
    let label_ok = |l: &str| {
        !l.is_empty()
            && l.len() <= 63
            && !l.starts_with('-')
            && !l.ends_with('-')
            && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    };
    (name.len() <= 253 && name.split('.').all(label_ok)).then_some(name)
}

/// `127.0.0.0/8`, `10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`,
/// `::1/128` and `fc00::/7`, as `HOD_TRUSTED_PROXIES` reads
/// `private_ranges`.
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

/// A host the guard refused. Its text is fixed, whatever the address
/// was, so a refusal tells the caller nothing about the network behind
/// it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    /// The host as the URL named it.
    pub host: String,
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} resolves to an address Hod doesn't fetch from (private, loopback or link-local); see HOD_OUTBOUND_ALLOW",
            self.host
        )
    }
}

impl std::error::Error for Refusal {}

/// A [`Policy`] applied to one client: its DNS resolver, and a check of
/// IP-literal hosts. It notes what it refused, so the caller can report
/// the fixed text even when the client's error doesn't carry it. Cheap to
/// clone; clones share the note.
#[derive(Clone, Debug)]
pub struct Guard(Arc<Inner>);

#[derive(Debug)]
struct Inner {
    policy: Policy,
    refused: Mutex<Option<Refusal>>,
}

impl Guard {
    /// Checks a URL's host when it is an IP address, which clients connect
    /// to without asking the resolver. Names are checked when resolved.
    /// `url::Url` has already turned `2130706433`, `0x7f.1` and the like
    /// into the address the client will use.
    pub fn check_url(&self, url: &url::Url) -> Result<(), Refusal> {
        let ip = match url.host() {
            Some(url::Host::Ipv4(a)) => IpAddr::V4(a),
            Some(url::Host::Ipv6(a)) => IpAddr::V6(a),
            Some(url::Host::Domain(_)) | None => return Ok(()),
        };
        if self.0.policy.allows_addr(ip) {
            Ok(())
        } else {
            Err(self.refuse(url.host_str().unwrap_or_default()))
        }
    }

    /// What this guard refused, if it refused anything.
    pub fn refused(&self) -> Option<Refusal> {
        self.0
            .refused
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn refuse(&self, host: &str) -> Refusal {
        let r = Refusal {
            host: host.to_string(),
        };
        *self
            .0
            .refused
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(r.clone());
        r
    }

    /// The addresses of `host` the policy allows: all but metadata for an
    /// allowlisted name, else those [`Policy::allows_addr`] passes.
    async fn lookup(
        &self,
        host: &str,
    ) -> Result<Vec<SocketAddr>, Box<dyn std::error::Error + Send + Sync>> {
        let found = tokio::net::lookup_host((host, 0)).await?;
        let policy = &self.0.policy;
        let named = policy.allows_host(host);
        let kept: Vec<SocketAddr> = found
            .filter(|a| {
                if named {
                    !is_metadata(a.ip())
                } else {
                    policy.allows_addr(a.ip())
                }
            })
            .collect();
        if kept.is_empty() {
            return Err(Box::new(self.refuse(host)));
        }
        Ok(kept)
    }
}

impl reqwest::dns::Resolve for Guard {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let guard = self.clone();
        Box::pin(async move {
            let addrs = guard.lookup(name.as_str()).await?;
            Ok(Box::new(addrs.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

#[cfg(test)]
mod tests;
