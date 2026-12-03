//! `hod logs` and `hod run logs`: a run's job logs, read once or
//! followed as they're written.

use std::collections::HashMap;
use std::process::ExitCode;
use std::time::Duration;

use clap::Args;
use clap_complete::engine::ArgValueCandidates;
use hod_api::{Job, JobStatus, LOG_END_EVENT, LOG_EVENT, LogText, Run, RunResult, RunStatus};
use reqwest::blocking::Response;

use crate::api::{Api, ServerArgs, error, short_retry_after};
use crate::output::{print_out, run_state};
use crate::runs::RunArg;
use crate::{Result, context};

/// `hod run logs`.
#[derive(Args)]
pub(crate) struct LogsArgs {
    #[command(flatten)]
    run: RunArg,
    /// Only this job's log
    #[arg(long, add = ArgValueCandidates::new(crate::complete::jobs))]
    job: Option<String>,
    /// Keep following until the run ends
    #[arg(short, long)]
    follow: bool,
    /// A service's log instead of the job's, for each job that has it
    #[arg(long, value_name = "NAME")]
    service: Option<String>,
}

/// Prints a run's job logs, each line prefixed with its job; with
/// `--follow`, streams each running job's log (Server-Sent Events) until
/// the run has ended and every log is complete. Exits non-zero when a
/// followed run didn't succeed.
pub(crate) fn logs(args: LogsArgs, server: &ServerArgs) -> Result<ExitCode> {
    let api = Api::new(server)?;
    let org = api.org()?;
    let (project, number) = &context::run_or_newest(&api, &org, args.run.run.clone())?;
    let run_path = format!("/orgs/{org}/projects/{project}/runs/{number}");
    let mut follow = Follow::default();
    loop {
        let run: Run = api.send(api.get(&run_path))?;
        let picked = |job: &Job| {
            args.job
                .as_ref()
                .is_none_or(|j| picks(j, &job.name, job.matrix_of.as_deref()))
        };
        if let Some(j) = &args.job
            && !run.jobs.iter().any(picked)
        {
            return Err(anyhow::anyhow!("run {project}#{number} has no job {j:?}"));
        }
        // With --service, lines are labelled `job/service`.
        let label = |job: &Job| match &args.service {
            Some(s) => format!("{}/{s}", job.name),
            None => job.name.clone(),
        };
        // Where a job's log is: the job's, or its service's.
        let log_path = |job: &Job| {
            let job_path = format!("{run_path}/jobs/{}", hod_api::path_segment(&job.name));
            match &args.service {
                Some(s) => format!("{job_path}/services/{}/log", hod_api::path_segment(s)),
                None => format!("{job_path}/log"),
            }
        };
        let width = run.jobs.iter().map(|j| label(j).len()).max().unwrap_or(0);
        let mut all_complete = true;
        for job in &run.jobs {
            if !picked(job) {
                continue;
            }
            if args.service.is_some() {
                let known = follow.has_service.get(&job.name).copied();
                let has = match known {
                    Some(has) => has,
                    None => {
                        let has = exists(&api, &log_path(job))?;
                        follow.has_service.insert(job.name.clone(), has);
                        has
                    }
                };
                if !has {
                    continue;
                }
            }
            if matches!(
                job.status,
                JobStatus::Pending | JobStatus::Waiting | JobStatus::Queued
            ) {
                all_complete = false;
                continue;
            }
            // Ended without an attempt (skipped, cancelled while queued,
            // no runner): there is no log, and nothing more will come.
            if job.attempt == 0 {
                continue;
            }
            let log = follow.jobs.entry(job.name.clone()).or_default();
            // A stream that has finished: its attempt's log is complete.
            if log.stream.as_ref().is_some_and(|s| s.is_finished())
                && let Some(s) = log.stream.take()
            {
                s.join()
                    .map_err(|_| "a log stream panicked")
                    .map_err(anyhow::Error::msg)?
                    .map_err(anyhow::Error::msg)?;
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
                    print_out(&prefix(&label(job), width, &line, &mut String::new()))?;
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
                        path: format!("{}/stream?attempt={}", log_path(job), job.attempt),
                        job: label(job),
                        width,
                    };
                    log.stream = Some(std::thread::spawn(move || {
                        stream.follow().map_err(|e| e.to_string())
                    }));
                }
                continue;
            }
            let resp =
                api.request(api.get(&format!("{}?attempt={}", log_path(job), job.attempt)))?;
            let body = resp.bytes()?;
            let mut text = String::from_utf8_lossy(&body).into_owned();
            if !text.is_empty() && !text.ends_with('\n') {
                text.push('\n');
            }
            print_out(&prefix(&label(job), width, &text, &mut String::new()))?;
        }
        if let Some(s) = &args.service
            && !follow.has_service.values().any(|has| *has)
        {
            return Err(anyhow::anyhow!(
                "no job of run {project}#{number} has a service {s:?}"
            ));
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

/// What `hod logs` has printed of each job's log.
#[derive(Default)]
pub(crate) struct Follow {
    jobs: HashMap<String, JobLog>,
    /// With `--service`: whether each job has that service.
    has_service: HashMap<String, bool>,
}

/// Whether a log exists: false when the server says 404 (a job without
/// that service). Asks from past any log's end, so no log is downloaded.
pub(crate) fn exists(api: &Api, path: &str) -> Result<bool> {
    let resp = api.get(&format!("{path}?offset={}", i64::MAX)).send()?;
    if resp.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(false);
    }
    if !resp.status().is_success() {
        return Err(anyhow::Error::msg(error(resp)));
    }
    Ok(true)
}

