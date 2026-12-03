//! Releasing stored secrets to jobs at assignment (design/secrets.md,
//! section 5), with the fake runner from `runners`: values go once per job,
//! the project's secret before the org's, rules and forks refuse them with
//! `secret`, steps that won't run need nothing, and every release is
//! recorded per step and attempt. No Docker needed; skipped when no Postgres
//! is available. Host jobs that have secrets run alone on their runner
//! (phase S5).

use buffa::MessageField;
use hod_api::{JobResult, ReasonCode};
use hod_forge::DiffBase;
use hod_pipeline::ir;
use hod_runner_proto::hod::runner::v1 as rp;
use hod_server::secrets::SecretContext;
use hod_server::testing::{GitRepo, TestServer};
use hod_server::trigger::{self, Source, Started};
use hod_store::secrets::{PutOutcome, PutSecret, Release};
use uuid::Uuid;

use crate::runners::{Runner, job_name};

/// The repository's default branch (GitRepo's).
pub(crate) const MAIN: &str = "refs/heads/trunk";

const NPM: &str = "npm_project-value-0123456789";

pub(crate) struct Fixture {
    pub(crate) s: TestServer,
    repo: GitRepo,
    pub(crate) project: Uuid,
}

impl Fixture {
    pub(crate) async fn new(name: &str, pipeline: &str) -> Option<Fixture> {
        let s = TestServer::start().await?;
        let repo = GitRepo::new(name, &[(".hod/pipeline.yaml", pipeline)]);
        let project = s
            .app
            .store
            .ensure_project(s.app.org, &repo.url(), "app", "trunk")
            .await
            .unwrap()
            .0
            .id;
        Some(Fixture { s, repo, project })
    }

    /// Stores `value` as `name`, for the project or org-wide, with `rule`.
    async fn set(&self, project: bool, name: &str, value: &str, rule: &str) {
        let org = self.s.app.org;
        let project_id = project.then_some(self.project);
        let ctx = SecretContext {
            org,
            project: project_id,
            name,
            version: 1,
        };
        let keys = self.s.app.secrets.as_ref().unwrap();
        let sealed = keys.seal(ctx, value.as_bytes()).await.unwrap();
        let put = PutSecret {
            project_id,
            name: name.into(),
            expected: None,
            sealed,
            rule: Some(rule.into()),
            components: None,
            pins: None,
            by: "admin".into(),
        };
        let out = self.s.app.store.put_secret(org, put).await.unwrap();
        assert_eq!(out, PutOutcome::Created);
    }

    /// Starts a run for an event of `kind` on `git_ref` at HEAD.
    pub(crate) async fn start(
        &self,
        kind: &str,
        git_ref: &str,
        pr: Option<ir::PullRequest>,
    ) -> Uuid {
        let sha = self.repo.git(&["rev-parse", "HEAD"]);
        let event = ir::Event {
            r#type: kind.into(),
            sha,
            r#ref: git_ref.into(),
            branch: git_ref.strip_prefix("refs/heads/").unwrap_or("").into(),
            pull_request: pr.map(MessageField::some).unwrap_or_default(),
            ..Default::default()
        };
        let src = Source {
            repo_url: self.repo.url(),
            event,
            diff: DiffBase::None,
            peel_tag: false,
            origin: trigger::Origin::Api,
            unless_sha: None,
            default_group: None,
            new_project_only: false,
            actor_user: None,
        };
        match trigger::start(&self.s.app, self.s.app.org, src)
            .await
            .unwrap()
        {
            Started::Run(run) => run,
            other => panic!("no run: {other:?}"),
        }
    }

    /// The job named `name` of `run`: its result, code and reason.
    async fn ended(
        &self,
        run: Uuid,
        name: &str,
    ) -> (Option<JobResult>, Option<ReasonCode>, String) {
        let org = self.s.app.org;
        let mut tx = self.s.app.store.begin(org).await.unwrap();
        let job = tx
            .jobs(run)
            .await
            .unwrap()
            .into_iter()
            .find(|j| j.name == name)
            .unwrap();
        tx.commit().await.unwrap();
        (job.result, job.reason_code, job.reason)
    }

    async fn releases(&self, job: &str) -> Vec<Release> {
        let id = job.parse().unwrap();
        self.s
            .app
            .store
            .secret_releases(self.s.app.org, id)
            .await
            .unwrap()
    }
}

fn values(a: &rp::JobAssignment) -> Vec<(&str, &str)> {
    a.secrets
        .iter()
        .map(|s| (s.name.as_str(), s.value.as_str()))
        .collect()
}

const PUBLISH: &str = r#"version: 0
on: [push, pull_request]
jobs:
  publish:
    secrets: [NPM_TOKEN]
    steps:
      - run: npm ci
      - run: npm publish
        secrets: [{name: SLACK_TOKEN, env: SLACK}]
      - run: never
        if: false
        secrets: [UNSET_TOKEN]
