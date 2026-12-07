//! The scheduler against a test database (hod_store::testing): planning,
//! advancing on job results, cancelling, reruns and the queue timeout. Skipped when no Postgres is
//! available.

use std::collections::HashMap;
use std::time::Duration;

use buffa::Message;
use hod_api::ReasonCode;
use hod_pipeline::ir;
use hod_server::advance::{self, Completed, Error, Rerun};
use hod_store::runners::JobFile;
use hod_store::{Ending, NewRun, NewRunner, OrgId, Store};
use uuid::Uuid;

const PIPELINE: &str = r#"version: 0
on: [push]
vars:
  deploy: event.branch == "main"
jobs:
  build:
    steps: [{run: x}]
  test:
    needs: [build]
    steps: [{run: x}]
  lint:
    steps: [{run: x}]
  deploy:
    needs: [test, lint]
    if: vars.deploy
    steps: [{run: x}]
  notify:
    needs: [deploy]
    steps: [{run: x}]
  on-failure:
    needs: [test]
    if: jobs.test.result == "failure"
    steps: [{run: x}]
"#;

async fn plan(store: &Store, org: OrgId, branch: &str) -> Uuid {
    plan_src(store, org, branch, PIPELINE).await
}

async fn plan_src(store: &Store, org: OrgId, branch: &str, src: &'static str) -> Uuid {
    // The checker runs wasm through wasmtime-wasi's own runtime, which can't
    // start on a tokio thread.
    let p = tokio::task::spawn_blocking(move || {
        let mut checker = hod_cel::Checker::new(hod_proto::DESCRIPTOR_SET).unwrap();
        hod_pipeline::compile("p.yaml", src, &mut checker).unwrap_or_else(|d| panic!("{d}"))
    })
    .await
    .unwrap();
    let event = ir::Event {
        r#type: "manual".into(),
        r#ref: format!("refs/heads/{branch}"),
        branch: branch.into(),
        sha: "a".repeat(40),
        ..Default::default()
    };
    let project = store
        .ensure_project(
            org,
            hod_store::RepoIdentity::Url("https://x.test/app"),
            "app",
            "main",
        )
        .await
        .unwrap()
        .0;
    let run = NewRun {
        project_id: project.id,
        group: None,
        actor_user: None,
        title: String::new(),
        actor: String::new(),
        trigger: "manual".into(),
        sha: event.sha.clone(),
        git_ref: event.r#ref.clone(),
        event: event.encode_to_vec(),
        pipeline_ir: p.ir.encode_to_vec(),
        jobs: hod_server::trigger::new_jobs(&p.ir, &event),
    };
    advance::plan_run(store, org, run).await.unwrap()
}

/// Where something is, or how it ended once it has.
fn shown(status: impl ToString, result: Option<impl ToString>) -> String {
    let status = status.to_string();
    match result {
        Some(r) if status == "ended" => r.to_string(),
        _ => status,
    }
}

/// The run's state and each job's (`shown`).
async fn state(store: &Store, org: OrgId, run: Uuid) -> (String, HashMap<String, String>) {
    let (r, jobs) = store.get_run(org, run).await.unwrap().unwrap();
    (
        shown(r.status, r.result),
        jobs.into_iter()
            .map(|j| (j.name, shown(j.status, j.result)))
            .collect(),
    )
}

const TTL: Duration = Duration::from_secs(60);

/// A registered runner in `org`.
async fn runner(store: &Store, org: OrgId) -> Uuid {
    store
        .set_registration_tokens(
            org,
            &[hod_store::ConfiguredToken {
                pool: "default",
                trust: hod_store::RunnerTrust::Protected,
                token_hash: b"token",
            }],
        )
        .await
        .unwrap();
    let (_, id) = store
        .register_runner(
            b"token",
            NewRunner {
                info: hod_store::RunnerInfo {
                    name: "r".into(),
                    labels: vec![],
                    capabilities: vec![],
                    os: "linux".into(),
                    arch: "amd64".into(),
                    version: "0".into(),
                    slots: 1,
                },
                public_key: vec![7; 32],
                ephemeral: false,
                access_token_hash: Uuid::now_v7().as_bytes().to_vec(),
                access_token_ttl: TTL,
            },
        )
        .await
        .unwrap()
        .unwrap();
    id
}

async fn job_id(store: &Store, org: OrgId, run: Uuid, job: &str) -> Uuid {
    let (_, jobs) = store.get_run(org, run).await.unwrap().unwrap();
    jobs.iter().find(|j| j.name == job).unwrap().id
}

/// Leases a queued job to `runner` and starts it; returns the lease.
async fn start(store: &Store, org: OrgId, run: Uuid, runner: Uuid, job: &str) -> i64 {
    let id = job_id(store, org, run, job).await;
    let mut tx = store.begin(org).await.unwrap();
    let locked = tx.lock_run(run).await.unwrap().unwrap();
    let lease = tx
        .assign_job(id, runner, TTL)
        .await
        .unwrap()
        .expect("queued");
    advance::advance(&mut tx, run, &locked).await.unwrap();
    tx.commit().await.unwrap();
    store
        .renew_lease(org, Some(runner), id, lease.seq, TTL)
        .await
        .unwrap()
        .unwrap();
    lease.seq
}

/// Runs a queued job on `runner` and completes it with `code` (`None`: it
/// succeeds), with one output archive named after it.
async fn finish(
    store: &Store,
    org: OrgId,
    run: Uuid,
    runner: Uuid,
    job: &str,
    code: Option<ReasonCode>,
) {
    let lease = start(store, org, run, runner, job).await;
    let id = job_id(store, org, run, job).await;
    let end = code.map_or_else(Ending::success, |c| Ending::new(c, "it broke"));
    let files = [JobFile {
        blob_key: format!("{job}-out"),
        size: 1,
        sha256: "x".into(),
    }];
    let done = advance::complete_job(store, org, run, id, runner, lease, &end, &files, &[])
        .await
        .unwrap();
    assert_eq!(done, Completed::Done);
    // A retry of the same completion is accepted; another result isn't.
    let again = advance::complete_job(store, org, run, id, runner, lease, &end, &files, &[])
        .await
        .unwrap();
    assert_eq!(again, Completed::Again);
    let other = if code.is_some() {
        Ending::success()
    } else {
        Ending::new(ReasonCode::Script, "x")
    };
    assert_eq!(
        advance::complete_job(store, org, run, id, runner, lease, &other, &[], &[])
            .await
            .unwrap(),
        Completed::Stale
    );
}

fn expect(pairs: &[(&str, &str)]) -> HashMap<String, String> {
    pairs
        .iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect()
}

