use http::HeaderValue;
use proptest::prelude::*;

use super::*;

fn ip(s: &str) -> IpAddr {
    s.parse().unwrap()
}

fn config(proxies: &[&str], header: &str) -> ClientIpConfig {
    ClientIpConfig {
        proxies: TrustedProxies::parse(proxies).unwrap(),
        source: Source::parse(header).unwrap(),
    }
}

fn headers(name: &str, lines: &[&str]) -> HeaderMap {
    let mut h = HeaderMap::new();
    let name = HeaderName::try_from(name).unwrap();
    for l in lines {
        h.append(&name, l.parse().unwrap());
    }
    h
}

/// A case: its name, the trusted proxies, the peer, the X-Forwarded-For
/// lines, and the client.
type Case = (
    &'static str,
    &'static [&'static str],
    &'static str,
    &'static [&'static str],
    &'static str,
);

const XFF: &[Case] = &[
    (
        "no proxies: the peer",
        &[],
        "203.0.113.9",
        &["198.51.100.7"],
        "203.0.113.9",
    ),
    (
        "untrusted peer: the peer",
        &["10.0.0.1"],
        "203.0.113.9",
        &["198.51.100.7"],
        "203.0.113.9",
    ),
    (
        "trusted peer, no header",
        &["10.0.0.1"],
        "10.0.0.1",
        &[],
        "10.0.0.1",
    ),
    (
        "trusted peer, one entry",
        &["10.0.0.1"],
        "10.0.0.1",
        &["198.51.100.7"],
        "198.51.100.7",
    ),
    (
        "a spoofed entry on the left loses to the proxy's",
        &["10.0.0.1"],
        "10.0.0.1",
        &["1.2.3.4, 198.51.100.7"],
        "198.51.100.7",
    ),
    (
        "two trusted proxies",
        &["10.0.0.0/8"],
        "10.0.0.1",
        &["1.2.3.4, 198.51.100.7, 10.0.0.2"],
        "198.51.100.7",
    ),
    (
        "every entry trusted: the leftmost",
        &["10.0.0.0/8"],
        "10.0.0.1",
        &["10.0.0.3, 10.0.0.2"],
        "10.0.0.3",
    ),
    (
        "unparseable rightmost: the peer",
        &["10.0.0.1"],
        "10.0.0.1",
        &["198.51.100.7, unknown"],
        "10.0.0.1",
    ),
    (
        "unparseable in the middle stops the walk",
        &["10.0.0.0/8"],
        "10.0.0.1",
        &["198.51.100.7, garbage, 10.0.0.2"],
        "10.0.0.2",
    ),
    (
        "empty entries are skipped",
        &["10.0.0.1"],
        "10.0.0.1",
        &["198.51.100.7, ,"],
        "198.51.100.7",
    ),
    (
        "an empty line is skipped",
        &["10.0.0.1"],
        "10.0.0.1",
        &["198.51.100.7", ""],
        "198.51.100.7",
    ),
    (
        "IPv4 with a port",
        &["10.0.0.1"],
        "10.0.0.1",
        &["198.51.100.7:4711"],
        "198.51.100.7",
    ),
    (
        "IPv6 with a port",
        &["10.0.0.1"],
        "10.0.0.1",
        &["[2001:db8::1]:4711"],
        "2001:db8::1",
    ),
    (
        "bracketed IPv6",
        &["10.0.0.1"],
        "10.0.0.1",
        &["[2001:db8::1]"],
        "2001:db8::1",
    ),
    (
        "bare IPv6",
        &["10.0.0.1"],
        "10.0.0.1",
        &["2001:db8::1"],
        "2001:db8::1",
    ),
    (
        "IPv4-mapped peer is trusted as IPv4",
        &["10.0.0.1"],
        "::ffff:10.0.0.1",
        &["198.51.100.7"],
        "198.51.100.7",
    ),
    (
        "IPv4-mapped untrusted peer comes back as IPv4",
        &[],
        "::ffff:203.0.113.9",
        &[],
        "203.0.113.9",
    ),
    (
        "IPv4-mapped entry",
        &["10.0.0.1"],
        "10.0.0.1",
        &["::ffff:198.51.100.7"],
        "198.51.100.7",
    ),
    (
        "IPv4-mapped proxy entry is skipped",
        &["10.0.0.0/8"],
        "10.0.0.1",
        &["198.51.100.7, ::ffff:10.0.0.2"],
        "198.51.100.7",
    ),
    (
        "repeated lines are one list, in order",
        &["10.0.0.0/8"],
        "10.0.0.1",
        &["1.2.3.4, 198.51.100.7", "10.0.0.2"],
        "198.51.100.7",
    ),
    (
        "private_ranges",
        &["private_ranges"],
        "172.18.0.5",
        &["198.51.100.7"],
        "198.51.100.7",
    ),
    (
        "private_ranges over IPv6",
        &["private_ranges"],
        "fd00::5",
        &["198.51.100.7"],
        "198.51.100.7",
    ),
    (
        "private_ranges is not public",
        &["private_ranges"],
        "172.32.0.1",
        &["198.51.100.7"],
        "172.32.0.1",
    ),
];

