//! Path patterns, as `cache.inputs` and `changed()` read them: `*` and `?`
//! stay within one path segment, `**` crosses segments, and a pattern naming
//! a directory (`proto`, `proto/`) matches every file under it. `.` segments
//! are dropped, so `./src` is `src` and `.` is every file.

use globset::{GlobBuilder, GlobMatcher};
use std::path::Path;

/// A compiled path pattern.
#[derive(Debug, Clone)]
pub struct Pattern {
    text: String,
    matcher: GlobMatcher,
}

impl Pattern {
    /// Compiles `text`. The error says what is wrong with it.
    pub fn new(text: &str) -> Result<Pattern, String> {
        // Paths are matched as git lists them (`src/app.ts`), never with
        // `.` segments.
        let normalized = text
            .trim_end_matches('/')
            .split('/')
            .enumerate()
            .filter(|&(i, s)| s != "." && !(i > 0 && s.is_empty()))
            .map(|(_, s)| s)
            .collect::<Vec<_>>()
            .join("/");
        let normalized = if normalized.is_empty() && !text.is_empty() {
            "**".to_string()
        } else {
            normalized
        };
        let glob = GlobBuilder::new(&normalized)
            .literal_separator(true)
            .build()
            .map_err(|e| e.kind().to_string())?;
        Ok(Pattern {
            text: text.to_string(),
            matcher: glob.compile_matcher(),
        })
    }

    /// The pattern as written.
    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// Whether `path` (relative, `/`-separated) or a directory above it
    /// matches.
    pub fn matches(&self, path: impl AsRef<Path>) -> bool {
        path.as_ref()
            .ancestors()
            .filter(|a| !a.as_os_str().is_empty())
            .any(|a| self.matcher.is_match(a))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(pattern: &str, path: &str) -> bool {
        Pattern::new(pattern).unwrap().matches(path)
    }

    #[test]
    fn matching() {
        assert!(m("buf.yaml", "buf.yaml"));
        assert!(!m("buf.yaml", "proto/buf.yaml"));
        assert!(m("proto", "proto/kiln/v1/event.proto"));
        assert!(m("proto/", "proto/kiln/v1/event.proto"));
        assert!(m("proto/**", "proto/kiln/v1/event.proto"));
        // proto/kiln matches, and covers the files under it.
        assert!(m("proto/*", "proto/kiln/v1/event.proto"));
        assert!(m("*.md", "README.md"));
        assert!(!m("*.md", "docs/README.md"));
        assert!(m("**/*.md", "docs/README.md"));
        assert!(m("**/Cargo.lock", "Cargo.lock"));
        assert!(!m("proto", "protocol.txt"));
    }

    #[test]
    fn dot_segments_are_dropped() {
        assert!(m("./src", "src/app.ts"));
        assert!(m("./src/**/*.ts", "src/lib/app.ts"));
        assert!(m("src/./lib", "src/lib/app.ts"));
        assert!(m("./Cargo.lock", "Cargo.lock"));
        assert!(m(".", "anything/at/all.txt"));
        assert!(m("./", "README.md"));
        assert!(!m("./src", "docs/src.md"));
    }

    #[test]
    fn bad_patterns() {
        assert!(Pattern::new("[a-").is_err());
        assert!(Pattern::new("{a,b").is_err());
    }
}
