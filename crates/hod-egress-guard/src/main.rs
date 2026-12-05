//! hod/egress-guard: a job's gateway guard (design/components.md,
//! section 10). It runs in its own container, on the job's internal network
//! and the outgoing one, and is the job's only route out and its DNS:
//!
//! - DNS: it answers the job's lookups itself. In block mode a name that
//!   isn't allowed is refused, so it never leaves the guard; an allowed one
//!   is resolved upstream, and its IPv4 addresses are allowed for the rest
//!   of the job. AAAA lookups get no answer: IPv6 is dropped.
//! - TCP: every connection from the job comes to its proxy, which reads
//!   the TLS SNI (port 443) or the HTTP `Host` (port 80): in block mode the
//!   name must be allowed and the address one an allowed name resolved to;
//!   on other ports the address must be. Blocked connections are reset.
//! - Other traffic is forwarded to the allowed addresses only; UDP 443 is
//!   rejected, so QUIC falls back to TCP.
//! - Audit mode allows everything, and records it.
//!
//! It writes one JSON line per lookup and connection to `report.jsonl`,
//! which Hod matches to the job's steps. Limits: TLS isn't intercepted, so
//! domain fronting and Encrypted Client Hello get through to an allowed
//! address.
//!
//! With `HOD_GUARD_PHASE=route` it only points the default route of the
//! namespace it runs in at `HOD_GUARD_GATEWAY`: Hod runs it so in the
//! job's namespace.

mod allow;
mod dns;
mod nft;
mod peek;
mod proxy;

use std::collections::{BTreeSet, HashMap};
use std::io::Write as _;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, bail};
use ipnet::Ipv4Net;

/// Where the proxy listens for the job's TCP connections.
const PROXY_PORT: u16 = 15001;

/// The most lines the report holds: Hod reads no more, and a job that
/// makes connections in a loop mustn't fill the machine's disk.
const MAX_REPORT_LINES: usize = 100_000;

/// What every part of the guard shares.
pub(crate) struct State {
    /// Block mode; audit mode otherwise.
    pub block: bool,
    pub allow: allow::Allow,
    /// Addresses allowed names resolved to, and those names.
    pub addrs: Mutex<HashMap<Ipv4Addr, BTreeSet<String>>>,
    /// The report, and how many lines it has.
    report: Mutex<(std::fs::File, usize)>,
    /// The guard's own resolver.
    pub upstream: SocketAddr,
}

impl State {
    /// Appends a line to the report.
    pub fn log(&self, proto: &str, name: &str, ip: &str, port: u16, allowed: bool) {
        let t_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis());
        let line = serde_json::json!({
            "t_ms": t_ms,
            "proto": proto,
            "name": name,
            "ip": ip,
            "port": port,
            "verdict": if allowed { "allowed" } else { "blocked" },
        });
        if let Ok(mut r) = self.report.lock()
            && r.1 < MAX_REPORT_LINES
        {
            r.1 += 1;
            let _ = writeln!(r.0, "{line}");
        }
    }

    /// Records the addresses an allowed name resolved to.
    pub fn learn(&self, name: &str, ips: &[Ipv4Addr]) {
        if let Ok(mut m) = self.addrs.lock() {
            for ip in ips {
                m.entry(*ip).or_default().insert(name.to_string());
            }
        }
    }

    /// The names that resolved to `ip`, if any did.
    pub fn names_of(&self, ip: Ipv4Addr) -> Option<BTreeSet<String>> {
        self.addrs.lock().ok()?.get(&ip).cloned()
    }
}

fn main() -> ExitCode {
    if std::env::var("HOD_GUARD_PHASE").as_deref() == Ok("route") {
        return match route() {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("egress-guard: {e:#}");
                ExitCode::FAILURE
            }
        };
    }
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("egress-guard: {e}");
            return ExitCode::FAILURE;
        }
    };
    match rt.block_on(run()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            // The job doesn't start: Hod waits for `ready`, then reports
            // these lines.
            eprintln!("egress-guard: {e:#}");
            ExitCode::FAILURE
        }
    }
}

