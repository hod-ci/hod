//! End to end: an in-process kiln-server, a local git repository, and real
//! `kiln runner` processes running jobs in Docker; the CLI watches and
//! cancels them. Covers a run with outputs passed between jobs, `kiln logs`,
//! `kiln cancel`, `kiln rerun`, reason codes of real failures, and a runner
//! killed mid-job (its job is requeued and finished by another runner). Skipped without Docker or Postgres, unless
//! `KILN_REQUIRE_DOCKER` / `KILN_REQUIRE_DB` are set.

use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use kiln_api::{Job, JobResult, JobStatus, ReasonCode, Run, RunResult, RunStatus};
use kiln_executor::Docker;
use kiln_server::testing::{GitRepo, TEST_RUNNER_TOKEN, TEST_TOKEN, TestServer};

const PIPELINE: &str = r#"version: 0
on: [push]
jobs:
  make:
    image: alpine:3.22
    steps:
      - name: write
        run: mkdir -p out && echo "made by make" > out/a.txt && echo wrote it
        outputs: [out/]
  use:
    needs: [make]
    image: alpine:3.22
    steps:
      - run: cat out/a.txt
"#;

/// `flaky` fails on the run's first attempt, and reads `make`'s output.
const FLAKY: &str = r#"version: 0
on: [push]
jobs:
  make:
    image: alpine:3.22
    steps:
      - run: mkdir -p out && echo "made on attempt $KILN_RUN_ATTEMPT" > out/a.txt
        outputs: [out/]
  flaky:
    needs: [make]
    image: alpine:3.22
    steps:
      - run: cat out/a.txt && test "$KILN_RUN_ATTEMPT" != 1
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

