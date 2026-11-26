//! Property tests of secret masking (docs/design/testing.md, section 3).

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE};
use kiln_engine::{MASK, Masker};
use proptest::prelude::*;

/// A secret: a few characters that can't be made from the mask itself.
fn secret() -> impl Strategy<Value = String> {
    "[a-zA-Z0-9_.:/+=-]{1,24}"
}

/// Output text around it: anything on one line.
fn text() -> impl Strategy<Value = String> {
    "[^\n]{0,40}"
}

proptest! {
    /// However a secret is surrounded or repeated on a line, it never shows.
    #[test]
    fn a_secret_never_shows(s in secret(), parts in prop::collection::vec(text(), 1..5)) {
        let line = parts.join(&s);
        let masker = Masker::new([s.as_str()]);
        let masked = masker.mask(&line);
        prop_assert!(!masked.contains(s.as_str()), "{s:?} in {masked:?}");
    }

    /// Several secrets, overlapping each other too, none shows.
    #[test]
    fn overlapping_secrets_never_show(secrets in prop::collection::vec(secret(), 1..4), t in text()) {
        let line = format!("{t}{}{t}{}", secrets.concat(), secrets.join(" "));
        let masker = Masker::new(secrets.iter().map(String::as_str));
        let masked = masker.mask(&line);
        for s in &secrets {
            prop_assert!(!masked.contains(s.as_str()), "{s:?} in {masked:?}");
        }
    }

    /// Masking masked output changes nothing more, and a line without a
    /// secret is left alone.
    #[test]
    fn masking_is_idempotent_and_leaves_other_lines(s in secret(), t in text()) {
        let masker = Masker::new([s.as_str()]);
        let once = masker.mask(&t).into_owned();
        let twice = masker.mask(&once).into_owned();
        prop_assert_eq!(&twice, &once);
        if !masker.contains(&t) {
            prop_assert_eq!(once, t);
        }
    }

    /// Each line of a multi-line secret (4 characters or more) is masked on
    /// its own, wherever it appears.
    #[test]
    fn lines_of_a_multi_line_secret_are_masked(lines in prop::collection::vec("[a-z0-9]{4,16}", 2..5), t in text()) {
        let secret = lines.join("\n");
        let masker = Masker::new([secret.as_str()]);
        for l in &lines {
            let line = format!("{t}{l}{t}");
            let masked = masker.mask(&line);
            prop_assert!(!masked.contains(l.as_str()), "{l:?} in {masked:?}");
            prop_assert!(masked.contains(MASK));
        }
    }

    /// A secret of 8 bytes or more never shows base64-encoded, alone or
    /// inside a longer string, from any byte offset.
    #[test]
    fn base64_of_a_secret_never_shows(s in "[ -~]{8,24}", before in "[ -~]{0,5}", after in "[ -~]{0,5}") {
        let masker = Masker::new([s.as_str()]);
        for engine in [&STANDARD, &URL_SAFE] {
            let alone = engine.encode(&s);
            prop_assert!(!masker.mask(&alone).contains(alone.as_str()));
            let around = engine.encode(format!("{before}{s}{after}"));
            prop_assert!(masker.mask(&around).contains(MASK), "{around}");
        }
    }

    /// Streaming output in pieces of any size makes exactly what masking
    /// the whole output does.
    #[test]
    fn streaming_is_masking_the_whole(
        secrets in prop::collection::vec(secret(), 1..4),
        parts in prop::collection::vec("[^*]{0,20}", 1..6),
        cuts in prop::collection::vec(0usize..200, 0..8),
    ) {
        // Secrets side by side and between parts, which can hold newlines.
        let text = parts.join(&secrets.join(""));
        let masker = Masker::new(secrets.iter().map(String::as_str));
        let whole = masker.mask(&text).into_owned().into_bytes();
        let bytes = text.as_bytes();
        let mut cuts: Vec<usize> = cuts.into_iter().map(|c| c % (bytes.len() + 1)).collect();
        cuts.sort_unstable();
        let mut stream = masker.stream();
        let (mut out, mut from) = (Vec::new(), 0);
        for c in cuts.into_iter().chain([bytes.len()]) {
            stream.push(&bytes[from..c], &mut out);
            from = c;
        }
        stream.finish(&mut out);
        prop_assert_eq!(out, whole);
    }
}
