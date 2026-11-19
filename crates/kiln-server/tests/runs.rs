//! RunService over HTTP with the generated Connect client: triggering runs
//! from a local git repository, reading, listing and cancelling them.
//! Skipped when no Postgres is available.

use connectrpc::ErrorCode;
use connectrpc::client::{ClientConfig, HttpClient};
use kiln_proto::connect::kiln::v1::RunServiceClient;
use kiln_proto::kiln::v1::{
    CancelRunRequest, GetLogsRequest, GetRunRequest, ListRunsRequest, Run, TriggerRunRequest,
};
use kiln_server::testing::{GitRepo, TEST_TOKEN, TestServer};

const PIPELINE: &str = r#"version: 0
on:
  push:
    branches: [release]
jobs:
  build:
    steps: [{run: make}]
  test:
    needs: [build]
    steps: [{run: make test}]
  docs:
    if: event.branch == "docs"
    steps: [{run: make docs}]
"#;

fn client(s: &TestServer, token: &str) -> RunServiceClient<HttpClient> {
    let config = ClientConfig::new(s.url.parse().unwrap())
        .with_default_header("authorization", format!("Bearer {token}"));
    RunServiceClient::new(HttpClient::plaintext(), config)
}

async fn trigger(
    c: &RunServiceClient<HttpClient>,
    repo: &str,
    sha: &str,
    git_ref: &str,
) -> Result<Run, connectrpc::ConnectError> {
    let r = c
        .trigger_run(TriggerRunRequest {
            repo_url: repo.into(),
            sha: sha.into(),
            r#ref: git_ref.into(),
            ..Default::default()
        })
        .await?
        .into_owned();
    Ok(r.run.into_option().expect("a run"))
}

fn statuses(r: &Run) -> Vec<(&str, &str)> {
    r.jobs
        .iter()
        .map(|j| (j.name.as_str(), j.status.as_str()))
        .collect()
}

