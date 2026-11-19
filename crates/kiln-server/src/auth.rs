//! Who is calling. For now only the admin token (docs/design/walking-skeleton.md,
//! phase 2); runner credentials and job tokens come with the runner service.
//! The REST API turns these errors into 401 and 403 responses (api.rs).

use axum::http::HeaderMap;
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
