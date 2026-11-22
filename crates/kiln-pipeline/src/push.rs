//! Push grants (ADR-0014): the refs a step with `push:` may update, as
//! patterns on full ref names. `*` matches any run of characters except
//! `/`, so `refs/tags/v*` covers `refs/tags/v1.2.0` but not
//! `refs/tags/v1/x`. There is no `**`.

/// Why a pattern isn't valid, or `None` if it is.
pub fn pattern_error(p: &str) -> Option<String> {
    if !p.starts_with("refs/") {
        return Some(format!(
            "{p:?} must be a full ref name starting with refs/, such as refs/tags/v* or refs/heads/main"
        ));
    }
    if p.contains("**") {
        return Some(format!(
            "{p:?}: ** isn't supported; * matches within one path segment"
        ));
    }
    let bad = |c: char| c.is_ascii_control() || " ~^:?[\\".contains(c);
    if p.chars().any(bad)
        || p.contains("..")
        || p.contains("@{")
        || p.ends_with('/')
        || p.ends_with(".lock")
    {
        return Some(format!(
            "{p:?} isn't a valid ref pattern (see git check-ref-format)"
        ));
    }
    None
}

/// Whether `pattern` covers the full ref name `r`.
pub fn matches(pattern: &str, r: &str) -> bool {
    fn go(p: &[u8], r: &[u8]) -> bool {
        match p.split_first() {
            None => r.is_empty(),
            Some((b'*', rest)) => {
                // Match as little as possible first, never across '/'.
                let mut i = 0;
                loop {
                    if go(rest, &r[i..]) {
                        return true;
                    }
                    if i == r.len() || r[i] == b'/' {
                        return false;
                    }
                    i += 1;
                }
            }
            Some((c, rest)) => r
                .split_first()
                .is_some_and(|(rc, rr)| rc == c && go(rest, rr)),
        }
    }
    go(pattern.as_bytes(), r.as_bytes())
}

/// Whether any of `patterns` covers `r`.
pub fn allowed(patterns: &[String], r: &str) -> bool {
    patterns.iter().any(|p| matches(p, r))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patterns_match_within_a_segment() {
        assert!(matches("refs/tags/v*", "refs/tags/v1.2.0"));
        assert!(matches("refs/tags/v*", "refs/tags/v"));
        assert!(!matches("refs/tags/v*", "refs/tags/v1/x"));
        assert!(!matches("refs/tags/v*", "refs/heads/v1"));
        assert!(matches("refs/heads/main", "refs/heads/main"));
        assert!(!matches("refs/heads/main", "refs/heads/main2"));
        assert!(matches(
            "refs/heads/release-*-x",
            "refs/heads/release-1.2-x"
        ));
        assert!(matches("refs/*/main", "refs/heads/main"));
        assert!(allowed(
            &["refs/heads/a".into(), "refs/tags/*".into()],
            "refs/tags/t"
        ));
        assert!(!allowed(&[], "refs/tags/t"));
    }

    #[test]
    fn bad_patterns_are_explained() {
        assert_eq!(pattern_error("refs/tags/v*"), None);
        for bad in [
            "v*",
            "tags/v*",
            "refs/**",
            "refs/a b",
            "refs/a..b",
            "refs/x/",
            "refs/a~1",
        ] {
            assert!(pattern_error(bad).is_some(), "{bad}");
        }
    }
}
