//! Hod's token format (ADR-0013), shared by every kind of token:
//!
//! ```text
//! hod_<kind>_<43 base62 characters><6 base62 characters of CRC-32>
//! ```
//!
//! It follows the ASF draft standard for scannable secret tokens, which is
//! GitHub's format written down:
//! - `hod_` names the issuer and `<kind>` what the token is for, so a
//!   secret scanner (or a person) recognises a leaked Hod token;
//! - `_` separates them, so a double-click selects the whole token;
//! - the body is 32 random bytes (256 bits) as fixed-width base62;
//! - the last 6 characters are the CRC-32 (IEEE) of the 43 body characters,
//!   in base62, so a scanner or the server can turn away a mistyped or
//!   made-up token without looking it up.
//!
//! The checksum proves nothing: anyone can compute one. The server stores
//! and compares only the token's SHA-256. The crate stays pure: callers
//! supply the random bytes.

use std::fmt;

/// What a token is for. Each kind has its own prefix.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    /// Registers runners in a pool (`hod_reg_`).
    Registration,
    /// Authenticates a runner's RPCs for an hour (`hod_runner_`).
    Runner,
    /// Authenticates one job's RPCs and its clone (`hod_job_`).
    Job,
    /// Lets one step push to the refs it was granted (`hod_push_`).
    Push,
    /// A web UI session, in its cookie (`hod_sess_`).
    Session,
    /// Signs a browser in once, within a minute (`hod_login_`).
    LoginCode,
    /// Trades for a personal token once, within a minute: `hod login`'s
    /// loopback code (`hod_cli_`).
    CliCode,
    /// A user's personal token, for the API and the CLI (`hod_pat_`).
    Personal,
    /// An invite link's secret: joins an org with a role (`hod_inv_`).
    Invite,
}

impl Kind {
    /// Every kind.
    pub const ALL: [Kind; 9] = [
        Kind::Registration,
        Kind::Runner,
        Kind::Job,
        Kind::Push,
        Kind::Session,
        Kind::LoginCode,
        Kind::CliCode,
        Kind::Personal,
        Kind::Invite,
    ];

    /// The kind's name, between `hod_` and `_`.
    pub fn name(self) -> &'static str {
        match self {
            Kind::Registration => "reg",
            Kind::Runner => "runner",
            Kind::Job => "job",
            Kind::Push => "push",
            Kind::Session => "sess",
            Kind::LoginCode => "login",
            Kind::CliCode => "cli",
            Kind::Personal => "pat",
            Kind::Invite => "inv",
        }
    }

    /// The kind's prefix: `hod_<name>_`.
    pub fn prefix(self) -> &'static str {
        match self {
            Kind::Registration => "hod_reg_",
            Kind::Runner => "hod_runner_",
            Kind::Job => "hod_job_",
            Kind::Push => "hod_push_",
            Kind::Session => "hod_sess_",
            Kind::LoginCode => "hod_login_",
            Kind::CliCode => "hod_cli_",
            Kind::Personal => "hod_pat_",
            Kind::Invite => "hod_inv_",
        }
    }

    /// What the kind is called in an error.
    fn what(self) -> &'static str {
        match self {
            Kind::Registration => "a runner registration token",
            Kind::Runner => "a runner access token",
            Kind::Job => "a job token",
            Kind::Push => "a push token",
            Kind::Session => "a session token",
            Kind::LoginCode => "a sign-in code",
            Kind::CliCode => "a hod login code",
            Kind::Personal => "a personal token",
            Kind::Invite => "an invite link",
        }
    }
}

/// A regular expression for every Hod token, for secret scanners. A match
/// is a Hod token when its last 6 characters are the base62 CRC-32 of the
/// 43 before them.
pub const PATTERN: &str =
    "hod_(reg|runner|job|push|sess|login|cli|pat|inv)_[0-9A-Za-z]{43}[0-4][0-9A-Za-z]{5}";

/// The random part's length, in bytes.
pub const RANDOM: usize = 32;

/// The body's length in base62 characters: 62^43 > 2^256.
const BODY: usize = 43;

