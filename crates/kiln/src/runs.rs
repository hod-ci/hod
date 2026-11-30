//! `kiln runs` (`list`, `trigger`, `rerun`, `cancel`): a server's runs.

use std::process::ExitCode;

use clap::{Args, Subcommand};
use clap_complete::engine::ArgValueCandidates;
use kiln_api::{RerunJobs, RerunRequest, Run, RunPage, TriggerRun};
use time::OffsetDateTime;

use crate::api::{Api, ServerArgs};
use crate::context::Checkout;
use crate::logs::{LogsArgs, logs};
use crate::output::OutputArg;
use crate::output::{duration, job_state, run_state, table};
use crate::{Result, context};

/// `kiln runs`: with no subcommand, `kiln runs list`.
#[derive(Args)]
#[command(args_conflicts_with_subcommands = true)]
pub(crate) struct RunsCmd {
    #[command(subcommand)]
    sub: Option<RunsSub>,
    #[command(flatten)]
    list: RunsArgs,
    #[command(flatten)]
    server: ServerArgs,
}

#[derive(Subcommand)]
pub(crate) enum RunsSub {
    /// List recent runs: this checkout's project, or with --all the org's
    #[command(after_help = "Examples:
  kiln runs                              this project's runs
  kiln runs --all --branch main          the org's runs on main
  kiln runs list -o json | jq '.runs[0]'")]
    List(RunsArgs),
    /// Show a run's jobs and, for failed ones, the failing step
    #[command(after_help = "Examples:
  kiln view                 the newest run on this branch
  kiln view kiln#12 -o json")]
    View(crate::view::ViewArgs),
    /// Follow a run until it ends, then exit with its result
    #[command(after_help = "Examples:
  git push && kiln watch && ./deploy   follow the push's run; deploy if it passed
  kiln watch kiln#12                   follow run 12 of project kiln")]
    Watch(crate::view::WatchArgs),
    /// Print a run's job logs; -f follows them until the run ends
    #[command(after_help = "Examples:
  kiln logs --job test      the newest run on this branch, one job
  kiln logs kiln#12 -f      follow a run until it ends")]
    Logs(LogsArgs),
    /// Start a run: in a checkout, of HEAD on this branch
    #[command(after_help = "Examples:
  kiln runs trigger && kiln watch
  kiln runs trigger --repo https://github.com/acme/app --sha <full SHA> --ref main")]
    Trigger(TriggerArgs),
    /// Rerun an ended run's failed jobs, or all of them, as its next attempt
    Rerun(RerunArgs),
    /// Cancel a run
    Cancel(RunArg),
}

/// Runs `kiln runs`.
pub(crate) fn runs_cmd(cmd: RunsCmd) -> Result<ExitCode> {
    let server = &cmd.server;
    match cmd.sub {
        None => runs(cmd.list, server),
        Some(RunsSub::List(args)) => runs(args, server),
        Some(RunsSub::View(args)) => crate::view::view(args, server),
        Some(RunsSub::Watch(args)) => crate::view::watch(args, server),
        Some(RunsSub::Logs(args)) => logs(args, server),
        Some(RunsSub::Trigger(args)) => trigger(args, server),
        Some(RunsSub::Rerun(args)) => rerun(args, server),
        Some(RunsSub::Cancel(args)) => cancel(args, server),
    }
}

/// `kiln runs trigger`.
#[derive(Args)]
pub(crate) struct TriggerArgs {
    /// Repository URL, for example https://github.com/acme/app [default:
    /// this checkout's origin]
    #[arg(long)]
    repo: Option<String>,
    /// Full commit SHA to build [default: this checkout's HEAD]
    #[arg(long)]
    sha: Option<String>,
    /// Branch or tag the run is for (main, refs/tags/v1.0) [default: this
    /// checkout's branch; with --repo, the repository's default branch]
    #[arg(long = "ref", value_name = "REF")]
    git_ref: Option<String>,
    #[command(flatten)]
    output: OutputArg,
}

