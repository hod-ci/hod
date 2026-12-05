//! The REST API over HTTP: triggering runs from a local git repository,
//! reading, listing and cancelling them, logs, and problem-details errors.
//! Skipped when no Postgres is available.

use hod_api::{
    AuditPage, JobStatus, Problem, ProjectList, ReasonCode, Run, RunPage, RunResult, RunStatus,
    ServerInfo,
};
use hod_server::testing::{GitRepo, TEST_TOKEN, TestServer};
use reqwest::{Method, RequestBuilder, StatusCode};
use serde_json::json;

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

struct Api<'a> {
    s: &'a TestServer,
    c: reqwest::Client,
}

impl Api<'_> {
    fn new(s: &TestServer) -> Api<'_> {
        Api {
            s,
            c: hod_tls::client(),
        }
    }

    fn req(&self, method: Method, path: &str) -> RequestBuilder {
        self.c
            .request(method, format!("{}{path}", self.s.url))
            .bearer_auth(TEST_TOKEN)
    }

    /// Triggers a run of HEAD as `git_ref` (empty: the default branch),
    /// which is made to point at HEAD first: a manual run's commit must be
    /// its ref's tip.
    async fn trigger(&self, repo: &GitRepo, git_ref: &str) -> reqwest::Response {
        let sha = repo.git(&["rev-parse", "HEAD"]);
        if let Some(tag) = git_ref.strip_prefix("refs/tags/") {
            repo.git(&["tag", "-f", tag]);
        } else if !git_ref.is_empty() {
            let branch = git_ref.strip_prefix("refs/heads/").unwrap_or(git_ref);
            if repo.git(&["branch", "--show-current"]) != branch {
                repo.git(&["branch", "-f", branch]);
            }
        }
        self.req(Method::POST, "/api/v1/orgs/acme/runs")
            .json(&json!({"repo_url": repo.url(), "sha": sha, "ref": git_ref}))
            .send()
            .await
            .unwrap()
    }

    async fn get<T: serde::de::DeserializeOwned>(&self, path: &str) -> T {
        let r = self.req(Method::GET, path).send().await.unwrap();
        assert_eq!(r.status(), StatusCode::OK, "GET {path}");
        r.json().await.unwrap()
    }
}

/// Checks that `r` is a problem-details error with `status`; returns it.
async fn problem(r: reqwest::Response, status: StatusCode) -> Problem {
    assert_eq!(r.status(), status);
    assert_eq!(
        r.headers()["content-type"],
        "application/problem+json",
        "errors are problem details"
    );
    let p: Problem = r.json().await.unwrap();
    assert_eq!(
        (p.kind.as_str(), p.status),
        ("about:blank", status.as_u16())
    );
    p
}

/// Each job's status, or its result once it has ended.
fn statuses(r: &Run) -> Vec<(&str, String)> {
    r.jobs
        .iter()
        .map(|j| {
            let s = match (j.status, j.result) {
                (JobStatus::Ended, Some(res)) => res.to_string(),
                (st, _) => st.to_string(),
            };
            (j.name.as_str(), s)
        })
        .collect()
}

fn want<'a>(pairs: &[(&'a str, &str)]) -> Vec<(&'a str, String)> {
    pairs.iter().map(|(a, b)| (*a, b.to_string())).collect()
}

