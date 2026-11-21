//! The kiln crate's integration tests, in one test binary: one binary per
//! crate links much less than one per file (docs/design/testing.md, section 4).

mod cli;
mod forgejo;
mod runner;
mod runner_job;
mod trigger;
