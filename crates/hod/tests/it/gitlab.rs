//! End to end with a real GitLab (design/testing.md, section 3): a push
//! to a project on it sends a webhook, signed with a signing token, to a Hod
//! server; a runner runs the pipeline, and the commit shows a status per job.
//! Also merge requests, annotated tags, deleted branches, branches the
//! pipeline doesn't run for, failing jobs and merge requests from forks.
//! Skipped when Docker or Postgres isn't available, unless
//! `HOD_REQUIRE_DOCKER` / `HOD_REQUIRE_DB` is set.
//!
//! These also pin down what GitLab's documentation leaves open: what a
//! branch deletion and an annotated tag send, and what posting a status name
//! again does.
//!
//! With `HOD_RECORD_FIXTURES=<dir>`, the payloads GitLab sent are written
//! there (`just record-gitlab-fixtures`), for hod-forge's tests.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use base64::Engine;
use hod_api::{Delivery, DeliveryList, DeliveryStatus, Run, RunResult, RunStatus};
use hod_server::testing::{GitLabServer, GitRepo, TEST_TOKEN, TestOptions, TestServer};
use reqwest::Method;
use serde_json::json;

use crate::forgejo::Runner;

const SECRET: &str = "gitlab-e2e-webhook-secret-0123456789";
/// The fixture name of a merge request update without new code.
const NO_CODE: &str = "merge-request-updated-no-code";

/// A signing token: `whsec_` and 32 bytes, base64.
fn signing_token() -> String {
    let key: Vec<u8> = (0u8..32).collect();
    format!(
        "whsec_{}",
        base64::engine::general_purpose::STANDARD.encode(key)
    )
}

const PIPELINE: &str = r#"
version: 0
on:
  push:
    branches: [trunk, "feature/*"]
    tags: ["v*"]
  pull_request: {}
jobs:
  build:
    image: alpine:3.22
    steps:
      - run: echo "built $HOD_SHA for $HOD_EVENT"
  check:
    needs: [build]
    image: alpine:3.22
    steps:
      - run: test ! -e FAIL
"#;

struct E2e {
    s: TestServer,
    gitlab: GitLabServer,
    /// `owner/app`.
    project: String,
    /// The ID of its webhook to the test server.
    hook: i64,
    repo: GitRepo,
    clone_url: String,
    http: reqwest::Client,
    /// Deliveries seen so far, to find the next one.
    seen: usize,
    /// Recorded fixtures: name and delivery ID.
    recorded: Vec<(String, String)>,
    _runners: Vec<Runner>,
}

/// A test server with a GitLab project `app` whose webhook reaches it, and
/// a runner, for one end-to-end test. Tests run in parallel, each with its
/// own GitLab users, project and runner `name`.
async fn e2e(name: &str) -> Option<E2e> {
    let gitlab = GitLabServer::start().await?;
    let s = TestServer::start_opts(TestOptions {
        git_protocols: "http".into(),
        gitlab: Some((
            gitlab.url.clone(),
            gitlab.token.clone(),
            SECRET.into(),
            signing_token(),
        )),
        runner: TestServer::e2e_settings(),
        ..Default::default()
    })
    .await?;
    let clone_url = gitlab.create_project("app").await;
    let project = format!("{}/app", gitlab.owner);
    let hook = gitlab
        .add_webhook(
            &project,
            &format!("{}/api/v1/orgs/acme/webhooks/gitlab", s.url),
            SECRET,
            &signing_token(),
        )
        .await;
    // Pushes to the default branch, and merge requests (KIL-198).
    let runners = vec![
        Runner::start(&s, name),
        Runner::start_unprotected(&s, &format!("{name}-unprotected")),
    ];
    let repo = GitRepo::new(name, &[(".hod/pipeline.yaml", PIPELINE)]);
    Some(E2e {
        s,
        gitlab,
        project,
        hook,
        repo,
        clone_url,
        http: hod_tls::client(),
        seen: 0,
        recorded: Vec::new(),
        _runners: runners,
    })
}

