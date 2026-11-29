//! `kiln view` and `kiln watch` (docs/design/cli.md, phase A): a run's jobs,
//! and for a failed job its failing step and the command that shows its
//! log. `watch` redraws them in place on a terminal until the run ends, then
//! exits with its result, so `git push && kiln watch && deploy` works.
//! Piped, it prints a line per change instead of redrawing. It follows the
//! run's events (`GET /orgs/{org}/events`) and fetches the run when they
//! say it changed.

use std::collections::HashMap;
use std::io::IsTerminal;
use std::process::ExitCode;
use std::sync::mpsc;
use std::time::Duration;

use clap::Args;
use kiln_api::{Job, JobResult, JobStatus, Run, RunResult, RunStatus, StepOutcome};
use time::OffsetDateTime;

use crate::Result;
use crate::api::{Api, ServerArgs};
use crate::context::{self, Checkout, RunRef, short_ref};
use crate::output::OutputArg;
use crate::output::{duration, job_state, print_out, run_state, table};
use crate::runs::RunArg;

/// How long `kiln watch` waits for the run of HEAD to appear.
const WAIT_FOR_RUN: Duration = Duration::from_secs(30);

/// `kiln view`.
#[derive(Args)]
pub(crate) struct ViewArgs {
    #[command(flatten)]
    run: RunArg,
    #[command(flatten)]
    output: OutputArg,
}

/// `kiln watch`.
#[derive(Args)]
pub(crate) struct WatchArgs {
    /// The run, as <project>#<number>, for example kiln#12 [default: the run
    /// of HEAD on this checkout's branch, waiting up to 30s for it]
    #[arg(
        value_name = "PROJECT#NUMBER",
        value_parser = crate::runs::parse_run,
        add = clap_complete::engine::ArgValueCandidates::new(crate::complete::runs)
    )]
    run: Option<RunRef>,
}

/// How often a live view redraws its running times between changes.
const TICK: Duration = Duration::from_secs(1);
/// How long `kiln watch` goes without a change before it fetches the run
/// anyway, in case its event stream is stuck.
const STALE: Duration = Duration::from_secs(30);

/// Why a job failed: its failing step, when it got that far.
struct Failure {
    job: String,
    step: Option<(String, Option<i32>)>,
}

/// Shows a run's jobs and why the failed ones failed.
pub(crate) fn view(args: ViewArgs, server: &ServerArgs) -> Result<ExitCode> {
    let api = Api::new(server)?;
    let org = api.org()?;
    let run_ref = context::run_or_newest(&api, &org, args.run.run)?;
    let run = get_run(&api, &org, &run_ref)?;
    if !args.output.is_table() {
        args.output.print(&run, String::new)?;
        return Ok(ExitCode::SUCCESS);
    }
    let failures = failures(&api, &org, &run)?;
    let now = OffsetDateTime::now_utc();
    print_out(&format!(
        "{}{}{}{}{}",
        header(&run, now),
        jobs(&run, now, false),
        outputs(&run),
        guards(&api, &org, &run)?,
        explain(&run, &failures)
    ))?;
    Ok(ExitCode::SUCCESS)
}

