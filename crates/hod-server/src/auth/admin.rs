//! The admin token (design/walking-skeleton.md, phase 2) and the web
//! UI's session cookies (design/rest-api.md, section 7): checking a
//! bearer token, reading cookies, and refusing cross-site changes. The
//! caller module turns these into a principal.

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

/// The session cookie's name. Over https, `__Host-hod_session`: browsers
/// accept the prefix only there, and https servers have hosts of their
/// own. Over plain http, `hod_session_<port>`: cookies aren't kept apart
/// by port, so servers side by side on one host (development, tests,
/// worktrees) would otherwise sign each other out.
pub fn session_cookie_name(public_url: &str) -> String {
    if public_url.starts_with("https://") {
        return "__Host-hod_session".into();
    }
    let authority = public_url
        .split_once("://")
        .map_or(public_url, |(_, rest)| rest)
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default();
    let port = authority
        .rsplit_once(':')
        .map(|(_, p)| p)
        .filter(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
        .unwrap_or("80");
    format!("hod_session_{port}")
}

/// The name of the cookie that ties a sign-in under way to the browser
/// that started it: as the session cookie's, with `login` for `session`.
pub fn login_cookie_name(public_url: &str) -> String {
    session_cookie_name(public_url).replacen("session", "login", 1)
}

/// The session cookie's `Set-Cookie`, for `max_age` seconds (0 clears
/// it): `SameSite=Strict`, so no other site's page sends it.
pub fn session_cookie(public_url: &str, value: &str, max_age: u64) -> axum::http::HeaderValue {
    let name = session_cookie_name(public_url);
    set_cookie(public_url, &name, value, max_age, "Strict")
}

/// The sign-in cookie's `Set-Cookie`, for `max_age` seconds (0 clears it):
/// `SameSite=Lax`, as it must come back with the provider's redirect,
/// which a `Strict` cookie doesn't.
pub fn login_cookie(public_url: &str, value: &str, max_age: u64) -> axum::http::HeaderValue {
    let name = login_cookie_name(public_url);
    set_cookie(public_url, &name, value, max_age, "Lax")
}

/// A `Set-Cookie` value: `name=value` for `max_age` seconds (0 clears it),
/// `HttpOnly`, on every path, `Secure` over https.
fn set_cookie(
    public_url: &str,
    name: &str,
    value: &str,
    max_age: u64,
    same_site: &str,
) -> axum::http::HeaderValue {
    let secure = if public_url.starts_with("https://") {
        "; Secure"
    } else {
        ""
    };
    let cookie = format!(
        "{name}={value}; Path=/; HttpOnly; SameSite={same_site}; Max-Age={max_age}{secure}"
    );
    // Cookie values are hex or base64url behind an ASCII prefix: always a
    // valid header value.
    axum::http::HeaderValue::from_str(&cookie)
        .unwrap_or_else(|_| axum::http::HeaderValue::from_static("invalid=; Max-Age=0"))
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
/// that doesn't send it (browsers send it only over https and to
/// localhost) sends `Origin`, which must be the server's public URL's
/// origin or have the request's `Host` as its host. The public URL covers
/// a reverse proxy that rewrites `Host`. A request with neither header
/// isn't from a browser page.
pub fn same_origin(method: &Method, headers: &HeaderMap, public_url: &str) -> bool {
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
            if origin_of(public_url).is_some_and(|o| o.eq_ignore_ascii_case(origin)) {
                return true;
            }
            let host = origin
                .split_once("://")
                .map(|(_, rest)| rest)
                .unwrap_or_default();
            get(header::HOST).is_some_and(|h| !host.is_empty() && h.eq_ignore_ascii_case(host))
        }
    }
}

/// `scheme://host[:port]` of a URL, as browsers send it in `Origin`.
fn origin_of(url: &str) -> Option<&str> {
    let (scheme, rest) = url.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    (!scheme.is_empty() && !authority.is_empty())
        .then(|| &url[..scheme.len() + 3 + authority.len()])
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
        let h = with(&[("cookie", "a=1; hod_session=hod_sess_x"), ("cookie", "b=2")]);
        assert_eq!(cookie(&h, "hod_session"), Some("hod_sess_x"));
        assert_eq!(cookie(&h, "b"), Some("2"));
        assert_eq!(cookie(&h, "hod"), None);
        assert_eq!(
            cookie(&with(&[("cookie", "hod_session=")]), "hod_session"),
            None
        );
        assert_eq!(
            session_cookie_name("https://ci.example.com"),
            "__Host-hod_session"
        );
        assert_eq!(
            session_cookie_name("http://localhost:8090"),
            "hod_session_8090"
        );
        assert_eq!(session_cookie_name("http://ci.lan/"), "hod_session_80");
        assert_eq!(
            session_cookie_name("http://[::1]:9000/x"),
            "hod_session_9000"
        );
        assert_eq!(session_cookie_name("http://[::1]"), "hod_session_80");
    }

    #[test]
    fn refuses_cross_site_changes() {
        let post = Method::POST;
        let public = "http://ci:8090";
        let ok = |pairs: &[(&'static str, &str)]| same_origin(&post, &with(pairs), public);
        // Fetch Metadata decides when it's there.
        assert!(ok(&[("sec-fetch-site", "same-origin")]));
        assert!(ok(&[("sec-fetch-site", "none")]));
        assert!(!ok(&[("sec-fetch-site", "same-site")]));
        assert!(!ok(&[
            ("sec-fetch-site", "cross-site"),
            ("origin", "http://ci:8090"),
            ("host", "ci:8090")
        ]));
        // Else Origin against Host.
        assert!(ok(&[("origin", "http://ci:8090"), ("host", "ci:8090")]));
        assert!(!ok(&[
            ("origin", "https://evil.example"),
            ("host", "ci:8090")
        ]));
        assert!(!ok(&[("origin", "null"), ("host", "ci:8090")]));
        // Or against the public URL, when a proxy rewrote Host.
        assert!(ok(&[
            ("origin", "http://ci:8090"),
            ("host", "127.0.0.1:9000")
        ]));
        assert!(same_origin(
            &post,
            &with(&[("origin", "https://ci.example.com")]),
            "https://ci.example.com/"
        ));
        assert!(!ok(&[
            ("origin", "http://ci:8091"),
            ("host", "127.0.0.1:9000")
        ]));
        // Neither: not a browser page.
        assert!(same_origin(&post, &HeaderMap::new(), public));
        // Reading is always allowed.
        assert!(same_origin(
            &Method::GET,
            &with(&[("sec-fetch-site", "cross-site")]),
            public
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
