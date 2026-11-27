//! What a published `uses:` names: `kiln/setup-go@v1` or
//! `ghcr.io/acme/deploy@v3.1` (docs/design/components.md, "Decided for C2").
//!
//! Only `kiln/` is built in. Org policy can add prefixes (`acme/` →
//! `registry.acme.com/ci/`); anything else needs its registry host, so a bare
//! `a/b@v1` never goes to a default registry, Docker Hub's typosquatting
//! pattern.

use std::collections::BTreeMap;
use std::fmt;

use crate::version::Range;

/// The repository `kiln/` maps to: the first-party components. Overridden for
/// development and tests with [`Prefixes::with_kiln`].
pub const KILN_PREFIX: &str = "ghcr.io/itayporezky/kiln/components/";

/// Short names for repositories: `kiln/` and the ones org policy adds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prefixes {
    map: BTreeMap<String, String>,
}

impl Default for Prefixes {
    fn default() -> Self {
        Prefixes::with_kiln(KILN_PREFIX)
    }
}

impl Prefixes {
    /// Only `kiln/`, mapped to `repository` (ending in `/`).
    pub fn with_kiln(repository: &str) -> Prefixes {
        let mut map = BTreeMap::new();
        map.insert("kiln/".to_owned(), with_slash(repository));
        Prefixes { map }
    }

    /// Adds a prefix such as `acme/` → `registry.acme.com/ci/`. A prefix
    /// ends in `/` and has no host in it; `kiln/` can't be replaced.
    pub fn add(&mut self, prefix: &str, repository: &str) -> Result<(), RefError> {
        let bad = |reason| RefError {
            written: prefix.to_owned(),
            reason,
        };
        if !prefix.ends_with('/') || prefix.len() < 2 {
            return Err(bad(Reason::PrefixShape));
        }
        if has_host(prefix) {
            return Err(bad(Reason::PrefixHost));
        }
        if prefix == "kiln/" {
            return Err(bad(Reason::PrefixKiln));
        }
        if !has_host(repository) {
            return Err(bad(Reason::PrefixTarget));
        }
        self.map.insert(prefix.to_owned(), with_slash(repository));
        Ok(())
    }

    /// The longest prefix `name` starts with, and its repository.
    fn find(&self, name: &str) -> Option<(&str, &str)> {
        self.map
            .iter()
            .filter(|(p, _)| name.starts_with(p.as_str()))
            .max_by_key(|(p, _)| p.len())
            .map(|(p, r)| (p.as_str(), r.as_str()))
    }

    /// The repository a component name without a version names
    /// (`kiln/deploy`, `acme/x`, `ghcr.io/acme/x`), or `None`.
    pub fn repository(&self, name: &str) -> Option<String> {
        match self.find(name) {
            Some((prefix, to)) => Some(format!("{to}{}", &name[prefix.len()..])),
            None if has_host(name) => Some(name.to_owned()),
            None => None,
        }
    }

    /// Whether `repository` is under the `kiln/` prefix: first-party.
    pub fn is_kiln(&self, repository: &str) -> bool {
        self.map
            .get("kiln/")
            .is_some_and(|r| repository.starts_with(r.as_str()))
    }
}

fn with_slash(s: &str) -> String {
    if s.ends_with('/') {
        s.to_owned()
    } else {
        format!("{s}/")
    }
}

/// Whether the first path segment is a registry host: it has a `.` or a
/// port, or is `localhost` (Docker's rule).
fn has_host(name: &str) -> bool {
    let first = name.split('/').next().unwrap_or_default();
    first.contains('.') || first.contains(':') || first == "localhost"
}

/// A published component reference, parsed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ref {
    /// As written in `uses:`, the key in `kiln.lock`.
    pub written: String,
    /// Registry host and path: `ghcr.io/acme/deploy`.
    pub repository: String,
    /// The versions it accepts.
    pub range: Range,
}

impl Ref {
    /// Parses `name@version`. `name` is a prefix's short name or a full
    /// repository with its host.
    pub fn parse(written: &str, prefixes: &Prefixes) -> Result<Ref, RefError> {
        let bad = |reason| RefError {
            written: written.to_owned(),
            reason,
        };
        let (name, version) = written.rsplit_once('@').ok_or(bad(Reason::NoVersion))?;
        let range = Range::parse(version).ok_or(bad(Reason::Version))?;
        let repository = match prefixes.find(name) {
            Some((prefix, to)) => format!("{to}{}", &name[prefix.len()..]),
            None if has_host(name) => name.to_owned(),
            None => return Err(bad(Reason::NoHost)),
        };
        if !valid_repository(&repository) {
            return Err(bad(Reason::Name));
        }
        Ok(Ref {
            written: written.to_owned(),
            repository,
            range,
        })
    }
}

