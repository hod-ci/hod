//! `kiln runner`: runs jobs for a Kiln server (ADR-0007, ADR-0010,
//! runner-protocol.md). The supervisor (supervisor.rs) talks to the server
//! and starts each job in its own process, `kiln runner job` (job.rs), which
//! runs it with the same engine as `kiln run`.

use std::process::ExitCode;

use clap::{Args, Subcommand};

use crate::Result;

mod archive;
mod identity;
mod job;
mod pipe;
mod source;
mod supervisor;
mod task;

/// `kiln runner [job]`.
#[derive(Args)]
#[command(args_conflicts_with_subcommands = true)]
pub(crate) struct RunnerCmd {
    #[command(subcommand)]
    sub: Option<RunnerSub>,
    #[command(flatten)]
    args: supervisor::RunnerArgs,
}

#[derive(Subcommand)]
enum RunnerSub {
    /// Run one job for the runner supervisor: the job comes on stdin, events
    /// go to stdout (internal)
    #[command(hide = true)]
    Job,
}

pub(crate) fn run(cmd: RunnerCmd) -> Result<ExitCode> {
    match cmd.sub {
        Some(RunnerSub::Job) => job::run(),
        None => supervisor::run(cmd.args),
    }
}
