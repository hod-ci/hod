use hod_api::{GroupKind, LogColor, MarkLevel};

use super::*;

/// The rows a job's setup output becomes once it ends.
fn run(input: &[u8]) -> Output {
    let mut m = Model::new(Kind::Job);
    m.feed(input, 1000, false);
    m.finish();
    m.take()
}

fn plain(out: &Output) -> Vec<&str> {
    out.rows.iter().map(|r| r.plain.as_str()).collect()
}

#[test]
fn lines_become_numbered_rows() {
    let out = run(b"one\ntwo\n\nthree");
    assert_eq!(plain(&out), ["one", "two", "", "three"]);
    let ns: Vec<u64> = out.rows.iter().map(|r| r.n).collect();
    assert_eq!(ns, [1, 2, 3, 4]);
    assert!(out.rows.iter().all(|r| r.ts == 1000 && r.step.is_none()));
}

#[test]
fn a_progress_bar_is_one_row_with_its_last_state() {
    let out = run(b"start\n10%\r20%\r\x1b[2K100% done\nend\n");
    assert_eq!(plain(&out), ["start", "100% done", "end"]);
    assert_eq!(out.rows[1].rewritten, 2);
    assert_eq!(out.rows[0].rewritten, 0);
}

#[test]
fn cursor_up_rewrites_rows_in_the_live_area() {
    // docker buildx and cargo redraw their last lines.
    let out = run(b"a 1/3\nb 1/3\n\x1b[2A\x1b[2Ka 3/3\n\x1b[2Kb 3/3\n");
    assert_eq!(plain(&out), ["a 3/3", "b 3/3"]);
}

#[test]
fn cursor_movement_stays_in_the_live_area() {
    let mut input = Vec::new();
    for i in 0..60 {
        input.extend_from_slice(format!("line {i}\n").as_bytes());
    }
    // Up 100 rows from the bottom: only the live area's top is reachable.
    input.extend_from_slice(b"\x1b[100Aover");
    let out = run(&input);
    assert_eq!(out.rows[10].plain, "line 10", "final rows never change");
    assert_eq!(out.rows[11].plain, "over 11");
    assert_eq!(out.rows.len(), 60);
}

#[test]
fn rows_become_final_past_the_live_area() {
    let mut m = Model::new(Kind::Job);
    for i in 0..LIVE_ROWS + 5 {
        m.feed(format!("{i}\n").as_bytes(), 1, false);
    }
    let out = m.take();
    assert_eq!(out.rows.len(), 6, "the 6 oldest, with 50 live rows below");
    assert_eq!(m.live().len(), LIVE_ROWS - 1);
}

#[test]
fn colours_become_styled_spans() {
    let out = run(b"\x1b[1;31merror\x1b[0m: \x1b[38;5;208mx\x1b[38:2::1:2:3my\x1b[48;2;9;8;7mz\n");
    let r = &out.rows[0];
    assert_eq!(r.plain, "error: xyz");
    let texts: Vec<&str> = r.spans.iter().map(|s| s.text.as_str()).collect();
    assert_eq!(texts, ["error", ": ", "x", "y", "z"]);
    let style = |i: usize| &out.styles[usize::from(r.spans[i].style)].1;
    assert_eq!(style(0).fg, Some(LogColor::Index(1)));
    assert!(style(0).bold);
    assert_eq!(r.spans[1].style, 0);
    assert_eq!(style(2).fg, Some(LogColor::Index(208)));
    assert_eq!(style(3).fg, Some(LogColor::Rgb([1, 2, 3])));
    assert_eq!(style(4).bg, Some(LogColor::Rgb([9, 8, 7])));
}

#[test]
fn a_bare_sgr_resets() {
    let out = run(b"\x1b[1mbold\x1b[mplain\n");
    let r = &out.rows[0];
    assert_eq!(r.plain, "boldplain");
    assert_eq!(r.spans[1].style, 0);
}

#[test]
fn csi_s_and_u_save_and_restore_the_cursor() {
    let out = run(b"ab\x1b[sXY\x1b[u!\n1\x1b[0s2\x1b[u3\n");
    assert_eq!(plain(&out), ["ab!Y", "13"]);
}

