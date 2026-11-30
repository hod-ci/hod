//! The personal token format (design/auth.md, section 6): `kpat_`, 32
//! random bytes in hex, then the CRC32 of those bytes in hex.
//!
//! The prefix lets secret scanners recognise a leaked token. The checksum
//! lets the server (and a scanner) turn away a mistyped or made-up token
//! before looking it up. It proves nothing: the token's SHA-256 is what the
//! server stores and compares.

use std::fmt;

/// Every personal token starts with this.
pub const PREFIX: &str = "kpat_";

/// The random part's length, in bytes.
const RANDOM: usize = 32;

/// A token's length: the prefix, the random bytes and the checksum in hex.
pub const LEN: usize = PREFIX.len() + 2 * RANDOM + 8;

/// Why a string isn't a personal token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BadToken {
    /// It doesn't start with `kpat_`.
    Prefix,
    /// It is too long or too short.
    Length,
    /// It has a character that isn't lowercase hex.
    NotHex,
    /// Its checksum doesn't match.
    Checksum,
}

impl fmt::Display for BadToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            BadToken::Prefix => "not a personal token (they start with kpat_)",
            BadToken::Length => "a personal token of the wrong length",
            BadToken::NotHex => "a personal token with a character that isn't hex",
            BadToken::Checksum => "a personal token whose checksum doesn't match: mistyped?",
        })
    }
}

impl std::error::Error for BadToken {}

/// The token made of these random bytes. The caller supplies them, so the
/// crate stays pure.
pub fn format(random: &[u8; RANDOM]) -> String {
    format!(
        "{PREFIX}{}{:08x}",
        hex::encode(random),
        crc32fast::hash(random)
    )
}

/// Whether `s` is a well-formed personal token: prefix, length, lowercase
/// hex and checksum.
pub fn check(s: &str) -> Result<(), BadToken> {
    let rest = s.strip_prefix(PREFIX).ok_or(BadToken::Prefix)?;
    if rest.len() != LEN - PREFIX.len() {
        return Err(BadToken::Length);
    }
    if !rest.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Err(BadToken::NotHex);
    }
    let (random, sum) = rest.split_at(2 * RANDOM);
    let random = hex::decode(random).map_err(|_| BadToken::NotHex)?;
    let sum = u32::from_str_radix(sum, 16).map_err(|_| BadToken::NotHex)?;
    if crc32fast::hash(&random) == sum {
        Ok(())
    } else {
        Err(BadToken::Checksum)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formatted_tokens_check() {
        let t = format(&[7; RANDOM]);
        assert_eq!(t.len(), LEN);
        // The checksum is the usual CRC-32 (IEEE), as zlib computes it.
        assert_eq!(t, format!("kpat_{}a3d824cb", "07".repeat(RANDOM)));
        assert_eq!(check(&t), Ok(()));
    }

    #[test]
    fn bad_tokens_say_why() {
        let t = format(&[1; RANDOM]);
        assert_eq!(check("kreg_00"), Err(BadToken::Prefix));
        assert_eq!(check(&t[..LEN - 1]), Err(BadToken::Length));
        assert_eq!(check(&format!("{t}0")), Err(BadToken::Length));
        assert_eq!(
            check(&t.to_uppercase().replace("KPAT_", "kpat_")),
            Err(BadToken::NotHex)
        );
        // One random digit changed: the checksum catches it.
        let mut typo = t.clone().into_bytes();
        typo[PREFIX.len()] = if typo[PREFIX.len()] == b'0' {
            b'1'
        } else {
            b'0'
        };
        assert_eq!(
            check(&String::from_utf8(typo).unwrap()),
            Err(BadToken::Checksum)
        );
        // A multi-byte character of the right byte length isn't hex.
        let odd = format!("{PREFIX}{}é{}", "0".repeat(2 * RANDOM - 2), "0".repeat(8));
        assert_eq!(check(&odd), Err(BadToken::NotHex));
    }

    proptest::proptest! {
        #[test]
        fn every_formatted_token_checks(random in proptest::array::uniform32(proptest::prelude::any::<u8>())) {
            proptest::prop_assert_eq!(check(&format(&random)), Ok(()));
        }

        #[test]
        fn check_never_panics(s in ".*") {
            let _ = check(&s);
        }
    }
}
