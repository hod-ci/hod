//! The kiln-server crate's integration tests, in one test binary: one binary per
//! crate links much less than one per file (docs/design/testing.md, section 4).

mod cache;
mod git;
mod openapi;
mod runners;
mod runs;
mod scheduler;
mod server;
mod webhooks;