"#;

#[tokio::test]
async fn a_granted_job_gets_each_value_once_and_the_releases_are_recorded() {
    let Some(f) = Fixture::new("release-values", PUBLISH).await else {
        return;
    };
    // The project's NPM_TOKEN wins over the org's; SLACK_TOKEN is org-wide.
    f.set(false, "NPM_TOKEN", "npm_org-value-0123456789", "")
        .await;
    f.set(true, "NPM_TOKEN", NPM, "").await;
    f.set(false, "SLACK_TOKEN", "xoxb-org-value-0123456789", "")
        .await;
    f.start("manual", "", None).await;
    let r = Runner::register(&f.s, &[]).await;
    let a = r.take().await;
    assert_eq!(job_name(&a), "publish");
    // Each once, by name; UNSET_TOKEN's step won't run, so it isn't needed.
    assert_eq!(
        values(&a),
        [
            ("NPM_TOKEN", NPM),
            ("SLACK_TOKEN", "xoxb-org-value-0123456789")
        ]
    );
    let releases = f.releases(&a.job_id).await;
    let got: Vec<_> = releases
        .iter()
        .map(|r| (r.secret_name.as_str(), r.step, r.attempt, r.project_id))
        .collect();
    let p = Some(f.project);
    assert_eq!(
        got,
        [
            ("NPM_TOKEN", 0, 1, p),
            ("NPM_TOKEN", 1, 1, p),
            ("SLACK_TOKEN", 1, 1, None),
        ]
    );
}

/// A step whose `if:` reads an earlier step can't be decided before the
/// job runs: it may run, so its secret is released and the job process
/// decides. One that is false for what the server knows needs nothing.
#[tokio::test]
async fn a_step_that_reads_earlier_steps_gets_its_secrets() {
    let pipeline = r#"version: 0
on: [push]
jobs:
  publish:
    steps:
      - id: check
        run: x
        outputs: {publish: bool}
      - run: npm publish
        if: steps.check.outputs.publish
        secrets: [NPM_TOKEN]
      - run: never
        if: false && steps.check.outputs.publish
        secrets: [UNSET_TOKEN]
"#;
    let Some(f) = Fixture::new("release-steps", pipeline).await else {
        return;
    };
    f.set(true, "NPM_TOKEN", NPM, "").await;
    f.start("manual", "", None).await;
    let r = Runner::register(&f.s, &[]).await;
    let a = r.take().await;
    assert_eq!(values(&a), [("NPM_TOKEN", NPM)]);
}

#[tokio::test]
async fn a_rule_releases_a_secret_to_the_default_branch_only() {
    let Some(f) = Fixture::new("release-rule", PUBLISH).await else {
        return;
    };
    f.set(true, "NPM_TOKEN", NPM, "event.is_default_branch")
        .await;
    f.set(true, "SLACK_TOKEN", "xoxb-project-value-0123456789", "")
        .await;
    let branch = f.start("push", "refs/heads/feature", None).await;
    // Another branch's job runs on an unprotected runner (KIL-198).
    let u = Runner::register_unprotected(&f.s, &[]).await;
    // The job fails at assignment: the runner gets nothing.
    let (result, code, reason) = wait_ended(&f, &u, branch, "publish").await;
    assert_eq!(
        (result, code),
        (Some(JobResult::Failure), Some(ReasonCode::Secret))
    );
    assert!(
        reason.contains("secret NPM_TOKEN's rule `event.is_default_branch` doesn't release it")
            && reason.contains("refs/heads/feature")
            && reason.contains("step 1 (npm ci) is granted NPM_TOKEN"),
        "{reason}"
    );

    f.start("push", MAIN, None).await;
    let r = Runner::register(&f.s, &[]).await;
    let a = r.take().await;
    assert_eq!(values(&a)[0], ("NPM_TOKEN", NPM));
}

#[tokio::test]
async fn a_missing_secret_fails_the_job_naming_it() {
    let Some(f) = Fixture::new("release-missing", PUBLISH).await else {
        return;
    };
    f.set(true, "NPM_TOKEN", NPM, "").await;
    let run = f.start("manual", "", None).await;
    let r = Runner::register(&f.s, &[]).await;
    let (result, code, reason) = wait_ended(&f, &r, run, "publish").await;
    assert_eq!(
        (result, code),
        (Some(JobResult::Failure), Some(ReasonCode::Secret))
    );
    assert!(
        reason.contains("secret SLACK_TOKEN isn't set for project app or org-wide")
            && reason.contains("step 2 (npm publish) is granted SLACK_TOKEN"),
        "{reason}"
    );
}

