//! The scheduler against a test database (kiln_store::testing): planning,
//! advancing on job results, and cancelling. Skipped when no Postgres is
//! available.

use std::collections::HashMap;

use buffa::Message;
use kiln_pipeline::ir;
use kiln_server::scheduler::{self, Error};
use kiln_store::{NewJob, NewRun, OrgId, Store};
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
    // The checker runs wasm through wasmtime-wasi's own runtime, which can't
    // start on a tokio thread.
    let p = tokio::task::spawn_blocking(|| {
        let mut checker = kiln_cel::Checker::new(kiln_proto::DESCRIPTOR_SET).unwrap();
        kiln_pipeline::compile("p.yaml", PIPELINE, &mut checker).unwrap_or_else(|d| panic!("{d}"))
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
        .ensure_project(org, "https://x.test/app", "app", "main")
        .await
        .unwrap();
    let run = NewRun {
        project_id: project.id,
        trigger: "manual".into(),
        sha: event.sha.clone(),
        git_ref: event.r#ref.clone(),
        event: event.encode_to_vec(),
        pipeline_ir: p.ir.encode_to_vec(),
        jobs: p
            .ir
            .jobs
            .iter()
            .map(|j| NewJob {
                name: j.name.clone(),
                needs: j.needs.clone(),
                runs_on: j.runs_on.clone(),
                capabilities: vec![],
            })
            .collect(),
    };
    scheduler::plan_run(store, org, run).await.unwrap()
}

/// The run's status and each job's status.
async fn state(store: &Store, org: OrgId, run: Uuid) -> (String, HashMap<String, String>) {
    let (r, jobs) = store.get_run(org, run).await.unwrap().unwrap();
    (
        r.status,
        jobs.into_iter().map(|j| (j.name, j.status)).collect(),
    )
}

async fn finish(store: &Store, org: OrgId, run: Uuid, job: &str, status: &str) {
    let (_, jobs) = store.get_run(org, run).await.unwrap().unwrap();
    let id = jobs.iter().find(|j| j.name == job).unwrap().id;
    scheduler::finish_job(store, org, id, status, "")
        .await
        .unwrap();
}

fn expect(pairs: &[(&str, &str)]) -> HashMap<String, String> {
    pairs
        .iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect()
}

#[tokio::test]
async fn plans_and_advances_a_run() {
    let Some(store) = kiln_store::testing::database().await else {
        return;
    };
    let org = store.ensure_org("acme").await.unwrap();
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

    finish(&store, org, run, "build", "succeeded").await;
    finish(&store, org, run, "lint", "succeeded").await;
    let (status, jobs) = state(&store, org, run).await;
    assert_eq!(status, "running");
    assert_eq!(jobs["test"], "queued");
    assert_eq!(jobs["deploy"], "pending");

    // test fails: deploy is skipped, and so is notify after it; on-failure
    // reads jobs.test, so it runs.
    finish(&store, org, run, "test", "failed").await;
    let (_, jobs) = state(&store, org, run).await;
    assert_eq!(jobs["deploy"], "skipped");
    assert_eq!(jobs["notify"], "skipped");
    assert_eq!(jobs["on-failure"], "queued");
    let (_, rows) = store.get_run(org, run).await.unwrap().unwrap();
    let deploy = rows.iter().find(|j| j.name == "deploy").unwrap();
    assert_eq!(deploy.reason, "needs test, which ended with failure");

    finish(&store, org, run, "on-failure", "succeeded").await;
    let (r, _) = store.get_run(org, run).await.unwrap().unwrap();
    assert_eq!(r.status, "failed");
    assert!(r.finished_at.is_some() && r.started_at.is_some());
}

#[tokio::test]
async fn false_conditions_skip_and_runs_can_succeed() {
    let Some(store) = kiln_store::testing::database().await else {
        return;
    };
    let org = store.ensure_org("acme").await.unwrap();
    let run = plan(&store, org, "feature").await;
    for job in ["build", "lint", "test"] {
        finish(&store, org, run, job, "succeeded").await;
    }
    let (status, jobs) = state(&store, org, run).await;
    // vars.deploy is false off main; the skip cascades to notify, and
    // on-failure's if: is false because test succeeded.
    assert_eq!(jobs["deploy"], "skipped");
    assert_eq!(jobs["notify"], "skipped");
    assert_eq!(jobs["on-failure"], "skipped");
    assert_eq!(status, "succeeded");
}

#[tokio::test]
async fn cancelling_stops_unstarted_jobs() {
    let Some(store) = kiln_store::testing::database().await else {
        return;
    };
    let org = store.ensure_org("acme").await.unwrap();
    let run = plan(&store, org, "main").await;
    scheduler::cancel_run(&store, org, run).await.unwrap();
    scheduler::cancel_run(&store, org, run).await.unwrap();
    let (status, jobs) = state(&store, org, run).await;
    assert_eq!(status, "cancelled");
    assert!(jobs.values().all(|s| s == "cancelled"), "{jobs:?}");

    // Other orgs can't see or cancel it.
    let other = store.ensure_org("globex").await.unwrap();
    assert!(matches!(
        scheduler::cancel_run(&store, other, run).await,
        Err(Error::NotFound)
    ));
}
