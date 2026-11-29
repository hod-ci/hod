//! Real and hostile output (tests/corpus/): snapshots show the rows each
//! file becomes; the asserts check what matters.

use std::fmt::Write as _;
use std::path::Path;

use kiln_api::{GroupKind, MarkLevel};
use kiln_log::{Kind, Model, Output};

fn rows(name: &str) -> Output {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/corpus")
        .join(name);
    let bytes = std::fs::read(path).unwrap();
    let mut m = Model::new(Kind::Job);
    m.feed(&bytes, 1, false);
    m.finish();
    m.take()
}

/// One line per row: number, flags, group, then the text; then the groups.
fn render(out: &Output) -> String {
    let mut s = String::new();
    for r in &out.rows {
        let mut flags = String::new();
        if r.kiln {
            flags.push('k');
        }
        if r.cut {
            flags.push('c');
        }
        if r.rewritten > 0 {
            write!(flags, "r{}", r.rewritten).unwrap();
        }
        if let Some(m) = &r.mark {
            flags.push_str(m.level.as_str());
        }
        let styled = r.spans.iter().filter(|x| x.style != 0).count();
        if styled > 0 {
            write!(flags, "s{styled}").unwrap();
        }
        writeln!(
            s,
            "{:>3} {:<10} g{} {}",
            r.n,
            flags,
            r.group.unwrap_or(0),
            r.plain
        )
        .unwrap();
    }
    for g in &out.groups {
        writeln!(
            s,
            "group {} {:?} {:?} {}..{:?} parent {:?}",
            g.id, g.kind, g.title, g.first, g.last, g.parent
        )
        .unwrap();
    }
    s
}

#[test]
fn cargo_build_with_an_error() {
    let out = rows("cargo-build-error.log");
    insta::assert_snapshot!(render(&out));
    // The progress bar redrew one row; no "Building [" row survives but the
    // last state's, if any.
    let building = out
        .rows
        .iter()
        .filter(|r| r.plain.trim_start().starts_with("Building"))
        .count();
    assert!(building <= 1, "{building} progress rows");
    assert!(out.rows.iter().any(|r| r.plain.contains("error[E0308]")));
    assert!(out.rows.iter().any(|r| r.rewritten > 0));
}

#[test]
fn docker_buildx_redraws() {
    let out = rows("docker-buildx.log");
    insta::assert_snapshot!(render(&out));
    // Each build step shows once, in its final state.
    let done: Vec<&str> = out
        .rows
        .iter()
        .map(|r| r.plain.as_str())
        .filter(|p| p.contains("COPY a.txt"))
        .collect();
    assert_eq!(done.len(), 1, "{done:?}");
}

#[test]
fn go_test_failure() {
    let out = rows("go-test-fail.log");
    insta::assert_snapshot!(render(&out));
    assert!(
        out.rows.iter().all(|r| r.mark.is_none()),
        "nothing is guessed"
    );
    assert!(
        out.rows
            .iter()
            .any(|r| r.plain == "--- FAIL: TestFail (0.00s)")
    );
}

#[test]
fn workflow_commands() {
    let out = rows("workflow-commands.log");
    insta::assert_snapshot!(render(&out));
    let marks: Vec<MarkLevel> = out
        .rows
        .iter()
        .filter_map(|r| r.mark.as_ref().map(|m| m.level))
        .collect();
    assert_eq!(
        marks,
        [MarkLevel::Error, MarkLevel::Warning, MarkLevel::Notice]
    );
    assert!(
        out.rows
            .iter()
            .any(|r| r.plain == "::error::printed by an untrusted test, not a mark")
    );
    assert!(!out.rows.iter().any(|r| r.plain.contains("hunter2")));
    let inner = out.groups.iter().find(|g| g.title == "Inner").unwrap();
    let outer = out.groups.iter().find(|g| g.title == "Outer").unwrap();
    assert_eq!(inner.parent, Some(outer.id));
    assert_eq!(outer.kind, GroupKind::Group);
}

#[test]
fn hostile_output() {
    let out = rows("hostile.log");
    insta::assert_snapshot!(render(&out));
    assert!(
        out.rows
            .iter()
            .all(|r| !r.plain.chars().any(|c| c.is_control()))
    );
    assert!(out.rows.iter().any(|r| r.plain.contains("<U+202E>")));
    assert!(
        out.rows
            .iter()
            .any(|r| r.plain == "<img src=x onerror=alert(1)>")
    );
    assert!(out.rows.iter().all(|r| !r.plain.contains("window title")));
    // Cursor moves past every bound: clamped, and the row is cut.
    assert!(out.rows[0].cut);
}
