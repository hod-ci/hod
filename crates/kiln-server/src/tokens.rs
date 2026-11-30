//! Kiln's tokens (ADR-0013). Each is 32 random bytes in hex behind a prefix
//! naming its kind, so secret scanners can recognise a leaked Kiln token,
//! and the server stores only its SHA-256 hash.

use sha2::{Digest, Sha256};

/// What a token is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Registers runners in a pool (`kreg_`).
    Registration,
    /// Authenticates a runner's RPCs for an hour (`kacc_`).
    Access,
    /// Authenticates one job's RPCs and its clone (`kjob_`).
    Job,
    /// Lets one step push to the refs it was granted (`kpush_`).
    Push,
    /// A web UI session, in its cookie (`ksess_`).
    Session,
    /// Signs a browser in once, within a minute (`klogin_`).
    LoginCode,
    /// Trades for a personal token once, within a minute: `kiln login`'s
    /// loopback code (`kcli_`).
    CliCode,
}

impl Kind {
    /// The token's prefix.
    pub fn prefix(self) -> &'static str {
        match self {
            Kind::Registration => "kreg_",
            Kind::Access => "kacc_",
            Kind::Job => "kjob_",
            Kind::Push => "kpush_",
            Kind::Session => "ksess_",
            Kind::LoginCode => "klogin_",
            Kind::CliCode => "kcli_",
        }
    }
}

/// A new random token of `kind`.
pub fn new(kind: Kind) -> Result<String, getrandom::Error> {
    let mut b = [0u8; 32];
    getrandom::fill(&mut b)?;
    Ok(format!("{}{}", kind.prefix(), hex::encode(b)))
}

/// A new personal token (`kpat_`, with a checksum: kiln_auth::token).
pub fn personal() -> Result<String, getrandom::Error> {
    let mut b = [0u8; 32];
    getrandom::fill(&mut b)?;
    Ok(kiln_auth::token::format(&b))
}

/// SHA-256 of a token: tokens are stored only hashed.
pub fn hash(token: &str) -> Vec<u8> {
    Sha256::digest(token.as_bytes()).to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_are_prefixed_and_random() {
        let a = new(Kind::Registration).unwrap();
        let b = new(Kind::Registration).unwrap();
        assert!(a.starts_with("kreg_") && a.len() == 5 + 64, "{a}");
        assert_ne!(a, b);
        assert!(new(Kind::Push).unwrap().starts_with("kpush_"));
        assert_eq!(hash(&a).len(), 32);
    }
}
