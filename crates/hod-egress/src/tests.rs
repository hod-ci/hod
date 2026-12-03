use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use proptest::prelude::*;

use super::*;

fn ip(s: &str) -> IpAddr {
    s.parse().unwrap()
}

#[test]
fn addresses() {
    let not_global = [
        // IPv4 special-purpose registry, one sample per range.
        "0.0.0.0",
        "0.1.2.3",
        "10.0.0.1",
        "100.64.0.1",
        "100.127.255.254",
        "127.0.0.1",
        "127.255.255.255",
        "169.254.0.1",
        "169.254.169.254",
        "172.16.0.1",
        "172.31.255.255",
        "192.0.0.1",
        "192.0.0.192",
        "192.0.2.1",
        "192.88.99.1",
        "192.168.1.1",
        "198.18.0.1",
        "198.19.255.255",
        "198.51.100.1",
        "203.0.113.1",
        "224.0.0.1",
        "239.255.255.250",
        "240.0.0.1",
        "255.255.255.255",
        // IPv6 special-purpose registry.
        "::",
        "::1",
        "100::1",
        "64:ff9b:1::1",
        "2001:2::1",
        "2001:db8::1",
        "3fff::1",
        "5f00::1",
        "fc00::1",
        "fd00:ec2::254",
        "fe80::1",
        "fec0::1",
        "ff02::1",
        // Unassigned, outside 2000::/3.
        "4000::1",
        // IPv4 inside IPv6 (the Mastodon CVE forms among them).
        "::ffff:127.0.0.1",
        "::ffff:10.0.0.1",
        "::ffff:169.254.169.254",
        "::127.0.0.1",
        "::10.0.0.1",
        "64:ff9b::7f00:1",
        "64:ff9b::a00:1",
        "2002:7f00:1::",
        "2002:a00:1::1",
        "2002:a9fe:a9fe::1",
        // Teredo: a public server, a private client (inverted).
        "2001:0:808:808:0:0:f5ff:fffe",
        // Teredo: a private server.
        "2001:0:a00:1:0:0:f7f7:f7f7",
    ];
    for a in not_global {
        assert!(!is_global(ip(a)), "{a} is not global");
    }
    let global = [
        "1.1.1.1",
        "8.8.8.8",
        "100.63.255.255",
        "100.128.0.1",
        "172.32.0.1",
        "192.0.1.1",
        "198.20.0.1",
        "223.255.255.255",
        "2606:4700::1111",
        "2a00:1450:4001::1",
        "::ffff:8.8.8.8",
        "64:ff9b::808:808",
        "2002:808:808::1",
        // Teredo: public server and client (8.8.4.4, inverted).
        "2001:0:808:808:0:0:f7f7:fbfb",
    ];
    for a in global {
        assert!(is_global(ip(a)), "{a} is global");
    }
}

#[test]
fn metadata_is_always_refused() {
    let wide = Policy::parse(&["0.0.0.0/0", "::/0", PRIVATE_RANGES]).unwrap();
    for a in [
        "169.254.169.254",
        "fd00:ec2::254",
        "100.100.100.200",
        "192.0.0.192",
        "::ffff:169.254.169.254",
        "::169.254.169.254",
        "64:ff9b::a9fe:a9fe",
        "2002:a9fe:a9fe::",
    ] {
        assert!(is_metadata(ip(a)), "{a}");
        assert!(!wide.allows_addr(ip(a)), "{a}");
    }
    assert!(wide.allows_addr(ip("169.254.1.1")));
    assert!(!is_metadata(ip("8.8.8.8")));
}

#[test]
fn allowlist() {
    let empty = Policy::default();
    assert!(empty.is_empty());
    assert!(empty.allows_addr(ip("8.8.8.8")));
    assert!(!empty.allows_addr(ip("10.1.2.3")));
    assert!(!empty.allows_addr(ip("::1")));

    let p = Policy::parse(&["10.1.0.0/16", " 192.168.5.5 ", "Git.LAN.", "fd12::/16"]).unwrap();
    assert!(!p.is_empty());
    assert!(p.allows_addr(ip("10.1.200.3")));
    assert!(p.allows_addr(ip("::ffff:10.1.0.1")));
    assert!(p.allows_addr(ip("64:ff9b::a01:1")));
    assert!(!p.allows_addr(ip("10.2.0.1")));
    assert!(p.allows_addr(ip("192.168.5.5")));
    assert!(!p.allows_addr(ip("192.168.5.6")));
    assert!(p.allows_addr(ip("fd12::5")));
    assert!(!p.allows_addr(ip("fd13::5")));
    assert!(p.allows_host("git.lan"));
    assert!(p.allows_host("GIT.lan."));
    assert!(!p.allows_host("sub.git.lan"));
    assert!(!p.allows_host("lan"));
    assert_eq!(
        p.entries().collect::<Vec<_>>(),
        ["10.1.0.0/16", "192.168.5.5/32", "fd12::/16", "git.lan"]
    );

    let private = Policy::parse(&[PRIVATE_RANGES]).unwrap();
    for a in [
        "127.0.0.1",
        "10.0.0.1",
        "172.20.0.1",
        "192.168.0.1",
        "::1",
        "fd00::1",
    ] {
        assert!(private.allows_addr(ip(a)), "{a}");
    }
    // Not link-local, CGNAT or the rest.
    for a in ["169.254.1.1", "100.64.0.1", "fe80::1", "0.0.0.0", "::"] {
        assert!(!private.allows_addr(ip(a)), "{a}");
    }

    for bad in [
        "10.0.0.0/33",
        "*.example.com",
        "git.lan:443",
        "http://x",
        "a..b",
        "-x",
        "",
    ] {
        let e = Policy::parse(&[bad]).unwrap_err();
        assert_eq!(e, Error(bad.to_string()));
        assert!(e.to_string().contains(PRIVATE_RANGES));
    }
}