/// `HOD_GUARD_PHASE=route`: the default route via the guard.
fn route() -> anyhow::Result<()> {
    let gw = std::env::var("HOD_GUARD_GATEWAY").context("HOD_GUARD_GATEWAY")?;
    let gw: Ipv4Addr = gw
        .parse()
        .with_context(|| format!("HOD_GUARD_GATEWAY {gw:?}"))?;
    sh(&["ip", "route", "replace", "default", "via", &gw.to_string()])?;
    Ok(())
}

async fn run() -> anyhow::Result<()> {
    let dir = PathBuf::from(std::env::var("HOD_GUARD_DIR").context("HOD_GUARD_DIR")?);
    let inputs = PathBuf::from(std::env::var("HOD_INPUTS").context("HOD_INPUTS")?);
    let mode = read(&inputs.join("mode")).unwrap_or_else(|| "audit".into());
    let block = match mode.trim() {
        "block" => true,
        "audit" => false,
        other => bail!("mode: {other:?}: audit (allow everything and record it) or block"),
    };
    let mut entries: Vec<String> = match read(&inputs.join("allow")) {
        Some(t) if !t.trim().is_empty() => serde_json::from_str(&t).context("allow")?,
        _ => Vec::new(),
    };
    // The hosts the job's components name (`needs: network`).
    if let Some(t) = std::env::var("HOD_GUARD_HOSTS")
        .ok()
        .and_then(|p| read(Path::new(&p)))
    {
        let hosts: Vec<serde_json::Value> = serde_json::from_str(&t).context("hosts.json")?;
        // Nothing checks a component's `network:` list when it compiles:
        // one that isn't a host name is skipped, not fatal to the job.
        for h in &hosts {
            let Some(host) = h.get("host").and_then(|v| v.as_str()) else {
                continue;
            };
            if let Err(e) = allow::Allow::parse([host]) {
                let origin = h.get("origin").and_then(|v| v.as_str()).unwrap_or("?");
                eprintln!("egress-guard: warning: {origin}: needs: network: {e}; skipped");
                continue;
            }
            entries.push(host.to_string());
        }
    }
    let allow =
        allow::Allow::parse(entries.iter().map(String::as_str)).map_err(anyhow::Error::msg)?;
    for d in allow.doh() {
        eprintln!(
            "egress-guard: warning: allow lets the job reach {d}, a DNS-over-HTTPS resolver: names looked up through it never reach this guard"
        );
    }
    let subnet = std::env::var("HOD_GUARD_INTERNAL").context("HOD_GUARD_INTERNAL")?;
    let (inside, guard_ip) = interface_in(&subnet)?;
    let outside = default_interface()?;
    let upstream = upstream()?;

    let mut report = std::fs::File::create(dir.join("report.jsonl")).context("report.jsonl")?;
    writeln!(report, "{}", serde_json::json!({ "mode": mode.trim() }))?;
    nft::load(&inside, &outside, guard_ip, block, PROXY_PORT)?;
    let state = std::sync::Arc::new(State {
        block,
        allow,
        addrs: Mutex::new(HashMap::new()),
        report: Mutex::new((report, 1)),
        upstream,
    });
    let dns = dns::bind(guard_ip).await?;
    // On the job's network only: the outgoing one is shared, and a
    // connection made straight to the proxy would be spliced to itself.
    let proxy = tokio::net::TcpListener::bind((guard_ip, PROXY_PORT))
        .await
        .context("the proxy's port")?;
    tokio::spawn(dns::serve(dns, state.clone()));
    tokio::spawn(proxy::serve(proxy, state.clone()));
    std::fs::write(dir.join("ready"), "")?;
    eprintln!("egress-guard: {mode} mode; the job's DNS and route are {guard_ip} ({inside})");
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    term.recv().await;
    Ok(())
}

fn read(p: &Path) -> Option<String> {
    std::fs::read_to_string(p).ok()
}

