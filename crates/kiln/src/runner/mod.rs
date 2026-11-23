//! `kiln runner`: runs jobs for a Kiln server (ADR-0007, ADR-0010,
//! runner-protocol.md). The supervisor (supervisor.rs) talks to the server
//! and starts each job in its own process, `kiln runner job` (job.rs), which
//! runs it with the same engine as `kiln run`.

use std::process::ExitCode;

use clap::Subcommand;

use crate::Result;

mod archive;
mod identity;
mod job;
mod pipe;
mod source;
mod supervisor;
mod task;

/// `kiln runner`.
#[derive(Subcommand)]
pub(crate) enum RunnerCmd {
    /// Run jobs for a Kiln server (needs KILN_RUNNER_TOKEN to register)
    #[command(after_help = "Examples:
  KILN_RUNNER_TOKEN=kreg_… kiln runner start --server https://ci.example.com
  kiln runner start --labels linux,amd64,gpu --slots 2
  kiln runner start --ephemeral          take one job, then exit")]
    Start(Box<supervisor::RunnerArgs>),
    /// Create, list and revoke runner registration tokens
    Tokens(crate::client::RunnerTokensArgs),
    /// Run one job for the runner supervisor: the job comes on stdin, events
    /// go to stdout (internal)
    #[command(hide = true)]
    Job,
}

pub(crate) fn run(cmd: RunnerCmd, server: &crate::client::ServerArgs) -> Result<ExitCode> {
    match cmd {
        RunnerCmd::Job => job::run(),
        RunnerCmd::Tokens(args) => crate::client::runner_tokens(args, server),
        RunnerCmd::Start(mut args) => {
            // The URL and its TLS settings together: a server `kiln login`
            // saved keeps its --ca-cert and --insecure-http.
            let resolved = server.resolve_without_token()?;
            args.server = resolved.url;
            args.tls = resolved.tls;
            supervisor::run(*args)
        }
    }
}
