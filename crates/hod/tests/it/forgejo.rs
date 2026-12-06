//! End to end with a real Forgejo (design/testing.md, section 3): a
//! push to a repository on it sends a webhook to a Hod server, a runner runs
//! the pipeline, and the commit shows a status per job. Also pull requests,
//! tags, branches the pipeline doesn't run for, failing jobs and fork pull
//! requests. Skipped when Docker or Postgres isn't available, unless
//! `HOD_REQUIRE_DOCKER` / `HOD_REQUIRE_DB` is set.
//!
//! A private repository is cloned through the server's git proxy, with the
//! job's token, and never with a forge credential (ADR-0014).
//!
//! With `HOD_RECORD_FIXTURES=<dir>`, the payloads Forgejo sent are written
//! there (`just record-forgejo-fixtures`), for hod-forge's tests.

use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use hod_api::{Delivery, DeliveryList, DeliveryStatus, Run, RunResult, RunStatus};
use hod_server::testing::{
    ForgejoServer, GitRepo, TEST_RUNNER_TOKEN, TEST_RUNNER_TOKEN_UNPROTECTED, TEST_TOKEN,
    TestOptions, TestServer,
};
use reqwest::Method;
use serde_json::json;

const SECRET: &str = "forgejo-e2e-webhook-secret-0123456789";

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

/// A `hod runner` process, killed when dropped.
pub(crate) struct Runner(Child, PathBuf);

impl Runner {
    /// Starts a protected runner `name`, with work and state directories of
    /// its own: tests run in parallel.
    pub(crate) fn start(s: &TestServer, name: &str) -> Runner {
        Runner::start_token(s, name, TEST_RUNNER_TOKEN)
    }

    /// Starts an unprotected runner `name`: it takes pull requests' jobs
    /// (KIL-198).
    pub(crate) fn start_unprotected(s: &TestServer, name: &str) -> Runner {
        Runner::start_token(s, name, TEST_RUNNER_TOKEN_UNPROTECTED)
    }

    fn start_token(s: &TestServer, name: &str, token: &str) -> Runner {
        let work = crate::tmp(&format!("runner-{name}"));
        let _ = std::fs::remove_dir_all(&work);
        // Not under the work dir: jobs leave root-owned files there, which
        // can keep it from being removed.
        let state = crate::tmp(&format!("runner-{name}-state"));
        let _ = std::fs::remove_dir_all(&state);
        let mut c = crate::hod_cmd();
        c.args(["runner", "start", "--server", &s.url, "--name", name])
            .arg("--work-dir")
            .arg(&work)
            .arg("--state-dir")
            .arg(&state)
            .args(["--git-protocols", "http,https", "--slots", "2"])
            // Job containers on the host's network, like the test Forgejo:
            // a step that pushes reaches the server at 127.0.0.1. On a
            // bridge network that is the container itself (as in Hod's
            // own pipeline, under its job's Docker daemon).
            .args(["--network", "host"])
            .env("HOD_RUNNER_TOKEN", token)
            .stdout(Stdio::null())
            .stderr(Stdio::inherit());
        if let Some(ca) = &s.ca_cert {
            c.arg("--ca-cert").arg(ca);
        }
        Runner(c.spawn().unwrap(), work)
    }
}

impl Drop for Runner {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
        let _ = std::fs::remove_dir_all(&self.1);
    }
}

struct E2e {
    s: TestServer,
    forgejo: ForgejoServer,
    repo: GitRepo,
    clone_url: String,
    http: reqwest::Client,
    /// Deliveries seen so far, to find the next one.
    seen: usize,
    /// Recorded fixtures: name and delivery ID.
    recorded: Vec<(String, String)>,
    _runners: Vec<Runner>,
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

    /// Waits for the next delivery, as [`E2e::next`], without recording it.
    async fn next_unrecorded(&mut self) -> Delivery {
        let d = self.next("").await;
        self.recorded.pop();
        d
    }

