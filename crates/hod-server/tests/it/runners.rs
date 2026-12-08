//! `RunnerService` over HTTP, driven by the generated Connect client as a
//! fake runner (runner-protocol.md): registration, dispatch by labels, long
//! polls, leases, fencing, lost replies, the lease watcher, and job logs.
//! No Docker needed; skipped when no Postgres is available.

use std::time::{Duration, Instant};

use buffa::MessageField;
use connectrpc::client::{ClientConfig, HttpClient};
use connectrpc::{ConnectError, ErrorCode};
use hod_api::{Job, JobResult, JobStatus, ReasonCode, Run, RunResult, RunStatus};
use hod_pipeline::ir;
use hod_runner_proto::connect::hod::runner::v1::RunnerServiceClient;
use hod_runner_proto::hod::runner::v1 as rp;
use hod_server::testing::{
    GitRepo, TEST_RUNNER_TOKEN, TEST_RUNNER_TOKEN_UNPROTECTED, TEST_TOKEN, TestOptions, TestServer,
    TestStorage,
};
use serde_json::json;
use uuid::Uuid;

use crate::sse::{SseEvent, SseStream};

use rp::__buffa::oneof::{job_event, runner_action};

const PIPELINE: &str = r#"version: 0
on: [push]
jobs:
  build:
    steps:
      - name: compile
        run: make
      - run: make check
  test:
    needs: [build]
    steps: [{run: make test}]
  gpu:
    runs-on: [gpu]
    steps: [{run: train}]
"#;

type Client = RunnerServiceClient<HttpClient>;

pub(crate) fn client(s: &TestServer, credential: Option<&str>) -> Client {
    let mut config = ClientConfig::new(s.url.parse().unwrap());
    if let Some(c) = credential {
        config = config.with_default_header("authorization", format!("Bearer {c}"));
    }
    RunnerServiceClient::new(HttpClient::plaintext(), config)
}

/// A registered fake runner.
pub(crate) struct Runner {
    /// With its access token.
    pub(crate) c: Client,
    url: String,
    id: String,
    key: hod_runner_proto::identity::SigningKey,
    audience: String,
}

fn info(labels: &[&str], capabilities: &[&str]) -> rp::RunnerInfo {
    rp::RunnerInfo {
        name: "fake".into(),
        labels: labels.iter().map(|l| l.to_string()).collect(),
        capabilities: capabilities.iter().map(|c| c.to_string()).collect(),
        slots: 1,
        ..Default::default()
    }
}

fn now_secs() -> i64 {
    time::OffsetDateTime::now_utc().unix_timestamp()
}

impl Runner {
    /// A protected runner: it takes default-branch and tag jobs.
    pub(crate) async fn register(s: &TestServer, labels: &[&str]) -> Runner {
        Runner::register_with(s, labels, &["docker"]).await
    }

    /// An unprotected runner: it takes pull requests' and other branches'
    /// jobs.
    pub(crate) async fn register_unprotected(s: &TestServer, labels: &[&str]) -> Runner {
        Runner::register_token(s, TEST_RUNNER_TOKEN_UNPROTECTED, labels, &["docker"]).await
    }

    async fn register_with(s: &TestServer, labels: &[&str], capabilities: &[&str]) -> Runner {
        Runner::register_token(s, TEST_RUNNER_TOKEN, labels, capabilities).await
    }

    async fn register_token(
        s: &TestServer,
        token: &str,
        labels: &[&str],
        capabilities: &[&str],
    ) -> Runner {
        let key = hod_runner_proto::identity::generate().unwrap();
        let r = client(s, None)
            .register_runner(rp::RegisterRunnerRequest {
                registration_token: token.into(),
                public_key: key.verifying_key().to_bytes().to_vec(),
                info: MessageField::some(info(labels, capabilities)),
                ..Default::default()
            })
            .await
            .unwrap()
            .into_owned();
        Runner {
            c: client(s, Some(&r.credential.token)),
            url: s.url.clone(),
            id: r.runner_id,
            key,
            audience: r.audience,
        }
    }

    /// A client for `a`'s own RPCs, with its job token.
    pub(crate) fn job(&self, a: &rp::JobAssignment) -> Client {
        let config = ClientConfig::new(self.url.parse().unwrap())
            .with_default_header("authorization", format!("Bearer {}", a.job_token));
        RunnerServiceClient::new(HttpClient::plaintext(), config)
    }

    /// An assertion with this `jti`, signed with the runner's key.
    fn assertion(&self, jti: &str) -> String {
        hod_runner_proto::identity::sign(&self.key, &self.id, &self.audience, now_secs(), 60, jti)
    }

    /// Gets an access token with `assertion`, as `labels`.
    async fn token(
        &self,
        s: &TestServer,
        assertion: String,
        labels: &[&str],
    ) -> Result<String, ConnectError> {
        let r = client(s, None)
            .get_access_token(rp::GetAccessTokenRequest {
                assertion,
                info: MessageField::some(info(labels, &["docker"])),
                ..Default::default()
            })
            .await?
            .into_owned();
        Ok(r.credential.token.clone())
    }

    /// Syncs reporting `running` (job ID, lease) and `free` slots.
    pub(crate) async fn sync(&self, running: &[(&str, u64)], free: u32) -> rp::SyncResponse {
        self.c
            .sync(rp::SyncRequest {
                runner_id: self.id.clone(),
                free_slots: free,
                running: running
                    .iter()
                    .map(|&(j, lease)| rp::RunningJob {
                        job_id: j.to_string(),
                        lease,
                        ..Default::default()
                    })
                    .collect(),
                ..Default::default()
            })
            .await
            .unwrap()
            .into_owned()
    }

    /// Syncs once with one free slot: the job it gets, if any.
    pub(crate) async fn try_take(&self) -> Option<rp::JobAssignment> {
        let r = self.sync(&[], 1).await;
        assigned(&r).into_iter().next()
    }

    /// Syncs once with one free slot: the job it gets, which must be there.
    pub(crate) async fn take(&self) -> rp::JobAssignment {
        self.try_take().await.expect("a job")
    }

    pub(crate) async fn push(
        &self,
        a: &rp::JobAssignment,
        events: Vec<rp::JobEvent>,
    ) -> Result<rp::PushJobEventsResponse, ConnectError> {
        self.job(a)
            .push_job_events(rp::PushJobEventsRequest {
                job_id: a.job_id.clone(),
                events,
                ..Default::default()
            })
            .await
            .map(|r| r.into_owned())
    }

    /// Completes `a` with `outcome`, as `success`, `failure` (a script
    /// failure) or a reason code's name, such as `checkout`.
    pub(crate) async fn complete(
        &self,
        a: &rp::JobAssignment,
        outcome: &str,
    ) -> Result<(), ConnectError> {
        use rp::JobOutcome as O;
        let outcome = match outcome {
            "success" => O::JOB_OUTCOME_SUCCESS,
            "failure" => O::JOB_OUTCOME_SCRIPT,
            "checkout" => O::JOB_OUTCOME_CHECKOUT,
            "cancelled" => O::JOB_OUTCOME_CANCELLED,
            "timeout" => O::JOB_OUTCOME_TIMEOUT,
            "unspecified" => O::JOB_OUTCOME_UNSPECIFIED,
            other => panic!("no outcome {other:?} in the tests"),
        };
        self.job(a)
            .complete_job(rp::CompleteJobRequest {
                job_id: a.job_id.clone(),
                outcome: outcome.into(),
                reason: "it broke".into(),
                ..Default::default()
            })
            .await
            .map(drop)
    }
}

/// The assigned job's name.
pub(crate) fn job_name(a: &rp::JobAssignment) -> &str {
    a.job.name.as_str()
}

pub(crate) fn assigned(r: &rp::SyncResponse) -> Vec<rp::JobAssignment> {
    r.actions
        .iter()
        .filter_map(|a| match &a.action {
            Some(runner_action::Action::RunJob(j)) => Some((**j).clone()),
            _ => None,
        })
        .collect()
}

fn cancels(r: &rp::SyncResponse) -> Vec<String> {
    r.actions
        .iter()
        .filter_map(|a| match &a.action {
            Some(runner_action::Action::CancelJob(c)) => Some(c.job_id.clone()),
            _ => None,
        })
        .collect()
}

pub(crate) fn event(seq: u64, e: job_event::Event) -> rp::JobEvent {
    rp::JobEvent {
        seq,
        time_ms: 1,
        event: Some(e),
        ..Default::default()
    }
}

fn log(seq: u64, step: u32, offset: u64, data: &str) -> rp::JobEvent {
    event(
        seq,
        rp::LogChunk {
            stream: Some(rp::__buffa::oneof::log_chunk::Stream::Step(step)),
            offset,
            data: data.as_bytes().to_vec(),
            ..Default::default()
        }
        .into(),
    )
}

/// A server, a repository with [`PIPELINE`], and a REST client.
pub(crate) struct Fixture {
    pub(crate) s: TestServer,
    pub(crate) repo: GitRepo,
    pub(crate) http: reqwest::Client,
}

impl Fixture {
    pub(crate) async fn new(name: &str) -> Option<Fixture> {
        let s = TestServer::start().await?;
        let repo = GitRepo::new(name, &[(".hod/pipeline.yaml", PIPELINE)]);
        Some(Fixture {
            s,
            repo,
            http: hod_tls::client(),
        })
    }

    pub(crate) async fn trigger(&self) -> Run {
        let sha = self.repo.git(&["rev-parse", "HEAD"]);
        self.s
            .create_run(json!({"repo_url": self.repo.url(), "sha": sha}))
            .await
    }

    async fn run(&self, run: &Run) -> Run {
        self.get(&format!(
            "/api/v1/orgs/acme/projects/{}/runs/{}",
            run.project, run.number
        ))
        .await
        .json()
        .await
        .unwrap()
    }

    /// A job with its attempts.
    async fn job(&self, run: &Run, job: &str) -> Job {
        self.get(&format!(
            "/api/v1/orgs/acme/projects/{}/runs/{}/jobs/{job}",
            run.project, run.number
        ))
        .await
        .json()
        .await
        .unwrap()
    }

