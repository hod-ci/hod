//! Webhook deliveries and commit statuses against a real Postgres. Skipped
//! when no Postgres is available.

use std::time::Duration;

use hod_store::testing::{database, database_with_clock};
use hod_store::{Clock, DeliveryStatus, NewDelivery, NewRun, NewStatus, OrgId, Store};
use uuid::Uuid;

fn delivery(id: &str, status: DeliveryStatus) -> NewDelivery {
    NewDelivery {
        forge: "forgejo".into(),
        delivery_id: id.into(),
        event: "push".into(),
        git_ref: "refs/heads/main".into(),
        sha: "a".repeat(40),
        body: b"{}".to_vec(),
        status,
        reason: if status == DeliveryStatus::Ignored {
            "not interesting".into()
        } else {
            String::new()
        },
    }
}

async fn run(store: &Store, org: OrgId) -> Uuid {
    let project = store
        .ensure_project(
            org,
            hod_store::RepoIdentity::Forge {
                forge: "forgejo",
                id: 1,
                name: "hod/app",
                clone_url: "https://forge.test/hod/app.git",
                project: None,
            },
            "app",
            "main",
        )
        .await
        .unwrap()
        .0;
    let mut tx = store.begin(org).await.unwrap();
    let (id, _) = tx
        .create_run(NewRun {
            project_id: project.id,
            trigger: "push".into(),
            sha: "a".repeat(40),
            git_ref: "refs/heads/main".into(),
            event: vec![],
            pipeline_ir: vec![],
            jobs: vec![],
            group: None,
            actor_user: None,
            title: String::new(),
            actor: String::new(),
        })
        .await
        .unwrap();
    tx.commit().await.unwrap();
    id
}

#[tokio::test]
async fn deliveries_are_stored_once_and_taken_in_order() {
    let clock = Clock::test();
    let Some(store) = database_with_clock(clock.clone()).await else {
        return;
    };
    let org = store.ensure_org("acme").await.unwrap();
    let (a, new) = store
        .insert_delivery(org, delivery("d-a", DeliveryStatus::Pending))
        .await
        .unwrap();
    assert!(new);
    let (again, new) = store
        .insert_delivery(org, delivery("d-a", DeliveryStatus::Pending))
        .await
        .unwrap();
    assert!(!new);
    assert_eq!(again.id, a.id);
    let (ignored, _) = store
        .insert_delivery(org, delivery("d-i", DeliveryStatus::Ignored))
        .await
        .unwrap();
    assert_eq!(ignored.status, DeliveryStatus::Ignored);
    assert!(ignored.finished_at.is_some());
    let (b, _) = store
        .insert_delivery(org, delivery("d-b", DeliveryStatus::Pending))
        .await
        .unwrap();

    // The org has deliveries due; others have none.
    assert_eq!(store.orgs_with_due_deliveries(10).await.unwrap(), vec![org]);
    let other = store.ensure_org("other").await.unwrap();
    assert!(store.next_delivery(other).await.unwrap().is_none());

    // Oldest first, counting attempts. It stays due until it is ended or
    // rescheduled.
    let first = store.next_delivery(org).await.unwrap().unwrap();
    assert_eq!((first.id, first.attempts), (a.id, 1));
    let again = store.next_delivery(org).await.unwrap().unwrap();
    assert_eq!((again.id, again.attempts), (a.id, 2));

    // One waiting to retry holds back the newer ones, so the org's runs
    // start in the order its pushes came; the org isn't listed meanwhile.
    store
        .retry_delivery(org, a.id, Duration::from_secs(60), "fetch failed")
        .await
        .unwrap();
    assert!(store.next_delivery(org).await.unwrap().is_none());
    assert!(store.orgs_with_due_deliveries(10).await.unwrap().is_empty());
    clock.advance(Duration::from_secs(59));
    assert!(store.next_delivery(org).await.unwrap().is_none());

    // Retried once due, before b.
    clock.advance(Duration::from_secs(1));
    assert_eq!(store.orgs_with_due_deliveries(10).await.unwrap(), vec![org]);
    let retried = store.next_delivery(org).await.unwrap().unwrap();
    assert_eq!((retried.id, retried.attempts), (a.id, 3));
    assert!(
        store
            .end_delivery(org, a.id, DeliveryStatus::Failed, "gave up")
            .await
            .unwrap()
    );
    assert!(
        !store
            .end_delivery(org, a.id, DeliveryStatus::Ignored, "again")
            .await
            .unwrap(),
        "only pending deliveries end"
    );
    // With a ended, b is next.
    let next = store.next_delivery(org).await.unwrap().unwrap();
    assert_eq!((next.id, next.attempts), (b.id, 1));

    // Done with a run, in the run's transaction.
    let run = run(&store, org).await;
    let mut tx = store.begin(org).await.unwrap();
    assert!(tx.delivery_done(b.id, run).await.unwrap());
    assert!(!tx.delivery_done(b.id, run).await.unwrap());
    tx.commit().await.unwrap();

    let list = store.list_deliveries(org, 10).await.unwrap();
    type Row<'a> = (&'a str, DeliveryStatus, Option<(String, i64)>);
    let got: Vec<Row> = list
        .iter()
        .map(|d| (d.delivery_id.as_str(), d.status, d.run.clone()))
        .collect();
    assert_eq!(
        got,
        [
            ("d-b", DeliveryStatus::Done, Some(("app".into(), 1))),
            ("d-i", DeliveryStatus::Ignored, None),
            ("d-a", DeliveryStatus::Failed, None),
        ]
    );
    assert_eq!(list[2].reason, "gave up");

    // Nothing is old enough to prune yet.
    assert_eq!(
        store
            .prune_deliveries(Duration::from_secs(3600))
            .await
            .unwrap(),
        0
    );
    assert_eq!(store.prune_deliveries(Duration::ZERO).await.unwrap(), 3);
}