/// The checksum's length in base62 characters: 62^6 > 2^32.
const SUM: usize = 6;

const ALPHABET: &[u8; 62] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

/// Why a string isn't a token of the kind asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BadToken {
    /// It doesn't start with the kind's prefix.
    Prefix(Kind),
    /// It is too long or too short.
    Length(Kind),
    /// It has a character that isn't a letter or a digit.
    Charset(Kind),
    /// Its checksum doesn't match.
    Checksum(Kind),
}

impl fmt::Display for BadToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            BadToken::Prefix(k) => {
                write!(f, "not {} (they start with {})", k.what(), k.prefix())
            }
            BadToken::Length(k) => write!(f, "{} of the wrong length", k.what()),
            BadToken::Charset(k) => write!(
                f,
                "{} with a character that isn't a letter or a digit",
                k.what()
            ),
            BadToken::Checksum(k) => {
                write!(f, "{} whose checksum doesn't match: mistyped?", k.what())
            }
        }
    }
}

impl std::error::Error for BadToken {}

/// The token of `kind` made of these random bytes.
pub fn format(kind: Kind, random: &[u8; RANDOM]) -> String {
    let body = base62_bytes(random);
    let mut s = String::with_capacity(kind.prefix().len() + BODY + SUM);
    s.push_str(kind.prefix());
    s.push_str(&body);
    s.push_str(&checksum(body.as_bytes()));
    s
}

/// Whether `s` is a well-formed token of `kind`: prefix, length, base62
/// characters and checksum.
pub fn check(kind: Kind, s: &str) -> Result<(), BadToken> {
    let rest = s
        .strip_prefix(kind.prefix())
        .ok_or(BadToken::Prefix(kind))?;
    if rest.len() != BODY + SUM {
        return Err(BadToken::Length(kind));
    }
    if !rest.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return Err(BadToken::Charset(kind));
    }
    let (body, sum) = rest.split_at(BODY);
    if checksum(body.as_bytes()) == sum {
        Ok(())
    } else {
        Err(BadToken::Checksum(kind))
    }
}

/// The kind `s` claims to be, from its prefix alone.
pub fn kind_of(s: &str) -> Option<Kind> {
    Kind::ALL.into_iter().find(|k| s.starts_with(k.prefix()))
}

/// The base62 CRC-32 of `body`, zero-padded to 6 characters.
fn checksum(body: &[u8]) -> String {
    let mut n = crc32fast::hash(body);
    let mut out = [b'0'; SUM];
    for c in out.iter_mut().rev() {
        *c = ALPHABET[(n % 62) as usize];
        n /= 62;
    }
    out.iter().map(|&c| char::from(c)).collect()
}