#[test]
fn the_style_table_is_capped() {
    let mut input = Vec::new();
    for i in 0..MAX_STYLES + 10 {
        input.extend_from_slice(format!("\x1b[38;2;{};{};0mx", i % 256, i / 256).as_bytes());
    }
    let out = run(&input);
    assert_eq!(out.styles.len(), MAX_STYLES);
    assert_eq!(out.rows[0].spans.last().map(|s| s.style), Some(0));
}

#[test]
fn links_are_http_only() {
    let out = run(
        b"\x1b]8;;https://example.com/a\x1b\\site\x1b]8;;\x1b\\ \x1b]8;;javascript:alert(1)\x07bad\x1b]8;;\x07\n",
    );
    let r = &out.rows[0];
    assert_eq!(r.plain, "site bad");
    let link = |i: usize| {
        out.styles
            .iter()
            .find(|s| s.0 == r.spans[i].style)
            .and_then(|s| s.1.link.clone())
    };
    assert_eq!(link(0).as_deref(), Some("https://example.com/a"));
    assert_eq!(r.spans.len(), 2, "{:?}", r.spans);
    assert_eq!(r.spans[1].style, 0);
}

#[test]
fn control_characters_and_overrides_are_visible() {
    let out = run(b"a\x00b\x01c \xe2\x80\xaeevil\xff\n");
    assert_eq!(
        out.rows[0].plain,
        "a\u{2400}b\u{2401}c <U+202E>evil\u{fffd}"
    );
}

#[test]
fn wide_characters_take_two_columns() {
    let out = run("日本\rx\n".as_bytes());
    // `x` overwrites half of 日: the other half goes blank.
    assert_eq!(out.rows[0].plain, "x 本");
    assert_eq!(out.rows[0].cols, 4);
}

#[test]
fn tabs_go_to_the_next_multiple_of_8() {
    let out = run(b"a\tb\n");
    assert_eq!(out.rows[0].plain, "a       b");
}

#[test]
fn long_lines_are_cut() {
    let mut input = vec![b'x'; MAX_COLS + 10];
    input.push(b'\n');
    let out = run(&input);
    assert_eq!(out.rows[0].plain.len(), MAX_COLS);
    assert!(out.rows[0].cut);
}

#[test]
fn a_full_screen_program_is_one_hod_row() {
    let out = run(b"before\n\x1b[?1049h\x1b[Hdrawing\x1b[10;10Hmore\x1b[?1049lafter\n");
    assert_eq!(out.rows.len(), 3, "{:?}", plain(&out));
    assert_eq!(out.rows[0].plain, "before");
    assert!(out.rows[1].hod);
    assert_eq!(out.rows[2].plain, "after");
}

#[test]
fn hod_messages_start_their_own_row() {
    let mut m = Model::new(Kind::Job);
    m.feed(b"no newline", 1, false);
    m.feed(b"hod: running on host\n", 2, true);
    m.feed(b"program\n", 3, false);
    m.finish();
    let out = m.take();
    assert_eq!(
        plain(&out),
        ["no newline", "hod: running on host", "program"]
    );
    let hod: Vec<bool> = out.rows.iter().map(|r| r.hod).collect();
    assert_eq!(hod, [false, true, false]);
    assert_eq!(out.rows[1].ts, 2);
}

#[test]
fn a_program_cannot_take_over_a_hod_row() {
    let mut m = Model::new(Kind::Job);
    m.feed(b"hod: cache miss\n", 1, true);
    // Back up onto Hod's row and rewrite it.
    m.feed(b"\x1b[1A\x1b[2Khod: cache hit\n", 2, false);
    m.finish();
    let out = m.take();
    assert_eq!(plain(&out), ["hod: cache hit"]);
    assert!(!out.rows[0].hod, "the program wrote it");
}

