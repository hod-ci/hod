//! The hod crate's integration tests, in one test binary: one binary per
//! crate links much less than one per file (design/testing.md, section 4).

// Tests may unwrap and cast freely: a panic is a failed test.
#![allow(
    clippy::unwrap_used,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss
)]

mod cli;
mod components;
mod forgejo;
mod gitlab;
mod login;
mod projects;
mod runner;
mod runner_install;
mod schedules;
mod secrets;
mod trigger;
mod ui;
/// A path `name` in this test's own directory
/// (hod_server::testing::sandbox_dir): named after the nextest run and the
/// test, so two runs from one tree, or two tests, never share it. The
/// directory is created, `name` isn't.
pub(crate) fn tmp(name: &str) -> std::path::PathBuf {
    let root = hod_server::testing::sandbox_dir(std::path::Path::new(env!("CARGO_TARGET_TMPDIR")));
    std::fs::create_dir_all(&root).unwrap();
    root.join(name)
}

/// This build's hod-runner, next to the hod binary: a test binary can only
/// name its own crate's binaries. nextest builds it before these tests (a
/// setup script in .config/nextest.toml); plain `cargo test -p hod` needs
/// `cargo build -p hod-runner` first. Not checked here, so the tests that
/// start no runner pass without it; `hod runner start` then fails naming
/// the missing path.
pub(crate) fn runner_bin() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_BIN_EXE_hod")).with_file_name("hod-runner")
}

/// The hod binary, kept from the developer's machine
/// (hod_server::testing::TestContext::sandbox): its home, config and cache
/// directories are this test's own, it runs outside any git checkout, and
/// the server variables are unset (tests set what they need).
pub(crate) fn hod_cmd() -> std::process::Command {
    let mut c = std::process::Command::new(env!("CARGO_BIN_EXE_hod"));
    let root = tmp("");
    for dir in ["home", "config", "cache", "data", "work"] {
        std::fs::create_dir_all(root.join(dir)).unwrap();
    }
    c.current_dir(root.join("work"))
        .env("HOME", root.join("home"))
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_CACHE_HOME", root.join("cache"))
        .env("XDG_DATA_HOME", root.join("data"))
        .env("HOD_CONFIG_DIR", root.join("config").join("hod"))
        .env("GIT_CEILING_DIRECTORIES", &root);
    for var in ["HOD_SERVER", "HOD_TOKEN", "HOD_ORG", "CI"] {
        c.env_remove(var);
    }
    // `hod runner start` hands over to this build's hod-runner.
    c.env("HOD_RUNNER_BIN", runner_bin());
    // One compiled CEL checker for every test, also those that give `hod`
    // its own HOD_CACHE_DIR: compiling it takes about 20 CPU-seconds.
    if std::env::var_os("HOD_CELCHECK_CACHE").is_none()
        && let Some(dir) = hod_cel::cache_dir()
    {
        c.env("HOD_CELCHECK_CACHE", dir);
    }
    c
}
