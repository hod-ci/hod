//! Signature checks on any headers: GitLab's Standard Webhooks signature and
//! secret token, and Forgejo's HMAC. Lines of `name: value` headers, a blank
//! line, then the body. Never a panic, and never accepted unless signed.
#![no_main]

use kiln_forge::{Forge, Forgejo, GitLab, HeaderMap};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    let (head, body) = text.split_once("\n\n").unwrap_or((&text, ""));
    let mut headers = HeaderMap::new();
    for line in head.lines() {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        if let (Ok(n), Ok(v)) = (
            http::HeaderName::from_bytes(name.trim().as_bytes()),
            http::HeaderValue::from_str(value.trim()),
        ) {
            headers.append(n, v);
        }
    }
    let gitlab = GitLab::new(
        "http://127.0.0.1",
        "t",
        Some("a-secret-token-of-32-characters!!"),
        Some("whsec_AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8="),
    )
    .unwrap();
    // Random headers can't forge an HMAC-SHA256 over the body.
    assert!(gitlab.verify(&headers, body.as_bytes()).is_err());
    let _ = gitlab.delivery_id(&headers);
    let _ = gitlab.event_name(&headers);
    let forgejo = Forgejo::new("http://127.0.0.1", "t", "secret");
    assert!(forgejo.verify(&headers, body.as_bytes()).is_err());
    let _ = forgejo.delivery_id(&headers);
});
