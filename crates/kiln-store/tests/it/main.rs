//! The kiln-store crate's integration tests, in one test binary: one binary per
//! crate links much less than one per file (design/testing.md, section 4).

// Tests may unwrap and cast freely: a panic is a failed test.
#![allow(
    clippy::unwrap_used,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss
)]

mod cache;
mod forges;
mod rows;
mod runners;
mod schedules;
mod secrets;
mod signin;
mod store;
mod tokens;
mod users;