/// `random` as one big-endian number in base62, zero-padded to 43
/// characters: long division by 62, one digit at a time.
fn base62_bytes(random: &[u8; RANDOM]) -> String {
    let mut n = *random;
    let mut out = [b'0'; BODY];
    for c in out.iter_mut().rev() {
        let mut rem = 0u32;
        for b in &mut n {
            let cur = (rem << 8) | u32::from(*b);
            // rem < 62, so cur < 62 * 256 and the quotient fits a byte.
            *b = u8::try_from(cur / 62).unwrap_or(u8::MAX);
            rem = cur % 62;
        }
        *c = ALPHABET[rem as usize];
    }
    out.iter().map(|&c| char::from(c)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_secret_scanner_knows_the_pattern() {
        // The pre-commit hook and the pipeline's secrets job find leaked
        // tokens with this rule.
        let config = include_str!("../../../.gitleaks.toml");
        assert!(
            config.contains(&format!("regex = '''({PATTERN})'''")),
            ".gitleaks.toml's hod-token rule must be {PATTERN}"
        );
    }

    #[test]
    fn checksum_matches_the_asf_test_vector() {
        // The ASF draft standard's vector: 27 zeros.
        assert_eq!(checksum(&[b'0'; 27]), "2MvMGi");
    }

    #[test]
    fn bodies_are_fixed_width_base62() {
        // Computed independently (Python's int.from_bytes and zlib.crc32).
        assert_eq!(
            format(Kind::Personal, &[0; RANDOM]),
            format!("hod_pat_{}2CZclj", "0".repeat(BODY))
        );
        assert_eq!(
            format(Kind::Job, &[0xff; RANDOM]),
            "hod_job_yhjskwdA6OZ1AL1YmHWZWm8LLG7HjnuCA2j5rOw8Xp13sRzl1" // gitleaks:allow
        );
        assert_eq!(
            format(Kind::Runner, &[7; RANDOM]),
            "hod_runner_1fJjkkpe9PiTw9KSulA8Ghct30vZz4HpdQ5c5b9cPF12dZ9Ea" // gitleaks:allow
        );
    }

    #[test]
    fn kinds_have_short_lowercase_names_in_the_pattern() {
        let names: Vec<_> = Kind::ALL.iter().map(|k| k.name()).collect();
        assert!(
            PATTERN.starts_with(&format!("hod_({})_", names.join("|"))),
            "{PATTERN}"
        );
        for k in Kind::ALL {
            let n = k.name();
            assert!((3..=6).contains(&n.len()), "{n}");
            assert!(n.bytes().all(|b| b.is_ascii_lowercase()), "{n}");
            assert_eq!(k.prefix(), format!("hod_{n}_"));
            assert_eq!(kind_of(&format(k, &[1; RANDOM])), Some(k));
        }
        assert_eq!(kind_of("hreg_00"), None);
    }

    #[test]
    fn bad_tokens_say_why() {
        let k = Kind::Personal;
        let t = format(k, &[1; RANDOM]);
        let p = k.prefix().len();
        assert_eq!(check(k, &t), Ok(()));
        assert_eq!(check(k, "hpat_00"), Err(BadToken::Prefix(k)));
        assert_eq!(check(Kind::Job, &t), Err(BadToken::Prefix(Kind::Job)));
        assert_eq!(check(k, &t[..t.len() - 1]), Err(BadToken::Length(k)));
        assert_eq!(check(k, &format!("{t}0")), Err(BadToken::Length(k)));
        let dash = format!("{}-{}", k.prefix(), &t[p + 1..]);
        assert_eq!(check(k, &dash), Err(BadToken::Charset(k)));
        // One body character changed: the checksum catches it.
        let mut typo = t.clone().into_bytes();
        typo[p] = if typo[p] == b'0' { b'1' } else { b'0' };
        assert_eq!(
            check(k, &String::from_utf8(typo).unwrap()),
            Err(BadToken::Checksum(k))
        );
        // Base62 is case-sensitive.
        let upper = format!("{}{}", k.prefix(), t[p..].to_uppercase());
        assert_ne!(check(k, &upper), Ok(()));
        // A multi-byte character of the right byte length isn't base62.
        let odd = format!("{}{}é{}", k.prefix(), "0".repeat(BODY - 2), "0".repeat(SUM));
        assert_eq!(check(k, &odd), Err(BadToken::Charset(k)));
        assert_eq!(
            BadToken::Checksum(k).to_string(),
            "a personal token whose checksum doesn't match: mistyped?"
        );
        assert_eq!(
            BadToken::Prefix(k).to_string(),
            "not a personal token (they start with hod_pat_)"
        );
    }

    /// [`PATTERN`], anchored, compiled once.
    static WHOLE: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(&format!("^{PATTERN}$")).unwrap());

    proptest::proptest! {
        #[test]
        fn every_formatted_token_checks_and_matches_the_pattern(
            random in proptest::array::uniform32(proptest::prelude::any::<u8>()),
            k in proptest::sample::select(Kind::ALL.to_vec()),
        ) {
            let t = format(k, &random);
            proptest::prop_assert_eq!(check(k, &t), Ok(()));
            proptest::prop_assert!(WHOLE.is_match(&t), "{}", t);
        }

        #[test]
        fn check_never_panics(s in ".*") {
            for k in Kind::ALL {
                let _ = check(k, &s);
            }
        }
    }
}
