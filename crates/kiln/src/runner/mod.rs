//! `kiln runner`: runs jobs for a Kiln server (ADR-0007, ADR-0010). For now
//! only the job process exists; the supervisor that talks to the server
//! comes with the server (docs/design/walking-skeleton.md, phase 4).

use std::process::ExitCode;

use clap::Subcommand;

use crate::Result;

mod job;
mod pipe;

#[derive(Subcommand)]
pub(crate) enum RunnerCmd {
    /// Run one job for the runner supervisor: the job comes on stdin, events
    /// go to stdout (internal)
    #[command(hide = true)]
    Job,
}

pub(crate) fn run(cmd: RunnerCmd) -> Result<ExitCode> {
    match cmd {
        RunnerCmd::Job => job::run(),
    }
}
