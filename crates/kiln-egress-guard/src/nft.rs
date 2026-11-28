//! The guard's firewall: its own nftables table, in its own namespace,
//! loaded with the `nft` program.

use std::io::Write as _;
use std::net::Ipv4Addr;
use std::process::{Command, Stdio};

use anyhow::{Context as _, bail};

/// The rules: the job's TCP to the proxy, its DNS to the guard, the rest
/// forwarded only to allowed addresses (anywhere, in audit mode), UDP 443
/// and IPv6 refused, and masquerade on the way out.
pub fn rules(inside: &str, outside: &str, guard: Ipv4Addr, block: bool, proxy: u16) -> String {
    let forward = if block {
        format!("iifname \"{inside}\" ip daddr @ok accept")
    } else {
        format!("iifname \"{inside}\" accept")
    };
    format!(
        r#"table inet kiln
delete table inet kiln
table inet kiln {{
  set ok {{ type ipv4_addr; }}
  chain guard_pre {{
    type nat hook prerouting priority dstnat; policy accept;
    iifname "{inside}" ip daddr != {guard} meta l4proto tcp redirect to :{proxy}
  }}
  chain guard_input {{
    type filter hook input priority filter; policy accept;
    iifname "{inside}" ip daddr {guard} udp dport 53 accept
    iifname "{inside}" ip daddr {guard} tcp dport {{ 53, {proxy} }} accept
    iifname "{inside}" ct state established,related accept
    iifname "{inside}" reject
  }}
  chain guard_forward {{
    type filter hook forward priority filter; policy drop;
    ct state established,related accept
    iifname "{inside}" meta nfproto ipv6 drop
    iifname "{inside}" udp dport 443 reject
    {forward}
    iifname "{inside}" reject
  }}
  chain guard_post {{
    type nat hook postrouting priority srcnat; policy accept;
    oifname "{outside}" masquerade
  }}
}}
"#
    )
}

/// Loads [`rules`].
pub fn load(
    inside: &str,
    outside: &str,
    guard: Ipv4Addr,
    block: bool,
    proxy: u16,
) -> anyhow::Result<()> {
    nft(&rules(inside, outside, guard, block, proxy))
}

/// Lets the job's non-TCP traffic reach `ips` (TCP goes through the proxy).
pub fn allow(ips: &[Ipv4Addr]) -> anyhow::Result<()> {
    if ips.is_empty() {
        return Ok(());
    }
    let list: Vec<String> = ips.iter().map(Ipv4Addr::to_string).collect();
    nft(&format!(
        "add element inet kiln ok {{ {} }}\n",
        list.join(", ")
    ))
}

fn nft(script: &str) -> anyhow::Result<()> {
    let mut child = Command::new("nft")
        .args(["-f", "-"])
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("running nft")?;
    child
        .stdin
        .take()
        .context("nft's stdin")?
        .write_all(script.as_bytes())?;
    let out = child.wait_with_output()?;
    if !out.status.success() {
        bail!("nft: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn block_forwards_to_learnt_addresses_only() {
        let r = rules("eth1", "eth0", Ipv4Addr::new(10, 0, 0, 2), true, 15001);
        assert!(r.contains("iifname \"eth1\" ip daddr @ok accept"), "{r}");
        assert!(r.contains("udp dport 443 reject"));
        assert!(r.contains("redirect to :15001"));
        assert!(r.contains("oifname \"eth0\" masquerade"));
        let a = rules("eth1", "eth0", Ipv4Addr::new(10, 0, 0, 2), false, 15001);
        assert!(a.contains("    iifname \"eth1\" accept\n"), "{a}");
    }
}