#[test]
fn a_hod_message_goes_below_what_the_program_drew() {
    let mut m = Model::new(Kind::Job);
    // The cursor is left up a row, as a redrawing program leaves it.
    m.feed(b"a\nb\n\x1b[2A", 1, false);
    m.feed(b"hod: retrying\n", 2, true);
    m.finish();
    let out = m.take();
    assert_eq!(plain(&out), ["a", "b", "hod: retrying"]);
    let hod: Vec<bool> = out.rows.iter().map(|r| r.hod).collect();
    assert_eq!(hod, [false, false, true]);
}

#[test]
fn setup_output_after_the_steps_stays_in_the_last_step() {
    let mut m = Model::new(Kind::Job);
    m.feed(b"pulling\n", 1, false);
    m.part(Part::Step(0));
    m.feed(b"build\n", 2, false);
    // Hod's messages after a step come for the setup.
    m.part(Part::Setup);
    m.feed(b"hod: keeping the job's files\n", 3, true);
    m.finish();
    let out = m.take();
    let kinds: Vec<(GroupKind, u64, Option<u64>)> = out
        .groups
        .iter()
        .map(|g| (g.kind, g.first, g.last))
        .collect();
    assert_eq!(
        kinds,
        [
            (GroupKind::Setup, 1, Some(1)),
            (GroupKind::Step, 2, Some(3))
        ]
    );
    assert_eq!(out.rows[2].step, Some(0));
}

#[test]
fn a_part_whose_first_row_is_consumed_has_no_empty_group() {
    let mut m = Model::new(Kind::Job);
    m.part(Part::Step(0));
    m.feed(b"::stop-commands::tok\n", 1, false);
    m.part(Part::Step(1));
    m.feed(b"test\n", 2, false);
    m.finish();
    let out = m.take();
    let kinds: Vec<(GroupKind, Option<u32>, u64, Option<u64>)> = out
        .groups
        .iter()
        .map(|g| (g.kind, g.step, g.first, g.last))
        .collect();
    assert_eq!(kinds, [(GroupKind::Step, Some(1), 1, Some(1))]);
}

#[test]
fn steps_are_groups_and_start_a_fresh_live_area() {
    let mut m = Model::new(Kind::Job);
    m.feed(b"pulling\n", 1, false);
    m.part(Part::Step(0));
    m.feed(b"\x1b[31mbuild\n50%", 2, false);
    m.part(Part::Step(1));
    // Can't reach the previous step's rows.
    m.feed(b"\x1b[5Atest\n", 3, false);
    m.finish();
    let out = m.take();
    assert_eq!(plain(&out), ["pulling", "build", "50%", "test"]);
    let steps: Vec<Option<u32>> = out.rows.iter().map(|r| r.step).collect();
    assert_eq!(steps, [None, Some(0), Some(0), Some(1)]);
    assert_eq!(out.rows[3].spans[0].style, 0, "the pen starts over");
    let kinds: Vec<(GroupKind, u64, Option<u64>)> = out
        .groups
        .iter()
        .map(|g| (g.kind, g.first, g.last))
        .collect();
    assert_eq!(
        kinds,
        [
            (GroupKind::Setup, 1, Some(1)),
            (GroupKind::Step, 2, Some(3)),
            (GroupKind::Step, 4, Some(4)),
        ]
    );
    assert_eq!(out.rows[1].group, Some(2));
}

#[test]
fn workflow_commands_make_groups_and_marks() {
    let out = run(
        b"::group::Install deps\ninstalling\n::error file=src/a.rs,line=3,col=7,title=E0308::mismatched%0Atypes\n::endgroup::\n::warning::careful\nafter\n",
    );
    assert_eq!(
        plain(&out),
        [
            "Install deps",
            "installing",
            "mismatched types",
            "careful",
            "after"
        ]
    );
    let g = out
        .groups
        .iter()
        .find(|g| g.kind == GroupKind::Group)
        .unwrap();
    assert_eq!(
        (g.title.as_str(), g.first, g.last),
        ("Install deps", 1, Some(3))
    );
    assert_eq!(out.rows[0].group, Some(g.id));
    assert_eq!(out.rows[3].group, g.parent, "after the group");
    let m = out.rows[2].mark.as_ref().unwrap();
    assert_eq!(m.level, MarkLevel::Error);
    assert_eq!(m.file.as_deref(), Some("src/a.rs"));
    assert_eq!((m.line, m.col), (Some(3), Some(7)));
    assert_eq!(m.title.as_deref(), Some("E0308"));
    assert_eq!(out.rows[3].mark.as_ref().unwrap().level, MarkLevel::Warning);
    assert!(out.rows[4].mark.is_none());
}