#[tokio::test]
async fn a_forks_run_gets_no_secrets() {
    let Some(f) = Fixture::new("release-fork", PUBLISH).await else {
        return;
    };
    f.set(true, "NPM_TOKEN", NPM, "").await;
    f.set(true, "SLACK_TOKEN", "xoxb-project-value-0123456789", "")
        .await;
    let pr = ir::PullRequest {
        number: 7,
        from_fork: true,
        ..Default::default()
    };
    let run = f.start("pull_request", "refs/pull/7/head", Some(pr)).await;
    let r = Runner::register_unprotected(&f.s, &[]).await;
    let (result, code, reason) = wait_ended(&f, &r, run, "publish").await;
    assert_eq!(
        (result, code),
        (Some(JobResult::Failure), Some(ReasonCode::Secret))
    );
    assert!(
        reason.contains("runs from forks get no secrets"),
        "{reason}"
    );
    let jobs = {
        let mut tx = f.s.app.store.begin(f.s.app.org).await.unwrap();
        let jobs = tx.jobs(run).await.unwrap();
        tx.commit().await.unwrap();
        jobs
    };
    assert!(f.releases(&jobs[0].id.to_string()).await.is_empty());
}

#[tokio::test]
async fn each_attempt_and_each_matrix_instance_is_recorded() {
    let pipeline = r#"version: 0
on: [push]
jobs:
  deploy:
    matrix: {region: [eu, us]}
    retry: 1
    secrets: [NPM_TOKEN]
    steps: [{run: deploy}]
"#;
    let Some(f) = Fixture::new("release-attempts", pipeline).await else {
        return;
    };
    f.set(true, "NPM_TOKEN", NPM, "").await;
    f.start("manual", "", None).await;
    let r = Runner::register(&f.s, &[]).await;
    let first = r.take().await;
    let running = |a: &rp::JobAssignment| (a.job_id.clone(), a.lease);
    let (id, lease) = running(&first);
    let second = r.sync(&[(&id, lease)], 1).await;
    let second = crate::runners::assigned(&second).remove(0);
    assert_ne!(first.job_id, second.job_id);
    for a in [&first, &second] {
        assert_eq!(values(a), [("NPM_TOKEN", NPM)]);
    }
    // A failed attempt is retried: the next one is released again.
    r.complete(&first, "failure").await.unwrap();
    let (id, lease) = running(&second);
    let retried = r.sync(&[(&id, lease)], 1).await;
    let retried = crate::runners::assigned(&retried).remove(0);
    assert_eq!(retried.job_id, first.job_id);
    let attempts: Vec<_> = f
        .releases(&first.job_id)
        .await
        .iter()
        .map(|r| r.attempt)
        .collect();
    assert_eq!(attempts, [1, 2]);
    assert_eq!(f.releases(&second.job_id).await.len(), 1);
}

/// Syncs until `run`'s job `name` has ended, without being assigned.
pub(crate) async fn wait_ended(
    f: &Fixture,
    r: &Runner,
    run: Uuid,
    name: &str,
) -> (Option<JobResult>, Option<ReasonCode>, String) {
    for _ in 0..50 {
        let assigned = r.try_take().await;
        assert!(assigned.is_none(), "assigned {assigned:?}");
        let ended = f.ended(run, name).await;
        if ended.0.is_some() {
            return ended;
        }
    }
    panic!("{name} never ended");
}

/// `attest` has secrets and may run on the host: it runs alone. Jobs queue
/// in name order, so it comes first.
const HOST: &str = r#"version: 0
on: [push]
jobs:
  attest:
    runs-on: [macos]
    secrets: [NPM_TOKEN]
    steps: [{run: attest}]
  build:
    runs-on: [macos]
    steps: [{run: build}]
"#;

#[tokio::test]
async fn a_host_job_with_secrets_never_runs_beside_another() {
    let Some(f) = Fixture::new("alone-first", HOST).await else {
        return;
    };
    f.set(true, "NPM_TOKEN", NPM, "").await;
    f.start("push", MAIN, None).await;
    let r = Runner::register(&f.s, &["macos"]).await;
    // Two free slots, but attest goes alone.
    let got = crate::runners::assigned(&r.sync(&[], 2).await);
    assert_eq!(got.iter().map(job_name).collect::<Vec<_>>(), ["attest"]);
    let attest = &got[0];
    let held = [(attest.job_id.as_str(), attest.lease)];
    assert!(crate::runners::assigned(&r.sync(&held, 1).await).is_empty());
    r.complete(attest, "success").await.unwrap();
    let got = crate::runners::assigned(&r.sync(&[], 2).await);
    assert_eq!(got.iter().map(job_name).collect::<Vec<_>>(), ["build"]);
}

