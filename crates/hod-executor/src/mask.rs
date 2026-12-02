//! Masking secret values in a job's output (design/secrets.md,
//! section 3).
//!
//! A [`Masker`] searches for each value and the forms it's often printed
//! in: base64 (also inside a longer base64 string, such as Docker's
//! `auth`), URL-encoded and JSON-escaped. Each line of a multi-line value
//! is searched for on its own too, trimmed; short ones such as `{` are left
//! out, as they would hide ordinary output.
//!
//! Executors mask a process's output as bytes, before it is split into
//! lines ([`MaskStream`]); the engine masks every line it reports once more
//! ([`Masker::mask`]), for Hod's own messages. Masking twice changes
//! nothing: the mask contains no value.
//!
//! Values can be added while the job runs ([`Masker::add`]): OIDC tokens
//! are signed per step and refreshed. Every clone of a masker shares its
//! values, so an added value is masked everywhere from then on, streams
//! already running included. A value is added before any process can read
//! it, so none has printed part of it yet.

use std::borrow::Cow;
use std::sync::{Arc, RwLock};

use aho_corasick::AhoCorasick;
use base64::Engine;
use base64::engine::general_purpose::{STANDARD_NO_PAD, URL_SAFE_NO_PAD};

/// What a value is replaced with.
pub const MASK: &str = "***";

/// The shortest secret value Hod accepts, in bytes, not counting
/// whitespace around it: a shorter one can't be masked without hiding
/// ordinary output. GitLab refuses shorter values too.
pub const MIN_VALUE: usize = 8;

/// Why `value` can't be a secret, if it can't: it would show in the logs.
/// Under [`MIN_VALUE`] bytes, whitespace around it not counted, or a
/// multi-line value none of whose lines is masked on its own.
pub fn unmaskable(value: &str) -> Option<String> {
    let len = value.trim().len();
    if len == 0 {
        return Some("it is empty".into());
    }
    if len < MIN_VALUE {
        return Some(format!(
            "it is {len} bytes; values under {MIN_VALUE} can't be masked without hiding ordinary output"
        ));
    }
    let lines: Vec<&str> = value
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if lines.len() > 1 && lines.iter().all(|l| l.len() < MIN_LINE) {
        return Some(format!(
            "none of its lines is {MIN_LINE} bytes or more, so none of them would be masked"
        ));
    }
    None
}

/// The shortest line of a multi-line value that is masked on its own.
const MIN_LINE: usize = 4;

/// The shortest encoded form of a value that is masked: a shorter one
/// would hide ordinary output.
const MIN_ENCODED: usize = MIN_VALUE;

/// Replaces secret values in a job's output. Cloning it is cheap, clones
/// share their values ([`Masker::add`]), and its `Debug` shows no value.
#[derive(Clone, Default)]
pub struct Masker(Arc<RwLock<Shared>>);

#[derive(Default)]
struct Shared {
    /// The values given, to build the needles again when one is added.
    values: Vec<String>,
    needles: Option<Arc<Needles>>,
}

struct Needles {
    count: usize,
    /// The longest needle's length in bytes.
    longest: usize,
    search: AhoCorasick,
}

impl std::fmt::Debug for Masker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Masker")
            .field("needles", &self.needles().map_or(0, |n| n.count))
            .finish()
    }
}

