//! Commands that talk to a Kiln server's REST API (docs/design/rest-api.md):
//! `kiln runs` (`list`, `logs`, `trigger`, `rerun`, `cancel`), `kiln logs`,
//! `kiln webhooks deliveries` and `kiln runner tokens`. They need the
//! server's URL (the global `--server`, or `KILN_SERVER`) and the admin
//! token (`KILN_TOKEN`; never a flag, so it doesn't show up in `ps`).

use std::collections::HashMap;
use std::io::Write;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use clap::{Args, Subcommand};
use kiln_api::{
    CreateRunnerToken, Delivery, DeliveryList, Job, JobStatus, LOG_END_EVENT, LOG_EVENT, LogText,
    PREFIX, Problem, RerunJobs, RerunRequest, Run, RunPage, RunResult, RunStatus, RunnerToken,
    RunnerTokenList, ServerInfo, TriggerRun,
};
use reqwest::blocking::{Client, RequestBuilder, Response};
use time::OffsetDateTime;

use crate::Result;

/// Where the server is, and which org to use: global flags, for every
/// command that talks to a server.
#[derive(Args, Clone, Default)]
pub(crate) struct ServerArgs {
    /// Kiln server URL
    #[arg(
        long,
        env = "KILN_SERVER",
        global = true,
        value_name = "URL",
        help_heading = "Server options"
    )]
    pub(crate) server: Option<String>,
    /// Org [default: the server's org]
    #[arg(long, env = "KILN_ORG", global = true, help_heading = "Server options")]
    pub(crate) org: Option<String>,
    #[command(flatten)]
    pub(crate) tls: crate::tls::TlsArgs,
}

impl ServerArgs {
    /// The server's URL, without a trailing slash.
    pub(crate) fn url(&self) -> Result<String> {
        match self.server.as_deref().filter(|s| !s.is_empty()) {
            Some(s) => Ok(s.trim_end_matches('/').to_string()),
            None => Err("no server: pass --server or set KILN_SERVER".into()),
        }
    }
}

/// `kiln runs`: with no subcommand, `kiln runs list`.
#[derive(Args)]
#[command(args_conflicts_with_subcommands = true)]
pub(crate) struct RunsCmd {
    #[command(subcommand)]
    sub: Option<RunsSub>,
    #[command(flatten)]
    list: RunsArgs,
}

#[derive(Subcommand)]
enum RunsSub {
    /// List recent runs
    List(RunsArgs),
    /// Print a run's job logs; -f follows them until the run ends
    Logs(LogsArgs),
    /// Start a run
    Trigger(TriggerArgs),
    /// Rerun an ended run's failed jobs, or all of them, as its next attempt
    Rerun(RerunArgs),
    /// Cancel a run
    Cancel(RunArg),
}

/// Runs `kiln runs`.
pub(crate) fn runs_cmd(cmd: RunsCmd, server: &ServerArgs) -> Result<ExitCode> {
    match cmd.sub {
        None => runs(cmd.list, server),
        Some(RunsSub::List(args)) => runs(args, server),
        Some(RunsSub::Logs(args)) => logs(args, server),
        Some(RunsSub::Trigger(args)) => trigger(args, server),
        Some(RunsSub::Rerun(args)) => rerun(args, server),
        Some(RunsSub::Cancel(args)) => cancel(args, server),
    }
}

/// `kiln webhooks`.
#[derive(Subcommand)]
pub(crate) enum WebhooksCmd {
    /// List the webhook deliveries the server received, and what each did
    Deliveries(DeliveriesArgs),
}

/// Runs `kiln webhooks`.
pub(crate) fn webhooks(cmd: WebhooksCmd, server: &ServerArgs) -> Result<ExitCode> {
    match cmd {
        WebhooksCmd::Deliveries(args) => deliveries(args, server),
    }
}

/// `kiln runs trigger`.
#[derive(Args)]
pub(crate) struct TriggerArgs {
    /// Repository URL, for example https://github.com/acme/app
    #[arg(long)]
    repo: String,
    /// Full commit SHA to build
    #[arg(long)]
    sha: String,
    /// Branch or tag the run is for (main, refs/tags/v1.0) [default: the
    /// repository's default branch]
    #[arg(long = "ref", value_name = "REF")]
    git_ref: Option<String>,
}

