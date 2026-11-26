//! Secret masking: the input's first line is a secret, the rest output. A
//! secret never shows, unless it is blank (blank values aren't masked, by
//! design) or could be made from the mask itself. Streamed in pieces, the
//! output masks exactly as it does whole.
#![no_main]

use kiln_engine::Masker;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    let (secret, output) = text.split_once('\n').unwrap_or((&text, ""));
    let masker = Masker::new([secret]);
    for line in output.lines() {
        let masked = masker.mask(line);
        if !secret.trim().is_empty() && !secret.contains('*') {
            assert!(!masked.contains(secret), "{secret:?} in {masked:?}");
        }
    }

    // Pieces of 1 to 8 bytes, their sizes taken from the input itself.
    let whole = masker.mask(output).into_owned().into_bytes();
    let bytes = output.as_bytes();
    let mut stream = masker.stream();
    let (mut out, mut from) = (Vec::new(), 0);
    while from < bytes.len() {
        let to = (from + usize::from(bytes[from] % 8) + 1).min(bytes.len());
        stream.push(&bytes[from..to], &mut out);
        from = to;
    }
    stream.finish(&mut out);
    assert_eq!(out, whole, "streamed {output:?}");
});