#[test]
fn x_forwarded_for_is_walked_from_the_right() {
    for (case, proxies, peer, lines, want) in XFF {
        let got = client_ip(
            ip(peer),
            &headers("x-forwarded-for", lines),
            &config(proxies, "X-Forwarded-For"),
        );
        assert_eq!(got, ip(want), "{case}");
    }
}

#[test]
fn a_one_address_header_is_read_alone() {
    let c = config(&["10.0.0.1"], "CF-Connecting-IP");
    let peer = ip("10.0.0.1");
    let cases: &[(&str, &[&str], &str)] = &[
        ("one address", &["198.51.100.7"], "198.51.100.7"),
        ("with a port", &["[2001:db8::1]:443"], "2001:db8::1"),
        ("missing", &[], "10.0.0.1"),
        ("repeated", &["198.51.100.7", "198.51.100.8"], "10.0.0.1"),
        ("a list", &["198.51.100.7, 198.51.100.8"], "10.0.0.1"),
        ("garbage", &["unknown"], "10.0.0.1"),
    ];
    for (case, lines, want) in cases {
        assert_eq!(
            client_ip(peer, &headers("cf-connecting-ip", lines), &c),
            ip(want),
            "{case}"
        );
    }
    // X-Forwarded-For is not read in this mode.
    let xff = headers("x-forwarded-for", &["198.51.100.7"]);
    assert_eq!(client_ip(peer, &xff, &c), peer);
    // Nor is the header believed from an untrusted peer.
    let h = headers("cf-connecting-ip", &["198.51.100.7"]);
    assert_eq!(client_ip(ip("203.0.113.9"), &h, &c), ip("203.0.113.9"));
}

#[test]
fn non_utf8_header_bytes_stop_the_walk() {
    let c = config(&["10.0.0.0/8"], "x-forwarded-for");
    let mut h = HeaderMap::new();
    h.append("x-forwarded-for", "198.51.100.7".parse().unwrap());
    h.append(
        "x-forwarded-for",
        HeaderValue::from_bytes(b"\xff10.0.0.2").unwrap(),
    );
    assert_eq!(client_ip(ip("10.0.0.1"), &h, &c), ip("10.0.0.1"));
}

#[test]
fn trusted_proxies_parse() {
    let p = TrustedProxies::parse(&[
        "10.0.0.1",
        "192.168.0.0/16",
        "2001:db8::/32",
        "::ffff:172.16.0.0/108",
    ])
    .unwrap();
    for yes in [
        "10.0.0.1",
        "192.168.4.4",
        "2001:db8::9",
        "172.16.3.3",
        "::ffff:10.0.0.1",
    ] {
        assert!(p.contains(ip(yes)), "{yes}");
    }
    for no in ["10.0.0.2", "192.169.0.1", "2001:db9::1", "172.32.0.1"] {
        assert!(!p.contains(ip(no)), "{no}");
    }
    let private = TrustedProxies::parse(&[" private_ranges "]).unwrap();
    assert_eq!(private.nets().len(), 6);
    for yes in [
        "127.0.0.1",
        "10.1.2.3",
        "172.31.255.255",
        "192.168.1.1",
        "::1",
        "fc00::1",
        "fdff::1",
    ] {
        assert!(private.contains(ip(yes)), "{yes}");
    }
    for no in ["8.8.8.8", "172.15.0.1", "fe80::1", "2001:db8::1"] {
        assert!(!private.contains(ip(no)), "{no}");
    }
    for bad in ["10.0.0.0/33", "example.com", "", "private-ranges"] {
        let e = TrustedProxies::parse(&[bad]).unwrap_err();
        assert_eq!(e, Error::Proxy(bad.into()));
        assert!(e.to_string().contains(&format!("{bad:?}")), "{e}");
    }
}

