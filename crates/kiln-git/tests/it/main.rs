//! kiln-git's integration tests, in one test binary (docs/design/testing.md,
//! section 4). Repositories are made with the git CLI and served over
//! `file://`, which gix serves by running `git-upload-pack`.

// Tests may unwrap and cast freely: a panic is a failed test.
#![allow(
    clippy::unwrap_used,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss
)]

mod local;
mod remote;
