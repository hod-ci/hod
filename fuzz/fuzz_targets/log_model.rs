//! The log hub's terminal model (kiln-log) on any bytes: it never panics,
//! rows stay valid and within the caps, and cutting the input into pieces,
//! with the model saved and restored between them, changes nothing.
#![no_main]

use kiln_log::{Kind, MAX_COLS, MAX_STYLES, Model, Part};
use libfuzzer_sys::fuzz_target;

fn build(data: &[u8], pieces: bool) -> (Vec<kiln_api::LogRow>, usize) {
    let mut m = Model::new(Kind::Job);
    let mut rows = Vec::new();
    let mut styles = 0;
    let mut from = 0;
    while from < data.len() {
        // Pieces of 1 to 16 bytes, their sizes taken from the input itself.
        let to = if pieces {
            (from + usize::from(data[from] % 16) + 1).min(data.len())
        } else {
            data.len()
        };
        if data[from] == 0xfe {
            m.part(Part::Step(u32::from(data[to - 1])));
        }
        m.feed(&data[from..to], 1, false);
        let out = m.take();
        rows.extend(out.rows);
        styles += out.styles.len();
        if pieces {
            m = Model::restore(&m.save()).expect("a saved model restores");
        }
        from = to;
    }
    m.finish();
    let out = m.take();
    rows.extend(out.rows);
    (rows, styles + out.styles.len())
}

fuzz_target!(|data: &[u8]| {
    let (rows, styles) = build(data, false);
    assert!(styles <= MAX_STYLES);
    for (i, r) in rows.iter().enumerate() {
        assert_eq!(r.n, i as u64 + 1);
        assert!(r.cols as usize <= MAX_COLS);
        assert!(!r.plain.chars().any(char::is_control), "{:?}", r.plain);
    }
    // Step changes happen at piece starts, so only compare when there are
    // none.
    if !data.contains(&0xfe) {
        assert_eq!(build(data, true).0, rows);
    }
});
