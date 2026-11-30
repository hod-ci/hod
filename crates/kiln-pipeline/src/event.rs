//! The event fields Kiln works out from the others: `short_sha`,
//! `is_default_branch` and `semver` (design/research/builtins.md).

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
mod tests;