impl Masker {
    /// A masker for `values`.
    pub fn new<'a>(values: impl IntoIterator<Item = &'a str>) -> Masker {
        let values: Vec<String> = values.into_iter().map(str::to_string).collect();
        let needles = build(&values);
        Masker(Arc::new(RwLock::new(Shared { values, needles })))
    }

    /// Masks `value` from now on, in this masker and every clone of it.
    pub fn add(&self, value: &str) {
        let mut shared = self.0.write().unwrap_or_else(|e| e.into_inner());
        if shared.values.iter().any(|v| v == value) {
            return;
        }
        shared.values.push(value.to_string());
        shared.needles = build(&shared.values);
    }

    fn needles(&self) -> Option<Arc<Needles>> {
        self.0
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .needles
            .clone()
    }

    /// Whether it masks nothing.
    pub fn is_empty(&self) -> bool {
        self.needles().is_none()
    }

    /// Whether `text` contains any of the values, a line of one, or an
    /// encoded form.
    pub fn contains(&self, text: &str) -> bool {
        self.needles().is_some_and(|n| n.search.is_match(text))
    }

    /// `text` with every value in it, overlapping ones too, replaced by
    /// [`MASK`].
    pub fn mask<'a>(&self, text: &'a str) -> Cow<'a, str> {
        let Some(n) = self.needles() else {
            return Cow::Borrowed(text);
        };
        let spans = n.spans(text.as_bytes());
        if spans.is_empty() {
            return Cow::Borrowed(text);
        }
        let mut out = Vec::with_capacity(text.len());
        replace(text.as_bytes(), &spans, &mut out);
        // Needles are whole UTF-8 strings, so matches start and end on
        // character boundaries and the result is UTF-8 too.
        Cow::Owned(
            String::from_utf8(out)
                .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned()),
        )
    }

    /// A stream masker, for one stream of a process's output.
    pub fn stream(&self) -> MaskStream {
        MaskStream {
            masker: self.clone(),
            held: Vec::new(),
        }
    }
}

/// The needles for `values`: each value, its lines, and its encoded forms.
fn build(values: &[String]) -> Option<Arc<Needles>> {
    let mut needles: Vec<String> = Vec::new();
    let mut add = |n: String| {
        if !n.is_empty() && !needles.contains(&n) {
            needles.push(n);
        }
    };
    for value in values.iter().map(String::as_str) {
        if value.trim().is_empty() {
            continue;
        }
        let lines: Vec<&str> = value
            .split('\n')
            .map(|l| l.strip_suffix('\r').unwrap_or(l))
            .filter(|l| !l.trim().is_empty())
            .collect();
        if let [line] = lines.as_slice() {
            add(line.to_string());
        } else {
            for line in lines {
                let line = line.trim();
                if line.len() >= MIN_LINE {
                    add(line.to_string());
                }
            }
        }
        // A value read from a file often ends in a newline that a tool
        // printing it drops, or has whitespace around it: its encoded
        // forms are searched for without it too.
        let trimmed = value.trim();
        if trimmed != value && trimmed.len() >= MIN_VALUE && !trimmed.contains('\n') {
            add(trimmed.to_string());
        }
        let mut forms = vec![value];
        for form in [value.trim_end_matches(['\n', '\r']), trimmed] {
            if !forms.contains(&form) {
                forms.push(form);
            }
        }
        for form in forms {
            for encoded in encodings(form) {
                if encoded.len() >= MIN_ENCODED && encoded != form {
                    add(encoded);
                }
            }
        }
    }
    if needles.is_empty() {
        return None;
    }
    let longest = needles.iter().map(String::len).max().unwrap_or(0);
    // Standard semantics: the only kind that reports overlapping
    // matches, which `spans` merges.
    let search = AhoCorasick::new(&needles).expect("needles are short strings");
    Some(Arc::new(Needles {
        count: needles.len(),
        longest,
        search,
    }))
}

impl Needles {
    /// Where the needles are in `text`, overlapping and touching matches
    /// merged, in order.
    fn spans(&self, text: &[u8]) -> Vec<(usize, usize)> {
        let mut spans: Vec<(usize, usize)> = self
            .search
            .find_overlapping_iter(text)
            .map(|m| (m.start(), m.end()))
            .collect();
        spans.sort_unstable();
        let mut merged: Vec<(usize, usize)> = Vec::new();
        for (start, end) in spans {
            match merged.last_mut() {
                Some(last) if start <= last.1 => last.1 = last.1.max(end),
                _ => merged.push((start, end)),
            }
        }
        merged
    }
}

/// Appends `text` to `out` with each span replaced by [`MASK`].
fn replace(text: &[u8], spans: &[(usize, usize)], out: &mut Vec<u8>) {
    let mut done = 0;
    for &(start, end) in spans {
        out.extend_from_slice(&text[done..start]);
        out.extend_from_slice(MASK.as_bytes());
        done = end;
    }
    out.extend_from_slice(&text[done..]);
}

/// Masks one stream of output as it arrives in pieces of any size. It holds
/// back only bytes that could still be the start of a value, and never a
/// complete line: no value's needle contains a newline. Whatever the pieces,
/// the output is what [`Masker::mask`] makes of the whole stream.
#[derive(Default)]
pub struct MaskStream {
    masker: Masker,
    held: Vec<u8>,
}

