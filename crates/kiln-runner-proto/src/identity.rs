//! Runner assertions (ADR-0013, runner-protocol.md section 2): a runner
//! proves it holds its private key by signing a short-lived JWT (RFC 7523)
//! with Ed25519, and gets an access token for it.
//!
//! Only one form is accepted: a compact JWS (RFC 7515) whose header is
//! `{"alg":"EdDSA","typ":"JWT"}`, verified with the runner's registered
//! public key. The algorithm is never taken from the token, so there is no
//! algorithm confusion, and `verify_strict` refuses weak keys and
//! malleable signatures.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use ed25519_dalek::{Signature, Signer};
pub use ed25519_dalek::{SigningKey, VerifyingKey};
use serde_json::{Value, json};

/// The longest an assertion may live: 5 minutes.
pub const MAX_TTL_SECS: i64 = 300;
/// How far a runner's clock may run ahead of the server's.
pub const CLOCK_SKEW_SECS: i64 = 60;
/// The longest assertion accepted, in bytes.
const MAX_LEN: usize = 2048;
const HEADER: &str = r#"{"alg":"EdDSA","typ":"JWT"}"#;

/// A new random signing key.
pub fn generate() -> Result<SigningKey, getrandom::Error> {
    let mut seed = [0u8; 32];
    getrandom::fill(&mut seed)?;
    Ok(SigningKey::from_bytes(&seed))
}

/// What a verified assertion says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Claims {
    /// The runner ID (`sub`, and `iss` too).
    pub runner_id: String,
    /// The server it is for (`aud`).
    pub audience: String,
    /// Expiry, in Unix seconds (`exp`).
    pub expires_at: i64,
    /// Its unique ID (`jti`), which the server remembers until it expires.
    pub id: String,
}

/// Signs an assertion for `runner_id` and `audience`, issued at `now` (Unix
/// seconds), valid for `ttl_secs` (at most [`MAX_TTL_SECS`]), with `jti`.
pub fn sign(
    key: &SigningKey,
    runner_id: &str,
    audience: &str,
    now: i64,
    ttl_secs: i64,
    jti: &str,
) -> String {
    let claims = json!({
        "iss": runner_id,
        "sub": runner_id,
        "aud": audience,
        "iat": now,
        "exp": now + ttl_secs.clamp(1, MAX_TTL_SECS),
        "jti": jti,
    });
    let input = format!("{}.{}", B64.encode(HEADER), B64.encode(claims.to_string()));
    let sig = key.sign(input.as_bytes());
    format!("{input}.{}", B64.encode(sig.to_bytes()))
}

/// Why an assertion was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// Not a well-formed EdDSA JWT.
    Malformed(&'static str),
    /// The signature doesn't match the runner's key.
    BadSignature,
    /// Wrong subject or audience, or a bad `jti`: it will never do.
    Invalid(String),
    /// Expired or issued in the future: the runner's clock may be off, and
    /// a new assertion may do.
    Time(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Malformed(why) => write!(f, "malformed assertion: {why}"),
            Error::BadSignature => {
                f.write_str("the assertion's signature doesn't match the runner's key")
            }
            Error::Invalid(why) => write!(f, "invalid assertion: {why}"),
            Error::Time(why) => write!(f, "assertion out of time: {why}"),
        }
    }
}

impl std::error::Error for Error {}

/// The runner ID an assertion claims to be from, before it is verified, so
/// the server can look up that runner's key. Trust nothing else in it.
pub fn subject(token: &str) -> Result<String, Error> {
    split(token)?
        .claims
        .get("sub")
        .and_then(Value::as_str)
        .map(String::from)
        .ok_or(Error::Malformed("no sub"))
}

/// Verifies `token` with `key`: the signature, that it is for `audience`,
/// and that it is valid at `now` (Unix seconds) and lives at most
/// [`MAX_TTL_SECS`].
pub fn verify(token: &str, key: &VerifyingKey, audience: &str, now: i64) -> Result<Claims, Error> {
    let Parts {
        input,
        claims,
        signature,
    } = split(token)?;
    let sig =
        Signature::from_slice(&signature).map_err(|_| Error::Malformed("bad signature length"))?;
    key.verify_strict(input.as_bytes(), &sig)
        .map_err(|_| Error::BadSignature)?;
    let text = |k: &'static str| {
        claims
            .get(k)
            .and_then(Value::as_str)
            .ok_or(Error::Malformed(k))
    };
    let num = |k: &'static str| {
        claims
            .get(k)
            .and_then(Value::as_i64)
            .ok_or(Error::Malformed(k))
    };
    let (iss, sub, aud, jti) = (text("iss")?, text("sub")?, text("aud")?, text("jti")?);
    let (iat, exp) = (num("iat")?, num("exp")?);
    if iss != sub {
        return Err(Error::Invalid("iss and sub differ".into()));
    }
    if aud != audience {
        return Err(Error::Invalid(format!(
            "it is for {aud:?}, not {audience:?}"
        )));
    }
    if jti.is_empty() || jti.len() > 128 {
        return Err(Error::Invalid("jti must be 1 to 128 characters".into()));
    }
    if exp <= now {
        return Err(Error::Time("it has expired".into()));
    }
    if iat > now + CLOCK_SKEW_SECS
        || exp - iat > MAX_TTL_SECS
        || exp > now + MAX_TTL_SECS + CLOCK_SKEW_SECS
    {
        return Err(Error::Time(format!(
            "it must be issued now and live at most {MAX_TTL_SECS} s; check the runner's clock"
        )));
    }
    Ok(Claims {
        runner_id: sub.to_string(),
        audience: aud.to_string(),
        expires_at: exp,
        id: jti.to_string(),
    })
}

