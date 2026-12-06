//! Forge webhooks through the server: deliveries stored and processed into
//! runs, `on:` filtering, changed files from git, and commit statuses. The
//! forge is a [`TestForge`]: Forgejo's or GitHub's parsing and signatures
//! over local repositories. The real Forgejo is in the hod crate's
//! `forgejo` tests.

use std::sync::Arc;
use std::time::{Duration, Instant};

use buffa::Message;
use hod_api::{Delivery, DeliveryList, DeliveryStatus, Run};
use hod_forge::{Forge, StatusError, StatusState};
use hod_pipeline::ir;
use hod_server::testing::{
    GitRepo, TEST_TOKEN, TestForge, TestOptions, TestServer, deliver, deliver_github,
};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::runners::Runner;

const PIPELINE: &str = r#"
version: 0
on:
  push:
    branches: [trunk, "feature/*"]
    tags: ["v*"]
  pull_request: {}
jobs:
  build:
    steps: [{run: make}]
  test:
    needs: [build]
    steps: [{run: make test}]
"#;

const ZERO: &str = "0000000000000000000000000000000000000000";

struct Fixture {
    s: TestServer,
    forge: Arc<TestForge>,
    repo: GitRepo,
    http: reqwest::Client,
}

impl Fixture {
    async fn new() -> Option<Fixture> {
        Fixture::with_files(&[(".hod/pipeline.yaml", PIPELINE)]).await
    }

    async fn with_files(files: &[(&str, &str)]) -> Option<Fixture> {
        Fixture::on(TestForge::new(), files).await
    }

    /// A fixture whose forge is GitHub.
    async fn github() -> Option<Fixture> {
        Fixture::on(TestForge::github(), &[(".hod/pipeline.yaml", PIPELINE)]).await
    }

    async fn on(forge: Arc<TestForge>, files: &[(&str, &str)]) -> Option<Fixture> {
        let s = TestServer::start_opts(TestOptions {
            forge: Some(forge.clone()),
            ..Default::default()
        })
        .await?;
        let repo = forge.repo("hod", "app", files);
        Some(Fixture {
            s,
            forge,
            repo,
            http: hod_tls::client(),
        })
    }

    fn repository(&self) -> Value {
        json!({
            "id": 1,
            "full_name": "hod/app",
            "default_branch": "trunk",
            "clone_url": self.forge.clone_url("hod", "app"),
        })
    }

    fn push(&self, branch: &str, before: &str, after: &str) -> Value {
        json!({
            "ref": format!("refs/heads/{branch}"),
            "before": before,
            "after": after,
            "commits": [{"id": after, "message": "a commit\n"}],
            "repository": self.repository(),
            "pusher": {"login": "itay"},
        })
    }

    async fn send(&self, event: &str, payload: &Value) -> (u16, Delivery) {
        self.send_as(event, &Uuid::now_v7().to_string(), payload)
            .await
    }

    /// Delivers with this delivery ID, signed as the fixture's forge signs.
    async fn send_as(&self, event: &str, delivery: &str, payload: &Value) -> (u16, Delivery) {
        let r = if self.forge.kind() == "github" {
            deliver_github(&self.s, event, delivery, payload).await
        } else {
            deliver(&self.s, event, delivery, payload).await
        };
        let code = r.status().as_u16();
        (code, r.json().await.unwrap())
    }

