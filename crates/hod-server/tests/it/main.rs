//! The hod-server crate's integration tests, in one test binary: one binary per
//! crate links much less than one per file (design/testing.md, section 4).

// Tests may unwrap and cast freely: a panic is a failed test.
#![allow(
    clippy::unwrap_used,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss
)]

mod advance;
mod auth;
mod cache;
mod cron_props;
mod events;
mod git;
mod identity;
mod installations;
mod limits;
mod oidc;
mod openapi;
mod outbound;
mod projects;
mod rows;
mod runners;
mod runs;
mod schedules;
mod secret_release;
mod secrets;
mod server;
mod sessions;
mod sign_in;
mod sse;
mod tokens;
mod webhooks;
