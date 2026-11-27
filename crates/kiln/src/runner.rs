//! `kiln runner`: start a runner and manage registration tokens (ADR-0007).
//!
//! The runner is a binary of its own, `kiln-runner`. `kiln runner start`
//! finds it, adds the server and the TLS settings this CLI resolved (the
//! flags, or what `kiln login` saved), and hands over to it with `exec`, so
//! it owns the process: its signals, its exit code, and its PID for
//! systemd or Docker.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Args, Subcommand};

use crate::Result;
use crate::api::{Server, ServerArgs};

mod install;

use install::{Consent, RUNNER};

/// `kiln runner`.
#[derive(Subcommand)]
pub(crate) enum RunnerCmd {
    /// Run jobs for a Kiln server with kiln-runner (needs KILN_RUNNER_TOKEN
    /// to register)
    #[command(
        disable_help_flag = true,
        after_help = "Arguments after `start` go to `kiln-runner start`; `kiln runner start --help` lists them. Without kiln-runner on PATH, this installs the server's own build first: it asks on a terminal, and elsewhere needs `kiln runner install` or KILN_RUNNER_INSTALL=yes.

Examples:
  KILN_RUNNER_TOKEN=kreg_… kiln runner start --server https://ci.example.com
  kiln runner start --labels linux,amd64,gpu --slots 2
  kiln runner start --ephemeral          take one job, then exit"
    )]
    Start(StartArgs),
    /// Install the server's own kiln-runner for this machine, for `kiln
    /// runner start`
    Install,
    /// Create, list and revoke runner registration tokens
    Tokens(crate::runner_tokens::RunnerTokensArgs),
}

/// `kiln runner start`.
#[derive(Args)]
pub(crate) struct StartArgs {
    /// Arguments for `kiln-runner start`, such as --labels, --slots and
    /// --ephemeral
    #[arg(
        trailing_var_arg = true,
        allow_hyphen_values = true,
        value_name = "ARGS"
    )]
    args: Vec<String>,
}

pub(crate) fn run(cmd: RunnerCmd, server: &ServerArgs) -> Result<ExitCode> {
    match cmd {
        RunnerCmd::Tokens(args) => crate::runner_tokens::runner_tokens(args, server),
        RunnerCmd::Start(args) => start(args, server),
        RunnerCmd::Install => {
            let found = install::ensure(&server.resolve_without_token()?, Consent::Given)?;
            println!("{}", found.path.display());
            Ok(ExitCode::SUCCESS)
        }
    }
}

fn start(args: StartArgs, server: &ServerArgs) -> Result<ExitCode> {
    let (server, rest) = server_flags(server, args.args)?;
    if rest.iter().any(|a| a == "--help" || a == "-h") {
        // Offline: help never installs anything.
        let Some(bin) = install::find_local() else {
            stub_help()?;
            return Ok(ExitCode::SUCCESS);
        };
        return exec(&bin, ["start".to_string(), "--help".to_string()]);
    }
    // The URL and its TLS settings together: a server `kiln login` saved
    // keeps its --ca-cert and --insecure-http.
    let server = server.resolve_without_token()?;
    let found = install::ensure(&server, Consent::Ask)?;
    exec(&found.path, runner_args(&server, rest))
}

/// `kiln-runner start`'s arguments: the server and its TLS settings as this
/// CLI resolved them, then the user's.
fn runner_args(server: &Server, rest: Vec<String>) -> Vec<String> {
    let mut argv = vec![
        "start".to_string(),
        "--server".to_string(),
        server.url.clone(),
    ];
    if let Some(ca) = &server.tls.ca_cert {
        argv.push("--ca-cert".into());
        argv.push(ca.to_string_lossy().into_owned());
    }
    if server.tls.insecure_http {
        argv.push("--insecure-http".into());
    }
    argv.extend(rest);
    argv
}

/// Takes `--server`, `--ca-cert` and `--insecure-http` out of the arguments
/// for kiln-runner: clap parses the global flags only before the first
/// argument it doesn't know, and everything after that comes here.
fn server_flags(server: &ServerArgs, args: Vec<String>) -> Result<(ServerArgs, Vec<String>)> {
    let mut server = server.clone();
    let mut rest = Vec::new();
    let mut it = args.into_iter();
    while let Some(arg) = it.next() {
        if arg == "--" {
            rest.push(arg);
            rest.extend(it.by_ref());
            break;
        }
        let (name, inline) = match arg.split_once('=') {
            Some((n, v)) => (n.to_string(), Some(v.to_string())),
            None => (arg.clone(), None),
        };
        match name.as_str() {
            "--server" | "--ca-cert" => {
                let value = match inline {
                    Some(v) => v,
                    None => it
                        .next()
                        .ok_or_else(|| anyhow::anyhow!("{name} needs a value"))?,
                };
                if name == "--server" {
                    server.server = Some(value);
                } else {
                    server.tls.ca_cert = Some(PathBuf::from(value));
                }
            }
            "--insecure-http" if inline.is_none() => server.tls.insecure_http = true,
            _ => rest.push(arg),
        }
    }
    Ok((server, rest))
}

/// `kiln runner start --help` without a runner: this command's own help.
fn stub_help() -> Result<()> {
    let mut cmd = crate::cli_command();
    cmd.build();
    let start = cmd
        .find_subcommand_mut("runner")
        .and_then(|r| r.find_subcommand_mut("start"))
        .ok_or_else(|| anyhow::anyhow!("no runner start command"))?;
    print!("{}", start.render_long_help());
    println!(
        "\n{RUNNER} isn't installed, so its own options aren't listed: `kiln runner install` installs it."
    );
    Ok(())
}

/// Hands over to `bin`: on success this never returns.
fn exec(bin: &Path, argv: impl IntoIterator<Item = String>) -> Result<ExitCode> {
    use std::os::unix::process::CommandExt;
    let err = std::process::Command::new(bin).args(argv).exec();
    Err(anyhow::anyhow!("{}: {err}", bin.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn split(args: &[&str]) -> (ServerArgs, Vec<String>) {
        server_flags(
            &ServerArgs::default(),
            args.iter().map(ToString::to_string).collect(),
        )
        .unwrap()
    }

    #[test]
    fn server_flags_after_runner_flags_are_taken() {
        let (s, rest) = split(&[
            "--labels",
            "gpu",
            "--server",
            "https://ci.example.com",
            "--ca-cert=/ca.pem",
            "--insecure-http",
            "--slots",
            "2",
        ]);
        assert_eq!(s.server.as_deref(), Some("https://ci.example.com"));
        assert_eq!(s.tls.ca_cert, Some(PathBuf::from("/ca.pem")));
        assert!(s.tls.insecure_http);
        assert_eq!(rest, ["--labels", "gpu", "--slots", "2"]);
    }

    #[test]
    fn arguments_after_a_double_dash_are_kept() {
        let (s, rest) = split(&["--name", "a", "--", "--server", "x"]);
        assert_eq!(s.server, None);
        assert_eq!(rest, ["--name", "a", "--", "--server", "x"]);
    }

    #[test]
    fn a_flag_without_its_value_is_an_error() {
        assert!(server_flags(&ServerArgs::default(), vec!["--server".into()]).is_err());
    }
}