#[tokio::test]
async fn plans_and_advances_a_run() {
    let Some(store) = hod_store::testing::database().await else {
        return;
    };
    let org = store.ensure_org("acme").await.unwrap();
    let r = runner(&store, org).await;
    let run = plan(&store, org, "main").await;
    let (status, jobs) = state(&store, org, run).await;
    assert_eq!(status, "queued");
    assert_eq!(
        jobs,
        expect(&[
            ("build", "queued"),
            ("lint", "queued"),
            ("test", "pending"),
            ("deploy", "pending"),
            ("notify", "pending"),
            ("on-failure", "pending"),
        ])
    );

    finish(&store, org, run, r, "build", None).await;
    finish(&store, org, run, r, "lint", None).await;
    let (status, jobs) = state(&store, org, run).await;
    assert_eq!(status, "running");
    assert_eq!(jobs["test"], "queued");
    assert_eq!(jobs["deploy"], "pending");

    // test errors (an infrastructure failure): deploy is skipped, and so is
    // notify after it; on-failure reads jobs.test, which is "failure" in
    // CEL, so it runs.
    finish(&store, org, run, r, "test", Some(ReasonCode::Setup)).await;
    let (_, jobs) = state(&store, org, run).await;
    assert_eq!(jobs["test"], "error");
    assert_eq!(jobs["deploy"], "skipped");
    assert_eq!(jobs["notify"], "skipped");
    assert_eq!(jobs["on-failure"], "queued");
    let (_, rows) = store.get_run(org, run).await.unwrap().unwrap();
    let deploy = rows.iter().find(|j| j.name == "deploy").unwrap();
    assert_eq!(deploy.reason, "needs test, which ended with failure");
    assert_eq!(deploy.reason_code.map(|v| v.as_str()), Some("dependency"));
    let test = rows.iter().find(|j| j.name == "test").unwrap();
    assert_eq!(test.reason_code.map(|v| v.as_str()), Some("setup"));

    finish(&store, org, run, r, "on-failure", None).await;
    let (r, _) = store.get_run(org, run).await.unwrap().unwrap();
    assert_eq!(
        (r.status.as_str(), r.result.map(|v| v.as_str())),
        ("ended", Some("failure"))
    );
    assert!(r.finished_at.is_some() && r.started_at.is_some());
}

#[tokio::test]
async fn false_conditions_skip_and_runs_can_succeed() {
    let Some(store) = hod_store::testing::database().await else {
        return;
    };
    let org = store.ensure_org("acme").await.unwrap();
    let r = runner(&store, org).await;
    let run = plan(&store, org, "feature").await;
    for job in ["build", "lint", "test"] {
        finish(&store, org, run, r, job, None).await;
    }
    let (status, jobs) = state(&store, org, run).await;
    // vars.deploy is false off main; the skip cascades to notify, and
    // on-failure's if: is false because test succeeded.
    assert_eq!(jobs["deploy"], "skipped");
    assert_eq!(jobs["notify"], "skipped");
    assert_eq!(jobs["on-failure"], "skipped");
    assert_eq!(status, "success");
    let (_, rows) = store.get_run(org, run).await.unwrap().unwrap();
    let codes: HashMap<&str, Option<&str>> = rows
        .iter()
        .map(|j| (j.name.as_str(), j.reason_code.map(|v| v.as_str())))
        .collect();
    assert_eq!(codes["deploy"], Some("condition"));
    assert_eq!(codes["notify"], Some("dependency"));
    assert_eq!(codes["build"], None);
}

#[tokio::test]
async fn cancelling_ends_unstarted_jobs_and_winds_down_running_ones() {
    let Some(store) = hod_store::testing::database().await else {
        return;
    };
    let org = store.ensure_org("acme").await.unwrap();
    let r = runner(&store, org).await;
    let run = plan(&store, org, "main").await;
    let lease = start(&store, org, run, r, "build").await;
    advance::cancel_run(&store, org, run).await.unwrap();
    advance::cancel_run(&store, org, run).await.unwrap();
    let (status, jobs) = state(&store, org, run).await;
    assert_eq!(status, "canceling");
    assert_eq!(jobs["build"], "canceling");
    assert!(
        jobs.iter()
            .filter(|(n, _)| *n != "build")
            .all(|(_, s)| s == "cancelled"),
        "{jobs:?}"
    );
    // The runner is told to stop it, and reports it cancelled.
    let build = job_id(&store, org, run, "build").await;
    assert!(
        store
            .renew_lease(org, Some(r), build, lease, TTL)
            .await
            .unwrap()
            .unwrap()
            .cancelled
    );
    let end = Ending::new(ReasonCode::Cancelled, "the run was cancelled");
    advance::complete_job(&store, org, run, build, r, lease, &end, &[], &[])
        .await
        .unwrap();
    let (status, jobs) = state(&store, org, run).await;
    assert_eq!(status, "cancelled");
    assert!(jobs.values().all(|s| s == "cancelled"), "{jobs:?}");

    // Other orgs can't see or cancel it.
    let other = store.ensure_org("globex").await.unwrap();
    assert!(matches!(
        advance::cancel_run(&store, other, run).await,
        Err(Error::NotFound)
    ));
}

#[tokio::test]
async fn cancelling_an_ended_run_changes_nothing() {
    let Some(store) = hod_store::testing::database().await else {
        return;
    };
    let org = store.ensure_org("acme").await.unwrap();
    let r = runner(&store, org).await;
    let run = plan(&store, org, "main").await;
    finish(&store, org, run, r, "build", None).await;
    finish(&store, org, run, r, "lint", None).await;
    finish(&store, org, run, r, "test", Some(ReasonCode::Script)).await;
    finish(&store, org, run, r, "on-failure", None).await;
    let (before, _) = store.get_run(org, run).await.unwrap().unwrap();
    assert_eq!(
        (before.status.as_str(), before.result.map(|v| v.as_str())),
        ("ended", Some("failure"))
    );

    advance::cancel_run(&store, org, run).await.unwrap();
    let (after, _) = store.get_run(org, run).await.unwrap().unwrap();
    assert_eq!(
        (after.status.as_str(), after.result.map(|v| v.as_str())),
        ("ended", Some("failure"))
    );
    assert!(!after.cancelled);
    assert_eq!(after.finished_at, before.finished_at);
}