    /// Checks that every delivery was expected, then writes the recorded
    /// payloads when `HOD_RECORD_FIXTURES` names a directory.
    async fn finish(&self) {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let all = self.deliveries().await;
        assert_eq!(all.len(), self.seen, "unexpected deliveries: {all:#?}");
        if let Ok(dir) = std::env::var("HOD_RECORD_FIXTURES") {
            self.record(&dir).await;
        }
    }

    /// Waits for the next delivery Forgejo sends, then for Hod to process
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

    async fn run(&self, name: &str) -> Run {
        let (project, number) = name.split_once('#').unwrap();
        self.http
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
            .unwrap()
    }

    async fn ended(&self, name: &str) -> Run {
        let deadline = Instant::now() + Duration::from_secs(180);
        loop {
            let r = self.run(name).await;
            if r.status == RunStatus::Ended {
                return r;
            }
            assert!(Instant::now() < deadline, "{name} didn't end: {r:#?}");
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
    }

    /// Waits until Forgejo shows these states for these contexts on `sha`.
    async fn statuses(&self, sha: &str, want: &[(&str, &str)]) {
        let repo = format!("{}/app", self.forgejo.owner);
        self.statuses_of(&repo, sha, want).await
    }

    /// Waits until Forgejo shows these states on `sha` of `repo`.
    async fn statuses_of(&self, repo: &str, sha: &str, want: &[(&str, &str)]) {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let got = self.forgejo.statuses(repo, sha).await;
            let state = |ctx: &str| {
                got.iter()
                    .find(|(c, _, _)| c == ctx)
                    .map(|(_, s, _)| s.as_str())
            };
            if want.iter().all(|(ctx, s)| state(ctx) == Some(*s)) {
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
        self.forgejo
            .push(&self.repo, &self.clone_url, &self.forgejo.token, refspec);
    }

    /// Writes the recorded payloads to `dir`: `<name>.json` (the raw body)
    /// and `<name>.event`.
    async fn record(&self, dir: &str) {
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
        eprintln!(
            "recorded {} payloads in {}",
            self.recorded.len(),
            dir.display()
        );
    }
}

/// A test server with a Forgejo repository `app` whose webhook reaches it,
/// and a runner, for one end-to-end test. Tests run in parallel, each with
/// its own Forgejo users, repository and runner `name`.
async fn e2e(name: &str) -> Option<E2e> {
    let forgejo = ForgejoServer::start().await?;
    let s = TestServer::start_opts(TestOptions {
        git_protocols: "http".into(),
        forgejo: Some((forgejo.url.clone(), forgejo.token.clone(), SECRET.into())),
        runner: TestServer::e2e_settings(),
        ..Default::default()
    })
    .await?;
    let clone_url = forgejo.create_repo("app").await;
    let app = format!("{}/app", forgejo.owner);
    forgejo
        .add_webhook(
            &app,
            &format!("{}/api/v1/orgs/acme/webhooks/forgejo", s.url),
            SECRET,
        )
        .await;
    // Pushes to the default branch, and pull requests (KIL-198).
    let runners = vec![
        Runner::start(&s, name),
        Runner::start_unprotected(&s, &format!("{name}-unprotected")),
    ];
    let repo = GitRepo::new(name, &[(".hod/pipeline.yaml", PIPELINE)]);
    Some(E2e {
        s,
        forgejo,
        repo,
        clone_url,
        http: hod_tls::client(),
        seen: 0,
        recorded: Vec::new(),
        _runners: runners,
    })
}

/// A push's webhook names the repository by its `clone_url`, which ends in
/// `.git`; a manual trigger by the URL without it. Both are one project.
#[tokio::test(flavor = "multi_thread")]
async fn a_webhook_and_a_manual_trigger_share_the_repositorys_project() {
    let Some(mut e) = e2e("forgejo-e2e-one-project").await else {
        return;
    };
    assert!(e.clone_url.ends_with(".git"), "{}", e.clone_url);
    e.push("HEAD:refs/heads/trunk");
    let d = e.next_unrecorded().await;
    assert_eq!(d.run.as_deref(), Some("app#1"), "{d:?}");
    e.ended("app#1").await;

    let sha = e.repo.git(&["rev-parse", "HEAD"]);
    let url = e.clone_url.strip_suffix(".git").unwrap();
    let r = e
        .http
        .post(format!("{}/api/v1/orgs/acme/runs", e.s.url))
        .bearer_auth(TEST_TOKEN)
        .json(&json!({"repo_url": url, "sha": sha, "ref": "trunk"}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 201);
    let run: Run = r.json().await.unwrap();
    assert_eq!((run.project.as_str(), run.number), ("app", 2));
    e.ended("app#2").await;
    e.finish().await;
}

/// Renamed on Forgejo between two pushes, a repository keeps its project:
/// the server finds it by the repository's ID, its next push is its run #2,
/// and statuses go to the new name (ADR-0023).
#[tokio::test(flavor = "multi_thread")]
async fn a_renamed_repository_keeps_its_project() {
    let Some(mut e) = e2e("forgejo-e2e-rename").await else {
        return;
    };
    e.push("HEAD:refs/heads/trunk");
    let d = e.next_unrecorded().await;
    assert_eq!(d.run.as_deref(), Some("app#1"), "{d:?}");
    e.ended("app#1").await;

    let owner = e.forgejo.owner.clone();
    let renamed = e
        .forgejo
        .api(
            Method::PATCH,
            &format!("/repos/{owner}/app"),
            Some(json!({"name": "api"})),
        )
        .await;
    e.clone_url = renamed["clone_url"].as_str().unwrap().to_string();
    let sha = e.repo.commit(&[("src/after-rename.txt", "x\n")]);
    e.push("HEAD:refs/heads/trunk");
    let d = e.next_unrecorded().await;
    assert_eq!(d.run.as_deref(), Some("app#2"), "{d:?}");
    e.ended("app#2").await;
    e.statuses_of(&format!("{owner}/api"), &sha, &[("hod (push)", "success")])
        .await;
    // A manual run by the project's name reaches the renamed repository.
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
async fn forgejo_pushes_run_and_report_statuses() {
    let Some(mut e) = e2e("forgejo-e2e-push").await else {
        return;
    };
    // 1. The first push of the default branch: a run, statuses per job.
    let first = e.repo.git(&["rev-parse", "HEAD"]);
    e.push("HEAD:refs/heads/trunk");
    let d = e.next("push-new-default-branch").await;
    assert_eq!(d.status, DeliveryStatus::Done, "{d:?}");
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

    // 4. A new feature branch whose check fails: failure, and the job it
    //    needs still succeeded.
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
            ("hod/check (push)", "failure"),
        ],
    )
    .await;

    // 4. An annotated tag: a run for the commit it points to.
    e.repo
        .git(&["tag", "-a", "-m", "release 1.0.0", "v1.0.0", &second]);
    e.push("refs/tags/v1.0.0:refs/tags/v1.0.0");
    let d = e.next("push-annotated-tag").await;
    assert_eq!(d.status, DeliveryStatus::Done, "{d:?}");
    let run = e.ended(d.run.as_deref().unwrap()).await;
    assert_eq!(
        (run.trigger.as_str(), run.sha.as_str()),
        ("tag", second.as_str())
    );

    // 5. Deleting a branch sends a `delete` event, which the webhook isn't
    //    for: nothing arrives (checked at the end).
    e.push(":refs/heads/docs");

    e.finish().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn forgejo_pull_requests_run_and_report_statuses() {
    let Some(mut e) = e2e("forgejo-e2e-pr").await else {
        return;
    };
    let app = format!("{}/app", e.forgejo.owner);
    // The base branch, without the run its push starts: the push test
    // checks those.
    e.push("HEAD:refs/heads/trunk");
    e.next_unrecorded().await;

    // 1. A pull request from a branch, then a new commit on it.
    e.repo.git(&["checkout", "--quiet", "-b", "change"]);
    let pr_head = e.repo.commit(&[("src/b.txt", "b\n")]);
    e.push("HEAD:refs/heads/change");
    let d = e.next("push-branch-for-pr").await;
    assert_eq!(d.status, DeliveryStatus::Ignored, "{d:?}");
    e.forgejo
        .api(
            Method::POST,
            &format!("/repos/{app}/pulls"),
            Some(json!({"head": "change", "base": "trunk", "title": "A change"})),
        )
        .await;
    let d = e.next("pull-request-opened").await;
    assert_eq!(d.status, DeliveryStatus::Done, "{d:?}");
    let run = e.ended(d.run.as_deref().unwrap()).await;
    assert_eq!(
        (run.trigger.as_str(), run.git_ref.as_str(), run.sha.as_str()),
        ("pull_request", "refs/pull/1/head", pr_head.as_str())
    );
    e.statuses(&pr_head, &[("hod/check (pull_request)", "success")])
        .await;
    let pr_next = e.repo.commit(&[("src/c.txt", "c\n")]);
    e.push("HEAD:refs/heads/change");
    // The branch push and the pull request's update both arrive, in either
    // order: one is ignored (no on: for the branch), the other runs.
    let a = e.next("pull-request-synchronized-1").await;
    let b = e.next("pull-request-synchronized-2").await;
    let (sync, push) = if a.event == "pull_request" {
        (a, b)
    } else {
        (b, a)
    };
    assert_eq!(push.status, DeliveryStatus::Ignored, "{push:?}");
    assert_eq!(sync.status, DeliveryStatus::Done, "{sync:?}");
    let run = e.ended(sync.run.as_deref().unwrap()).await;
    assert_eq!(run.sha, pr_next);
    let n = e.recorded.len();
    let (sync_name, push_name) = if e.recorded[n - 2].1 == sync.id {
        (n - 2, n - 1)
    } else {
        (n - 1, n - 2)
    };
    e.recorded[sync_name].0 = "pull-request-synchronized".into();
    e.recorded[push_name].0 = "push-branch-with-pr".into();

    // 2. A pull request from a fork: not run.
    let (other_login, other) = e.forgejo.create_user("other", false);
    e.forgejo
        .api_as(
            &other,
            Method::POST,
            &format!("/repos/{app}/forks"),
            Some(json!({})),
        )
        .await;
    let fork_url = format!("{}/{other_login}/app.git", e.forgejo.url);
    e.forgejo
        .push(&e.repo, &fork_url, &other, "HEAD:refs/heads/from-fork");
    e.forgejo
        .api_as(
            &other,
            Method::POST,
            &format!("/repos/{app}/pulls"),
            Some(json!({"head": format!("{other_login}:from-fork"), "base": "trunk", "title": "From a fork"})),
        )
        .await;
    let d = e.next("pull-request-from-fork").await;
    assert_eq!(d.status, DeliveryStatus::Ignored, "{d:?}");
    assert!(d.reason.contains("forks"), "{}", d.reason);

    // 3. Closing a pull request.
    e.forgejo
        .api(
            Method::PATCH,
            &format!("/repos/{app}/pulls/1"),
            Some(json!({"state": "closed"})),
        )
        .await;
    let d = e.next("pull-request-closed").await;
    assert_eq!(d.status, DeliveryStatus::Ignored, "{d:?}");

    e.finish().await;
}

/// Checks the checkout came through and left no token behind, then
/// pushes a tag back with a grant, and fails to push without one or
/// outside it. `.git` is read-only in jobs, so the tag is made by the push.
const PRIVATE_PIPELINE: &str = r#"
version: 0
on:
  push:
    branches: [trunk]
    tags: ["v*"]
jobs:
  build:
    image: alpine/git:2.49.1
    env:
      GIT_TERMINAL_PROMPT: "0"
    steps:
      - name: checked out, no token left
        run: test -f README && ! grep -rqE 'hod_job_|hod_push_' .git
      - name: push a tag
        run: git push origin HEAD:refs/tags/v1.0.0
        push: ["refs/tags/v*"]
      - name: no grant, no push
        run: "! git push origin HEAD:refs/heads/sneaky"
      - name: only the granted refs
        run: "! git push origin HEAD:refs/heads/other"
        push: ["refs/tags/v*"]
"#;

/// Whether `git ls-remote url` works, with `header` as an extra HTTP header,
/// trusting `ca` for https.
fn ls_remote(url: &str, header: Option<&str>, ca: Option<&std::path::Path>) -> bool {
    let mut c = Command::new("git");
    if let Some(h) = header {
        c.args(["-c", &format!("http.extraHeader={h}")]);
    }
    if let Some(ca) = ca {
        c.env("GIT_SSL_CAINFO", ca);
    }
    c.args(["ls-remote", url])
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ASKPASS", "/bin/false")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap()
        .success()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_private_repository_is_cloned_through_the_server() {
    let Some(forgejo) = ForgejoServer::start().await else {
        return;
    };
    // Over TLS, with a throwaway CA the runner is told about.
    let Some(s) = TestServer::start_opts(TestOptions {
        git_protocols: "http".into(),
        forgejo: Some((forgejo.url.clone(), forgejo.token.clone(), SECRET.into())),
        runner: TestServer::e2e_settings(),
        tls: true,
        ..Default::default()
    })
    .await
    else {
        return;
    };
    let ca = s.ca_cert.clone().unwrap();
    let clone_url = forgejo.create_private_repo("secret").await;
    let secret = format!("{}/secret", forgejo.owner);
    forgejo
        .add_webhook(
            &secret,
            &format!("{}/api/v1/orgs/acme/webhooks/forgejo", s.url),
            SECRET,
        )
        .await;
    let runner = Runner::start(&s, "forgejo-private");
    let repo = GitRepo::new(
        "forgejo-private",
        &[(".hod/pipeline.yaml", PRIVATE_PIPELINE), ("README", "hi\n")],
    );
    let tls = hod_tls::client_config(Some(ca.as_ref())).unwrap();
    let http = hod_tls::http(Some(tls)).unwrap().build().unwrap();
    let mut e = E2e {
        s,
        forgejo,
        repo,
        clone_url: clone_url.clone(),
        http,
        seen: 0,
        recorded: Vec::new(),
        _runners: vec![runner],
    };
    assert!(e.s.url.starts_with("https://"), "{}", e.s.url);
    e.push("HEAD:refs/heads/trunk");
    // It is private: nobody reads it without credentials.
    assert!(!ls_remote(&clone_url, None, None));

    // The server read the pipeline with its forge token; the runner cloned
    // through the proxy, over TLS, with the job's token.
    let d = e.next("push").await;
    assert_eq!(d.status, DeliveryStatus::Done, "{d:?}");
    let run = e.ended(d.run.as_deref().unwrap()).await;
    if run.result != Some(RunResult::Success) {
        let log = e
            .http
            .get(format!(
                "{}/api/v1/orgs/acme/projects/{}/runs/{}/jobs/build/log",
                e.s.url, run.project, run.number
            ))
            .bearer_auth(TEST_TOKEN)
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        panic!("the run failed: {run:#?}\n{log}");
    }

    // The commit got its status.
    let head = e.repo.git(&["rev-parse", "HEAD"]);
    e.statuses_of(&secret, &head, &[("hod/build (push)", "success")])
        .await;

    // The tag is on the forge; the refused pushes left nothing.
    let tags = e
        .forgejo
        .api(Method::GET, &format!("/repos/{secret}/tags"), None)
        .await;
    let names: Vec<&str> = tags
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["v1.0.0"]);
    let branches = e
        .forgejo
        .api(Method::GET, &format!("/repos/{secret}/branches"), None)
        .await;
    assert_eq!(branches.as_array().unwrap().len(), 1, "{branches}");
    // The tag's webhook started no run: Hod pushed it.
    let d = e.next("push-by-hod").await;
    assert_eq!(d.status, DeliveryStatus::Ignored, "{d:?}");
    assert!(d.reason.contains("pushed by Hod"), "{}", d.reason);

    // The proxy serves nobody without a valid token of a running job.
    let proxy = format!("{}/git/{}", e.s.url, run.jobs[0].id);
    let bogus = format!("Authorization: Bearer hod_job_{}", "0".repeat(64));
    let forge = format!("Authorization: token {}", e.forgejo.token);
    for header in [None, Some(bogus.as_str()), Some(forge.as_str())] {
        assert!(!ls_remote(&proxy, header, Some(&ca)), "{header:?}");
    }
}