impl MaskStream {
    /// Masks `bytes` after what was held back, appending to `out` what can't
    /// change any more.
    pub fn push(&mut self, bytes: &[u8], out: &mut Vec<u8>) {
        let Some(n) = self.masker.needles() else {
            out.extend_from_slice(&self.held);
            self.held.clear();
            out.extend_from_slice(bytes);
            return;
        };
        self.held.extend_from_slice(bytes);
        let text = &self.held;
        let spans = n.spans(text);
        // A match that ends later starts no earlier than this, and none
        // crosses a newline.
        let mut cut = text.len().saturating_sub(n.longest - 1);
        if let Some(nl) = text.iter().rposition(|&b| b == b'\n') {
            cut = cut.max(nl + 1);
        }
        // A match reaching the cut could still merge with a later one.
        if let Some(&(start, _)) = spans.iter().find(|&&(_, end)| end >= cut) {
            cut = cut.min(start);
        }
        let done: Vec<(usize, usize)> = spans.into_iter().filter(|&(_, end)| end < cut).collect();
        replace(&text[..cut], &done, out);
        self.held.drain(..cut);
    }

    /// Masks and appends what is still held back: the stream has ended.
    pub fn finish(&mut self, out: &mut Vec<u8>) {
        let held = std::mem::take(&mut self.held);
        match self.masker.needles() {
            Some(n) => replace(&held, &n.spans(&held), out),
            None => out.extend_from_slice(&held),
        }
    }
}

/// The forms `value` is often printed in.
fn encodings(value: &str) -> Vec<String> {
    let bytes = value.as_bytes();
    let mut out = Vec::new();
    // base64, also from inside a longer string: the value can start at any
    // of the three byte offsets of a group. Only the characters made of the
    // value's bits alone are kept, so neighbouring bytes don't matter.
    for shift in 0..3 {
        let mut shifted = vec![0u8; shift];
        shifted.extend_from_slice(bytes);
        let first = (8 * shift).div_ceil(6);
        let last = 8 * (shift + bytes.len()) / 6;
        for engine in [&STANDARD_NO_PAD, &URL_SAFE_NO_PAD] {
            let encoded = engine.encode(&shifted);
            if let Some(core) = encoded.get(first..last) {
                out.push(core.to_string());
            }
        }
    }
    // encodeURIComponent and most libraries; forms; Python's `quote`, which
    // keeps `/`; JavaScript's encodeURIComponent, which keeps `!'()*`; and
    // lower-case hex, as some encoders write it.
    for (form, safe, lower) in [
        (false, &b""[..], false),
        (true, b"", false),
        (false, b"/", false),
        (false, b"!'()*", false),
        (false, b"", true),
        (true, b"", true),
    ] {
        out.push(url_encode(value, form, safe, lower));
    }
    // Plain JSON; non-ASCII as `\uXXXX` (Python); `<>&` and U+2028/9 as
    // `\uXXXX` (Go's encoding/json); `/` as `\/` with non-ASCII escaped
    // (PHP's json_encode).
    for (ascii, html, slash) in [
        (false, false, false),
        (true, false, false),
        (false, true, false),
        (true, false, true),
    ] {
        out.push(json_escape(value, Json { ascii, html, slash }));
    }
    out
}

/// `value` percent-encoded as URI components are (RFC 3986's unreserved
/// characters and `safe` kept), with spaces as `+` for forms, and hex
/// digits in lower case if `lower`.
fn url_encode(value: &str, form: bool, safe: &[u8], lower: bool) -> String {
    let mut out = String::with_capacity(value.len());
    for b in value.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(char::from(b))
            }
            b if safe.contains(&b) => out.push(char::from(b)),
            b' ' if form => out.push('+'),
            _ if lower => out.push_str(&format!("%{b:02x}")),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// How a JSON encoder escapes a string ([`json_escape`]).
#[derive(Clone, Copy)]
struct Json {
    /// Characters beyond ASCII as `\uXXXX`, as Python's `json.dumps` does.
    ascii: bool,
    /// `<`, `>`, `&`, U+2028 and U+2029 as `\uXXXX`, as Go's
    /// `encoding/json` does.
    html: bool,
    /// `/` as `\/`, as PHP's `json_encode` does.
    slash: bool,
}

