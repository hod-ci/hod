//! `hod run` (`list`, `trigger`, `rerun`, `cancel`): a server's runs.

use std::process::ExitCode;

use clap::{Args, Subcommand};
use clap_complete::engine::ArgValueCandidates;
use hod_api::{ProjectList, RerunJobs, RerunRequest, Run, RunPage, TriggerRun};
use time::OffsetDateTime;

use crate::api::{Api, ServerArgs};
use crate::context::{Checkout, short_ref, short_sha};
use crate::logs::{LogsArgs, logs};
use crate::output::OutputArg;
use crate::output::{duration, job_state, job_why, run_state, table};
use crate::{Result, context};

/// `hod run`'s commands.
#[derive(Subcommand)]
pub(crate) enum RunsSub {
    /// List recent runs: this checkout's project, or with --all the org's
    #[command(after_help = "Examples:
  hod run list                         this project's runs
  hod run list --all --branch main     the org's runs on main
  hod run list -o json | jq '.runs[0]'")]
    List(RunsArgs),
    /// Show a run's jobs and, for failed ones, the failing step
    #[command(after_help = "Examples:
  hod view                 the newest run on this branch
  hod view hod#12 -o json")]
    View(crate::view::ViewArgs),
    /// Follow a run until it ends, then exit with its result
    #[command(after_help = "Examples:
  git push && hod watch && ./deploy   follow the push's run; deploy if it passed
  hod watch hod#12                    follow run 12 of project hod")]
    Watch(crate::view::WatchArgs),
    /// Print a run's job logs; -f follows them until the run ends
    #[command(after_help = "Examples:
  hod logs --job test      the newest run on this branch, one job
  hod logs hod#12 -f       follow a run until it ends")]
    Logs(LogsArgs),
    /// Start a run: in a checkout, of HEAD on this branch
    #[command(after_help = "Examples:
  hod run trigger && hod watch
  hod run trigger --repo https://github.com/acme/app --ref main")]
    Trigger(TriggerArgs),
    /// Rerun an ended run's failed jobs, or all of them, as its next attempt
    Rerun(RerunArgs),
    /// Cancel a run
    Cancel(RunArg),
}

/// Runs `hod run`.
pub(crate) fn runs_cmd(cmd: RunsSub, server: &ServerArgs) -> Result<ExitCode> {
    match cmd {
        RunsSub::List(args) => runs(args, server),
        RunsSub::View(args) => crate::view::view(args, server),
        RunsSub::Watch(args) => crate::view::watch(args, server),
        RunsSub::Logs(args) => logs(args, server),
        RunsSub::Trigger(args) => trigger(args, server),
        RunsSub::Rerun(args) => rerun(args, server),
        RunsSub::Cancel(args) => cancel(args, server),
    }
}

/// `hod run trigger`.
#[derive(Args)]
pub(crate) struct TriggerArgs {
    /// Repository URL, for example https://github.com/acme/app [default:
    /// this checkout's origin]
    #[arg(long)]
    repo: Option<String>,
    /// Full commit SHA to build: the ref's current tip, or the server
    /// refuses the run [default: this checkout's HEAD; with --repo, or a
    /// --ref other than this checkout's branch, the ref's tip]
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
/// commit and branch come from git: the run is of the remote's project, by
/// name, so it follows the repository through renames (ADR-0023); a
/// repository's first run names it by URL.
pub(crate) fn trigger(args: TriggerArgs, server: &ServerArgs) -> Result<ExitCode> {
    let api = Api::new(server)?;
    let org = api.org()?;
    let (repo_url, sha, git_ref) = match (args.repo, args.sha) {
        // The server takes the ref's tip for an empty SHA.
        (Some(repo), sha) => (
            repo,
            sha.unwrap_or_default(),
            args.git_ref.unwrap_or_default(),
        ),
        (None, sha) => {
            let checkout = Checkout::here()?.ok_or_else(|| {
                anyhow::anyhow!(
                    "not in a git checkout: pass --repo, for example --repo https://github.com/acme/app --ref main"
                )
            })?;
            let repo = checkout.remote_url()?.to_string();
            // Another ref than the checkout's branch: its tip, which the
            // server takes for an empty SHA. HEAD wouldn't be it.
            let other_ref = args.git_ref.as_ref().is_some_and(|r| {
                checkout.branch.as_deref() != Some(r.strip_prefix("refs/heads/").unwrap_or(r))
            });
            let sha = match sha {
                Some(s) => s,
                None if other_ref => String::new(),
                None => {
                    if !checkout.head_is_pushed() {
                        eprintln!(
                            "warning: HEAD isn't on any remote branch, so the server can't run it; git push first"
                        );
                    }
                    checkout
                        .head
                        .clone()
                        .ok_or_else(|| anyhow::anyhow!("this checkout has no commits"))?
                }
            };
            let git_ref = args
                .git_ref
                .or_else(|| checkout.branch.clone())
                .unwrap_or_default();
            (repo, sha, git_ref)
        }
    };
    let list: ProjectList = api.send(
        api.get(&format!("/orgs/{org}/projects"))
            .query(&[("repo", &repo_url)]),
    )?;
    let (repo_url, project) = match list.projects.into_iter().next() {
        Some(p) => (String::new(), p.name),
        None => (repo_url, String::new()),
    };
    let run: Run = api.send(api.post(&format!("/orgs/{org}/runs")).json(&TriggerRun {
        repo_url,
        project,
        sha,
        git_ref,
    }))?;
    args.output.print(&run, || show_run(&run))?;
    if args.output.is_table() {
        eprintln!("follow it with: hod watch {}#{}", run.project, run.number);
    }
    Ok(ExitCode::SUCCESS)
}

/// `hod run list`.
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
    /// The run, as <project>#<number>, for example hod#12 [default: the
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
        .ok_or_else(|| format!("{s:?}: want <project>#<number>, for example hod#12"))?;
    let number = number
        .parse()
        .map_err(|_| format!("{s:?}: {number:?} is not a run number"))?;
    if !hod_api::is_valid_name(project) {
        return Err(format!("{s:?}: {project:?} is not a project name"));
    }
    Ok((project.to_string(), number))
}

/// `hod run cancel`.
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

/// `hod run rerun`.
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
            let git_ref = short_ref(&r.git_ref);
            let took = match (r.started_at, r.finished_at) {
                (Some(s), Some(f)) => duration(f - s),
                (Some(s), None) => format!("{}…", duration(now - s)),
                _ => "-".into(),
            };
            [
                format!("{}#{}", r.project, r.number),
                run_state(r),
                git_ref.to_string(),
                short_sha(&r.sha).to_string(),
                format!("{} ago", duration(now - r.created_at)),
                took,
            ]
        })
        .collect();
    table(["RUN", "STATUS", "REF", "COMMIT", "CREATED", "TOOK"], &rows)
}

/// A run and its jobs, for people.
pub(crate) fn show_run(run: &Run) -> String {
    let short = short_sha(&run.sha);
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
        let why = job_why(j);
        let line = format!("  {:width$}  {:9} {}", j.name, job_state(j), why.trim());
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests;
