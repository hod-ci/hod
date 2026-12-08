//! End to end: an in-process hod-server, a local git repository, and real
//! `hod runner` processes running jobs in Docker; the CLI watches and
//! cancels them. Covers a run with outputs passed between jobs, `hod logs`,
//! `hod cancel`, `hod rerun`, reason codes of real failures, and a runner
//! killed mid-job (its job is requeued and finished by another runner). Skipped without Docker or Postgres, unless
//! `HOD_REQUIRE_DOCKER` / `HOD_REQUIRE_DB` are set.

use std::path::PathBuf;
use std::process::{Child, Output, Stdio};
use std::time::{Duration, Instant};

use hod_api::{Job, JobResult, JobStatus, ReasonCode, Run, RunResult, RunStatus};
use hod_executor::Docker;
use hod_server::testing::{
    GitRepo, TEST_RUNNER_TOKEN, TEST_RUNNER_TOKEN_UNPROTECTED, TEST_TOKEN, TestServer,
};

const PIPELINE: &str = r#"version: 0
on: [push]
jobs:
  make:
    image: alpine:3.22
    steps:
      - name: write
        run: mkdir -p out && echo "made by make" > out/a.txt && echo wrote it
        files: [out/]
  use:
    needs: [make]
    image: alpine:3.22
    steps:
      - run: cat out/a.txt
      - run: test -z "${HOD_RUNNER_TOKEN+set}" && echo no runner token
"#;

/// `flaky` fails on the run's first attempt, and reads `make`'s output.
const FLAKY: &str = r#"version: 0
on: [push]
jobs:
  make:
    image: alpine:3.22
    steps:
      - run: mkdir -p out && echo "made on attempt $HOD_RUN_ATTEMPT" > out/a.txt
        files: [out/]
  flaky:
    needs: [make]
    image: alpine:3.22
    steps:
      - run: cat out/a.txt && test "$HOD_RUN_ATTEMPT" != 1
  after:
    needs: [flaky]
    image: alpine:3.22
    steps:
      - run: echo after
"#;

const SLOW: &str = r#"version: 0
on: [push]
jobs:
  slow:
    image: alpine:3.22
    steps:
      - run: echo started && sleep 8 && echo finished
"#;

/// A `hod runner` process, killed when dropped.
const FAILS: &str = r#"version: 0
on: [push]
jobs:
  build:
    image: alpine:3.22
    steps:
      - run: echo building && exit 1
  deploy:
    needs: [build]
    image: alpine:3.22
    steps:
      - run: echo deploying
"#;

struct Runner {
    child: Child,
    work: PathBuf,
}

impl Runner {
    fn start(s: &TestServer, name: &str) -> Runner {
        Runner::start_with(s, name, &[])
    }

    fn start_with(s: &TestServer, name: &str, args: &[&str]) -> Runner {
        Runner::start_full(s, &s.url, name, args, None)
    }

    /// An unprotected runner: it takes other branches' and pull requests'
    /// jobs (KIL-198).
    fn start_unprotected(s: &TestServer, name: &str) -> Runner {
        Runner::start_token(s, &s.url, name, &[], None, TEST_RUNNER_TOKEN_UNPROTECTED)
    }

    /// A runner of `s` that reaches it at `url` (through a proxy, say),
    /// writing its stderr to `log` if given.
    fn start_full(
        s: &TestServer,
        url: &str,
        name: &str,
        args: &[&str],
        log: Option<&std::path::Path>,
    ) -> Runner {
        Runner::start_token(s, url, name, args, log, TEST_RUNNER_TOKEN)
    }

    fn start_token(
        s: &TestServer,
        url: &str,
        name: &str,
        args: &[&str],
        log: Option<&std::path::Path>,
        token: &str,
    ) -> Runner {
        let work = crate::tmp(&format!("runner-{name}"));
        let _ = std::fs::remove_dir_all(&work);
        // Not under the work dir: jobs leave root-owned files there, which
        // can keep it from being removed.
        let state = crate::tmp(&format!("runner-{name}-state"));
        let _ = std::fs::remove_dir_all(&state);
        let mut c = crate::hod_cmd();
        c.args([
            "runner",
            "start",
            "--server",
            url,
            "--name",
            name,
            "--work-dir",
        ])
        .arg(&work)
        .arg("--state-dir")
        .arg(&state)
        .args(args)
        .env("HOD_RUNNER_TOKEN", token)
        .env("HOD_GIT_PROTOCOLS", "file")
        .stdout(Stdio::null())
        .stderr(match log {
            Some(p) => Stdio::from(std::fs::File::create(p).unwrap()),
            None => Stdio::inherit(),
        });
        if std::env::var("HOD_DOCKER_NETWORK").is_err() {
            c.env_remove("HOD_DOCKER_NETWORK");
        }
        if let Some(ca) = &s.ca_cert {
            c.arg("--ca-cert").arg(ca);
        }
        Runner {
            child: c.spawn().unwrap(),
            work,
        }
    }

