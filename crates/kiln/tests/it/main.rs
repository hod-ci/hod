//! The kiln crate's integration tests, in one test binary: one binary per
//! crate links much less than one per file (docs/design/testing.md, section 4).

// Tests may unwrap and cast freely: a panic is a failed test.
#![allow(
    clippy::unwrap_used,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss
)]

mod cli;
mod forgejo;
mod login;
mod runner;
mod runner_job;
mod schedules;
mod trigger;
/// The kiln binary, kept from the developer's own `kiln login` and from
/// Kiln's own checkout: its config directory is an empty one, it runs
/// outside any git checkout, and the server variables are unset (tests set
/// what they need).
pub(crate) fn kiln_cmd() -> std::process::Command {
    let mut c = std::process::Command::new(env!("CARGO_BIN_EXE_kiln"));
    c.current_dir(std::env::temp_dir());
    c.env(
        "KILN_CONFIG_DIR",
        std::env::temp_dir().join(format!("kiln-test-config-{}", std::process::id())),
    );
    for var in ["KILN_SERVER", "KILN_TOKEN", "KILN_ORG", "CI"] {
        c.env_remove(var);
    }
    // One compiled CEL checker for every test, also those that give `kiln`
    // its own KILN_CACHE_DIR: compiling it takes about 20 CPU-seconds.
    if std::env::var_os("KILN_CELCHECK_CACHE").is_none()
        && let Some(dir) = kiln_cel::cache_dir()
    {
        c.env("KILN_CELCHECK_CACHE", dir);
    }
    c
}
