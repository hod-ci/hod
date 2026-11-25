//! Masking secret values in a job's output (docs/design/secrets.md,
//! section 3).
//!
//! Output arrives line by line, so a value is matched line by line too:
//! each line of a multi-line value is masked wherever it appears. Lines
//! of a multi-line value are trimmed, and short ones such as `{` are left
//! out: they would hide ordinary output and refuse ordinary outputs.
//! Encodings and values split across chunks are later work (phase S2).

use std::borrow::Cow;

/// What a value is replaced with.
pub const MASK: &str = "***";

/// The shortest line of a multi-line value that is masked on its own.
const MIN_LINE: usize = 4;

/// Replaces secret values in lines of output. Its `Debug` shows no value.
#[derive(Clone, Default)]
pub struct Masker {
    /// What to find: each value's lines that aren't blank, longest first.
    needles: Vec<String>,
}

impl std::fmt::Debug for Masker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Masker")
            .field("needles", &self.needles.len())
            .finish()
    }
}

impl Masker {
    /// A masker for `values`.
    pub fn new<'a>(values: impl IntoIterator<Item = &'a str>) -> Masker {
        let mut needles: Vec<String> = Vec::new();
        for value in values {
            let lines: Vec<&str> = value
                .split('\n')
                .map(|l| l.strip_suffix('\r').unwrap_or(l))
                .filter(|l| !l.trim().is_empty())
                .collect();
            let multi = lines.len() > 1;
            for line in lines {
                let line = if multi { line.trim() } else { line };
                if multi && line.len() < MIN_LINE {
                    continue;
                }
                if !needles.iter().any(|n| n == line) {
                    needles.push(line.to_string());
                }
            }
        }
        needles.sort_by_key(|n| std::cmp::Reverse(n.len()));
        Masker { needles }
    }

    /// Whether it masks nothing.
    pub fn is_empty(&self) -> bool {
        self.needles.is_empty()
    }

    /// Whether `text` contains any of the values, or a line of one.
    pub fn contains(&self, text: &str) -> bool {
        self.needles.iter().any(|n| text.contains(n.as_str()))
    }

    /// `line` with every value in it, overlapping ones too, replaced by
    /// [`MASK`].
    pub fn mask<'a>(&self, line: &'a str) -> Cow<'a, str> {
        let mut spans: Vec<(usize, usize)> = Vec::new();
        for n in &self.needles {
            let mut from = 0;
            while let Some(at) = line[from..].find(n.as_str()) {
                let start = from + at;
                spans.push((start, start + n.len()));
                // The next match may overlap this one: "aa" twice in "aaa".
                from = start + line[start..].chars().next().map_or(1, char::len_utf8);
            }
        }
        if spans.is_empty() {
            return Cow::Borrowed(line);
        }
        spans.sort_unstable();
        // Overlapping and touching spans become one.
        let mut merged: Vec<(usize, usize)> = Vec::new();
        for (start, end) in spans {
            match merged.last_mut() {
                Some(last) if start <= last.1 => last.1 = last.1.max(end),
                _ => merged.push((start, end)),
            }
        }
        let mut out = String::with_capacity(line.len());
        let mut done = 0;
        for (start, end) in merged {
            out.push_str(&line[done..start]);
            out.push_str(MASK);
            done = end;
        }
        out.push_str(&line[done..]);
        Cow::Owned(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_every_occurrence() {
        let m = Masker::new(["s3cret-token"]);
        assert_eq!(m.mask("a s3cret-token b s3cret-token"), "a *** b ***");
        assert_eq!(m.mask("s3cret-token"), "***");
        assert!(matches!(m.mask("nothing here"), Cow::Borrowed(_)));
    }

    #[test]
    fn masks_each_line_of_a_multi_line_value() {
        let m = Masker::new(["-----BEGIN KEY-----\nAAAABBBB\r\n\n-----END KEY-----\n"]);
        assert_eq!(m.mask("key: AAAABBBB"), "key: ***");
        assert_eq!(m.mask("-----END KEY-----"), "***");
        // Blank lines of a value are never masked.
        assert_eq!(m.mask(""), "");
        assert!(m.contains("x AAAABBBB y"));
        assert!(!m.contains("AAAA"));
    }

    #[test]
    fn short_lines_of_a_multi_line_value_are_left_out() {
        let m = Masker::new(["{\n  \"key\": \"s3cret-token\"\n}\n"]);
        assert_eq!(m.mask("{ ok }"), "{ ok }");
        assert!(!m.contains("}"));
        assert_eq!(m.mask("    \"key\": \"s3cret-token\""), "    ***");
        assert!(!format!("{m:?}").contains("s3cret"));
    }

    #[test]
    fn overlapping_values_are_masked_together() {
        let m = Masker::new(["abcdef", "defgh"]);
        assert_eq!(m.mask("xabcdefghx"), "x***x");
        let m = Masker::new(["aa"]);
        assert_eq!(m.mask("aaab"), "***b");
    }

    #[test]
    fn nothing_to_mask() {
        let m = Masker::new([" ", ""]);
        assert!(m.is_empty());
        assert_eq!(m.mask("  "), "  ");
    }
}