/// `value` as a JSON string's contents, without the quotes, escaped as
/// `how` says.
fn json_escape(value: &str, how: Json) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '/' if how.slash => out.push_str("\\/"),
            '<' | '>' | '&' | '\u{2028}' | '\u{2029}' if how.html => {
                out.push_str(&format!("\\u{:04x}", u32::from(c)))
            }
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if c < ' ' => out.push_str(&format!("\\u{:04x}", u32::from(c))),
            c if how.ascii && !c.is_ascii() => {
                let mut units = [0u16; 2];
                for u in c.encode_utf16(&mut units) {
                    out.push_str(&format!("\\u{u:04x}"));
                }
            }
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stream_all(m: &Masker, pieces: &[&[u8]]) -> Vec<u8> {
        let mut s = m.stream();
        let mut out = Vec::new();
        for p in pieces {
            s.push(p, &mut out);
        }
        s.finish(&mut out);
        out
    }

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
        let m = Masker::new(["abcdefgh", "efghijkl"]);
        assert_eq!(m.mask("xabcdefghijklx"), "x***x");
        let m = Masker::new(["aaaaaaaa"]);
        assert_eq!(m.mask("aaaaaaaaab"), "***b");
    }

    #[test]
    fn nothing_to_mask() {
        let m = Masker::new([" ", ""]);
        assert!(m.is_empty());
        assert_eq!(m.mask("  "), "  ");
        assert_eq!(stream_all(&m, &[b"a", b"b\n"]), b"ab\n");
    }

    #[test]
    fn base64_is_masked_alone_and_inside_longer_strings() {
        let secret = "hunter2-hunter2";
        let m = Masker::new([secret]);
        for prefix in ["", "u:", "us:", "use:"] {
            let whole = format!("{prefix}{secret}@host");
            for engine in [&base64::engine::general_purpose::STANDARD, &URL_SAFE_NO_PAD] {
                let encoded = engine.encode(&whole);
                let masked = m.mask(&encoded);
                assert!(masked.contains(MASK), "{prefix:?}: {encoded} → {masked}");
                // What's left can't be decoded back to the value.
                assert!(masked.len() < encoded.len(), "{masked}");
            }
        }
        // Docker's config.json: auth is base64 of user:password.
        let auth = base64::engine::general_purpose::STANDARD.encode(format!("hod-bot:{secret}"));
        assert!(m.contains(&format!(
            "{{\"auths\":{{\"r.io\":{{\"auth\":\"{auth}\"}}}}}}"
        )));
    }

    #[test]
    fn url_encoded_and_json_escaped_forms_are_masked() {
        let m = Masker::new(["p@ss w/rd&\"x\""]);
        assert_eq!(m.mask("?pw=p%40ss%20w%2Frd%26%22x%22&a=1"), "?pw=***&a=1");
        assert_eq!(m.mask("pw=p%40ss+w%2Frd%26%22x%22"), "pw=***");
        assert_eq!(m.mask(r#"{"pw":"p@ss w/rd&\"x\""}"#), r#"{"pw":"***"}"#);
        let m = Masker::new(["line-one-xx\nline-two-yy\n"]);
        assert_eq!(
            m.mask(r#"{"key":"line-one-xx\nline-two-yy\n"}"#),
            r#"{"key":"***"}"#
        );
        let m = Masker::new(["pässwörd-1"]);
        assert_eq!(m.mask(r#"{"pw":"pässwörd-1"}"#), r#"{"pw":"***"}"#);
    }

    #[test]
    fn encoded_forms_drop_a_trailing_newline_and_whitespace() {
        // As `file:` reads it, and as `printf %s "$v" | base64` prints it.
        let m = Masker::new(["p@ss/word-1234\n"]);
        let b64 = base64::engine::general_purpose::STANDARD.encode("p@ss/word-1234");
        assert!(!m.mask(&b64).contains(&b64[..12]), "{b64}");
        assert_eq!(m.mask("p%40ss%2Fword-1234"), "***");
        let m = Masker::new(["  spaced-value  "]);
        assert_eq!(m.mask("x spaced-value y"), "x *** y");
    }

    #[test]
    fn other_encoders_forms_are_masked() {
        let m = Masker::new(["a/b&c<d>(e)!é"]);
        // Python's quote, JavaScript's encodeURIComponent, lower-case hex.
        assert_eq!(m.mask("a/b%26c%3Cd%3E%28e%29%21%C3%A9"), "***");
        assert_eq!(m.mask("a%2Fb%26c%3Cd%3E(e)!%C3%A9"), "***");
        assert_eq!(m.mask("a%2fb%26c%3cd%3e%28e%29%21%c3%a9"), "***");
        // Go's encoding/json, PHP's json_encode.
        assert_eq!(m.mask(r"a/b\u0026c\u003cd\u003e(e)!é"), "***");
        assert_eq!(m.mask(r"a\/b&c<d>(e)!\u00e9"), "***");
    }

    #[test]
    fn values_that_would_show_are_unmaskable() {
        assert_eq!(unmaskable(" \n").as_deref(), Some("it is empty"));
        assert!(
            unmaskable(" hunter2 ")
                .unwrap()
                .starts_with("it is 7 bytes")
        );
        assert!(
            unmaskable("abc\ndef\nghi")
                .unwrap()
                .contains("none of its lines")
        );
        assert_eq!(unmaskable("hunter22"), None);
        assert_eq!(unmaskable("{\n  \"k\": \"v\"\n}\n"), None);
    }

    #[test]
    fn a_value_split_over_pieces_is_masked() {
        let m = Masker::new(["s3cret-token"]);
        let out = stream_all(
            &m,
            &[b"token=s3c", b"ret-to", b"ken done\n", b"next s3cret-token"],
        );
        assert_eq!(out, b"token=*** done\nnext ***");
    }

    #[test]
    fn complete_lines_are_never_held() {
        let m = Masker::new(["s3cret-token"]);
        let mut s = m.stream();
        let mut out = Vec::new();
        s.push(b"one\ntwo s3cret-token\nthr", &mut out);
        assert_eq!(out, b"one\ntwo ***\n");
        s.push(b"ee\n", &mut out);
        assert_eq!(out, b"one\ntwo ***\nthree\n");
    }

    #[test]
    fn an_added_value_is_masked_by_every_clone_and_running_stream() {
        let m = Masker::new(["first-secret"]);
        let clone = m.clone();
        let mut stream = clone.stream();
        let mut out = Vec::new();
        stream.push(b"before first-secret\n", &mut out);
        let token = "eyJhbGciOiJSUzI1NiJ9.eyJzdWIiOiJ4In0.c2lnbmF0dXJl"; // gitleaks:allow
        m.add(token);
        assert!(clone.contains(token));
        // Split across pushes, longer than any needle the stream began with.
        let (a, b) = token.split_at(20);
        stream.push(format!("now {a}").as_bytes(), &mut out);
        stream.push(format!("{b} done\n").as_bytes(), &mut out);
        stream.finish(&mut out);
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "before ***\nnow *** done\n"
        );
        assert_eq!(clone.mask(&format!("x{token}x")), "x***x");
        // Adding it again changes nothing.
        m.add(token);
        assert_eq!(format!("{m:?}"), format!("{clone:?}"));
    }

    #[test]
    fn a_masker_with_nothing_starts_masking_once_a_value_is_added() {
        let m = Masker::default();
        let mut stream = m.clone().stream();
        let mut out = Vec::new();
        stream.push(b"plain ", &mut out);
        m.add("late-secret-value");
        stream.push(b"late-secret-value\n", &mut out);
        stream.finish(&mut out);
        assert_eq!(String::from_utf8(out).unwrap(), "plain ***\n");
        assert!(!m.is_empty());
    }

    #[test]
    fn streaming_makes_what_masking_the_whole_does() {
        let m = Masker::new(["abcdefgh", "efghijkl", "s3cret-token"]);
        let text = b"xxabcdefghijklyy s3cret-tokens3cret-token\nabcdefgh";
        let whole = m
            .mask(std::str::from_utf8(text).unwrap())
            .into_owned()
            .into_bytes();
        for size in 1..text.len() {
            let pieces: Vec<&[u8]> = text.chunks(size).collect();
            assert_eq!(stream_all(&m, &pieces), whole, "pieces of {size}");
        }
    }
}