    pub(crate) async fn get(&self, path: &str) -> reqwest::Response {
        self.http
            .get(format!("{}{path}", self.s.url))
            .bearer_auth(TEST_TOKEN)
            .send()
            .await
            .unwrap()
    }

    /// A job's log from `offset`: bytes, next offset, complete.
    async fn log(&self, run: &Run, job: &str, offset: u64) -> (String, u64, bool) {
        self.log_query(run, job, &format!("offset={offset}")).await
    }

    /// One attempt of a job's log: bytes, next offset, complete.
    async fn attempt_log(&self, run: &Run, job: &str, attempt: u32) -> (String, u64, bool) {
        self.log_query(run, job, &format!("attempt={attempt}"))
            .await
    }

    async fn log_query(&self, run: &Run, job: &str, query: &str) -> (String, u64, bool) {
        let r = self
            .get(&format!(
                "/api/v1/orgs/acme/projects/{}/runs/{}/jobs/{job}/log?{query}",
                run.project, run.number
            ))
            .await;
        assert_eq!(r.status(), 200);
        let next = r.headers()["hod-log-next-offset"]
            .to_str()
            .unwrap()
            .parse()
            .unwrap();
        let complete = r.headers()["hod-log-complete"] == "true";
        (r.text().await.unwrap(), next, complete)
    }

    pub(crate) async fn cancel(&self, run: &Run) {
        let r = self
            .http
            .post(format!(
                "{}/api/v1/orgs/acme/projects/{}/runs/{}/cancel",
                self.s.url, run.project, run.number
            ))
            .bearer_auth(TEST_TOKEN)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
    }
}

fn status(run: &Run, job: &str) -> JobStatus {
    run.jobs.iter().find(|j| j.name == job).unwrap().status
}

/// A job's result, once it has ended.
fn result(run: &Run, job: &str) -> Option<(JobResult, Option<ReasonCode>)> {
    let j = run.jobs.iter().find(|j| j.name == job).unwrap();
    (j.status == JobStatus::Ended).then(|| (j.result.unwrap(), j.reason_code))
}

#[tokio::test]
async fn registration_and_credentials() {
    let Some(f) = Fixture::new("runners-register").await else {
        return;
    };
    assert_eq!(
        register_code(&f.s, "wrong").await,
        Some(ErrorCode::Unauthenticated)
    );

    let err = client(&f.s, Some("not-a-credential"))
        .sync(rp::SyncRequest::default())
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::Unauthenticated);

    let r = Runner::register(&f.s, &["linux"]).await;
    // A runner can't sync as another one.
    let err =
        r.c.sync(rp::SyncRequest {
            runner_id: uuid::Uuid::now_v7().to_string(),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidArgument);
}

/// Registers a fake runner with `token`; the error code if refused.
async fn register_code(s: &TestServer, token: &str) -> Option<ErrorCode> {
    let key = hod_runner_proto::identity::generate().unwrap();
    client(s, None)
        .register_runner(rp::RegisterRunnerRequest {
            registration_token: token.into(),
            public_key: key.verifying_key().to_bytes().to_vec(),
            info: MessageField::some(info(&[], &[])),
            ..Default::default()
        })
        .await
        .err()
        .map(|e| e.code)
}

#[tokio::test]
async fn registration_tokens_through_the_api() {
    let Some(f) = Fixture::new("runners-tokens").await else {
        return;
    };
    let create = |body: serde_json::Value| {
        f.http
            .post(format!("{}/api/v1/orgs/acme/runner-tokens", f.s.url))
            .bearer_auth(TEST_TOKEN)
            .json(&body)
            .send()
    };
    let r = create(json!({"pool": "gpu", "trust": "unprotected", "one_time": true}))
        .await
        .unwrap();
    assert_eq!(r.status(), 201);
    let once: hod_api::RunnerToken = r.json().await.unwrap();
    let once_secret = once.token.clone().unwrap();
    assert!(once_secret.starts_with("hod_reg_"), "{once_secret}");
    assert_eq!(
        (once.pool.as_str(), once.trust, once.one_time),
        ("gpu", hod_api::RunnerTrust::Unprotected, true)
    );

    let reusable: hod_api::RunnerToken = create(json!({"trust": "protected", "expires_in": 3600}))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(reusable.pool, "default");
    assert!(reusable.expires_at.is_some());
    for bad in [
        json!({"pool": "a b", "trust": "protected"}),
        json!({"expires_in": 0, "trust": "protected"}),
        json!({"pools": "x", "trust": "protected"}),
        json!({"pool": "x"}),
        json!({"trust": "trusted"}),
    ] {
        assert_eq!(create(bad.clone()).await.unwrap().status(), 400, "{bad}");
    }

    // A one-time token registers one runner; a reusable one many.
    assert_eq!(register_code(&f.s, &once_secret).await, None);
    assert_eq!(
        register_code(&f.s, &once_secret).await,
        Some(ErrorCode::Unauthenticated)
    );
    let reusable_secret = reusable.token.clone().unwrap();
    assert_eq!(register_code(&f.s, &reusable_secret).await, None);
    assert_eq!(register_code(&f.s, &reusable_secret).await, None);

    // Listing never shows secrets; the configured token is listed too.
    let list: hod_api::RunnerTokenList = f
        .get("/api/v1/orgs/acme/runner-tokens")
        .await
        .json()
        .await
        .unwrap();
    // Its two configured tokens, one of each trust, and the two made here.
    assert_eq!(list.tokens.len(), 4);
    assert!(list.tokens.iter().all(|t| t.token.is_none()));
    assert_eq!(list.tokens[0].id, reusable.id, "newest first");
    let used = list.tokens.iter().find(|t| t.id == once.id).unwrap();
    assert!(used.used_at.is_some());
    let configured: Vec<_> = list.tokens.iter().filter(|t| t.configured).collect();
    let mut trusts: Vec<_> = configured
        .iter()
        .map(|t| (t.pool.as_str(), t.trust.as_str()))
        .collect();
    trusts.sort();
    assert_eq!(
        trusts,
        [("default", "protected"), ("unprotected", "unprotected")]
    );
    let configured = configured[0];

    // Deleting stops registrations; the configured token can't be deleted.
    let delete = |id: &str| {
        f.http
            .delete(format!("{}/api/v1/orgs/acme/runner-tokens/{id}", f.s.url))
            .bearer_auth(TEST_TOKEN)
            .send()
    };
    assert_eq!(delete(&reusable.id).await.unwrap().status(), 204);
    assert_eq!(delete(&reusable.id).await.unwrap().status(), 404);
    assert_eq!(delete(&configured.id).await.unwrap().status(), 404);
    assert_eq!(delete("not-a-uuid").await.unwrap().status(), 404);
    assert_eq!(
        register_code(&f.s, &reusable_secret).await,
        Some(ErrorCode::Unauthenticated)
    );
    assert_eq!(register_code(&f.s, TEST_RUNNER_TOKEN).await, None);

    // Without the admin token, nothing.
    let r = f
        .http
        .get(format!("{}/api/v1/orgs/acme/runner-tokens", f.s.url))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 401);
}

#[tokio::test]
async fn access_tokens_need_the_runners_key() {
    let Some(f) = Fixture::new("runners-access").await else {
        return;
    };
    // Registering needs a valid key and the runner's info.
    for (key, info) in [
        (vec![1u8; 31], Some(info(&[], &[]))),
        (vec![], Some(info(&[], &[]))),
    ] {
        let err = client(&f.s, None)
            .register_runner(rp::RegisterRunnerRequest {
                registration_token: TEST_RUNNER_TOKEN.into(),
                public_key: key,
                info: info.map(MessageField::some).unwrap_or_default(),
                ..Default::default()
            })
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidArgument, "{err}");
    }

    let r = Runner::register(&f.s, &["linux"]).await;
    assert_eq!(r.audience, f.s.app.public_url);
    let tok = r
        .token(&f.s, r.assertion("j1"), &["linux", "gpu"])
        .await
        .unwrap();
    assert!(tok.starts_with("hod_runner_"), "{tok}");
    // The new token works, and the runner's labels were updated with it.
    let fresh = client(&f.s, Some(&tok));
    fresh
        .sync(rp::SyncRequest {
            runner_id: r.id.clone(),
            ..Default::default()
        })
        .await
        .unwrap();
    let list: hod_api::RunnerList = f
        .get("/api/v1/orgs/acme/runners")
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(list.runners.len(), 1);
    assert_eq!(list.runners[0].labels, ["linux", "gpu"]);

    // Another key or garbage: refused alike, saying nothing about which
    // runners exist.
    let unauthenticated = |r: Result<String, ConnectError>| {
        assert_eq!(r.unwrap_err().code, ErrorCode::Unauthenticated);
    };
    let other = hod_runner_proto::identity::generate().unwrap();
    let forged = hod_runner_proto::identity::sign(&other, &r.id, &r.audience, now_secs(), 60, "j2");
    unauthenticated(r.token(&f.s, forged, &[]).await);
    unauthenticated(r.token(&f.s, "garbage".into(), &[]).await);
    // Another audience (the server's URL changed) never gets better.
    let elsewhere =
        hod_runner_proto::identity::sign(&r.key, &r.id, "http://other", now_secs(), 60, "j3");
    unauthenticated(r.token(&f.s, elsewhere, &[]).await);
    // Signed with the runner's key but not usable now: a replay, a clock
    // that is off. The runner keeps its key and tries again (bug sweep
    // 2026-11-29, #23).
    let not_now = |r: Result<String, ConnectError>| {
        let err = r.unwrap_err();
        assert_eq!(err.code, ErrorCode::FailedPrecondition, "{err}");
        assert!(err.to_string().contains("the server's time is"), "{err}");
    };
    not_now(r.token(&f.s, r.assertion("j1"), &[]).await);
    let old =
        hod_runner_proto::identity::sign(&r.key, &r.id, &r.audience, now_secs() - 600, 60, "j4");
    not_now(r.token(&f.s, old, &[]).await);

    // Deregistered: its tokens stop working and its key is refused.
    let del = |id: String| {
        f.http
            .delete(format!("{}/api/v1/orgs/acme/runners/{id}", f.s.url))
            .bearer_auth(TEST_TOKEN)
            .send()
    };
    assert_eq!(del(r.id.clone()).await.unwrap().status(), 204);
    assert_eq!(del(r.id.clone()).await.unwrap().status(), 404);
    let err = fresh
        .sync(rp::SyncRequest {
            runner_id: r.id.clone(),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::Unauthenticated);
    unauthenticated(r.token(&f.s, r.assertion("j5"), &[]).await);
    let list: hod_api::RunnerList = f
        .get("/api/v1/orgs/acme/runners")
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(list.runners[0].status, "gone");
}

