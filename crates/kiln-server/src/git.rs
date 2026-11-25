//! Git on the server: fetching pipeline files ([`Git`]), and the git proxy
//! runners clone and push through (ADR-0014).

mod fetch;
pub mod proxy;
mod push;

pub use fetch::{Error, Fetched, Git, PIPELINE_FILE, Request};