/// Starts a manual run and prints it. In a checkout, the repository,
/// commit and branch come from git.
pub(crate) fn trigger(args: TriggerArgs, server: &ServerArgs) -> Result<ExitCode> {
    let (repo_url, sha, git_ref) = match (args.repo, args.sha) {
        (Some(repo), Some(sha)) => (repo, sha, args.git_ref.unwrap_or_default()),
        (repo, sha) => {
            let repo_given = repo.is_some();
            let checkout = Checkout::here()?.ok_or(
                "not in a git checkout: pass --repo and --sha, for example --repo https://github.com/acme/app --sha <full SHA>",
            ).map_err(anyhow::Error::msg)?;
            let repo = match repo {
                Some(r) => r,
                None => checkout.remote_url()?.to_string(),
            };
            let sha = match sha {
                Some(s) => s,
                None => {
                    if !checkout.head_is_pushed() {
                        eprintln!(
                            "warning: HEAD isn't on any remote branch, so the server may not find it; git push first"
                        );
                    }
                    checkout
                        .head
                        .clone()
                        .ok_or_else(|| anyhow::anyhow!("this checkout has no commits"))?
                }
            };
            // With --repo, the checkout's branch may not be that
            // repository's: the server takes its default branch.
            let branch = if repo_given {
                None
            } else {
                checkout.branch.clone()
            };
            let git_ref = args.git_ref.or(branch).unwrap_or_default();
            (repo, sha, git_ref)
        }
    };
    let api = Api::new(server)?;
    let org = api.org()?;
    let run: Run = api.send(api.post(&format!("/orgs/{org}/runs")).json(&TriggerRun {
        repo_url,
        sha,
        git_ref,
    }))?;
    args.output.print(&run, || show_run(&run))?;
    if args.output.is_table() {
        eprintln!("follow it with: kiln watch {}#{}", run.project, run.number);
    }
    Ok(ExitCode::SUCCESS)
}

/// `kiln runs list`.
#[derive(Args)]
pub(crate) struct RunsArgs {
    /// Only this project's runs [default: this checkout's project]
    #[arg(
        long,
        conflicts_with = "all",
        add = ArgValueCandidates::new(crate::complete::projects)
    )]
    project: Option<String>,
    /// The whole org's runs, not only this checkout's project
    #[arg(long)]
    all: bool,
    /// Only runs for this branch, or a full ref such as refs/tags/v1.0
    #[arg(long, value_name = "BRANCH")]
    branch: Option<String>,
    /// How many runs to show, newest first
    #[arg(long, default_value_t = 20)]
    limit: u32,
    #[command(flatten)]
    output: OutputArg,
}

/// Lists recent runs.
pub(crate) fn runs(args: RunsArgs, server: &ServerArgs) -> Result<ExitCode> {
    let api = Api::new(server)?;
    let org = api.org()?;
    let project = if args.all {
        None
    } else {
        context::project(&api, &org, args.project.as_deref())?
    };
    let mut query = vec![("limit", args.limit.to_string())];
    if let Some(p) = &project {
        query.push(("project", p.clone()));
    }
    if let Some(b) = &args.branch {
        query.push(("ref", b.clone()));
    }
    let page: RunPage = api.send(api.get(&format!("/orgs/{org}/runs")).query(&query))?;
    args.output
        .print(&page, || show_runs(&page.runs, OffsetDateTime::now_utc()))?;
    Ok(ExitCode::SUCCESS)
}

/// A run named on the command line: `<project>#<number>`.
#[derive(Args)]
pub(crate) struct RunArg {
    /// The run, as <project>#<number>, for example kiln#12 [default: the
    /// newest run on this checkout's branch; outside a checkout, a picker]
    #[arg(
        value_name = "PROJECT#NUMBER",
        value_parser = parse_run,
        add = ArgValueCandidates::new(crate::complete::runs)
    )]
    pub(crate) run: Option<(String, i64)>,
}

