//! `kiln.lock`, at the repository root: the published components a
//! pipeline uses, each pinned to the digest it resolved to
//! (docs/design/components.md, section 8). Written by
//! `kiln components update`; the compiler refuses a published `uses:` that
//! isn't in it. Local components need no entry: the commit pins them.
//!
//! The format is plain YAML, keys sorted, so a diff shows what changed and a
//! bot (Renovate) can update it:
//!
//! ```yaml
//! # kiln.lock: written by `kiln components update`
//! version: 1
//! components:
//!   kiln/setup-go@v1:
//!     version: 1.4.2
//!     repository: ghcr.io/…/setup-go
//!     digest: sha256:…
//!     signer: key:kiln
//!     signed_at: 2026-11-28T10:00:00Z
//! ```

use std::collections::BTreeMap;

use crate::diag::Pos;
use crate::yaml::{self, Kind, Node};

/// The lock's file name, at the repository root.
pub const FILE: &str = "kiln.lock";

/// What `kiln.lock` holds.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Lock {
    /// By the reference as `uses:` writes it.
    pub components: BTreeMap<String, Entry>,
}

/// One locked component.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Entry {
    /// The exact version it resolved to.
    pub version: String,
    /// Registry host and path.
    pub repository: String,
    /// The manifest digest.
    pub digest: String,
    /// Who signed it, as verified: `key:<name>`, `keyless:<issuer>:<identity>`
    /// or `unsigned`.
    pub signer: String,
    /// When it was signed, from the signature (RFC 3339), if it proved a time.
    pub signed_at: Option<String>,
    /// Why the cooldown was skipped (`update --now --reason`).
    pub reason: Option<String>,
}

/// A `kiln.lock` that can't be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockError {
    /// Where.
    pub pos: Pos,
    /// What's wrong.
    pub message: String,
}

impl std::fmt::Display for LockError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{FILE}:{}:{}: {}",
            self.pos.line, self.pos.column, self.message
        )
    }
}

impl std::error::Error for LockError {}

const ENTRY_KEYS: &[&str] = &[
    "version",
    "repository",
    "digest",
    "signer",
    "signed_at",
    "reason",
];

impl Lock {
    /// Reads `kiln.lock`.
    pub fn parse(src: &str) -> Result<Lock, LockError> {
        let root = yaml::parse(src).map_err(|e| LockError {
            pos: e.pos,
            message: format!("invalid YAML: {}", e.message),
        })?;
        let err = |pos: Pos, m: String| LockError { pos, message: m };
        let Kind::Map(top) = &root.kind else {
            return Err(err(
                root.pos,
                "expected a mapping with version: 1 and components:".into(),
            ));
        };
        let mut lock = Lock::default();
        let mut version = None;
        for (k, v) in top {
            match scalar(k).as_deref() {
                Some("version") => version = scalar(v),
                Some("components") => match &v.kind {
                    Kind::Map(entries) => {
                        for (name, e) in entries {
                            let Some(name) = scalar(name) else {
                                return Err(err(
                                    e.pos,
                                    "a component's key is its reference".into(),
                                ));
                            };
                            let entry = Entry::from_node(e, &name)?;
                            lock.components.insert(name, entry);
                        }
                    }
                    Kind::Scalar(_) if v.is_null() => {}
                    _ => return Err(err(v.pos, "components: is a mapping of references".into())),
                },
                Some(other) => return Err(err(k.pos, format!("unknown key {other:?}"))),
                None => return Err(err(k.pos, "keys are strings".into())),
            }
        }
        match version.as_deref() {
            Some("1") => Ok(lock),
            Some(v) => Err(err(
                root.pos,
                format!("version {v} isn't supported; this Kiln reads version 1"),
            )),
            None => Err(err(root.pos, "missing version: 1".into())),
        }
    }

    /// Writes the lock, keys sorted.
    pub fn to_yaml(&self) -> String {
        let mut out = String::from(
            "# kiln.lock: written by `kiln components update`; don't edit by hand\nversion: 1\n",
        );
        if self.components.is_empty() {
            out.push_str("components: {}\n");
            return out;
        }
        out.push_str("components:\n");
        for (name, e) in &self.components {
            out.push_str(&format!("  {}:\n", quote(name)));
            let mut field = |k: &str, v: &str| out.push_str(&format!("    {k}: {}\n", quote(v)));
            field("version", &e.version);
            field("repository", &e.repository);
            field("digest", &e.digest);
            field("signer", &e.signer);
            if let Some(t) = &e.signed_at {
                field("signed_at", t);
            }
            if let Some(r) = &e.reason {
                field("reason", r);
            }
        }
        out
    }
}

