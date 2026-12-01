//! Hod's tokens (ADR-0013): `hod_<kind>_`, 32 random bytes in base62
//! and a checksum ([`hod_auth::token`]). The prefix lets secret scanners
//! recognise a leaked Hod token, the checksum lets the server turn away a
//! malformed one before any lookup, and the server stores only the
//! token's SHA-256.

use sha2::{Digest, Sha256};

pub use hod_auth::token::Kind;

/// A new random token of `kind`.
pub fn new(kind: Kind) -> Result<String, getrandom::Error> {
    let mut b = [0u8; hod_auth::token::RANDOM];
    getrandom::fill(&mut b)?;
    Ok(hod_auth::token::format(kind, &b))
}

/// Whether `token` is well formed for `kind`. Checked before every lookup:
/// a malformed token costs no database query.
pub fn valid(kind: Kind, token: &str) -> bool {
    hod_auth::token::check(kind, token).is_ok()
}

/// SHA-256 of a token: tokens are stored only hashed.
pub fn hash(token: &str) -> Vec<u8> {
    Sha256::digest(token.as_bytes()).to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_are_prefixed_checked_and_random() {
        let a = new(Kind::Registration).unwrap();
        let b = new(Kind::Registration).unwrap();
        assert!(
            a.starts_with("hod_reg_") && a.len() == "hod_reg_".len() + 43 + 6,
            "{a}"
        );
        assert_ne!(a, b);
        assert!(valid(Kind::Registration, &a));
        assert!(!valid(Kind::Job, &a));
        assert!(new(Kind::Push).unwrap().starts_with("hod_push_"));
        assert_eq!(hash(&a).len(), 32);
    }

    #[test]
    fn the_cli_knows_the_personal_prefix() {
        // The CLI can't link hod-auth (AGPL), so hod-api repeats it.
        assert_eq!(hod_api::PERSONAL_TOKEN_PREFIX, Kind::Personal.prefix());
    }
}