#[tokio::test]
async fn a_cancelled_job_still_holds_its_runner_until_it_ends() {
    let Some(f) = Fixture::new("alone-cancel", HOST).await else {
        return;
    };
    f.set(true, "NPM_TOKEN", NPM, "").await;
    f.start("push", MAIN, None).await;
    let r = Runner::register(&f.s, &["macos"]).await;
    let attest = crate::runners::assigned(&r.sync(&[], 1).await).remove(0);
    assert_eq!(job_name(&attest), "attest");
    // Cancelled, attest's steps run on through the grace: still alone.
    let cancel = hod_tls::client()
        .post(format!(
            "{}/api/v1/orgs/acme/projects/app/runs/1/cancel",
            f.s.url
        ))
        .bearer_auth(hod_server::testing::TEST_TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(cancel.status(), 200);
    f.start("push", MAIN, None).await;
    let held = [(attest.job_id.as_str(), attest.lease)];
    let got = crate::runners::assigned(&r.sync(&held, 1).await);
    assert!(
        got.is_empty(),
        "{:?}",
        got.iter().map(job_name).collect::<Vec<_>>()
    );
}

#[tokio::test]
async fn a_host_job_with_secrets_waits_for_the_runner_to_be_free() {
    let pipeline = r#"version: 0
on: [push]
jobs:
  build:
    runs-on: [macos]
    steps: [{run: build}]
  sign:
    runs-on: [macos]
    secrets: [NPM_TOKEN]
    steps: [{run: sign}]
  test:
    runs-on: [macos]
    steps: [{run: test}]
"#;
    let Some(f) = Fixture::new("alone-second", pipeline).await else {
        return;
    };
    f.set(true, "NPM_TOKEN", NPM, "").await;
    f.start("push", MAIN, None).await;
    let r = Runner::register(&f.s, &["macos"]).await;
    let got = crate::runners::assigned(&r.sync(&[], 2).await);
    assert_eq!(got.iter().map(job_name).collect::<Vec<_>>(), ["build"]);
    let build = &got[0];
    // sign waits for the runner to drain, and test, queued after it, waits
    // too: sign isn't passed over while work keeps coming.
    let held = [(build.job_id.as_str(), build.lease)];
    assert!(crate::runners::assigned(&r.sync(&held, 1).await).is_empty());
    // Another runner may take it meanwhile.
    let other = Runner::register(&f.s, &["macos"]).await;
    let got = crate::runners::assigned(&other.sync(&[], 2).await);
    assert_eq!(got.iter().map(job_name).collect::<Vec<_>>(), ["sign"]);
    assert_eq!(values(&got[0]), [("NPM_TOKEN", NPM)]);
}

#[tokio::test]
async fn container_jobs_with_secrets_share_a_runner() {
    let pipeline = r#"version: 0
on: [push]
jobs:
  a:
    secrets: [NPM_TOKEN]
    steps: [{run: a}]
  b:
    secrets: [NPM_TOKEN]
    steps: [{run: b}]
"#;
    let Some(f) = Fixture::new("alone-containers", pipeline).await else {
        return;
    };
    f.set(true, "NPM_TOKEN", NPM, "").await;
    f.start("push", MAIN, None).await;
    let r = Runner::register(&f.s, &[]).await;
    let got = crate::runners::assigned(&r.sync(&[], 2).await);
    assert_eq!(
        got.len(),
        2,
        "{:?}",
        got.iter().map(job_name).collect::<Vec<_>>()
    );
}

/// A failure its `allow_failure:` allows reads as a success to the jobs
/// that need it, on the runner as in the scheduler (bug sweep 2026-11-29,
/// #15): a step that runs only after a success gets its secrets.
#[tokio::test]
async fn an_allowed_failure_reads_as_success_to_the_steps_that_need_it() {
    let pipeline = r#"version: 0
on: [push]
jobs:
  lint:
    allow_failure: true
    steps: [{run: x}]
  publish:
    needs: [lint]
    steps:
      - run: npm publish
        if: jobs.lint.result == "success"
        secrets: [NPM_TOKEN]
"#;
    let Some(f) = Fixture::new("release-allowed", pipeline).await else {
        return;
    };
    f.set(true, "NPM_TOKEN", NPM, "").await;
    f.start("manual", "", None).await;
    let r = Runner::register(&f.s, &[]).await;
    let lint = r.take().await;
    assert_eq!(job_name(&lint), "lint");
    r.job(&lint)
        .complete_job(rp::CompleteJobRequest {
            job_id: lint.job_id.clone(),
            outcome: rp::JobOutcome::JOB_OUTCOME_SCRIPT.into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let publish = r.take().await;
    assert_eq!(job_name(&publish), "publish");
    assert_eq!(values(&publish), [("NPM_TOKEN", NPM)]);
}