#[test]
fn proxies() {
    let mut p = Policy::default();
    assert_eq!(
        p.allow_proxy("http://Proxy.Corp:3128/"),
        Some("proxy.corp".into())
    );
    assert_eq!(p.allow_proxy("egress.lan:8080"), Some("egress.lan".into()));
    assert_eq!(
        p.allow_proxy("socks5h://user:pw@socks.lan"),
        Some("socks.lan".into())
    );
    assert_eq!(p.allow_proxy("http://10.0.0.9:3128"), None);
    assert_eq!(p.allow_proxy("http://[fd00::1]:3128"), None);
    assert_eq!(p.allow_proxy("proxy.corp"), Some("proxy.corp".into()));
    assert_eq!(
        p.entries().collect::<Vec<_>>(),
        ["proxy.corp", "egress.lan", "socks.lan"]
    );
    assert!(!p.allows_addr(ip("10.0.0.9")));
}

#[test]
fn teredo_metadata() {
    let wide = Policy::parse(&["::/0"]).unwrap();
    // Server 169.254.169.254; client 169.254.169.254, inverted.
    for a in [
        "2001:0:a9fe:a9fe::ffff:ffff",
        "2001:0:808:808:0:0:5601:5601",
    ] {
        assert!(is_metadata(ip(a)), "{a}");
        assert!(!wide.allows_addr(ip(a)), "{a}");
    }
}

#[test]
fn literal_urls() {
    let guard = Policy::default().guard();
    for u in [
        "https://127.0.0.1/x",
        "https://2130706433/x",
        "https://0x7f.1/x",
        "https://127.1/x",
        "https://[::1]/x",
        "https://[::ffff:7f00:1]/x",
        "https://[::]/x",
        "https://0/x",
        "https://169.254.169.254/latest",
        "http://10.0.0.5:6443/x",
    ] {
        let url = url::Url::parse(u).unwrap();
        let e = guard.check_url(&url).unwrap_err();
        assert!(e.to_string().ends_with(
            "resolves to an address Hod doesn't fetch from (private, loopback or link-local); see HOD_OUTBOUND_ALLOW"
        ));
        assert_eq!(guard.refused(), Some(e));
    }
    let fresh = Policy::default().guard();
    for u in [
        "https://8.8.8.8/x",
        "https://[2606:4700::1111]/x",
        "https://localhost/x",
    ] {
        assert!(fresh.check_url(&url::Url::parse(u).unwrap()).is_ok(), "{u}");
    }
    assert_eq!(fresh.refused(), None);
    let allowed = Policy::parse(&["127.0.0.0/8"]).unwrap().guard();
    assert!(
        allowed
            .check_url(&url::Url::parse("https://2130706433/").unwrap())
            .is_ok()
    );
}

#[tokio::test]
async fn resolver() {
    use reqwest::dns::Resolve as _;
    let name = || "localhost".parse::<reqwest::dns::Name>().unwrap();

    let guard = Policy::default().guard();
    let e = match guard.resolve(name()).await {
        Ok(_) => panic!("localhost resolved"),
        Err(e) => e.to_string(),
    };
    assert!(
        e.starts_with("localhost resolves to an address Hod doesn't fetch from"),
        "{e}"
    );
    assert_eq!(guard.refused().unwrap().host, "localhost");

    for allow in ["127.0.0.0/8", "localhost"] {
        let guard = Policy::parse(&[allow, "::1"]).unwrap().guard();
        let addrs: Vec<_> = match guard.resolve(name()).await {
            Ok(a) => a.collect(),
            Err(e) => panic!("{allow}: {e}"),
        };
        assert!(!addrs.is_empty(), "{allow}");
        assert!(
            addrs.iter().all(|a| a.ip().is_loopback()),
            "{allow}: {addrs:?}"
        );
        assert_eq!(guard.refused(), None);
    }
}

proptest! {
    /// An IPv4 address, IPv4-mapped and in NAT64, is global in all three
    /// forms or in none.
    #[test]
    fn embedded_forms_agree(a: u32) {
        let v4 = Ipv4Addr::from(a);
        let o = v4.octets();
        let hi = u16::from_be_bytes([o[0], o[1]]);
        let lo = u16::from_be_bytes([o[2], o[3]]);
        let mapped = v4.to_ipv6_mapped();
        let nat64 = Ipv6Addr::new(0x64, 0xff9b, 0, 0, 0, 0, hi, lo);
        let g = is_global(IpAddr::V4(v4));
        prop_assert_eq!(is_global(IpAddr::V6(mapped)), g);
        prop_assert_eq!(is_global(IpAddr::V6(nat64)), g);
        prop_assert_eq!(is_metadata(IpAddr::V6(mapped)), is_metadata(IpAddr::V4(v4)));
    }
}