impl E2e {
    async fn deliveries(&self) -> Vec<Delivery> {
        let list: DeliveryList = self
            .http
            .get(format!(
                "{}/api/v1/orgs/acme/webhooks/deliveries?limit=500",
                self.s.url
            ))
            .bearer_auth(TEST_TOKEN)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        list.deliveries
    }

    /// Waits for the next delivery GitLab sends, then for Hod to process
    /// it; records it as `name`.
    async fn next(&mut self, name: &str) -> Delivery {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let list = self.deliveries().await;
            if list.len() > self.seen {
                // Newest first: the one after the last seen.
                let d = &list[list.len() - self.seen - 1];
                if d.status != DeliveryStatus::Pending {
                    self.seen += 1;
                    // GitLab also sends merge request updates without new
                    // code when it rechecks one (mergeability, after a
                    // close), when it likes: ignored, as they should be,
                    // and skipped here. One is recorded.
                    if d.reason.starts_with("an update without new commits") {
                        if !self.recorded.iter().any(|(n, _)| n == NO_CODE) {
                            self.recorded.push((NO_CODE.into(), d.id.clone()));
                        }
                        continue;
                    }
                    self.recorded.push((name.into(), d.id.clone()));
                    return d.clone();
                }
            }
            assert!(
                Instant::now() < deadline,
                "no processed delivery for {name}: {list:#?}"
            );
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    /// Waits for GitLab to send a merge request webhook with `action`.
    /// GitLab sends webhooks from its background job queue, which can lag
    /// far behind under load: wait for GitLab first, so that [`E2e::next`]'s
    /// deadline only covers Hod, and a failure says which side was slow.
    async fn gitlab_sent(&self, action: &str) {
        let deadline = Instant::now() + Duration::from_secs(5 * 60);
        loop {
            let events = self.gitlab.hook_events(&self.project, self.hook).await;
            if events.iter().any(|e| {
                e["trigger"] == "merge_request_hooks"
                    && e["request_data"]["object_attributes"]["action"] == action
            }) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "GitLab never sent the merge request {action} webhook; it sent: {:#?}",
                events
                    .iter()
                    .map(|e| (
                        &e["trigger"],
                        &e["request_data"]["object_attributes"]["action"],
                        &e["response_status"]
                    ))
                    .collect::<Vec<_>>()
            );
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }

    async fn next_unrecorded(&mut self) -> Delivery {
        let d = self.next("").await;
        self.recorded.pop();
        d
    }

    async fn ended(&self, name: &str) -> Run {
        let (project, number) = name.split_once('#').unwrap();
        let deadline = Instant::now() + Duration::from_secs(180);
        loop {
            let r: Run = self
                .http
                .get(format!(
                    "{}/api/v1/orgs/acme/projects/{project}/runs/{number}",
                    self.s.url
                ))
                .bearer_auth(TEST_TOKEN)
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            if r.status == RunStatus::Ended {
                return r;
            }
            assert!(Instant::now() < deadline, "{name} didn't end: {r:#?}");
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
    }

    /// Waits until GitLab shows these states for these names on `sha`.
    async fn statuses(&self, sha: &str, want: &[(&str, &str)]) {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let got = self.gitlab.statuses(&self.project, sha).await;
            let state = |name: &str| {
                got.iter()
                    .find(|(n, _, _)| n == name)
                    .map(|(_, s, _)| s.as_str())
            };
            if want.iter().all(|(n, s)| state(n) == Some(*s)) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "statuses of {sha}: want {want:?}, have {got:#?}"
            );
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
    }

    fn push(&self, refspec: &str) {
        self.gitlab
            .push(&self.repo, &self.clone_url, &self.gitlab.token, refspec);
    }

    /// Checks that every delivery was expected, then writes the recorded
    /// payloads when `HOD_RECORD_FIXTURES` names a directory: `<name>.json`
    /// (the raw body) and `<name>.event`.
    async fn finish(&self) {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let all = self.deliveries().await;
        let unexpected: Vec<_> = all[..all.len() - self.seen]
            .iter()
            .filter(|d| !d.reason.starts_with("an update without new commits"))
            .collect();
        assert!(
            unexpected.is_empty(),
            "unexpected deliveries: {unexpected:#?}"
        );
        let Ok(dir) = std::env::var("HOD_RECORD_FIXTURES") else {
            return;
        };
        let dir = PathBuf::from(dir);
        std::fs::create_dir_all(&dir).unwrap();
        let app = &self.s.app;
        for (name, id) in &self.recorded {
            let (event, body) = app
                .store
                .delivery_body(app.org, id.parse().unwrap())
                .await
                .unwrap()
                .unwrap();
            let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
            let pretty = serde_json::to_string_pretty(&value).unwrap();
            std::fs::write(dir.join(format!("{name}.json")), pretty + "\n").unwrap();
            std::fs::write(dir.join(format!("{name}.event")), format!("{event}\n")).unwrap();
        }
    }
}

/// Opens a merge request in `project` (an ID or encoded path) as `token`.
/// GitLab records a pushed branch in the background, after it sends the
/// push's webhook, so until it has, the request fails with "source_branch
/// does not exist": asks again until it doesn't.
async fn open_merge_request(
    gitlab: &GitLabServer,
    token: &str,
    project: &str,
    body: serde_json::Value,
) {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let path = format!("/projects/{project}/merge_requests");
        match gitlab
            .try_api_as(token, Method::POST, &path, Some(body.clone()))
            .await
        {
            Ok(_) => return,
            Err(e) if e.contains("does not exist") && Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
            Err(e) => panic!("{e}"),
        }
    }
}