/// Starts a manual run and prints it.
fn trigger(args: TriggerArgs, server: &ServerArgs) -> Result<ExitCode> {
    let api = Api::new(server)?;
    let org = api.org(server)?;
    let run: Run = api.send(api.post(&format!("/orgs/{org}/runs")).json(&TriggerRun {
        repo_url: args.repo,
        sha: args.sha,
        git_ref: args.git_ref.unwrap_or_default(),
    }))?;
    print!("{}", show_run(&run));
    Ok(ExitCode::SUCCESS)
}

/// `kiln runs list`.
#[derive(Args)]
pub(crate) struct RunsArgs {
    /// Only this project's runs
    #[arg(long)]
    project: Option<String>,
    /// How many runs to show, newest first
    #[arg(long, default_value_t = 20)]
    limit: u32,
}

/// Lists recent runs.
fn runs(args: RunsArgs, server: &ServerArgs) -> Result<ExitCode> {
    let api = Api::new(server)?;
    let org = api.org(server)?;
    let path = match &args.project {
        Some(p) => format!("/orgs/{org}/projects/{p}/runs?limit={}", args.limit),
        None => format!("/orgs/{org}/runs?limit={}", args.limit),
    };
    let page: RunPage = api.send(api.get(&path))?;
    print!("{}", show_runs(&page.runs, OffsetDateTime::now_utc()));
    Ok(ExitCode::SUCCESS)
}

/// A run named on the command line: `<project>#<number>`.
#[derive(Args)]
pub(crate) struct RunArg {
    /// The run, as <project>#<number>, for example kiln#12
    #[arg(value_name = "PROJECT#NUMBER", value_parser = parse_run)]
    run: (String, i64),
}

