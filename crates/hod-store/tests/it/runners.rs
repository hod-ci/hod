//! Runners and leases against a real Postgres (hod_store::testing):
//! registration, dispatch, renewal, fencing and releasing jobs. Skipped when
//! no Postgres is available.

use std::time::Duration;

use hod_api::{JobStatus, ReasonCode};
use hod_store::logs::Event;
use hod_store::runners::{AfterFailure, JobFile, MAX_UNSTARTED, Released};
use hod_store::testing::database;
use hod_store::{AssertionId, Ending, NewJob, NewRun, NewRunner, OrgId, RunnerInfo, Store};
use uuid::Uuid;

const TTL: Duration = Duration::from_secs(60);

fn info(name: &str, labels: &[&str]) -> RunnerInfo {
    RunnerInfo {
        name: name.into(),
        labels: labels.iter().map(|l| l.to_string()).collect(),
        capabilities: vec![],
        os: "linux".into(),
        arch: "amd64".into(),
        version: "0.0.0".into(),
        slots: 1,
    }
}

/// The server's default time before a runner counts as offline.
const OFFLINE: Duration = Duration::from_secs(600);
/// A time before an offline runner is gone, shorter than the server's.
const FORGET: Duration = Duration::from_secs(86400);

/// A runner whose first access token hashes to `token`.
pub(crate) fn runner(name: &str, labels: &[&str], token: &[u8]) -> NewRunner {
    NewRunner {
        info: info(name, labels),
        public_key: vec![7; 32],
        ephemeral: false,
        access_token_hash: token.to_vec(),
        access_token_ttl: Duration::from_secs(3600),
    }
}

/// An org with a registration token `b"token"`, and a run whose jobs (name,
/// runs-on) are all queued.
pub(crate) async fn setup(store: &Store, jobs: &[(&str, &[&str])]) -> (OrgId, Uuid, Vec<Uuid>) {
    let org = store.ensure_org("acme").await.unwrap();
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
    let mut tx = store.begin(org).await.unwrap();
    let (run, _) = tx
        .create_run(NewRun {
            project_id: project.id,
            group: None,
            actor_user: None,
            title: String::new(),
            actor: String::new(),
            trigger: "manual".into(),
            sha: "a".repeat(40),
            git_ref: "refs/heads/main".into(),
            event: vec![],
            pipeline_ir: vec![],
            jobs: jobs
                .iter()
                .map(|(name, runs_on)| NewJob {
                    name: name.to_string(),
                    needs: vec![],
                    runs_on: runs_on.iter().map(|l| l.to_string()).collect(),
                    capabilities: vec![],
                    protected: true,
                    ..Default::default()
                })
                .collect(),
        })
        .await
        .unwrap();
    let ids: Vec<Uuid> = tx.jobs(run).await.unwrap().iter().map(|j| j.id).collect();
    for id in &ids {
        tx.queue_job(*id).await.unwrap();
    }
    tx.commit().await.unwrap();
    (org, run, ids)
}

/// Claims the first candidate for `runner`, as the scheduler does.
pub(crate) async fn dispatch(
    store: &Store,
    org: OrgId,
    runner: Uuid,
    labels: &[&str],
) -> Option<(Uuid, Uuid, i64)> {
    let labels: Vec<String> = labels.iter().map(|l| l.to_string()).collect();
    for hod_store::runners::Candidate { job: c, .. } in store
        .queued_candidates(org, &labels, &[], hod_store::RunnerTrust::Protected, 10)
        .await
        .unwrap()
    {
        let mut tx = store.begin(org).await.unwrap();
        if tx.try_lock_run(c.run).await.unwrap().is_none() {
            continue;
        }
        if let Some(lease) = tx.assign_job(c.job, runner, TTL).await.unwrap() {
            tx.commit().await.unwrap();
            return Some((c.job, c.run, lease.seq));
        }
    }
    None
}