#[tokio::test]
async fn rerun_resets_failures_and_dependents_and_keeps_successes() {
    let Some(store) = hod_store::testing::database().await else {
        return;
    };
    let org = store.ensure_org("acme").await.unwrap();
    let r = runner(&store, org).await;
    let run = plan(&store, org, "main").await;
    finish(&store, org, run, r, "build", None).await;
    // A run that hasn't ended can't be rerun.
    assert!(matches!(
        advance::rerun(&store, org, run, Rerun::Failed).await,
        Err(Error::Conflict(_))
    ));
    finish(&store, org, run, r, "lint", None).await;
    finish(&store, org, run, r, "test", Some(ReasonCode::Script)).await;
    finish(&store, org, run, r, "on-failure", None).await;
    let (status, _) = state(&store, org, run).await;
    assert_eq!(status, "failure");

    assert_eq!(
        advance::rerun(&store, org, run, Rerun::Failed)
            .await
            .unwrap(),
        2
    );
    let (r_row, rows) = store.get_run(org, run).await.unwrap().unwrap();
    // The new attempt hasn't started: it is queued, and starts and ends
    // afresh.
    assert_eq!((r_row.status.as_str(), r_row.attempt), ("queued", 2));
    assert_eq!((r_row.started_at, r_row.finished_at), (None, None));
    let (_, jobs) = state(&store, org, run).await;
    // test failed, so it runs again, with the jobs after it (deploy and
    // notify were skipped because of it, and on-failure reads it). build
    // and lint keep their results.
    assert_eq!(
        jobs,
        expect(&[
            ("build", "success"),
            ("lint", "success"),
            ("test", "queued"),
            ("deploy", "pending"),
            ("notify", "pending"),
            ("on-failure", "pending"),
        ])
    );
    let row = |name: &str| rows.iter().find(|j| j.name == name).unwrap().clone();
    assert_eq!((row("test").run_attempt, row("test").attempt), (2, 1));
    assert_eq!(row("build").run_attempt, 1);

    // build's outputs still reach test; test's own are gone.
    let test = row("test").id;
    let data = store.assignment_data(org, test).await.unwrap().unwrap();
    let build = data.needs.iter().find(|n| n.name == "build").unwrap();
    assert_eq!(build.files.len(), 1);
    assert_eq!(build.result.map(|v| v.as_str()), Some("success"));

    // The rerun's attempt numbers keep counting.
    let lease = start(&store, org, run, r, "test").await;
    let (r_row, _) = store.get_run(org, run).await.unwrap().unwrap();
    assert_eq!(r_row.status.as_str(), "running");
    assert!(r_row.started_at.is_some());
    let a = store.job_attempts(org, test).await.unwrap();
    assert_eq!(
        a.iter()
            .map(|a| (a.attempt, a.run_attempt))
            .collect::<Vec<_>>(),
        [(1, 1), (2, 2)]
    );
    advance::complete_job(
        &store,
        org,
        run,
        test,
        r,
        lease,
        &Ending::success(),
        &[],
        &[],
    )
    .await
    .unwrap();
    for job in ["deploy", "notify"] {
        finish(&store, org, run, r, job, None).await;
    }
    let (status, jobs) = state(&store, org, run).await;
    assert_eq!(jobs["on-failure"], "skipped");
    assert_eq!(status, "success");

    // Nothing failed now: nothing to rerun, unless every job is asked for.
    assert!(matches!(
        advance::rerun(&store, org, run, Rerun::Failed).await,
        Err(Error::Nothing(_))
    ));
    assert_eq!(
        advance::rerun(&store, org, run, Rerun::All).await.unwrap(),
        3
    );
    let (_, jobs) = state(&store, org, run).await;
    assert_eq!(jobs["build"], "queued");
    assert_eq!(jobs["test"], "pending");
}

#[tokio::test]
async fn a_cancelled_run_can_be_rerun() {
    let Some(store) = hod_store::testing::database().await else {
        return;
    };
    let org = store.ensure_org("acme").await.unwrap();
    let run = plan(&store, org, "main").await;
    advance::cancel_run(&store, org, run).await.unwrap();
    advance::rerun(&store, org, run, Rerun::Failed)
        .await
        .unwrap();
    let (r, _) = store.get_run(org, run).await.unwrap().unwrap();
    assert!(!r.cancelled);
    let (status, jobs) = state(&store, org, run).await;
    assert_eq!(status, "queued");
    assert_eq!(jobs["build"], "queued");
}

#[tokio::test]
async fn jobs_no_runner_takes_expire() {
    let Some(store) = hod_store::testing::database().await else {
        return;
    };
    let org = store.ensure_org("acme").await.unwrap();
    let run = plan(&store, org, "main").await;
    let build = job_id(&store, org, run, "build").await;
    sqlx::query("UPDATE jobs SET queued_at = now() - interval '2 days' WHERE id = $1")
        .bind(build)
        .execute(store.pool())
        .await
        .unwrap();
    let day = Duration::from_secs(24 * 3600);
    assert!(
        advance::expire_queued(&store, org, run, build, day)
            .await
            .unwrap()
    );
    let (_, jobs) = state(&store, org, run).await;
    assert_eq!(jobs["build"], "error");
    assert_eq!(jobs["test"], "skipped");
    assert_eq!(jobs["lint"], "queued");
}

const MATRIX: &str = r#"version: 0
on: [push]
jobs:
  build:
    steps: [{run: x}]
  test:
    needs: [build]
    matrix: {x: [a, b, c]}
    max_parallel: 1
    steps: [{run: x}]
  release:
    needs: [test]
    steps: [{run: x}]
"#;

#[tokio::test]
async fn matrix_instances_wait_for_a_free_slot_and_their_dependents_for_all() {
    let Some(store) = hod_store::testing::database().await else {
        return;
    };
    let org = store.ensure_org("acme").await.unwrap();
    let r = runner(&store, org).await;
    let run = plan_src(&store, org, "main", MATRIX).await;
    let (_, jobs) = state(&store, org, run).await;
    assert_eq!(
        jobs,
        expect(&[
            ("build", "queued"),
            ("test (a)", "pending"),
            ("test (b)", "pending"),
            ("test (c)", "pending"),
            ("release", "pending"),
        ])
    );
    let (_, rows) = store.get_run(org, run).await.unwrap().unwrap();
    let names: Vec<&str> = rows.iter().map(|j| j.name.as_str()).collect();
    assert_eq!(
        names,
        ["build", "release", "test (a)", "test (b)", "test (c)"],
        "by job key, then matrix order"
    );
    let release = rows.iter().find(|j| j.name == "release").unwrap();
    assert_eq!(release.needs, ["test (a)", "test (b)", "test (c)"]);

    finish(&store, org, run, r, "build", None).await;
    let (_, jobs) = state(&store, org, run).await;
    assert_eq!(jobs["test (a)"], "queued");
    assert_eq!(jobs["test (b)"], "waiting");
    assert_eq!(jobs["test (c)"], "waiting");

    // A running instance holds the slot.
    let lease = start(&store, org, run, r, "test (a)").await;
    let (_, jobs) = state(&store, org, run).await;
    assert_eq!(jobs["test (b)"], "waiting");
    let id = job_id(&store, org, run, "test (a)").await;
    advance::complete_job(&store, org, run, id, r, lease, &Ending::success(), &[], &[])
        .await
        .unwrap();
    let (_, jobs) = state(&store, org, run).await;
    assert_eq!(
        jobs["test (b)"], "queued",
        "the next instance takes the slot"
    );
    assert_eq!(jobs["test (c)"], "waiting");
    assert_eq!(jobs["release"], "pending");

    finish(&store, org, run, r, "test (b)", Some(ReasonCode::Script)).await;
    finish(&store, org, run, r, "test (c)", None).await;
    let (status, jobs) = state(&store, org, run).await;
    assert_eq!(
        jobs["release"], "skipped",
        "a failed instance fails the matrix"
    );
    assert_eq!(status, "failure");

    // Rerunning the matrix by its key reruns every instance, one at a time.
    advance::rerun(&store, org, run, Rerun::Job("test".into()))
        .await
        .unwrap();
    let (_, jobs) = state(&store, org, run).await;
    assert_eq!(jobs["build"], "success");
    assert_eq!(jobs["test (a)"], "queued");
    assert_eq!(jobs["test (b)"], "waiting");
    assert_eq!(jobs["release"], "pending");
}

const FAIL_FAST: &str = r#"version: 0
on: [push]
jobs:
  test:
    matrix: {x: [a, b, c, d]}
    fail_fast: true
    steps: [{run: x}]
"#;

