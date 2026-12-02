//! The client's IP behind trusted proxies (design/public-exposure.md,
//! section 1) on any header bytes, in both modes: never a panic, and a
//! peer that isn't trusted always gets its own address back.
#![no_main]

use std::net::IpAddr;

use hod_client_ip::{ClientIpConfig, Source, TrustedProxies, client_ip};
use http::{HeaderMap, HeaderValue};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    // Each line is one instance of the header.
    let mut headers = HeaderMap::new();
    for line in data.split(|&b| b == b'\n') {
        if let Ok(v) = HeaderValue::from_bytes(line) {
            headers.append("x-forwarded-for", v.clone());
            headers.append("x-real-ip", v);
        }
    }
    let proxies = TrustedProxies::parse(&["private_ranges"]).unwrap();
    for source in [Source::XForwardedFor, Source::parse("X-Real-IP").unwrap()] {
        let config = ClientIpConfig {
            proxies: proxies.clone(),
            source,
        };
        for peer in ["10.0.0.1", "::ffff:10.0.0.1", "fd00::1", "203.0.113.9"] {
            let peer: IpAddr = peer.parse().unwrap();
            let got = client_ip(peer, &headers, &config);
            if !proxies.contains(peer) {
                assert_eq!(got, peer);
            }
        }
    }
});