#[tokio::test]
async fn trigger_plans_a_run() {
    let Some(s) = TestServer::start().await else {
        return;
    };
    let repo = GitRepo::new("api", &[(".kiln/pipeline.yaml", PIPELINE)]);
    let sha = repo.git(&["rev-parse", "HEAD"]);
    let c = client(&s, TEST_TOKEN);

    // The pipeline only runs on pushes to release; manual runs ignore that.
    let run = trigger(&c, &repo.url(), &sha, "").await.unwrap();
    assert_eq!(run.number, 1);
    assert_eq!(run.status, "queued");
    assert_eq!(run.trigger, "manual");
    assert_eq!(run.r#ref, "refs/heads/trunk");
    assert_eq!(run.sha, sha);
    assert!(
        run.project.starts_with("kiln-fixture-api"),
        "{}",
        run.project
    );
    assert_eq!(
        statuses(&run),
        [
            ("build", "queued"),
            ("docs", "skipped"),
            ("test", "pending")
        ]
    );
    let docs = run.jobs.iter().find(|j| j.name == "docs").unwrap();
    assert_eq!(docs.reason, "if: event.branch == \"docs\" is false");

    // The event is the run's: on branch docs, the docs job is queued.
    let run2 = trigger(&c, &repo.url(), &sha, "docs").await.unwrap();
    assert_eq!(run2.number, 2);
    assert_eq!(run2.r#ref, "refs/heads/docs");
    assert_eq!(
        statuses(&run2),
        [("build", "queued"), ("docs", "queued"), ("test", "pending")]
    );

    let got = c
        .get_run(GetRunRequest {
            run_id: run.id.clone(),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_owned();
    assert_eq!(got.run.into_option().unwrap(), run);

    // Logs: nothing has run yet.
    let logs = c
        .get_logs(GetLogsRequest {
            run_id: run.id.clone(),
            job: "build".into(),
            offset: 0,
            ..Default::default()
        })
        .await
        .unwrap()
        .into_owned();
    assert!(logs.data.is_empty() && !logs.complete);
    let logs = c
        .get_logs(GetLogsRequest {
            run_id: run.id.clone(),
            job: "docs".into(),
            offset: 0,
            ..Default::default()
        })
        .await
        .unwrap()
        .into_owned();
    assert!(logs.complete, "a skipped job's log is complete");
    let e = c
        .get_logs(GetLogsRequest {
            run_id: run.id.clone(),
            job: "nope".into(),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::NotFound);

    // Cancel: unstarted jobs are cancelled, and so is the run. Twice is fine.
    for _ in 0..2 {
        let r = c
            .cancel_run(CancelRunRequest {
                run_id: run.id.clone(),
                ..Default::default()
            })
            .await
            .unwrap()
            .into_owned()
            .run
            .into_option()
            .unwrap();
        assert_eq!(r.status, "cancelled");
        assert!(r.finished_at_ms > 0);
        assert_eq!(
            statuses(&r),
            [
                ("build", "cancelled"),
                ("docs", "skipped"),
                ("test", "cancelled")
            ]
        );
    }
}

#[tokio::test]
async fn list_runs_pages_newest_first() {
    let Some(s) = TestServer::start().await else {
        return;
    };
    let repo = GitRepo::new("list", &[(".kiln/pipeline.yaml", PIPELINE)]);
    let sha = repo.git(&["rev-parse", "HEAD"]);
    let c = client(&s, TEST_TOKEN);
    for _ in 0..3 {
        trigger(&c, &repo.url(), &sha, "").await.unwrap();
    }
    let list = |token: &str, size: i32| {
        c.list_runs(ListRunsRequest {
            page_size: size,
            page_token: token.into(),
            ..Default::default()
        })
    };
    let p1 = list("", 2).await.unwrap().into_owned();
    assert_eq!(p1.runs.iter().map(|r| r.number).collect::<Vec<_>>(), [3, 2]);
    assert!(p1.runs.iter().all(|r| r.jobs.is_empty()));
    assert!(!p1.next_page_token.is_empty());
    let p2 = list(&p1.next_page_token, 2).await.unwrap().into_owned();
    assert_eq!(p2.runs.iter().map(|r| r.number).collect::<Vec<_>>(), [1]);
    assert!(p2.next_page_token.is_empty());
    let all = list("", 0).await.unwrap().into_owned();
    assert_eq!(all.runs.len(), 3);
    assert!(all.next_page_token.is_empty());

    let e = list("not-a-token", 0).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidArgument);
    let other = c
        .list_runs(ListRunsRequest {
            project: "other".into(),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_owned();
    assert!(other.runs.is_empty());
}

#[tokio::test]
async fn bad_triggers_are_refused() {
    let Some(s) = TestServer::start().await else {
        return;
    };
    let good = GitRepo::new("good", &[(".kiln/pipeline.yaml", PIPELINE)]);
    let good_sha = good.git(&["rev-parse", "HEAD"]);
    let broken = GitRepo::new(
        "broken",
        &[(
            ".kiln/pipeline.yaml",
            "version: 0\njobs:\n  a:\n    if: event.nope\n    steps: [{run: x}]\n",
        )],
    );
    let broken_sha = broken.git(&["rev-parse", "HEAD"]);
    let c = client(&s, TEST_TOKEN);

    let code = |r: Result<Run, connectrpc::ConnectError>| r.unwrap_err();
    let e = code(trigger(&c, &broken.url(), &broken_sha, "").await);
    assert_eq!(e.code, ErrorCode::InvalidArgument);
    assert!(e.message.as_deref().unwrap_or("").contains("nope"), "{e:?}");

    let e = code(trigger(&c, &good.url(), &"0".repeat(40), "").await);
    assert_eq!(e.code, ErrorCode::FailedPrecondition);
    let e = code(trigger(&c, &good.url(), "abc", "").await);
    assert_eq!(e.code, ErrorCode::InvalidArgument);
    let e = code(trigger(&c, "https://example.com/x", &good_sha, "").await);
    assert_eq!(
        e.code,
        ErrorCode::InvalidArgument,
        "https isn't allowed here"
    );
    let e = code(trigger(&c, &good.url(), &good_sha, "refs/pull/1/head").await);
    assert_eq!(e.code, ErrorCode::InvalidArgument);

    // Nothing was stored.
    let runs = c
        .list_runs(ListRunsRequest::default())
        .await
        .unwrap()
        .into_owned();
    assert!(runs.runs.is_empty());

    // Unknown and malformed run IDs.
    let e = c
        .get_run(GetRunRequest {
            run_id: uuid::Uuid::now_v7().to_string(),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::NotFound);
    let e = c
        .cancel_run(CancelRunRequest {
            run_id: "x".into(),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidArgument);

    // The admin token is required.
    let e = code(trigger(&client(&s, "wrong"), &good.url(), &good_sha, "").await);
    assert_eq!(e.code, ErrorCode::PermissionDenied);
}