#[tokio::test]
async fn registration_needs_a_known_token() {
    let Some(store) = database().await else {
        return;
    };
    let (org, _, _) = setup(&store, &[]).await;
    assert!(
        store
            .register_runner(b"wrong", runner("r", &[], b"c1"))
            .await
            .unwrap()
            .is_none()
    );
    let (got_org, id) = store
        .register_runner(b"token", runner("r", &["linux"], b"c1"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(got_org, org);
    let (found_org, found) = store.runner_by_access_token(b"c1").await.unwrap().unwrap();
    assert_eq!((found_org, found.id), (org, id));
    assert_eq!(found.labels, ["linux"]);
    assert!(
        store
            .runner_by_access_token(b"nope")
            .await
            .unwrap()
            .is_none()
    );

    // A new configured token replaces the old one.
    store
        .set_registration_tokens(
            org,
            &[hod_store::ConfiguredToken {
                pool: "default",
                trust: hod_store::RunnerTrust::Protected,
                token_hash: b"token2",
            }],
        )
        .await
        .unwrap();
    assert!(
        store
            .register_runner(b"token", runner("r2", &[], b"c2"))
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        store
            .register_runner(b"token2", runner("r2", &[], b"c2"))
            .await
            .unwrap()
            .is_some()
    );

    // A new org takes the configured token with it (bug sweep 2026-11-29,
    // #8), and unsetting it revokes it; an API token stays.
    let other = store.ensure_org("other").await.unwrap();
    store
        .create_registration_token(
            org,
            "default",
            hod_store::RunnerTrust::Protected,
            b"api",
            false,
            None,
        )
        .await
        .unwrap();
    store
        .set_registration_tokens(
            other,
            &[hod_store::ConfiguredToken {
                pool: "default",
                trust: hod_store::RunnerTrust::Protected,
                token_hash: b"token2",
            }],
        )
        .await
        .unwrap();
    let (moved, _) = store
        .register_runner(b"token2", runner("r3", &[], b"c3"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(moved, other);
    store.set_registration_tokens(other, &[]).await.unwrap();
    assert!(
        store
            .register_runner(b"token2", runner("r4", &[], b"c4"))
            .await
            .unwrap()
            .is_none(),
        "unset: revoked"
    );
    assert!(
        store
            .register_runner(b"api", runner("r4", &[], b"c4"))
            .await
            .unwrap()
            .is_some(),
        "the API's token stays"
    );
}

#[tokio::test]
async fn access_tokens_assertions_and_deregistering() {
    let Some(store) = hod_store::testing::database().await else {
        return;
    };
    let (org, _, _) = setup(&store, &[]).await;
    let (_, id) = store
        .register_runner(b"token", runner("r", &["linux"], b"t1"))
        .await
        .unwrap()
        .unwrap();
    let key = store.runner_key(id).await.unwrap().unwrap();
    assert_eq!((key.org, key.public_key), (org, vec![7; 32]));

    // A fresh assertion gets a token and updates what the runner is; the
    // same jti again gets nothing.
    let exp = sqlx::types::time::OffsetDateTime::now_utc() + Duration::from_secs(300);
    let hour = Duration::from_secs(3600);
    let newer = info("r", &["linux", "gpu"]);
    assert!(
        store
            .issue_access_token(
                org,
                id,
                &AssertionId {
                    jti: "j1",
                    expires_at: exp
                },
                &newer,
                b"t2",
                hour
            )
            .await
            .unwrap()
    );
    assert!(
        !store
            .issue_access_token(
                org,
                id,
                &AssertionId {
                    jti: "j1",
                    expires_at: exp
                },
                &newer,
                b"t3",
                hour
            )
            .await
            .unwrap()
    );
    let (_, r) = store.runner_by_access_token(b"t2").await.unwrap().unwrap();
    assert_eq!(r.labels, ["linux", "gpu"]);
    assert!(store.runner_by_access_token(b"t3").await.unwrap().is_none());
    // The first token still works until it expires.
    assert!(store.runner_by_access_token(b"t1").await.unwrap().is_some());
    sqlx::query(
        "UPDATE runner_access_tokens SET expires_at = now() - interval '1 s' WHERE token_hash = $1",
    )
    .bind(&b"t1"[..])
    .execute(store.pool())
    .await
    .unwrap();
    assert!(store.runner_by_access_token(b"t1").await.unwrap().is_none());
    store.delete_expired_runner_tokens().await.unwrap();

    let listed = store.list_runners(org, OFFLINE).await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(
        (listed[0].status.as_str(), listed[0].info.slots),
        ("online", 1)
    );

    // Deregistered: no tokens, no key, no new tokens.
    assert!(store.deregister_runner(org, id).await.unwrap());
    assert!(!store.deregister_runner(org, id).await.unwrap());
    assert!(store.runner_by_access_token(b"t2").await.unwrap().is_none());
    assert!(store.runner_key(id).await.unwrap().is_none());
    assert!(
        !store
            .issue_access_token(
                org,
                id,
                &AssertionId {
                    jti: "j2",
                    expires_at: exp
                },
                &newer,
                b"t4",
                hour
            )
            .await
            .unwrap()
    );
    assert_eq!(
        store.list_runners(org, OFFLINE).await.unwrap()[0].status,
        "gone"
    );
}

#[tokio::test]
async fn dispatch_matches_labels_and_hands_a_job_out_once() {
    let Some(store) = database().await else {
        return;
    };
    let (org, run, _) = setup(&store, &[("any", &[]), ("gpu", &["linux", "gpu"])]).await;
    let (_, plain) = store
        .register_runner(b"token", runner("plain", &["linux"], b"c1"))
        .await
        .unwrap()
        .unwrap();
    let (_, gpu) = store
        .register_runner(b"token", runner("gpu", &["linux", "gpu"], b"c2"))
        .await
        .unwrap()
        .unwrap();

    // The plain runner can only take the job without labels.
    let (first, first_run, lease) = dispatch(&store, org, plain, &["linux"]).await.unwrap();
    assert_eq!(first_run, run);
    assert_eq!(lease, 1);
    assert!(dispatch(&store, org, plain, &["linux"]).await.is_none());
    // The gpu runner gets the other one, never the one already assigned.
    let (second, _, _) = dispatch(&store, org, gpu, &["linux", "gpu"]).await.unwrap();
    assert_ne!(first, second);
    assert!(
        dispatch(&store, org, gpu, &["linux", "gpu"])
            .await
            .is_none()
    );

    let leased = store.leased_jobs(org, plain).await.unwrap();
    assert_eq!(leased.len(), 1);
    assert_eq!(
        (leased[0].job, leased[0].status.as_str()),
        (first, "assigned")
    );
    let l = store.job_lease(org, first).await.unwrap().unwrap();
    assert_eq!((l.attempt, l.runner), (1, Some(plain)));
}

#[tokio::test]
async fn renewing_starts_the_job_and_stale_leases_are_fenced() {
    let Some(store) = database().await else {
        return;
    };
    let (org, run, _) = setup(&store, &[("a", &[])]).await;
    let (_, r) = store
        .register_runner(b"token", runner("r", &[], b"c1"))
        .await
        .unwrap()
        .unwrap();
    let (job, _, lease) = dispatch(&store, org, r, &[]).await.unwrap();

    // A Sync that lists the job renews it and marks it running.
    let renewed = store
        .renew_lease(org, Some(r), job, lease, TTL)
        .await
        .unwrap()
        .unwrap();
    assert!(!renewed.cancelled);
    assert_eq!(
        store.job_lease(org, job).await.unwrap().unwrap().status,
        JobStatus::Running
    );
    assert!(
        store
            .renew_lease(org, Some(r), job, lease + 1, TTL)
            .await
            .unwrap()
            .is_none(),
        "a lease the runner doesn't hold isn't renewed"
    );

    // Completing with a stale lease changes nothing; the right one ends it.
    let mut tx = store.begin(org).await.unwrap();
    tx.lock_run(run).await.unwrap();
    assert!(
        !tx.finish_leased_job(job, r, lease + 1, &Ending::success(), false)
            .await
            .unwrap()
    );
    assert!(
        tx.finish_leased_job(job, r, lease, &Ending::success(), false)
            .await
            .unwrap()
    );
    tx.put_files(
        job,
        &[JobFile {
            blob_key: "k".into(),
            size: 3,
            sha256: "abc".into(),
        }],
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let l = store.job_lease(org, job).await.unwrap().unwrap();
    assert_eq!(
        (l.status.as_str(), l.result.map(|v| v.as_str())),
        ("ended", Some("success"))
    );
    // The attempt was recorded, started and closed.
    let attempts = store.job_attempts(org, job).await.unwrap();
    assert_eq!(attempts.len(), 1);
    let a = &attempts[0];
    assert_eq!(
        (
            a.attempt,
            a.run_attempt,
            a.runner_id,
            a.result.map(|v| v.as_str())
        ),
        (1, 1, Some(r), Some("success"))
    );
    assert!(a.started_at.is_some() && a.finished_at.is_some());
    assert!(
        store
            .renew_lease(org, Some(r), job, lease, TTL)
            .await
            .unwrap()
            .is_none(),
        "a finished job's lease is gone"
    );
}

/// Dispatches the job, optionally starts it (a renewal), then releases it.
async fn lose(store: &Store, org: OrgId, run: Uuid, r: Uuid, start: bool) -> (Uuid, Released) {
    let (job, _, lease) = dispatch(store, org, r, &[]).await.unwrap();
    if start {
        store
            .renew_lease(org, Some(r), job, lease, TTL)
            .await
            .unwrap()
            .unwrap();
    }
    let mut tx = store.begin(org).await.unwrap();
    tx.lock_run(run).await.unwrap();
    // A stale lease releases nothing.
    assert_eq!(
        tx.release_job(job, lease - 1, "gone", |_, _| AfterFailure::FAIL)
            .await
            .unwrap(),
        Released::Stale
    );
    let released = tx
        .release_job(job, lease, "gone", |_, _| AfterFailure::FAIL)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    (job, released)
}

#[tokio::test]
async fn started_attempts_count_against_the_retry_limit() {
    let Some(store) = database().await else {
        return;
    };
    let (org, run, _) = setup(&store, &[("a", &[])]).await;
    let (_, r) = store
        .register_runner(b"token", runner("r", &[], b"c1"))
        .await
        .unwrap()
        .unwrap();
    // An assignment that never started is free: it doesn't count.
    let (job, released) = lose(&store, org, run, r, false).await;
    assert_eq!(released, Released::Requeued);
    // max_attempts is 3: two started attempts requeue, the third ends it.
    for n in 1..=3 {
        let (_, released) = lose(&store, org, run, r, true).await;
        if n < 3 {
            assert_eq!(released, Released::Requeued);
        } else {
            assert_eq!(
                released,
                Released::Ended(Ending::new(ReasonCode::RunnerLost, "gone, 3 times"))
            );
        }
    }
    assert!(dispatch(&store, org, r, &[]).await.is_none());
    let l = store.job_lease(org, job).await.unwrap().unwrap();
    assert_eq!(
        (l.attempt, l.result.map(|v| v.as_str())),
        (4, Some("error"))
    );
    // Every attempt kept its row, each ended as lost.
    let attempts = store.job_attempts(org, job).await.unwrap();
    let started: Vec<bool> = attempts.iter().map(|a| a.started_at.is_some()).collect();
    assert_eq!(started, [false, true, true, true]);
    assert!(attempts.iter().all(
        |a| a.reason_code.map(|v| v.as_str()) == Some("runner_lost") && a.finished_at.is_some()
    ));
}

#[tokio::test]
async fn attempts_a_retry_rule_ran_again_dont_count_against_lost_runners() {
    let Some(store) = database().await else {
        return;
    };
    let (org, run, _) = setup(&store, &[("a", &[])]).await;
    let (_, r) = store
        .register_runner(b"token", runner("r", &[], b"c1"))
        .await
        .unwrap()
        .unwrap();
    // `retry: 2` uses two started attempts.
    for _ in 0..2 {
        let (job, _, lease) = dispatch(&store, org, r, &[]).await.unwrap();
        store
            .renew_lease(org, Some(r), job, lease, TTL)
            .await
            .unwrap()
            .unwrap();
        let mut tx = store.begin(org).await.unwrap();
        tx.lock_run(run).await.unwrap();
        let failed = Ending::new(ReasonCode::Script, "make failed");
        assert!(
            tx.retry_leased_job(job, r, lease, &failed, 0)
                .await
                .unwrap()
        );
        tx.commit().await.unwrap();
    }
    // Then the runner is lost, three times: max_attempts (3) counts only
    // those.
    for n in 1..=3 {
        let (_, released) = lose(&store, org, run, r, true).await;
        if n < 3 {
            assert_eq!(released, Released::Requeued, "lost {n}");
        } else {
            assert_eq!(
                released,
                Released::Ended(Ending::new(ReasonCode::RunnerLost, "gone, 3 times"))
            );
        }
    }
}

#[tokio::test]
async fn assignments_that_never_start_are_capped() {
    let Some(store) = database().await else {
        return;
    };
    let (org, run, _) = setup(&store, &[("a", &[])]).await;
    let (_, r) = store
        .register_runner(b"token", runner("r", &[], b"c1"))
        .await
        .unwrap()
        .unwrap();
    for n in 1..=MAX_UNSTARTED {
        let (_, released) = lose(&store, org, run, r, false).await;
        if n < MAX_UNSTARTED {
            assert_eq!(released, Released::Requeued, "assignment {n}");
        } else {
            let Released::Ended(end) = released else {
                panic!("{released:?}")
            };
            assert_eq!(
                (end.result.as_str(), end.code.map(|v| v.as_str())),
                ("error", Some("runner_error"))
            );
        }
    }
}

#[tokio::test]
async fn a_canceling_job_that_loses_its_runner_ends_cancelled() {
    let Some(store) = database().await else {
        return;
    };
    let (org, run, _) = setup(&store, &[("a", &[])]).await;
    let (_, r) = store
        .register_runner(b"token", runner("r", &[], b"c1"))
        .await
        .unwrap()
        .unwrap();
    let (job, _, lease) = dispatch(&store, org, r, &[]).await.unwrap();
    let mut tx = store.begin(org).await.unwrap();
    tx.lock_run(run).await.unwrap();
    tx.set_canceling(
        job,
        &hod_store::Ending::new(hod_api::ReasonCode::Cancelled, "the run was cancelled"),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    // A canceling job's renewals tell the runner to stop it.
    let renewed = store
        .renew_lease(org, Some(r), job, lease, TTL)
        .await
        .unwrap()
        .unwrap();
    assert!(renewed.cancelled);
    assert_eq!(
        store.leased_jobs(org, r).await.unwrap()[0].status,
        JobStatus::Canceling
    );

    let mut tx = store.begin(org).await.unwrap();
    tx.lock_run(run).await.unwrap();
    let Released::Ended(end) = tx
        .release_job(job, lease, "gone", |_, _| AfterFailure::FAIL)
        .await
        .unwrap()
    else {
        panic!("a canceling job is never requeued")
    };
    tx.commit().await.unwrap();
    assert_eq!(
        (end.result.as_str(), end.code.map(|v| v.as_str())),
        ("cancelled", Some("cancelled"))
    );
    let a = store.job_attempts(org, job).await.unwrap();
    assert_eq!(a[0].result.map(|v| v.as_str()), Some("cancelled"));
}

#[tokio::test]
async fn unseen_runners_go_offline_then_gone_and_stuck_jobs_expire() {
    let Some(store) = database().await else {
        return;
    };
    let (org, run, jobs) = setup(&store, &[("gpu", &["gpu"])]).await;
    let (_, r) = store
        .register_runner(b"token", runner("r", &["linux"], b"c1"))
        .await
        .unwrap()
        .unwrap();
    let (_, e) = store
        .register_runner(
            b"token",
            NewRunner {
                ephemeral: true,
                ..runner("e", &["arm"], b"c2")
            },
        )
        .await
        .unwrap()
        .unwrap();
    let want = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let covers = |l: &'static [&'static str]| {
        let store = &store;
        async move {
            store
                .online_runner_covers(
                    org,
                    &want(l),
                    &[],
                    hod_store::RunnerTrust::Protected,
                    OFFLINE,
                )
                .await
                .unwrap()
        }
    };
    let seen = |id: Uuid, ago: &'static str| {
        let store = &store;
        async move {
            sqlx::query("UPDATE runners SET last_seen_at = now() - $2::interval WHERE id = $1")
                .bind(id)
                .bind(ago)
                .execute(store.pool())
                .await
                .unwrap();
        }
    };
    let status = |id: Uuid| {
        let store = &store;
        async move {
            store
                .list_runners(org, OFFLINE)
                .await
                .unwrap()
                .into_iter()
                .find(|x| x.id == id)
                .map(|x| x.status)
        }
    };
    assert!(covers(&["linux"]).await);
    assert!(!covers(&["gpu"]).await);
    assert_eq!(status(r).await.as_deref(), Some("online"));

    // Seen just now: nothing changes.
    assert_eq!(store.mark_gone_runners(OFFLINE, FORGET).await.unwrap(), 0);

    // Unseen for 2 hours: the persistent runner is offline, takes no jobs,
    // and keeps its key; the ephemeral one is gone.
    seen(r, "2 hours").await;
    seen(e, "2 hours").await;
    assert_eq!(store.mark_gone_runners(OFFLINE, FORGET).await.unwrap(), 1);
    assert_eq!(status(r).await.as_deref(), Some("offline"));
    assert_eq!(status(e).await.as_deref(), Some("gone"));
    assert!(!covers(&["linux"]).await);
    assert!(store.runner_key(r).await.unwrap().is_some());
    assert!(store.runner_key(e).await.unwrap().is_none());
    // Online again once it connects.
    seen(r, "0 seconds").await;
    assert_eq!(status(r).await.as_deref(), Some("online"));
    assert!(covers(&["linux"]).await);

    // Unseen for longer than FORGET: gone, its key refused.
    seen(r, "2 days").await;
    assert_eq!(store.mark_gone_runners(OFFLINE, FORGET).await.unwrap(), 1);
    assert!(store.runner_key(r).await.unwrap().is_none());
    assert!(store.runner_by_access_token(b"c1").await.unwrap().is_none());
    assert!(!covers(&["linux"]).await);

    // The gpu job waits; once past the queue timeout, it ends as no_runner.
    let timeout = Duration::from_secs(3600);
    assert!(store.expired_queued(timeout, 10).await.unwrap().is_empty());
    sqlx::query("UPDATE jobs SET queued_at = now() - interval '2 hours' WHERE id = $1")
        .bind(jobs[0])
        .execute(store.pool())
        .await
        .unwrap();
    let stuck = store.expired_queued(timeout, 10).await.unwrap();
    assert_eq!(stuck.len(), 1);
    assert_eq!((stuck[0].job, stuck[0].run), (jobs[0], run));
    let mut tx = store.begin(org).await.unwrap();
    tx.lock_run(run).await.unwrap();
    assert!(
        tx.expire_queued_job(jobs[0], timeout, |_| false)
            .await
            .unwrap()
    );
    assert!(
        !tx.expire_queued_job(jobs[0], timeout, |_| false)
            .await
            .unwrap()
    );
    tx.commit().await.unwrap();
    let (_, js) = store.get_run(org, run).await.unwrap().unwrap();
    assert_eq!(
        (
            js[0].status.as_str(),
            js[0].result.map(|v| v.as_str()),
            js[0].reason_code.map(|v| v.as_str()),
            js[0].reason.as_str()
        ),
        (
            "ended",
            Some("error"),
            Some("no_runner"),
            "no runner took the job within 1h"
        )
    );
}

#[tokio::test]
async fn expired_leases_are_found_and_steps_recorded() {
    let Some(store) = database().await else {
        return;
    };
    let (org, _, _) = setup(&store, &[("a", &[])]).await;
    let (_, r) = store
        .register_runner(b"token", runner("r", &[], b"c1"))
        .await
        .unwrap()
        .unwrap();
    let (job, _, lease) = dispatch(&store, org, r, &[]).await.unwrap();
    assert!(store.expired_leases(10).await.unwrap().is_empty());
    store
        .renew_lease(org, Some(r), job, lease, Duration::ZERO)
        .await
        .unwrap()
        .unwrap();
    let expired = store.expired_leases(10).await.unwrap();
    assert_eq!(expired.len(), 1);
    assert_eq!((expired[0].org, expired[0].job), (org, job));

    let now = sqlx::types::time::OffsetDateTime::now_utc();
    let started = Event::StepStarted {
        idx: 0,
        name: "build",
        at: now,
    };
    store
        .store_events(
            org,
            job,
            1,
            &[(1, started.clone())],
            hod_store::logs::DEFAULT_LOG_LIMIT,
            &hod_store::rows::Models::default(),
        )
        .await
        .unwrap()
        .unwrap();
    // A retried report is harmless.
    store
        .store_events(
            org,
            job,
            1,
            &[(1, started)],
            hod_store::logs::DEFAULT_LOG_LIMIT,
            &hod_store::rows::Models::default(),
        )
        .await
        .unwrap()
        .unwrap();
    let finished = |idx, name, outcome, exit_code, reason| Event::StepFinished {
        idx,
        name,
        outcome,
        allowed: false,
        exit_code,
        reason,
        duration_ms: 42,
    };
    store
        .store_events(
            org,
            job,
            1,
            &[
                (2, finished(0, "build", "success", Some(0), "")),
                (3, finished(1, "test", "skipped", None, "if: false")),
            ],
            hod_store::logs::DEFAULT_LOG_LIMIT,
            &hod_store::rows::Models::default(),
        )
        .await
        .unwrap()
        .unwrap();
    let steps = store.job_steps(org, job, 1).await.unwrap();
    assert_eq!(steps.len(), 2, "{steps:?}");
}

#[tokio::test]
async fn log_chunks_are_stored_once_and_archived() {
    let Some(store) = database().await else {
        return;
    };
    let (org, run, _) = setup(&store, &[("a", &[])]).await;
    let (_, r) = store
        .register_runner(b"token", runner("r", &[], b"c1"))
        .await
        .unwrap()
        .unwrap();
    let (job, _, lease) = dispatch(&store, org, r, &[]).await.unwrap();
    let now = sqlx::types::time::OffsetDateTime::now_utc();
    let log = |offset, data| Event::Log {
        offset,
        data,
        at: now,
        step: None,
        hod: false,
    };

    let s = store
        .store_events(
            org,
            job,
            1,
            &[
                (1, log(0, b"setup\n".as_slice())),
                (
                    2,
                    Event::StepStarted {
                        idx: 0,
                        name: "build",
                        at: now,
                    },
                ),
                (3, log(6, b"hello ")),
            ],
            hod_store::logs::DEFAULT_LOG_LIMIT,
            &hod_store::rows::Models::default(),
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(s.events_seq, 3);
    let c = s.appended.unwrap();
    assert_eq!(
        (c.offset, c.data.as_slice()),
        (0, b"setup\nhello ".as_slice())
    );
    assert_eq!(store.job_steps(org, job, 1).await.unwrap()[0].name, "build");

    // A retried batch, overlapping the next one: only new bytes and events.
    let s = store
        .store_events(
            org,
            job,
            1,
            &[(3, log(6, b"hello ")), (4, log(6, b"hello world\n"))],
            hod_store::logs::DEFAULT_LOG_LIMIT,
            &hod_store::rows::Models::default(),
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(s.events_seq, 4);
    let c = s.appended.unwrap();
    assert_eq!((c.offset, c.data.as_slice()), (12, b"world\n".as_slice()));
    let again = store
        .store_events(
            org,
            job,
            1,
            &[(4, log(6, b"hello world\n"))],
            hod_store::logs::DEFAULT_LOG_LIMIT,
            &hod_store::rows::Models::default(),
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!((again.events_seq, again.appended), (4, None));

    assert_eq!(
        store.read_log(org, job, 1, 0).await.unwrap(),
        b"setup\nhello world\n"
    );
    assert_eq!(
        store.read_log(org, job, 1, 8).await.unwrap(),
        b"llo world\n"
    );
    assert_eq!(store.read_log(org, job, 1, 99).await.unwrap(), b"");
    let state = store.log_state(org, job, 1).await.unwrap().unwrap();
    assert_eq!((state.len, state.ended, state.stored), (18, false, false));
    assert!(
        store
            .unarchived_logs(Duration::ZERO, 10)
            .await
            .unwrap()
            .is_empty()
    );

    // The attempt ends; its log waits for archiving.
    let mut tx = store.begin(org).await.unwrap();
    tx.lock_run(run).await.unwrap();
    tx.release_job(job, lease, "test", |_, _| AfterFailure::FAIL)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert!(store.log_state(org, job, 1).await.unwrap().unwrap().ended);
    assert!(
        store
            .unarchived_logs(Duration::ZERO, 10)
            .await
            .unwrap()
            .contains(&(org, job, 1))
    );
    store.mark_log_stored(org, job, 1).await.unwrap();
    assert!(
        store
            .unarchived_logs(Duration::ZERO, 10)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(store.read_log(org, job, 1, 0).await.unwrap(), b"");
    let state = store.log_state(org, job, 1).await.unwrap().unwrap();
    assert_eq!((state.len, state.stored), (18, true));
    // Late events change nothing once the log is archived.
    assert!(
        store
            .store_events(
                org,
                job,
                1,
                &[(5, log(18, b"late"))],
                hod_store::logs::DEFAULT_LOG_LIMIT,
                &hod_store::rows::Models::default()
            )
            .await
            .unwrap()
            .is_none()
    );
    assert!(store.log_state(org, job, 2).await.unwrap().is_none());
}

#[tokio::test]
async fn services_and_their_logs_are_stored_per_service() {
    let Some(store) = database().await else {
        return;
    };
    let (org, _, _) = setup(&store, &[("a", &[])]).await;
    let (_, r) = store
        .register_runner(b"token", runner("r", &[], b"c1"))
        .await
        .unwrap()
        .unwrap();
    let (job, _, _) = dispatch(&store, org, r, &[]).await.unwrap();
    let now = sqlx::types::time::OffsetDateTime::now_utc();
    let log = |service, offset, data| Event::ServiceLog {
        service,
        offset,
        data,
        at: now,
    };
    let s = store
        .store_events(
            org,
            job,
            1,
            &[
                (1, log("redis", 0, b"starting\n".as_slice())),
                (2, log("db", 0, b"init\n")),
                (
                    3,
                    Event::ServiceReady {
                        service: "redis",
                        image: "redis:7",
                        at: now,
                    },
                ),
                (
                    4,
                    Event::Log {
                        offset: 0,
                        data: b"job\n",
                        at: now,
                        step: None,
                        hod: false,
                    },
                ),
                (5, log("redis", 9, b"ready\n")),
            ],
            hod_store::logs::DEFAULT_LOG_LIMIT,
            &hod_store::rows::Models::default(),
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(s.appended.unwrap().data, b"job\n");
    let appended: Vec<(&str, &[u8])> = s
        .services_appended
        .iter()
        .map(|(n, c)| (n.as_str(), c.data.as_slice()))
        .collect();
    assert_eq!(
        appended,
        [
            ("redis", b"starting\nready\n".as_slice()),
            ("db", b"init\n".as_slice())
        ]
    );
    // A retried batch adds nothing; an overlapping chunk only new bytes.
    let s = store
        .store_events(
            org,
            job,
            1,
            &[
                (5, log("redis", 9, b"ready\n")),
                (6, log("redis", 9, b"ready\nmore\n")),
                (
                    7,
                    Event::ServiceExited {
                        service: "db",
                        code: 3,
                        at: now,
                    },
                ),
            ],
            hod_store::logs::DEFAULT_LOG_LIMIT,
            &hod_store::rows::Models::default(),
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(s.services_appended[0].1.data, b"more\n");
    assert_eq!(
        store
            .read_service_log(org, job, 1, "redis", 0)
            .await
            .unwrap(),
        b"starting\nready\nmore\n"
    );
    assert_eq!(
        store
            .read_service_log(org, job, 1, "redis", 9)
            .await
            .unwrap(),
        b"ready\nmore\n"
    );
    assert_eq!(store.read_log(org, job, 1, 0).await.unwrap(), b"job\n");
    // An offset past i64 doesn't wrap around to the start.
    assert_eq!(
        store
            .read_service_log(org, job, 1, "redis", u64::MAX)
            .await
            .unwrap(),
        b""
    );
    assert_eq!(store.read_log(org, job, 1, u64::MAX).await.unwrap(), b"");
    let services = store.job_services(org, job, 1).await.unwrap();
    let summary: Vec<(&str, &str, &str, Option<i32>)> = services
        .iter()
        .map(|s| {
            (
                s.name.as_str(),
                s.image.as_str(),
                s.status.as_str(),
                s.exit_code,
            )
        })
        .collect();
    assert_eq!(
        summary,
        [
            ("redis", "redis:7", "ready", None),
            ("db", "", "exited", Some(3))
        ]
    );
    let state = store
        .service_log_state(org, job, 1, "redis")
        .await
        .unwrap()
        .unwrap();
    assert_eq!((state.len, state.stored), (20, false));
    assert!(
        store
            .service_log_state(org, job, 1, "nope")
            .await
            .unwrap()
            .is_none()
    );
    store.mark_log_stored(org, job, 1).await.unwrap();
    assert_eq!(
        store
            .read_service_log(org, job, 1, "redis", 0)
            .await
            .unwrap(),
        b""
    );
    assert!(
        store
            .service_log_state(org, job, 1, "redis")
            .await
            .unwrap()
            .unwrap()
            .stored
    );
}

/// The lease's row version (`xmin`): it changes with every write.
async fn lease_version(store: &Store, job: Uuid) -> String {
    sqlx::query_scalar("SELECT xmin::text FROM job_leases WHERE job_id = $1")
        .bind(job)
        .fetch_one(store.pool())
        .await
        .unwrap()
}

#[tokio::test]
async fn lazy_renewals_write_only_when_half_the_lease_is_gone() {
    let Some(store) = database().await else {
        return;
    };
    let (org, _, _) = setup(&store, &[("a", &[])]).await;
    let (_, r) = store
        .register_runner(b"token", runner("r", &[], b"c1"))
        .await
        .unwrap()
        .unwrap();
    let (job, _, lease) = dispatch(&store, org, r, &[]).await.unwrap();

    // The first renewal starts the job, lazily or not.
    let first = store
        .renew_lease_lazily(org, Some(r), job, lease, TTL)
        .await
        .unwrap()
        .unwrap();
    assert!(first.started);
    let v = lease_version(&store, job).await;

    // Plenty of the lease is left: checked, not written.
    let again = store
        .renew_lease_lazily(org, Some(r), job, lease, TTL)
        .await
        .unwrap()
        .unwrap();
    assert!(!again.started && !again.cancelled);
    assert_eq!(lease_version(&store, job).await, v);
    assert!(
        store
            .renew_lease_lazily(org, Some(r), job, lease + 1, TTL)
            .await
            .unwrap()
            .is_none(),
        "a lazy renewal still fences stale leases"
    );

    // A Sync's renewal always writes.
    store
        .renew_lease(org, Some(r), job, lease, TTL)
        .await
        .unwrap()
        .unwrap();
    assert_ne!(lease_version(&store, job).await, v);

    // With less than half left, a lazy renewal writes too.
    sqlx::query("UPDATE job_leases SET expires_at = now() + interval '10 seconds'")
        .execute(store.pool())
        .await
        .unwrap();
    let v = lease_version(&store, job).await;
    store
        .renew_lease_lazily(org, Some(r), job, lease, TTL)
        .await
        .unwrap()
        .unwrap();
    assert_ne!(lease_version(&store, job).await, v);
}

#[tokio::test]
async fn deleting_a_run_or_a_runner_cascades() {
    let Some(store) = database().await else {
        return;
    };
    let (org, run, _) = setup(&store, &[("a", &[])]).await;
    let (_, r) = store
        .register_runner(b"token", runner("r", &[], b"c1"))
        .await
        .unwrap()
        .unwrap();
    let (job, _, lease) = dispatch(&store, org, r, &[]).await.unwrap();
    store
        .renew_lease(org, Some(r), job, lease, TTL)
        .await
        .unwrap()
        .unwrap();
    store
        .put_job_token(org, job, lease, b"jt", None)
        .await
        .unwrap();
    let count = |table: &'static str| {
        let store = store.clone();
        async move {
            // Table names from this test only.
            sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(format!(
                "SELECT count(*) FROM {table}"
            )))
            .fetch_one(store.pool())
            .await
            .unwrap()
        }
    };

    // A runner holding a lease can't be deleted.
    assert!(
        sqlx::query("DELETE FROM runners WHERE id = $1")
            .bind(r)
            .execute(store.pool())
            .await
            .is_err()
    );

    // Once the job ends, deleting the runner keeps the attempt, without it.
    let mut tx = store.begin(org).await.unwrap();
    tx.lock_run(run).await.unwrap();
    assert!(
        tx.finish_leased_job(job, r, lease, &Ending::success(), false)
            .await
            .unwrap()
    );
    tx.commit().await.unwrap();
    assert_eq!(count("job_leases").await, 0);
    sqlx::query("DELETE FROM runners WHERE id = $1")
        .bind(r)
        .execute(store.pool())
        .await
        .unwrap();
    assert_eq!(count("runner_access_tokens").await, 0);
    let attempts = store.job_attempts(org, job).await.unwrap();
    assert_eq!(attempts.len(), 1);
    assert_eq!(attempts[0].runner_id, None);

    // Deleting the run deletes everything under it.
    sqlx::query("DELETE FROM runs WHERE id = $1")
        .bind(run)
        .execute(store.pool())
        .await
        .unwrap();
    for table in ["jobs", "job_attempts", "job_tokens", "steps", "log_chunks"] {
        assert_eq!(count(table).await, 0, "{table}");
    }
}

#[tokio::test]
async fn a_job_cancelled_before_its_first_renewal_still_starts() {
    let Some(store) = database().await else {
        return;
    };
    let (org, run, _) = setup(&store, &[("a", &[])]).await;
    let (_, r) = store
        .register_runner(b"token", runner("r", &[], b"c1"))
        .await
        .unwrap()
        .unwrap();
    let (job, _, lease) = dispatch(&store, org, r, &[]).await.unwrap();
    let mut tx = store.begin(org).await.unwrap();
    tx.lock_run(run).await.unwrap();
    tx.set_canceling(
        job,
        &Ending::new(ReasonCode::Cancelled, "the run was cancelled"),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();

    // The runner has it: it is told to stop, and the job and its attempt
    // have started, though the job stays canceling.
    let renewed = store
        .renew_lease(org, Some(r), job, lease, TTL)
        .await
        .unwrap()
        .unwrap();
    assert!(renewed.cancelled && !renewed.started);
    let mut tx = store.begin(org).await.unwrap();
    let j = tx
        .jobs(run)
        .await
        .unwrap()
        .into_iter()
        .find(|j| j.id == job)
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(j.status, JobStatus::Canceling);
    assert!(j.started_at.is_some());
    assert!(
        store.job_attempts(org, job).await.unwrap()[0]
            .started_at
            .is_some()
    );
}

#[tokio::test]
async fn a_guards_report_is_stored_per_attempt() {
    use hod_store::guards::GuardHost;
    let Some(store) = database().await else {
        return;
    };
    let (org, _, _) = setup(&store, &[("a", &[])]).await;
    let (_, r) = store
        .register_runner(b"token", runner("r", &[], b"c1"))
        .await
        .unwrap()
        .unwrap();
    let (job, _, _) = dispatch(&store, org, r, &[]).await.unwrap();
    let host = |step, name: &str, verdict: &str| GuardHost {
        origin: "hod/egress-guard@v1".into(),
        mode: "block".into(),
        step,
        name: name.into(),
        address: "10.0.0.1".into(),
        port: 443,
        protocol: "tcp".into(),
        verdict: verdict.into(),
        count: 2,
    };
    let hosts = vec![host(1, "a.test", "allowed"), host(2, "b.test", "blocked")];
    store.set_guard_hosts(org, job, 1, &hosts).await.unwrap();
    assert_eq!(store.guard_hosts(org, job, 1).await.unwrap(), hosts);
    // Sent again, it replaces what was there.
    store
        .set_guard_hosts(org, job, 1, &hosts[..1])
        .await
        .unwrap();
    assert_eq!(store.guard_hosts(org, job, 1).await.unwrap(), hosts[..1]);
    assert!(store.guard_hosts(org, job, 2).await.unwrap().is_empty());
}

#[tokio::test]
async fn runners_take_only_the_jobs_of_their_trust() {
    let Some(store) = database().await else {
        return;
    };
    let (org, _, jobs) = setup(&store, &[("main", &[]), ("pr", &[])]).await;
    // A pull request's job (KIL-198).
    sqlx::query("UPDATE jobs SET protected = false WHERE id = $1")
        .bind(jobs[1])
        .execute(store.pool())
        .await
        .unwrap();
    store
        .create_registration_token(
            org,
            "untrusted",
            hod_store::RunnerTrust::Unprotected,
            b"untrusted",
            false,
            None,
        )
        .await
        .unwrap();
    store
        .register_runner(b"untrusted", runner("u", &[], b"cu"))
        .await
        .unwrap()
        .unwrap();
    let (_, u) = store.runner_by_access_token(b"cu").await.unwrap().unwrap();
    assert_eq!(u.trust, hod_store::RunnerTrust::Unprotected);
    assert_eq!(u.pool, "untrusted");

    let candidates = |trust| {
        let store = &store;
        async move {
            store
                .queued_candidates(org, &[], &[], trust, 10)
                .await
                .unwrap()
                .into_iter()
                .map(|c| c.job.job)
                .collect::<Vec<_>>()
        }
    };
    assert_eq!(
        candidates(hod_store::RunnerTrust::Protected).await,
        [jobs[0]]
    );
    assert_eq!(
        candidates(hod_store::RunnerTrust::Unprotected).await,
        [jobs[1]]
    );
    // Only an unprotected runner is online.
    assert!(
        store
            .online_runner_covers(org, &[], &[], hod_store::RunnerTrust::Unprotected, OFFLINE)
            .await
            .unwrap()
    );
    assert!(
        !store
            .online_runner_covers(org, &[], &[], hod_store::RunnerTrust::Protected, OFFLINE)
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn a_configured_token_must_not_be_an_api_token_of_another_trust() {
    let Some(store) = database().await else {
        return;
    };
    let org = store.ensure_org("acme").await.unwrap();
    store
        .create_registration_token(
            org,
            "default",
            hod_store::RunnerTrust::Protected,
            b"shared",
            false,
            None,
        )
        .await
        .unwrap();
    let configure = |trust| {
        let store = &store;
        async move {
            store
                .set_registration_tokens(
                    org,
                    &[hod_store::ConfiguredToken {
                        pool: "default",
                        trust,
                        token_hash: b"shared",
                    }],
                )
                .await
        }
    };
    // Its runners would be protected, whatever the configuration says.
    assert!(matches!(
        configure(hod_store::RunnerTrust::Unprotected).await,
        Err(hod_store::Error::TokenConflict(_))
    ));
    configure(hod_store::RunnerTrust::Protected).await.unwrap();
}
