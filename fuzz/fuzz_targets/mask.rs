//! Secret masking: the input's first line is a secret, the rest output. A
//! secret never shows, unless it is blank (blank values aren't masked, by
//! design) or could be made from the mask itself.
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
});
