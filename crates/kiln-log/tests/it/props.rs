//! Properties of the terminal model over generated output.

use kiln_log::{Kind, MAX_COLS, Model, Output, Part};
use proptest::prelude::*;

/// Pieces terminal output is made of, hostile ones included.
fn piece() -> impl Strategy<Value = Vec<u8>> {
    prop_oneof![
        "[a-z ]{0,12}".prop_map(String::into_bytes),
        Just(b"\n".to_vec()),
        Just(b"\r".to_vec()),
        Just(b"\t".to_vec()),
        Just(b"\x08".to_vec()),
        Just("日本é\u{301}".as_bytes().to_vec()),
        (
            0u16..120,
            prop_oneof![
                Just('A'),
                Just('B'),
                Just('C'),
                Just('D'),
                Just('G'),
                Just('K'),
                Just('J'),
                Just('m'),
                Just('H'),
                Just('P'),
                Just('@'),
                Just('X')
            ]
        )
            .prop_map(|(n, a)| format!("\x1b[{n}{a}").into_bytes()),
        (0u8..=255, 0u8..=255, 0u8..=255)
            .prop_map(|(r, g, b)| format!("\x1b[38;2;{r};{g};{b}m").into_bytes()),
        Just(b"\x1b]8;;https://example.com\x1b\\".to_vec()),
        Just(b"\x1b]8;;\x07".to_vec()),
        Just(b"\x1b[?1049h".to_vec()),
        Just(b"\x1b[?1049l".to_vec()),
        Just(b"\x1b7".to_vec()),
        Just(b"\x1b8".to_vec()),
        Just(b"::group::g\n".to_vec()),
        Just(b"::endgroup::\n".to_vec()),
        Just(b"::error file=a,line=1::e\n".to_vec()),
        Just(b"::stop-commands::t\n".to_vec()),
        Just(b"::t::\n".to_vec()),
        prop::collection::vec(any::<u8>(), 0..6),
    ]
}

fn output() -> impl Strategy<Value = Vec<u8>> {
    prop::collection::vec(piece(), 0..60).prop_map(|p| p.concat())
}

/// Feeds `input` cut at `cuts`, a step change at `step_at`, saving and
/// restoring the model between pieces when `restore` says so.
fn build(input: &[u8], cuts: &[usize], step_at: usize, restore: bool) -> Output {
    let mut cuts: Vec<usize> = cuts.iter().map(|c| c % (input.len() + 1)).collect();
    cuts.push(step_at % (input.len() + 1));
    cuts.push(input.len());
    cuts.sort_unstable();
    cuts.dedup();
    let step = step_at % (input.len() + 1);
    let mut m = Model::new(Kind::Job);
    let mut rows = Vec::new();
    let mut groups = Vec::new();
    let mut styles = Vec::new();
    let mut from = 0;
    for &to in &cuts {
        if from == step {
            m.part(Part::Step(0));
        }
        m.feed(&input[from..to], 7, false);
        if restore {
            let o = m.take();
            rows.extend(o.rows);
            groups.extend(o.groups);
            styles.extend(o.styles);
            m = Model::restore(&m.save()).unwrap();
        }
        from = to;
    }
    if from == step {
        m.part(Part::Step(0));
    }
    m.finish();
    let o = m.take();
    rows.extend(o.rows);
    groups.extend(o.groups);
    styles.extend(o.styles);
    // The last version of each group.
    let mut last: Vec<kiln_api::LogGroup> = Vec::new();
    for g in groups {
        match last.iter_mut().find(|x| x.id == g.id) {
            Some(x) => *x = g,
            None => last.push(g),
        }
    }
    Output {
        rows,
        groups: last,
        styles,
    }
}

proptest! {
    /// However the output is cut into chunks, and wherever the model is
    /// saved and restored, the rows are the same (logs.md, section 10).
    #[test]
    fn chunking_and_restoring_do_not_change_rows(
        input in output(),
        cuts in prop::collection::vec(any::<usize>(), 0..8),
        step_at in any::<usize>(),
    ) {
        let whole = build(&input, &[], step_at, false);
        let cut = build(&input, &cuts, step_at, false);
        prop_assert_eq!(&whole, &cut);
        let restored = build(&input, &cuts, step_at, true);
        prop_assert_eq!(&whole, &restored);
    }

    /// Rows are numbered from 1 with no gaps, within the caps, in groups
    /// that exist and contain them.
    #[test]
    fn rows_are_valid(input in output()) {
        let out = build(&input, &[], 0, false);
        for (i, r) in out.rows.iter().enumerate() {
            prop_assert_eq!(r.n, i as u64 + 1);
            prop_assert!((r.cols as usize) <= MAX_COLS);
            prop_assert_eq!(r.spans.iter().map(|s| s.text.as_str()).collect::<String>(), r.plain.clone());
            prop_assert!(r.spans.iter().all(|s| (s.style as usize) < out.styles.len()));
            let g = out.groups.iter().find(|g| Some(g.id) == r.group);
            prop_assert!(g.is_some(), "row {} in no group", r.n);
            let g = g.unwrap();
            prop_assert!(g.first <= r.n && g.last.is_some_and(|l| r.n <= l), "{:?} {:?}", g, r.n);
        }
        prop_assert!(out.groups.iter().all(|g| g.last.is_some()), "all closed");
    }
}