    /// Cancels run `number` of app and waits until it has ended.
    async fn cancel(&self, number: i64) {
        let r = self
            .http
            .post(format!(
                "{}/api/v1/orgs/acme/projects/app/runs/{number}/cancel",
                self.s.url
            ))
            .bearer_auth(TEST_TOKEN)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let deadline = Instant::now() + Duration::from_secs(20);
        while self.get_run(&format!("app#{number}")).await.status != hod_api::RunStatus::Ended {
            assert!(Instant::now() < deadline, "run {number} didn't end");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    async fn deliveries(&self) -> Vec<Delivery> {
        let r: DeliveryList = self
            .http
            .get(format!(
                "{}/api/v1/orgs/acme/webhooks/deliveries",
                self.s.url
            ))
            .bearer_auth(TEST_TOKEN)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        r.deliveries
    }

    /// The delivery with this ID, as listed.
    async fn delivery(&self, id: &str) -> Delivery {
        self.deliveries()
            .await
            .into_iter()
            .find(|d| d.id == id)
            .expect("the delivery is listed")
    }

    /// Waits until the delivery isn't pending.
    async fn processed(&self, id: &str) -> Delivery {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let d = self
                .deliveries()
                .await
                .into_iter()
                .find(|d| d.id == id)
                .expect("the delivery is listed");
            if d.status != DeliveryStatus::Pending {
                return d;
            }
            assert!(Instant::now() < deadline, "still pending: {d:?}");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// Delivers and waits for the result.
    async fn run_for(&self, event: &str, payload: &Value) -> Delivery {
        let (code, d) = self.send(event, payload).await;
        assert_eq!(code, 202, "{d:?}");
        self.processed(&d.id).await
    }

    async fn get_run(&self, name: &str) -> Run {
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

    /// The stored event of a run.
    async fn event(&self, run: &Run) -> ir::Event {
        let app = &self.s.app;
        let mut tx = app.store.begin(app.org).await.unwrap();
        let locked = tx.lock_run(run.id.parse().unwrap()).await.unwrap().unwrap();
        ir::Event::decode_from_slice(&locked.event).unwrap()
    }

    /// Waits until the latest status posted for `context` says `description`.
    async fn described(&self, sha: &str, context: &str, description: &str) {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let posted = self.forge.posted();
            let latest = posted
                .iter()
                .rev()
                .find(|(_, s, st)| s == sha && st.context == context);
            if latest.is_some_and(|(_, _, st)| st.description == description) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "{context} on {sha}: want {description:?}, posted {posted:#?}"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// Waits until the forge has been sent a status for each of
    /// `contexts` with these states, the latest one per context counting.
    async fn statuses(&self, sha: &str, want: &[(&str, StatusState)]) {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let posted = self.forge.posted();
            let latest = |ctx: &str| {
                posted
                    .iter()
                    .rev()
                    .find(|(_, s, st)| s == sha && st.context == ctx)
                    .map(|(_, _, st)| st.clone())
            };
            if want
                .iter()
                .all(|(ctx, state)| latest(ctx).is_some_and(|s| s.state == *state))
            {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "statuses for {sha}: want {want:?}, posted {posted:#?}"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

#[tokio::test]
async fn a_push_starts_a_run_once_and_reports_statuses() {
    let Some(f) = Fixture::new().await else {
        return;
    };
    let first = f.repo.git(&["rev-parse", "HEAD"]);
    let second = f.repo.commit(&[("src/lib.rs", "fn main() {}\n")]);
    let payload = f.push("trunk", &first, &second);
    let delivery = Uuid::now_v7().to_string();

    let r = deliver(&f.s, "push", &delivery, &payload).await;
    assert_eq!(r.status(), 202);
    let d: Delivery = r.json().await.unwrap();
    assert_eq!(
        (d.event.as_str(), d.git_ref.as_str(), d.sha.as_str()),
        ("push", "refs/heads/trunk", second.as_str())
    );
    let d = f.processed(&d.id).await;
    assert_eq!(d.status, DeliveryStatus::Done, "{d:?}");
    let name = d.run.clone().unwrap();
    assert_eq!(name, "app#1");

    // A redelivery is the same delivery: no second run.
    let r = deliver(&f.s, "push", &delivery, &payload).await;
    assert_eq!(r.status(), 200);
    let again: Delivery = r.json().await.unwrap();
    assert_eq!((again.id, again.run), (d.id, Some(name.clone())));
    assert_eq!(f.deliveries().await.len(), 1);

    let run = f.get_run(&name).await;
    assert_eq!(run.trigger, "push");
    assert_eq!(run.sha, second);
    let ev = f.event(&run).await;
    assert_eq!(ev.changed_files, ["src/lib.rs"]);
    assert_eq!(ev.before_sha, first);
    assert_eq!(ev.repository.forge, "forgejo");
    assert_eq!(ev.actor.login, "itay");
    assert!(ev.is_default_branch);
    assert!(!ev.semver.is_set());

    // Every job gets a pending status, with a link to it, and so does the
    // run as a whole.
    f.statuses(
        &second,
        &[
            ("hod (push)", StatusState::Pending),
            ("hod/build (push)", StatusState::Pending),
            ("hod/test (push)", StatusState::Pending),
        ],
    )
    .await;
    let run_status = f
        .forge
        .posted()
        .into_iter()
        .rev()
        .find(|(_, _, s)| s.context == "hod (push)")
        .unwrap()
        .2;
    assert_eq!(run_status.description, "queued");
    assert_eq!(
        run_status.target_url,
        format!(
            "{}/api/v1/orgs/acme/projects/app/runs/1",
            f.s.app.public_url
        )
    );
    let posted = f.forge.posted();
    let (repo, _, build) = posted
        .iter()
        .rev()
        .find(|(_, _, s)| s.context == "hod/build (push)")
        .unwrap();
    assert_eq!(repo, "hod/app");
    assert_eq!(build.description, "queued");
    assert_eq!(
        build.target_url,
        format!(
            "{}/api/v1/orgs/acme/projects/app/runs/1/jobs/build",
            f.s.app.public_url
        )
    );
    let test = posted
        .iter()
        .rev()
        .find(|(_, _, s)| s.context == "hod/test (push)")
        .unwrap();
    assert_eq!(test.2.description, "waiting for build");

    // A runner takes build: starting, then running once it reports in.
    let runner = Runner::register(&f.s, &["linux"]).await;
    let a = runner.take().await;
    assert_eq!(crate::runners::job_name(&a), "build");
    f.described(&second, "hod/build (push)", "starting").await;
    runner.push(&a, vec![]).await.unwrap();
    f.described(&second, "hod/build (push)", "running").await;

    // Cancelling ends both jobs: the statuses follow.
    let r = f
        .http
        .post(format!(
            "{}/api/v1/orgs/acme/projects/app/runs/1/cancel",
            f.s.url
        ))
        .bearer_auth(TEST_TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    f.statuses(
        &second,
        &[
            // Forgejo shows `failure` (hod-forge's forgejo_status test).
            ("hod/build (push)", StatusState::Cancelled),
            ("hod/test (push)", StatusState::Cancelled),
            ("hod (push)", StatusState::Cancelled),
        ],
    )
    .await;
}

#[tokio::test]
async fn bad_webhooks_are_refused() {
    let Some(f) = Fixture::new().await else {
        return;
    };
    let sha = f.repo.git(&["rev-parse", "HEAD"]);
    let body = serde_json::to_vec(&f.push("trunk", ZERO, &sha)).unwrap();
    let url = format!("{}/api/v1/orgs/acme/webhooks/forgejo", f.s.url);
    let post = |sig: &str, delivery: Option<&str>| {
        let mut r = f
            .http
            .post(&url)
            .header("x-forgejo-event", "push")
            .header("x-forgejo-signature", sig)
            .body(body.clone());
        if let Some(d) = delivery {
            r = r.header("x-forgejo-delivery", d);
        }
        r.send()
    };
    let good = hod_forge::forgejo_signature(hod_server::testing::TEST_WEBHOOK_SECRET, &body);
    let bad = hod_forge::forgejo_signature("not the secret, not the secret!!", &body);
    assert_eq!(post(&bad, Some("d1")).await.unwrap().status(), 401);
    assert_eq!(post("", Some("d1")).await.unwrap().status(), 401);
    assert_eq!(post(&good, None).await.unwrap().status(), 400);
    assert_eq!(post(&good, Some("d1")).await.unwrap().status(), 202);

    // A repository on another forge.
    let mut other = f.push("trunk", ZERO, &sha);
    other["repository"]["clone_url"] = "https://github.com/acme/app.git".into();
    let r = deliver(&f.s, "push", "d2", &other).await;
    assert_eq!(r.status(), 400);

    // Another org: 404 when signed, and 401 when not, so an unsigned
    // request can't tell which orgs exist.
    let to_nope = |sig: &str| {
        f.http
            .post(format!("{}/api/v1/orgs/nope/webhooks/forgejo", f.s.url))
            .header("x-forgejo-event", "push")
            .header("x-forgejo-delivery", "d3")
            .header("x-forgejo-signature", sig)
            .body(body.clone())
            .send()
    };
    assert_eq!(to_nope(&good).await.unwrap().status(), 404);
    assert_eq!(to_nope(&bad).await.unwrap().status(), 401);
}

#[tokio::test]
async fn webhooks_need_a_configured_forge() {
    let Some(s) = TestServer::start().await else {
        return;
    };
    let r = deliver(&s, "push", "d1", &json!({})).await;
    assert_eq!(r.status(), 404);
    let p: hod_api::Problem = r.json().await.unwrap();
    assert!(p.detail.contains("HOD_FORGEJO_URL"), "{}", p.detail);
}

#[tokio::test]
async fn events_that_dont_start_runs_say_why() {
    let Some(f) = Fixture::new().await else {
        return;
    };
    let sha = f.repo.git(&["rev-parse", "HEAD"]);

    // Ignored at once, without fetching anything.
    let (code, d) = f.send("issues", &json!({"action": "opened"})).await;
    assert_eq!(code, 202);
    assert_eq!(
        (d.status, d.reason.as_str()),
        (DeliveryStatus::Ignored, "issues events don't start runs")
    );
    let (_, d) = f.send("push", &f.push("old", &sha, ZERO)).await;
    assert_eq!(d.status, DeliveryStatus::Ignored);

    // Ignored after the pipeline says so.
    let d = f.run_for("push", &f.push("docs", ZERO, &sha)).await;
    assert_eq!(d.status, DeliveryStatus::Ignored, "{d:?}");
    assert!(d.reason.contains("on.push.branches"), "{}", d.reason);
    assert!(f.forge.posted().is_empty(), "no run, no status");
}

#[tokio::test]
async fn a_commit_without_a_pipeline_is_ignored() {
    let Some(f) = Fixture::with_files(&[("README", "hi")]).await else {
        return;
    };
    let sha = f.repo.git(&["rev-parse", "HEAD"]);
    let d = f.run_for("push", &f.push("trunk", ZERO, &sha)).await;
    assert_eq!(d.status, DeliveryStatus::Ignored, "{d:?}");
    assert!(d.reason.contains("no .hod/pipeline.yaml"), "{}", d.reason);
}

#[tokio::test]
async fn a_pipeline_that_doesnt_compile_fails_with_a_status() {
    let Some(f) =
        Fixture::with_files(&[(".hod/pipeline.yaml", "version: 0\njobs: {a: {}}\n")]).await
    else {
        return;
    };
    let sha = f.repo.git(&["rev-parse", "HEAD"]);
    let d = f.run_for("push", &f.push("trunk", ZERO, &sha)).await;
    assert_eq!(d.status, DeliveryStatus::Failed, "{d:?}");
    assert!(d.reason.contains("steps"), "{}", d.reason);
    f.statuses(&sha, &[("hod (push)", StatusState::Failure)])
        .await;
}

#[tokio::test]
async fn changed_files_of_new_branches_and_force_pushes() {
    let Some(f) = Fixture::new().await else {
        return;
    };
    let base = f.repo.git(&["rev-parse", "HEAD"]);
    f.repo.git(&["checkout", "--quiet", "-b", "feature/x"]);
    let feature = f.repo.commit(&[("docs/a.md", "a\n"), ("src/b.rs", "b\n")]);

    // A new branch: compared with the default branch.
    let d = f
        .run_for("push", &f.push("feature/x", ZERO, &feature))
        .await;
    let ev = f.event(&f.get_run(d.run.as_deref().unwrap()).await).await;
    assert_eq!(ev.changed_files, ["docs/a.md", "src/b.rs"]);
    assert_eq!(ev.branch, "feature/x");

    // A force push from a commit the repository doesn't have: every file.
    let gone = "1234567890123456789012345678901234567890";
    let d = f
        .run_for("push", &f.push("feature/x", gone, &feature))
        .await;
    let ev = f.event(&f.get_run(d.run.as_deref().unwrap()).await).await;
    assert_eq!(
        ev.changed_files,
        [".hod/pipeline.yaml", "docs/a.md", "src/b.rs"]
    );

    // The first push of the default branch: every file too.
    let d = f.run_for("push", &f.push("trunk", ZERO, &base)).await;
    let ev = f.event(&f.get_run(d.run.as_deref().unwrap()).await).await;
    assert_eq!(ev.changed_files, [".hod/pipeline.yaml"]);
}

#[tokio::test]
async fn pull_requests_and_tags() {
    let Some(f) = Fixture::new().await else {
        return;
    };
    let base = f.repo.git(&["rev-parse", "HEAD"]);
    f.repo.git(&["checkout", "--quiet", "-b", "thing"]);
    let head = f.repo.commit(&[("src/thing.rs", "x\n")]);
    f.repo.git(&["checkout", "--quiet", "trunk"]);
    // The base moved on after the branch: not part of the PR's changes.
    f.repo.commit(&[("unrelated.txt", "y\n")]);

    let pr = |action: &str, head_repo: i64| {
        json!({
            "action": action,
            "number": 3,
            "pull_request": {
                "number": 3,
                "title": "Thing",
                "base": {"ref": "trunk", "sha": base, "repo_id": 1},
                "head": {"ref": "thing", "sha": head, "repo_id": head_repo},
                "merge_base": base,
            },
            "repository": f.repository(),
            "sender": {"login": "itay"},
        })
    };
    let d = f.run_for("pull_request", &pr("synchronized", 1)).await;
    assert_eq!(d.status, DeliveryStatus::Done, "{d:?}");
    let run = f.get_run(d.run.as_deref().unwrap()).await;
    assert_eq!(
        (run.trigger.as_str(), run.git_ref.as_str()),
        ("pull_request", "refs/pull/3/head")
    );
    let ev = f.event(&run).await;
    assert_eq!(ev.changed_files, ["src/thing.rs"]);
    assert_eq!(ev.pull_request.base_branch, "trunk");
    f.statuses(&head, &[("hod/build (pull_request)", StatusState::Pending)])
        .await;
    // A push of the same commit is a second run, with statuses of its own.
    let d = f
        .run_for("push", &f.push("feature/thing", ZERO, &head))
        .await;
    assert_eq!(d.status, DeliveryStatus::Done, "{d:?}");
    f.statuses(
        &head,
        &[
            ("hod/build (pull_request)", StatusState::Pending),
            ("hod/build (push)", StatusState::Pending),
        ],
    )
    .await;

    let (_, d) = f.send("pull_request", &pr("opened", 2)).await;
    assert_eq!(d.status, DeliveryStatus::Ignored);
    assert!(d.reason.contains("forks"), "{}", d.reason);

    // An annotated tag: the run is for the commit it points to.
    f.repo.git(&["tag", "-a", "-m", "release", "v1.0.0", &base]);
    let tag_object = f.repo.git(&["rev-parse", "v1.0.0"]);
    assert_ne!(tag_object, base);
    let tag = json!({
        "ref": "refs/tags/v1.0.0",
        "before": ZERO,
        "after": tag_object,
        "repository": f.repository(),
    });
    let d = f.run_for("push", &tag).await;
    assert_eq!(d.status, DeliveryStatus::Done, "{d:?}");
    let run = f.get_run(d.run.as_deref().unwrap()).await;
    assert_eq!(
        (run.trigger.as_str(), run.sha.as_str()),
        ("tag", base.as_str())
    );
    let ev = f.event(&run).await;
    assert_eq!(ev.tag, "v1.0.0");
    // The derived fields are stored with the run.
    assert_eq!(ev.short_sha, base[..7]);
    assert!(!ev.is_default_branch);
    assert_eq!(
        ev.semver.as_option().map(|v| v.version.as_str()),
        Some("1.0.0")
    );
}

#[tokio::test]
async fn fetches_are_retried_then_fail() {
    let Some(f) = Fixture::new().await else {
        return;
    };
    let sha = f.repo.git(&["rev-parse", "HEAD"]);
    let mut p = f.push("trunk", ZERO, &sha);
    p["repository"]["clone_url"] = f.forge.clone_url("hod", "missing").into();
    let d = f.run_for("push", &p).await;
    assert_eq!(d.status, DeliveryStatus::Failed, "{d:?}");
    // Two retries in TestOptions: three attempts.
    assert_eq!(d.attempts, 3);
    assert!(d.reason.contains("after 3 attempts"), "{}", d.reason);
}

#[tokio::test]
async fn a_delivery_waiting_to_retry_holds_back_newer_ones() {
    // Retries an hour apart, so nothing comes due unless the test says.
    let forge = TestForge::new();
    let Some(s) = TestServer::start_opts(TestOptions {
        forge: Some(forge.clone()),
        forge_settings: hod_server::forges::ForgeSettings {
            fetch_retries: vec![Duration::from_secs(3600)],
            ..TestOptions::default().forge_settings
        },
        ..Default::default()
    })
    .await
    else {
        return;
    };
    let f = Fixture {
        repo: forge.repo("hod", "app", &[(".hod/pipeline.yaml", PIPELINE)]),
        s,
        forge,
        http: hod_tls::client(),
    };
    // Push A's clone URL is gone for now, so its fetch fails.
    let later = f
        .forge
        .repo("hod", "later", &[(".hod/pipeline.yaml", PIPELINE)]);
    let a_sha = later.git(&["rev-parse", "HEAD"]);
    let gone = later.dir.with_extension("gone");
    std::fs::rename(&later.dir, &gone).unwrap();
    let mut a = f.push("trunk", ZERO, &a_sha);
    a["repository"]["clone_url"] = f.forge.clone_url("hod", "later").into();
    let (_, a) = f.send("push", &a).await;
    let deadline = Instant::now() + Duration::from_secs(20);
    while f.delivery(&a.id).await.attempts == 0 {
        assert!(Instant::now() < deadline, "push A never tried");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // Push B waits behind A, though its fetch would work.
    let b_sha = f.repo.git(&["rev-parse", "HEAD"]);
    let (_, b) = f.send("push", &f.push("trunk", ZERO, &b_sha)).await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    let waiting = f.delivery(&b.id).await;
    assert_eq!(
        (waiting.status, waiting.attempts),
        (DeliveryStatus::Pending, 0)
    );

    // A's retry works, and A's run comes first.
    std::fs::rename(&gone, &later.dir).unwrap();
    f.s.advance(Duration::from_secs(3600));
    let a = f.processed(&a.id).await;
    let b = f.processed(&b.id).await;
    assert_eq!(
        (a.status, b.status),
        (DeliveryStatus::Done, DeliveryStatus::Done)
    );
    assert!(a.finished_at <= b.finished_at, "{a:?} {b:?}");
}

#[tokio::test]
async fn a_post_that_outlives_its_claim_is_cut_short_and_retried() {
    let Some(f) = Fixture::new().await else {
        return;
    };
    // The test claim is 5 s: a post may take 3.75 s of it.
    f.forge.delays.lock().unwrap().push(Duration::from_secs(30));
    let sha = f.repo.git(&["rev-parse", "HEAD"]);
    f.run_for("push", &f.push("trunk", ZERO, &sha)).await;
    let app = &f.s.app;
    let run = f.get_run("app#1").await;
    let mut cut_short = false;
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let rows = app
            .store
            .run_statuses(app.org, run.id.parse().unwrap())
            .await
            .unwrap();
        cut_short |= rows.iter().any(|r| r.last_error.contains("took too long"));
        if cut_short
            && rows
                .iter()
                .all(|r| r.version == r.sent_version && r.last_error.is_empty())
        {
            break;
        }
        assert!(Instant::now() < deadline, "not all sent: {rows:#?}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn statuses_are_retried_and_only_the_newest_is_sent() {
    let Some(f) = Fixture::new().await else {
        return;
    };
    f.forge.failures.lock().unwrap().extend([
        StatusError {
            retryable: true,
            message: "502 Bad Gateway".into(),
        },
        StatusError {
            retryable: true,
            message: "502 Bad Gateway".into(),
        },
    ]);
    let sha = f.repo.git(&["rev-parse", "HEAD"]);
    f.run_for("push", &f.push("trunk", ZERO, &sha)).await;
    f.statuses(
        &sha,
        &[
            ("hod/build (push)", StatusState::Pending),
            ("hod/test (push)", StatusState::Pending),
        ],
    )
    .await;
    // The forge records a post before the server marks it sent: wait for
    // the rows to catch up.
    let app = &f.s.app;
    let run = f.get_run("app#1").await;
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let rows = app
            .store
            .run_statuses(app.org, run.id.parse().unwrap())
            .await
            .unwrap();
        assert_eq!(rows.len(), 3, "the run's and its two jobs'");
        if rows
            .iter()
            .all(|r| r.version == r.sent_version && r.last_error.is_empty())
        {
            break;
        }
        assert!(Instant::now() < deadline, "not all sent: {rows:#?}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn runs_of_repositories_off_the_forge_get_no_statuses() {
    let Some(f) = Fixture::new().await else {
        return;
    };
    // A manual run of a repository that isn't on the forge.
    let other = GitRepo::new("off-forge", &[(".hod/pipeline.yaml", PIPELINE)]);
    let sha = other.git(&["rev-parse", "HEAD"]);
    f.s.create_run(json!({"repo_url": other.url(), "sha": sha}))
        .await;
    // A manual run of one that is gets them.
    let sha = f.repo.git(&["rev-parse", "HEAD"]);
    f.s.create_run(json!({"repo_url": f.forge.clone_url("hod", "app"), "sha": sha}))
        .await;
    f.statuses(&sha, &[("hod/build (manual)", StatusState::Pending)])
        .await;
    assert!(
        f.forge
            .posted()
            .iter()
            .all(|(repo, _, _)| repo == "hod/app"),
        "{:?}",
        f.forge.posted()
    );
}

const PUSHING: &str = r#"
version: 0
on:
  push: {branches: [trunk]}
  pull_request: {}
jobs:
  release:
    steps:
      - run: make
      - run: git push origin HEAD:refs/tags/v1
        push: ["refs/tags/v*"]
"#;

#[tokio::test]
async fn push_grants_go_to_pushes_never_to_pull_requests() {
    let Some(f) = Fixture::with_files(&[(".hod/pipeline.yaml", PUSHING)]).await else {
        return;
    };
    let head = f.repo.git(&["rev-parse", "HEAD"]);
    let d = f.run_for("push", &f.push("trunk", ZERO, &head)).await;
    assert_eq!(d.status, DeliveryStatus::Done, "{d:?}");
    let runner = Runner::register(&f.s, &[]).await;
    let a = runner.take().await;
    // It clones through the proxy, and only the second step may push.
    let src = a.source.as_option().unwrap();
    assert_eq!(
        src.proxy_url,
        format!("{}/git/{}", f.s.app.public_url, a.job_id)
    );
    assert_eq!(a.push_grants.len(), 1);
    assert_eq!(a.push_grants[0].step, 1);
    assert!(a.push_grants[0].token.starts_with("hod_push_"));
    // A push token is no job token.
    let as_job = crate::runners::client(&f.s, Some(&a.push_grants[0].token));
    let err = as_job
        .push_job_events(hod_runner_proto::hod::runner::v1::PushJobEventsRequest {
            job_id: a.job_id.clone(),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert_eq!(err.code, connectrpc::ErrorCode::Unauthenticated);
    runner.complete(&a, "success").await.unwrap();

    let pr = json!({
        "action": "opened",
        "number": 4,
        "pull_request": {
            "number": 4,
            "title": "Thing",
            "base": {"ref": "trunk", "sha": head, "repo_id": 1},
            "head": {"ref": "thing", "sha": head, "repo_id": 1},
            "merge_base": head,
        },
        "repository": f.repository(),
        "sender": {"login": "itay"},
    });
    let d = f.run_for("pull_request", &pr).await;
    assert_eq!(d.status, DeliveryStatus::Done, "{d:?}");
    // Pull requests run on unprotected runners (KIL-198).
    let runner = Runner::register_unprotected(&f.s, &[]).await;
    let a = runner.take().await;
    assert!(a.push_grants.is_empty(), "pull requests never push");

    // A push a Hod job made through the proxy starts no run.
    let job: Uuid = a.job_id.parse().unwrap();
    let project =
        f.s.app
            .store
            .project(f.s.app.org, "app")
            .await
            .unwrap()
            .unwrap();
    let next = f.repo.commit(&[("VERSION", "1\n")]);
    f.s.app
        .store
        .record_hod_push(f.s.app.org, project.id, "refs/heads/trunk", &next, job)
        .await
        .unwrap();
    let d = f.run_for("push", &f.push("trunk", &head, &next)).await;
    assert_eq!(d.status, DeliveryStatus::Ignored, "{d:?}");
    assert!(d.reason.contains("pushed by Hod job"), "{}", d.reason);
}

// ---- GitHub -------------------------------------------------------------

#[tokio::test]
async fn runs_are_linked_to_the_user_who_signed_in_with_the_forge_account() {
    let Some(f) = Fixture::github().await else {
        return;
    };
    // Octo signed in to Hod with GitHub (user ID 4242).
    let octo =
        f.s.app
            .store
            .sign_in_user(&hod_store::SignedInIdentity {
                issuer: "https://github.com",
                subject: "4242",
                login: "octo",
                name: "Octo",
                email: None,
                config_admin: false,
            })
            .await
            .unwrap()
            .id;
    let first = f.repo.git(&["rev-parse", "HEAD"]);
    let mut push = f.push("trunk", "0000000000000000000000000000000000000000", &first);
    push["sender"] = json!({"login": "octo-renamed", "id": 4242});
    let d = f.run_for("push", &push).await;
    assert_eq!(d.status, DeliveryStatus::Done, "{d:?}");
    let run = f.get_run("app#1").await;
    assert_eq!(f.event(&run).await.actor.id, "4242");
    let org = f.s.app.org;
    let actor = |id: String| {
        let store = f.s.app.store.clone();
        async move {
            store
                .run_actor_user(org, id.parse().unwrap())
                .await
                .unwrap()
        }
    };
    assert_eq!(actor(run.id.clone()).await, Some(octo));

    // Someone who never signed in: no user.
    let second = f.repo.commit(&[("src/lib.rs", "fn main() {}\n")]);
    let mut push = f.push("trunk", &first, &second);
    push["sender"] = json!({"login": "stranger", "id": 7});
    f.run_for("push", &push).await;
    assert_eq!(actor(f.get_run("app#2").await.id).await, None);
}

#[tokio::test]
async fn github_pushes_get_check_runs_that_are_updated_in_place() {
    let Some(f) = Fixture::github().await else {
        return;
    };
    let first = f.repo.git(&["rev-parse", "HEAD"]);
    let second = f.repo.commit(&[("src/lib.rs", "fn main() {}\n")]);
    let d = f.run_for("push", &f.push("trunk", &first, &second)).await;
    assert_eq!(d.status, DeliveryStatus::Done, "{d:?}");
    assert_eq!(d.forge, "github");
    let run = f.get_run("app#1").await;
    assert_eq!(f.event(&run).await.repository.forge, "github");
    f.statuses(
        &second,
        &[
            ("hod/build (push)", StatusState::Pending),
            ("hod/test (push)", StatusState::Pending),
        ],
    )
    .await;
    let build = f
        .forge
        .posted()
        .into_iter()
        .find(|(_, _, s)| s.context == "hod/build (push)")
        .unwrap()
        .2;
    assert_eq!(build.external_id, format!("{}/build", run.id));

    // Running, then cancelled: the same check run each time.
    let runner = Runner::register(&f.s, &["linux"]).await;
    let a = runner.take().await;
    runner.push(&a, vec![]).await.unwrap();
    f.described(&second, "hod/build (push)", "running").await;
    f.cancel(1).await;
    f.statuses(&second, &[("hod/build (push)", StatusState::Cancelled)])
        .await;
    let posts = f.forge.posted();
    let ids = f.forge.ids();
    let build_ids: Vec<_> = posts
        .iter()
        .zip(&ids)
        .filter(|((_, _, s), _)| s.context == "hod/build (push)")
        .map(|(_, id)| id.clone())
        .collect();
    assert!(build_ids.len() >= 3, "{build_ids:?}");
    let first_id = build_ids[0].1.clone();
    assert_eq!(build_ids[0].0, None, "the first post creates the check run");
    assert!(
        build_ids[1..]
            .iter()
            .all(|(prev, id)| prev == &first_id && id == &first_id),
        "later posts update it: {build_ids:?}"
    );
    let ended = posts
        .iter()
        .rev()
        .find(|(_, _, s)| s.context == "hod/build (push)")
        .unwrap();
    assert!(ended.2.started_at.is_some() && ended.2.completed_at.is_some());
}

#[tokio::test]
async fn rerunning_a_github_check_run_reruns_that_job_with_new_check_runs() {
    let Some(f) = Fixture::github().await else {
        return;
    };
    let first = f.repo.git(&["rev-parse", "HEAD"]);
    let second = f.repo.commit(&[("src/lib.rs", "fn main() {}\n")]);
    f.run_for("push", &f.push("trunk", &first, &second)).await;
    let run = f.get_run("app#1").await;
    f.cancel(1).await;
    f.statuses(&second, &[("hod/test (push)", StatusState::Cancelled)])
        .await;
    let posts_before = f.forge.posted().len();

    let rerequest = |external_id: String| {
        json!({
            "action": "rerequested",
            "check_run": {"name": "build (push)", "external_id": external_id},
            "repository": f.repository(),
        })
    };
    // Another repository's run, or no run of Hod's: nothing happens.
    let d = f.run_for("check_run", &rerequest("not-hod".into())).await;
    assert_eq!(d.status, DeliveryStatus::Ignored, "{d:?}");
    let mut other = rerequest(format!("{}/build", run.id));
    other["repository"]["id"] = 99.into();
    other["repository"]["full_name"] = "someone/else".into();
    other["repository"]["clone_url"] = f.forge.clone_url("someone", "else").into();
    let d = f.run_for("check_run", &other).await;
    assert_eq!(d.status, DeliveryStatus::Ignored, "{d:?}");
    assert!(d.reason.contains("someone/else has no project"), "{d:?}");

    let d = f
        .run_for("check_run", &rerequest(format!("{}/build", run.id)))
        .await;
    assert_eq!(d.status, DeliveryStatus::Done, "{d:?}");
    assert_eq!(d.run.as_deref(), Some("app#1"));
    assert!(d.reason.contains("attempt 2"), "{d:?}");
    // build and test (which needs it) go back to pending, as attempt 2:
    // new check runs, so GitHub shows both attempts.
    f.statuses(
        &second,
        &[
            ("hod/build (push)", StatusState::Pending),
            ("hod/test (push)", StatusState::Pending),
        ],
    )
    .await;
    let ids = f.forge.ids();
    let new: Vec<_> = f.forge.posted()[posts_before..]
        .iter()
        .zip(&ids[posts_before..])
        .map(|((_, _, s), (prev, _))| (s.context.clone(), prev.clone()))
        .collect();
    for ctx in ["hod/build (push)", "hod/test (push)"] {
        let first_post = new.iter().find(|(c, _)| c == ctx).unwrap();
        assert_eq!(first_post.1, None, "{ctx}: a new check run: {new:?}");
    }

    // A rerun while the run is going does nothing.
    let d = f
        .run_for("check_run", &rerequest(format!("{}/build", run.id)))
        .await;
    assert_eq!(d.status, DeliveryStatus::Ignored, "{d:?}");
    assert!(d.reason.contains("only an ended run"), "{d:?}");
}

#[tokio::test]
async fn rerunning_a_github_check_suite_reruns_the_failed_jobs_of_the_commit() {
    let Some(f) = Fixture::github().await else {
        return;
    };
    let first = f.repo.git(&["rev-parse", "HEAD"]);
    let second = f.repo.commit(&[("src/lib.rs", "fn main() {}\n")]);
    f.run_for("push", &f.push("trunk", &first, &second)).await;
    f.cancel(1).await;
    let suite = |sha: &str| {
        json!({
            "action": "rerequested",
            "check_suite": {"head_sha": sha},
            "repository": f.repository(),
        })
    };
    let d = f.run_for("check_suite", &suite(&first)).await;
    assert_eq!(
        d.status,
        DeliveryStatus::Ignored,
        "no runs of that commit: {d:?}"
    );
    let d = f.run_for("check_suite", &suite(&second)).await;
    assert_eq!(d.status, DeliveryStatus::Done, "{d:?}");
    assert_eq!(f.get_run("app#1").await.attempt, 2);
}

#[tokio::test]
async fn github_webhooks_need_the_apps_signature_and_fork_pull_requests_dont_run() {
    let Some(f) = Fixture::github().await else {
        return;
    };
    // Signed with another secret: refused. No Forgejo is configured.
    let body = b"{}".to_vec();
    let r = f
        .http
        .post(format!("{}/api/v1/orgs/acme/webhooks/github", f.s.url))
        .header("x-github-event", "push")
        .header("x-github-delivery", "x")
        .header(
            "x-hub-signature-256",
            hod_forge::github_signature("not the secret, not the secret!!", &body),
        )
        .body(body)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 401);
    assert_eq!(deliver(&f.s, "push", "x", &json!({})).await.status(), 404);

    let head = f.repo.git(&["rev-parse", "HEAD"]);
    let pr = |head_repo: Value| {
        json!({
            "action": "opened",
            "number": 3,
            "pull_request": {
                "number": 3,
                "title": "a change",
                "base": {"ref": "trunk", "sha": head, "repo": {"id": 1}},
                "head": {"ref": "change", "sha": head, "repo": head_repo},
            },
            "repository": f.repository(),
        })
    };
    let (code, d) = f.send("pull_request", &pr(json!({"id": 2}))).await;
    assert_eq!((code, d.status), (202, DeliveryStatus::Ignored), "{d:?}");
    assert!(d.reason.contains("forks"), "{d:?}");
    let d = f.run_for("pull_request", &pr(json!({"id": 1}))).await;
    assert_eq!(d.status, DeliveryStatus::Done, "{d:?}");
    f.statuses(&head, &[("hod/build (pull_request)", StatusState::Pending)])
        .await;
}

#[tokio::test]
async fn a_repeated_delivery_that_failed_is_processed_again() {
    let Some(f) = Fixture::on(
        TestForge::github(),
        &[(
            ".hod/pipeline.yaml",
            "version: 0\njobs: {build: {steps: [{run: [}]}}\n",
        )],
    )
    .await
    else {
        return;
    };
    let first = f.repo.git(&["rev-parse", "HEAD"]);
    let second = f.repo.commit(&[("src/lib.rs", "fn main() {}\n")]);
    let payload = f.push("trunk", &first, &second);
    let id = Uuid::now_v7().to_string();
    let (code, d) = f.send_as("push", &id, &payload).await;
    assert_eq!(code, 202);
    let d = f.processed(&d.id).await;
    assert_eq!(d.status, DeliveryStatus::Failed, "{d:?}");
    f.statuses(&second, &[("hod (push)", StatusState::Failure)])
        .await;

    // GitHub's "Redeliver" repeats the ID: processed again.
    let (code, again) = f.send_as("push", &id, &payload).await;
    assert_eq!(code, 202, "{again:?}");
    assert_eq!(again.id, d.id);
    let again = f.processed(&d.id).await;
    assert_eq!(
        again.status,
        DeliveryStatus::Failed,
        "still broken: {again:?}"
    );
    assert_eq!(f.deliveries().await.len(), 1);
}

#[tokio::test]
async fn a_forge_that_doesnt_answer_holds_up_only_its_own_statuses() {
    let forgejo = TestForge::new();
    forgejo
        .unreachable
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let github = TestForge::github();
    let Some(s) = TestServer::start_opts(TestOptions {
        forge: Some(github.clone()),
        more_forges: vec![forgejo.clone()],
        ..Default::default()
    })
    .await
    else {
        return;
    };
    let repo = github.repo("hod", "app", &[(".hod/pipeline.yaml", PIPELINE)]);
    let f = Fixture {
        s,
        forge: github,
        repo,
        http: hod_tls::client(),
    };
    let first = f.repo.git(&["rev-parse", "HEAD"]);
    let second = f.repo.commit(&[("src/lib.rs", "fn main() {}\n")]);
    let d = f.run_for("push", &f.push("trunk", &first, &second)).await;
    assert_eq!(d.status, DeliveryStatus::Done, "{d:?}");
    f.statuses(&second, &[("hod/build (push)", StatusState::Pending)])
        .await;
    assert!(forgejo.posted().is_empty());
}

#[tokio::test]
async fn a_status_links_to_its_own_org() {
    let Some(f) = Fixture::new().await else {
        return;
    };
    // A status of an org other than the one the server started with.
    let store = &f.s.app.store;
    let globex = store.ensure_org("globex").await.unwrap();
    let (d, _) = store
        .insert_delivery(
            globex,
            hod_store::NewDelivery {
                forge: "forgejo".into(),
                delivery_id: "g1".into(),
                event: "push".into(),
                git_ref: String::new(),
                sha: String::new(),
                body: Vec::new(),
                status: DeliveryStatus::Ignored,
                reason: "a test".into(),
            },
        )
        .await
        .unwrap();
    store
        .set_delivery_status(
            globex,
            d.id,
            &hod_store::NewStatus {
                context: "hod (push)".into(),
                forge: "forgejo".into(),
                forge_repo: "globex/app".into(),
                sha: "b".repeat(40),
                state: StatusState::Failure,
                description: "the pipeline doesn't compile".into(),
                target_url: "projects/app/runs/1".into(),
                job: String::new(),
                attempt: 1,
                started_at: None,
                completed_at: None,
            },
        )
        .await
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    let posted = loop {
        if let Some((_, _, s)) = f
            .forge
            .posted()
            .into_iter()
            .find(|(repo, _, _)| repo == "globex/app")
        {
            break s;
        }
        assert!(Instant::now() < deadline, "globex's status wasn't posted");
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert_eq!(
        posted.target_url,
        format!(
            "{}/api/v1/orgs/globex/projects/app/runs/1",
            f.s.app.public_url
        )
    );
}

#[tokio::test]
async fn hod_s_own_check_run_events_are_not_stored() {
    let Some(f) = Fixture::github().await else {
        return;
    };
    for (event, key) in [("check_run", "check_run"), ("check_suite", "check_suite")] {
        let payload = json!({
            "action": "completed",
            key: {"name": "build (push)", "external_id": "", "head_sha": "a".repeat(40)},
            "repository": f.repository(),
        });
        let r = deliver_github(&f.s, event, &Uuid::now_v7().to_string(), &payload).await;
        assert_eq!(r.status(), 204, "{event}");
    }
    assert!(f.deliveries().await.is_empty());
    // A rerequest is still stored, though it names no job of Hod's.
    let rerequest = json!({
        "action": "rerequested",
        "check_run": {"name": "lint", "external_id": "not-hod"},
        "repository": f.repository(),
    });
    let d = f.run_for("check_run", &rerequest).await;
    assert_eq!(d.status, DeliveryStatus::Ignored, "{d:?}");
    assert_eq!(f.deliveries().await.len(), 1);
}

/// `payload`, with the repository as the forge names it now.
fn named(f: &Fixture, mut payload: Value, owner: &str, name: &str) -> Value {
    payload["repository"] = json!({
        "id": f.forge.repo_id(owner, name),
        "full_name": format!("{owner}/{name}"),
        "default_branch": "trunk",
        "clone_url": f.forge.clone_url(owner, name),
    });
    payload
}

/// A manual run of `url`, by the API: its status code and body.
async fn trigger_url(f: &Fixture, url: &str) -> (u16, Value) {
    let r = f
        .http
        .post(format!("{}/api/v1/orgs/acme/runs", f.s.url))
        .bearer_auth(TEST_TOKEN)
        .json(&json!({"repo_url": url, "ref": "trunk"}))
        .send()
        .await
        .unwrap();
    (r.status().as_u16(), r.json().await.unwrap())
}

/// A repository renamed between two pushes stays one project: the second
/// push is its run #2, and its statuses go to the new name (ADR-0023).
#[tokio::test]
async fn a_renamed_repository_keeps_its_project() {
    let Some(f) = Fixture::new().await else {
        return;
    };
    let first = f.repo.git(&["rev-parse", "HEAD"]);
    let d = f.run_for("push", &f.push("trunk", ZERO, &first)).await;
    assert_eq!(d.run.as_deref(), Some("app#1"), "{d:?}");

    f.forge.rename("hod", "app", "hod", "api");
    let repo = GitRepo {
        dir: f
            .forge
            .clone_url("hod", "api")
            .strip_prefix("file://")
            .unwrap()
            .into(),
    };
    let second = repo.commit(&[("src/lib.rs", "fn main() {}\n")]);
    let push = named(&f, f.push("trunk", &first, &second), "hod", "api");
    let d = f.run_for("push", &push).await;
    assert_eq!(d.run.as_deref(), Some("app#2"), "{d:?}");
    let deadline = Instant::now() + Duration::from_secs(20);
    while !f
        .forge
        .posted()
        .iter()
        .any(|(r, sha, _)| sha == &second && r == "hod/api")
    {
        assert!(
            Instant::now() < deadline,
            "no status for hod/api: {:#?}",
            f.forge.posted()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    // A manual run by the new name's URL, without `.git`, is the same
    // project's too; so is one by the old name's, which the forge
    // redirects until another repository takes the name.
    for url in [
        f.forge.clone_url("hod", "api").trim_end_matches(".git"),
        &f.forge.clone_url("hod", "app"),
    ] {
        let (code, run) = trigger_url(&f, url).await;
        assert_eq!(code, 201, "{url}: {run}");
        assert_eq!(run["project"], "app", "{url}");
    }
    // By the project's name: its repository, wherever it is now.
    let by_project = |body: Value| {
        f.http
            .post(format!("{}/api/v1/orgs/acme/runs", f.s.url))
            .bearer_auth(TEST_TOKEN)
            .json(&body)
            .send()
    };
    let r = by_project(json!({"project": "app", "ref": "trunk"}))
        .await
        .unwrap();
    assert_eq!(r.status(), 201);
    let run: Value = r.json().await.unwrap();
    assert_eq!(run["sha"], second.as_str());
    let both = json!({"project": "app", "repo_url": f.forge.clone_url("hod", "api")});
    assert_eq!(by_project(both).await.unwrap().status(), 400);
    assert_eq!(by_project(json!({})).await.unwrap().status(), 400);
}

/// A new repository under a deleted one's name is another project: it gets
/// none of the old project's runs, and the name finds it from then on.
#[tokio::test]
async fn a_reclaimed_name_is_another_project() {
    let Some(f) = Fixture::new().await else {
        return;
    };
    let first = f.repo.git(&["rev-parse", "HEAD"]);
    let d = f.run_for("push", &f.push("trunk", ZERO, &first)).await;
    assert_eq!(d.run.as_deref(), Some("app#1"), "{d:?}");

    f.forge.delete("hod", "app");
    let again = f
        .forge
        .repo("hod", "app", &[(".hod/pipeline.yaml", PIPELINE)]);
    assert_ne!(f.forge.repo_id("hod", "app"), 1);
    let sha = again.git(&["rev-parse", "HEAD"]);
    let push = named(&f, f.push("trunk", ZERO, &sha), "hod", "app");
    let d = f.run_for("push", &push).await;
    assert_eq!(d.run.as_deref(), Some("app-2#1"), "{d:?}");
    let listed: Value = f
        .http
        .get(format!("{}/api/v1/orgs/acme/projects", f.s.url))
        .query(&[("repo", f.forge.clone_url("hod", "app"))])
        .bearer_auth(TEST_TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(listed["projects"][0]["name"], "app-2", "{listed}");
}

/// A project made before its forge knew it takes the forge's ID from the
/// first event: the webhook's run is its run #2, not a new project's.
#[tokio::test]
async fn a_webhook_adopts_a_project_made_by_url() {
    let Some(f) = Fixture::new().await else {
        return;
    };
    let sha = f.repo.git(&["rev-parse", "HEAD"]);
    f.s.app
        .store
        .ensure_project(
            f.s.app.org,
            hod_store::RepoIdentity::Url(&f.forge.clone_url("hod", "app")),
            "app",
            "trunk",
        )
        .await
        .unwrap();
    let d = f.run_for("push", &f.push("trunk", ZERO, &sha)).await;
    assert_eq!(d.run.as_deref(), Some("app#1"), "{d:?}");
    let p =
        f.s.app
            .store
            .project(f.s.app.org, "app")
            .await
            .unwrap()
            .unwrap();
    assert_eq!(p.forge_repo_id, Some(1));
}

/// A URL on the forge names a repository the forge must know: one it
/// doesn't is refused, and makes no project.
#[tokio::test]
async fn a_manual_run_of_a_repository_the_forge_doesnt_have_is_refused() {
    let Some(f) = Fixture::new().await else {
        return;
    };
    let (code, body) = trigger_url(&f, &f.forge.clone_url("hod", "nothing")).await;
    assert_eq!(code, 400, "{body}");
    assert!(
        body["detail"]
            .as_str()
            .unwrap_or_default()
            .contains("hod/nothing"),
        "{body}"
    );
    let listed: Value = f
        .http
        .get(format!("{}/api/v1/orgs/acme/projects", f.s.url))
        .bearer_auth(TEST_TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(listed["projects"], json!([]), "{listed}");
}

/// A project from before its forge knew it, whose repository was renamed
/// since: running the project finds the repository by its old name (the
/// forge redirects it), and the project adopts its ID, though its URL key
/// is the old name's (ADR-0023).
#[tokio::test]
async fn running_a_project_adopts_its_renamed_repository() {
    let Some(f) = Fixture::new().await else {
        return;
    };
    f.s.app
        .store
        .ensure_project(
            f.s.app.org,
            hod_store::RepoIdentity::Url(&f.forge.clone_url("hod", "app")),
            "app",
            "trunk",
        )
        .await
        .unwrap();
    f.forge.rename("hod", "app", "hod", "api");
    let r = f
        .http
        .post(format!("{}/api/v1/orgs/acme/runs", f.s.url))
        .bearer_auth(TEST_TOKEN)
        .json(&json!({"project": "app", "ref": "trunk"}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 201);
    let run: Value = r.json().await.unwrap();
    assert_eq!(run["project"], "app", "{run}");
    let p =
        f.s.app
            .store
            .project(f.s.app.org, "app")
            .await
            .unwrap()
            .unwrap();
    assert_eq!(
        (p.forge_repo_id, p.forge_repo.as_deref()),
        (Some(1), Some("hod/api"))
    );
}