/// Splits `host/path` into the registry and the repository path.
pub fn split(repository: &str) -> (&str, &str) {
    repository.split_once('/').unwrap_or((repository, ""))
}

/// The distribution spec's repository name, after the host: lowercase
/// path components of `[a-z0-9]` joined by `.`, `_`, `__` or `-`.
fn valid_repository(repository: &str) -> bool {
    let (host, path) = split(repository);
    if host.is_empty() || path.is_empty() {
        return false;
    }
    path.split('/').all(|part| {
        !part.is_empty()
            && part
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b))
            && part.as_bytes()[0].is_ascii_alphanumeric()
            && part.as_bytes()[part.len() - 1].is_ascii_alphanumeric()
    })
}

/// A reference or prefix that can't be used.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{written:?}: {reason}")]
pub struct RefError {
    /// The reference or prefix as written.
    pub written: String,
    /// What is wrong with it.
    pub reason: Reason,
}

/// Why a reference was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Reason {
    /// See its message.
    NoVersion,
    /// See its message.
    Version,
    /// See its message.
    NoHost,
    /// See its message.
    Name,
    /// See its message.
    PrefixShape,
    /// See its message.
    PrefixHost,
    /// See its message.
    PrefixKiln,
    /// See its message.
    PrefixTarget,
}

impl fmt::Display for Reason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Reason::NoVersion => "a published component needs a version, such as kiln/setup-go@v1",
            Reason::Version => "the version is a semver version or the start of one: v1, v1.4 or v1.4.2",
            Reason::NoHost => "only kiln/ and the prefixes in the org's policy are short names; name other components with their registry host, such as ghcr.io/acme/deploy@v1",
            Reason::Name => "a repository name is lowercase letters, digits and . _ - between slashes",
            Reason::PrefixShape => "a prefix ends with / (acme/)",
            Reason::PrefixHost => "a prefix is a short name, not a registry host",
            Reason::PrefixKiln => "kiln/ is built in",
            Reason::PrefixTarget => "a prefix maps to a repository with its registry host",
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prefixes() -> Prefixes {
        let mut p = Prefixes::with_kiln("ghcr.io/kiln/c");
        p.add("acme/", "registry.acme.com/ci").unwrap();
        p
    }

    #[test]
    fn short_names_map_through_prefixes() {
        let r = Ref::parse("kiln/setup-go@v1", &prefixes()).unwrap();
        assert_eq!(r.repository, "ghcr.io/kiln/c/setup-go");
        let r = Ref::parse("acme/tools/deploy@1.2", &prefixes()).unwrap();
        assert_eq!(r.repository, "registry.acme.com/ci/tools/deploy");
        assert!(prefixes().is_kiln("ghcr.io/kiln/c/setup-go"));
        assert!(!prefixes().is_kiln("registry.acme.com/ci/tools/deploy"));
    }

    #[test]
    fn full_references_need_a_host() {
        for ok in ["ghcr.io/x/y@v3", "localhost:5000/x@1.0.0", "localhost/x@v1"] {
            Ref::parse(ok, &prefixes()).unwrap();
        }
        let e = Ref::parse("someone/deploy@v1", &prefixes()).unwrap_err();
        assert_eq!(e.reason, Reason::NoHost);
        assert_eq!(
            Ref::parse("ghcr.io/x", &prefixes()).unwrap_err().reason,
            Reason::NoVersion
        );
        assert_eq!(
            Ref::parse("ghcr.io/x@latest", &prefixes())
                .unwrap_err()
                .reason,
            Reason::Version
        );
        assert_eq!(
            Ref::parse("ghcr.io/X/y@v1", &prefixes())
                .unwrap_err()
                .reason,
            Reason::Name
        );
        assert_eq!(
            Ref::parse("ghcr.io/x//y@v1", &prefixes())
                .unwrap_err()
                .reason,
            Reason::Name
        );
    }

    #[test]
    fn prefixes_are_short_names() {
        let mut p = Prefixes::default();
        assert_eq!(
            p.add("acme", "r.io/x").unwrap_err().reason,
            Reason::PrefixShape
        );
        assert_eq!(
            p.add("r.io/", "r.io/x").unwrap_err().reason,
            Reason::PrefixHost
        );
        assert_eq!(
            p.add("kiln/", "r.io/x").unwrap_err().reason,
            Reason::PrefixKiln
        );
        assert_eq!(
            p.add("acme/", "acme/x").unwrap_err().reason,
            Reason::PrefixTarget
        );
    }

    #[test]
    fn the_longest_prefix_wins() {
        let mut p = prefixes();
        p.add("acme/special/", "other.io/s").unwrap();
        let r = Ref::parse("acme/special/x@v1", &p).unwrap();
        assert_eq!(r.repository, "other.io/s/x");
    }
}