#[derive(Default)]
pub(crate) struct JobLog {
    attempt: i32,
    /// The thread streaming this attempt's log, with `--follow`.
    stream: Option<std::thread::JoinHandle<std::result::Result<(), String>>>,
    complete: bool,
}

/// One attempt's log stream, printed as it comes.
pub(crate) struct LogStream {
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
        // Tries in a row that got nowhere.
        let mut failures = 0;
        loop {
            // How long to wait before reconnecting.
            let mut wait = Duration::from_secs(1);
            let mut req = self.api.stream(&self.path);
            if let Some(id) = &last_id {
                req = req.header("last-event-id", id);
            }
            let err = match req.send() {
                Ok(resp) if resp.status().is_success() => {
                    let before = last_id.clone();
                    let err = match self.read(resp, &mut last_id, &mut partial) {
                        Ok(true) => return Ok(()),
                        Ok(false) => "the stream closed early".to_string(),
                        Err(e) => e.to_string(),
                    };
                    // It got somewhere: a long follow may reconnect any
                    // number of times.
                    if last_id != before {
                        failures = 0;
                    }
                    err
                }
                // Refused for now (429: too many streams open, or requests
                // sent): the server says when to come back, and it isn't
                // a failure. A run with more jobs than the stream cap
                // follows the rest as places come free.
                Ok(resp)
                    if resp.status() == reqwest::StatusCode::TOO_MANY_REQUESTS
                        && let Some(after) = short_retry_after(&resp) =>
                {
                    std::thread::sleep(after.max(wait));
                    continue;
                }
                // Busy (503): wait as asked, if that is short.
                Ok(resp) if let Some(after) = short_retry_after(&resp) => {
                    wait = after.max(wait);
                    error(resp)
                }
                Ok(resp) if resp.status().is_client_error() => {
                    return Err(anyhow::Error::msg(error(resp)));
                }
                Ok(resp) => error(resp),
                Err(e) => e.to_string(),
            };
            failures += 1;
            if failures >= 30 {
                return Err(anyhow::anyhow!("following {}'s log: {err}", self.job));
            }
            std::thread::sleep(wait);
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

/// Whether `--job wanted` picks the job `name`: the job itself, a matrix
/// by its key (all its instances), or a job group or template by its key
/// (all its jobs, `<key>/<job>`).
fn picks(wanted: &str, name: &str, matrix_of: Option<&str>) -> bool {
    wanted == name
        || matrix_of == Some(wanted)
        || name
            .strip_prefix(wanted)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// Complete lines of `text`, after what is left in `partial`, each prefixed
/// with the job's name padded to `width`. An unfinished last line stays in
/// `partial`.
pub(crate) fn prefix(job: &str, width: usize, text: &str, partial: &mut String) -> String {
    partial.push_str(text);
    let mut out = String::new();
    while let Some(end) = partial.find('\n') {
        let line: String = partial.drain(..=end).collect();
        out.push_str(&format!("{job:width$} | {line}"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn job_picks_groups_and_matrices() {
        assert!(picks("lint", "lint", None));
        assert!(picks("test", "test/unit", None));
        assert!(picks("test", "test/unit (linux)", Some("test/unit")));
        assert!(picks("test/unit", "test/unit (linux)", Some("test/unit")));
        assert!(picks("test/unit", "test/unit", None));
        assert!(!picks("test", "tests/unit", None));
        assert!(!picks("test", "testing", None));
        assert!(!picks("test/u", "test/unit", None));
    }

    #[test]
    fn a_follower_refused_for_a_moment_reconnects() {
        use crate::api::tests::{answer, limited, serve};
        let end =
            format!("event: {LOG_END_EVENT}\ndata: {{\"attempt\":1,\"result\":\"passed\"}}\n\n");
        let (api, t) = serve(vec![
            limited(1),
            answer("200 OK", "content-type: text/event-stream\r\n", &end),
        ]);
        let start = std::time::Instant::now();
        LogStream {
            api,
            path: "/log/stream".into(),
            job: "build".into(),
            width: 5,
        }
        .follow()
        .unwrap();
        assert!(start.elapsed() >= Duration::from_secs(1), "it waited");
        assert_eq!(t.join().unwrap().len(), 2);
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
}
