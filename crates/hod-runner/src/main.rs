//! `hod-runner`: runs jobs for a Hod server (ADR-0007, ADR-0010,
//! runner-protocol.md). The supervisor (supervisor.rs) talks to the server
//! and starts each job in its own process, `hod-runner job`
//! (job_process.rs), which runs it with the same engine as `hod local run`.
//!
//! People usually start it through the CLI, `hod runner start`, which
//! finds or installs this binary and hands over to it with the server and
//! TLS settings `hod login` saved.

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Args, CommandFactory, Parser, Subcommand};

mod archive;
mod assignment;
mod identity;
mod job_process;
mod pipe;
mod source;
mod supervisor;

/// Version, from HOD_VERSION at build time (set by Hod's own pipeline).
const VERSION: &str = match option_env!("HOD_VERSION") {
    Some(v) => v,
    None => env!("CARGO_PKG_VERSION"),
};

type Result<T> = anyhow::Result<T>;

/// Milliseconds since the Unix epoch, as job events are stamped.
pub(crate) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// Stops the process dumping core and other processes of the same user
/// attaching to it or reading its memory (`PR_SET_DUMPABLE`): the supervisor
/// and the job process hold the secrets released to jobs. It is reset by
/// `exec`, so each process sets it. Linux only; elsewhere it does nothing.
fn no_dumps() -> std::io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        use rustix::process::{DumpableBehavior, set_dumpable_behavior};
        set_dumpable_behavior(DumpableBehavior::NotDumpable)?;
    }
    Ok(())
}

#[derive(Parser)]
#[command(
    name = "hod-runner",
    version = VERSION,
    about = "Run jobs for a Hod server",
    long_about = "Run jobs for a Hod server. `hod runner start` starts it with the server `hod login` saved."
)]
struct Cli {
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run jobs for a Hod server (needs HOD_RUNNER_TOKEN to register)
    #[command(after_help = "Examples:
  HOD_RUNNER_TOKEN=hod_reg_… hod-runner start --server https://ci.example.com
  hod-runner start --server https://ci.example.com --labels linux,amd64,gpu --slots 2
  hod-runner start --server https://ci.example.com --ephemeral   take one job, then exit")]
    Start(Box<supervisor::RunnerArgs>),
    /// Run one job for the runner supervisor: the job comes on stdin, events
    /// go to stdout (internal)
    #[command(hide = true)]
    Job,
    /// Print the version
    Version,
    /// Write the Markdown command reference (just cli-docs)
    #[command(name = "__docs", hide = true)]
    Docs(DocsArgs),
}

/// `hod-runner __docs`.
#[derive(Args)]
struct DocsArgs {
    /// Write the Markdown reference here
    #[arg(long, value_name = "FILE")]
    markdown: PathBuf,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let result = match cli.command {
        Cmd::Start(args) => supervisor::run(*args),
        Cmd::Job => job_process::run(),
        Cmd::Version => {
            println!("hod-runner {VERSION}");
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Docs(args) => std::fs::write(&args.markdown, markdown())
            .map(|()| ExitCode::SUCCESS)
            .map_err(|e| anyhow::anyhow!("{}: {e}", args.markdown.display())),
    };
    match result {
        Ok(code) => code,
        Err(e) => {
            eprintln!("hod-runner: {e:#}");
            ExitCode::FAILURE
        }
    }
}

/// The command reference: each visible command's help, in tree order.
fn markdown() -> String {
    let mut cmd = hide_env_values(Cli::command());
    cmd.build();
    let mut out = String::from(
        "---\ntitle: hod-runner command reference\ndescription: \"Every hod-runner command and its options, as hod-runner <command> --help prints them.\"\n---\n\n# hod-runner command reference\n\nThe same text as `hod-runner <command> --help`. `hod runner start` passes its arguments on to `hod-runner start`. `just cli-docs` generates this page from the command tree: don't edit it by hand.\n",
    );
    section(&cmd, "hod-runner", &mut out);
    out
}

/// Shows `[env: NAME]` without the value it has where the docs are made.
fn hide_env_values(cmd: clap::Command) -> clap::Command {
    cmd.mut_args(|a| a.hide_env_values(true))
        .mut_subcommands(hide_env_values)
}

fn section(cmd: &clap::Command, path: &str, out: &mut String) {
    let help = cmd.clone().render_long_help().to_string();
    let help: Vec<&str> = help.lines().map(str::trim_end).collect();
    out.push_str(&format!(
        "\n## {path}\n\n```text\n{}\n```\n",
        help.join("\n").trim_end()
    ));
    for sub in cmd.get_subcommands().filter(|s| !s.is_hide_set()) {
        if sub.get_name() == "help" {
            continue;
        }
        section(sub, &format!("{path} {}", sub.get_name()), out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_tree_is_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn committed_reference_is_current() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../docs/content/reference/runner.md"
        );
        let committed = std::fs::read_to_string(path).unwrap_or_default();
        assert!(
            committed == markdown(),
            "docs/content/reference/runner.md is out of date: run just cli-docs"
        );
    }
}
