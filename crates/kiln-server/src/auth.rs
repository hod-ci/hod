//! Who is calling. For now only the admin token (docs/design/walking-skeleton.md,
//! phase 2); runner credentials and job tokens come with the runner service.

use axum::http::HeaderMap;
use connectrpc::ConnectError;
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

    /// Ok if the request carries the admin token as a bearer token.
    pub fn check(&self, headers: &HeaderMap) -> Result<(), ConnectError> {
        match bearer(headers) {
            Some(t) if self.accepts(t) => Ok(()),
            Some(_) => Err(ConnectError::permission_denied("invalid token")),
            None => Err(ConnectError::unauthenticated(
                "missing bearer token (Authorization: Bearer <admin token>)",
            )),
        }
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(v: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(axum::http::header::AUTHORIZATION, v.parse().unwrap());
        h
    }

    #[test]
    fn checks_bearer_tokens() {
        let auth = AdminAuth::new("secret-token");
        assert!(auth.check(&headers("Bearer secret-token")).is_ok());
        assert!(auth.check(&headers("bearer  secret-token ")).is_ok());
        assert!(auth.check(&headers("Bearer other")).is_err());
        assert!(auth.check(&headers("Basic secret-token")).is_err());
        assert!(auth.check(&HeaderMap::new()).is_err());
    }
}
