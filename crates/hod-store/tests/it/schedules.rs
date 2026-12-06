//! Schedules and their fires (design/scheduling.md).

use std::time::Duration;

use hod_store::schedules::{FireStatus, NewSchedule, Overlap, ScheduleSpec};
use hod_store::testing::database;
use hod_store::{NewRun, OrgId, Store};
use time::OffsetDateTime;
use time::macros::datetime;
use uuid::Uuid;

const T0: OffsetDateTime = datetime!(2026-12-01 03:00 UTC);

fn spec() -> ScheduleSpec {
    ScheduleSpec {
        cron: "0 3 * * *".into(),
        timezone: "UTC".into(),
        branch: String::new(),
        overlap: Overlap::Skip,
        catch_up: Duration::from_secs(3600),
        only_if_changed: false,
    }
}

async fn setup(store: &Store) -> (OrgId, Uuid) {
    let org = store.ensure_org("acme").await.unwrap();
    let project = store
        .ensure_project(
            org,
            hod_store::RepoIdentity::Url("https://git.test/acme/app"),
            "app",
            "main",
        )
        .await
        .unwrap()
        .0;
    let id = store
        .create_schedule(
            org,
            NewSchedule {
                project_id: project.id,
                name: "nightly".into(),
                spec: spec(),
                next_fire_at: T0,
                created_by: "admin".into(),
            },
        )
        .await
        .unwrap()
        .unwrap();
    (org, id)
}

