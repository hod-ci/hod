//! kiln-forge's tests: one binary, a module per area (docs/design/testing.md).

// Tests may unwrap and cast freely: a panic is a failed test.
#![allow(
    clippy::unwrap_used,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss
)]

mod forgejo_status;
mod forgejo_webhooks;
mod github;
mod gitlab_status;
mod props;
mod recorded;