fn status(state: &str, description: &str) -> NewStatus {
    let state = state.parse().unwrap();
    NewStatus {
        context: "hod/build".into(),
        forge: "forgejo".into(),
        forge_repo: "hod/app".into(),
        sha: "a".repeat(40),
        state,
        description: description.into(),
        target_url: "projects/app/runs/1/jobs/build".into(),
        job: "build".into(),
        attempt: 1,
        started_at: None,
        completed_at: None,
    }
}

#[tokio::test]
async fn statuses_keep_only_the_newest_version_to_send() {
    let Some(store) = database().await else {
        return;
    };
    let forgejo = ["forgejo".to_string()];
    let org = store.ensure_org("acme").await.unwrap();
    let run = run(&store, org).await;
    let set = |s: NewStatus| {
        let store = store.clone();
        async move {
            let mut tx = store.begin(org).await.unwrap();
            let changed = tx
                .set_statuses(run, std::slice::from_ref(&s))
                .await
                .unwrap();
            tx.commit().await.unwrap();
            changed
        }
    };
    assert!(set(status("pending", "queued")).await);
    assert!(!set(status("pending", "queued")).await, "unchanged");
    assert!(set(status("pending", "running")).await);

    let lease = Duration::from_secs(60);
    // Another forge's sender leaves it alone, unclaimed.
    let github = ["github".to_string()];
    assert!(
        store
            .next_statuses(10, lease, &github)
            .await
            .unwrap()
            .is_empty()
    );
    let due = store.next_statuses(10, lease, &forgejo).await.unwrap();
    assert_eq!(due.len(), 1);
    let s = &due[0];
    assert_eq!((s.version, s.sent_version), (2, 0));
    assert_eq!(s.status.description, "running");
    assert!(
        store
            .next_statuses(10, lease, &forgejo)
            .await
            .unwrap()
            .is_empty(),
        "leased"
    );

    // A change while it is being sent: no other sender takes it until the
    // first post has ended, so the older version can't land last. Then the
    // newer one is due at once.
    assert!(set(status("success", "succeeded in 3s")).await);
    assert!(
        store
            .next_statuses(10, lease, &forgejo)
            .await
            .unwrap()
            .is_empty(),
        "still claimed"
    );
    // The forge's ID for what it posted is kept, with its attempt, so the
    // next post updates it.
    assert!(
        store
            .status_sent(
                org,
                s.id,
                s.claimed_until,
                s.version,
                "",
                Some(("check-1", 1))
            )
            .await
            .unwrap()
    );
    let due = store.next_statuses(10, lease, &forgejo).await.unwrap();
    assert_eq!(due.len(), 1);
    assert_eq!(
        (due[0].version, due[0].status.state.as_str()),
        (3, "success")
    );
    assert_eq!(
        (due[0].external_id.as_str(), due[0].external_attempt),
        ("check-1", 1)
    );
    assert_eq!(due[0].run, Some(run));
    assert_eq!(due[0].status.job, "build");

    assert!(
        store
            .status_failed(org, due[0].id, due[0].claimed_until, Duration::ZERO, "502")
            .await
            .unwrap()
    );
    let again = store.next_statuses(10, lease, &forgejo).await.unwrap();
    assert_eq!(
        (again[0].attempts, again[0].last_error.as_str()),
        (1, "502")
    );
    assert!(
        store
            .status_sent(org, again[0].id, again[0].claimed_until, 3, "", None)
            .await
            .unwrap()
    );
    // A rerun's new attempt is a change, even with the same state.
    assert!(
        set(NewStatus {
            attempt: 2,
            ..status("success", "succeeded in 3s")
        })
        .await
    );
    let due = store
        .next_statuses(10, Duration::ZERO, &forgejo)
        .await
        .unwrap();
    assert_eq!(
        (due[0].status.attempt, due[0].external_attempt),
        (2, 1),
        "posted for the old attempt, kept"
    );
    assert!(
        store
            .status_sent(
                org,
                due[0].id,
                due[0].claimed_until,
                due[0].version,
                "",
                None
            )
            .await
            .unwrap()
    );
    assert!(
        store
            .next_statuses(10, Duration::ZERO, &forgejo)
            .await
            .unwrap()
            .is_empty()
    );
    let rows = store.run_statuses(org, run).await.unwrap();
    assert_eq!(
        (rows[0].version, rows[0].sent_version, rows[0].attempts),
        (4, 4, 0)
    );
}