async fn run(store: &Store, org: OrgId, sha: &str) -> Uuid {
    let project = store
        .list_projects(org, &hod_store::Visible::All, None)
        .await
        .unwrap()
        .remove(0);
    let mut tx = store.begin(org).await.unwrap();
    let (id, _) = tx
        .create_run(NewRun {
            project_id: project.id,
            trigger: "schedule".into(),
            sha: sha.into(),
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
async fn schedules_are_created_listed_changed_and_paused() {
    let Some(store) = database().await else {
        return;
    };
    let (org, id) = setup(&store).await;
    let project = store
        .list_projects(org, &hod_store::Visible::All, None)
        .await
        .unwrap()
        .remove(0);
    // One name per project.
    let again = store
        .create_schedule(
            org,
            NewSchedule {
                project_id: project.id,
                name: "nightly".into(),
                spec: spec(),
                next_fire_at: T0,
                created_by: "admin".into(),
            },
        )
        .await
        .unwrap();
    assert_eq!(again, None);

    let s = store
        .get_schedule(org, "app", "nightly")
        .await
        .unwrap()
        .unwrap();
    assert_eq!((s.id, s.project.as_str()), (id, "app"));
    assert_eq!(s.overlap, Overlap::Skip);
    assert_eq!(s.last_fire, None);
    assert_eq!(store.get_schedule(org, "app", "x").await.unwrap(), None);
    assert_eq!(store.list_schedules(org, Some("other")).await.unwrap(), []);
    assert_eq!(store.list_schedules(org, None).await.unwrap().len(), 1);

    let changed = ScheduleSpec {
        cron: "H 4 * * *".into(),
        overlap: Overlap::Allow,
        only_if_changed: true,
        ..spec()
    };
    let later = T0 + Duration::from_secs(3600);
    assert!(
        store
            .update_schedule(org, id, &changed, later)
            .await
            .unwrap()
    );
    let s = store.list_schedules(org, None).await.unwrap().remove(0);
    assert_eq!(
        (s.cron.as_str(), s.overlap, s.only_if_changed),
        ("H 4 * * *", Overlap::Allow, true)
    );
    assert_eq!(s.next_fire_at, later);

    // Paused, it isn't due; resumed, it moves to the slot given.
    assert!(store.set_schedule_paused(org, id, true, T0).await.unwrap());
    assert!(
        store.list_schedules(org, None).await.unwrap()[0]
            .paused_at
            .is_some()
    );
    assert_eq!(store.next_slot().await.unwrap(), None);
    let mut tick = store.begin_tick().await.unwrap();
    assert_eq!(tick.due(later, 10).await.unwrap(), []);
    drop(tick);
    assert!(store.set_schedule_paused(org, id, false, T0).await.unwrap());
    let s = store.list_schedules(org, None).await.unwrap().remove(0);
    assert_eq!((s.paused_at, s.next_fire_at), (None, T0));
    assert_eq!(store.next_slot().await.unwrap(), Some(T0));

    assert!(store.delete_schedule(org, id).await.unwrap());
    assert!(!store.delete_schedule(org, id).await.unwrap());
}

#[tokio::test]
async fn a_tick_fires_each_slot_once() {
    let Some(store) = database().await else {
        return;
    };
    let (org, id) = setup(&store).await;
    // Not due yet.
    let mut tick = store.begin_tick().await.unwrap();
    assert_eq!(tick.due(T0 - Duration::from_secs(1), 10).await.unwrap(), []);
    drop(tick);

    // Two ticks at once: the second doesn't see what the first holds.
    let mut a = store.begin_tick().await.unwrap();
    let due = a.due(T0, 10).await.unwrap();
    assert_eq!(due.len(), 1);
    assert_eq!((due[0].id, due[0].next_fire_at), (id, T0));
    let mut b = store.begin_tick().await.unwrap();
    assert_eq!(b.due(T0, 10).await.unwrap(), []);
    drop(b);
    a.record(&due[0], T0, FireStatus::Pending, "")
        .await
        .unwrap();
    // Recording a slot again changes nothing.
    a.record(&due[0], T0, FireStatus::Skipped, "again")
        .await
        .unwrap();
    a.advance(&due[0], T0 + Duration::from_secs(86400))
        .await
        .unwrap();
    a.commit().await.unwrap();

    // Moved on: not due at T0 any more.
    let mut tick = store.begin_tick().await.unwrap();
    assert_eq!(tick.due(T0, 10).await.unwrap(), []);
    drop(tick);
    let fires = store.list_fires(org, id, 10).await.unwrap();
    assert_eq!(fires.len(), 1);
    assert_eq!(
        (fires[0].status, fires[0].manual),
        (FireStatus::Pending, false)
    );
}

#[tokio::test]
async fn fires_are_claimed_once_and_done_with_their_run() {
    let Some(store) = database().await else {
        return;
    };
    let (org, id) = setup(&store).await;
    let mut tick = store.begin_tick().await.unwrap();
    let due = tick.due(T0, 10).await.unwrap();
    tick.record(&due[0], T0, FireStatus::Pending, "")
        .await
        .unwrap();
    tick.advance(&due[0], T0 + Duration::from_secs(86400))
        .await
        .unwrap();
    tick.commit().await.unwrap();

    let hold = Duration::from_secs(300);
    assert_eq!(
        store
            .claim_fire(T0 - Duration::from_secs(1), hold)
            .await
            .unwrap(),
        None
    );
    let f = store.claim_fire(T0, hold).await.unwrap().unwrap();
    assert_eq!(
        (f.schedule_id, f.schedule.as_str(), f.attempts),
        (id, "nightly", 1)
    );
    assert_eq!(
        (f.project.as_str(), f.default_branch.as_str()),
        ("app", "main")
    );
    // Held: another server doesn't take it until the hold runs out.
    assert_eq!(store.claim_fire(T0, hold).await.unwrap(), None);
    let after_hold = T0 + hold;
    let again = store.claim_fire(after_hold, hold).await.unwrap().unwrap();
    assert_eq!((again.id, again.attempts), (f.id, 2));

    // A retry waits until its time.
    store
        .retry_fire(
            org,
            f.id,
            after_hold + Duration::from_secs(60),
            "fetch failed",
        )
        .await
        .unwrap();
    assert_eq!(store.claim_fire(after_hold, hold).await.unwrap(), None);
    assert_eq!(
        store.list_fires(org, id, 1).await.unwrap()[0].reason,
        "fetch failed"
    );

    // Done in the run's transaction, once.
    assert_eq!(store.last_scheduled_sha(org, id).await.unwrap(), None);
    let r = run(&store, org, &"b".repeat(40)).await;
    let mut tx = store.begin(org).await.unwrap();
    assert!(tx.fire_done(f.id, r).await.unwrap());
    assert!(!tx.fire_done(f.id, r).await.unwrap());
    tx.commit().await.unwrap();
    assert!(
        !store
            .end_fire(org, f.id, FireStatus::Failed, "late")
            .await
            .unwrap()
    );
    assert_eq!(
        store.last_scheduled_sha(org, id).await.unwrap(),
        Some("b".repeat(40))
    );
    let s = store
        .get_schedule(org, "app", "nightly")
        .await
        .unwrap()
        .unwrap();
    let last = s.last_fire.unwrap();
    assert_eq!(
        (last.status, last.run),
        (FireStatus::Done, Some(("app".into(), 1)))
    );
}

#[tokio::test]
async fn run_now_fires_skip_the_clock_and_deleting_cascades() {
    let Some(store) = database().await else {
        return;
    };
    let (org, id) = setup(&store).await;
    let at = T0 - Duration::from_secs(7200);
    let fire = store.run_schedule_now(org, id, at).await.unwrap().unwrap();
    assert_eq!(
        store
            .run_schedule_now(org, Uuid::now_v7(), at)
            .await
            .unwrap(),
        None
    );
    let f = store
        .claim_fire(at, Duration::from_secs(60))
        .await
        .unwrap()
        .unwrap();
    assert_eq!((f.id, f.manual), (fire, true));
    assert!(
        store
            .end_fire(org, fire, FireStatus::Skipped, "unchanged")
            .await
            .unwrap()
    );
    let fires = store.list_fires(org, id, 10).await.unwrap();
    assert_eq!(
        (fires[0].status, fires[0].finished_at.is_some()),
        (FireStatus::Skipped, true)
    );

    // Fires ended a while ago are pruned; none is old enough yet.
    assert_eq!(
        store.prune_fires(Duration::from_secs(3600)).await.unwrap(),
        0
    );
    assert_eq!(store.prune_fires(Duration::ZERO).await.unwrap(), 1);

    // A project's deletion takes its schedules and their fires.
    store.run_schedule_now(org, id, at).await.unwrap().unwrap();
    sqlx::query("DELETE FROM projects")
        .execute(store.pool())
        .await
        .unwrap();
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM schedule_fires")
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!(left, 0);
    assert_eq!(store.list_schedules(org, None).await.unwrap(), []);
}
