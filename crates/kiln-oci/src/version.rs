//! Versions in `uses:`: `@v1`, `@v1.4` and `@v1.4.2` (the `v` optional), as
//! GitLab's catalog resolves them: the highest exact semver tag in range.
//! Pre-releases only when written in full. Tags that aren't exact semver
//! (`latest`, a floating `v1`) are ignored, so moving them changes nothing.

use std::fmt;

use semver::Version;

/// The versions a reference accepts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Range {
    /// `v1`: any 1.x.y.
    Major(u64),
    /// `v1.4`: any 1.4.y.
    Minor(u64, u64),
    /// `v1.4.2` or `v1.5.0-rc.1`: that one.
    Exact(Version),
}

impl Range {
    /// Parses what follows `@`, or `None`.
    pub fn parse(s: &str) -> Option<Range> {
        let s = s.strip_prefix('v').unwrap_or(s);
        let number = |p: &str| -> Option<u64> {
            // semver's rule: no leading zeros, no sign.
            if p.is_empty()
                || (p.len() > 1 && p.starts_with('0'))
                || !p.bytes().all(|b| b.is_ascii_digit())
            {
                return None;
            }
            p.parse().ok()
        };
        let parts: Vec<&str> = s.splitn(3, '.').collect();
        match parts.as_slice() {
            [major] => Some(Range::Major(number(major)?)),
            [major, minor] => Some(Range::Minor(number(major)?, number(minor)?)),
            _ => {
                let v = Version::parse(s).ok()?;
                v.build.is_empty().then_some(Range::Exact(v))
            }
        }
    }

    /// Whether `v` is in range.
    pub fn matches(&self, v: &Version) -> bool {
        match self {
            Range::Exact(want) => v == want,
            _ if !v.pre.is_empty() => false,
            Range::Major(major) => v.major == *major,
            Range::Minor(major, minor) => v.major == *major && v.minor == *minor,
        }
    }

    /// The versions in range among `tags`, highest first, with their tags.
    pub fn candidates<'a>(
        &self,
        tags: impl IntoIterator<Item = &'a str>,
    ) -> Vec<(Version, &'a str)> {
        let mut found: Vec<(Version, &str)> = tags
            .into_iter()
            .filter_map(|t| Some((tag_version(t)?, t)))
            .filter(|(v, _)| self.matches(v))
            .collect();
        // Both `1.2.0` and `v1.2.0` may exist: highest first, then `v1.2.0`
        // before `1.2.0` so the pick doesn't depend on listing order.
        found.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(a.1)));
        found.dedup_by(|a, b| a.0 == b.0);
        found
    }
}

/// The exact version a tag names, or `None` (`latest`, `v1`, build metadata).
pub fn tag_version(tag: &str) -> Option<Version> {
    let v = Version::parse(tag.strip_prefix('v').unwrap_or(tag)).ok()?;
    v.build.is_empty().then_some(v)
}

impl fmt::Display for Range {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Range::Major(m) => write!(f, "v{m}"),
            Range::Minor(m, n) => write!(f, "v{m}.{n}"),
            Range::Exact(v) => write!(f, "v{v}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pick(range: &str, tags: &[&str]) -> Option<String> {
        Range::parse(range)?
            .candidates(tags.iter().copied())
            .first()
            .map(|(v, _)| v.to_string())
    }

    #[test]
    fn parses_partial_versions() {
        assert_eq!(Range::parse("v1"), Some(Range::Major(1)));
        assert_eq!(Range::parse("1.4"), Some(Range::Minor(1, 4)));
        assert!(matches!(Range::parse("v1.4.2"), Some(Range::Exact(_))));
        assert!(matches!(Range::parse("1.5.0-rc.1"), Some(Range::Exact(_))));
        for bad in ["", "v", "latest", "01", "1.04", "+1", "1.2.3+build", "1.x"] {
            assert_eq!(Range::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn picks_the_highest_in_range() {
        let tags = [
            "1.0.0",
            "v1.2.0",
            "1.10.1",
            "2.0.0",
            "latest",
            "v1",
            "1.11.0-rc.1",
            "junk",
        ];
        assert_eq!(pick("v1", &tags).as_deref(), Some("1.10.1"));
        assert_eq!(pick("v1.2", &tags).as_deref(), Some("1.2.0"));
        assert_eq!(pick("v2", &tags).as_deref(), Some("2.0.0"));
        assert_eq!(pick("v3", &tags), None);
    }

    #[test]
    fn prereleases_only_when_exact() {
        let tags = ["1.0.0", "1.1.0-rc.1"];
        assert_eq!(pick("v1", &tags).as_deref(), Some("1.0.0"));
        assert_eq!(pick("v1.1", &tags), None);
        assert_eq!(pick("v1.1.0-rc.1", &tags).as_deref(), Some("1.1.0-rc.1"));
    }

    #[test]
    fn both_spellings_pick_the_v_tag() {
        let c = Range::Major(1).candidates(["1.2.0", "v1.2.0"]);
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].1, "v1.2.0");
    }
}