/// Runs a command, failing with its output.
pub(crate) fn sh(args: &[&str]) -> anyhow::Result<String> {
    let out = Command::new(args[0])
        .args(&args[1..])
        .output()
        .with_context(|| format!("running {}", args[0]))?;
    if !out.status.success() {
        bail!(
            "{}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The interface on `subnet` (the job's internal network), and the
/// guard's address there.
fn interface_in(subnet: &str) -> anyhow::Result<(String, Ipv4Addr)> {
    interface_on(subnet, &sh(&["ip", "-o", "-4", "addr", "show"])?)
}

/// The interface on `subnet` in `addrs`, the output of `ip -o -4 addr show`.
fn interface_on(subnet: &str, addrs: &str) -> anyhow::Result<(String, Ipv4Addr)> {
    let net: Ipv4Net = subnet
        .parse()
        .with_context(|| format!("HOD_GUARD_INTERNAL {subnet:?}"))?;
    // `2: eth1    inet 172.22.0.2/16 brd ...`
    for line in addrs.lines() {
        let f: Vec<&str> = line.split_whitespace().collect();
        let (Some(dev), Some(addr)) = (f.get(1), f.get(3)) else {
            continue;
        };
        let Some(ip) = addr
            .split('/')
            .next()
            .and_then(|a| a.parse::<Ipv4Addr>().ok())
        else {
            continue;
        };
        if net.contains(&ip) {
            return Ok(((*dev).to_string(), ip));
        }
    }
    bail!("no interface on the job's network {subnet}")
}

/// The interface of the default route: the outgoing network.
fn default_interface() -> anyhow::Result<String> {
    let out = sh(&["ip", "route", "show", "default"])?;
    out.split_whitespace()
        .skip_while(|w| *w != "dev")
        .nth(1)
        .map(str::to_string)
        .context("no default route: the guard needs an outgoing network")
}

/// The guard's own resolver, from its resolv.conf.
fn upstream() -> anyhow::Result<SocketAddr> {
    let conf = read(Path::new("/etc/resolv.conf")).unwrap_or_default();
    conf.lines()
        .filter_map(|l| l.trim().strip_prefix("nameserver"))
        .filter_map(|a| a.trim().parse::<Ipv4Addr>().ok())
        .map(|ip| SocketAddr::from((ip, 53)))
        .next()
        .context("no IPv4 nameserver in /etc/resolv.conf")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `ip -o -4 addr show` in a guard: loopback, a point-to-point link
    /// (a bare address, its peer after it) and the job's network.
    const ADDRS: &str = "\
1: lo    inet 127.0.0.1/8 scope host lo\\       valid_lft forever preferred_lft forever
2: tun0    inet 10.9.0.1 peer 10.9.0.2/32 scope global tun0\\       valid_lft forever preferred_lft forever
3: eth1    inet 172.22.0.2/16 brd 172.22.255.255 scope global eth1\\       valid_lft forever preferred_lft forever
";

    fn on(subnet: &str) -> anyhow::Result<(String, Ipv4Addr)> {
        interface_on(subnet, ADDRS)
    }

    #[test]
    fn finds_the_interface_on_the_subnet() {
        let eth1 = ("eth1".to_string(), Ipv4Addr::new(172, 22, 0, 2));
        assert_eq!(on("172.22.0.0/16").unwrap(), eth1);
        // Host bits in the subnet are ignored.
        assert_eq!(on("172.22.0.5/16").unwrap(), eth1);
        assert_eq!(
            on("10.9.0.0/24").unwrap(),
            ("tun0".to_string(), Ipv4Addr::new(10, 9, 0, 1))
        );
        // `/0` holds every address: the first line wins.
        assert_eq!(
            on("0.0.0.0/0").unwrap(),
            ("lo".to_string(), Ipv4Addr::LOCALHOST)
        );
        assert!(on("192.168.0.0/16").is_err());
    }

    #[test]
    fn refuses_a_subnet_that_is_not_one() {
        for bad in ["172.22.0.0/33", "172.22.0.0", "172.22.0.0/x", "eth1/16"] {
            assert!(on(bad).is_err(), "{bad}");
        }
    }
}