#[test]
fn sources_parse() {
    assert_eq!(
        Source::parse("X-Forwarded-For").unwrap(),
        Source::XForwardedFor
    );
    assert_eq!(
        Source::parse("CF-Connecting-IP").unwrap(),
        Source::Single(HeaderName::from_static("cf-connecting-ip"))
    );
    assert_eq!(
        Source::parse("not a header"),
        Err(Error::Header("not a header".into()))
    );
}

fn any_ip() -> impl Strategy<Value = IpAddr> {
    prop_oneof![
        any::<[u8; 4]>().prop_map(IpAddr::from),
        any::<[u8; 16]>().prop_map(IpAddr::from),
        // Mostly inside the trusted 10/8, so walks go further.
        any::<[u8; 3]>().prop_map(|b| IpAddr::from([10, b[0], b[1], b[2]])),
    ]
}

/// Header text: addresses (with and without ports and brackets), junk,
/// and separators.
fn any_header() -> impl Strategy<Value = String> {
    let entry = prop_oneof![
        any_ip().prop_map(|i| i.to_string()),
        any_ip().prop_map(|i| SocketAddr::new(i, 80).to_string()),
        "[ -~]{0,12}",
    ];
    prop::collection::vec(entry, 0..6).prop_map(|v| v.join(", "))
}

fn header_map(lines: &[String]) -> HeaderMap {
    let mut h = HeaderMap::new();
    for l in lines {
        if let Ok(v) = HeaderValue::from_str(l) {
            h.append("x-forwarded-for", v);
        }
    }
    h
}

/// Every address the header text could yield.
fn mentioned(lines: &[String]) -> Vec<IpAddr> {
    lines
        .iter()
        .flat_map(|l| l.split(','))
        .filter_map(parse_entry)
        .collect()
}

proptest! {
    /// A peer that isn't trusted always gets its own address back.
    #[test]
    fn an_untrusted_peer_is_itself(peer in any_ip(), lines in prop::collection::vec(any_header(), 0..3)) {
        let c = config(&["10.0.0.0/8"], "x-forwarded-for");
        prop_assume!(!c.proxies.contains(peer));
        prop_assert_eq!(client_ip(peer, &header_map(&lines), &c), normalize(peer));
    }

    /// From a trusted peer, the answer is the peer or an address in the
    /// header, never anything else.
    #[test]
    fn a_trusted_peer_yields_the_peer_or_a_header_address(
        tail in any::<[u8; 3]>(),
        lines in prop::collection::vec(any_header(), 0..3),
    ) {
        let peer = IpAddr::from([10, tail[0], tail[1], tail[2]]);
        let c = config(&["10.0.0.0/8"], "x-forwarded-for");
        let got = client_ip(peer, &header_map(&lines), &c);
        prop_assert!(got == peer || mentioned(&lines).contains(&got), "{got}");
    }

    /// Whatever a client writes left of the address the trusted proxy
    /// appended can't change the answer.
    #[test]
    fn the_left_of_the_list_cannot_move_the_answer(
        spoof in any_header(),
        client in any::<[u8; 4]>(),
    ) {
        let client = IpAddr::from(client);
        let c = config(&["10.0.0.0/8"], "x-forwarded-for");
        prop_assume!(!c.proxies.contains(client));
        let line = if spoof.is_empty() { client.to_string() } else { format!("{spoof}, {client}") };
        let peer = ip("10.0.0.1");
        prop_assert_eq!(client_ip(peer, &header_map(&[line]), &c), client);
    }
}