/// A runner whose machine was off for a day gets its key back; one off for
/// longer than `runner_forget` is refused, and told how long that is
/// (KIL-264).
#[tokio::test]
async fn an_offline_runner_keeps_its_key_until_it_is_forgotten() {
    let Some(f) = Fixture::new("runners-offline").await else {
        return;
    };
    let r = Runner::register(&f.s, &["linux"]).await;
    // A runner gone after 14 days offline was last seen long ago, so the
    // list, which shows gone runners for a day, leaves it out.
    let status = || async {
        let list: hod_api::RunnerList = f
            .get("/api/v1/orgs/acme/runners")
            .await
            .json()
            .await
            .unwrap();
        list.runners
            .first()
            .map_or("not listed".to_string(), |r| r.status.clone())
    };
    // The lease watcher runs when the clock moves; wait for its round.
    let becomes = |want: &'static str| async move {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let got = status().await;
            if got == want {
                return;
            }
            assert!(Instant::now() < deadline, "status {got}, want {want}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    assert_eq!(status().await, "online");

    // Off for a day: offline, and a queued job says no runner is online.
    f.s.advance(Duration::from_secs(86400));
    becomes("offline").await;
    let run = f.trigger().await;
    let queued = |r: &Run| {
        r.jobs
            .iter()
            .any(|j| j.name == "build" && j.status == JobStatus::Queued)
    };
    until(&f, &run, queued).await;
    let build = f.job(&run, "build").await;
    assert!(
        build.reason.starts_with("no protected runner is online"),
        "{}",
        build.reason
    );
    // Back on: its key still works, and it is online again.
    r.token(&f.s, r.assertion("j1"), &["linux"]).await.unwrap();
    assert_eq!(status().await, "online");

    // Off for longer than 14 days: gone, its key refused.
    f.s.advance(Duration::from_secs(15 * 86400));
    becomes("not listed").await;
    let err = r
        .token(&f.s, r.assertion("j2"), &["linux"])
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::Unauthenticated);
    assert!(
        err.to_string().contains("offline for more than 14d"),
        "{err}"
    );
}