#[tokio::test]
async fn a_status_whose_claim_ran_out_is_saved_only_by_the_new_claim() {
    let clock = Clock::test();
    let Some(store) = database_with_clock(clock.clone()).await else {
        return;
    };
    let forgejo = ["forgejo".to_string()];
    let org = store.ensure_org("acme").await.unwrap();
    let run = run(&store, org).await;
    let mut tx = store.begin(org).await.unwrap();
    tx.set_statuses(run, &[status("pending", "queued")])
        .await
        .unwrap();
    tx.commit().await.unwrap();

    // The first sender's post outlives its claim; a second sender claims
    // the row again.
    let lease = Duration::from_secs(30);
    let first = store.next_statuses(1, lease, &forgejo).await.unwrap();
    clock.advance(Duration::from_secs(31));
    let second = store.next_statuses(1, lease, &forgejo).await.unwrap();
    assert_eq!(second.len(), 1, "claimed again once the claim ran out");

    // The first sender's result changes nothing: not the forge's ID, and
    // not the claim, so no third sender takes the row meanwhile.
    let (a, b) = (&first[0], &second[0]);
    assert!(
        !store
            .status_sent(
                org,
                a.id,
                a.claimed_until,
                a.version,
                "",
                Some(("check-a", 1))
            )
            .await
            .unwrap()
    );
    assert!(
        !store
            .status_failed(org, a.id, a.claimed_until, Duration::ZERO, "timed out")
            .await
            .unwrap()
    );
    assert!(
        store
            .next_statuses(1, lease, &forgejo)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        store
            .status_sent(
                org,
                b.id,
                b.claimed_until,
                b.version,
                "",
                Some(("check-b", 1))
            )
            .await
            .unwrap()
    );
    let rows = store.run_statuses(org, run).await.unwrap();
    assert_eq!(
        (
            rows[0].sent_version,
            rows[0].external_id.as_str(),
            rows[0].attempts
        ),
        (1, "check-b", 0)
    );
}