/// A `kiln runner` process, killed when dropped.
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

    /// A runner of `s` that reaches it at `url` (through a proxy, say),
    /// writing its stderr to `log` if given.
    fn start_full(
        s: &TestServer,
        url: &str,
        name: &str,
        args: &[&str],
        log: Option<&std::path::Path>,
    ) -> Runner {
        let work = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("runner-{name}"));
        let _ = std::fs::remove_dir_all(&work);
        // Not under the work dir: jobs leave root-owned files there, which
        // can keep it from being removed.
        let state = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("runner-{name}-state"));
        let _ = std::fs::remove_dir_all(&state);
        let mut c = Command::new(env!("CARGO_BIN_EXE_kiln"));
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
        .env("KILN_RUNNER_TOKEN", TEST_RUNNER_TOKEN)
        .env("KILN_GIT_PROTOCOLS", "file")
        .stdout(Stdio::null())
        .stderr(match log {
            Some(p) => Stdio::from(std::fs::File::create(p).unwrap()),
            None => Stdio::inherit(),
        });
        if std::env::var("KILN_DOCKER_NETWORK").is_err() {
            c.env_remove("KILN_DOCKER_NETWORK");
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

/// Runs the kiln CLI against `s` on a blocking thread.
async fn kiln(s: &TestServer, args: &[&str]) -> Output {
    kiln_started(s, args).await.unwrap()
}

/// Starts the kiln CLI against `s` on a blocking thread.
fn kiln_started(s: &TestServer, args: &[&str]) -> tokio::task::JoinHandle<Output> {
    let server = s.url.clone();
    let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
    tokio::task::spawn_blocking(move || {
        Command::new(env!("CARGO_BIN_EXE_kiln"))
            .args(&args)
            .env("KILN_SERVER", server)
            .env("KILN_TOKEN", TEST_TOKEN)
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
    let repo = GitRepo::new(name, &[(".kiln/pipeline.yaml", pipeline)]);
    Some((s, repo))
}

async fn trigger(s: &TestServer, repo: &GitRepo) -> Run {
    let sha = repo.git(&["rev-parse", "HEAD"]);
    let r = reqwest::Client::new()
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
    reqwest::Client::new()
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

fn job<'a>(run: &'a Run, name: &str) -> &'a kiln_api::Job {
    run.jobs.iter().find(|j| j.name == name).unwrap()
}

fn ended(r: &Run) -> bool {
    r.status == RunStatus::Ended
}

/// A job with its attempts.
async fn get_job(s: &TestServer, run: &Run, name: &str) -> Job {
    reqwest::Client::new()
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

    // kiln logs -f follows the run to its end, and exits 0 on success.
    let out = kiln(&s, &["logs", &name, "-f"]).await;
    let log = text(&out);
    assert!(out.status.success(), "{log}");
    assert!(log.contains("make | wrote it"), "{log}");
    assert!(
        log.contains("use  | made by make"),
        "the output reached the job that needs it:\n{log}"
    );
    assert!(log.contains(&format!("run {name} success")), "{log}");

    let done = get_run(&s, &run).await;
    assert_eq!(
        (done.status, done.result),
        (RunStatus::Ended, Some(RunResult::Success))
    );
    assert!(done.jobs.iter().all(|j| j.attempt == 1), "{:?}", done.jobs);

    // kiln runs lists it.
    let out = kiln(&s, &["runs"]).await;
    assert!(
        text(&out).contains(&format!("{name}  success")),
        "{}",
        text(&out)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn kiln_cancel_stops_a_running_job() {
    let Some((s, repo)) = setup("e2e-cancel", SLOW).await else {
        return;
    };
    let _runner = Runner::start(&s, "e2e-cancel");
    let run = trigger(&s, &repo).await;
    let name = format!("{}#{}", run.project, run.number);
    // Wait until the step itself runs: the job is running from the moment
    // its runner reports it, before the step prints anything.
    let deadline = Instant::now() + Duration::from_secs(60);
    while !text(&kiln(&s, &["logs", &name, "--job", "slow"]).await).contains("slow | started") {
        assert!(Instant::now() < deadline, "the step never started");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }

    let t = Instant::now();
    let out = kiln(&s, &["runs", "cancel", &name]).await;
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
    let out = kiln(&s, &["logs", &name, "--job", "slow"]).await;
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
    // The lease (10 s in these tests) expires, the job is queued again, and the
    // second runner runs it from the start.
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
async fn kiln_rerun_reruns_only_the_failed_job_and_its_dependents() {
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
    let out = kiln(&s, &["runs", "rerun", &name]).await;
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
    let out = kiln(&s, &["logs", &name, "--job", "flaky"]).await;
    assert!(
        text(&out).contains("flaky | made on attempt 1"),
        "{}",
        text(&out)
    );
    let log = reqwest::Client::new()
        .get(format!(
            "{}/api/v1/orgs/acme/projects/{}/runs/{}/jobs/flaky/log?attempt=1",
            s.url, run.project, run.number
        ))
        .bearer_auth(TEST_TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(log.headers()["kiln-log-complete"], "true");
    assert!(log.text().await.unwrap().contains("made on attempt 1"));

    // Nothing failed any more.
    let out = kiln(&s, &["runs", "rerun", &name]).await;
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

    let out = kiln(&s, &["logs", &name, "-f"]).await;
    let log = text(&out);
    assert!(out.status.success(), "{log}");
    assert!(log.contains("dind | from the job daemon"), "{log}");
    assert!(log.contains("dind | starting Docker daemon"), "{log}");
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
        outputs: [out/]
  use:
    needs: [make]
    image: alpine:3.22
    steps:
      - run: cat out/a.txt
"#;

/// How the first step of `name` ended in each attempt. Under load a lease
/// can run out and the job run again, and the retry hits the entry its
/// first attempt stored.
async fn first_steps(s: &TestServer, run: &Run, name: &str) -> Vec<kiln_api::StepOutcome> {
    let j = get_job(s, run, name).await;
    j.attempts
        .iter()
        .filter_map(|a| a.steps.first()?.outcome)
        .collect()
}

/// The step ran (in its first attempt).
async fn ran(s: &TestServer, run: &Run, name: &str) -> bool {
    first_steps(s, run, name).await.first() == Some(&kiln_api::StepOutcome::Success)
}

/// The cache skipped the step in every attempt.
async fn cached(s: &TestServer, run: &Run, name: &str) -> bool {
    let o = first_steps(s, run, name).await;
    !o.is_empty() && o.iter().all(|o| *o == kiln_api::StepOutcome::Cached)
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
    let log = text(&kiln(&s, &["logs", &name, "--job", "use"]).await);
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
          mkdir -p /opt/deps && echo "from $KILN_REF" > /opt/deps/f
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
            text(&kiln(s, &["logs", &name, "--job", "deps"]).await)
        }
    };

    let main = trigger(&s, &repo).await;
    let main = wait_for(&s, &main, limit, ended).await;
    assert_eq!(main.result, Some(RunResult::Success));
    let first = log(main).await;
    assert!(first.contains("nothing to restore yet"), "{first}");
    assert!(first.contains("saved ("), "{first}");

    let sha = repo.git(&["rev-parse", "HEAD"]);
    let r = reqwest::Client::new()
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
    let Some(s) = TestServer::start_opts(kiln_server::testing::TestOptions {
        tls: true,
        runner: TestServer::e2e_settings(),
        ..Default::default()
    })
    .await
    else {
        return;
    };
    let ca = s.ca_cert.clone().unwrap();
    let out = kiln(&s, &["runs", "--ca-cert", ca.to_str().unwrap()]).await;
    assert!(out.status.success(), "{}", text(&out));
    assert!(text(&out).contains("no runs"), "{}", text(&out));
    // Without the CA the certificate isn't trusted.
    let out = kiln(&s, &["runs"]).await;
    assert!(!out.status.success(), "{}", text(&out));
    // Plain http to another machine is refused before anything is sent.
    let out = tokio::task::spawn_blocking(|| {
        Command::new(env!("CARGO_BIN_EXE_kiln"))
            .args(["runs", "--server", "http://ci.example.invalid"])
            .env("KILN_TOKEN", TEST_TOKEN)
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

/// Starts `kiln runner --ephemeral` with `token`.
fn ephemeral(s: &TestServer, name: &str, token: &str) -> Child {
    let work = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("runner-{name}"));
    let _ = std::fs::remove_dir_all(&work);
    let mut c = Command::new(env!("CARGO_BIN_EXE_kiln"));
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
    .env("KILN_RUNNER_TOKEN", token)
    .env("KILN_GIT_PROTOCOLS", "file")
    .stdout(Stdio::null())
    .stderr(Stdio::piped());
    if std::env::var("KILN_DOCKER_NETWORK").is_err() {
        c.env_remove("KILN_DOCKER_NETWORK");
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
    let t: kiln_api::RunnerToken = reqwest::Client::new()
        .post(format!("{}/api/v1/orgs/acme/runner-tokens", s.url))
        .bearer_auth(TEST_TOKEN)
        .json(&serde_json::json!({"one_time": true}))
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
    // Longer than the fence takes (two thirds of the 10 s lease).
    const LONG: &str = r#"version: 0
on: [push]
jobs:
  slow:
    image: alpine:3.22
    steps:
      - run: echo started && sleep 30 && echo finished
"#;
    let Some((s, repo)) = setup("e2e-cut", LONG).await else {
        return;
    };
    let proxy = kiln_server::testing::TcpProxy::start(&s.url).await;
    let log = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("runner-e2e-cut-1.log");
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
    let _second = Runner::start(&s, "e2e-cut-2");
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
    // had stopped.
    let second_start = slow.attempts[1].started_at.unwrap();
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
    while !has_line(&text(&kiln(&s, &["logs", &name]).await), "started") {
        assert!(
            std::time::Instant::now() < deadline,
            "the job never started"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }

    // A follower reconnects across the restart.
    let follower = kiln_started(&s, &["logs", &name, "-f"]);
    tokio::time::sleep(Duration::from_millis(500)).await;

    // The server dies and comes back within the lease: the runner keeps
    // its job, and the run finishes as if nothing happened.
    s.restart().await;
    let done = wait_for(&s, &run, Duration::from_secs(60), ended).await;
    assert_eq!(done.result, Some(RunResult::Success), "{done:#?}");
    let slow = get_job(&s, &run, "slow").await;
    assert_eq!(slow.attempt, 1, "the job wasn't run again: {slow:#?}");
    // The whole log is there: what the old server stored, and the rest.
    let out = text(&kiln(&s, &["logs", &name]).await);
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
