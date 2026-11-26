//! Shell completion (docs/design/cli.md, phase A): commands and flags from
//! the command tree, and run numbers, job names and projects from the
//! server. It uses clap_complete's dynamic engine (`unstable-dynamic`,
//! pinned exactly in Cargo.toml): the shell calls `COMPLETE=<shell> kiln`
//! at startup for its glue, and `kiln` itself on every TAB, so the glue
//! always matches the binary.
//!
//! Values come from the server in `KILN_SERVER` or the one `kiln login`
//! saved (flags on the line being completed aren't seen), within a second;
//! if anything fails there are just no values. Completion never prompts.

use std::process::ExitCode;
use std::sync::mpsc;
use std::time::Duration;

use clap::{Args, FromArgMatches, ValueEnum};
use clap_complete::engine::CompletionCandidate;
use time::OffsetDateTime;

use crate::Result;
use crate::api::{Api, ServerArgs};
use crate::context::{self, Checkout, short_ref};
use crate::output::{duration, run_state};

/// How long completion waits for the server.
const TIMEOUT: Duration = Duration::from_secs(1);

/// [`TIMEOUT`], or `KILN_COMPLETE_TIMEOUT_MS`: only tests set it, since a
/// loaded test machine can take longer than a second.
fn timeout() -> Duration {
    std::env::var("KILN_COMPLETE_TIMEOUT_MS")
        .ok()
        .and_then(|ms| ms.parse().ok())
        .map_or(TIMEOUT, Duration::from_millis)
}

/// `kiln completion`.
#[derive(Args)]
pub(crate) struct CompletionArgs {
    /// The shell
    #[arg(value_enum)]
    shell: Shell,
}

#[derive(Clone, Copy, ValueEnum)]
enum Shell {
    Bash,
    Zsh,
    Fish,
    Elvish,
    Powershell,
}

/// Prints the line that turns completion on, and where it goes.
pub(crate) fn completion(args: CompletionArgs) -> Result<ExitCode> {
    let (line, rc) = match args.shell {
        Shell::Bash => ("source <(COMPLETE=bash kiln)", "~/.bashrc"),
        Shell::Zsh => ("source <(COMPLETE=zsh kiln)", "~/.zshrc"),
        Shell::Fish => ("COMPLETE=fish kiln | source", "~/.config/fish/config.fish"),
        Shell::Elvish => (
            "eval (E:COMPLETE=elvish kiln | slurp)",
            "~/.config/elvish/rc.elv",
        ),
        Shell::Powershell => (
            "$env:COMPLETE = \"powershell\"; kiln | Out-String | Invoke-Expression; Remove-Item Env:\\COMPLETE",
            "$PROFILE",
        ),
    };
    println!("{line}");
    eprintln!(
        "add that line to {rc}; it loads completions that match the kiln you run, upgrades included"
    );
    Ok(ExitCode::SUCCESS)
}

/// Recent runs, as `project#number`: this checkout's project's, else the
/// org's.
pub(crate) fn runs() -> Vec<CompletionCandidate> {
    within(|| {
        let (api, org) = api()?;
        let project = context::project(&api, &org, None).unwrap_or(None);
        let now = OffsetDateTime::now_utc();
        Ok(
            context::runs(&api, &org, project.as_deref(), None, None, 30)?
                .into_iter()
                .enumerate()
                .map(|(i, r)| {
                    let help = format!(
                        "{} · {} · {} ago",
                        run_state(&r),
                        short_ref(&r.git_ref),
                        duration(now - r.created_at)
                    );
                    CompletionCandidate::new(format!("{}#{}", r.project, r.number))
                        .help(Some(help.into()))
                        .display_order(Some(i))
                })
                .collect(),
        )
    })
}

/// The jobs of the newest run on this checkout's branch.
pub(crate) fn jobs() -> Vec<CompletionCandidate> {
    within(|| {
        let (api, org) = api()?;
        let Some(checkout) = Checkout::here()? else {
            return Ok(Vec::new());
        };
        let project = context::project_of(&api, &org, checkout.remote_url()?)?;
        let Some(r) = context::runs(
            &api,
            &org,
            Some(&project),
            checkout.branch.as_deref(),
            None,
            1,
        )?
        .into_iter()
        .next() else {
            return Ok(Vec::new());
        };
        let run: kiln_api::Run = api.send(api.get(&format!(
            "/orgs/{org}/projects/{}/runs/{}",
            r.project, r.number
        )))?;
        // A matrix's job key, for all its instances, then each job.
        let mut out: Vec<CompletionCandidate> = Vec::new();
        let mut keys: Vec<&str> = Vec::new();
        for j in &run.jobs {
            if let Some(key) = j.matrix_of.as_deref()
                && !keys.contains(&key)
            {
                keys.push(key);
                out.push(CompletionCandidate::new(key).help(Some("every instance".into())));
            }
            out.push(
                CompletionCandidate::new(&j.name).help(Some(crate::output::job_state(j).into())),
            );
        }
        Ok(out)
    })
}

/// The org's projects.
pub(crate) fn projects() -> Vec<CompletionCandidate> {
    within(|| {
        let (api, org) = api()?;
        let list: kiln_api::ProjectList = api.send(api.get(&format!("/orgs/{org}/projects")))?;
        Ok(list
            .projects
            .into_iter()
            .map(|p| CompletionCandidate::new(p.name).help(Some(p.repo_url.into())))
            .collect())
    })
}

/// The schedules of this checkout's project, or the org's.
pub(crate) fn schedules() -> Vec<CompletionCandidate> {
    within(|| {
        let (api, org) = api()?;
        let mut req = api.get(&format!("/orgs/{org}/schedules"));
        if let Some(p) = context::project(&api, &org, None)? {
            req = req.query(&[("project", p)]);
        }
        let list: kiln_api::ScheduleList = api.send(req)?;
        Ok(list
            .schedules
            .into_iter()
            .map(|s| CompletionCandidate::new(s.name).help(Some(s.cron.into())))
            .collect())
    })
}

/// The secrets this checkout's project sees, or the org's.
pub(crate) fn secrets() -> Vec<CompletionCandidate> {
    within(|| {
        let (api, org) = api()?;
        let mut req = api.get(&format!("/orgs/{org}/secrets"));
        if let Some(p) = context::project(&api, &org, None)? {
            req = req.query(&[("project", p)]);
        }
        let list: kiln_api::SecretList = api.send(req)?;
        let mut names: Vec<String> = list.secrets.into_iter().map(|s| s.name).collect();
        // An org-wide secret and a project's of the same name aren't
        // next to each other in the list.
        names.sort_unstable();
        names.dedup();
        Ok(names.into_iter().map(CompletionCandidate::new).collect())
    })
}

/// The server from the environment or `kiln login`, and its org. The line
/// being completed isn't parsed, so clap reads the server flags from their
/// variables alone, as it would for a real command.
fn api() -> Result<(Api, String)> {
    let cmd = ServerArgs::augment_args(clap::Command::new("kiln").no_binary_name(true));
    let matches = cmd.try_get_matches_from(std::iter::empty::<&str>())?;
    let args = ServerArgs::from_arg_matches(&matches)?;
    let api = Api::new(&args)?;
    let org = api.org()?;
    Ok((api, org))
}

/// `f`'s candidates, or none if it fails or takes longer than [`timeout`].
fn within(
    f: impl FnOnce() -> Result<Vec<CompletionCandidate>> + Send + 'static,
) -> Vec<CompletionCandidate> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(f().unwrap_or_default());
    });
    rx.recv_timeout(timeout()).unwrap_or_default()
}