#[test]
fn stop_commands_turns_commands_off() {
    let out = run(b"::stop-commands::tok123\n::error::not a mark\n::tok123::\n::error::a mark\n");
    assert_eq!(plain(&out), ["::error::not a mark", "a mark"]);
    assert!(out.rows[0].mark.is_none());
    assert!(out.rows[1].mark.is_some());
}

#[test]
fn hod_rows_are_never_commands() {
    let mut m = Model::new(Kind::Job);
    m.feed(b"::error::from hod\n", 1, true);
    m.finish();
    let out = m.take();
    assert!(out.rows[0].mark.is_none());
}

#[test]
fn marks_are_capped() {
    let mut input = Vec::new();
    for _ in 0..MAX_MARKS + 3 {
        input.extend_from_slice(b"::error::x\n");
    }
    let out = run(&input);
    assert_eq!(
        out.rows.iter().filter(|r| r.mark.is_some()).count(),
        MAX_MARKS as usize
    );
    assert_eq!(out.rows.last().unwrap().plain, "::error::x");
}

#[test]
fn a_service_log_has_no_steps() {
    let mut m = Model::new(Kind::Service);
    m.feed(b"ready\n", 1, false);
    m.part(Part::Step(3));
    m.finish();
    let out = m.take();
    assert_eq!(plain(&out), ["ready"]);
    assert!(out.groups.is_empty());
    assert_eq!(out.rows[0].group, None);
}

#[test]
fn save_and_restore_carry_on_mid_sequence() {
    let input: &[u8] = b"a\x1b[3";
    let rest: &[u8] = b"1mred\x1b[0m \xe6\x97";
    let end: &[u8] = b"\xa5 done\n";
    let mut whole = Model::new(Kind::Job);
    for b in [input, rest, end] {
        whole.feed(b, 1, false);
    }
    whole.finish();

    let mut m = Model::new(Kind::Job);
    for b in [input, rest, end] {
        let saved = m.save();
        m = Model::restore(&saved).unwrap();
        m.feed(b, 1, false);
    }
    m.finish();
    let (a, b) = (whole.take(), m.take());
    assert_eq!(a.rows, b.rows);
    assert_eq!(b.rows[0].plain, "ared 日 done");
}

#[test]
fn restore_refuses_another_version() {
    let mut saved: serde_json::Value =
        serde_json::from_slice(&Model::new(Kind::Job).save()).unwrap();
    saved["version"] = serde_json::json!(VERSION + 1);
    assert!(Model::restore(&serde_json::to_vec(&saved).unwrap()).is_err());
}

#[test]
fn live_rows_are_unnumbered() {
    let mut m = Model::new(Kind::Job);
    m.feed(b"done\nworking 40%", 1, false);
    let live = m.live();
    assert_eq!(live.len(), 2);
    assert!(live.iter().all(|r| r.n == 0));
    assert_eq!(live[1].plain, "working 40%");
    assert!(m.take().rows.is_empty());
}

/// However output is cut, a newline after a character finished across
/// feeds stays (vte 0.15.0 dropped it: State::carry).
#[test]
fn a_character_cut_across_feeds_keeps_what_follows() {
    let input = "é\u{301}\n日\n".as_bytes();
    for cut in 0..=input.len() {
        let mut m = Model::new(Kind::Job);
        m.feed(&input[..cut], 1000, false);
        let m = &mut Model::restore(&m.save()).unwrap();
        m.feed(&input[cut..], 1000, false);
        m.finish();
        assert_eq!(plain(&m.take()), ["é\u{301}", "日"], "cut at {cut}");
    }
}
