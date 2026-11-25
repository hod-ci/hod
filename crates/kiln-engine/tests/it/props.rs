//! Property tests of secret masking (docs/design/testing.md, section 3).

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
        if !t.contains(s.as_str()) {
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
}