#[tokio::test]
async fn trigger_get_cancel_and_logs() {
    let Some(s) = TestServer::start().await else {
        return;
    };
    let api = Api::new(&s);
    let repo = GitRepo::new("api", &[(".hod/pipeline.yaml", PIPELINE)]);

    let info: ServerInfo = api.get("/api/v1/server").await;
    assert_eq!(info.org, "acme");

    // The pipeline only runs on pushes to release; manual runs ignore that.
    let r = api.trigger(&repo, "").await;
    assert_eq!(r.status(), StatusCode::CREATED);
    let location = r.headers()["location"].to_str().unwrap().to_string();
    let run: Run = r.json().await.unwrap();
    assert_eq!(
        location,
        format!("/api/v1/orgs/acme/projects/{}/runs/1", run.project)
    );
    assert!(
        run.project.starts_with("hod-fixture-api"),
        "{}",
        run.project
    );
    assert_eq!((run.org.as_str(), run.number), ("acme", 1));
    assert_eq!(run.status, RunStatus::Queued);
    assert_eq!(run.trigger, "manual");
    assert_eq!(run.git_ref, "refs/heads/trunk");
    assert!(run.started_at.is_none() && run.finished_at.is_none());
    assert_eq!((run.result, run.attempt), (None, 1));
    assert_eq!(
        statuses(&run),
        want(&[
            ("build", "queued"),
            ("docs", "skipped"),
            ("test", "pending")
        ])
    );
    assert_eq!(run.jobs[1].reason, "if: event.branch == \"docs\" is false");
    assert_eq!(run.jobs[1].reason_code, Some(ReasonCode::Condition));
    // No runner is online: the queued job says so.
    assert_eq!(
        run.jobs[0].reason,
        "no protected runner is online: default-branch and tag jobs run only on protected runners"
    );
    assert!(run.jobs[0].queued_at.is_some());

    // The event is the run's: on branch docs, the docs job is queued.
    let run2: Run = api.trigger(&repo, "docs").await.json().await.unwrap();
    assert_eq!((run2.number, run2.git_ref.as_str()), (2, "refs/heads/docs"));
    assert_eq!(
        statuses(&run2),
        want(&[("build", "queued"), ("docs", "queued"), ("test", "pending")])
    );

    let got: Run = api.get(&location).await;
    assert_eq!(got, run);

    // Logs: nothing has run yet.
    let log = |job: &str, query: &str| {
        api.req(Method::GET, &format!("{location}/jobs/{job}/log{query}"))
            .send()
    };
    let r = log("build", "?offset=7").await.unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(r.headers()["hod-log-next-offset"], "7");
    assert_eq!(r.headers()["hod-log-complete"], "false");
    assert!(r.bytes().await.unwrap().is_empty());
    let r = log("docs", "").await.unwrap();
    assert_eq!(
        r.headers()["hod-log-complete"],
        "true",
        "skipped jobs' logs are complete"
    );
    let p = problem(log("nope", "").await.unwrap(), StatusCode::NOT_FOUND).await;
    assert!(p.detail.contains("no job \"nope\""), "{p:?}");
    problem(
        log("build", "?offset=-1").await.unwrap(),
        StatusCode::BAD_REQUEST,
    )
    .await;

    // Cancel: unstarted jobs are cancelled, and so is the run. Twice is fine.
    for _ in 0..2 {
        let r = api
            .req(Method::POST, &format!("{location}/cancel"))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        let run: Run = r.json().await.unwrap();
        assert_eq!(
            (run.status, run.result),
            (RunStatus::Ended, Some(RunResult::Cancelled))
        );
        assert!(run.finished_at.is_some());
        assert_eq!(
            statuses(&run),
            want(&[
                ("build", "cancelled"),
                ("docs", "skipped"),
                ("test", "cancelled")
            ])
        );
    }

    // The job endpoint: the job with its attempts (none: it never ran).
    let job: hod_api::Job = api.get(&format!("{location}/jobs/build")).await;
    assert_eq!(job.reason_code, Some(ReasonCode::Cancelled));
    assert!(job.attempts.is_empty());
    problem(
        api.req(Method::GET, &format!("{location}/jobs/nope"))
            .send()
            .await
            .unwrap(),
        StatusCode::NOT_FOUND,
    )
    .await;
    // A log attempt the job doesn't have.
    problem(
        log("build", "?attempt=1").await.unwrap(),
        StatusCode::NOT_FOUND,
    )
    .await;

    // Rerun: the cancelled jobs run again as attempt 2; a bad body is 400.
    let rerun = |body: &'static str| {
        api.req(Method::POST, &format!("{location}/rerun"))
            .header("content-type", "application/json")
            .body(body)
            .send()
    };
    problem(
        rerun(r#"{"jobs":"some"}"#).await.unwrap(),
        StatusCode::BAD_REQUEST,
    )
    .await;
    let r = rerun("").await.unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let again: Run = r.json().await.unwrap();
    assert_eq!((again.status, again.attempt), (RunStatus::Queued, 2));
    assert_eq!(
        statuses(&again),
        want(&[
            ("build", "queued"),
            ("docs", "skipped"),
            ("test", "pending")
        ])
    );
    // The audit log names the attempt and which jobs ran again.
    let audit: AuditPage = api.get("/api/v1/orgs/acme/audit?action=RunRerun").await;
    assert_eq!(
        audit.events[0].details,
        json!({"attempt": 2, "jobs": "failed"})
    );
    // Still going: a second rerun conflicts.
    problem(rerun("{}").await.unwrap(), StatusCode::CONFLICT).await;
    api.req(Method::POST, &format!("{location}/cancel"))
        .send()
        .await
        .unwrap();

    // Unknown runs, projects and orgs.
    let p = format!("/api/v1/orgs/acme/projects/{}/runs/9", run.project);
    problem(
        api.req(Method::GET, &p).send().await.unwrap(),
        StatusCode::NOT_FOUND,
    )
    .await;
    for path in [
        "/api/v1/orgs/acme/projects/nope/runs",
        "/api/v1/orgs/nope/runs",
        "/api/v1/orgs/nope/projects/x/runs/1",
        "/api/v1/nothing-here",
    ] {
        let r = api.req(Method::GET, path).send().await.unwrap();
        problem(r, StatusCode::NOT_FOUND).await;
    }
    let p = format!("/api/v1/orgs/acme/projects/{}/runs/x", run.project);
    problem(
        api.req(Method::GET, &p).send().await.unwrap(),
        StatusCode::BAD_REQUEST,
    )
    .await;
}

