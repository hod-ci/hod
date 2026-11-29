//! Who is calling. For now only the admin token (docs/design/walking-skeleton.md,
//! phase 2), as a bearer token or through the web UI's session cookie
//! (docs/design/rest-api.md, section 7); runner credentials and job tokens
//! come with the runner service. The REST API turns these errors into 401
//! and 403 responses (api.rs).

use axum::http::{HeaderMap, Method, header};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

/// Checks admin bearer tokens. Keeps only a hash of the token, and compares
/// hashes in constant time, so neither the token nor how much of it matched
/// leaks.
#[derive(Clone)]
pub struct AdminAuth {
    hash: [u8; 32],
}

impl AdminAuth {
    /// Accepts `token`.
    pub fn new(token: &str) -> Self {
        AdminAuth {
            hash: Sha256::digest(token.as_bytes()).into(),
        }
    }

    /// Whether `token` is the admin token.
    pub fn accepts(&self, token: &str) -> bool {
        let h: [u8; 32] = Sha256::digest(token.as_bytes()).into();
        h.ct_eq(&self.hash).into()
    }

    /// Identifies the admin token without revealing it: a hash of its hash.
    /// Sessions record it, so changing the token ends them.
    pub fn fingerprint(&self) -> Vec<u8> {
        Sha256::digest(self.hash).to_vec()
    }

    /// Ok if the request carries the admin token as a bearer token.
    pub fn verify(&self, headers: &HeaderMap) -> Result<(), AuthError> {
        match bearer(headers) {
            Some(t) if self.accepts(t) => Ok(()),
            Some(_) => Err(AuthError::Invalid),
            None => Err(AuthError::Missing),
        }
    }
}

/// Why a request isn't authenticated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthError {
    /// No bearer token.
    Missing,
    /// A bearer token that isn't valid.
    Invalid,
}

/// The token in `Authorization: Bearer <token>`.
pub fn bearer(headers: &HeaderMap) -> Option<&str> {
    let v = headers
        .get(axum::http::header::AUTHORIZATION)?
        .to_str()
        .ok()?;
    let (scheme, token) = v.split_once(' ')?;
    scheme
        .eq_ignore_ascii_case("bearer")
        .then(|| token.trim())
        .filter(|t| !t.is_empty())
}

/// The session cookie's name: with the `__Host-` prefix, which browsers
/// accept only over https, when the server's public URL is https.
pub fn session_cookie_name(public_url: &str) -> &'static str {
    if public_url.starts_with("https://") {
        "__Host-kiln_session"
    } else {
        "kiln_session"
    }
}

/// The value of cookie `name`, if the request sends it.
pub fn cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|c| c.trim().split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v.trim())
        .filter(|v| !v.is_empty())
}

/// Whether a request may change something on the strength of a cookie:
/// safe methods always may; others only from the server's own pages. This
/// is the check Go 1.25's `CrossOriginProtection` makes: `Sec-Fetch-Site`
/// must be `same-origin` or `none` (typed in, or a bookmark); a browser
/// that doesn't send it sends `Origin`, whose host must be the request's
/// `Host`. A request with neither isn't from a browser page.
pub fn same_origin(method: &Method, headers: &HeaderMap) -> bool {
    if matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS) {
        return true;
    }
    let get = |h| headers.get(h).and_then(|v| v.to_str().ok());
    if let Some(site) = get(header::HeaderName::from_static("sec-fetch-site")) {
        return matches!(site, "same-origin" | "none");
    }
    match get(header::ORIGIN) {
        None => true,
        Some(origin) => {
            let host = origin
                .split_once("://")
                .map(|(_, rest)| rest)
                .unwrap_or_default();
            get(header::HOST).is_some_and(|h| !host.is_empty() && h.eq_ignore_ascii_case(host))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with(pairs: &[(&'static str, &str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            h.append(*k, v.parse().unwrap());
        }
        h
    }

    #[test]
    fn reads_cookies() {
        let h = with(&[("cookie", "a=1; kiln_session=ksess_x"), ("cookie", "b=2")]);
        assert_eq!(cookie(&h, "kiln_session"), Some("ksess_x"));
        assert_eq!(cookie(&h, "b"), Some("2"));
        assert_eq!(cookie(&h, "kiln"), None);
        assert_eq!(
            cookie(&with(&[("cookie", "kiln_session=")]), "kiln_session"),
            None
        );
        assert_eq!(
            session_cookie_name("https://ci.example.com"),
            "__Host-kiln_session"
        );
        assert_eq!(session_cookie_name("http://localhost:8090"), "kiln_session");
    }

    #[test]
    fn refuses_cross_site_changes() {
        let post = Method::POST;
        // Fetch Metadata decides when it's there.
        assert!(same_origin(
            &post,
            &with(&[("sec-fetch-site", "same-origin")])
        ));
        assert!(same_origin(&post, &with(&[("sec-fetch-site", "none")])));
        assert!(!same_origin(
            &post,
            &with(&[("sec-fetch-site", "same-site")])
        ));
        assert!(!same_origin(
            &post,
            &with(&[
                ("sec-fetch-site", "cross-site"),
                ("origin", "http://ci:8090"),
                ("host", "ci:8090")
            ])
        ));
        // Else Origin against Host.
        assert!(same_origin(
            &post,
            &with(&[("origin", "http://ci:8090"), ("host", "ci:8090")])
        ));
        assert!(!same_origin(
            &post,
            &with(&[("origin", "https://evil.example"), ("host", "ci:8090")])
        ));
        assert!(!same_origin(
            &post,
            &with(&[("origin", "null"), ("host", "ci:8090")])
        ));
        // Neither: not a browser page.
        assert!(same_origin(&post, &HeaderMap::new()));
        // Reading is always allowed.
        assert!(same_origin(
            &Method::GET,
            &with(&[("sec-fetch-site", "cross-site")])
        ));
    }

    fn headers(v: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(axum::http::header::AUTHORIZATION, v.parse().unwrap());
        h
    }

    #[test]
    fn checks_bearer_tokens() {
        let auth = AdminAuth::new("secret-token");
        assert_eq!(auth.verify(&headers("Bearer secret-token")), Ok(()));
        assert_eq!(auth.verify(&headers("bearer  secret-token ")), Ok(()));
        assert_eq!(
            auth.verify(&headers("Bearer other")),
            Err(AuthError::Invalid)
        );
        assert_eq!(
            auth.verify(&headers("Basic secret-token")),
            Err(AuthError::Missing)
        );
        assert_eq!(auth.verify(&HeaderMap::new()), Err(AuthError::Missing));
    }
}