#[tokio::test]
async fn job_tokens_speak_for_their_job_until_it_ends() {
    let Some(f) = Fixture::new("runners-job-tokens").await else {
        return;
    };
    let run = f.trigger().await;
    let r = Runner::register(&f.s, &[]).await;
    let a = r.take().await;
    assert!(a.job_token.starts_with("hod_job_"), "{}", a.job_token);
    r.push(&a, vec![log(1, 0, 0, "hello\n")]).await.unwrap();

    // A job token isn't a runner's access token, and speaks for its own
    // job only; a runner's access token speaks for no job.
    let err = r
        .job(&a)
        .sync(rp::SyncRequest {
            runner_id: r.id.clone(),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::Unauthenticated);
    let mut other = a.clone();
    other.job_id = Uuid::nil().to_string();
    assert_eq!(
        r.push(&other, vec![]).await.unwrap_err().code,
        ErrorCode::PermissionDenied
    );
    let err =
        r.c.push_job_events(rp::PushJobEventsRequest {
            job_id: a.job_id.clone(),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::Unauthenticated);

    // With the runner deregistered, its access token is dead, but the job
    // still finishes with its own token.
    let del = f
        .http
        .delete(format!("{}/api/v1/orgs/acme/runners/{}", f.s.url, r.id))
        .bearer_auth(TEST_TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(del.status(), 204);
    let err =
        r.c.sync(rp::SyncRequest {
            runner_id: r.id.clone(),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::Unauthenticated);
    r.complete(&a, "success").await.unwrap();
    let run = f.run(&run).await;
    assert_eq!(result(&run, "build"), Some((JobResult::Success, None)));
    let (text, _, done) = f.log(&run, "build", 0).await;
    assert_eq!((text.as_str(), done), ("hello\n", true));

    // Once the job has ended, its token is dead, except to complete it
    // again the same way: a retry after a lost reply.
    assert_eq!(
        r.push(&a, vec![]).await.unwrap_err().code,
        ErrorCode::Unauthenticated
    );
    r.complete(&a, "success").await.unwrap();
    assert_eq!(
        r.complete(&a, "failure").await.unwrap_err().code,
        ErrorCode::FailedPrecondition
    );
}

#[tokio::test]
async fn an_ephemeral_runner_takes_one_job_and_is_gone() {
    let Some(f) = Fixture::new("runners-ephemeral").await else {
        return;
    };
    let key = hod_runner_proto::identity::generate().unwrap();
    let mut wants = info(&["gpu"], &["docker"]);
    wants.slots = 2;
    let reg = client(&f.s, None)
        .register_runner(rp::RegisterRunnerRequest {
            registration_token: TEST_RUNNER_TOKEN.into(),
            public_key: key.verifying_key().to_bytes().to_vec(),
            info: MessageField::some(wants),
            ephemeral: true,
            ..Default::default()
        })
        .await
        .unwrap()
        .into_owned();
    let r = Runner {
        c: client(&f.s, Some(&reg.credential.token)),
        url: f.s.url.clone(),
        id: reg.runner_id,
        key,
        audience: reg.audience,
    };
    // Two runs, each with a gpu job: one job only, even with two free slots.
    f.trigger().await;
    f.trigger().await;
    let first = r.sync(&[], 2).await;
    let got = assigned(&first);
    assert_eq!(got.len(), 1, "{got:?}");
    let a = &got[0];
    let again = r.sync(&[(a.job_id.as_str(), a.lease)], 2).await;
    assert!(
        assigned(&again).is_empty(),
        "an ephemeral runner gets one job"
    );

    r.complete(a, "success").await.unwrap();
    // Gone: its access token and its key are refused.
    let err =
        r.c.sync(rp::SyncRequest {
            runner_id: r.id.clone(),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::Unauthenticated);
    assert_eq!(
        r.token(&f.s, r.assertion("j1"), &[])
            .await
            .unwrap_err()
            .code,
        ErrorCode::Unauthenticated
    );
}

#[tokio::test]
async fn duplicate_and_late_calls_are_harmless() {
    let Some(f) = Fixture::new("runners-duplicates").await else {
        return;
    };
    let run = f.trigger().await;
    let r = Runner::register(&f.s, &["linux"]).await;
    let a = r.take().await;

    // A batch sent twice (its reply was lost) is stored once; a batch
    // overlapping the last one adds only what's new.
    let first = vec![log(1, 0, 0, "a\n")];
    r.push(&a, first.clone()).await.unwrap();
    r.push(&a, first).await.unwrap();
    r.push(&a, vec![log(1, 0, 0, "a\n"), log(2, 0, 2, "b\n")])
        .await
        .unwrap();
    // Completing twice with the same result is fine; another result isn't.
    r.complete(&a, "success").await.unwrap();
    r.complete(&a, "success").await.unwrap();
    let err = r.complete(&a, "failure").await.unwrap_err();
    assert_eq!(err.code, ErrorCode::FailedPrecondition);
    // Events after the job ended are refused (its token is dead), and
    // change nothing.
    let err = r.push(&a, vec![log(3, 0, 4, "late\n")]).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::Unauthenticated);
    let (text, _, done) = f.log(&run, "build", 0).await;
    assert_eq!((text.as_str(), done), ("a\nb\n", true));

    // A runner that goes quiet loses its job to another; its late calls,
    // with the old lease or its job token, are refused.
    let quiet = r.take().await;
    assert_eq!(job_name(&quiet), "test");
    let other = Runner::register(&f.s, &["linux"]).await;
    let deadline = Instant::now() + Duration::from_secs(10);
    let taken = loop {
        if let Some(a) = assigned(&other.sync(&[], 1).await).into_iter().next() {
            break a;
        }
        assert!(Instant::now() < deadline, "the lease never expired");
    };
    assert_eq!(
        (taken.job_id.as_str(), taken.attempt),
        (quiet.job_id.as_str(), 2)
    );
    // Its token died with its lease: events are refused, and completing
    // finds the lease given to another runner.
    assert_eq!(
        r.push(&quiet, vec![log(1, 0, 0, "x\n")])
            .await
            .unwrap_err()
            .code,
        ErrorCode::Unauthenticated
    );
    assert_eq!(
        r.complete(&quiet, "success").await.unwrap_err().code,
        ErrorCode::FailedPrecondition
    );
    other.complete(&taken, "success").await.unwrap();
    let run = f.run(&run).await;
    assert_eq!(result(&run, "test"), Some((JobResult::Success, None)));
}

#[tokio::test]
async fn a_run_goes_through_a_runner_with_its_log() {
    let Some(f) = Fixture::new("runners-run").await else {
        return;
    };
    let run = f.trigger().await;
    let r = Runner::register(&f.s, &["linux"]).await;

    // Only build can run: test needs it, and gpu needs a label r lacks.
    let a = r.take().await;
    assert_eq!((job_name(&a), a.attempt, a.run_attempt), ("build", 1, 1));
    assert!(a.source.clone_url.starts_with("file://"));
    // Only its own job, not the whole pipeline.
    assert_eq!(a.job.steps.len(), 2);
    let now = f.run(&run).await;
    assert_eq!(now.status, RunStatus::Running);
    assert_eq!(status(&now, "build"), JobStatus::Assigned);

    // Events: the job is running, the log builds up, retries change nothing.
    let started = |seq, step| {
        event(
            seq,
            ir::StepStarted {
                step,
                ..Default::default()
            }
            .into(),
        )
    };
    let batch = vec![
        log(1, 0, 0, "hod: setup\n"),
        started(2, 0),
        log(3, 0, 11, "compiling\n"),
    ];
    let reply = r.push(&a, batch.clone()).await.unwrap();
    assert_eq!((reply.stored_seq, reply.cancel), (3, false));
    r.push(&a, batch).await.unwrap();
    assert_eq!(
        status(&f.run(&run).await, "build"),
        JobStatus::Running,
        "a job is running once its runner reports it"
    );
    assert_eq!(
        f.log(&run, "build", 0).await,
        ("hod: setup\ncompiling\n".into(), 21, false)
    );
    assert_eq!(
        f.log(&run, "build", 11).await,
        ("compiling\n".into(), 21, false)
    );

    r.complete(&a, "success").await.unwrap();
    // A retried CompleteJob succeeds; a different result is refused.
    r.complete(&a, "success").await.unwrap();
    let err = r.complete(&a, "failure").await.unwrap_err();
    assert_eq!(err.code, ErrorCode::FailedPrecondition);
    // Events for a job that ended are refused: its token is dead.
    let err = r.push(&a, vec![log(4, 0, 21, "late\n")]).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::Unauthenticated);

    // The log is now complete, from blob storage.
    assert_eq!(
        f.log(&run, "build", 0).await,
        ("hod: setup\ncompiling\n".into(), 21, true)
    );
    let now = f.run(&run).await;
    assert_eq!(result(&now, "build"), Some((JobResult::Success, None)));
    assert_eq!(status(&now, "test"), JobStatus::Queued);

    // test is next, and knows how build ended.
    let b = r.take().await;
    assert_eq!(job_name(&b), "test");
    assert_eq!(b.job_results["build"].result, "success");
    // An outcome that isn't set is refused; a checkout failure is an
    // error (the outcome's code decides).
    let err = r.complete(&b, "unspecified").await.unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidArgument);
    r.complete(&b, "checkout").await.unwrap();
    let now = f.run(&run).await;
    assert_eq!(
        result(&now, "test"),
        Some((JobResult::Error, Some(ReasonCode::Checkout)))
    );
    assert_eq!(now.status, RunStatus::Running, "gpu hasn't run yet");

    // A runner with the gpu label takes the last one.
    let g = Runner::register(&f.s, &["linux", "gpu"]).await;
    let c = g.take().await;
    assert_eq!(job_name(&c), "gpu");
    g.complete(&c, "success").await.unwrap();
    let now = f.run(&run).await;
    assert_eq!(
        (now.status, now.result),
        (RunStatus::Ended, Some(RunResult::Failure))
    );
    // A job that never ran has an empty, complete log.
    assert_eq!(f.log(&run, "build", 99).await, (String::new(), 99, true));
}

#[tokio::test]
async fn a_server_restart_keeps_running_logs_and_step_names() {
    let Some(mut f) = Fixture::new("runners-log-restart").await else {
        return;
    };
    let run = f.trigger().await;
    let r = Runner::register(&f.s, &["linux"]).await;
    let a = r.take().await;
    let started = |seq, step| {
        event(
            seq,
            ir::StepStarted {
                step,
                ..Default::default()
            }
            .into(),
        )
    };
    let first = vec![
        log(1, 0, 0, "setup\n"),
        started(2, 0),
        log(3, 0, 6, "make\n"),
    ];
    assert_eq!(r.push(&a, first.clone()).await.unwrap().stored_seq, 3);

    // What the reply said is stored survives the restart: a retried batch
    // changes nothing, and the next one carries on.
    f.s.restart().await;
    assert_eq!(
        f.log(&run, "build", 0).await,
        ("setup\nmake\n".into(), 11, false)
    );
    assert_eq!(r.push(&a, first).await.unwrap().stored_seq, 3);
    let next = vec![log(4, 0, 11, "ok\n"), started(5, 1)];
    assert_eq!(r.push(&a, next).await.unwrap().stored_seq, 5);
    assert_eq!(
        f.log(&run, "build", 6).await,
        ("make\nok\n".into(), 14, false)
    );
    // Step names come from the pipeline, not from the old server's memory.
    let job = f.job(&run, "build").await;
    let steps: Vec<_> = job.attempts[0]
        .steps
        .iter()
        .map(|s| s.name.as_str())
        .collect();
    assert_eq!(steps, ["compile", "make check"]);

    // Completing archives the log to blob storage; the database keeps none.
    r.complete(&a, "success").await.unwrap();
    let (org, job_id) = (
        f.s.app.store.ensure_org("acme").await.unwrap(),
        Uuid::parse_str(&job.id).unwrap(),
    );
    assert!(
        f.s.app
            .store
            .log_state(org, job_id, 1)
            .await
            .unwrap()
            .unwrap()
            .stored
    );
    assert_eq!(
        f.log(&run, "build", 0).await,
        ("setup\nmake\nok\n".into(), 14, true)
    );
    assert_eq!(
        hod_server::logs::archive_once(&f.s.app, Duration::ZERO)
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn the_archiver_stores_logs_left_behind() {
    let Some(f) = Fixture::new("runners-log-archiver").await else {
        return;
    };
    let run = f.trigger().await;
    let r = Runner::register(&f.s, &["linux"]).await;
    let a = r.take().await;
    r.push(&a, vec![log(1, 0, 0, "left\n")]).await.unwrap();

    // The attempt ends without this server archiving it, as if another
    // server ended it and stopped.
    let store = &f.s.app.store;
    let org = store.ensure_org("acme").await.unwrap();
    let job = Uuid::parse_str(&a.job_id).unwrap();
    let lease = i64::try_from(a.lease).unwrap();
    let mut tx = store.begin(org).await.unwrap();
    tx.lock_run(Uuid::parse_str(&run.id).unwrap())
        .await
        .unwrap();
    tx.release_job(job, lease, "test", |_, _| {
        hod_store::runners::AfterFailure::FAIL
    })
    .await
    .unwrap();
    tx.commit().await.unwrap();
    assert!(!store.log_state(org, job, 1).await.unwrap().unwrap().stored);
    // Readers still find it in the database meanwhile.
    assert_eq!(
        f.attempt_log(&run, "build", 1).await,
        ("left\n".into(), 5, true)
    );

    assert_eq!(
        hod_server::logs::archive_once(&f.s.app, Duration::from_secs(3600))
            .await
            .unwrap(),
        0,
        "too recent: the server that ended it may still be archiving it"
    );
    assert_eq!(
        hod_server::logs::archive_once(&f.s.app, Duration::ZERO)
            .await
            .unwrap(),
        1
    );
    let state = store.log_state(org, job, 1).await.unwrap().unwrap();
    assert!(state.stored);
    assert!(store.read_log(org, job, 1, 0).await.unwrap().is_empty());
    assert_eq!(
        f.attempt_log(&run, "build", 1).await,
        ("left\n".into(), 5, true)
    );

    // Its rows are final, and in their blob.
    let rows_in_blob = || async {
        let model = store.log_model(org, job, 1, None).await.unwrap().unwrap();
        assert!(model.finished);
        let segments = store.log_segments(org, job, 1, None, 1, 100).await.unwrap();
        assert_eq!(segments.len(), 1);
        assert!(segments[0].data.is_none());
        let (offset, len) = segments[0].blob.unwrap();
        let key = hod_server::logs::rows_key(org, job, 1, None).unwrap();
        let bytes =
            f.s.app
                .blobs
                .read_range(&key, offset..offset + len)
                .await
                .unwrap()
                .unwrap();
        hod_store::rows::decode(&bytes).unwrap()
    };
    let rows = rows_in_blob().await;
    assert_eq!(rows.len(), 1);
    assert_eq!(
        (rows[0].n, rows[0].plain.as_str(), rows[0].step),
        (1, "left", Some(0))
    );

    // A log archived before rows existed gets them when first read.
    for delete in [
        "DELETE FROM log_models WHERE job_id = $1",
        "DELETE FROM log_segments WHERE job_id = $1",
        "DELETE FROM log_groups WHERE job_id = $1",
        "DELETE FROM log_styles WHERE job_id = $1",
        "DELETE FROM log_marks WHERE job_id = $1",
    ] {
        sqlx::query(delete)
            .bind(job)
            .execute(store.pool())
            .await
            .unwrap();
    }
    hod_server::logs::ensure_rows(&f.s.app, org, job, 1, None)
        .await
        .unwrap();
    let rows = rows_in_blob().await;
    assert_eq!((rows[0].n, rows[0].plain.as_str()), (1, "left"));
    // Once.
    hod_server::logs::ensure_rows(&f.s.app, org, job, 1, None)
        .await
        .unwrap();
    assert_eq!(rows_in_blob().await, rows);
}

/// A job's log stream, read event by event.
struct LogStream {
    sse: SseStream,
}

impl LogStream {
    async fn open(f: &Fixture, run: &Run, job: &str, last_event_id: Option<u64>) -> LogStream {
        let mut req = f
            .http
            .get(format!(
                "{}/api/v1/orgs/acme/projects/{}/runs/{}/jobs/{job}/log/stream",
                f.s.url, run.project, run.number
            ))
            .bearer_auth(TEST_TOKEN);
        if let Some(id) = last_event_id {
            req = req.header("last-event-id", id.to_string());
        }
        LogStream {
            sse: SseStream::open(req).await,
        }
    }

    /// The next event, skipping comments; `None` once the stream closes.
    async fn next(&mut self) -> Option<SseEvent> {
        self.sse.next().await
    }

    /// The next event, which must be log text at `offset`.
    async fn text(&mut self, offset: u64) -> String {
        let e = self.next().await.expect("a log event");
        assert_eq!(e.event, "log", "{e:?}");
        assert_eq!(e.data["offset"], offset, "{e:?}");
        let text = e.data["text"].as_str().unwrap().to_string();
        let id: u64 = e.id.unwrap().parse().unwrap();
        assert_eq!(
            id,
            offset + text.len() as u64,
            "the id is the offset after it"
        );
        text
    }
}

fn bytes(seq: u64, offset: u64, data: &[u8]) -> rp::JobEvent {
    event(
        seq,
        rp::LogChunk {
            offset,
            data: data.to_vec(),
            ..Default::default()
        }
        .into(),
    )
}

#[tokio::test]
async fn a_log_streams_live_and_resumes_by_offset() {
    let Some(f) = Fixture::new("runners-log-stream").await else {
        return;
    };
    let run = f.trigger().await;
    let r = Runner::register(&f.s, &["linux"]).await;
    let a = r.take().await;
    r.push(&a, vec![log(1, 0, 0, "a\n")]).await.unwrap();

    // What's stored, then what arrives live.
    let mut s = LogStream::open(&f, &run, "build", None).await;
    assert_eq!(s.text(0).await, "a\n");
    r.push(&a, vec![log(2, 0, 2, "b\n")]).await.unwrap();
    assert_eq!(s.text(2).await, "b\n");
    // A character cut by a chunk boundary waits for its rest; a bare \r
    // stays a \r.
    let e = "é".as_bytes();
    r.push(&a, vec![bytes(3, 4, &e[..1])]).await.unwrap();
    r.push(&a, vec![bytes(4, 5, &[e[1], b'\r', b'\n'])])
        .await
        .unwrap();
    assert_eq!(s.text(4).await, "é\r\n");
    drop(s);

    // Reconnecting resumes exactly at the last id seen.
    let mut s = LogStream::open(&f, &run, "build", Some(4)).await;
    assert_eq!(s.text(4).await, "é\r\n");

    // A chunk this server didn't receive (another server's runner) comes
    // from the database within a second or so.
    let store = &f.s.app.store;
    let org = store.ensure_org("acme").await.unwrap();
    let job = Uuid::parse_str(&a.job_id).unwrap();
    let elsewhere = hod_store::logs::Event::Log {
        offset: 8,
        data: b"elsewhere\n",
        at: time::OffsetDateTime::now_utc(),
        step: None,
        hod: false,
    };
    store
        .store_events(
            org,
            job,
            1,
            &[(5, elsewhere)],
            hod_store::logs::DEFAULT_LOG_LIMIT,
            &hod_store::rows::Models::default(),
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(s.text(8).await, "elsewhere\n");

    // A viewer that falls behind still gets everything, in order.
    let mut want = String::new();
    let mut offset = 18;
    for seq in 6..106 {
        let line = format!("line {seq}\n");
        r.push(&a, vec![log(seq, 0, offset, &line)]).await.unwrap();
        offset += line.len() as u64;
        want.push_str(&line);
    }
    let mut got = String::new();
    let mut at = 18;
    while got.len() < want.len() {
        let text = s.text(at).await;
        at += text.len() as u64;
        got.push_str(&text);
    }
    assert_eq!(got, want);

    // The attempt ends: the stream says so and closes.
    r.complete(&a, "success").await.unwrap();
    let end = s.next().await.unwrap();
    assert_eq!(end.event, "end");
    assert_eq!(end.data, json!({"attempt": 1, "result": "success"}));
    assert!(s.next().await.is_none());

    // An ended attempt's stream is its archived log, then the end.
    let mut s = LogStream::open(&f, &run, "build", Some(offset - 9)).await;
    assert_eq!(s.text(offset - 9).await, "line 105\n");
    assert_eq!(s.next().await.unwrap().event, "end");

    // A job that never ran ends when its run does: gpu waits for a runner
    // with its label, and the run is cancelled.
    let mut s = LogStream::open(&f, &run, "gpu", None).await;
    f.cancel(&run).await;
    let end = s.next().await.unwrap();
    assert_eq!(end.event, "end");
    assert_eq!(end.data["attempt"], 0);
}

#[tokio::test]
async fn long_polls_wake_up_when_a_job_is_queued() {
    // A long poll far longer than the test: only a wake-up or a clock
    // advance can end it (design/testing.md, section 1). Well short of
    // runner_offline (10 minutes): advancing past that would take the runner
    // offline.
    let settings = hod_server::runners::RunnerSettings {
        long_poll: Duration::from_secs(120),
        ..TestServer::settings()
    };
    let Some(s) = TestServer::start_with(settings).await else {
        return;
    };
    let f = Fixture {
        s,
        repo: GitRepo::new("runners-wake", &[(".hod/pipeline.yaml", PIPELINE)]),
        http: hod_tls::client(),
    };
    let r = std::sync::Arc::new(Runner::register(&f.s, &["linux"]).await);
    // Nothing to do: the call is held until the long poll is over.
    let held = tokio::spawn({
        let r = r.clone();
        async move { r.sync(&[], 1).await }
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        !held.is_finished(),
        "a long poll with nothing to do returned"
    );
    // The server reads the clock when the call reaches it: on a loaded
    // machine that can be after an advance, which a second one then ends.
    // Three in all stay well short of runner_offline.
    let mut held = held;
    let mut reply = None;
    for _ in 0..3 {
        f.s.advance(Duration::from_secs(120));
        if let Ok(r) = tokio::time::timeout(Duration::from_secs(5), &mut held).await {
            reply = Some(r.unwrap());
            break;
        }
    }
    let reply = reply.expect("the long poll ends when its time is up");
    assert!(reply.actions.is_empty());

    // A sync waiting when a run is triggered gets its job at once: without
    // the wake-up, it would be held for the whole 2 minutes.
    let waiting = tokio::spawn({
        let r = r.clone();
        async move { assigned(&r.sync(&[], 1).await) }
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    f.trigger().await;
    let jobs = tokio::time::timeout(Duration::from_secs(10), waiting)
        .await
        .expect("a queued job wakes the long poll")
        .unwrap();
    assert_eq!(jobs.len(), 1);
}

#[tokio::test]
async fn cancelling_a_run_reaches_its_runner() {
    let Some(f) = Fixture::new("runners-cancel").await else {
        return;
    };
    let run = f.trigger().await;
    let r = Runner::register(&f.s, &["linux"]).await;
    let a = r.take().await;
    f.cancel(&run).await;
    // The run is canceling while its runner winds the job down.
    let now = f.run(&run).await;
    assert_eq!(now.status, RunStatus::Canceling);
    assert_eq!(status(&now, "build"), JobStatus::Canceling);
    assert_eq!(
        result(&now, "test"),
        Some((JobResult::Cancelled, Some(ReasonCode::Cancelled)))
    );

    let reply = r.push(&a, vec![log(1, 0, 0, "x\n")]).await.unwrap();
    assert!(reply.cancel, "PushJobEvents tells the runner to stop");
    let reply = r.sync(&[(&a.job_id, a.lease)], 0).await;
    assert_eq!(cancels(&reply), std::slice::from_ref(&a.job_id));

    r.complete(&a, "cancelled").await.unwrap();
    let now = f.run(&run).await;
    assert_eq!(
        (now.status, now.result),
        (RunStatus::Ended, Some(RunResult::Cancelled))
    );
    assert!(
        now.jobs
            .iter()
            .all(|j| j.result == Some(JobResult::Cancelled)),
        "{:?}",
        now.jobs
    );
}

#[tokio::test]
async fn a_job_whose_log_passes_the_limit_fails() {
    let Some(s) = TestServer::start_with(hod_server::runners::RunnerSettings {
        log_limit: 1 << 20,
        ..TestServer::settings()
    })
    .await
    else {
        return;
    };
    let f = Fixture {
        s,
        repo: GitRepo::new("runners-log-limit", &[(".hod/pipeline.yaml", PIPELINE)]),
        http: hod_tls::client(),
    };
    let run = f.trigger().await;
    let r = Runner::register(&f.s, &["linux"]).await;
    let a = r.take().await;
    let big = "x".repeat(1 << 20);
    let reply = r.push(&a, vec![log(1, 0, 0, &big)]).await.unwrap();
    assert!(reply.cancel, "PushJobEvents tells the runner to stop");
    let now = f.run(&run).await;
    assert_eq!(status(&now, "build"), JobStatus::Canceling);
    r.complete(&a, "cancelled").await.unwrap();
    let now = f.run(&run).await;
    let build = now.jobs.iter().find(|j| j.name == "build").unwrap();
    assert_eq!(
        (build.result, build.reason_code),
        (Some(JobResult::Failure), Some(ReasonCode::LogLimit))
    );
    assert_eq!(build.reason, "the job's log passed the limit of 1 MiB");
    // What it printed before the limit is kept, with Hod's notice.
    let (log, _, _) = f.log_query(&run, "build", "").await;
    assert!(log.starts_with("xxxx"));
    assert!(
        log.ends_with("the rest of its output was dropped\n"),
        "{}",
        &log[log.len() - 200..]
    );
}

#[tokio::test]
async fn lost_replies_and_expired_leases_requeue_jobs() {
    let Some(f) = Fixture::new("runners-leases").await else {
        return;
    };
    let run = f.trigger().await;
    let r = Runner::register(&f.s, &["linux"]).await;

    // The runner never got its assignment: its next Sync doesn't list the
    // job, which goes straight back to the queue, and to it.
    let first = r.take().await;
    let again = r.take().await;
    assert_eq!(again.job_id, first.job_id);
    assert_eq!(again.attempt, 2);
    // The old lease is fenced off.
    let err = r.complete(&first, "success").await.unwrap_err();
    assert_eq!(err.code, ErrorCode::FailedPrecondition);
    let reply = r.sync(&[(&first.job_id, first.lease)], 0).await;
    assert_eq!(
        cancels(&reply),
        std::slice::from_ref(&first.job_id),
        "a stale lease"
    );
    // Listing it with its current lease keeps it.
    let reply = r.sync(&[(&again.job_id, again.lease)], 0).await;
    assert!(reply.actions.is_empty());

    // The lost reply cost nothing: attempt 1 never started.
    let job = f.job(&run, "build").await;
    let started: Vec<bool> = job
        .attempts
        .iter()
        .map(|a| a.started_at.is_some())
        .collect();
    assert_eq!(started, [false, true]);
    assert_eq!(job.attempts[0].reason_code, Some(ReasonCode::RunnerLost));

    // Its runner goes quiet: the clock moves past its lease, and the
    // watcher requeues the job. Each runner after it starts the job and
    // goes quiet too, until three attempts have started: then the job ends
    // as an error.
    let past_lease = TestServer::settings().lease_ttl + Duration::from_secs(1);
    for n in 3..=4 {
        let other = Runner::register(&f.s, &["linux"]).await;
        f.s.advance(past_lease);
        let deadline = Instant::now() + Duration::from_secs(10);
        let next = loop {
            let reply = other.sync(&[], 1).await;
            if let Some(a) = assigned(&reply).into_iter().next() {
                break a;
            }
            assert!(Instant::now() < deadline, "the lease never expired");
        };
        assert_eq!(
            (next.job_id.as_str(), next.attempt),
            (first.job_id.as_str(), n)
        );
        other.sync(&[(&next.job_id, next.lease)], 0).await;
        let line = format!("attempt {n}\n");
        other.push(&next, vec![log(1, 0, 0, &line)]).await.unwrap();
    }
    f.s.advance(past_lease);

    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let now = f.run(&run).await;
        if status(&now, "build") == JobStatus::Ended {
            assert_eq!(
                result(&now, "build"),
                Some((JobResult::Error, Some(ReasonCode::RunnerLost)))
            );
            assert_eq!(
                result(&now, "test"),
                Some((JobResult::Skipped, Some(ReasonCode::Dependency)))
            );
            break;
        }
        assert!(Instant::now() < deadline, "the job never ended");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert_eq!(f.job(&run, "build").await.attempts.len(), 4);
    // The lost attempts' logs were kept: the one that was requeued, and the
    // last one, which ended the job.
    assert_eq!(
        f.attempt_log(&run, "build", 3).await,
        ("attempt 3\n".into(), 10, true)
    );
    assert_eq!(
        f.attempt_log(&run, "build", 4).await,
        ("attempt 4\n".into(), 10, true)
    );
}

#[tokio::test]
async fn files_must_be_the_jobs_own_uploads() {
    let Some(f) = Fixture::new("runners-files").await else {
        return;
    };
    let run = f.trigger().await;
    let r = Runner::register(&f.s, &["linux"]).await;
    let a = r.take().await;

    let up = r
        .job(&a)
        .prepare_upload(rp::PrepareUploadRequest {
            job_id: a.job_id.clone(),
            kind: rp::BlobKind::BLOB_KIND_FILES.into(),
            size: 5,
            sha256: sha256_hex(b"hello"),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_owned();
    assert!(
        up.headers.is_empty(),
        "the server's own URLs need no headers"
    );
    let put = f.http.put(&up.url).body("hello").send().await.unwrap();
    assert_eq!(put.status(), 201);

    let complete_as = |key: &str, size: i64, sha256: String| rp::CompleteJobRequest {
        job_id: a.job_id.clone(),
        outcome: rp::JobOutcome::JOB_OUTCOME_SUCCESS.into(),
        files: MessageField::some(rp::JobFiles {
            archives: vec![rp::Blob {
                key: key.into(),
                size,
                sha256,
                ..Default::default()
            }],
            ..Default::default()
        }),
        ..Default::default()
    };
    let complete = |key: &str, size: i64| complete_as(key, size, sha256_hex(b"hello"));
    let refused = |req| {
        let job = r.job(&a);
        async move { job.complete_job(req).await.unwrap_err().code }
    };
    assert_eq!(
        refused(complete("someone/else.tar.gz", 5)).await,
        ErrorCode::InvalidArgument
    );
    // The key is the content's: another content's is refused.
    assert_eq!(
        refused(complete_as(&up.key, 5, sha256_hex(b"other"))).await,
        ErrorCode::InvalidArgument
    );
    // The size the runner reports must be the stored blob's, and the blob
    // must be there.
    assert_eq!(
        refused(complete(&up.key, 6)).await,
        ErrorCode::InvalidArgument
    );
    let never = up.key.replace(&sha256_hex(b"hello"), &sha256_hex(b"never"));
    assert_eq!(
        refused(complete_as(&never, 5, sha256_hex(b"never"))).await,
        ErrorCode::FailedPrecondition
    );
    r.job(&a).complete_job(complete(&up.key, 5)).await.unwrap();

    // The job that needs it gets a URL to download it.
    let b = r.take().await;
    assert_eq!(job_name(&b), "test");
    assert_eq!(b.needs.len(), 1);
    assert_eq!(b.needs[0].name, "build");
    let blob = &b.needs[0].files.archives[0];
    assert_eq!(blob.key, up.key);
    let got = f.http.get(&blob.url).send().await.unwrap();
    assert_eq!(got.text().await.unwrap(), "hello");
    let _ = run;
}

#[tokio::test]
async fn a_job_whose_assignment_fails_ends_and_others_still_go_out() {
    let Some(f) = Fixture::new("runners-broken").await else {
        return;
    };
    let broken = f.trigger().await;
    let fine = f.trigger().await;
    // The older run's snapshot can't be read, so its job's assignment
    // can't be built.
    sqlx::query("UPDATE runs SET pipeline_ir = '\\xffff'::bytea WHERE id = $1::uuid")
        .bind(&broken.id)
        .execute(f.s.app.store.pool())
        .await
        .unwrap();
    let r = Runner::register(&f.s, &["linux"]).await;
    let reply = r.sync(&[], 2).await;
    let jobs = assigned(&reply);
    assert_eq!(jobs.len(), 1, "{jobs:?}");
    assert_eq!(jobs[0].run_id, fine.id);

    let now = f.run(&broken).await;
    assert_eq!(
        result(&now, "build"),
        Some((JobResult::Error, Some(ReasonCode::Setup)))
    );
    let build = now.jobs.iter().find(|j| j.name == "build").unwrap();
    assert!(
        build.reason.contains("couldn't prepare the job"),
        "{}",
        build.reason
    );
}

#[tokio::test]
async fn docker_jobs_go_only_to_runners_that_allow_docker() {
    let Some(s) = TestServer::start().await else {
        return;
    };
    let pipeline = "version: 0\non: [push]\njobs:\n  dind:\n    docker: true\n    steps: [{run: x}]\n  plain:\n    steps: [{run: x}]\n";
    let repo = GitRepo::new("runners-dind", &[(".hod/pipeline.yaml", pipeline)]);
    let f = Fixture {
        s,
        repo,
        http: hod_tls::client(),
    };
    let run = f.trigger().await;

    // A runner without the dind capability gets only the plain job, and the
    // docker job says why it waits.
    let plain = Runner::register_with(&f.s, &["linux"], &["docker"]).await;
    let a = plain.take().await;
    assert_eq!(job_name(&a), "plain");
    assert!(assigned(&plain.sync(&[(&a.job_id, a.lease)], 1).await).is_empty());
    let dind = f.job(&run, "dind").await;
    assert_eq!(dind.status, JobStatus::Queued);
    assert_eq!(
        dind.reason,
        "no online protected runner offers capability dind: default-branch and tag jobs run only on protected runners"
    );

    let docker = Runner::register_with(&f.s, &["linux"], &["docker", "dind"]).await;
    assert_eq!(job_name(&docker.take().await), "dind");
}

/// Polls `run` until `done` holds of it, for at most 10 s.
async fn until(f: &Fixture, run: &Run, done: impl Fn(&Run) -> bool) -> Run {
    for _ in 0..200 {
        let now = f.run(run).await;
        if done(&now) {
            return now;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!(
        "run #{} never got there: {:?}",
        run.number,
        f.run(run).await
    );
}

#[tokio::test]
async fn a_newer_run_in_a_group_supersedes_one_a_runner_has() {
    let Some(s) = TestServer::start().await else {
        return;
    };
    let src = "version: 0\non: [push]\nconcurrency: {group: main, policy: cancel_other}\njobs:\n  build:\n    steps: [{run: make}]\n";
    let f = Fixture {
        s,
        repo: GitRepo::new("runners-supersede", &[(".hod/pipeline.yaml", src)]),
        http: hod_tls::client(),
    };
    let first = f.trigger().await;
    assert_eq!(first.concurrency_group.as_deref(), Some("main"));
    // Admission, in the server's background loop, lets it go.
    until(&f, &first, |r| r.status == RunStatus::Queued).await;
    let r = Runner::register(&f.s, &["linux"]).await;
    let a = r.take().await;

    let second = f.trigger().await;
    let now = until(&f, &first, |r| r.status == RunStatus::Canceling).await;
    assert_eq!(status(&now, "build"), JobStatus::Canceling);
    let waiting = f.run(&second).await;
    assert_eq!(waiting.status, RunStatus::Waiting);
    assert_eq!(
        waiting.reason,
        format!(
            "waiting for concurrency group main (run #{} holds it)",
            first.number
        )
    );

    let reply = r.push(&a, vec![log(1, 0, 0, "x\n")]).await.unwrap();
    assert!(reply.cancel, "PushJobEvents tells the runner to stop");
    r.complete(&a, "cancelled").await.unwrap();
    let now = f.run(&first).await;
    assert_eq!(
        (now.status, now.result),
        (RunStatus::Ended, Some(RunResult::Cancelled))
    );
    let build = now.jobs.iter().find(|j| j.name == "build").unwrap();
    assert_eq!(build.reason_code, Some(ReasonCode::Superseded));
    assert_eq!(
        build.reason,
        format!("superseded by run #{}", second.number)
    );
    until(&f, &second, |r| r.status == RunStatus::Queued).await;
}

#[tokio::test]
async fn a_timed_out_job_is_retried_on_the_next_sync() {
    let Some(s) = TestServer::start().await else {
        return;
    };
    let src = "version: 0\non: [push]\njobs:\n  build:\n    timeout: 30m\n    retry: [{when: timeout, max: 1}]\n    steps: [{run: make}]\n";
    let f = Fixture {
        s,
        repo: GitRepo::new("runners-retry", &[(".hod/pipeline.yaml", src)]),
        http: hod_tls::client(),
    };
    let run = f.trigger().await;
    let r = Runner::register(&f.s, &["linux"]).await;
    let a = r.take().await;
    assert_eq!(a.job_timeout_ms, 6 * 3600 * 1000, "the server's default");
    r.push(&a, vec![log(1, 0, 0, "x\n")]).await.unwrap();
    // The runner's engine stopped it at its timeout.
    r.complete(&a, "timeout").await.unwrap();
    // Sent again, the completion is accepted as a retry of the same call.
    r.complete(&a, "timeout").await.unwrap();
    let now = f.run(&run).await;
    assert_eq!(status(&now, "build"), JobStatus::Queued, "{now:?}");
    let b = r.take().await;
    assert_eq!(b.attempt, a.attempt + 1);
    r.complete(&b, "timeout").await.unwrap();
    let now = f.run(&run).await;
    assert_eq!(
        result(&now, "build"),
        Some((JobResult::TimedOut, Some(ReasonCode::Timeout))),
        "the rule's one retry is used up"
    );
}

#[tokio::test]
async fn an_assignment_carries_its_job_and_what_it_needs_by_key() {
    let Some(s) = TestServer::start().await else {
        return;
    };
    let src = r#"version: 0
on: [push]
vars:
  greeting: '"hi"'
jobs:
  m:
    matrix: {x: [a, b]}
    steps: [{run: make}]
  use:
    needs: [m]
    steps: [{run: make use}]
"#;
    let f = Fixture {
        s,
        repo: GitRepo::new("runners-slim", &[(".hod/pipeline.yaml", src)]),
        http: hod_tls::client(),
    };
    f.trigger().await;
    let r = Runner::register(&f.s, &["linux"]).await;
    for want in ["m (a)", "m (b)"] {
        let a = r.take().await;
        assert_eq!(job_name(&a), want);
        assert!(a.needs.is_empty() && a.job_results.is_empty());
        r.complete(&a, "success").await.unwrap();
    }
    let a = r.take().await;
    assert_eq!(job_name(&a), "use");
    assert_eq!(a.job.steps.len(), 1);
    assert_eq!(a.vars.len(), 1, "the pipeline's vars come along");
    // `jobs.m` is the matrix as a whole; its outputs come per instance, in
    // matrix order.
    let results: Vec<_> = a
        .job_results
        .iter()
        .map(|(k, v)| (k.as_str(), v.result.as_str()))
        .collect();
    assert_eq!(results, [("m", "success")]);
    let needs: Vec<_> = a.needs.iter().map(|n| n.name.as_str()).collect();
    assert_eq!(needs, ["m (a)", "m (b)"]);
}

/// An output value for a fake runner to send.
fn value(kind: ir::output_value::Kind) -> ir::OutputValue {
    ir::OutputValue {
        kind: Some(kind),
        ..Default::default()
    }
}

/// `plan` writes outputs; `release` and `dry` decide on them.
const OUTPUTS: &str = r#"version: 0
on: [push]
jobs:
  plan:
    steps:
      - run: ./plan.sh
        outputs: {version: string, publish: bool, notes: string}
  release:
    needs: [plan]
    if: jobs.plan.outputs.publish
    env: {VERSION: '${{ jobs.plan.outputs.version }}'}
    steps: [{run: ./release.sh}]
  dry:
    needs: [plan]
    if: '!jobs.plan.outputs.publish'
    steps: [{run: ./dry.sh}]
"#;

/// A server and a repository with [`OUTPUTS`].
async fn outputs_fixture(name: &str) -> Option<Fixture> {
    Some(Fixture {
        s: TestServer::start().await?,
        repo: GitRepo::new(name, &[(".hod/pipeline.yaml", OUTPUTS)]),
        http: hod_tls::client(),
    })
}

#[tokio::test]
async fn outputs_flow_from_a_job_to_the_jobs_that_need_it() {
    use ir::output_value::Kind;
    let Some(f) = outputs_fixture("runners-outputs").await else {
        return;
    };
    let run = f.trigger().await;
    let r = Runner::register(&f.s, &["linux"]).await;
    let a = r.take().await;
    assert_eq!(job_name(&a), "plan");
    let complete = |outputs: Vec<(&str, ir::OutputValue)>| rp::CompleteJobRequest {
        job_id: a.job_id.clone(),
        outcome: rp::JobOutcome::JOB_OUTCOME_SUCCESS.into(),
        outputs: outputs
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect(),
        ..Default::default()
    };
    r.job(&a)
        .complete_job(complete(vec![
            ("version", value(Kind::String("1.2.0".into()))),
            ("publish", value(Kind::Bool(true))),
            ("notes", value(Kind::String("nobody reads these".into()))),
        ]))
        .await
        .unwrap();

    // `if:` reads them on the server; the job that runs gets them.
    let now = f.run(&run).await;
    assert_eq!(
        result(&now, "dry"),
        Some((JobResult::Skipped, Some(ReasonCode::Condition)))
    );
    let b = r.take().await;
    assert_eq!(job_name(&b), "release");
    let plan = &b.job_results["plan"];
    assert_eq!(plan.result, "success");
    assert_eq!(plan.outputs["version"], value(Kind::String("1.2.0".into())));
    assert_eq!(plan.outputs["publish"], value(Kind::Bool(true)));
    assert!(
        !plan.outputs.contains_key("notes"),
        "only the outputs release reads travel"
    );
    r.complete(&b, "success").await.unwrap();
    let ended = until(&f, &run, |r| r.status == RunStatus::Ended).await;

    // The REST API shows them, in the run and in the job.
    let want = [
        ("notes".to_string(), json!("nobody reads these")),
        ("publish".to_string(), json!(true)),
        ("version".to_string(), json!("1.2.0")),
    ]
    .into_iter()
    .collect();
    let plan = ended.jobs.iter().find(|j| j.name == "plan").unwrap();
    assert_eq!(plan.outputs, want);
    assert_eq!(f.job(&run, "plan").await.outputs, want);
    assert!(f.job(&run, "release").await.outputs.is_empty());

    // A rerun forgets them: this time `plan` doesn't publish.
    let r2 = f
        .http
        .post(format!(
            "{}/api/v1/orgs/acme/projects/{}/runs/{}/rerun",
            f.s.url, run.project, run.number
        ))
        .bearer_auth(TEST_TOKEN)
        .json(&json!({"jobs": "all"}))
        .send()
        .await
        .unwrap();
    assert_eq!(r2.status(), 200);
    let a = r.take().await;
    assert_eq!(job_name(&a), "plan");
    r.job(&a)
        .complete_job(rp::CompleteJobRequest {
            job_id: a.job_id.clone(),
            outcome: rp::JobOutcome::JOB_OUTCOME_SUCCESS.into(),
            outputs: [
                ("version".to_string(), value(Kind::String("1.2.1".into()))),
                ("publish".to_string(), value(Kind::Bool(false))),
            ]
            .into_iter()
            .collect(),
            ..Default::default()
        })
        .await
        .unwrap();
    let b = r.take().await;
    assert_eq!(job_name(&b), "dry");
    assert_eq!(f.job(&run, "plan").await.outputs["version"], json!("1.2.1"));
    let now = f.run(&run).await;
    assert_eq!(
        result(&now, "release"),
        Some((JobResult::Skipped, Some(ReasonCode::Condition)))
    );
}

#[tokio::test]
async fn outputs_the_server_refuses_end_the_job_as_bad_output() {
    use ir::output_value::Kind;
    let Some(f) = outputs_fixture("runners-bad-outputs").await else {
        return;
    };
    let r = Runner::register(&f.s, &["linux"]).await;
    // A runner that disagrees with the server (another version, say):
    // the job fails at once, saying why, instead of timing out.
    for (bad, why) in [
        (
            ("versoin", value(Kind::String("1.2.0".into()))),
            "job plan declares no output \"versoin\"",
        ),
        (
            ("publish", value(Kind::String("yes".into()))),
            "output \"publish\" is declared a bool, but the value is a string",
        ),
        (
            ("version", value(Kind::String("x".repeat(16 * 1024 + 1)))),
            "over the 16384 allowed",
        ),
    ] {
        let run = f.trigger().await;
        let a = r.take().await;
        assert_eq!(job_name(&a), "plan");
        r.job(&a)
            .complete_job(rp::CompleteJobRequest {
                job_id: a.job_id.clone(),
                outcome: rp::JobOutcome::JOB_OUTCOME_SUCCESS.into(),
                outputs: [(bad.0.to_string(), bad.1)].into_iter().collect(),
                ..Default::default()
            })
            .await
            .unwrap();
        let now = until(&f, &run, |r| r.status == RunStatus::Ended).await;
        assert_eq!(
            result(&now, "plan"),
            Some((JobResult::Failure, Some(ReasonCode::BadOutput)))
        );
        let plan = now.jobs.iter().find(|j| j.name == "plan").unwrap();
        assert!(plan.reason.contains(why), "{}", plan.reason);
        assert!(plan.outputs.is_empty());
        // The jobs that read only its outputs are skipped, not failed.
        assert_eq!(
            result(&now, "release"),
            Some((JobResult::Skipped, Some(ReasonCode::Dependency)))
        );
    }
}

#[tokio::test]
async fn stopping_ends_log_streams_and_long_polls_at_once() {
    // Long enough that only the stop can end either of them.
    let Some(s) = TestServer::start_opts(TestOptions {
        runner: hod_server::runners::RunnerSettings {
            long_poll: Duration::from_secs(120),
            ..TestServer::settings()
        },
        shutdown_timeout: Duration::from_secs(20),
        ..Default::default()
    })
    .await
    else {
        return;
    };
    let mut f = Fixture {
        s,
        repo: GitRepo::new("runners-stop", &[(".hod/pipeline.yaml", PIPELINE)]),
        http: hod_tls::client(),
    };
    let run = f.trigger().await;
    let r = Runner::register(&f.s, &["linux"]).await;
    let a = r.take().await;
    r.push(&a, vec![log(1, 0, 0, "a\n")]).await.unwrap();
    let mut stream = LogStream::open(&f, &run, "build", None).await;
    assert_eq!(stream.text(0).await, "a\n");
    let idle = std::sync::Arc::new(Runner::register(&f.s, &["linux"]).await);
    let held = tokio::spawn({
        let idle = idle.clone();
        async move { idle.sync(&[], 1).await }
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!held.is_finished(), "the long poll returned early");

    let (done, took) = f.s.stop().await;
    done.unwrap();
    assert!(
        took < Duration::from_secs(10),
        "stopping took {took:?}: the stream or the long poll held it up"
    );
    let reply = held.await.unwrap();
    assert!(reply.actions.is_empty(), "{reply:?}");
    assert_eq!(stream.next().await, None, "the log stream ended");
}

#[tokio::test]
async fn a_background_task_that_ends_stops_the_server() {
    // The task ends when the test says, once a stream is open: on a timer
    // it could end before the test got that far, on a busy machine.
    for panics in [true, false] {
        let (end, ended) = tokio::sync::oneshot::channel::<()>();
        let task: futures_util::future::BoxFuture<'static, ()> = Box::pin(async move {
            let _ = ended.await;
            assert!(!panics, "boom");
        });
        let want = if panics {
            "background task test::loop panicked: boom"
        } else {
            "background task test::loop returned"
        };
        let Some(s) = TestServer::start_opts(TestOptions {
            extra_task: Some(("test::loop", task)),
            shutdown_timeout: Duration::from_secs(20),
            ..Default::default()
        })
        .await
        else {
            return;
        };
        let mut f = Fixture {
            s,
            repo: GitRepo::new("runners-task-ends", &[(".hod/pipeline.yaml", PIPELINE)]),
            http: hod_tls::client(),
        };
        let run = f.trigger().await;
        let r = Runner::register(&f.s, &["linux"]).await;
        let a = r.take().await;
        r.push(&a, vec![log(1, 0, 0, "a\n")]).await.unwrap();
        let mut stream = LogStream::open(&f, &run, "build", None).await;
        assert_eq!(stream.text(0).await, "a\n");
        end.send(()).unwrap();
        // The server stops on its own: the stream ends, well before the
        // deadline, and the server's task ends with the reason.
        assert_eq!(stream.next().await, None, "the log stream ended");
        let started = Instant::now();
        let (done, _) = f.s.stop().await;
        let err = done.expect_err("serve returns an error");
        assert_eq!(err.to_string(), want);
        assert!(started.elapsed() < Duration::from_secs(10));
    }
}

fn sha256_hex(data: &[u8]) -> String {
    use sha2::Digest;
    hex::encode(sha2::Sha256::digest(data))
}

#[tokio::test]
async fn a_jobs_files_are_capped_and_need_their_hash() {
    let Some(s) = TestServer::start_with(hod_server::runners::RunnerSettings {
        job_files_limit: 10,
        ..TestServer::settings()
    })
    .await
    else {
        return;
    };
    let f = Fixture {
        s,
        repo: GitRepo::new("runners-files-cap", &[(".hod/pipeline.yaml", PIPELINE)]),
        http: hod_tls::client(),
    };
    let _run = f.trigger().await;
    let r = Runner::register(&f.s, &["linux"]).await;
    let a = r.take().await;
    let prepare = |a: &rp::JobAssignment, size: i64, sha256: String| {
        let job = r.job(a);
        let req = rp::PrepareUploadRequest {
            job_id: a.job_id.clone(),
            kind: rp::BlobKind::BLOB_KIND_FILES.into(),
            size,
            sha256,
            ..Default::default()
        };
        async move { job.prepare_upload(req).await.map(|r| r.into_owned()) }
    };
    // No hash, or a negative size: refused.
    assert_eq!(
        prepare(&a, 5, String::new()).await.unwrap_err().code,
        ErrorCode::InvalidArgument
    );
    assert_eq!(
        prepare(&a, -1, sha256_hex(b"")).await.unwrap_err().code,
        ErrorCode::InvalidArgument
    );
    // 6 bytes stored, then 6 more would be over the 10.
    let up = prepare(&a, 6, sha256_hex(b"sixsix")).await.unwrap();
    let put = f.http.put(&up.url).body("sixsix").send().await.unwrap();
    assert_eq!(put.status(), 201);
    let err = prepare(&a, 6, sha256_hex(b"sixsiz")).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::FailedPrecondition);
    assert!(err.to_string().contains("HOD_JOB_FILES_LIMIT"), "{err}");
    // Preparing the same content again (a retried upload) counts once, and
    // gets the same blob.
    let again = prepare(&a, 6, sha256_hex(b"sixsix")).await.unwrap();
    assert_eq!(again.key, up.key);
    // A URL counts once it is signed, used or not: 4 fits, 1 more doesn't.
    prepare(&a, 4, sha256_hex(b"four")).await.unwrap();
    let err = prepare(&a, 1, sha256_hex(b"1")).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::FailedPrecondition);
    // Content reserved at one size isn't signed at a larger one for free.
    let err = prepare(&a, 5, sha256_hex(b"four")).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::FailedPrecondition);

    // The next attempt has the whole limit again (#9), and can't complete
    // with the first attempt's archive.
    let b = r.take().await;
    assert_eq!((b.job_id.as_str(), b.attempt), (a.job_id.as_str(), 2));
    prepare(&b, 10, sha256_hex(b"0123456789")).await.unwrap();
    let done = rp::CompleteJobRequest {
        job_id: b.job_id.clone(),
        outcome: rp::JobOutcome::JOB_OUTCOME_SUCCESS.into(),
        files: MessageField::some(rp::JobFiles {
            archives: vec![rp::Blob {
                key: up.key.clone(),
                size: 6,
                sha256: sha256_hex(b"sixsix"),
                ..Default::default()
            }],
            ..Default::default()
        }),
        ..Default::default()
    };
    let err = r.job(&b).complete_job(done).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidArgument, "{err}");
}

#[tokio::test]
async fn files_go_between_jobs_through_s3_storage() {
    let Some(s) = TestServer::start_opts(TestOptions {
        storage: TestStorage::Garage,
        ..Default::default()
    })
    .await
    else {
        return;
    };
    let f = Fixture {
        s,
        repo: GitRepo::new("runners-s3-files", &[(".hod/pipeline.yaml", PIPELINE)]),
        http: hod_tls::client(),
    };
    let _run = f.trigger().await;
    let r = Runner::register(&f.s, &["linux"]).await;
    let a = r.take().await;
    let up = r
        .job(&a)
        .prepare_upload(rp::PrepareUploadRequest {
            job_id: a.job_id.clone(),
            kind: rp::BlobKind::BLOB_KIND_FILES.into(),
            size: 5,
            sha256: sha256_hex(b"hello"),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_owned();
    let mut put = f.http.put(&up.url).body("hello");
    for (name, value) in &up.headers {
        put = put.header(name, value);
    }
    assert_eq!(put.send().await.unwrap().status(), 200);
    r.job(&a)
        .complete_job(rp::CompleteJobRequest {
            job_id: a.job_id.clone(),
            outcome: rp::JobOutcome::JOB_OUTCOME_SUCCESS.into(),
            files: MessageField::some(rp::JobFiles {
                archives: vec![rp::Blob {
                    key: up.key.clone(),
                    size: 5,
                    sha256: sha256_hex(b"hello"),
                    ..Default::default()
                }],
                ..Default::default()
            }),
            ..Default::default()
        })
        .await
        .unwrap();
    let b = r.take().await;
    assert_eq!(job_name(&b), "test");
    let blob = &b.needs[0].files.archives[0];
    let got = f.http.get(&blob.url).send().await.unwrap();
    assert_eq!(got.text().await.unwrap(), "hello");
}

#[tokio::test]
async fn projects_list_their_history_and_runners_their_load() {
    let Some(f) = Fixture::new("runners-history").await else {
        return;
    };
    let first = f.trigger().await;
    let r = Runner::register(&f.s, &["linux", "gpu"]).await;
    let runners = async || -> hod_api::RunnerList {
        f.get("/api/v1/orgs/acme/runners")
            .await
            .json()
            .await
            .unwrap()
    };
    assert_eq!(runners().await.runners[0].busy, 0);

    // A job starts once its runner reports a step started.
    let started = async |a: &rp::JobAssignment| {
        let e = event(
            1,
            ir::StepStarted {
                step: 0,
                ..Default::default()
            }
            .into(),
        );
        r.push(a, vec![e]).await.unwrap();
    };
    // A runner holding a lease is busy; the run then ends with a failure.
    let a = r.take().await;
    assert_eq!(runners().await.runners[0].busy, 1);
    started(&a).await;
    r.complete(&a, "success").await.unwrap();
    assert_eq!(runners().await.runners[0].busy, 0);
    for outcome in ["success", "failure"] {
        let next = r.take().await;
        started(&next).await;
        r.complete(&next, outcome).await.unwrap();
    }
    assert_eq!(f.run(&first).await.result, Some(RunResult::Failure));
    let second = f.trigger().await;
    // A run on another branch isn't the default branch's history.
    // (Without checking it out: the remote's HEAD names the default branch.)
    f.repo.git(&["branch", "feat"]);
    f.s.create_run(json!({"repo_url": f.repo.url(), "ref": "feat"}))
        .await;

    let projects = async |query: &str| -> hod_api::ProjectList {
        f.get(&format!("/api/v1/orgs/acme/projects{query}"))
            .await
            .json()
            .await
            .unwrap()
    };
    let plain = projects("").await;
    assert_eq!(plain.projects[0].history, None, "only when asked");
    let p = &projects("?history=5").await.projects[0];
    let history = p.history.as_ref().unwrap();
    let numbers: Vec<_> = history.iter().map(|h| h.number).collect();
    assert_eq!(numbers, [second.number, first.number]);
    assert_eq!(
        (history[0].status, history[0].result),
        (RunStatus::Queued, None)
    );
    assert_eq!(history[1].result, Some(RunResult::Failure));
    assert!(history[1].started_at.is_some() && history[1].finished_at.is_some());
    let slow = p.slowest_job.as_ref().expect("jobs ran to their end");
    assert!(
        ["build", "test", "gpu"].contains(&slow.name.as_str()) && slow.seconds >= 0,
        "{slow:?}"
    );
    let one = projects("?history=1").await;
    assert_eq!(one.projects[0].history.as_ref().unwrap().len(), 1);
    let none = projects("?history=0").await;
    assert_eq!(none.projects[0].history, None);

    // Search finds the failed job of a run it matches.
    let found: hod_api::SearchResults = f
        .get(&format!("/api/v1/orgs/acme/search?q=%23{}", first.number))
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(found.runs.len(), 1);
    let failed: Vec<_> = found.jobs.iter().map(|j| j.name.as_str()).collect();
    assert_eq!(failed.len(), 1, "{failed:?}");
    assert_eq!(found.jobs[0].result, Some(JobResult::Failure));
    assert_eq!(found.jobs[0].number, first.number);
}