pub(crate) fn parse_run(s: &str) -> std::result::Result<(String, i64), String> {
    let (project, number) = s
        .rsplit_once('#')
        .ok_or_else(|| format!("{s:?}: want <project>#<number>, for example kiln#12"))?;
    let number = number
        .parse()
        .map_err(|_| format!("{s:?}: {number:?} is not a run number"))?;
    if !kiln_api::is_valid_name(project) {
        return Err(format!("{s:?}: {project:?} is not a project name"));
    }
    Ok((project.to_string(), number))
}

/// `kiln runs cancel`.
pub(crate) fn cancel(args: RunArg, server: &ServerArgs) -> Result<ExitCode> {
    let api = Api::new(server)?;
    let org = api.org()?;
    let (project, number) = &context::run_or_newest(&api, &org, args.run)?;
    let run: Run = api.send(api.post(&format!(
        "/orgs/{org}/projects/{project}/runs/{number}/cancel"
    )))?;
    print!("{}", show_run(&run));
    Ok(ExitCode::SUCCESS)
}

/// `kiln runs rerun`.
#[derive(Args)]
pub(crate) struct RerunArgs {
    #[command(flatten)]
    run: RunArg,
    /// Rerun every job, not only the ones that didn't succeed and the jobs
    /// that need them
    #[arg(long)]
    all: bool,
}

/// Reruns an ended run's failed jobs (or all) and prints the run.
pub(crate) fn rerun(args: RerunArgs, server: &ServerArgs) -> Result<ExitCode> {
    let api = Api::new(server)?;
    let org = api.org()?;
    let (project, number) = &context::run_or_newest(&api, &org, args.run.run)?;
    let jobs = if args.all {
        RerunJobs::All
    } else {
        RerunJobs::Failed
    };
    let run: Run = api.send(
        api.post(&format!(
            "/orgs/{org}/projects/{project}/runs/{number}/rerun"
        ))
        .json(&RerunRequest { jobs }),
    )?;
    print!("{}", show_run(&run));
    Ok(ExitCode::SUCCESS)
}

/// Runs as a table, for people. `now` is for the ages.
pub(crate) fn show_runs(runs: &[Run], now: OffsetDateTime) -> String {
    if runs.is_empty() {
        return "no runs\n".into();
    }
    let rows: Vec<[String; 6]> = runs
        .iter()
        .map(|r| {
            let git_ref = r
                .git_ref
                .strip_prefix("refs/heads/")
                .or_else(|| r.git_ref.strip_prefix("refs/tags/"))
                .unwrap_or(&r.git_ref);
            let took = match (r.started_at, r.finished_at) {
                (Some(s), Some(f)) => duration(f - s),
                (Some(s), None) => format!("{}…", duration(now - s)),
                _ => "-".into(),
            };
            [
                format!("{}#{}", r.project, r.number),
                run_state(r),
                git_ref.to_string(),
                r.sha[..r.sha.len().min(12)].to_string(),
                format!("{} ago", duration(now - r.created_at)),
                took,
            ]
        })
        .collect();
    table(["RUN", "STATUS", "REF", "COMMIT", "CREATED", "TOOK"], &rows)
}

/// A run and its jobs, for people.
pub(crate) fn show_run(run: &Run) -> String {
    let short = &run.sha[..run.sha.len().min(12)];
    let attempt = if run.attempt > 1 {
        format!(", attempt {}", run.attempt)
    } else {
        String::new()
    };
    let mut out = format!(
        "run {} #{} {}: {} at {} ({}{attempt})\n  id {}\n",
        run.project,
        run.number,
        run_state(run),
        run.git_ref,
        short,
        run.trigger,
        run.id
    );
    let width = run.jobs.iter().map(|j| j.name.len()).max().unwrap_or(0);
    for j in &run.jobs {
        let why = match j.reason_code {
            Some(code) => format!("{} ({code})", j.reason),
            None => j.reason.clone(),
        };
        let line = format!("  {:width$}  {:9} {}", j.name, job_state(j), why.trim());
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests;
