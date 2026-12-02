//! The hod-pipeline crate's integration tests, in one test binary: one binary per
//! crate links much less than one per file (design/testing.md, section 4).

// Tests may unwrap and cast freely: a panic is a failed test.
#![allow(
    clippy::unwrap_used,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss
)]

mod compile;
mod components;
mod groups;
mod guards;
mod plan;
mod props;
mod schema;
mod templates;
