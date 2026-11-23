//! The event fields Kiln works out from the others: `short_sha`,
//! `is_default_branch` and `semver` (docs/research/builtins.md).

use crate::ir;
use buffa::MessageField;

/// Fills in the derived fields of `ev` from `sha`, `branch`, `tag` and
/// `repository.default_branch`. The server and the CLI call it once the
/// rest of the event is known, before the pipeline is evaluated.
pub fn derive(ev: &mut ir::Event) {
    ev.short_sha = ev.sha.chars().take(7).collect();
    let default_branch = ev
        .repository
        .as_option()
        .map_or("", |r| r.default_branch.as_str());
    ev.is_default_branch = !ev.branch.is_empty() && ev.branch == default_branch;
    ev.semver = match semver(&ev.tag) {
        Some(v) => MessageField::some(v),
        None => MessageField::none(),
    };
}

/// Parses a tag as a semantic version: an optional prefix ending in `/` or
/// `@`, an optional `v`, then strict semver. `None` if it isn't one.
pub fn semver(tag: &str) -> Option<ir::Semver> {
    let split = tag.rfind(['/', '@']).map_or(0, |i| i + 1);
    let (prefix, rest) = tag.split_at(split);
    let version = rest.strip_prefix('v').unwrap_or(rest);
    let v = semver::Version::parse(version).ok()?;
    Some(ir::Semver {
        prefix: prefix.to_string(),
        major: i64::try_from(v.major).ok()?,
        minor: i64::try_from(v.minor).ok()?,
        patch: i64::try_from(v.patch).ok()?,
        prerelease: v.pre.to_string(),
        build: v.build.to_string(),
        version: version.to_string(),
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parts(tag: &str) -> Option<(String, i64, i64, i64, String, String, String)> {
        semver(tag).map(|v| {
            (
                v.prefix,
                v.major,
                v.minor,
                v.patch,
                v.prerelease,
                v.build,
                v.version,
            )
        })
    }

    #[test]
    fn versions() {
        let s = String::from;
        assert_eq!(
            parts("v1.2.3"),
            Some((s(""), 1, 2, 3, s(""), s(""), s("1.2.3")))
        );
        assert_eq!(
            parts("1.2.3-rc.1+build.5"),
            Some((
                s(""),
                1,
                2,
                3,
                s("rc.1"),
                s("build.5"),
                s("1.2.3-rc.1+build.5")
            ))
        );
        assert_eq!(
            parts("api/v1.2.3"),
            Some((s("api/"), 1, 2, 3, s(""), s(""), s("1.2.3")))
        );
        assert_eq!(
            parts("tools/cli/v0.4.0"),
            Some((s("tools/cli/"), 0, 4, 0, s(""), s(""), s("0.4.0")))
        );
        assert_eq!(
            parts("@scope/pkg@1.2.3"),
            Some((s("@scope/pkg@"), 1, 2, 3, s(""), s(""), s("1.2.3")))
        );
        assert_eq!(
            parts("pkg@2.0.0-beta"),
            Some((s("pkg@"), 2, 0, 0, s("beta"), s(""), s("2.0.0-beta")))
        );
    }

    #[test]
    fn not_versions() {
        for tag in [
            "",
            "v1",
            "v1.2",
            "01.2.3",
            "1.02.3",
            "vfoo",
            "release-42",
            "v1.2.3.4",
            "V1.2.3",
            "vv1.2.3",
            "api/",
            "1.2.3-",
            "1.2.3-01",
        ] {
            assert_eq!(semver(tag), None, "{tag:?}");
        }
    }

    fn event(branch: &str, tag: &str, default_branch: &str) -> ir::Event {
        let mut ev = ir::Event {
            sha: "0123456789abcdef0123456789abcdef01234567".into(),
            branch: branch.into(),
            tag: tag.into(),
            repository: MessageField::some(ir::Repository {
                default_branch: default_branch.into(),
                ..Default::default()
            }),
            ..Default::default()
        };
        derive(&mut ev);
        ev
    }

    #[test]
    fn derived_fields() {
        let ev = event("main", "", "main");
        assert_eq!(ev.short_sha, "0123456");
        assert!(ev.is_default_branch);
        assert!(!ev.semver.is_set());

        assert!(!event("feature", "", "main").is_default_branch);
        assert!(!event("", "", "").is_default_branch);

        let ev = event("", "v1.0.0", "main");
        assert!(!ev.is_default_branch);
        assert_eq!(ev.semver.as_option().map(|v| v.major), Some(1));
    }

    #[test]
    fn derive_clears_stale_semver() {
        let mut ev = event("", "v1.0.0", "main");
        ev.tag = "nightly".into();
        derive(&mut ev);
        assert!(!ev.semver.is_set());
    }
}
