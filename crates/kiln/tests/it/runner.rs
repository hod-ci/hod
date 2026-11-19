//! End to end: an in-process kiln-server, a local git repository, and real
//! `kiln runner` processes running jobs in Docker; the CLI watches and
//! cancels them. Covers a run with outputs passed between jobs, `kiln logs`,
//! `kiln cancel`, and a runner killed mid-job (its job is requeued and
//! finished by another runner). Skipped without Docker or Postgres, unless
//! `KILN_REQUIRE_DOCKER` / `KILN_REQUIRE_DB` are set.

use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use kiln_api::{JobStatus, Run, RunStatus};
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
        let work = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("runner-{name}"));
        let _ = std::fs::remove_dir_all(&work);
        let mut c = Command::new(env!("CARGO_BIN_EXE_kiln"));
        c.args(["runner", "--server", &s.url, "--name", name, "--work-dir"])
            .arg(&work)
            .env("KILN_RUNNER_TOKEN", TEST_RUNNER_TOKEN)
            .env("KILN_GIT_PROTOCOLS", "file")
            .stdout(Stdio::null())
            .stderr(Stdio::inherit());
        if std::env::var("KILN_DOCKER_NETWORK").is_err() {
            c.env_remove("KILN_DOCKER_NETWORK");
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
    .await
    .unwrap()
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
    let s = TestServer::start().await?;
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
    assert!(log.contains(&format!("run {name} succeeded")), "{log}");

    let done = get_run(&s, &run).await;
    assert_eq!(done.status, RunStatus::Succeeded);
    assert!(done.jobs.iter().all(|j| j.attempt == 1), "{:?}", done.jobs);

    // kiln runs lists it.
    let out = kiln(&s, &["runs"]).await;
    assert!(
        text(&out).contains(&format!("{name}  succeeded")),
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
    let out = kiln(&s, &["cancel", &name]).await;
    assert!(out.status.success(), "{}", text(&out));
    let done = wait_for(&s, &run, Duration::from_secs(20), |r| {
        r.status == RunStatus::Cancelled
    })
    .await;
    // Well before the step would have finished by itself (8 s), within the
    // 2 s grace period plus a heartbeat or two.
    assert!(
        t.elapsed() < Duration::from_secs(7),
        "took {:?}",
        t.elapsed()
    );
    assert_eq!(job(&done, "slow").status, JobStatus::Cancelled);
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
    // The lease (3 s in tests) expires, the job is queued again, and the
    // second runner runs it from the start.
    let done = wait_for(&s, &run, Duration::from_secs(60), |r| {
        r.status == RunStatus::Succeeded
    })
    .await;
    assert_eq!(job(&done, "slow").attempt, 2);
}