#[tokio::test]
async fn fail_fast_cancels_the_other_instances_of_this_attempt() {
    let Some(store) = hod_store::testing::database().await else {
        return;
    };
    let org = store.ensure_org("acme").await.unwrap();
    let r = runner(&store, org).await;
    let run = plan_src(&store, org, "main", FAIL_FAST).await;
    finish(&store, org, run, r, "test (d)", None).await;
    let lease = start(&store, org, run, r, "test (b)").await;
    finish(&store, org, run, r, "test (a)", Some(ReasonCode::Script)).await;
    let (_, jobs) = state(&store, org, run).await;
    assert_eq!(
        jobs,
        expect(&[
            ("test (a)", "failure"),
            ("test (b)", "canceling"),
            ("test (c)", "cancelled"),
            ("test (d)", "success"),
        ])
    );
    let (_, rows) = store.get_run(org, run).await.unwrap().unwrap();
    let c = rows.iter().find(|j| j.name == "test (c)").unwrap();
    assert_eq!(c.reason, "fail_fast: test (a) failed");
    // The runner stops b.
    let b = job_id(&store, org, run, "test (b)").await;
    let stopped = Ending::new(ReasonCode::Cancelled, "the run was cancelled");
    advance::complete_job(&store, org, run, b, r, lease, &stopped, &[], &[])
        .await
        .unwrap();
    let (status, _) = state(&store, org, run).await;
    assert_eq!(status, "failure");
    // b ends with fail_fast's reason, not the runner's.
    assert_eq!(state(&store, org, run).await.1["test (b)"], "cancelled");
    assert_eq!(
        reason(&store, org, run, "test (b)").await,
        (
            Some("cancelled".into()),
            "fail_fast: test (a) failed".into()
        )
    );

    // Rerunning c alone: a's failure was in the first attempt, so c runs.
    advance::rerun(&store, org, run, Rerun::Job("test (c)".into()))
        .await
        .unwrap();
    let (_, jobs) = state(&store, org, run).await;
    assert_eq!(jobs["test (c)"], "queued");
    assert_eq!(jobs["test (d)"], "success");
}

// ---- Concurrency groups ----------------------------------------------

/// Plans a run of `src` for `event` in the project of repository `repo`,
/// with its concurrency groups, as a trigger does.
async fn plan_in(
    store: &Store,
    org: OrgId,
    repo: &str,
    src: &'static str,
    event: ir::Event,
) -> Uuid {
    let p = tokio::task::spawn_blocking(move || {
        let mut checker = hod_cel::Checker::new(hod_proto::DESCRIPTOR_SET).unwrap();
        hod_pipeline::compile("p.yaml", src, &mut checker).unwrap_or_else(|d| panic!("{d}"))
    })
    .await
    .unwrap();
    let project = store
        .ensure_project(
            org,
            hod_store::RepoIdentity::Url(&format!("https://x.test/{repo}")),
            repo,
            "main",
        )
        .await
        .unwrap()
        .0;
    let mut jobs = hod_server::trigger::new_jobs(&p.ir, &event);
    let group = hod_server::trigger::with_groups(&p.ir, &event, &project.name, None, &mut jobs);
    let run = NewRun {
        project_id: project.id,
        group,
        actor_user: None,
        title: String::new(),
        actor: String::new(),
        trigger: event.r#type.clone(),
        sha: event.sha.clone(),
        git_ref: event.r#ref.clone(),
        event: event.encode_to_vec(),
        pipeline_ir: p.ir.encode_to_vec(),
        jobs,
    };
    advance::plan_run(store, org, run).await.unwrap()
}

