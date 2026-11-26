//! The kiln-runner crate's integration tests, in one test binary
//! (docs/design/testing.md, section 4). End-to-end tests of runners and a
//! server, which drive the CLI too, are in the kiln crate's.

// Tests may unwrap and cast freely: a panic is a failed test.
#![allow(
    clippy::unwrap_used,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss
)]

mod job;

/// A path `name` in this test's own directory
/// (kiln_server::testing::sandbox_dir). The directory is created, `name`
/// isn't.
pub(crate) fn tmp(name: &str) -> std::path::PathBuf {
    let root = kiln_server::testing::sandbox_dir(std::path::Path::new(env!("CARGO_TARGET_TMPDIR")));
    std::fs::create_dir_all(&root).unwrap();
    root.join(name)
}

/// The kiln-runner binary, with a home of this test's own, outside any git
/// checkout, and without the server variables.
pub(crate) fn runner_cmd() -> std::process::Command {
    let mut c = std::process::Command::new(env!("CARGO_BIN_EXE_kiln-runner"));
    let root = tmp("");
    for dir in ["home", "state", "work"] {
        std::fs::create_dir_all(root.join(dir)).unwrap();
    }
    c.current_dir(root.join("work"))
        .env("HOME", root.join("home"))
        .env("XDG_STATE_HOME", root.join("state"))
        .env("GIT_CEILING_DIRECTORIES", &root);
    for var in [
        "KILN_SERVER",
        "KILN_TOKEN",
        "KILN_ORG",
        "KILN_RUNNER_TOKEN",
        "CI",
    ] {
        c.env_remove(var);
    }
    c
}
