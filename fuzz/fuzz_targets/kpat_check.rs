//! The personal token check on any string: never a panic, and anything it
//! accepts is exactly what `format` makes of its random part.
#![no_main]

use kiln_auth::token::{LEN, PREFIX, check, format};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(s) = std::str::from_utf8(data) else {
        return;
    };
    if check(s).is_ok() {
        assert_eq!(s.len(), LEN);
        let random: [u8; 32] = (0..32)
            .map(|i| u8::from_str_radix(&s[PREFIX.len() + 2 * i..PREFIX.len() + 2 * i + 2], 16).unwrap())
            .collect::<Vec<_>>()
            .try_into()
            .unwrap();
        assert_eq!(format(&random), s);
    }
});