#[tokio::test]
async fn lists_page_newest_first() {
    let Some(s) = TestServer::start().await else {
        return;
    };
    let api = Api::new(&s);
    let repo = GitRepo::new("list", &[(".hod/pipeline.yaml", PIPELINE)]);
    let mut project = String::new();
    for _ in 0..3 {
        let run: Run = api.trigger(&repo, "").await.json().await.unwrap();
        project = run.project;
    }
    let numbers = |p: &RunPage| p.runs.iter().map(|r| r.number).collect::<Vec<_>>();

    let p1: RunPage = api.get("/api/v1/orgs/acme/runs?limit=2").await;
    assert_eq!(numbers(&p1), [3, 2]);
    // Lists carry each run's jobs, for the UI's job pills.
    for r in &p1.runs {
        let names: Vec<_> = r.jobs.iter().map(|j| j.name.as_str()).collect();
        assert_eq!(names, ["build", "docs", "test"], "run {}", r.number);
    }
    let cursor = p1.next_cursor.clone().expect("a next page");
    let p2: RunPage = api
        .get(&format!("/api/v1/orgs/acme/runs?limit=2&cursor={cursor}"))
        .await;
    assert_eq!(numbers(&p2), [1]);
    assert_eq!(p2.next_cursor, None);

    let all: RunPage = api.get("/api/v1/orgs/acme/runs").await;
    assert_eq!((all.runs.len(), all.next_cursor), (3, None));
    let mine: RunPage = api
        .get(&format!(
            "/api/v1/orgs/acme/projects/{project}/runs?limit=1"
        ))
        .await;
    assert_eq!(numbers(&mine), [3]);
    let filtered: RunPage = api.get("/api/v1/orgs/acme/runs?project=other").await;
    assert!(filtered.runs.is_empty());

    for bad in [
        "?cursor=not-a-cursor",
        "?limit=0",
        "?limit=x",
        "?colour=red",
    ] {
        let r = api
            .req(Method::GET, &format!("/api/v1/orgs/acme/runs{bad}"))
            .send()
            .await
            .unwrap();
        problem(r, StatusCode::BAD_REQUEST).await;
    }
}

#[tokio::test]
async fn projects_and_runs_are_found_from_a_checkout() {
    let Some(s) = TestServer::start().await else {
        return;
    };
    let api = Api::new(&s);
    let repo = GitRepo::new("lookup", &[(".hod/pipeline.yaml", PIPELINE)]);
    let first: Run = api.trigger(&repo, "").await.json().await.unwrap();
    let sha = first.sha.clone();
    api.trigger(&repo, "feat").await;
    let tag: Run = api
        .trigger(&repo, "refs/tags/v1")
        .await
        .json()
        .await
        .unwrap();

    // The project for a repository, by whatever URL names it.
    let url = format!("{}.git/", repo.url());
    let found: ProjectList = api
        .get(&format!("/api/v1/orgs/acme/projects?repo={url}"))
        .await;
    let names: Vec<_> = found.projects.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, [first.project.as_str()]);
    assert_eq!(found.projects[0].repo_url, repo.url());
    let none: ProjectList = api
        .get("/api/v1/orgs/acme/projects?repo=git@x.test:a/b.git")
        .await;
    assert!(none.projects.is_empty());
    let all: ProjectList = api.get("/api/v1/orgs/acme/projects").await;
    assert_eq!(all.projects.len(), 1);
    let r = api
        .req(Method::GET, "/api/v1/orgs/acme/projects?repo=nope")
        .send()
        .await
        .unwrap();
    problem(r, StatusCode::BAD_REQUEST).await;

    // Runs by branch, full ref and commit.
    let numbers = |p: &RunPage| p.runs.iter().map(|r| r.number).collect::<Vec<_>>();
    let project = &first.project;
    let feat: RunPage = api
        .get(&format!(
            "/api/v1/orgs/acme/projects/{project}/runs?ref=feat"
        ))
        .await;
    assert_eq!(numbers(&feat), [2]);
    let tagged: RunPage = api.get("/api/v1/orgs/acme/runs?ref=refs/tags/v1").await;
    assert_eq!(numbers(&tagged), [tag.number]);
    let trunk: RunPage = api
        .get(&format!(
            "/api/v1/orgs/acme/runs?project={project}&ref=trunk&sha={sha}"
        ))
        .await;
    assert_eq!(numbers(&trunk), [1]);
    let other: RunPage = api
        .get(&format!("/api/v1/orgs/acme/runs?sha={}", "0".repeat(40)))
        .await;
    assert!(other.runs.is_empty());
}

