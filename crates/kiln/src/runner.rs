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
use crate::api::ServerArgs;

/// The runner's binary name.
const RUNNER: &str = "kiln-runner";

/// `kiln runner`.
#[derive(Subcommand)]
pub(crate) enum RunnerCmd {
    /// Run jobs for a Kiln server with kiln-runner (needs KILN_RUNNER_TOKEN
    /// to register)
    #[command(
        disable_help_flag = true,
        after_help = "Arguments after `start` go to `kiln-runner start`; `kiln runner start --help` lists them.

Examples:
  KILN_RUNNER_TOKEN=kreg_… kiln runner start --server https://ci.example.com
  kiln runner start --labels linux,amd64,gpu --slots 2
  kiln runner start --ephemeral          take one job, then exit"
    )]
    Start(StartArgs),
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
    }
}

fn start(args: StartArgs, server: &ServerArgs) -> Result<ExitCode> {
    let (server, rest) = server_flags(server, args.args)?;
    let help = rest.iter().any(|a| a == "--help" || a == "-h");
    let Some(bin) = find_runner() else {
        if help {
            stub_help()?;
            return Ok(ExitCode::SUCCESS);
        }
        return Err(not_installed().into());
    };
    if help {
        return exec(&bin, ["start".to_string(), "--help".to_string()]);
    }
    exec(&bin, runner_args(&server, rest)?)
}

/// `kiln-runner start`'s arguments: the server and its TLS settings as this
/// CLI resolved them, then the user's.
fn runner_args(server: &ServerArgs, rest: Vec<String>) -> Result<Vec<String>> {
    // The URL and its TLS settings together: a server `kiln login` saved
    // keeps its --ca-cert and --insecure-http.
    let resolved = server.resolve_without_token()?;
    let mut argv = vec!["start".to_string(), "--server".to_string(), resolved.url];
    if let Some(ca) = resolved.tls.ca_cert {
        argv.push("--ca-cert".into());
        argv.push(ca.to_string_lossy().into_owned());
    }
    if resolved.tls.insecure_http {
        argv.push("--insecure-http".into());
    }
    argv.extend(rest);
    Ok(argv)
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
                    None => it.next().ok_or_else(|| format!("{name} needs a value"))?,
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

/// The installed runner: `KILN_RUNNER_BIN`, else `kiln-runner` on `PATH`.
fn find_runner() -> Option<PathBuf> {
    if let Some(bin) = std::env::var_os("KILN_RUNNER_BIN").filter(|b| !b.is_empty()) {
        return Some(PathBuf::from(bin));
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(RUNNER))
        .find(|p| is_executable(p))
}

fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

fn not_installed() -> String {
    format!(
        "{RUNNER} isn't installed: put it on PATH (it's in the release archives and the kiln image), or point KILN_RUNNER_BIN at it"
    )
}

/// `kiln runner start --help` without a runner: this command's own help.
fn stub_help() -> Result<()> {
    let mut cmd = crate::cli_command();
    cmd.build();
    let start = cmd
        .find_subcommand_mut("runner")
        .and_then(|r| r.find_subcommand_mut("start"))
        .ok_or("no runner start command")?;
    print!("{}", start.render_long_help());
    println!("\n{}", not_installed());
    Ok(())
}

/// Hands over to `bin`: on success this never returns.
fn exec(bin: &Path, argv: impl IntoIterator<Item = String>) -> Result<ExitCode> {
    use std::os::unix::process::CommandExt;
    let err = std::process::Command::new(bin).args(argv).exec();
    Err(format!("{}: {err}", bin.display()).into())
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
