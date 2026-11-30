//! The token check on any string, for every kind: never a panic, and
//! anything it accepts has the shape `format` makes, with its kind's prefix.
#![no_main]

use kiln_auth::token::{Kind, check, format, kind_of};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(random) = <[u8; 32]>::try_from(data) {
        for k in Kind::ALL {
            assert_eq!(check(k, &format(k, &random)), Ok(()));
        }
    }
    let Ok(s) = std::str::from_utf8(data) else {
        return;
    };
    for k in Kind::ALL {
        if check(k, s).is_ok() {
            assert_eq!(kind_of(s), Some(k));
            assert_eq!(s.len(), format(k, &[0; 32]).len());
            assert!(s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'));
        }
    }
});