fn pull_request(number: i64, sha: char) -> ir::Event {
    ir::Event {
        r#type: "pull_request".into(),
        r#ref: format!("refs/pull/{number}/head"),
        branch: "feature".into(),
        sha: sha.to_string().repeat(40),
        pull_request: buffa::MessageField::some(ir::PullRequest {
            number,
            base_branch: "main".into(),
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn push(branch: &str) -> ir::Event {
    ir::Event {
        r#type: "push".into(),
        r#ref: format!("refs/heads/{branch}"),
        branch: branch.into(),
        sha: "a".repeat(40),
        ..Default::default()
    }
}

async fn reason(store: &Store, org: OrgId, run: Uuid, job: &str) -> (Option<String>, String) {
    let (_, jobs) = store.get_run(org, run).await.unwrap().unwrap();
    let j = jobs.into_iter().find(|j| j.name == job).unwrap();
    (j.reason_code.map(|c| c.as_str().to_string()), j.reason)
}

const TWO_JOBS: &str = "version: 0\non: [push, pull_request]\njobs:\n  a:\n    steps: [{run: x}]\n  b:\n    steps: [{run: x}]\n";

#[tokio::test]
async fn a_new_pull_request_run_supersedes_the_older_ones() {
    let Some(store) = hod_store::testing::database().await else {
        return;
    };
    let org = store.ensure_org("acme").await.unwrap();
    let r = runner(&store, org).await;
    let first = plan_in(&store, org, "web", TWO_JOBS, pull_request(7, 'a')).await;
    let (status, jobs) = state(&store, org, first).await;
    assert_eq!(status, "waiting");
    assert_eq!(jobs, expect(&[("a", "pending"), ("b", "pending")]));
    hod_server::concurrency::admit_waiting(&store)
        .await
        .unwrap();
    let (status, jobs) = state(&store, org, first).await;
    assert_eq!(status, "queued");
    assert_eq!(jobs, expect(&[("a", "queued"), ("b", "queued")]));
    let lease = start(&store, org, first, r, "a").await;

    // Another pull request's run isn't in the group.
    let other = plan_in(&store, org, "web", TWO_JOBS, pull_request(8, 'c')).await;
    let second = plan_in(&store, org, "web", TWO_JOBS, pull_request(7, 'b')).await;
    hod_server::concurrency::admit_waiting(&store)
        .await
        .unwrap();
    assert_eq!(state(&store, org, other).await.0, "queued");
    let (status, jobs) = state(&store, org, first).await;
    assert_eq!(status, "canceling");
    assert_eq!(jobs, expect(&[("a", "canceling"), ("b", "cancelled")]));
    assert_eq!(
        reason(&store, org, first, "b").await,
        (Some("superseded".into()), "superseded by run #3".into())
    );
    // The newer run waits until the older one has stopped.
    assert_eq!(state(&store, org, second).await.0, "waiting");

    // The runner stops a: it ends superseded, not with the runner's words.
    let a = job_id(&store, org, first, "a").await;
    let end = Ending::new(ReasonCode::Cancelled, "the job was cancelled");
    advance::complete_job(&store, org, first, a, r, lease, &end, &[], &[])
        .await
        .unwrap();
    assert_eq!(
        reason(&store, org, first, "a").await,
        (Some("superseded".into()), "superseded by run #3".into())
    );
    assert_eq!(state(&store, org, first).await.0, "cancelled");
    hod_server::concurrency::admit_waiting(&store)
        .await
        .unwrap();
    let (status, jobs) = state(&store, org, second).await;
    assert_eq!(status, "queued");
    assert_eq!(jobs, expect(&[("a", "queued"), ("b", "queued")]));
}

const DEPLOY_GROUP: &str =
    "version: 0\non: [push]\nconcurrency: {group: prod}\njobs:\n  a:\n    steps: [{run: x}]\n";

#[tokio::test]
async fn a_group_is_shared_across_projects_and_queues_its_runs() {
    let Some(store) = hod_store::testing::database().await else {
        return;
    };
    let org = store.ensure_org("acme").await.unwrap();
    let r = runner(&store, org).await;
    let web = plan_in(&store, org, "web", DEPLOY_GROUP, push("main")).await;
    let api = plan_in(&store, org, "api", DEPLOY_GROUP, push("main")).await;
    hod_server::concurrency::admit_waiting(&store)
        .await
        .unwrap();
    assert_eq!(state(&store, org, web).await.0, "queued");
    assert_eq!(state(&store, org, api).await.0, "waiting");
    finish(&store, org, web, r, "a", None).await;
    assert_eq!(state(&store, org, web).await.0, "success");
    hod_server::concurrency::admit_waiting(&store)
        .await
        .unwrap();
    assert_eq!(state(&store, org, api).await.1["a"], "queued");
}

/// A group whose admission always fails (bug sweep 2026-11-29, #51): a
/// trigger refuses it. The groups after it are still admitted.
#[tokio::test]
async fn one_failing_group_doesnt_stop_admission_for_the_others() {
    let Some(store) = hod_store::testing::database().await else {
        return;
    };
    let org = store.ensure_org("acme").await.unwrap();
    for sql in [
        "CREATE FUNCTION refuse_broken() RETURNS trigger LANGUAGE plpgsql AS
           $$ BEGIN RAISE EXCEPTION 'broken group'; END $$",
        "CREATE TRIGGER refuse_broken BEFORE UPDATE ON runs FOR EACH ROW
           WHEN (NEW.concurrency_group = 'broken' AND NEW.group_admitted_at IS NOT NULL)
           EXECUTE FUNCTION refuse_broken()",
    ] {
        sqlx::query(sql).execute(store.pool()).await.unwrap();
    }
    const BROKEN: &str = "version: 0\non: [push]\nconcurrency: {group: broken}\njobs:\n  a:\n    steps: [{run: x}]\n";
    let broken = plan_in(&store, org, "web", BROKEN, push("main")).await;
    // Every pass failed: the error is returned.
    assert!(
        hod_server::concurrency::admit_waiting(&store)
            .await
            .is_err()
    );
    let mut fine = Vec::new();
    for src in [
        "version: 0\non: [push]\nconcurrency: {group: one}\njobs:\n  a:\n    steps: [{run: x}]\n",
        "version: 0\non: [push]\nconcurrency: {group: two}\njobs:\n  a:\n    steps: [{run: x}]\n",
        "version: 0\non: [push]\nconcurrency: {group: three}\njobs:\n  a:\n    steps: [{run: x}]\n",
    ] {
        fine.push(plan_in(&store, org, "web", src, push("main")).await);
    }
    assert_eq!(
        hod_server::concurrency::admit_waiting(&store)
            .await
            .unwrap(),
        4
    );
    assert_eq!(state(&store, org, broken).await.0, "waiting");
    for run in fine {
        assert_eq!(state(&store, org, run).await.0, "queued");
    }
}

const CANCEL_OTHER: &str = "version: 0\non: [push]\nconcurrency: {group: 'ci-${{ event.branch }}', policy: cancel_other}\njobs:\n  a:\n    steps: [{run: x}]\n";

#[tokio::test]
async fn rerunning_an_older_run_supersedes_the_newer_one() {
    let Some(store) = hod_store::testing::database().await else {
        return;
    };
    let org = store.ensure_org("acme").await.unwrap();
    let r = runner(&store, org).await;
    let first = plan_in(&store, org, "web", CANCEL_OTHER, push("main")).await;
    hod_server::concurrency::admit_waiting(&store)
        .await
        .unwrap();
    finish(&store, org, first, r, "a", Some(ReasonCode::Script)).await;
    let second = plan_in(&store, org, "web", CANCEL_OTHER, push("main")).await;
    hod_server::concurrency::admit_waiting(&store)
        .await
        .unwrap();
    assert_eq!(state(&store, org, second).await.1["a"], "queued");

    // The last started wins, as on GitHub.
    advance::rerun(&store, org, first, Rerun::Failed)
        .await
        .unwrap();
    assert_eq!(state(&store, org, first).await.0, "waiting");
    hod_server::concurrency::admit_waiting(&store)
        .await
        .unwrap();
    assert_eq!(state(&store, org, second).await.0, "cancelled");
    assert_eq!(
        reason(&store, org, second, "a").await,
        (Some("superseded".into()), "superseded by run #1".into())
    );
    hod_server::concurrency::admit_waiting(&store)
        .await
        .unwrap();
    assert_eq!(state(&store, org, first).await.1["a"], "queued");
}

const JOB_GROUP: &str = "version: 0\non: [push]\njobs:\n  build:\n    steps: [{run: x}]\n  deploy:\n    needs: [build]\n    concurrency: {group: 'deploy-${{ event.branch }}'}\n    steps: [{run: x}]\n";

#[tokio::test]
async fn a_job_group_runs_one_job_at_a_time_across_runs() {
    let Some(store) = hod_store::testing::database().await else {
        return;
    };
    let org = store.ensure_org("acme").await.unwrap();
    let r = runner(&store, org).await;
    let first = plan_in(&store, org, "web", JOB_GROUP, push("main")).await;
    let second = plan_in(&store, org, "web", JOB_GROUP, push("main")).await;
    // Runs without a group of their own don't wait.
    assert_eq!(state(&store, org, first).await.1["build"], "queued");
    finish(&store, org, first, r, "build", None).await;
    finish(&store, org, second, r, "build", None).await;
    // Ready, so both joined the group; admission takes the first.
    assert_eq!(state(&store, org, first).await.1["deploy"], "waiting");
    hod_server::concurrency::admit_waiting(&store)
        .await
        .unwrap();
    assert_eq!(state(&store, org, first).await.1["deploy"], "queued");
    assert_eq!(state(&store, org, second).await.1["deploy"], "waiting");
    hod_server::concurrency::admit_waiting(&store)
        .await
        .unwrap();
    assert_eq!(state(&store, org, second).await.1["deploy"], "waiting");
    finish(&store, org, first, r, "deploy", None).await;
    hod_server::concurrency::admit_waiting(&store)
        .await
        .unwrap();
    assert_eq!(state(&store, org, second).await.1["deploy"], "queued");
}

const QUIET_GROUP: &str = "version: 0\non: [push]\njobs:\n  slow:\n    steps: [{run: x}]\n  deploy:\n    concurrency: {group: deploy}\n    steps: [{run: x}]\n";

#[tokio::test]
async fn a_grouped_job_that_ends_quietly_wakes_admission() {
    let Some(store) = hod_store::testing::database().await else {
        return;
    };
    let org = store.ensure_org("acme").await.unwrap();
    let r = runner(&store, org).await;
    let first = plan_in(&store, org, "web", QUIET_GROUP, push("main")).await;
    let second = plan_in(&store, org, "web", QUIET_GROUP, push("main")).await;
    hod_server::concurrency::admit_waiting(&store)
        .await
        .unwrap();
    assert_eq!(state(&store, org, second).await.1["deploy"], "waiting");
    let lease = start(&store, org, first, r, "deploy").await;
    let mut listener = store
        .listener(&[hod_store::concurrency::GROUPS_CHANNEL])
        .await
        .unwrap();
    // `deploy` has no dependents and `slow` keeps the run going: nothing
    // else changes, but the group is free.
    let id = job_id(&store, org, first, "deploy").await;
    let done = advance::complete_job(
        &store,
        org,
        first,
        id,
        r,
        lease,
        &Ending::success(),
        &[],
        &[],
    )
    .await
    .unwrap();
    assert_eq!(done, Completed::Done);
    assert_eq!(state(&store, org, first).await.0, "running");
    let n = tokio::time::timeout(Duration::from_secs(5), listener.recv())
        .await
        .expect("admission was woken")
        .unwrap();
    assert_eq!(n.payload, org.to_string());
    hod_server::concurrency::admit_waiting(&store)
        .await
        .unwrap();
    assert_eq!(state(&store, org, second).await.1["deploy"], "queued");
}

const HOLD_A: &str = "version: 0\non: [push]\njobs:\n  hold:\n    concurrency: {group: deploy-a}\n    steps: [{run: x}]\n";
const MATRIX_GROUPS: &str = "version: 0\non: [push]\njobs:\n  deploy:\n    matrix: {env: [a, b]}\n    max_parallel: 1\n    concurrency: {group: 'deploy-${{ matrix.env }}'}\n    steps: [{run: x}]\n";

#[tokio::test]
async fn a_max_parallel_slot_goes_to_an_instance_its_group_admitted() {
    let Some(store) = hod_store::testing::database().await else {
        return;
    };
    let org = store.ensure_org("acme").await.unwrap();
    let r = runner(&store, org).await;
    let hold = plan_in(&store, org, "ops", HOLD_A, push("main")).await;
    hod_server::concurrency::admit_waiting(&store)
        .await
        .unwrap();
    assert_eq!(state(&store, org, hold).await.1["hold"], "queued");
    let run = plan_in(&store, org, "web", MATRIX_GROUPS, push("main")).await;
    // deploy-a is held: (b), whose group is free, takes the one slot.
    hod_server::concurrency::admit_waiting(&store)
        .await
        .unwrap();
    let (_, jobs) = state(&store, org, run).await;
    assert_eq!(
        (jobs["deploy (a)"].as_str(), jobs["deploy (b)"].as_str()),
        ("waiting", "queued")
    );
    // Once deploy-a is free, (a) is admitted and waits for the slot.
    finish(&store, org, hold, r, "hold", None).await;
    hod_server::concurrency::admit_waiting(&store)
        .await
        .unwrap();
    assert_eq!(state(&store, org, run).await.1["deploy (a)"], "waiting");
    finish(&store, org, run, r, "deploy (b)", None).await;
    assert_eq!(state(&store, org, run).await.1["deploy (a)"], "queued");
}

#[tokio::test]
async fn a_group_that_doesnt_evaluate_fails_the_run() {
    let Some(store) = hod_store::testing::database().await else {
        return;
    };
    let org = store.ensure_org("acme").await.unwrap();
    let src = "version: 0\non: [push]\nconcurrency: {group: '${{ event.tag }}'}\njobs:\n  a:\n    steps: [{run: x}]\n";
    let run = plan_in(&store, org, "web", src, push("main")).await;
    assert_eq!(state(&store, org, run).await.0, "failure");
    let (code, why) = reason(&store, org, run, "a").await;
    assert_eq!(code.as_deref(), Some("expression"));
    assert!(why.starts_with("concurrency: group:"), "{why}");
}

// ---- Failure handling -----------------------------------------------

const FAILURES: &str = r#"version: 0
on: [push]
jobs:
  flaky:
    retry: [{when: failure, max: 2}]
    steps: [{run: x}]
  after:
    needs: [flaky]
    steps: [{run: x}]
  lint:
    allow_failure: true
    steps: [{run: x}]
  needs-lint:
    needs: [lint]
    if: jobs.lint.result == "success"
    steps: [{run: x}]
"#;

#[tokio::test]
async fn retries_requeue_a_job_until_its_rule_runs_out() {
    let Some(store) = hod_store::testing::database().await else {
        return;
    };
    let org = store.ensure_org("acme").await.unwrap();
    let r = runner(&store, org).await;
    let run = plan_in(&store, org, "web", FAILURES, push("main")).await;
    for _ in 0..2 {
        finish(&store, org, run, r, "flaky", Some(ReasonCode::Script)).await;
        assert_eq!(
            state(&store, org, run).await.1["flaky"],
            "queued",
            "retried"
        );
    }
    finish(&store, org, run, r, "flaky", Some(ReasonCode::Script)).await;
    let (_, jobs) = state(&store, org, run).await;
    assert_eq!(jobs["flaky"], "failure", "the rule's 2 retries are used up");
    assert_eq!(jobs["after"], "skipped");
    let id = job_id(&store, org, run, "flaky").await;
    let attempts = store.job_attempts(org, id).await.unwrap();
    assert_eq!(attempts.len(), 3);
}

#[tokio::test]
async fn when_oom_retries_a_job_that_ran_out_of_memory_and_no_other_failure() {
    let Some(store) = hod_store::testing::database().await else {
        return;
    };
    let org = store.ensure_org("acme").await.unwrap();
    let r = runner(&store, org).await;
    let src = r#"version: 0
on: [push]
jobs:
  build:
    retry: [{when: oom, max: 1}]
    steps: [{run: x}]
  lint:
    retry: [{when: oom, max: 1}]
    steps: [{run: x}]
"#;
    let run = plan_in(&store, org, "web", src, push("main")).await;
    finish(&store, org, run, r, "build", Some(ReasonCode::Oom)).await;
    finish(&store, org, run, r, "lint", Some(ReasonCode::Script)).await;
    let (_, jobs) = state(&store, org, run).await;
    assert_eq!(jobs["build"], "queued", "retried");
    assert_eq!(jobs["lint"], "failure", "not out of memory");
    finish(&store, org, run, r, "build", Some(ReasonCode::Oom)).await;
    let (_, jobs) = state(&store, org, run).await;
    assert_eq!(jobs["build"], "failure", "its retry is used up");
    let (code, _) = reason(&store, org, run, "build").await;
    assert_eq!(code.as_deref(), Some("oom"));
}

#[tokio::test]
async fn a_config_failure_is_neither_retried_nor_allowed() {
    let Some(store) = hod_store::testing::database().await else {
        return;
    };
    let org = store.ensure_org("acme").await.unwrap();
    let r = runner(&store, org).await;
    let run = plan_in(&store, org, "web", FAILURES, push("main")).await;
    // An image no runner can pull would fail the same way again.
    finish(&store, org, run, r, "flaky", Some(ReasonCode::Config)).await;
    finish(&store, org, run, r, "lint", Some(ReasonCode::Config)).await;
    let (_, jobs) = state(&store, org, run).await;
    assert_eq!(jobs["flaky"], "failure", "not retried");
    assert_eq!(jobs["after"], "skipped");
    let flaky = job_id(&store, org, run, "flaky").await;
    assert_eq!(store.job_attempts(org, flaky).await.unwrap().len(), 1);
    let (_, rows) = store.get_run(org, run).await.unwrap().unwrap();
    let lint = rows.iter().find(|j| j.name == "lint").unwrap();
    assert_eq!(lint.result.map(|r| r.as_str()), Some("failure"));
    assert!(!lint.allowed, "allow_failure: doesn't take it");
    let (code, _) = reason(&store, org, run, "lint").await;
    assert_eq!(code.as_deref(), Some("config"));
}

#[tokio::test]
async fn an_allowed_failure_reads_as_success() {
    let Some(store) = hod_store::testing::database().await else {
        return;
    };
    let org = store.ensure_org("acme").await.unwrap();
    let r = runner(&store, org).await;
    let run = plan_in(&store, org, "web", FAILURES, push("main")).await;
    finish(&store, org, run, r, "lint", Some(ReasonCode::Script)).await;
    let (_, rows) = store.get_run(org, run).await.unwrap().unwrap();
    let lint = rows.iter().find(|j| j.name == "lint").unwrap();
    assert_eq!(lint.result.map(|r| r.as_str()), Some("failure"));
    assert!(lint.allowed);
    // needs-lint reads jobs.lint.result as "success".
    assert_eq!(state(&store, org, run).await.1["needs-lint"], "queued");
    finish(&store, org, run, r, "needs-lint", None).await;
    finish(&store, org, run, r, "flaky", None).await;
    finish(&store, org, run, r, "after", None).await;
    assert_eq!(state(&store, org, run).await.0, "success");
}

#[tokio::test]
async fn a_job_its_runner_lets_run_too_long_is_stopped() {
    let clock = hod_store::Clock::test();
    let Some(store) = hod_store::testing::database_with_clock(clock.clone()).await else {
        return;
    };
    let org = store.ensure_org("acme").await.unwrap();
    let r = runner(&store, org).await;
    let src = "version: 0\non: [push]\njobs:\n  a:\n    timeout: 1s\n    steps: [{run: x}]\n  b:\n    steps: [{run: x}]\n";
    let run = plan_in(&store, org, "web", src, push("main")).await;
    let lease = start(&store, org, run, r, "a").await;
    start(&store, org, run, r, "b").await;
    clock.advance(Duration::from_millis(1100));
    let long = Duration::from_secs(3600);
    let overdue = store
        .overdue_jobs(long, None, Duration::ZERO, 10)
        .await
        .unwrap();
    let a = job_id(&store, org, run, "a").await;
    assert_eq!(overdue.len(), 1, "b has the default limit: {overdue:?}");
    assert_eq!(
        (overdue[0].job, overdue[0].attempt, overdue[0].timeout_ms),
        (a, 1, 1000)
    );
    advance::time_out(&store, org, run, a, 1, "the job ran out of time (1s)")
        .await
        .unwrap();
    assert_eq!(state(&store, org, run).await.1["a"], "canceling");
    let end = Ending::new(ReasonCode::Cancelled, "the job was cancelled");
    advance::complete_job(&store, org, run, a, r, lease, &end, &[], &[])
        .await
        .unwrap();
    let (code, why) = reason(&store, org, run, "a").await;
    assert_eq!(state(&store, org, run).await.1["a"], "timed_out");
    assert_eq!(
        (code.as_deref(), why.as_str()),
        (Some("timeout"), "the job ran out of time (1s)")
    );
}

/// Jobs that end without their runner completing them (bug sweep
/// 2026-11-29, #4): `allow_failure:` and `retry:` still apply.
const LOSSES: &str = r#"version: 0
on: [push]
jobs:
  lint:
    allow_failure: true
    steps: [{run: x}]
  needs-lint:
    needs: [lint]
    if: jobs.lint.result == "success"
    steps: [{run: x}]
  sturdy:
    retry: [{when: error, max: 1}]
    steps: [{run: x}]
  deploy:
    concurrency: {group: 'deploy-${{ event.branch }}'}
    allow_failure: true
    retry: [{when: error}]
    steps: [{run: x}]
  slow:
    timeout: 1s
    retry: [{when: timeout, max: 1}]
    allow_failure: true
    steps: [{run: x}]
"#;

/// Starts `job` on `runner` and loses it: what [`advance::release_job`]
/// did.
async fn lose(
    store: &Store,
    org: OrgId,
    run: Uuid,
    runner: Uuid,
    job: &str,
) -> hod_store::runners::Released {
    let lease = start(store, org, run, runner, job).await;
    let id = job_id(store, org, run, job).await;
    advance::release_job(store, org, run, id, lease, "the runner stopped renewing")
        .await
        .unwrap()
}

/// Whether `job` ended as a failure its `allow_failure:` allows.
async fn allowed(store: &Store, org: OrgId, run: Uuid, job: &str) -> bool {
    let (_, rows) = store.get_run(org, run).await.unwrap().unwrap();
    rows.iter().find(|j| j.name == job).unwrap().allowed
}

#[tokio::test]
async fn a_lost_runner_s_failure_can_be_allowed() {
    let Some(store) = hod_store::testing::database().await else {
        return;
    };
    let org = store.ensure_org("acme").await.unwrap();
    let r = runner(&store, org).await;
    let run = plan_in(&store, org, "web", LOSSES, push("main")).await;
    for _ in 0..2 {
        lose(&store, org, run, r, "lint").await;
        assert_eq!(
            state(&store, org, run).await.1["lint"],
            "queued",
            "free retry"
        );
    }
    lose(&store, org, run, r, "lint").await;
    assert_eq!(state(&store, org, run).await.1["lint"], "error");
    assert!(allowed(&store, org, run, "lint").await);
    assert_eq!(
        state(&store, org, run).await.1["needs-lint"],
        "queued",
        "jobs.lint.result reads success"
    );
}

#[tokio::test]
async fn retry_rules_for_errors_follow_a_lost_runner_s_free_retries() {
    let Some(store) = hod_store::testing::database().await else {
        return;
    };
    let org = store.ensure_org("acme").await.unwrap();
    let r = runner(&store, org).await;
    let run = plan_in(&store, org, "web", LOSSES, push("main")).await;
    for _ in 0..3 {
        lose(&store, org, run, r, "sturdy").await;
        assert_eq!(state(&store, org, run).await.1["sturdy"], "queued");
    }
    lose(&store, org, run, r, "sturdy").await;
    assert_eq!(
        state(&store, org, run).await.1["sturdy"],
        "error",
        "the rule's one retry is used up"
    );
    assert!(!allowed(&store, org, run, "sturdy").await);
    let id = job_id(&store, org, run, "sturdy").await;
    assert_eq!(store.job_attempts(org, id).await.unwrap().len(), 4);
}

#[tokio::test]
async fn a_job_that_may_still_be_running_is_allowed_but_not_retried() {
    let Some(store) = hod_store::testing::database().await else {
        return;
    };
    let org = store.ensure_org("acme").await.unwrap();
    let r = runner(&store, org).await;
    let run = plan_in(&store, org, "web", LOSSES, push("main")).await;
    // A job in a concurrency group is never retried once started.
    hod_server::concurrency::admit_waiting(&store)
        .await
        .unwrap();
    lose(&store, org, run, r, "deploy").await;
    assert_eq!(state(&store, org, run).await.1["deploy"], "error");
    assert!(allowed(&store, org, run, "deploy").await);
}

#[tokio::test]
async fn a_job_no_runner_takes_can_be_allowed() {
    let Some(store) = hod_store::testing::database().await else {
        return;
    };
    let org = store.ensure_org("acme").await.unwrap();
    let run = plan_in(&store, org, "web", LOSSES, push("main")).await;
    let lint = job_id(&store, org, run, "lint").await;
    let sturdy = job_id(&store, org, run, "sturdy").await;
    sqlx::query("UPDATE jobs SET queued_at = now() - interval '2 days' WHERE id = ANY($1)")
        .bind(vec![lint, sturdy])
        .execute(store.pool())
        .await
        .unwrap();
    let day = Duration::from_secs(24 * 3600);
    for job in [lint, sturdy] {
        assert!(
            advance::expire_queued(&store, org, run, job, day)
                .await
                .unwrap()
        );
    }
    let (_, jobs) = state(&store, org, run).await;
    assert_eq!(jobs["lint"], "error");
    assert!(allowed(&store, org, run, "lint").await);
    assert_eq!(
        jobs["sturdy"], "error",
        "no retry: no runner would take it now either"
    );
    assert!(!allowed(&store, org, run, "sturdy").await);
}

#[tokio::test]
async fn the_lease_watcher_s_timeout_is_retried_and_allowed() {
    let Some(store) = hod_store::testing::database().await else {
        return;
    };
    let org = store.ensure_org("acme").await.unwrap();
    let r = runner(&store, org).await;
    let run = plan_in(&store, org, "web", LOSSES, push("main")).await;
    let slow = job_id(&store, org, run, "slow").await;
    let cancelled = Ending::new(ReasonCode::Cancelled, "the job was cancelled");
    let first = start(&store, org, run, r, "slow").await;
    advance::time_out(&store, org, run, slow, 1, "the job ran out of time (1s)")
        .await
        .unwrap();
    let done = advance::complete_job(&store, org, run, slow, r, first, &cancelled, &[], &[])
        .await
        .unwrap();
    assert_eq!(done, Completed::Done);
    assert_eq!(
        state(&store, org, run).await.1["slow"],
        "queued",
        "retry: when: timeout"
    );
    let attempts = store.job_attempts(org, slow).await.unwrap();
    assert_eq!(attempts[0].reason_code, Some(ReasonCode::Timeout));
    // The runner sends its reply again: the attempt ended so.
    let again = advance::complete_job(&store, org, run, slow, r, first, &cancelled, &[], &[])
        .await
        .unwrap();
    assert_eq!(again, Completed::Again);

    let second = start(&store, org, run, r, "slow").await;
    // A timeout found for the first attempt doesn't stop the second.
    advance::time_out(&store, org, run, slow, 1, "the job ran out of time (1s)")
        .await
        .unwrap();
    assert_eq!(state(&store, org, run).await.1["slow"], "running");
    advance::time_out(&store, org, run, slow, 2, "the job ran out of time (1s)")
        .await
        .unwrap();
    advance::complete_job(&store, org, run, slow, r, second, &cancelled, &[], &[])
        .await
        .unwrap();
    assert_eq!(state(&store, org, run).await.1["slow"], "timed_out");
    assert!(allowed(&store, org, run, "slow").await);
    let (code, _) = reason(&store, org, run, "slow").await;
    assert_eq!(code.as_deref(), Some("timeout"));
}

/// A run whose job its own group skips has nothing failed: it ends
/// `cancelled` (bug sweep 2026-11-29, #49), as on GitHub.
#[tokio::test]
async fn a_run_whose_job_its_group_skips_ends_cancelled() {
    let Some(store) = hod_store::testing::database().await else {
        return;
    };
    let src = "version: 0\non: [push]\njobs:\n  build:\n    steps: [{run: x}]\n  deploy:\n    needs: [build]\n    concurrency: {group: 'deploy-${{ event.branch }}', policy: skip}\n    steps: [{run: x}]\n";
    let org = store.ensure_org("acme").await.unwrap();
    let r = runner(&store, org).await;
    let first = plan_in(&store, org, "web", src, push("main")).await;
    let second = plan_in(&store, org, "web", src, push("main")).await;
    finish(&store, org, first, r, "build", None).await;
    hod_server::concurrency::admit_waiting(&store)
        .await
        .unwrap();
    start(&store, org, first, r, "deploy").await;
    finish(&store, org, second, r, "build", None).await;
    hod_server::concurrency::admit_waiting(&store)
        .await
        .unwrap();
    let (status, jobs) = state(&store, org, second).await;
    assert_eq!(jobs["deploy"], "cancelled", "skipped: the group is busy");
    let (code, _) = reason(&store, org, second, "deploy").await;
    assert_eq!(code.as_deref(), Some("superseded"));
    assert_eq!(status, "cancelled", "nothing failed");
}

/// The runner a Sync read when it came in: a long poll outlasts a drain or
/// a deregistration (bug sweep 2026-11-29, #6).
fn as_read(id: Uuid) -> hod_store::Runner {
    hod_store::Runner {
        id,
        pool: "default".into(),
        trust: hod_store::RunnerTrust::Protected,
        name: "r".into(),
        labels: vec![],
        capabilities: vec![],
        draining: false,
        ephemeral: false,
    }
}

#[tokio::test]
async fn a_runner_drained_or_deregistered_during_its_poll_gets_no_job() {
    let Some(store) = hod_store::testing::database().await else {
        return;
    };
    let org = store.ensure_org("acme").await.unwrap();
    let drained = runner(&store, org).await;
    let gone = runner(&store, org).await;
    let run = plan(&store, org, "main").await;
    store.drain_runner(org, drained).await.unwrap();
    assert!(store.deregister_runner(org, gone).await.unwrap());
    for r in [drained, gone] {
        let got = advance::dispatch(&store, org, &as_read(r), TTL)
            .await
            .unwrap();
        assert!(got.is_none(), "{got:?}");
    }
    assert_eq!(state(&store, org, run).await.1["build"], "queued");
}

/// A deregistered runner's jobs lose their leases' renewals and their job
/// tokens at once (bug sweep 2026-11-29, #7).
#[tokio::test]
async fn deregistering_a_runner_cuts_its_jobs_off_at_once() {
    let Some(store) = hod_store::testing::database().await else {
        return;
    };
    let org = store.ensure_org("acme").await.unwrap();
    let r = runner(&store, org).await;
    let run = plan(&store, org, "main").await;
    let lease = start(&store, org, run, r, "build").await;
    let build = job_id(&store, org, run, "build").await;
    store
        .put_job_token(org, build, lease, b"job-token", None)
        .await
        .unwrap();
    assert!(store.job_by_token(b"job-token").await.unwrap().is_some());
    assert!(store.deregister_runner(org, r).await.unwrap());
    assert!(
        store.job_by_token(b"job-token").await.unwrap().is_none(),
        "no more secrets, identities or pushes"
    );
    assert!(
        store
            .renew_lease(org, None, build, lease, TTL)
            .await
            .unwrap()
            .is_none(),
        "PushJobEvents renews nothing"
    );
}