/// A compact JWS with Kiln's header, taken apart.
struct Parts<'a> {
    /// What the signature covers: `header.claims`.
    input: &'a str,
    claims: serde_json::Map<String, Value>,
    signature: Vec<u8>,
}

/// Takes a compact JWS with Kiln's header apart.
fn split(token: &str) -> Result<Parts<'_>, Error> {
    if token.len() > MAX_LEN {
        return Err(Error::Malformed("too long"));
    }
    let (input, sig) = token
        .rsplit_once('.')
        .ok_or(Error::Malformed("not a JWT"))?;
    let (header, claims) = input.split_once('.').ok_or(Error::Malformed("not a JWT"))?;
    let header = B64
        .decode(header)
        .map_err(|_| Error::Malformed("bad header encoding"))?;
    let header: Value =
        serde_json::from_slice(&header).map_err(|_| Error::Malformed("bad header"))?;
    if header != serde_json::from_str::<Value>(HEADER).expect("valid") {
        return Err(Error::Malformed(
            r#"the header must be {"alg":"EdDSA","typ":"JWT"}"#,
        ));
    }
    let claims = B64
        .decode(claims)
        .map_err(|_| Error::Malformed("bad claims encoding"))?;
    let claims = match serde_json::from_slice(&claims) {
        Ok(Value::Object(m)) => m,
        _ => return Err(Error::Malformed("claims aren't a JSON object")),
    };
    let signature = B64
        .decode(sig)
        .map_err(|_| Error::Malformed("bad signature encoding"))?;
    Ok(Parts {
        input,
        claims,
        signature,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_800_000_000;

    fn key(b: u8) -> SigningKey {
        SigningKey::from_bytes(&[b; 32])
    }

    #[test]
    fn signed_assertions_verify() {
        let k = key(1);
        let t = sign(&k, "r1", "https://ci.example.com", NOW, 60, "j1");
        let c = verify(&t, &k.verifying_key(), "https://ci.example.com", NOW).unwrap();
        assert_eq!(
            c,
            Claims {
                runner_id: "r1".into(),
                audience: "https://ci.example.com".into(),
                expires_at: NOW + 60,
                id: "j1".into()
            }
        );
        assert_eq!(subject(&t).unwrap(), "r1");
    }

    #[test]
    fn bad_assertions_are_refused() {
        let k = key(1);
        let vk = k.verifying_key();
        let aud = "https://ci";
        let t = sign(&k, "r1", aud, NOW, 60, "j1");
        // Another runner's key, another server, or too late.
        assert_eq!(
            verify(&t, &key(2).verifying_key(), aud, NOW),
            Err(Error::BadSignature)
        );
        assert!(matches!(
            verify(&t, &vk, "https://other", NOW),
            Err(Error::Invalid(_))
        ));
        assert!(matches!(
            verify(&t, &vk, aud, NOW + 60),
            Err(Error::Time(_))
        ));
        // Issued in the future.
        let t2 = sign(&k, "r1", aud, NOW + 600, 60, "j1");
        assert!(matches!(verify(&t2, &vk, aud, NOW), Err(Error::Time(_))));
        // Tampered claims.
        let parts: Vec<&str> = t.split('.').collect();
        let forged = B64.encode(r#"{"iss":"r2","sub":"r2","aud":"https://ci","iat":1800000000,"exp":1800000060,"jti":"j"}"#);
        let tampered = format!("{}.{forged}.{}", parts[0], parts[2]);
        assert_eq!(verify(&tampered, &vk, aud, NOW), Err(Error::BadSignature));
        // Another algorithm, or none.
        for alg in [
            r#"{"alg":"none","typ":"JWT"}"#,
            r#"{"alg":"HS256","typ":"JWT"}"#,
        ] {
            let t3 = format!("{}.{}.{}", B64.encode(alg), parts[1], parts[2]);
            assert!(
                matches!(verify(&t3, &vk, aud, NOW), Err(Error::Malformed(_))),
                "{alg}"
            );
        }
        for junk in ["", "a.b", "a.b.c", &"x".repeat(4000)] {
            assert!(
                matches!(verify(junk, &vk, aud, NOW), Err(Error::Malformed(_))),
                "{junk}"
            );
        }
    }
}