impl Entry {
    fn from_node(n: &Node, name: &str) -> Result<Entry, LockError> {
        let err = |pos: Pos, m: String| LockError {
            pos,
            message: format!("{name}: {m}"),
        };
        let Kind::Map(fields) = &n.kind else {
            return Err(err(n.pos, "expected a mapping".into()));
        };
        let mut e = Entry::default();
        for (k, v) in fields {
            let key = scalar(k).unwrap_or_default();
            let value = scalar(v).ok_or_else(|| err(v.pos, format!("{key}: expected a string")))?;
            match key.as_str() {
                "version" => e.version = value,
                "repository" => e.repository = value,
                "digest" => e.digest = value,
                "signer" => e.signer = value,
                "signed_at" => e.signed_at = Some(value),
                "reason" => e.reason = Some(value),
                other => {
                    return Err(err(
                        k.pos,
                        format!(
                            "unknown key {other:?}; an entry has {}",
                            ENTRY_KEYS.join(", ")
                        ),
                    ));
                }
            }
        }
        for (k, v) in [
            ("version", &e.version),
            ("repository", &e.repository),
            ("digest", &e.digest),
            ("signer", &e.signer),
        ] {
            if v.is_empty() {
                return Err(err(n.pos, format!("missing {k}")));
            }
        }
        if !valid_digest(&e.digest) {
            return Err(err(
                n.pos,
                format!("digest {:?} isn't sha256:<64 hex digits>", e.digest),
            ));
        }
        Ok(e)
    }
}

/// `sha256:` and 64 lowercase hex digits.
pub fn valid_digest(d: &str) -> bool {
    d.strip_prefix("sha256:").is_some_and(|h| {
        h.len() == 64
            && h.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

fn scalar(n: &Node) -> Option<String> {
    match &n.kind {
        Kind::Scalar(s) if !n.is_null() => Some(s.value.clone()),
        _ => None,
    }
}

/// A YAML double-quoted string, which JSON's escaping is valid for.
fn quote(s: &str) -> String {
    serde_json::Value::String(s.to_owned()).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry() -> Entry {
        Entry {
            version: "1.4.2".into(),
            repository: "ghcr.io/kiln/c/setup-go".into(),
            digest: format!("sha256:{}", "a".repeat(64)),
            signer: "key:kiln".into(),
            signed_at: Some("2026-11-28T10:00:00Z".into()),
            reason: None,
        }
    }

    #[test]
    fn round_trips() {
        let mut lock = Lock::default();
        lock.components.insert("kiln/setup-go@v1".into(), entry());
        let mut other = entry();
        other.signed_at = None;
        other.reason = Some("CVE fix: \"now\"".into());
        lock.components.insert("ghcr.io/acme/x@v2".into(), other);
        let text = lock.to_yaml();
        assert_eq!(Lock::parse(&text).unwrap(), lock);
        // Sorted, so the same lock is the same text.
        assert!(text.find("ghcr.io/acme/x@v2").unwrap() < text.find("kiln/setup-go@v1").unwrap());
        assert_eq!(
            Lock::parse(&Lock::default().to_yaml()).unwrap(),
            Lock::default()
        );
    }

    #[test]
    fn refuses_what_it_cant_use() {
        for (src, want) in [
            ("version: 2\ncomponents: {}\n", "version 2"),
            ("components: {}\n", "missing version"),
            ("version: 1\nother: x\n", "unknown key"),
            (
                "version: 1\ncomponents:\n  a@v1:\n    version: 1.0.0\n",
                "missing repository",
            ),
            (
                "version: 1\ncomponents:\n  a@v1:\n    version: 1.0.0\n    repository: r.io/a\n    digest: sha256:00\n    signer: unsigned\n",
                "isn't sha256",
            ),
            (
                "version: 1\ncomponents:\n  a@v1: {color: red}\n",
                "unknown key \"color\"",
            ),
        ] {
            let e = Lock::parse(src).unwrap_err();
            assert!(e.message.contains(want), "{src}: {e}");
        }
    }
}