#[tokio::test]
async fn lists_filter_by_state_trigger_text_and_branch() {
    let Some(s) = TestServer::start().await else {
        return;
    };
    let api = Api::new(&s);
    let repo = GitRepo::new("filters", &[(".hod/pipeline.yaml", PIPELINE)]);
    let by_ref = async |git_ref: &str| -> Run {
        let r = api
            .req(Method::POST, "/api/v1/orgs/acme/runs")
            .json(&json!({"repo_url": repo.url(), "ref": git_ref}))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::CREATED, "trigger {git_ref:?}");
        r.json().await.unwrap()
    };

    // A trigger may name only a branch: the run is for its head, and is
    // called by the commit's subject.
    let trunk_sha = repo.commit_with("Retry webhook deliveries on 502\n\nBody text.", &[]);
    let first = by_ref("").await;
    assert_eq!(
        (first.sha.as_str(), first.git_ref.as_str()),
        (trunk_sha.as_str(), "refs/heads/trunk")
    );
    assert_eq!(first.title, "Retry webhook deliveries on 502");
    assert_eq!(first.actor, "admin");
    repo.git(&["checkout", "--quiet", "-b", "renovate/tokio"]);
    repo.commit_with("Bump tokio to 1.48", &[]);
    let second = by_ref("renovate/tokio").await;
    assert_eq!(second.title, "Bump tokio to 1.48");
    repo.git(&["checkout", "--quiet", "-b", "itay/log-sse"]);
    repo.commit_with("Stream log rows over SSE", &[]);
    let third = by_ref("itay/log-sse").await;
    let project = first.project.clone();

    let numbers = async |query: &str| -> Vec<i64> {
        let path = format!("/api/v1/orgs/acme/projects/{project}/runs?{query}");
        let page: RunPage = api.get(&path).await;
        let org: RunPage = api
            .get(&format!("/api/v1/orgs/acme/runs?project={project}&{query}"))
            .await;
        let n: Vec<i64> = page.runs.iter().map(|r| r.number).collect();
        let m: Vec<i64> = org.runs.iter().map(|r| r.number).collect();
        assert_eq!(n, m, "both lists filter alike: {query}");
        n
    };
    // Text: a title or branch substring ignoring case, a number, a SHA
    // prefix. `%` and `_` are only themselves.
    assert_eq!(numbers("q=WEBHOOK").await, [1]);
    assert_eq!(numbers("q=log-sse").await, [3]);
    assert_eq!(numbers("q=%23").await, Vec::<i64>::new());
    assert_eq!(numbers("q=%25").await, Vec::<i64>::new());
    assert_eq!(numbers("q=%232").await, [2]);
    assert_eq!(numbers("q=3").await, [3]);
    assert_eq!(numbers(&format!("q={}", &third.sha[..7])).await, [3]);
    assert_eq!(
        numbers("q=%20%20").await,
        [3, 2, 1],
        "blank text matches all"
    );
    // Branches to leave out, by glob.
    assert_eq!(numbers("branch_not=renovate/*").await, [3, 1]);
    assert_eq!(numbers("branch_not=renovate").await, [3, 2, 1]);
    // Trigger, and runs of the caller's own: the admin token is no user.
    assert_eq!(numbers("trigger=manual").await, [3, 2, 1]);
    assert_eq!(numbers("trigger=push").await, Vec::<i64>::new());
    assert_eq!(numbers("mine=true").await, Vec::<i64>::new());
    // States: unstarted runs wait; a cancelled one ended so.
    assert_eq!(numbers("status=waiting").await, [3, 2, 1]);
    let r = api
        .req(
            Method::POST,
            &format!("/api/v1/orgs/acme/projects/{project}/runs/2/cancel"),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(numbers("status=cancelled").await, [2]);
    assert_eq!(numbers("status=waiting").await, [3, 1]);
    assert_eq!(numbers("status=cancelled,%20waiting").await, [3, 2, 1]);
    assert_eq!(
        numbers("status=passed,failed,running").await,
        Vec::<i64>::new()
    );
    // Filters combine, and page.
    assert_eq!(numbers("status=waiting&q=e&limit=1").await, [3]);
    let p: RunPage = api
        .get(&format!(
            "/api/v1/orgs/acme/projects/{project}/runs?status=waiting&limit=1"
        ))
        .await;
    let cursor = p.next_cursor.expect("a second page");
    assert_eq!(
        numbers(&format!("status=waiting&limit=1&cursor={cursor}")).await,
        [1]
    );

    for bad in ["status=done", "status=", "trigger=webhook"] {
        if bad == "status=" {
            // Empty means any.
            assert_eq!(numbers(bad).await, [3, 2, 1]);
            continue;
        }
        let r = api
            .req(Method::GET, &format!("/api/v1/orgs/acme/runs?{bad}"))
            .send()
            .await
            .unwrap();
        problem(r, StatusCode::BAD_REQUEST).await;
    }
}

