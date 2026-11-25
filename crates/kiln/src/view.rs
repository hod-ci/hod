//! `kiln view` and `kiln watch` (docs/design/cli.md, phase A): a run's jobs,
//! and for a failed job its failing step and the command that shows its
//! log. `watch` redraws them in place on a terminal until the run ends, then
//! exits with its result, so `git push && kiln watch && deploy` works.
//! Piped, it prints a line per change instead of redrawing.

use std::collections::HashMap;
use std::io::IsTerminal;
use std::process::ExitCode;
use std::time::Duration;

use clap::Args;
use kiln_api::{Job, JobResult, JobStatus, Run, RunResult, RunStatus, StepOutcome};
use time::OffsetDateTime;

use crate::Result;
use crate::client::{Api, RunArg, ServerArgs, duration, job_state, print_out, run_state, table};
use crate::context::{self, Checkout, RunRef, short_ref};
use crate::output::OutputArg;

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
        value_parser = crate::client::parse_run,
        add = clap_complete::engine::ArgValueCandidates::new(crate::complete::runs)
    )]
    run: Option<RunRef>,
    /// Seconds between refreshes
    #[arg(short, long, default_value_t = 3, value_parser = clap::value_parser!(u64).range(1..))]
    interval: u64,
}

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
        "{}{}{}{}",
        header(&run, now),
        jobs(&run, now, false),
        outputs(&run),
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
    let run = loop {
        let run = get_run(&api, &org, &run_ref)?;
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
        std::thread::sleep(Duration::from_secs(args.interval));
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

fn get_run(api: &Api, org: &str, (project, number): &RunRef) -> Result<Run> {
    api.send(api.get(&format!("/orgs/{org}/projects/{project}/runs/{number}")))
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
mod tests {
    use kiln_api::ReasonCode;

    use super::*;

    #[test]
    fn job_names_are_quoted_for_the_shell() {
        assert_eq!(shell_word("test"), "test");
        assert_eq!(shell_word("test (linux, 1.22)"), "'test (linux, 1.22)'");
        assert_eq!(shell_word("t (it's)"), r"'t (it'\''s)'");
    }

    fn run() -> Run {
        let t = |s: i64| OffsetDateTime::from_unix_timestamp(1_800_000_000 + s).unwrap();
        let job = |name: &str, status, result, start: Option<i64>, end: Option<i64>| Job {
            id: "j".into(),
            name: name.into(),
            matrix_of: None,
            concurrency_group: None,
            needs: vec![],
            status,
            result,
            reason_code: (result == Some(JobResult::Failure)).then_some(ReasonCode::Script),
            allowed: false,
            reason: if result == Some(JobResult::Failure) {
                "step test exited with 101".into()
            } else {
                String::new()
            },
            attempt: 1,
            run_attempt: 1,
            queued_at: None,
            started_at: start.map(t),
            finished_at: end.map(t),
            outputs: Default::default(),
            attempts: vec![],
        };
        Run {
            id: "r".into(),
            org: "acme".into(),
            project: "api".into(),
            number: 412,
            repo_url: "https://x.test/api".into(),
            status: RunStatus::Ended,
            result: Some(RunResult::Failure),
            attempt: 1,
            trigger: "push".into(),
            sha: "0123456789abcdef0123456789abcdef01234567".into(),
            git_ref: "refs/heads/main".into(),
            created_at: t(0),
            started_at: Some(t(2)),
            finished_at: Some(t(92)),
            concurrency_group: None,
            reason: String::new(),
            jobs: vec![
                job(
                    "build",
                    JobStatus::Ended,
                    Some(JobResult::Success),
                    Some(2),
                    Some(47),
                ),
                job(
                    "test",
                    JobStatus::Ended,
                    Some(JobResult::Failure),
                    Some(47),
                    Some(92),
                ),
            ],
        }
    }

    #[test]
    fn shows_a_failed_run() {
        let run = run();
        let now = run.finished_at.unwrap() + time::Duration::minutes(2);
        let failures = [Failure {
            job: "test".into(),
            step: Some(("cargo test".into(), Some(101))),
        }];
        let text = format!(
            "{}{}{}",
            header(&run, now),
            jobs(&run, now, true),
            explain(&run, &failures)
        );
        insta::assert_snapshot!(text, @r#"
        api#412 failure · main 0123456789ab · push · 3m32s ago, took 1m30s
          JOB      STATE    TIME  WHY
          ✓ build  success  45s
          ✗ test   failure  45s   step test exited with 101 (script)

        test failed (exit 101) at step: cargo test
          kiln logs api#412 --job test
        "#);
    }

    #[test]
    fn shows_outputs() {
        let mut run = run();
        let build = &mut run.jobs[0];
        build.outputs = [
            ("version", serde_json::json!("1.2.0")),
            ("publish", serde_json::json!(true)),
            ("targets", serde_json::json!(["linux", "macos"])),
            ("notes", serde_json::json!("x".repeat(100))),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
        insta::assert_snapshot!(outputs(&run), @r#"

        build outputs
          notes    "xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx…
          publish  true
          targets  ["linux","macos"]
          version  "1.2.0"
        "#);
    }

    #[test]
    fn marks_allowed_failures() {
        let mut run = run();
        let test = run.jobs.iter_mut().find(|j| j.name == "test").unwrap();
        test.allowed = true;
        run.result = Some(RunResult::Success);
        let now = run.finished_at.unwrap();
        insta::assert_snapshot!(jobs(&run, now, true), @r"
          JOB      STATE              TIME  WHY
          ✓ build  success            45s
          ! test   failure (allowed)  45s   step test exited with 101 (script)
        ");
        assert!(run.jobs.iter().all(|j| !failed(j)));
    }

    #[test]
    fn shows_why_a_run_waits() {
        let mut run = run();
        run.status = RunStatus::Waiting;
        run.result = None;
        run.finished_at = None;
        run.concurrency_group = Some("prod".into());
        run.reason = "waiting for concurrency group prod (run #411 holds it)".into();
        let now = run.created_at + time::Duration::seconds(5);
        insta::assert_snapshot!(header(&run, now), @r"
        api#412 waiting · main 0123456789ab · push · started 5s ago
          waiting for concurrency group prod (run #411 holds it)
        ");
    }
}