/// A GitLab project moved to another path between two pushes keeps its Hod
/// project: the server finds it by GitLab's project ID (ADR-0023).
#[tokio::test(flavor = "multi_thread")]
async fn a_moved_project_keeps_its_hod_project() {
    let Some(mut e) = e2e("gitlab-e2e-rename").await else {
        return;
    };
    e.push("HEAD:refs/heads/trunk");
    let d = e.next_unrecorded().await;
    assert_eq!(d.run.as_deref(), Some("app#1"), "{d:?}");
    e.ended("app#1").await;

    let id = e.project.replace('/', "%2F");
    let moved = e
        .gitlab
        .api(
            Method::PUT,
            &format!("/projects/{id}"),
            Some(json!({"path": "api", "name": "api"})),
        )
        .await;
    e.project = moved["path_with_namespace"].as_str().unwrap().to_string();
    e.clone_url = moved["http_url_to_repo"].as_str().unwrap().to_string();
    let sha = e.repo.commit(&[("src/after-move.txt", "x\n")]);
    e.push("HEAD:refs/heads/trunk");
    let d = e.next_unrecorded().await;
    assert_eq!(d.run.as_deref(), Some("app#2"), "{d:?}");
    e.ended("app#2").await;
    e.statuses(&sha, &[("hod (push)", "success")]).await;
    // By the project's name: GitLab's project, looked up by its ID.
    let r = e
        .http
        .post(format!("{}/api/v1/orgs/acme/runs", e.s.url))
        .bearer_auth(TEST_TOKEN)
        .json(&json!({"project": "app", "ref": "trunk"}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 201);
    let run: Run = r.json().await.unwrap();
    assert_eq!((run.number, run.sha.as_str()), (3, sha.as_str()));
    e.ended("app#3").await;
    e.finish().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn gitlab_pushes_run_and_report_statuses() {
    let Some(mut e) = e2e("gitlab-e2e-push").await else {
        return;
    };

    // 1. The first push of the default branch: a run, a status per job.
    let first = e.repo.git(&["rev-parse", "HEAD"]);
    e.push("HEAD:refs/heads/trunk");
    let d = e.next("push-new-default-branch").await;
    assert_eq!(
        (d.status, d.event.as_str()),
        (DeliveryStatus::Done, "push"),
        "{d:?}"
    );
    let run = e.ended(d.run.as_deref().unwrap()).await;
    assert_eq!(
        (run.trigger.as_str(), run.result),
        ("push", Some(RunResult::Success))
    );
    e.statuses(
        &first,
        &[
            ("hod (push)", "success"),
            ("hod/build (push)", "success"),
            ("hod/check (push)", "success"),
        ],
    )
    .await;

    // 2. A push of two commits to trunk.
    e.repo.commit_with("first change", &[("src/z.txt", "z\n")]);
    let second = e.repo.commit_with("second change", &[("src/a.txt", "a\n")]);
    e.push("HEAD:refs/heads/trunk");
    let d = e.next("push").await;
    let run = e.ended(d.run.as_deref().unwrap()).await;
    assert_eq!(run.sha, second);
    e.statuses(
        &second,
        &[
            ("hod/build (push)", "success"),
            ("hod/check (push)", "success"),
        ],
    )
    .await;

    // 3. A branch the pipeline doesn't run for.
    e.push("HEAD:refs/heads/docs");
    let d = e.next("push-branch-not-in-on").await;
    assert_eq!(d.status, DeliveryStatus::Ignored, "{d:?}");
    assert!(d.reason.contains("on.push.branches"), "{}", d.reason);

    // 4. A new feature branch whose check fails: GitLab's `failed`, and the
    //    job it needs still succeeded.
    e.repo.git(&["checkout", "--quiet", "-b", "feature/fail"]);
    let failing = e.repo.commit(&[("FAIL", "x\n")]);
    e.push("HEAD:refs/heads/feature/fail");
    let d = e.next("push-new-branch").await;
    let run = e.ended(d.run.as_deref().unwrap()).await;
    assert_eq!(run.result, Some(RunResult::Failure));
    e.statuses(
        &failing,
        &[
            ("hod/build (push)", "success"),
            ("hod/check (push)", "failed"),
        ],
    )
    .await;

    // 5. An annotated tag: a Tag Push Hook, and a run for the commit it
    //    points to.
    e.repo
        .git(&["tag", "-a", "-m", "release 1.0.0", "v1.0.0", &second]);
    e.push("refs/tags/v1.0.0:refs/tags/v1.0.0");
    let d = e.next("tag-push-annotated").await;
    assert_eq!(
        (d.status, d.event.as_str()),
        (DeliveryStatus::Done, "tag_push"),
        "{d:?}"
    );
    let run = e.ended(d.run.as_deref().unwrap()).await;
    assert_eq!(
        (run.trigger.as_str(), run.sha.as_str()),
        ("tag", second.as_str())
    );

    // 6. Deleting a branch: GitLab sends a push whose `after` is all zeros.
    e.push(":refs/heads/docs");
    let d = e.next("push-branch-deleted").await;
    assert_eq!(d.status, DeliveryStatus::Ignored, "{d:?}");
    assert!(d.reason.contains("was deleted"), "{}", d.reason);

    e.finish().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn gitlab_merge_requests_run_and_report_statuses() {
    let Some(mut e) = e2e("gitlab-e2e-mr").await else {
        return;
    };
    let id = e.project.replace('/', "%2F");
    // The default branch, without the run its push starts: the push test
    // checks those.
    e.push("HEAD:refs/heads/trunk");
    e.next_unrecorded().await;

    // 1. A merge request from a branch, then a new commit on it.
    e.repo.git(&["checkout", "--quiet", "-b", "change"]);
    let mr_head = e.repo.commit(&[("src/b.txt", "b\n")]);
    e.push("HEAD:refs/heads/change");
    let d = e.next("push-branch-for-mr").await;
    assert_eq!(d.status, DeliveryStatus::Ignored, "{d:?}");
    let token = e.gitlab.token.clone();
    open_merge_request(
        &e.gitlab,
        &token,
        &id,
        json!({"source_branch": "change", "target_branch": "trunk", "title": "A change"}),
    )
    .await;
    let d = e.next("merge-request-opened").await;
    assert_eq!(
        (d.status, d.event.as_str()),
        (DeliveryStatus::Done, "merge_request"),
        "{d:?}"
    );
    let run = e.ended(d.run.as_deref().unwrap()).await;
    assert_eq!(
        (run.trigger.as_str(), run.git_ref.as_str(), run.sha.as_str()),
        (
            "pull_request",
            "refs/merge-requests/1/head",
            mr_head.as_str()
        )
    );
    e.statuses(&mr_head, &[("hod/check (pull_request)", "success")])
        .await;
    let mr_next = e.repo.commit(&[("src/c.txt", "c\n")]);
    e.push("HEAD:refs/heads/change");
    // The branch push and the merge request's update (with `oldrev`) both
    // arrive, in either order: one is ignored (no on: for the branch), the
    // other runs.
    let a = e.next("merge-request-updated-1").await;
    let b = e.next("merge-request-updated-2").await;
    let (update, push) = if a.event == "merge_request" {
        (a, b)
    } else {
        (b, a)
    };
    assert_eq!(push.status, DeliveryStatus::Ignored, "{push:?}");
    assert_eq!(update.status, DeliveryStatus::Done, "{update:?}");
    let run = e.ended(update.run.as_deref().unwrap()).await;
    assert_eq!(run.sha, mr_next);
    let n = e.recorded.len();
    let (update_name, push_name) = if e.recorded[n - 2].1 == update.id {
        (n - 2, n - 1)
    } else {
        (n - 1, n - 2)
    };
    e.recorded[update_name].0 = "merge-request-updated".into();
    e.recorded[push_name].0 = "push-branch-with-mr".into();

    // 2. A merge request from a fork: not run. Forking is done in the
    //    background, so the fork is pushed to once its import is done.
    let (_, other) = e.gitlab.create_user("other").await;
    let fork = e
        .gitlab
        .api_as(
            &other,
            Method::POST,
            &format!("/projects/{id}/fork"),
            Some(json!({})),
        )
        .await;
    let fork_id = fork["id"].as_i64().unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let p = e
            .gitlab
            .api_as(&other, Method::GET, &format!("/projects/{fork_id}"), None)
            .await;
        if p["import_status"] == "finished" {
            break;
        }
        assert!(Instant::now() < deadline, "the fork never finished: {p}");
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    // The branch is made inside GitLab: a git push to a fresh fork was
    // sometimes refused with `bad pack` under load.
    e.gitlab
        .api_as(
            &other,
            Method::POST,
            &format!("/projects/{fork_id}/repository/commits"),
            Some(json!({
                "branch": "from-fork",
                "start_branch": "trunk",
                "commit_message": "From a fork",
                "actions": [{"action": "create", "file_path": "from-fork.txt", "content": "fork\n"}],
            })),
        )
        .await;
    let target = e
        .gitlab
        .api(Method::GET, &format!("/projects/{id}"), None)
        .await;
    open_merge_request(
        &e.gitlab,
        &other,
        &fork_id.to_string(),
        json!({
            "source_branch": "from-fork",
            "target_branch": "trunk",
            "target_project_id": target["id"],
            "title": "From a fork",
        }),
    )
    .await;
    let d = e.next("merge-request-from-fork").await;
    assert_eq!(d.status, DeliveryStatus::Ignored, "{d:?}");
    assert!(d.reason.contains("forks"), "{}", d.reason);

    // 3. Closing a merge request.
    e.gitlab
        .api(
            Method::PUT,
            &format!("/projects/{id}/merge_requests/1"),
            Some(json!({"state_event": "close"})),
        )
        .await;
    e.gitlab_sent("close").await;
    let d = e.next("merge-request-closed").await;
    assert_eq!(d.status, DeliveryStatus::Ignored, "{d:?}");

    e.finish().await;
}