#[tokio::test]
async fn bad_triggers_are_refused() {
    let Some(s) = TestServer::start().await else {
        return;
    };
    let api = Api::new(&s);
    let good = GitRepo::new("good", &[(".hod/pipeline.yaml", PIPELINE)]);
    let old = good.git(&["rev-parse", "HEAD"]);
    let sha = good.commit(&[("a", "a")]);
    let broken = GitRepo::new(
        "broken",
        &[(
            ".hod/pipeline.yaml",
            "version: 0\njobs:\n  a:\n    if: event.nope\n    steps: [{run: x}]\n",
        )],
    );

    let p = problem(api.trigger(&broken, "").await, StatusCode::BAD_REQUEST).await;
    assert!(p.detail.contains("nope"), "{p:?}");

    let post = |body: serde_json::Value| {
        api.req(Method::POST, "/api/v1/orgs/acme/runs")
            .json(&body)
            .send()
    };
    let url = good.url();
    for (body, status) in [
        // A commit that isn't the ref's tip can't run as that ref
        // (KIL-196), named or the default branch.
        (
            json!({"repo_url": url, "sha": "0".repeat(40)}),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({"repo_url": url, "sha": old, "ref": "trunk"}),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({"repo_url": url, "sha": old}),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({"repo_url": url, "sha": "abc"}),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({"repo_url": "https://example.com/x", "sha": sha}),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({"repo_url": url, "sha": sha, "ref": "refs/pull/1/head"}),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({"repo_url": url, "sha": sha, "branch": "x"}),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({"repo_url": url, "ref": "no-such-branch"}),
            StatusCode::BAD_REQUEST,
        ),
    ] {
        problem(post(body.clone()).await.unwrap(), status).await;
    }
    let r = api
        .req(Method::POST, "/api/v1/orgs/acme/runs")
        .body("{not json")
        .header("content-type", "application/json")
        .send()
        .await
        .unwrap();
    problem(r, StatusCode::BAD_REQUEST).await;
    let r = api
        .req(Method::POST, "/api/v1/orgs/nope/runs")
        .json(&json!({"repo_url": url, "sha": sha}))
        .send()
        .await
        .unwrap();
    problem(r, StatusCode::NOT_FOUND).await;

    // Nothing was stored.
    let runs: RunPage = api.get("/api/v1/orgs/acme/runs").await;
    assert!(runs.runs.is_empty());
}

#[tokio::test]
async fn the_admin_token_is_required() {
    let Some(s) = TestServer::start().await else {
        return;
    };
    let c = hod_tls::client();
    let url = format!("{}/api/v1/orgs/acme/runs", s.url);
    let r = c.get(&url).send().await.unwrap();
    assert_eq!(r.headers()["www-authenticate"], "Bearer");
    problem(r, StatusCode::UNAUTHORIZED).await;
    let r = c.get(&url).bearer_auth("wrong").send().await.unwrap();
    problem(r, StatusCode::FORBIDDEN).await;

    // The OpenAPI document is served too.
    let r = c
        .get(format!("{}/api/v1/openapi.json", s.url))
        .bearer_auth(TEST_TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(r.text().await.unwrap(), hod_server::api::openapi_json());
}
