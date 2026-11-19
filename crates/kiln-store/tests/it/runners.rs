//! Runners and leases against a real Postgres (kiln_store::testing):
//! registration, dispatch, renewal, fencing and releasing jobs. Skipped when
//! no Postgres is available.

use std::time::Duration;

use kiln_store::runners::{Output, Released};
use kiln_store::testing::database;
use kiln_store::{NewJob, NewRun, NewRunner, OrgId, Store};
use uuid::Uuid;

const TTL: Duration = Duration::from_secs(60);

fn runner(name: &str, labels: &[&str], credential: &[u8]) -> NewRunner {
    NewRunner {
        name: name.into(),
        labels: labels.iter().map(|l| l.to_string()).collect(),
        capabilities: vec![],
        os: "linux".into(),
        arch: "amd64".into(),
        version: "0.0.0".into(),
        slots: 1,
        credential_hash: credential.to_vec(),
        credential_ttl: Duration::from_secs(3600),
    }
}

/// An org with a registration token `b"token"`, and a run whose jobs (name,
/// runs-on) are all queued.
async fn setup(store: &Store, jobs: &[(&str, &[&str])]) -> (OrgId, Uuid, Vec<Uuid>) {
    let org = store.ensure_org("acme").await.unwrap();
    store
        .set_registration_token(org, "default", b"token")
        .await
        .unwrap();
    let project = store
        .ensure_project(org, "https://x.test/app", "app", "main")
        .await
        .unwrap();
    let mut tx = store.begin(org).await.unwrap();
    let (run, _) = tx
        .create_run(NewRun {
            project_id: project.id,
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
                })
                .collect(),
        })
        .await
        .unwrap();
    let ids: Vec<Uuid> = tx.jobs(run).await.unwrap().iter().map(|j| j.id).collect();
    for id in &ids {
        tx.set_job_status(*id, "queued", "").await.unwrap();
    }
    tx.commit().await.unwrap();
    (org, run, ids)
}

/// Claims the first candidate for `runner`, as the scheduler does.
async fn dispatch(
    store: &Store,
    org: OrgId,
    runner: Uuid,
    labels: &[&str],
) -> Option<(Uuid, Uuid, i64)> {
    let labels: Vec<String> = labels.iter().map(|l| l.to_string()).collect();
    for c in store
        .queued_candidates(org, &labels, &[], 10)
        .await
        .unwrap()
    {
        let mut tx = store.begin(org).await.unwrap();
        if !tx.try_lock_run(c.run).await.unwrap() {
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
    let (found_org, found) = store.runner_by_credential(b"c1").await.unwrap().unwrap();
    assert_eq!((found_org, found.id), (org, id));
    assert_eq!(found.labels, ["linux"]);
    assert!(store.runner_by_credential(b"nope").await.unwrap().is_none());

    // A new configured token replaces the old one.
    store
        .set_registration_token(org, "default", b"token2")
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
        .renew_lease(org, r, job, lease, TTL)
        .await
        .unwrap()
        .unwrap();
    assert!(!renewed.cancelled);
    assert_eq!(
        store.job_lease(org, job).await.unwrap().unwrap().status,
        "running"
    );
    assert!(
        store
            .renew_lease(org, r, job, lease + 1, TTL)
            .await
            .unwrap()
            .is_none(),
        "a lease the runner doesn't hold isn't renewed"
    );

    // Completing with a stale lease changes nothing; the right one ends it.
    let mut tx = store.begin(org).await.unwrap();
    tx.lock_run(run).await.unwrap();
    assert!(
        !tx.finish_leased_job(job, r, lease + 1, "succeeded", "")
            .await
            .unwrap()
    );
    assert!(
        tx.finish_leased_job(job, r, lease, "succeeded", "")
            .await
            .unwrap()
    );
    tx.put_outputs(
        job,
        &[Output {
            blob_key: "k".into(),
            size: 3,
            sha256: "abc".into(),
        }],
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let l = store.job_lease(org, job).await.unwrap().unwrap();
    assert_eq!(l.status, "succeeded");
    assert!(
        store
            .renew_lease(org, r, job, lease, TTL)
            .await
            .unwrap()
            .is_none(),
        "a finished job's lease is gone"
    );
}

#[tokio::test]
async fn released_jobs_are_requeued_until_attempts_run_out() {
    let Some(store) = database().await else {
        return;
    };
    let (org, run, _) = setup(&store, &[("a", &[])]).await;
    let (_, r) = store
        .register_runner(b"token", runner("r", &[], b"c1"))
        .await
        .unwrap()
        .unwrap();
    // max_attempts is 3: two releases requeue, the third ends it as lost.
    for attempt in 1..=3 {
        let (job, _, lease) = dispatch(&store, org, r, &[]).await.unwrap();
        assert_eq!(
            store.job_lease(org, job).await.unwrap().unwrap().attempt,
            attempt
        );
        let mut tx = store.begin(org).await.unwrap();
        tx.lock_run(run).await.unwrap();
        // A stale lease releases nothing.
        assert_eq!(
            tx.release_job(job, lease - 1, "gone").await.unwrap(),
            Released::Stale
        );
        let want = if attempt < 3 {
            Released::Requeued
        } else {
            Released::Lost
        };
        assert_eq!(tx.release_job(job, lease, "gone").await.unwrap(), want);
        tx.commit().await.unwrap();
    }
    assert!(dispatch(&store, org, r, &[]).await.is_none());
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
        .renew_lease(org, r, job, lease, Duration::ZERO)
        .await
        .unwrap()
        .unwrap();
    let expired = store.expired_leases(10).await.unwrap();
    assert_eq!(expired.len(), 1);
    assert_eq!((expired[0].org, expired[0].job), (org, job));

    let now = sqlx::types::time::OffsetDateTime::now_utc();
    store
        .step_started(org, job, 1, 0, "build", now, 120)
        .await
        .unwrap();
    // A retried report is harmless.
    store
        .step_started(org, job, 1, 0, "build", now, 120)
        .await
        .unwrap();
    store
        .step_finished(org, job, 1, 0, "build", "success", Some(0), "", 42)
        .await
        .unwrap();
    store
        .step_finished(org, job, 1, 1, "test", "skipped", None, "if: false", 0)
        .await
        .unwrap();
}