    /// Kills the runner at once, as a crash would: no chance to stop or
    /// complete its jobs.
    fn kill(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for Runner {
    fn drop(&mut self) {
        self.kill();
        let _ = std::fs::remove_dir_all(&self.work);
    }
}

/// Runs the hod CLI against `s` on a blocking thread.
async fn hod(s: &TestServer, args: &[&str]) -> Output {
    hod_started(s, args).await.unwrap()
}

/// Starts the hod CLI against `s` on a blocking thread.
fn hod_started(s: &TestServer, args: &[&str]) -> tokio::task::JoinHandle<Output> {
    let server = s.url.clone();
    let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
    tokio::task::spawn_blocking(move || {
        crate::hod_cmd()
            .args(&args)
            .env("HOD_SERVER", server)
            .env("HOD_TOKEN", TEST_TOKEN)
            .output()
            .unwrap()
    })
}

fn text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

async fn setup(name: &str, pipeline: &str) -> Option<(TestServer, GitRepo)> {
    if !Docker::available_for_tests() {
        return None;
    }
    let s = TestServer::start_with(TestServer::e2e_settings()).await?;
    let repo = GitRepo::new(name, &[(".hod/pipeline.yaml", pipeline)]);
    Some((s, repo))
}

async fn trigger(s: &TestServer, repo: &GitRepo) -> Run {
    let sha = repo.git(&["rev-parse", "HEAD"]);
    let r = hod_tls::client()
        .post(format!("{}/api/v1/orgs/acme/runs", s.url))
        .bearer_auth(TEST_TOKEN)
        .json(&serde_json::json!({"repo_url": repo.url(), "sha": sha}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 201);
    r.json().await.unwrap()
}

async fn get_run(s: &TestServer, run: &Run) -> Run {
    hod_tls::client()
        .get(format!(
            "{}/api/v1/orgs/acme/projects/{}/runs/{}",
            s.url, run.project, run.number
        ))
        .bearer_auth(TEST_TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap()
}

/// Polls until `done` holds for the run, or panics after `limit`.
async fn wait_for(s: &TestServer, run: &Run, limit: Duration, done: impl Fn(&Run) -> bool) -> Run {
    let deadline = Instant::now() + limit;
    loop {
        let now = get_run(s, run).await;
        if done(&now) {
            return now;
        }
        assert!(
            Instant::now() < deadline,
            "timed out; the run is {:?}",
            now.jobs
                .iter()
                .map(|j| (&j.name, j.status, &j.reason))
                .collect::<Vec<_>>()
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

fn job<'a>(run: &'a Run, name: &str) -> &'a hod_api::Job {
    run.jobs.iter().find(|j| j.name == name).unwrap()
}

fn ended(r: &Run) -> bool {
    r.status == RunStatus::Ended
}

/// A job with its attempts.
async fn get_job(s: &TestServer, run: &Run, name: &str) -> Job {
    hod_tls::client()
        .get(format!(
            "{}/api/v1/orgs/acme/projects/{}/runs/{}/jobs/{name}",
            s.url, run.project, run.number
        ))
        .bearer_auth(TEST_TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_runner_runs_a_pipeline_and_logs_follow_it() {
    let Some((s, repo)) = setup("e2e-run", PIPELINE).await else {
        return;
    };
    let _runner = Runner::start(&s, "e2e-run");
    let run = trigger(&s, &repo).await;
    let name = format!("{}#{}", run.project, run.number);

    // hod logs -f follows the run to its end, and exits 0 on success.
    let out = hod(&s, &["logs", &name, "-f"]).await;
    let log = text(&out);
    assert!(out.status.success(), "{log}");
    assert!(log.contains("make | wrote it"), "{log}");
    assert!(
        log.contains("use  | made by make"),
        "the output reached the job that needs it:\n{log}"
    );
    // The runner was started with HOD_RUNNER_TOKEN; a step never sees it.
    assert!(log.contains("use  | no runner token"), "{log}");
    assert!(log.contains(&format!("run {name} success")), "{log}");

    let done = get_run(&s, &run).await;
    assert_eq!(
        (done.status, done.result),
        (RunStatus::Ended, Some(RunResult::Success))
    );
    assert!(done.jobs.iter().all(|j| j.attempt == 1), "{:?}", done.jobs);

    // hod run list lists it.
    let out = hod(&s, &["run", "list"]).await;
    assert!(
        text(&out).contains(&format!("{name}  success")),
        "{}",
        text(&out)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn logs_of_a_run_with_a_skipped_job() {
    let Some((s, repo)) = setup("e2e-skipped", FAILS).await else {
        return;
    };
    let _runner = Runner::start(&s, "e2e-skipped");
    let run = trigger(&s, &repo).await;
    let name = format!("{}#{}", run.project, run.number);

    // deploy is skipped and never gets an attempt: it has no log, which
    // isn't an error.
    let out = hod(&s, &["logs", &name, "-f"]).await;
    let log = text(&out);
    assert!(log.contains("| building"), "{log}");
    assert!(log.contains(&format!("run {name} failure")), "{log}");
    assert!(!log.contains("no attempt"), "{log}");
    assert_eq!(
        job(&get_run(&s, &run).await, "deploy").result,
        Some(JobResult::Skipped)
    );

    let out = hod(&s, &["logs", &name]).await;
    assert!(out.status.success(), "{}", text(&out));
    assert!(text(&out).contains("| building"), "{}", text(&out));
}

#[tokio::test(flavor = "multi_thread")]
async fn hod_cancel_stops_a_running_job() {
    let Some((s, repo)) = setup("e2e-cancel", SLOW).await else {
        return;
    };
    let _runner = Runner::start(&s, "e2e-cancel");
    let run = trigger(&s, &repo).await;
    let name = format!("{}#{}", run.project, run.number);
    // Wait until the step itself runs: the job is running from the moment
    // its runner reports it, before the step prints anything.
    let deadline = Instant::now() + Duration::from_secs(60);
    while !text(&hod(&s, &["logs", &name, "--job", "slow"]).await).contains("slow | started") {
        assert!(Instant::now() < deadline, "the step never started");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }

    let t = Instant::now();
    let out = hod(&s, &["run", "cancel", &name]).await;
    assert!(out.status.success(), "{}", text(&out));
    let done = wait_for(&s, &run, Duration::from_secs(20), ended).await;
    assert_eq!(done.result, Some(RunResult::Cancelled));
    // Well before the step would have finished by itself (8 s), within the
    // 2 s grace period plus a heartbeat or two.
    assert!(
        t.elapsed() < Duration::from_secs(7),
        "took {:?}",
        t.elapsed()
    );
    assert_eq!(job(&done, "slow").result, Some(JobResult::Cancelled));
    assert_eq!(job(&done, "slow").reason_code, Some(ReasonCode::Cancelled));
    let out = hod(&s, &["logs", &name, "--job", "slow"]).await;
    assert!(text(&out).contains("slow | started"), "{}", text(&out));
    assert!(!text(&out).contains("finished"), "{}", text(&out));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_killed_runners_job_is_requeued_and_finished_elsewhere() {
    let Some((s, repo)) = setup("e2e-kill", SLOW).await else {
        return;
    };
    let mut first = Runner::start(&s, "e2e-kill-1");
    let run = trigger(&s, &repo).await;
    wait_for(&s, &run, Duration::from_secs(60), |r| {
        job(r, "slow").status == JobStatus::Running
    })
    .await;

    first.kill();
    let _second = Runner::start(&s, "e2e-kill-2");
    // The server's clock moves past the lease: the job is queued again, and
    // the second runner runs it from the start.
    s.advance(TestServer::e2e_settings().lease_ttl + Duration::from_secs(1));
    let done = wait_for(&s, &run, Duration::from_secs(60), ended).await;
    assert_eq!(done.result, Some(RunResult::Success));
    let slow = get_job(&s, &run, "slow").await;
    assert_eq!(slow.attempt, 2);
    assert_eq!(
        slow.attempts
            .iter()
            .map(|a| (a.result, a.reason_code))
            .collect::<Vec<_>>(),
        [
            (Some(JobResult::Error), Some(ReasonCode::RunnerLost)),
            (Some(JobResult::Success), None)
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn hod_rerun_reruns_only_the_failed_job_and_its_dependents() {
    let Some((s, repo)) = setup("e2e-rerun", FLAKY).await else {
        return;
    };
    let _runner = Runner::start(&s, "e2e-rerun");
    let run = trigger(&s, &repo).await;
    let name = format!("{}#{}", run.project, run.number);
    let first = wait_for(&s, &run, Duration::from_secs(90), ended).await;
    assert_eq!(first.result, Some(RunResult::Failure));
    assert_eq!(job(&first, "flaky").reason_code, Some(ReasonCode::Script));
    assert_eq!(
        job(&first, "after").reason_code,
        Some(ReasonCode::Dependency)
    );

    // A run that has ended can be rerun; only flaky and after run again.
    let out = hod(&s, &["run", "rerun", &name]).await;
    assert!(out.status.success(), "{}", text(&out));
    assert!(text(&out).contains("attempt 2"), "{}", text(&out));
    let second = wait_for(&s, &run, Duration::from_secs(90), ended).await;
    assert_eq!(
        (second.result, second.attempt),
        (Some(RunResult::Success), 2)
    );
    let (make, flaky, after) = (
        job(&second, "make"),
        job(&second, "flaky"),
        job(&second, "after"),
    );
    assert_eq!(
        (make.attempt, make.run_attempt),
        (1, 1),
        "make didn't run again"
    );
    assert_eq!((flaky.attempt, flaky.run_attempt), (2, 2));
    assert_eq!((after.attempt, after.run_attempt), (1, 2));

    // make's output from attempt 1 still reached flaky; each attempt keeps
    // its own log.
    let out = hod(&s, &["logs", &name, "--job", "flaky"]).await;
    assert!(
        text(&out).contains("flaky | made on attempt 1"),
        "{}",
        text(&out)
    );
    let log = hod_tls::client()
        .get(format!(
            "{}/api/v1/orgs/acme/projects/{}/runs/{}/jobs/flaky/log?attempt=1",
            s.url, run.project, run.number
        ))
        .bearer_auth(TEST_TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(log.headers()["hod-log-complete"], "true");
    assert!(log.text().await.unwrap().contains("made on attempt 1"));

    // Nothing failed any more.
    let out = hod(&s, &["run", "rerun", &name]).await;
    assert!(!out.status.success());
    assert!(text(&out).contains("nothing to rerun"), "{}", text(&out));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_checkout_is_an_error() {
    let Some((s, repo)) = setup("e2e-checkout", SLOW).await else {
        return;
    };
    let run = trigger(&s, &repo).await;
    // The server fetched the pipeline; the repository goes away before a
    // runner can clone it.
    std::fs::remove_dir_all(repo.path()).unwrap();
    let _runner = Runner::start(&s, "e2e-checkout");
    let done = wait_for(&s, &run, Duration::from_secs(60), ended).await;
    assert_eq!(done.result, Some(RunResult::Failure));
    let slow = job(&done, "slow");
    assert_eq!(
        (slow.result, slow.reason_code),
        (Some(JobResult::Error), Some(ReasonCode::Checkout))
    );
    assert_eq!(slow.attempt, 1, "a runner's error isn't retried");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_docker_job_runs_on_a_runner_that_allows_docker() {
    let pipeline = "version: 0\non: [push]\njobs:\n  dind:\n    image: alpine:3.22\n    docker: true\n    steps:\n      - run: docker run --rm alpine:3.22 echo from the job daemon\n";
    let Some((s, repo)) = setup("e2e-dind", pipeline).await else {
        return;
    };
    let _plain = Runner::start(&s, "e2e-dind-plain");
    let _docker = Runner::start_with(&s, "e2e-dind", &["--allow-docker"]);
    let run = trigger(&s, &repo).await;
    let name = format!("{}#{}", run.project, run.number);

    let out = hod(&s, &["logs", &name, "-f"]).await;
    let log = text(&out);
    assert!(out.status.success(), "{log}");
    assert!(log.contains("dind | from the job daemon"), "{log}");
    assert!(log.contains("dind | starting Docker daemon"), "{log}");
}

#[tokio::test(flavor = "multi_thread")]
async fn services_run_on_runners_and_their_logs_are_served() {
    let pipeline = r#"version: 0
on: [push]
jobs:
  test:
    image: alpine:3.22
    services:
      redis: redis:7
    steps:
      - run: printf 'PING\r\n' | nc -w 2 redis 6379
  plain:
    image: alpine:3.22
    steps:
      - run: echo no services
"#;
    let Some((s, repo)) = setup("e2e-services", pipeline).await else {
        return;
    };
    let _runner = Runner::start(&s, "e2e-services");
    let run = trigger(&s, &repo).await;
    let name = format!("{}#{}", run.project, run.number);

    // Following the service's log streams it until the run ends; jobs
    // without the service are left out.
    let out = hod(&s, &["logs", &name, "-f", "--service", "redis"]).await;
    let log = text(&out);
    assert!(out.status.success(), "{log}");
    assert!(
        log.contains("test/redis")
            && log.contains("| 1:M")
            && log.contains("Ready to accept connections"),
        "{log}"
    );
    assert!(!log.contains("plain"), "{log}");
    let out = hod(&s, &["logs", &name, "--job", "test"]).await;
    let log = text(&out);
    assert!(log.contains("+PONG"), "{log}");
    assert!(log.contains("service redis is ready"), "{log}");

    let job = get_job(&s, &run, "test").await;
    let services = &job.attempts[0].services;
    assert_eq!(services.len(), 1, "{services:?}");
    assert_eq!(
        (services[0].name.as_str(), services[0].image.as_str()),
        ("redis", "redis:7")
    );
    assert_eq!(services[0].status, hod_api::ServiceStatus::Ready);

    // Once archived, the log is read from blob storage.
    let url = format!(
        "{}/api/v1/orgs/acme/projects/{}/runs/{}/jobs/test/services/redis/log",
        s.url, run.project, run.number
    );
    let client = hod_tls::client();
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let r = client
            .get(&url)
            .bearer_auth(TEST_TOKEN)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let complete = r.headers()["hod-log-complete"] == "true";
        let body = r.text().await.unwrap();
        if complete {
            assert!(body.contains("Ready to accept connections"), "{body}");
            break;
        }
        assert!(Instant::now() < deadline, "the log never completed");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let r = client
        .get(url.replace("/redis/", "/nope/"))
        .bearer_auth(TEST_TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 404);
}

/// `make` is cached by `src.txt`; `use` reads its output.
const CACHED: &str = r#"version: 0
on: [push]
jobs:
  make:
    image: alpine:3.22
    steps:
      - name: build
        run: sleep 2 && mkdir -p out && cp src.txt out/a.txt
        cache:
          inputs: [src.txt]
        files: [out/]
  use:
    needs: [make]
    image: alpine:3.22
    steps:
      - run: cat out/a.txt
"#;

/// How the first step of `name` ended in each attempt. Under load a lease
/// can run out and the job run again, and the retry hits the entry its
/// first attempt stored.
async fn first_steps(s: &TestServer, run: &Run, name: &str) -> Vec<hod_api::StepOutcome> {
    let j = get_job(s, run, name).await;
    j.attempts
        .iter()
        .filter_map(|a| a.steps.first()?.outcome)
        .collect()
}

/// The step ran (in its first attempt).
async fn ran(s: &TestServer, run: &Run, name: &str) -> bool {
    first_steps(s, run, name).await.first() == Some(&hod_api::StepOutcome::Success)
}

/// The cache skipped the step in every attempt.
async fn cached(s: &TestServer, run: &Run, name: &str) -> bool {
    let o = first_steps(s, run, name).await;
    !o.is_empty() && o.iter().all(|o| *o == hod_api::StepOutcome::Cached)
}

/// Failed jobs keep the files they wrote (Buildkite's artifact_paths).
const FAILED_FILES: &str = r#"version: 0
on: [push]
jobs:
  crash:
    image: alpine:3.22
    steps:
      - run: mkdir -p out && echo boom > out/crash && exit 3
        files: [out/]
  soft:
    allow_failure: true
    image: alpine:3.22
    steps:
      - run: echo partial > soft.txt && exit 1
        files: [soft.txt]
  after:
    needs: [soft]
    image: alpine:3.22
    steps:
      - run: test "$(cat soft.txt)" = partial
"#;

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_jobs_files_are_kept_on_the_server() {
    let Some((s, repo)) = setup("e2e-failed-files", FAILED_FILES).await else {
        return;
    };
    let _r = Runner::start(&s, "failed-files");
    let run = trigger(&s, &repo).await;
    let run = wait_for(&s, &run, Duration::from_secs(120), ended).await;
    assert_eq!(run.result, Some(RunResult::Failure));
    let crash = get_job(&s, &run, "crash").await;
    let kept: i64 = sqlx::query_scalar("SELECT count(*) FROM job_files WHERE job_id::text = $1")
        .bind(&crash.id)
        .fetch_one(s.app.store.pool())
        .await
        .unwrap();
    assert_eq!(kept, 1, "the failed job's files");
    // An allowed failure reads as a success: what needs it gets its files.
    let after = get_job(&s, &run, "after").await;
    assert_eq!(after.result, Some(JobResult::Success), "{after:?}");
}

async fn cache_entries(s: &TestServer) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM cache_entries")
        .fetch_one(s.app.store.pool())
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_step_cached_on_the_server_is_skipped_by_the_next_run() {
    let Some((s, repo)) = setup("e2e-cache", CACHED).await else {
        return;
    };
    repo.commit(&[("src.txt", "version 1\n")]);
    let _r = Runner::start(&s, "cache");
    let limit = Duration::from_secs(120);

    let first = trigger(&s, &repo).await;
    let first = wait_for(&s, &first, limit, ended).await;
    assert_eq!(first.result, Some(RunResult::Success));
    assert!(ran(&s, &first, "make").await);

    // A commit that doesn't touch the inputs: skipped, and its outputs
    // still reach the job that needs them.
    repo.commit(&[("README.md", "docs only\n")]);
    let second = trigger(&s, &repo).await;
    let second = wait_for(&s, &second, limit, ended).await;
    assert_eq!(second.result, Some(RunResult::Success));
    assert!(cached(&s, &second, "make").await);
    let name = format!("{}#{}", second.project, second.number);
    let log = text(&hod(&s, &["logs", &name, "--job", "use"]).await);
    assert!(log.contains("version 1"), "{log}");

    // Changed inputs run it again.
    repo.commit(&[("src.txt", "version 2\n")]);
    let third = trigger(&s, &repo).await;
    let third = wait_for(&s, &third, limit, ended).await;
    assert!(ran(&s, &third, "make").await);
    assert_eq!(cache_entries(&s).await, 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn two_runners_racing_on_one_key_leave_one_entry() {
    let Some((s, repo)) = setup("e2e-cache-race", CACHED).await else {
        return;
    };
    repo.commit(&[("src.txt", "same\n")]);
    let _a = Runner::start(&s, "race-a");
    let _b = Runner::start(&s, "race-b");
    let limit = Duration::from_secs(120);
    let one = trigger(&s, &repo).await;
    let two = trigger(&s, &repo).await;
    let one = wait_for(&s, &one, limit, ended).await;
    let two = wait_for(&s, &two, limit, ended).await;
    assert_eq!(one.result, Some(RunResult::Success));
    assert_eq!(two.result, Some(RunResult::Success));
    // Usually both ran it side by side (2 s each), the one that committed
    // second lost, and one entry was kept. (The server's tests race two
    // commits deterministically.)
    assert!(ran(&s, &one, "make").await || ran(&s, &two, "make").await);
    assert_eq!(cache_entries(&s).await, 1);
    let three = trigger(&s, &repo).await;
    let three = wait_for(&s, &three, limit, ended).await;
    assert!(cached(&s, &three, "make").await);
}

const DEPS: &str = r#"version: 0
on: [push]
jobs:
  deps:
    image: alpine:3.22
    cache:
      - paths: [/opt/deps]
        key_files: [lock.txt]
    steps:
      - run: |
          echo "found: $(cat /opt/deps/f 2>/dev/null)"
          mkdir -p /opt/deps && echo "from $HOD_REF" > /opt/deps/f
"#;

#[tokio::test(flavor = "multi_thread")]
async fn a_branch_run_restores_the_default_branchs_dependency_cache() {
    let Some((s, repo)) = setup("e2e-deps", DEPS).await else {
        return;
    };
    repo.commit(&[("lock.txt", "v1\n")]);
    repo.git(&["branch", "feature"]);
    let _r = Runner::start(&s, "deps");
    let limit = Duration::from_secs(120);
    let log = |run: Run| {
        let s = &s;
        async move {
            let name = format!("{}#{}", run.project, run.number);
            text(&hod(s, &["logs", &name, "--job", "deps"]).await)
        }
    };

    let main = trigger(&s, &repo).await;
    let main = wait_for(&s, &main, limit, ended).await;
    assert_eq!(main.result, Some(RunResult::Success));
    let first = log(main).await;
    assert!(first.contains("nothing to restore yet"), "{first}");
    assert!(first.contains("saved ("), "{first}");

    // Another branch's jobs run only on an unprotected runner (KIL-198).
    let _unprotected = Runner::start_unprotected(&s, "deps-unprotected");
    let sha = repo.git(&["rev-parse", "HEAD"]);
    let r = hod_tls::client()
        .post(format!("{}/api/v1/orgs/acme/runs", s.url))
        .bearer_auth(TEST_TOKEN)
        .json(&serde_json::json!({"repo_url": repo.url(), "sha": sha, "ref": "feature"}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 201);
    let branch: Run = r.json().await.unwrap();
    let branch = wait_for(&s, &branch, limit, ended).await;
    assert_eq!(branch.result, Some(RunResult::Success));
    let second = log(branch).await;
    assert!(second.contains("found: from refs/heads/trunk"), "{second}");
    assert!(second.contains(": restored ("), "{second}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_cli_reaches_an_https_server_with_its_ca() {
    let Some(s) = TestServer::start_opts(hod_server::testing::TestOptions {
        tls: true,
        runner: TestServer::e2e_settings(),
        ..Default::default()
    })
    .await
    else {
        return;
    };
    let ca = s.ca_cert.clone().unwrap();
    let out = hod(&s, &["run", "list", "--ca-cert", ca.to_str().unwrap()]).await;
    assert!(out.status.success(), "{}", text(&out));
    assert!(text(&out).contains("no runs"), "{}", text(&out));
    // Without the CA the certificate isn't trusted.
    let out = hod(&s, &["run", "list"]).await;
    assert!(!out.status.success(), "{}", text(&out));
    // Plain http to another machine is refused before anything is sent.
    let out = tokio::task::spawn_blocking(|| {
        crate::hod_cmd()
            .args(["run", "list", "--server", "http://ci.example.invalid"])
            .env("HOD_TOKEN", TEST_TOKEN)
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    assert!(!out.status.success());
    assert!(text(&out).contains("--insecure-http"), "{}", text(&out));
}

const TWO_JOBS: &str = r#"version: 0
on: [push]
jobs:
  one:
    image: alpine:3.22
    steps: [{run: echo one}]
  two:
    image: alpine:3.22
    steps: [{run: echo two}]
"#;

/// Starts `hod runner --ephemeral` with `token`.
fn ephemeral(s: &TestServer, name: &str, token: &str) -> Child {
    let work = crate::tmp(&format!("runner-{name}"));
    let _ = std::fs::remove_dir_all(&work);
    let mut c = crate::hod_cmd();
    c.args([
        "runner",
        "start",
        "--ephemeral",
        "--server",
        &s.url,
        "--name",
        name,
        "--work-dir",
    ])
    .arg(&work)
    .env("HOD_RUNNER_TOKEN", token)
    .env("HOD_GIT_PROTOCOLS", "file")
    .stdout(Stdio::null())
    .stderr(Stdio::piped());
    if std::env::var("HOD_DOCKER_NETWORK").is_err() {
        c.env_remove("HOD_DOCKER_NETWORK");
    }
    c.spawn().unwrap()
}

/// Waits up to `limit` for `child` to exit.
async fn exits(mut child: Child, limit: Duration) -> Output {
    let deadline = Instant::now() + limit;
    while child.try_wait().unwrap().is_none() {
        if Instant::now() > deadline {
            let _ = child.kill();
            panic!("the runner didn't exit within {limit:?}");
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    child.wait_with_output().unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn an_ephemeral_runner_runs_one_job_and_exits() {
    let Some((s, repo)) = setup("runner-ephemeral", TWO_JOBS).await else {
        return;
    };
    // A one-time token, as an autoscaler would make for each runner.
    let t: hod_api::RunnerToken = hod_tls::client()
        .post(format!("{}/api/v1/orgs/acme/runner-tokens", s.url))
        .bearer_auth(TEST_TOKEN)
        .json(&serde_json::json!({"one_time": true, "trust": "protected"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let token = t.token.unwrap();
    let run = trigger(&s, &repo).await;
    let out = exits(
        ephemeral(&s, "ephemeral-1", &token),
        Duration::from_secs(90),
    )
    .await;
    assert!(out.status.success(), "{}", text(&out));

    // One job ran; the other waits for another runner.
    let run = get_run(&s, &run).await;
    let ended: Vec<&str> = run
        .jobs
        .iter()
        .filter(|j| j.status == JobStatus::Ended)
        .map(|j| j.name.as_str())
        .collect();
    assert_eq!(ended.len(), 1, "{:#?}", run.jobs);
    assert!(
        run.jobs.iter().any(|j| j.status == JobStatus::Queued),
        "{:#?}",
        run.jobs
    );

    // The token was for one runner: a second one can't register with it.
    let out = exits(
        ephemeral(&s, "ephemeral-2", &token),
        Duration::from_secs(30),
    )
    .await;
    assert!(!out.status.success());
    assert!(text(&out).contains("registration token"), "{}", text(&out));
}

/// Waits until `log` contains `line`; returns when it was first seen.
async fn logged(log: &std::path::Path, line: &str, limit: Duration) -> time::OffsetDateTime {
    let deadline = Instant::now() + limit;
    loop {
        let text = std::fs::read_to_string(log).unwrap_or_default();
        if text.contains(line) {
            return time::OffsetDateTime::now_utc();
        }
        assert!(
            Instant::now() < deadline,
            "no {line:?} in the runner's log:\n{text}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_runner_cut_off_stops_its_job_before_it_runs_elsewhere() {
    // Longer than the fence takes (two thirds of the 10 s lease, so about
    // 7 s after the cut), with room for a loaded machine. Both attempts run
    // it, so it is most of this test's time.
    const LONG: &str = r#"version: 0
on: [push]
jobs:
  slow:
    image: alpine:3.22
    steps:
      - run: echo started && sleep 15 && echo finished
"#;
    let Some((s, repo)) = setup("e2e-cut", LONG).await else {
        return;
    };
    let proxy = hod_server::testing::TcpProxy::start(&s.url).await;
    let log = crate::tmp("runner-e2e-cut-1.log");
    let _first = Runner::start_full(&s, &proxy.url, "e2e-cut-1", &[], Some(&log));
    let run = trigger(&s, &repo).await;
    wait_for(&s, &run, Duration::from_secs(60), |r| {
        job(r, "slow").status == JobStatus::Running
    })
    .await;

    // The runner can't reach the server: it fences its job, which never
    // completes, before the lease runs out on the server.
    proxy.cut();
    let fenced = logged(
        &log,
        "stopped slow (attempt 1) without completing it",
        Duration::from_secs(30),
    )
    .await;
    // Once it has, the server's clock moves past the lease, rather than the
    // test waiting out the rest of it.
    let _second = Runner::start(&s, "e2e-cut-2");
    s.advance(TestServer::e2e_settings().lease_ttl);
    let done = wait_for(&s, &run, Duration::from_secs(120), ended).await;
    assert_eq!(done.result, Some(RunResult::Success));
    let slow = get_job(&s, &run, "slow").await;
    let results: Vec<_> = slow
        .attempts
        .iter()
        .map(|a| (a.result, a.reason_code))
        .collect();
    assert_eq!(
        results,
        [
            (Some(JobResult::Error), Some(ReasonCode::RunnerLost)),
            (Some(JobResult::Success), None)
        ]
    );
    // The two copies never ran at once: the second started after the first
    // had stopped. The server's times are ahead by the advance.
    let second_start = slow.attempts[1].started_at.unwrap() - s.app.clock.ahead();
    assert!(
        second_start > fenced,
        "attempt 2 started at {second_start}, attempt 1 stopped at {fenced}"
    );

    // Back on the network, the first runner doesn't complete its old
    // attempt: the job keeps the second attempt's result.
    proxy.restore();
    tokio::time::sleep(Duration::from_secs(3)).await;
    let slow = get_job(&s, &run, "slow").await;
    assert_eq!((slow.attempt, slow.result), (2, Some(JobResult::Success)));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_restart_mid_run_loses_no_state() {
    let Some((mut s, repo)) = setup("e2e-restart", SLOW).await else {
        return;
    };
    let _runner = Runner::start(&s, "e2e-restart");
    let run = trigger(&s, &repo).await;
    wait_for(&s, &run, Duration::from_secs(60), |r| {
        job(r, "slow").status == JobStatus::Running
    })
    .await;

    // Wait for the first line, so the old server has stored part of the log.
    let name = format!("{}#{}", run.project, run.number);
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    let has_line = |out: &str, line: &str| out.lines().any(|l| l.trim_end().ends_with(line));
    while !has_line(&text(&hod(&s, &["logs", &name]).await), "started") {
        assert!(
            std::time::Instant::now() < deadline,
            "the job never started"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }

    // A follower reconnects across the restart.
    let follower = hod_started(&s, &["logs", &name, "-f"]);
    tokio::time::sleep(Duration::from_millis(500)).await;

    // The server dies and comes back within the lease: the runner keeps
    // its job, and the run finishes as if nothing happened.
    s.restart().await;
    let done = wait_for(&s, &run, Duration::from_secs(60), ended).await;
    assert_eq!(done.result, Some(RunResult::Success), "{done:#?}");
    let slow = get_job(&s, &run, "slow").await;
    assert_eq!(slow.attempt, 1, "the job wasn't run again: {slow:#?}");
    // The whole log is there: what the old server stored, and the rest.
    let out = text(&hod(&s, &["logs", &name]).await);
    assert!(
        has_line(&out, "started") && has_line(&out, "finished"),
        "{out}"
    );
    let followed = follower.await.unwrap();
    let out = text(&followed);
    assert!(followed.status.success(), "{out}");
    assert_eq!(
        out.lines()
            .filter(|l| l.trim_end().ends_with("| started"))
            .count(),
        1,
        "each line once, none missing:\n{out}"
    );
    assert!(has_line(&out, "finished"), "{out}");
}

/// Runs git in `dir`, panicking if it fails.
fn git_in(dir: &std::path::Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {}", text(&out));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// The hod CLI against `s`, in `dir`, with stdin not a terminal.
fn hod_in(s: &TestServer, dir: &std::path::Path, args: &[&str]) -> std::process::Child {
    crate::hod_cmd()
        .args(args)
        .current_dir(dir)
        .env("HOD_SERVER", &s.url)
        .env("HOD_TOKEN", TEST_TOKEN)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

async fn hod_in_done(s: &TestServer, dir: &std::path::Path, args: &[&str]) -> Output {
    let child = hod_in(s, dir, args);
    tokio::task::spawn_blocking(move || child.wait_with_output().unwrap())
        .await
        .unwrap()
}

/// In a clone of the repository, the CLI needs no flags: trigger builds
/// HEAD, watch follows its run (waiting for one triggered later) and exits
/// with its result, view and rerun take the newest run on the branch.
#[tokio::test(flavor = "multi_thread")]
async fn commands_in_a_checkout_work_out_the_run() {
    let Some((s, repo)) = setup("e2e-clone", FLAKY).await else {
        return;
    };
    let clone = crate::tmp(&format!("checkout-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&clone);
    git_in(
        repo.path(),
        &["clone", "--quiet", &repo.url(), clone.to_str().unwrap()],
    );
    // Outside a checkout and piped, a command that needs a run says which
    // to pass instead of prompting.
    let out = hod_in_done(&s, &std::env::temp_dir(), &["view"]).await;
    assert!(!out.status.success());
    assert!(text(&out).contains("hod#12"), "{}", text(&out));
    // A checkout the server never ran says so.
    let out = hod_in_done(&s, &clone, &["run", "list"]).await;
    assert!(!out.status.success());
    assert!(text(&out).contains("no project for"), "{}", text(&out));

    let out = hod_in_done(&s, &clone, &["run", "trigger"]).await;
    assert!(out.status.success(), "{}", text(&out));
    assert!(
        text(&out).contains("#1 queued: refs/heads/trunk"),
        "{}",
        text(&out)
    );
    let _runner = Runner::start(&s, "e2e-clone");

    // Completion offers the run and its jobs, from the server.
    let complete = |args: &[&str]| {
        let out = crate::hod_cmd()
            .arg("--")
            .arg("hod")
            .args(args)
            .current_dir(&clone)
            .env("COMPLETE", "fish")
            // Not the shell's second: the machine may be busy.
            .env("HOD_COMPLETE_TIMEOUT_MS", "30000")
            .env("HOD_SERVER", &s.url)
            .env("HOD_TOKEN", TEST_TOKEN)
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    let runs = complete(&["view", ""]);
    let project = runs.lines().next().unwrap_or_default();
    assert!(project.contains("#1\t"), "{runs}");
    let jobs = complete(&["logs", "--job", ""]);
    for job in ["make", "flaky", "after"] {
        assert!(
            jobs.lines().any(|l| l.starts_with(&format!("{job}\t"))),
            "{jobs}"
        );
    }

    // flaky fails on the first attempt: watch exits 1 and says where.
    let out = hod_in_done(&s, &clone, &["watch"]).await;
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    let shown = text(&out);
    assert!(shown.contains("failure in "), "{shown}");
    assert!(shown.contains("flaky failed (exit 1) at step:"), "{shown}");
    assert!(shown.contains("--job flaky"), "{shown}");

    let out = hod_in_done(&s, &clone, &["view", "-o", "json"]).await;
    assert!(out.status.success(), "{}", text(&out));
    let run: Run = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!((run.number, run.result), (1, Some(RunResult::Failure)));
    let out = hod_in_done(&s, &clone, &["run", "list", "-o", "json"]).await;
    let page: hod_api::RunPage = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(page.runs.len(), 1);
    let out = hod_in_done(&s, &clone, &["run", "list", "-o", "yaml"]).await;
    assert!(String::from_utf8_lossy(&out.stdout).contains("number: 1"));

    // Rerun the newest run; watch follows its second attempt to success.
    let out = hod_in_done(&s, &clone, &["run", "rerun"]).await;
    assert!(out.status.success(), "{}", text(&out));
    let out = hod_in_done(&s, &clone, &["watch"]).await;
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    assert!(text(&out).contains("success in "), "{}", text(&out));

    // A new commit on a new branch: watch waits for its run, which an
    // unprotected runner takes.
    let _unprotected = Runner::start_unprotected(&s, "e2e-clone-unprotected");
    git_in(&clone, &["checkout", "--quiet", "-b", "feat"]);
    std::fs::write(clone.join("README"), "feat\n").unwrap();
    git_in(&clone, &["add", "README"]);
    git_in(&clone, &["commit", "--quiet", "-m", "feat"]);
    git_in(&clone, &["push", "--quiet", "-u", "origin", "feat"]);
    let watcher = hod_in(&s, &clone, &["watch"]);
    tokio::time::sleep(Duration::from_secs(3)).await;
    let out = hod_in_done(&s, &clone, &["run", "trigger"]).await;
    assert!(text(&out).contains("refs/heads/feat"), "{}", text(&out));
    let out = tokio::task::spawn_blocking(move || watcher.wait_with_output().unwrap())
        .await
        .unwrap();
    let shown = text(&out);
    assert!(shown.contains("waiting for a run of"), "{shown}");
    assert!(shown.contains("#2"), "{shown}");
    assert_eq!(out.status.code(), Some(1), "{shown}");
    let _ = std::fs::remove_dir_all(&clone);
}

const MATRIX: &str = r#"version: 0
on: [push]
jobs:
  build:
    image: alpine:3.22
    matrix: {t: [x, y]}
    max_parallel: 1
    env: {T: '${{ matrix.t }}'}
    steps:
      - run: mkdir -p dist/$T && echo built-$T > dist/$T/bin
        files: [dist/]
  release:
    needs: [build]
    image: alpine:3.22
    steps:
      - run: cat dist/x/bin dist/y/bin
"#;

#[tokio::test(flavor = "multi_thread")]
async fn a_matrix_runs_on_runners_and_its_outputs_reach_what_needs_it() {
    let Some((s, repo)) = setup("e2e-matrix", MATRIX).await else {
        return;
    };
    repo.commit(&[("src.txt", "v1\n")]);
    let _r = Runner::start(&s, "matrix");
    let run = trigger(&s, &repo).await;
    let run = wait_for(&s, &run, Duration::from_secs(120), ended).await;
    assert_eq!(run.result, Some(RunResult::Success), "{run:#?}");
    let names: Vec<&str> = run.jobs.iter().map(|j| j.name.as_str()).collect();
    assert_eq!(names, ["build (x)", "build (y)", "release"]);
    assert_eq!(run.jobs[0].matrix_of.as_deref(), Some("build"));
    let name = format!("{}#{}", run.project, run.number);
    let log = text(&hod(&s, &["logs", &name, "--job", "release"]).await);
    assert!(log.contains("built-x") && log.contains("built-y"), "{log}");
    // --job with the matrix's key shows every instance.
    let log = text(&hod(&s, &["logs", &name, "--job", "build"]).await);
    assert!(
        log.contains("build (x) |") && log.contains("build (y) |"),
        "{log}"
    );
    // One instance, by name (percent-encoded in the URL).
    let log = text(&hod(&s, &["logs", &name, "--job", "build (y)"]).await);
    assert!(!log.contains("build (x) |"), "{log}");
}

const VALUES: &str = r#"version: 0
on: [push]
jobs:
  plan:
    image: alpine:3.22
    steps:
      - run: |
          echo 1.2.0 > "$HOD_OUTPUTS/version"
          echo true > "$HOD_OUTPUTS/publish"
          echo '["x", "y"]' > "$HOD_OUTPUTS/targets"
        outputs: {version: string, publish: bool, targets: list(string)}
  release:
    needs: [plan]
    if: jobs.plan.outputs.publish
    image: alpine:3.22
    env:
      VERSION: '${{ jobs.plan.outputs.version }}'
      FIRST: '${{ jobs.plan.outputs.targets[0] }}'
    steps:
      - run: echo "releasing $VERSION, first $FIRST"
  dry:
    needs: [plan]
    if: '!jobs.plan.outputs.publish'
    image: alpine:3.22
    steps: [{run: echo dry}]
"#;

#[tokio::test(flavor = "multi_thread")]
async fn outputs_a_runner_reports_decide_and_reach_the_jobs_that_need_them() {
    let Some((s, repo)) = setup("e2e-values", VALUES).await else {
        return;
    };
    let _r = Runner::start(&s, "values");
    let run = trigger(&s, &repo).await;
    let run = wait_for(&s, &run, Duration::from_secs(120), ended).await;
    assert_eq!(run.result, Some(RunResult::Success), "{run:#?}");
    assert_eq!(job(&run, "release").result, Some(JobResult::Success));
    assert_eq!(
        (job(&run, "dry").result, job(&run, "dry").reason_code),
        (Some(JobResult::Skipped), Some(ReasonCode::Condition))
    );
    let name = format!("{}#{}", run.project, run.number);
    let log = text(&hod(&s, &["logs", &name, "--job", "release"]).await);
    assert!(log.contains("releasing 1.2.0, first x"), "{log}");
}

const IDENTITY: &str = r#"version: 0
on: [push]
jobs:
  deploy:
    image: hashicorp/vault:1.21
    env:
      VAULT_ADDR: http://127.0.0.1:54337
    steps:
      - run: |
          vault write -field=token auth/$MOUNT/login role=hod jwt=@"$HOD_IDENTITY_TOKEN_FILE" >/dev/null
          echo logged in
          cat "$HOD_IDENTITY_TOKEN_FILE"; echo
          if vault write auth/$MOUNT/login role=other jwt=@"$HOD_IDENTITY_TOKEN_FILE" >/dev/null 2>&1; then
            echo "another project's role let it in"; exit 1
          fi
          echo refused by the other role
        identity: {audience: hod-vault}
"#;

/// The end-to-end check of OIDC identity (secrets.md, phase S6): a step
/// logs in to a real Vault's JWT auth with its token, the role bound to
/// its exact `sub`, and a role bound to another subject refuses it.
#[tokio::test(flavor = "multi_thread")]
async fn a_step_logs_in_to_vault_with_its_oidc_token() {
    if !Docker::available_for_tests() {
        return;
    }
    let Some(s) = TestServer::start_with(TestServer::e2e_settings()).await else {
        return;
    };
    let issuer = s.app.oidc.as_ref().unwrap().url(s.app.org);
    let Some(vault) = hod_server::testing::VaultServer::start(&issuer).await else {
        return;
    };
    let pipeline = IDENTITY.replace("$MOUNT", &vault.mount);
    let repo = GitRepo::new("e2e-vault", &[(".hod/pipeline.yaml", &pipeline)]);
    let project = s
        .app
        .store
        .ensure_project(
            s.app.org,
            hod_store::RepoIdentity::Url(&repo.url()),
            "app",
            "trunk",
        )
        .await
        .unwrap()
        .0
        .id;
    let sub = format!(
        "org:acme@{}:project:app@{project}:ref:refs/heads/trunk",
        s.app.org
    );
    vault.role("hod", "hod-vault", &sub).await;
    let other = format!(
        "org:acme@{}:project:web@00000000-0000-0000-0000-000000000000:ref:refs/heads/trunk",
        s.app.org
    );
    vault.role("other", "hod-vault", &other).await;

    // On the host network, where the Vault is.
    let _runner = Runner::start_with(&s, "e2e-vault", &["--network", "host"]);
    let run = trigger(&s, &repo).await;
    let done = wait_for(&s, &run, Duration::from_secs(180), ended).await;
    let name = format!("{}#{}", run.project, run.number);
    let log = text(&hod(&s, &["logs", &name, "--job", "deploy"]).await);
    let deploy = job(&done, "deploy");
    assert_eq!(deploy.result, Some(JobResult::Success), "{deploy:?}\n{log}");
    assert!(
        log.contains("deploy | logged in")
            && log.contains("deploy | ***")
            && log.contains("refused by the other role"),
        "{log}"
    );
    assert!(!log.contains("eyJ"), "the token is masked: {log}");
    let releases = s
        .app
        .store
        .identity_releases(s.app.org, deploy.id.parse().unwrap())
        .await
        .unwrap();
    assert_eq!(releases.len(), 1, "{releases:?}");
    assert_eq!(releases[0].audience, "hod-vault");
}

const SECRETS: &str = r#"version: 0
on: [push]
jobs:
  publish:
    image: alpine:3.22
    steps:
      - run: test ! -e /run/hod/secrets/NPM_TOKEN && test -z "${NPM+set}" && echo nothing before
      - run: cat /run/hod/secrets/NPM_TOKEN && echo && echo "env $NPM"
        secrets: [{name: NPM_TOKEN, env: NPM}]
      - run: test ! -e /run/hod/secrets/NPM_TOKEN && echo nothing after
  deploy:
    image: alpine:3.22
    secrets: [DEPLOY_TOKEN]
    steps:
      - run: echo deployed
"#;

#[tokio::test(flavor = "multi_thread")]
async fn a_runner_gets_stored_secrets_and_its_log_is_masked() {
    let Some((s, repo)) = setup("e2e-secrets", SECRETS).await else {
        return;
    };
    let project = s
        .app
        .store
        .ensure_project(
            s.app.org,
            hod_store::RepoIdentity::Url(&repo.url()),
            "app",
            "trunk",
        )
        .await
        .unwrap()
        .0
        .id;
    let value = "npm_e2e-runner-secret-0123456789";
    for (path, body) in [
        (
            "projects/app/secrets/NPM_TOKEN",
            serde_json::json!({"value": value}),
        ),
        // Released to tag runs only: this run's deploy job fails.
        (
            "secrets/DEPLOY_TOKEN",
            serde_json::json!({"value": "deploy-e2e-0123456789", "rule": "event.type == \"tag\""}),
        ),
    ] {
        let r = hod_tls::client()
            .put(format!("{}/api/v1/orgs/acme/{path}", s.url))
            .bearer_auth(TEST_TOKEN)
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 201, "{}", r.text().await.unwrap());
    }
    let _runner = Runner::start(&s, "e2e-secrets");
    let run = trigger(&s, &repo).await;
    let done = wait_for(&s, &run, Duration::from_secs(120), ended).await;

    let publish = job(&done, "publish");
    assert_eq!(publish.result, Some(JobResult::Success), "{publish:?}");
    let deploy = job(&done, "deploy");
    assert_eq!(
        (deploy.result, deploy.reason_code),
        (Some(JobResult::Failure), Some(ReasonCode::Secret)),
        "{deploy:?}"
    );
    assert!(
        deploy
            .reason
            .contains("secret DEPLOY_TOKEN's rule `event.type == \"tag\"` doesn't release it"),
        "{}",
        deploy.reason
    );

    // The stored log has the value masked, from the file and the variable.
    let name = format!("{}#{}", run.project, run.number);
    let log = text(&hod(&s, &["logs", &name, "--job", "publish"]).await);
    assert!(!log.contains(value), "{log}");
    assert!(
        log.contains("publish | ***") && log.contains("publish | env ***"),
        "{log}"
    );
    assert!(
        log.contains("nothing before") && log.contains("nothing after"),
        "{log}"
    );

    let id = publish.id.parse().unwrap();
    let releases = s.app.store.secret_releases(s.app.org, id).await.unwrap();
    let got: Vec<_> = releases
        .iter()
        .map(|r| (r.secret_name.as_str(), r.step, r.attempt, r.project_id))
        .collect();
    assert_eq!(got, [("NPM_TOKEN", 1, 1, Some(project))]);
}

/// A published component, locked by `hod component update`, runs on a
/// runner that has no registry login: the server fetched and verified it,
/// and the runner gets its files from the server's storage. Blocking the
/// version in the org's policy stops the next run.
/// `hod/hello` published to zot with a key of the test's own and locked
/// for `pipeline`: the lock, and the policy that trusts the key.
async fn published_hello(
    name: &str,
    pipeline: &str,
) -> Option<(String, hod_server::components::Policy)> {
    published_hello_and(name, pipeline, None).await
}

/// [`published_hello`], and `template` published as `hod/svc`.
async fn published_hello_and(
    name: &str,
    pipeline: &str,
    template: Option<&str>,
) -> Option<(String, hod_server::components::Policy)> {
    if !Docker::available_for_tests() {
        return None;
    }
    let host = tokio::task::spawn_blocking(hod_oci::testing::zot)
        .await
        .unwrap()?;
    let dir = crate::tmp(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("hello")).unwrap();
    let pem = hod_oci::SigningKey::generate().unwrap();
    std::fs::write(dir.join("hod.pem"), &pem).unwrap();
    let public = hod_oci::SigningKey::from_pem(&pem)
        .unwrap()
        .public_pem()
        .unwrap();
    std::fs::write(dir.join("hod.pub"), &public).unwrap();
    std::fs::write(
        dir.join("hello/component.yaml"),
        "name: hello\nruns: job\nentrypoint: run.sh\nshell: sh\noutputs: {message: string}\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("hello/run.sh"),
        "printf 'hi from the cache' >\"$HOD_OUTPUTS/message\"\n",
    )
    .unwrap();
    let prefix = format!("{host}/{}/hod/", hod_oci::testing::unique("e2e"));
    std::fs::create_dir_all(dir.join(".hod")).unwrap();
    std::fs::write(dir.join(".hod/pipeline.yaml"), pipeline).unwrap();
    let cli = |args: &[&str]| {
        let out = crate::hod_cmd()
            .args(args)
            .current_dir(&dir)
            .env("HOD_COMPONENTS_PREFIX", &prefix)
            .env("HOD_COMPONENTS_KEY", dir.join("hod.pub"))
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    cli(&[
        "component",
        "publish",
        "hello",
        "--to",
        &format!("{prefix}hello:1.0.0"),
        "--key",
        "hod.pem",
    ]);
    // A runs: container component for sealed secrets: it fails if
    // anything but its own environment reaches it.
    std::fs::create_dir_all(dir.join("deploy")).unwrap();
    std::fs::write(
        dir.join("deploy/component.yaml"),
        "name: deploy\nimage: alpine:3.22\nentrypoint: run.sh\nshell: sh\ninputs:\n  target: {type: string, default: https://deploy.acme/, destination: true}\n  region: {type: string, default: eu, destination: true}\n  note: {type: string, default: \"\"}\nneeds: {secrets: [DEPLOY]}\n",
    )
    .unwrap();
    std::fs::write(dir.join("deploy/run.sh"), DEPLOY_SCRIPT).unwrap();
    cli(&[
        "component",
        "publish",
        "deploy",
        "--to",
        &format!("{prefix}deploy:1.0.0"),
        "--key",
        "hod.pem",
    ]);
    if let Some(t) = template {
        std::fs::create_dir_all(dir.join("svc")).unwrap();
        std::fs::write(dir.join("svc/component.yaml"), t).unwrap();
        cli(&[
            "component",
            "publish",
            "svc",
            "--to",
            &format!("{prefix}svc:1.0.0"),
            "--key",
            "hod.pem",
        ]);
    }
    cli(&["component", "update"]);
    let lock = std::fs::read_to_string(dir.join("hod.lock")).unwrap();
    let policy = hod_server::components::Policy {
        hod_prefix: Some(prefix),
        hod_key: Some(public),
        ..Default::default()
    };
    Some((lock, policy))
}

/// A published template, locked with the component its step uses, runs on
/// the server; the CLI logged in to it locks the same.
#[tokio::test(flavor = "multi_thread")]
async fn a_published_template_runs_on_the_server() {
    let template = "name: svc\njobs:\n  build:\n    image: alpine:3.22\n    steps:\n      - id: h\n        uses: hod/hello@v1\n      - run: echo \"svc got $M\"\n        env: {M: '${{ steps.h.outputs.message }}'}\n";
    let pipeline = "version: 0\non: [push]\njobs:\n  svc:\n    uses: hod/svc@v1\n";
    let Some((lock, policy)) = published_hello_and("e2e-template", pipeline, Some(template)).await
    else {
        return;
    };
    assert!(
        lock.contains("hod/hello@v1") && lock.contains("hod/svc@v1"),
        "{lock}"
    );
    let Some(s) = published_server(&policy).await else {
        return;
    };
    let repo = GitRepo::new(
        "e2e-template",
        &[(".hod/pipeline.yaml", pipeline), ("hod.lock", &lock)],
    );
    let _runner = Runner::start(&s, "e2e-template");
    let run = trigger(&s, &repo).await;
    let done = wait_for(&s, &run, Duration::from_secs(120), ended).await;
    let name = format!("{}#{}", run.project, run.number);
    let log = text(&hod(&s, &["logs", &name]).await);
    assert_eq!(done.result, Some(RunResult::Success), "{log}");
    assert!(log.contains("svc got hi from the cache"), "{log}");

    let dir = crate::tmp("e2e-template-cli");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join(".hod")).unwrap();
    std::fs::write(dir.join(".hod/pipeline.yaml"), pipeline).unwrap();
    let out = crate::hod_cmd()
        .args(["component", "update"])
        .current_dir(&dir)
        .env("HOD_SERVER", &s.url)
        .env("HOD_TOKEN", TEST_TOKEN)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(std::fs::read_to_string(dir.join("hod.lock")).unwrap(), lock);
}

async fn published_server(policy: &hod_server::components::Policy) -> Option<TestServer> {
    TestServer::start_opts(hod_server::testing::TestOptions {
        runner: TestServer::e2e_settings(),
        components: Some(policy.clone()),
        ..Default::default()
    })
    .await
}

/// A published component, locked by `hod component update`, runs on a
/// runner that has no registry login: the server fetched and verified it,
/// and the runner gets its files from the server's storage. Blocking the
/// version in the org's policy stops the next run.
#[tokio::test(flavor = "multi_thread")]
async fn a_published_component_runs_from_the_servers_cache() {
    let pipeline = "version: 0\non: [push]\njobs:\n  a:\n    image: alpine:3.22\n    steps:\n      - id: h\n        uses: hod/hello@v1\n      - run: echo \"got $M\"\n        env: {M: '${{ steps.h.outputs.message }}'}\n";
    let Some((lock, policy)) = published_hello("e2e-published", pipeline).await else {
        return;
    };
    let Some(s) = published_server(&policy).await else {
        return;
    };
    let repo = GitRepo::new(
        "e2e-published",
        &[(".hod/pipeline.yaml", pipeline), ("hod.lock", &lock)],
    );
    let _runner = Runner::start(&s, "e2e-published");
    let run = trigger(&s, &repo).await;
    let done = wait_for(&s, &run, Duration::from_secs(120), ended).await;
    let name = format!("{}#{}", run.project, run.number);
    let log = text(&hod(&s, &["logs", &name]).await);
    assert_eq!(done.result, Some(RunResult::Success), "{log}");
    assert!(log.contains("got hi from the cache"), "{log}");

    // Logged in to the server, the CLI resolves through it (its policy
    // trusts the key; no HOD_COMPONENTS_* here) and runs with the files
    // from its cache.
    let dir = crate::tmp("e2e-published-cli");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join(".hod")).unwrap();
    std::fs::write(dir.join(".hod/pipeline.yaml"), pipeline).unwrap();
    std::fs::write(dir.join("hod.lock"), &lock).unwrap();
    let cli = |args: &[&str]| {
        crate::hod_cmd()
            .args(args)
            .current_dir(&dir)
            .env("HOD_SERVER", &s.url)
            .env("HOD_TOKEN", TEST_TOKEN)
            .output()
            .unwrap()
    };
    let out = cli(&["component", "update", "--verify"]);
    assert!(
        out.status.success(),
        "{}{}",
        text(&out),
        String::from_utf8_lossy(&out.stderr)
    );
    std::fs::remove_file(dir.join("hod.lock")).unwrap();
    let out = cli(&["component", "update"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(std::fs::read_to_string(dir.join("hod.lock")).unwrap(), lock);
    let mut args = vec!["local", "run"];
    if let Ok(n) = std::env::var("HOD_DOCKER_NETWORK") {
        args.extend(["--network", n.leak()]);
    }
    let out = cli(&args);
    let all = format!("{}{}", text(&out), String::from_utf8_lossy(&out.stderr));
    assert!(
        out.status.success() && all.contains("got hi from the cache"),
        "{all}"
    );

    // The lock's version edited, digest kept, as a change could to pass a
    // version block or a `uses:` range: refused, though the files are
    // cached and the signature is good.
    let start = |sha: String| {
        let url = repo.url();
        let server = s.url.clone();
        async move {
            let r = hod_tls::client()
                .post(format!("{server}/api/v1/orgs/acme/runs"))
                .bearer_auth(TEST_TOKEN)
                .json(&serde_json::json!({"repo_url": url, "sha": sha}))
                .send()
                .await
                .unwrap();
            (r.status(), r.text().await.unwrap())
        }
    };
    let forged: String = lock
        .lines()
        .map(|l| {
            if l.trim_start().starts_with("version:") {
                l.replace("1.0.0", "1.0.1")
            } else {
                l.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    assert_ne!(forged, lock);
    let (status, body) = start(repo.commit(&[("hod.lock", &forged)])).await;
    assert_ne!(status, 201, "{body}");
    assert!(body.contains("no tag for version 1.0.1"), "{body}");
    repo.commit(&[("hod.lock", &lock)]);

    // Blocked after it was locked: the next run doesn't start.
    let digest = lock
        .lines()
        .find_map(|l| l.trim().strip_prefix("digest: "))
        .unwrap()
        .trim_matches('"')
        .to_owned();
    let blocked = hod_server::components::Policy {
        blocked: vec![digest],
        ..policy
    };
    s.app
        .store
        .set_component_policy(s.app.org, &serde_json::to_string(&blocked).unwrap())
        .await
        .unwrap();
    let sha = repo.git(&["rev-parse", "HEAD"]);
    let r = hod_tls::client()
        .post(format!("{}/api/v1/orgs/acme/runs", s.url))
        .bearer_auth(TEST_TOKEN)
        .json(&serde_json::json!({"repo_url": repo.url(), "sha": sha}))
        .send()
        .await
        .unwrap();
    let status = r.status();
    let body = r.text().await.unwrap();
    assert_ne!(status, 201, "{body}");
    assert!(
        body.contains("blocked by the org's component policy"),
        "{body}"
    );
}

/// `hod/deploy`'s script: the sealed secret is there, and nothing of the
/// job's env:, earlier exports or exported PATH is.
const DEPLOY_SCRIPT: &str = r#"set -e
[ "$(cat "$HOD_SECRETS/DEPLOY")" = deploy-key-0123 ] || { echo "no secret"; exit 1; }
[ -z "$LEAK" ] || { echo "job env: leaked"; exit 1; }
[ -z "$EXPORTED" ] || { echo "an export leaked"; exit 1; }
[ "$HOME" != /workspace/h ] || { echo "job env: HOME leaked"; exit 1; }
case ":$PATH:" in *:/workspace/bin:*) echo "exported PATH leaked"; exit 1;; esac
echo "deploy ran sealed"
"#;

/// A secret sealed to `hod/deploy` goes to a step running it, in a clean
/// environment: not the job's env:, not what an earlier component
/// exported. Not to a `run:` step, nor to a step of the component that sets
/// env:, nor to a sealed `runs: job` component, whose step shares the
/// job's processes.
#[tokio::test(flavor = "multi_thread")]
async fn a_sealed_secret_goes_only_to_its_component() {
    let job = |steps: &str| {
        format!(
            "version: 0\non: [push]\njobs:\n  a:\n    image: alpine:3.22\n    env: {{LEAK: x, HOME: /workspace/h}}\n    steps:\n{steps}"
        )
    };
    let deploy = "      - uses: hod/deploy@v1\n        secrets: [DEPLOY]\n";
    let locked = job(&format!("      - uses: hod/hello@v1\n{deploy}"));
    let Some((lock, policy)) = published_hello("e2e-sealed", &locked).await else {
        return;
    };
    let Some(s) = published_server(&policy).await else {
        return;
    };
    let r = hod_tls::client()
        .put(format!("{}/api/v1/orgs/acme/secrets/DEPLOY", s.url))
        .bearer_auth(TEST_TOKEN)
        .json(&serde_json::json!({
            "value": "deploy-key-0123",
            "components": ["hod/deploy", "hod/hello"],
            // The default and one more; region isn't pinned, so it takes
            // only its default.
            "pins": {"target": ["https://deploy.acme/", "https://alt.acme/"]},
        }))
        .send()
        .await
        .unwrap();
    assert!(r.status().is_success(), "{}", r.text().await.unwrap());
    // A local runs: job component that exports a variable and PATH, which
    // the steps after it get, the sealed one excepted.
    let tool = [
        (
            ".hod/components/tool/component.yaml",
            "name: tool\nruns: job\nentrypoint: run.sh\nshell: sh\nexports: {path: true, env: [EXPORTED]}\n",
        ),
        (
            ".hod/components/tool/run.sh",
            "printf '{\"env\":\"EXPORTED\",\"value\":\"x\"}\\n{\"path\":\"/workspace/bin\"}\\n' >\"$HOD_EXPORTS\"\n",
        ),
    ];
    let good = job(&format!(
        "      - uses: ./.hod/components/tool\n{deploy}      - run: '[ \"$EXPORTED\" = x ] && [ \"$LEAK\" = x ]'\n"
    ));
    let _runner = Runner::start(&s, "e2e-sealed");
    for (i, (steps, want)) in [
        (good, None),
        (
            job("      - run: echo hi\n        secrets: [DEPLOY]\n"),
            Some(ReasonCode::Secret),
        ),
        (
            job(&format!("{deploy}        env: {{LD_PRELOAD: /tmp/x.so}}\n")),
            Some(ReasonCode::Config),
        ),
        (
            job("      - uses: hod/hello@v1\n        secrets: [DEPLOY]\n"),
            Some(ReasonCode::Config),
        ),
        // The seal pins where the secret goes: a pinned value, or a
        // destination's default when the secret pins none.
        (
            job(&format!("{deploy}        with: {{target: https://alt.acme/, note: anything}}\n")),
            None,
        ),
        (
            job(&format!("{deploy}        with: {{target: https://deploy.evil/}}\n")),
            Some(ReasonCode::Secret),
        ),
        (
            job(&format!("{deploy}        with: {{region: us}}\n")),
            Some(ReasonCode::Secret),
        ),
        (
            job(&format!(
                "      - id: t\n        run: echo https://alt.acme/ >$HOD_OUTPUTS/t\n        outputs: {{t: string}}\n{deploy}        with: {{target: \"${{{{ steps.t.outputs.t }}}}\"}}\n"
            )),
            Some(ReasonCode::Config),
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let mut files = vec![
            (".hod/pipeline.yaml", steps.as_str()),
            ("hod.lock", lock.as_str()),
        ];
        files.extend(tool);
        let repo = GitRepo::new(&format!("e2e-sealed-{i}"), &files);
        let run = trigger(&s, &repo).await;
        let done = wait_for(&s, &run, Duration::from_secs(120), ended).await;
        let a = job_of(&done, "a");
        match want {
            None => assert_eq!(done.result, Some(RunResult::Success), "{:?}", a),
            Some(code) => assert_eq!(a.reason_code, Some(code), "{steps}: {a:?}"),
        }
    }
}

fn job_of<'a>(r: &'a Run, name: &str) -> &'a Job {
    r.jobs.iter().find(|j| j.name == name).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn files_go_between_jobs_through_s3_storage() {
    // A real runner uploads to S3's own presigned URLs (Garage's), sending
    // the checksum header the URL is signed with.
    if !Docker::available_for_tests() {
        return;
    }
    let Some(s) = TestServer::start_opts(hod_server::testing::TestOptions {
        runner: TestServer::e2e_settings(),
        storage: hod_server::testing::TestStorage::Garage,
        ..Default::default()
    })
    .await
    else {
        return;
    };
    let repo = GitRepo::new("e2e-s3", &[(".hod/pipeline.yaml", PIPELINE)]);
    let _runner = Runner::start(&s, "e2e-s3");
    let run = trigger(&s, &repo).await;
    let run = wait_for(&s, &run, Duration::from_secs(120), ended).await;
    assert_eq!(
        run.result,
        Some(RunResult::Success),
        "{:?}",
        run.jobs
            .iter()
            .map(|j| (&j.name, j.status, &j.reason))
            .collect::<Vec<_>>()
    );
}

/// A runner whose key the server refuses keeps its identity: without a
/// registration token it exits saying why, and its key is still there for
/// a restart once the cause is fixed (bug sweep 2026-11-29, #23).
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_runner_keeps_its_identity() {
    let Some(s) = TestServer::start().await else {
        return;
    };
    let state = crate::tmp("runner-refused-state");
    let _ = std::fs::remove_dir_all(&state);
    let start = |token: Option<&str>| {
        let mut c = crate::hod_cmd();
        c.args(["runner", "start", "--server", &s.url, "--name", "refused"])
            .arg("--state-dir")
            .arg(&state)
            .env_remove("HOD_RUNNER_TOKEN")
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        if let Some(t) = token {
            c.env("HOD_RUNNER_TOKEN", t);
        }
        if let Some(ca) = &s.ca_cert {
            c.arg("--ca-cert").arg(ca);
        }
        c.spawn().unwrap()
    };
    let mut first = start(Some(TEST_RUNNER_TOKEN));
    let saved = state.join("runner.json");
    let deadline = Instant::now() + Duration::from_secs(30);
    while !saved.exists() {
        assert!(Instant::now() < deadline, "the runner didn't register");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let _ = first.kill();
    let _ = first.wait();
    let json: serde_json::Value = serde_json::from_slice(&std::fs::read(&saved).unwrap()).unwrap();
    let id = json["runner_id"].as_str().unwrap().parse().unwrap();
    assert!(s.app.store.deregister_runner(s.app.org, id).await.unwrap());

    let out = exits(start(None), Duration::from_secs(30)).await;
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("is kept"), "{err}");
    // The server's reason, with how long an offline runner keeps its key.
    assert!(err.contains("offline for more than 14d"), "{err}");
    assert!(state.join("runner.key").exists(), "{err}");
    assert!(saved.exists());
    let _ = std::fs::remove_dir_all(&state);
}