fn parse_run(s: &str) -> std::result::Result<(String, i64), String> {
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

/// `kiln runs logs`.
#[derive(Args)]
pub(crate) struct LogsArgs {
    #[command(flatten)]
    run: RunArg,
    /// Only this job's log
    #[arg(long)]
    job: Option<String>,
    /// Keep following until the run ends
    #[arg(short, long)]
    follow: bool,
}

/// Prints a run's job logs, each line prefixed with its job; with
/// `--follow`, streams each running job's log (Server-Sent Events) until
/// the run has ended and every log is complete. Exits non-zero when a
/// followed run didn't succeed.
pub(crate) fn logs(args: LogsArgs, server: &ServerArgs) -> Result<ExitCode> {
    let api = Api::new(server)?;
    let org = api.org(server)?;
    let (project, number) = &args.run.run;
    let run_path = format!("/orgs/{org}/projects/{project}/runs/{number}");
    let mut follow = Follow::default();
    loop {
        let run: Run = api.send(api.get(&run_path))?;
        if let Some(j) = &args.job
            && !run.jobs.iter().any(|x| &x.name == j)
        {
            return Err(format!("run {project}#{number} has no job {j:?}").into());
        }
        let width = run.jobs.iter().map(|j| j.name.len()).max().unwrap_or(0);
        let mut all_complete = true;
        for job in &run.jobs {
            if args.job.as_ref().is_some_and(|j| j != &job.name) {
                continue;
            }
            if matches!(
                job.status,
                JobStatus::Pending | JobStatus::Waiting | JobStatus::Queued
            ) {
                all_complete = false;
                continue;
            }
            let log = follow.jobs.entry(job.name.clone()).or_default();
            // A stream that has finished: its attempt's log is complete.
            if log.stream.as_ref().is_some_and(|s| s.is_finished())
                && let Some(s) = log.stream.take()
            {
                s.join().map_err(|_| "a log stream panicked")??;
                log.complete = true;
            }
            if log.attempt != job.attempt {
                if log.stream.is_some() {
                    // The earlier attempt's stream ends first.
                    all_complete = false;
                    continue;
                }
                *log = JobLog {
                    attempt: job.attempt,
                    ..Default::default()
                };
                if job.attempt > 1 {
                    let line = format!("--- attempt {} ---\n", job.attempt);
                    print_out(&prefix(&job.name, width, &line, &mut String::new()))?;
                }
            }
            if log.complete {
                continue;
            }
            all_complete = false;
            if args.follow {
                if log.stream.is_none() {
                    let stream = LogStream {
                        api: api.clone(),
                        path: format!(
                            "{run_path}/jobs/{}/log/stream?attempt={}",
                            job.name, job.attempt
                        ),
                        job: job.name.clone(),
                        width,
                    };
                    log.stream = Some(std::thread::spawn(move || {
                        stream.follow().map_err(|e| e.to_string())
                    }));
                }
                continue;
            }
            let resp = api
                .get(&format!(
                    "{run_path}/jobs/{}/log?attempt={}",
                    job.name, job.attempt
                ))
                .send()
                .map_err(|e| format!("{}: {e}", api.base))?;
            if !resp.status().is_success() {
                return Err(error(resp).into());
            }
            let body = resp.bytes()?;
            let mut text = String::from_utf8_lossy(&body).into_owned();
            if !text.is_empty() && !text.ends_with('\n') {
                text.push('\n');
            }
            print_out(&prefix(&job.name, width, &text, &mut String::new()))?;
        }
        if !args.follow {
            return Ok(ExitCode::SUCCESS);
        }
        if run.status == RunStatus::Ended && all_complete {
            eprintln!("run {project}#{number} {}", run_state(&run));
            return Ok(if run.result == Some(RunResult::Success) {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            });
        }
        std::thread::sleep(Duration::from_secs(1));
    }
}

/// Writes to stdout in one call, so lines from jobs' streams don't mix.
fn print_out(s: &str) -> std::io::Result<()> {
    let mut out = std::io::stdout().lock();
    out.write_all(s.as_bytes())?;
    out.flush()
}

/// What `kiln logs` has printed of each job's log.
#[derive(Default)]
struct Follow {
    jobs: HashMap<String, JobLog>,
}

#[derive(Default)]
struct JobLog {
    attempt: i32,
    /// The thread streaming this attempt's log, with `--follow`.
    stream: Option<std::thread::JoinHandle<std::result::Result<(), String>>>,
    complete: bool,
}

/// One attempt's log stream, printed as it comes.
struct LogStream {
    api: Api,
    /// The stream's path, with its attempt.
    path: String,
    job: String,
    width: usize,
}

impl LogStream {
    /// Prints the log until its `end` event, reconnecting from the last
    /// event's id when the connection drops.
    fn follow(self) -> Result<()> {
        let mut last_id: Option<String> = None;
        let mut partial = String::new();
        let mut failures = 0;
        loop {
            let mut req = self.api.stream(&self.path);
            if let Some(id) = &last_id {
                req = req.header("last-event-id", id);
            }
            let err = match req.send() {
                Ok(resp) if resp.status().is_success() => {
                    match self.read(resp, &mut last_id, &mut partial) {
                        Ok(true) => return Ok(()),
                        Ok(false) => "the stream closed early".to_string(),
                        Err(e) => e.to_string(),
                    }
                }
                Ok(resp) if resp.status().is_client_error() => return Err(error(resp).into()),
                Ok(resp) => error(resp),
                Err(e) => e.to_string(),
            };
            failures += 1;
            if failures >= 30 {
                return Err(format!("following {}'s log: {err}", self.job).into());
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    }

    /// Reads events until the stream closes. True if it ended with `end`.
    fn read(
        &self,
        resp: Response,
        last_id: &mut Option<String>,
        partial: &mut String,
    ) -> Result<bool> {
        let mut lines = std::io::BufReader::new(resp);
        let (mut event, mut id, mut data) = (String::new(), None, String::new());
        let mut line = String::new();
        loop {
            line.clear();
            if std::io::BufRead::read_line(&mut lines, &mut line)? == 0 {
                return Ok(false);
            }
            let l = line.trim_end_matches(['\r', '\n']);
            if !l.is_empty() {
                if let Some(v) = l.strip_prefix("event:") {
                    event = v.trim_start().to_string();
                } else if let Some(v) = l.strip_prefix("id:") {
                    id = Some(v.trim_start().to_string());
                } else if let Some(v) = l.strip_prefix("data:") {
                    data.push_str(v.strip_prefix(' ').unwrap_or(v));
                }
                continue;
            }
            // A blank line ends an event.
            match event.as_str() {
                LOG_EVENT => {
                    let t: LogText = serde_json::from_str(&data)?;
                    print_out(&prefix(&self.job, self.width, &t.text, partial))?;
                    if id.is_some() {
                        *last_id = id.take();
                    }
                }
                LOG_END_EVENT => {
                    if !partial.is_empty() {
                        let rest = std::mem::take(partial) + "\n";
                        print_out(&prefix(&self.job, self.width, &rest, &mut String::new()))?;
                    }
                    return Ok(true);
                }
                _ => {}
            }
            (event, id, data) = (String::new(), None, String::new());
        }
    }
}

/// Complete lines of `text`, after what is left in `partial`, each prefixed
/// with the job's name padded to `width`. An unfinished last line stays in
/// `partial`.
fn prefix(job: &str, width: usize, text: &str, partial: &mut String) -> String {
    partial.push_str(text);
    let mut out = String::new();
    while let Some(end) = partial.find('\n') {
        let line: String = partial.drain(..=end).collect();
        out.push_str(&format!("{job:width$} | {line}"));
    }
    out
}

/// `kiln runs cancel`.
fn cancel(args: RunArg, server: &ServerArgs) -> Result<ExitCode> {
    let api = Api::new(server)?;
    let org = api.org(server)?;
    let (project, number) = &args.run;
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
fn rerun(args: RerunArgs, server: &ServerArgs) -> Result<ExitCode> {
    let api = Api::new(server)?;
    let org = api.org(server)?;
    let (project, number) = &args.run.run;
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

/// Where a run is, or how it ended once it has.
fn run_state(r: &Run) -> String {
    match (r.status, r.result) {
        (RunStatus::Ended, Some(result)) => result.to_string(),
        (status, _) => status.to_string(),
    }
}

/// Where a job is, or how it ended once it has.
fn job_state(j: &Job) -> String {
    match (j.status, j.result) {
        (JobStatus::Ended, Some(result)) => result.to_string(),
        (status, _) => status.to_string(),
    }
}

/// Runs as a table, for people. `now` is for the ages.
fn show_runs(runs: &[Run], now: OffsetDateTime) -> String {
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

/// Rows under a header, in columns padded to their widest cell.
fn table<const N: usize>(head: [&str; N], rows: &[[String; N]]) -> String {
    let mut widths = head.map(str::len);
    for row in rows {
        for (w, c) in widths.iter_mut().zip(row) {
            *w = (*w).max(c.chars().count());
        }
    }
    let line = |cells: &[&str]| {
        let mut s = String::new();
        for (i, (c, w)) in cells.iter().zip(widths).enumerate() {
            if i + 1 == cells.len() {
                s.push_str(c);
            } else {
                let pad = w.saturating_sub(c.chars().count());
                s.push_str(c);
                s.push_str(&" ".repeat(pad + 2));
            }
        }
        s.trim_end().to_string() + "\n"
    };
    let mut out = line(&head);
    for row in rows {
        out.push_str(&line(&row.each_ref().map(String::as_str)));
    }
    out
}

/// `kiln webhooks deliveries`.
#[derive(Args)]
pub(crate) struct DeliveriesArgs {
    /// How many deliveries to show, newest first
    #[arg(long, default_value_t = 20)]
    limit: u32,
}

/// Lists recent webhook deliveries and what they did.
fn deliveries(args: DeliveriesArgs, server: &ServerArgs) -> Result<ExitCode> {
    let api = Api::new(server)?;
    let org = api.org(server)?;
    let list: DeliveryList = api.send(api.get(&format!(
        "/orgs/{org}/webhooks/deliveries?limit={}",
        args.limit
    )))?;
    print!(
        "{}",
        show_deliveries(&list.deliveries, OffsetDateTime::now_utc())
    );
    Ok(ExitCode::SUCCESS)
}

/// `kiln runner tokens`.
#[derive(Args)]
pub(crate) struct RunnerTokensArgs {
    #[command(subcommand)]
    cmd: RunnerTokensCmd,
}

#[derive(Subcommand)]
enum RunnerTokensCmd {
    /// Create a registration token and print its secret, once
    Create {
        /// The pool runners join with it
        #[arg(long, default_value = "default")]
        pool: String,
        /// It registers one runner only
        #[arg(long)]
        one_time: bool,
        /// How long it works, such as 30m, 12h or 7d [default: forever]
        #[arg(long, value_parser = parse_duration)]
        expires_in: Option<Duration>,
    },
    /// List registration tokens, without their secrets
    List,
    /// Delete a registration token; runners that used it keep running
    Revoke {
        /// The token's ID, from `kiln runner tokens list`
        id: String,
    },
}

/// `30s`, `30m`, `12h` or `7d`.
fn parse_duration(s: &str) -> std::result::Result<Duration, String> {
    let bad = || format!("{s:?}: want a number and a unit, such as 30m, 12h or 7d");
    let (n, unit) = s.split_at(s.len().saturating_sub(1));
    let n: u64 = n.parse().map_err(|_| bad())?;
    let secs = match unit {
        "s" => n,
        "m" => n * 60,
        "h" => n * 3600,
        "d" => n * 86400,
        _ => return Err(bad()),
    };
    if secs == 0 {
        return Err(bad());
    }
    Ok(Duration::from_secs(secs))
}

/// Creates, lists or deletes registration tokens.
pub(crate) fn runner_tokens(args: RunnerTokensArgs, server: &ServerArgs) -> Result<ExitCode> {
    match args.cmd {
        RunnerTokensCmd::Create {
            pool,
            one_time,
            expires_in,
        } => {
            let api = Api::new(server)?;
            let org = api.org(server)?;
            let t: RunnerToken = api.send(api.post(&format!("/orgs/{org}/runner-tokens")).json(
                &CreateRunnerToken {
                    pool,
                    one_time,
                    expires_in: expires_in.map(|d| d.as_secs()),
                },
            ))?;
            eprintln!(
                "created registration token {} for pool {}{}; it is shown only once:",
                t.id,
                t.pool,
                if t.one_time { " (one runner)" } else { "" }
            );
            println!("{}", t.token.unwrap_or_default());
        }
        RunnerTokensCmd::List => {
            let api = Api::new(server)?;
            let org = api.org(server)?;
            let list: RunnerTokenList = api.send(api.get(&format!("/orgs/{org}/runner-tokens")))?;
            print!("{}", show_tokens(&list.tokens, OffsetDateTime::now_utc()));
        }
        RunnerTokensCmd::Revoke { id } => {
            let api = Api::new(server)?;
            let org = api.org(server)?;
            let resp = api
                .delete(&format!("/orgs/{org}/runner-tokens/{id}"))
                .send()
                .map_err(|e| format!("{}: {e}", api.base))?;
            if !resp.status().is_success() {
                return Err(error(resp).into());
            }
            eprintln!("deleted registration token {id}");
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn show_tokens(tokens: &[RunnerToken], now: OffsetDateTime) -> String {
    if tokens.is_empty() {
        return "no registration tokens\n".into();
    }
    let rows: Vec<[String; 5]> = tokens
        .iter()
        .map(|t| {
            let state = match (t.expires_at, t.one_time, t.used_at) {
                (Some(e), _, _) if e <= now => "expired".to_string(),
                (_, true, Some(_)) => "used".into(),
                (Some(e), _, _) => format!("expires in {}", duration(e - now)),
                (None, _, _) => "no expiry".into(),
            };
            let kind = match (t.configured, t.one_time) {
                (true, _) => "configured",
                (false, true) => "one-time",
                (false, false) => "reusable",
            };
            [
                t.id.clone(),
                t.pool.clone(),
                kind.into(),
                state,
                match t.used_at {
                    Some(u) => format!("{} ago", duration(now - u)),
                    None => "never".into(),
                },
            ]
        })
        .collect();
    table(["ID", "POOL", "KIND", "STATE", "LAST USED"], &rows)
}

fn show_deliveries(deliveries: &[Delivery], now: OffsetDateTime) -> String {
    if deliveries.is_empty() {
        return "no webhook deliveries\n".into();
    }
    let rows: Vec<[String; 6]> = deliveries
        .iter()
        .map(|d| {
            let git_ref = d
                .git_ref
                .strip_prefix("refs/heads/")
                .or_else(|| d.git_ref.strip_prefix("refs/tags/"))
                .unwrap_or(&d.git_ref);
            let outcome = match (&d.run, d.reason.is_empty()) {
                (Some(run), _) => run.clone(),
                (None, false) => d.reason.clone(),
                (None, true) => "-".into(),
            };
            [
                format!("{} ago", duration(now - d.received_at)),
                d.event.clone(),
                if git_ref.is_empty() {
                    "-".into()
                } else {
                    git_ref.to_string()
                },
                d.sha[..d.sha.len().min(12)].to_string(),
                d.status.to_string(),
                outcome,
            ]
        })
        .collect();
    table(
        [
            "RECEIVED",
            "EVENT",
            "REF",
            "COMMIT",
            "STATUS",
            "RUN OR REASON",
        ],
        &rows,
    )
}

/// A duration, short: 42s, 3m12s, 2h05m, 4d.
fn duration(d: time::Duration) -> String {
    let s = d.whole_seconds().max(0);
    match s {
        0..60 => format!("{s}s"),
        60..3600 => format!("{}m{:02}s", s / 60, s % 60),
        3600..86400 => format!("{}h{:02}m", s / 3600, s % 3600 / 60),
        _ => format!("{}d", s / 86400),
    }
}

/// A run and its jobs, for people.
fn show_run(run: &Run) -> String {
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

/// A client for the server's REST API.
#[derive(Clone)]
struct Api {
    http: Client,
    /// For log streams: no overall timeout.
    streams: Client,
    base: String,
    token: String,
}

impl Api {
    fn new(args: &ServerArgs) -> Result<Api> {
        let token = std::env::var("KILN_TOKEN")
            .ok()
            .filter(|t| !t.is_empty())
            .ok_or("set KILN_TOKEN to the server's admin token")?;
        let server = args.url()?;
        args.tls
            .check_url(&server)
            .map_err(|e| format!("--server {e}"))?;
        let tls = Arc::unwrap_or_clone(args.tls.client_config()?);
        let builder = || {
            Client::builder()
                .use_preconfigured_tls(tls.clone())
                .user_agent(concat!("kiln/", env!("CARGO_PKG_VERSION")))
                .connect_timeout(Duration::from_secs(10))
        };
        // Triggering fetches the repository, which can take a while.
        let http = builder().timeout(Duration::from_secs(120)).build()?;
        // A stream lasts as long as its job. A blocking response applies
        // the timeout to each read of its body, and the server sends a
        // comment every 15 s, so only a dead connection times out.
        let streams = builder().timeout(Duration::from_secs(60)).build()?;
        Ok(Api {
            http,
            streams,
            base: format!("{server}{PREFIX}"),
            token,
        })
    }

    /// The org from the flags, or else the server's.
    fn org(&self, args: &ServerArgs) -> Result<String> {
        match &args.org {
            Some(o) if !o.is_empty() => Ok(o.clone()),
            _ => Ok(self.send::<ServerInfo>(self.get("/server"))?.org),
        }
    }

    fn get(&self, path: &str) -> RequestBuilder {
        self.http
            .get(format!("{}{path}", self.base))
            .bearer_auth(&self.token)
    }

    /// A Server-Sent Events request.
    fn stream(&self, path: &str) -> RequestBuilder {
        self.streams
            .get(format!("{}{path}", self.base))
            .bearer_auth(&self.token)
            .header("accept", "text/event-stream")
    }

    fn post(&self, path: &str) -> RequestBuilder {
        self.http
            .post(format!("{}{path}", self.base))
            .bearer_auth(&self.token)
    }

    fn delete(&self, path: &str) -> RequestBuilder {
        self.http
            .delete(format!("{}{path}", self.base))
            .bearer_auth(&self.token)
    }

    /// Sends a request and reads a JSON response, or the server's problem
    /// details as the error.
    fn send<T: serde::de::DeserializeOwned>(&self, req: RequestBuilder) -> Result<T> {
        let resp = req.send().map_err(|e| format!("{}: {e}", self.base))?;
        if resp.status().is_success() {
            return Ok(resp.json()?);
        }
        Err(error(resp).into())
    }
}

/// A failed response as a message: the problem's detail when the server sent
/// one.
fn error(resp: Response) -> String {
    let status = resp.status();
    let text = resp.text().unwrap_or_default();
    match serde_json::from_str::<Problem>(&text) {
        Ok(p) => format!("{} ({}): {}", p.title, p.status, p.detail),
        Err(_) => format!("{status}: {}", text.trim()),
    }
}

#[cfg(test)]
mod tests {
    use kiln_api::{JobResult, ReasonCode};

    use super::*;

    #[test]
    fn shows_runs() {
        let job = |name: &str,
                   status: JobStatus,
                   end: Option<(JobResult, ReasonCode)>,
                   reason: &str| Job {
            id: String::new(),
            name: name.into(),
            needs: vec![],
            status,
            result: end.map(|e| e.0),
            reason_code: end.map(|e| e.1),
            reason: reason.into(),
            attempt: 0,
            run_attempt: 2,
            queued_at: None,
            started_at: None,
            finished_at: None,
            attempts: vec![],
        };
        let run = Run {
            id: "0193".into(),
            org: "default".into(),
            project: "app".into(),
            number: 7,
            repo_url: String::new(),
            status: RunStatus::Running,
            result: None,
            attempt: 2,
            trigger: "manual".into(),
            sha: "0123456789abcdef0123".into(),
            git_ref: "refs/heads/main".into(),
            created_at: time::OffsetDateTime::UNIX_EPOCH,
            started_at: None,
            finished_at: None,
            jobs: vec![
                job("build", JobStatus::Queued, None, ""),
                job(
                    "docs",
                    JobStatus::Ended,
                    Some((JobResult::Skipped, ReasonCode::Condition)),
                    "if: false is false",
                ),
                job(
                    "test",
                    JobStatus::Ended,
                    Some((JobResult::Error, ReasonCode::Checkout)),
                    "checkout failed: no such commit",
                ),
            ],
        };
        insta::assert_snapshot!(show_run(&run), @"
        run app #7 running: refs/heads/main at 0123456789ab (manual, attempt 2)
          id 0193
          build  queued
          docs   skipped   if: false is false (condition)
          test   error     checkout failed: no such commit (checkout)
        ");
    }

    fn run(
        project: &str,
        number: i64,
        (status, result): (RunStatus, Option<RunResult>),
        age: i64,
        took: Option<i64>,
    ) -> Run {
        let now = OffsetDateTime::UNIX_EPOCH + time::Duration::days(1);
        let created = now - time::Duration::seconds(age);
        Run {
            id: String::new(),
            org: "default".into(),
            project: project.into(),
            number,
            repo_url: String::new(),
            status,
            result,
            attempt: 1,
            trigger: "manual".into(),
            sha: "0123456789abcdef0123456789abcdef01234567".into(),
            git_ref: "refs/heads/main".into(),
            created_at: created,
            started_at: took.map(|_| created + time::Duration::seconds(2)),
            finished_at: took
                .filter(|t| *t >= 0)
                .map(|t| created + time::Duration::seconds(2 + t)),
            jobs: vec![],
        }
    }

    // Snapshots record today's output, not a promise (docs/design/testing.md,
    // section 2): when a change to it is intended, accept the new snapshot.
    #[test]
    fn runner_tokens_table() {
        let now = OffsetDateTime::UNIX_EPOCH + time::Duration::days(10);
        let t =
            |id: &str, configured, one_time, expires: Option<i64>, used: Option<i64>| RunnerToken {
                id: id.into(),
                pool: "default".into(),
                one_time,
                configured,
                expires_at: expires.map(|h| now + time::Duration::hours(h)),
                used_at: used.map(|m| now - time::Duration::minutes(m)),
                created_at: now - time::Duration::days(1),
                token: None,
            };
        let tokens = [
            t("a", true, false, None, Some(5)),
            t("b", false, true, Some(2), None),
            t("c", false, true, Some(2), Some(1)),
            t("d", false, false, Some(-1), None),
        ];
        insta::assert_snapshot!(show_tokens(&tokens, now), @"
        ID  POOL     KIND        STATE             LAST USED
        a   default  configured  no expiry         5m00s ago
        b   default  one-time    expires in 2h00m  never
        c   default  one-time    used              1m00s ago
        d   default  reusable    expired           never
        ");
        assert_eq!(show_tokens(&[], now), "no registration tokens\n");
        assert_eq!(parse_duration("12h"), Ok(Duration::from_secs(43200)));
        assert_eq!(parse_duration("7d"), Ok(Duration::from_secs(604800)));
        assert!(parse_duration("0m").is_err() && parse_duration("5").is_err());
    }

    #[test]
    fn deliveries_table() {
        let now = OffsetDateTime::UNIX_EPOCH + time::Duration::days(1);
        let d =
            |event: &str, git_ref: &str, status, run: Option<&str>, reason: &str, ago| Delivery {
                id: "x".into(),
                forge: "forgejo".into(),
                delivery_id: "y".into(),
                event: event.into(),
                git_ref: git_ref.into(),
                sha: if git_ref.is_empty() {
                    String::new()
                } else {
                    "0123456789abcdef".into()
                },
                status,
                reason: reason.into(),
                run: run.map(String::from),
                attempts: 1,
                received_at: now - time::Duration::seconds(ago),
                finished_at: None,
            };
        use kiln_api::DeliveryStatus as S;
        let list = [
            d("push", "refs/heads/main", S::Done, Some("kiln#14"), "", 5),
            d(
                "push",
                "refs/heads/docs",
                S::Ignored,
                None,
                "\"docs\" matches none of on.push.branches [\"main\"]",
                65,
            ),
            d("pull_request", "refs/pull/3/head", S::Pending, None, "", 70),
            d(
                "issues",
                "",
                S::Ignored,
                None,
                "issues events don't start runs",
                3700,
            ),
        ];
        insta::assert_snapshot!(show_deliveries(&list, now), @r#"
        RECEIVED   EVENT         REF               COMMIT        STATUS   RUN OR REASON
        5s ago     push          main              0123456789ab  done     kiln#14
        1m05s ago  push          docs              0123456789ab  ignored  "docs" matches none of on.push.branches ["main"]
        1m10s ago  pull_request  refs/pull/3/head  0123456789ab  pending  -
        1h01m ago  issues        -                               ignored  issues events don't start runs
        "#);
    }

    #[test]
    fn runs_table() {
        let now = OffsetDateTime::UNIX_EPOCH + time::Duration::days(1);
        let runs = [
            run("kiln", 13, (RunStatus::Canceling, None), 80, Some(-1)),
            run("kiln", 12, (RunStatus::Running, None), 75, Some(-1)),
            run(
                "kiln",
                11,
                (RunStatus::Ended, Some(RunResult::Success)),
                7300,
                Some(312),
            ),
            run(
                "kiln",
                10,
                (RunStatus::Ended, Some(RunResult::Failure)),
                9000,
                Some(40),
            ),
            run("web-app", 3, (RunStatus::Queued, None), 5, None),
        ];
        insta::assert_snapshot!(show_runs(&runs, now), @"
        RUN        STATUS     REF   COMMIT        CREATED    TOOK
        kiln#13    canceling  main  0123456789ab  1m20s ago  1m18s…
        kiln#12    running    main  0123456789ab  1m15s ago  1m13s…
        kiln#11    success    main  0123456789ab  2h01m ago  5m12s
        kiln#10    failure    main  0123456789ab  2h30m ago  40s
        web-app#3  queued     main  0123456789ab  5s ago     -
        ");
        assert_eq!(show_runs(&[], now), "no runs\n");
    }

    #[test]
    fn log_lines_get_their_job() {
        let mut partial = String::new();
        let mut out = prefix("build", 8, "compiling\nlinking", &mut partial);
        assert_eq!(partial, "linking", "half a line waits for the rest");
        out += &prefix("build", 8, " done\n", &mut partial);
        out += &prefix("test", 8, "ok\n\n", &mut String::new());
        insta::assert_snapshot!(out, @"
        build    | compiling
        build    | linking done
        test     | ok
        test     |
        ");
    }

    #[test]
    fn run_names() {
        assert_eq!(parse_run("kiln#12"), Ok(("kiln".into(), 12)));
        assert_eq!(
            parse_run("a#b#3"),
            Err("\"a#b#3\": \"a#b\" is not a project name".into())
        );
        assert!(
            parse_run("kiln")
                .unwrap_err()
                .contains("<project>#<number>")
        );
        assert!(
            parse_run("kiln#x")
                .unwrap_err()
                .contains("not a run number")
        );
    }
}