/// Follows a run until it ends; exits 0 if it succeeded, 1 otherwise.
pub(crate) fn watch(args: WatchArgs, server: &ServerArgs) -> Result<ExitCode> {
    let api = Api::new(server)?;
    let org = api.org()?;
    let run_ref = match args.run {
        Some(r) => r,
        None => match Checkout::here()? {
            Some(c) if c.remote.is_some() => context::run_of_head(&api, &org, WAIT_FOR_RUN)?,
            _ => context::run_or_newest(&api, &org, None)?,
        },
    };
    let live = std::io::stdout().is_terminal();
    let term = console::Term::stdout();
    let mut drawn = 0;
    let mut seen: HashMap<String, String> = HashMap::new();
    let mut first = true;
    let changes = follow_events(&api, &org, &run_ref);
    let mut run = get_run(&api, &org, &run_ref)?;
    let mut fetched = std::time::Instant::now();
    let run = loop {
        let now = OffsetDateTime::now_utc();
        let ended = run.status == RunStatus::Ended;
        if live {
            let frame = format!("{}{}", header(&run, now), jobs(&run, now, true));
            if drawn > 0 {
                term.clear_last_lines(drawn)?;
            }
            term.write_str(&frame)?;
            drawn = frame.lines().count();
        } else {
            if first {
                print_out(&header(&run, now))?;
            }
            let width = run.jobs.iter().map(|j| j.name.len()).max().unwrap_or(0);
            let mut out = String::new();
            for j in &run.jobs {
                let state = job_state(j);
                if seen.get(&j.name) != Some(&state) {
                    out.push_str(&format!("{:width$}  {state}\n", j.name));
                    seen.insert(j.name.clone(), state);
                }
            }
            print_out(&out)?;
        }
        first = false;
        if ended {
            break run;
        }
        // A change, or for a live view the next tick of its running times.
        let changed = match changes.recv_timeout(if live { TICK } else { STALE }) {
            Ok(()) => true,
            Err(mpsc::RecvTimeoutError::Timeout) => fetched.elapsed() >= STALE,
            // The stream gave up: fetch every few seconds instead.
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                std::thread::sleep(Duration::from_secs(3));
                true
            }
        };
        if changed {
            while changes.try_recv().is_ok() {}
            run = get_run(&api, &org, &run_ref)?;
            fetched = std::time::Instant::now();
        } else if !live {
            continue;
        }
    };
    let now = OffsetDateTime::now_utc();
    let mut out = String::new();
    if !live {
        out.push_str(&format!(
            "{}#{} {} in {}\n",
            run.project,
            run.number,
            run_state(&run),
            took(&run, now)
        ));
    }
    out.push_str(&explain(&run, &failures(&api, &org, &run)?));
    print_out(&out)?;
    Ok(if run.result == Some(RunResult::Success) {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

/// Follows the run's events on a thread of its own, sending `()` for each
/// one and after each reconnect (changes may have been missed), until the
/// receiver goes away. Disconnects after three failed tries in a row, or a
/// refused request.
fn follow_events(api: &Api, org: &str, (project, number): &RunRef) -> mpsc::Receiver<()> {
    let (tx, rx) = mpsc::channel();
    let api = api.clone();
    // Project names need no escaping (kiln_api::is_valid_name).
    let path = format!("/orgs/{org}/events?project={project}&run={number}");
    std::thread::spawn(move || {
        // A few tries, then the watcher polls instead (it sees the
        // disconnect); at once for a server that refuses the request.
        let mut failures = 0;
        while failures < 3 {
            match api.stream(&path).send() {
                Ok(resp) if resp.status().is_success() => {
                    failures = 0;
                    if !send_events(resp, &tx) {
                        return;
                    }
                }
                Ok(resp) if resp.status().is_client_error() => return,
                _ => failures += 1,
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    });
    rx
}

/// Sends `()` for each event of `resp` until it closes; false once nobody
/// listens.
fn send_events(resp: impl std::io::Read, tx: &mpsc::Sender<()>) -> bool {
    use std::io::BufRead;
    let mut named = false;
    for line in std::io::BufReader::new(resp).lines() {
        let Ok(line) = line else {
            break;
        };
        if line.starts_with("event:") {
            named = true;
        } else if line.is_empty() && std::mem::take(&mut named) && tx.send(()).is_err() {
            return false;
        }
    }
    // Closed: changes may be missed until the next connection's hello.
    true
}

fn get_run(api: &Api, org: &str, (project, number): &RunRef) -> Result<Run> {
    api.send(api.get(&format!("/orgs/{org}/projects/{project}/runs/{number}")))
}

/// The most jobs whose guard reports `kiln view` fetches, one request each.
const MAX_GUARD_JOBS: usize = 50;

/// What the jobs' gateway guards saw, in their last attempts.
fn guards(api: &Api, org: &str, run: &Run) -> Result<String> {
    let mut out = String::new();
    for j in run
        .jobs
        .iter()
        .filter(|j| j.result.is_some())
        .take(MAX_GUARD_JOBS)
    {
        let job: Job = api.send(api.get(&format!(
            "/orgs/{org}/projects/{}/runs/{}/jobs/{}",
            run.project,
            run.number,
            kiln_api::path_segment(&j.name)
        )))?;
        let Some(a) = job.attempts.last() else {
            continue;
        };
        let Some(g) = &a.guard else {
            continue;
        };
        let steps: Vec<String> = a.steps.iter().map(|s| s.name.clone()).collect();
        let hosts: Vec<crate::console::GuardLine> = g
            .hosts
            .iter()
            .map(|h| crate::console::GuardLine {
                step: u32::try_from(h.step).unwrap_or(0),
                name: h.name.clone(),
                address: h.address.clone(),
                port: u32::try_from(h.port).unwrap_or(0),
                verdict: h.verdict.clone(),
                count: u32::try_from(h.count).unwrap_or(0),
            })
            .collect();
        out.push_str(&format!("\n{}\n", j.name));
        out.push_str(&crate::console::guard_text(
            &g.origin, &g.mode, &hosts, &steps,
        ));
    }
    Ok(out)
}

/// The failed jobs and their failing steps (one request per failed job).
fn failures(api: &Api, org: &str, run: &Run) -> Result<Vec<Failure>> {
    let mut out = Vec::new();
    for j in run.jobs.iter().filter(|j| failed(j)) {
        let job: Job = api.send(api.get(&format!(
            "/orgs/{org}/projects/{}/runs/{}/jobs/{}",
            run.project,
            run.number,
            kiln_api::path_segment(&j.name)
        )))?;
        let step = job
            .attempts
            .last()
            .and_then(|a| {
                a.steps.iter().find(|s| {
                    !s.allowed
                        && matches!(
                            s.outcome,
                            Some(StepOutcome::Failure | StepOutcome::TimedOut)
                        )
                })
            })
            .map(|s| (s.name.clone(), s.exit_code));
        out.push(Failure {
            job: j.name.clone(),
            step,
        });
    }
    Ok(out)
}

fn failed(j: &Job) -> bool {
    !j.allowed
        && matches!(
            j.result,
            Some(JobResult::Failure | JobResult::Error | JobResult::TimedOut)
        )
}

/// `kiln#12 failure · main 0123456789ab · push · 2m ago, took 1m30s`.
fn header(run: &Run, now: OffsetDateTime) -> String {
    let attempt = if run.attempt > 1 {
        format!(" · attempt {}", run.attempt)
    } else {
        String::new()
    };
    let when = match run.status {
        RunStatus::Ended => format!(
            "{} ago, took {}",
            duration(now - run.created_at),
            took(run, now)
        ),
        _ => format!("started {} ago", duration(now - run.created_at)),
    };
    let mut out = format!(
        "{}#{} {} · {} {} · {}{attempt} · {when}\n",
        run.project,
        run.number,
        paint_run(run),
        short_ref(&run.git_ref),
        &run.sha[..run.sha.len().min(12)],
        run.trigger,
    );
    // Why a waiting run waits: its concurrency group is held.
    if !run.reason.is_empty() {
        out.push_str(&format!("  {}\n", run.reason));
    }
    out
}

/// How long a run took, or has taken so far.
fn took(run: &Run, now: OffsetDateTime) -> String {
    let start = run.started_at.unwrap_or(run.created_at);
    duration(run.finished_at.unwrap_or(now) - start)
}

/// The jobs as a table: state, duration and why.
fn jobs(run: &Run, now: OffsetDateTime, marks: bool) -> String {
    let rows: Vec<[String; 4]> = run
        .jobs
        .iter()
        .map(|j| {
            let took = match (j.started_at, j.finished_at) {
                (Some(s), Some(f)) => duration(f - s),
                (Some(s), None) => duration(now - s),
                _ => "-".into(),
            };
            let why = match j.reason_code {
                Some(code) => format!("{} ({code})", j.reason),
                None => j.reason.clone(),
            };
            let name = if marks {
                format!("{} {}", mark(j), j.name)
            } else {
                j.name.clone()
            };
            [name, job_state(j), took, why.trim().to_string()]
        })
        .collect();
    let t = table(["JOB", "STATE", "TIME", "WHY"], &rows);
    t.lines().map(|l| format!("  {l}\n")).collect()
}

/// The outputs of the jobs that have them, as JSON, one per line; a value
/// longer than a line is cut short.
fn outputs(run: &Run) -> String {
    let mut out = String::new();
    for j in run.jobs.iter().filter(|j| !j.outputs.is_empty()) {
        out.push_str(&format!("\n{} outputs\n", j.name));
        let width = j.outputs.keys().map(String::len).max().unwrap_or(0);
        for (name, value) in &j.outputs {
            let mut v = value.to_string();
            if v.chars().count() > 60 {
                v = v.chars().take(59).collect::<String>() + "…";
            }
            out.push_str(&format!("  {name:width$}  {v}\n"));
        }
    }
    out
}

/// A job's state at a glance.
fn mark(j: &Job) -> &'static str {
    match (j.status, j.result) {
        (JobStatus::Ended, Some(JobResult::Success)) => "✓",
        (JobStatus::Ended, Some(JobResult::Skipped)) => "-",
        (JobStatus::Ended, Some(JobResult::Cancelled)) => "⊘",
        (JobStatus::Ended, _) if j.allowed => "!",
        (JobStatus::Ended, _) => "✗",
        (JobStatus::Running | JobStatus::Assigned | JobStatus::Canceling, _) => "●",
        _ => "○",
    }
}

/// The run's state, coloured on a terminal that wants colour.
fn paint_run(run: &Run) -> String {
    let s = run_state(run);
    let style = console::Style::new().for_stdout();
    match (run.status, run.result) {
        (_, Some(RunResult::Success)) => style.green().apply_to(s).to_string(),
        (_, Some(RunResult::Failure)) => style.red().apply_to(s).to_string(),
        (RunStatus::Running, _) => style.cyan().apply_to(s).to_string(),
        _ => s,
    }
}

/// `s` as one shell word: quoted when it has anything but letters, digits,
/// `_`, `-` and `.`, as a matrix instance's name does.
fn shell_word(s: &str) -> String {
    if !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
    {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', r"'\''"))
    }
}

/// For each failed job: its failing step and how to see its log.
fn explain(run: &Run, failures: &[Failure]) -> String {
    let mut out = String::new();
    for f in failures {
        let at = match &f.step {
            Some((step, Some(code))) => format!(" (exit {code}) at step: {step}"),
            Some((step, None)) => format!(" at step: {step}"),
            None => String::new(),
        };
        out.push_str(&format!(
            "\n{} failed{at}\n  kiln logs {}#{} --job {}\n",
            f.job,
            run.project,
            run.number,
            shell_word(&f.job)
        ));
    }
    out
}

#[cfg(test)]
mod tests;
