//! Schedules firing runs (docs/design/scheduling.md): ticks and fires with
//! the clock moved by hand, against a `file://` repository. Times are far in
//! the future, so the test server's own loops, on the real clock, never
//! touch these schedules. Skipped when no Postgres is available.

use std::time::Duration;

use buffa::Message;
use kiln_api::ReasonCode;
use kiln_pipeline::ir;
use kiln_server::schedules::{process_fires, tick};
use kiln_server::testing::{GitRepo, TestServer};
use kiln_store::schedules::{FireStatus, NewSchedule, Overlap, ScheduleSpec};
use kiln_store::{OrgId, Run};
use time::OffsetDateTime;
use time::macros::datetime;
use uuid::Uuid;

const T: OffsetDateTime = datetime!(2099-06-01 03:00 UTC);
const DAY: Duration = Duration::from_secs(86_400);

const PIPELINE: &str = r#"version: 0
on: [push]
jobs:
  build:
    steps: [{run: make}]
"#;

struct Fixture {
    s: TestServer,
    repo: GitRepo,
    org: OrgId,
    project: Uuid,
}

impl Fixture {
    async fn new(name: &str, pipeline: &str) -> Option<Fixture> {
        let s = TestServer::start().await?;
        let repo = GitRepo::new(name, &[(".kiln/pipeline.yaml", pipeline)]);
        let org = s.app.org;
        let project = s
            .app
            .store
            .ensure_project(org, &repo.url(), "app", "trunk")
            .await
            .unwrap()
            .id;
        Some(Fixture {
            s,
            repo,
            org,
            project,
        })
    }

    async fn schedule(&self, name: &str, spec: ScheduleSpec) -> Uuid {
        self.s
            .app
            .store
            .create_schedule(
                self.org,
                NewSchedule {
                    project_id: self.project,
                    name: name.into(),
                    spec,
                    next_fire_at: T,
                    created_by: "admin".into(),
                },
            )
            .await
            .unwrap()
            .unwrap()
    }

    /// Ticks and starts the fires' runs at `now`.
    async fn at(&self, now: OffsetDateTime) {
        tick(&self.s.app.store, now).await.unwrap();
        process_fires(&self.s.app, now).await.unwrap();
    }

    async fn fires(&self, schedule: Uuid) -> Vec<kiln_store::schedules::Fire> {
        self.s
            .app
            .store
            .list_fires(self.org, schedule, 10)
            .await
            .unwrap()
    }

    async fn run(&self, number: i64) -> Run {
        self.s
            .app
            .store
            .get_run_by_number(self.org, "app", number)
            .await
            .unwrap()
            .unwrap()
            .0
    }

    async fn event(&self, run: Uuid) -> ir::Event {
        let bytes: Vec<u8> = sqlx::query_scalar("SELECT event FROM runs WHERE id = $1")
            .bind(run)
            .fetch_one(self.s.app.store.pool())
            .await
            .unwrap();
        ir::Event::decode_from_slice(&bytes).unwrap()
    }
}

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

#[tokio::test]
async fn a_due_slot_starts_a_scheduled_run_of_the_default_branch() {
    let Some(f) = Fixture::new("sched-run", PIPELINE).await else {
        return;
    };
    let id = f.schedule("nightly", spec()).await;
    // Not due yet: nothing.
    f.at(T - Duration::from_secs(1)).await;
    assert!(f.fires(id).await.is_empty());

    // `on: [push]` doesn't stop it: every pipeline runs on schedules.
    f.at(T + Duration::from_secs(5)).await;
    let fires = f.fires(id).await;
    assert_eq!(fires.len(), 1);
    assert_eq!(fires[0].status, FireStatus::Done, "{}", fires[0].reason);
    assert_eq!(fires[0].run, Some(("app".into(), 1)));
    let run = f.run(1).await;
    assert_eq!(run.trigger, "schedule");
    assert_eq!(run.git_ref, "refs/heads/trunk");
    assert_eq!(run.sha, f.repo.git(&["rev-parse", "HEAD"]));
    assert_eq!(run.group.as_deref(), Some("schedule:app:nightly"));
    let event = f.event(run.id).await;
    assert_eq!(
        (event.name.as_str(), event.branch.as_str()),
        ("nightly", "trunk")
    );
    assert!(event.is_default_branch);
    assert_eq!(event.actor.login, "schedule");

    // The schedule moved on to tomorrow.
    let s =
        f.s.app
            .store
            .get_schedule(f.org, "app", "nightly")
            .await
            .unwrap()
            .unwrap();
    assert_eq!(s.next_fire_at, T + DAY);
}

#[tokio::test]
async fn only_if_changed_skips_an_unmoved_branch_but_not_run_now() {
    let Some(f) = Fixture::new("sched-changed", PIPELINE).await else {
        return;
    };
    let id = f
        .schedule(
            "nightly",
            ScheduleSpec {
                only_if_changed: true,
                overlap: Overlap::Allow,
                ..spec()
            },
        )
        .await;
    f.at(T).await;
    f.at(T + DAY).await;
    let fires = f.fires(id).await;
    assert_eq!(fires[0].status, FireStatus::Skipped);
    let short: String = f.repo.git(&["rev-parse", "HEAD"]).chars().take(7).collect();
    assert_eq!(
        fires[0].reason,
        format!("refs/heads/trunk is still at {short}, as for the last run")
    );
    assert_eq!(fires[1].status, FireStatus::Done);

    // Run now runs anyway.
    let now = T + DAY + Duration::from_secs(60);
    f.s.app
        .store
        .run_schedule_now(f.org, id, now)
        .await
        .unwrap();
    process_fires(&f.s.app, now).await.unwrap();
    assert_eq!(f.fires(id).await[0].status, FireStatus::Done);

    // A new commit runs again.
    f.repo.commit(&[("README", "hi")]);
    f.at(T + 2 * DAY).await;
    let fires = f.fires(id).await;
    assert_eq!(fires[0].status, FireStatus::Done);
    assert_eq!(fires[0].run, Some(("app".into(), 3)));
    // No overlap group with `allow`.
    assert_eq!(f.run(3).await.group, None);
}

#[tokio::test]
async fn skip_overlap_supersedes_while_a_run_holds_the_group() {
    let Some(f) = Fixture::new("sched-skip", PIPELINE).await else {
        return;
    };
    let id = f.schedule("nightly", spec()).await;
    // No runner: the first run stays in the group.
    f.at(T).await;
    kiln_server::groups::admit_waiting(&f.s.app.store)
        .await
        .unwrap();
    f.at(T + DAY).await;
    kiln_server::groups::admit_waiting(&f.s.app.store)
        .await
        .unwrap();
    let fires = f.fires(id).await;
    assert_eq!(fires.len(), 2);
    assert!(fires.iter().all(|x| x.status == FireStatus::Done));
    let first = f.run(1).await;
    assert!(!first.cancelled);
    let second =
        f.s.app
            .store
            .get_run_by_number(f.org, "app", 2)
            .await
            .unwrap()
            .unwrap();
    assert!(second.0.cancelled);
    assert!(
        second
            .1
            .iter()
            .all(|j| j.reason_code == Some(ReasonCode::Superseded)),
        "{:?}",
        second.1
    );
}

#[tokio::test]
async fn the_pipelines_own_concurrency_wins_over_overlap() {
    let pipeline = r#"version: 0
on: [push]
concurrency: {group: mine}
jobs:
  build:
    steps: [{run: make}]
"#;
    let Some(f) = Fixture::new("sched-own-group", pipeline).await else {
        return;
    };
    f.schedule("nightly", spec()).await;
    f.at(T).await;
    assert_eq!(f.run(1).await.group.as_deref(), Some("mine"));
}

#[tokio::test]
async fn missed_slots_catch_up_once_and_failures_end_the_fire() {
    let Some(f) = Fixture::new("sched-missed", PIPELINE).await else {
        return;
    };
    let id = f.schedule("nightly", spec()).await;
    // Down for three days: the latest slot is 30 minutes old, within the
    // hour's window, so it fires; the two before are skipped together.
    f.at(T + 2 * DAY + Duration::from_secs(1800)).await;
    let fires = f.fires(id).await;
    assert_eq!(fires.len(), 2);
    assert_eq!(
        (fires[0].status, fires[0].scheduled_for),
        (FireStatus::Done, T + 2 * DAY)
    );
    assert_eq!(
        (fires[1].status, fires[1].scheduled_for),
        (FireStatus::Skipped, T)
    );
    assert!(
        fires[1].reason.starts_with("2 slots"),
        "{}",
        fires[1].reason
    );

    // A branch that doesn't exist fails the fire at once.
    let other = f
        .schedule(
            "gone",
            ScheduleSpec {
                branch: "nope".into(),
                ..spec()
            },
        )
        .await;
    f.at(T).await;
    let fires = f.fires(other).await;
    assert_eq!(fires[0].status, FireStatus::Failed);
    assert_eq!(fires[0].reason, "refs/heads/nope doesn't exist");
}

#[tokio::test]
async fn fetch_failures_retry_until_the_window_closes() {
    let Some(f) = Fixture::new("sched-fetch", PIPELINE).await else {
        return;
    };
    let id = f
        .schedule(
            "nightly",
            ScheduleSpec {
                catch_up: Duration::from_secs(60),
                ..spec()
            },
        )
        .await;
    // The repository goes away.
    std::fs::rename(&f.repo.dir, f.repo.dir.with_extension("moved")).unwrap();
    f.at(T).await;
    let fires = f.fires(id).await;
    assert_eq!(
        (fires[0].status, fires[0].attempts),
        (FireStatus::Pending, 1)
    );
    assert!(!fires[0].reason.is_empty());
    // Retried after 10 s, then 20 s: the third retry would be past T + 60 s.
    f.at(T + Duration::from_secs(10)).await;
    f.at(T + Duration::from_secs(30)).await;
    let fires = f.fires(id).await;
    assert_eq!(fires[0].status, FireStatus::Failed);
    assert!(
        fires[0].reason.ends_with("(gave up after 3 attempts)"),
        "{}",
        fires[0].reason
    );
    std::fs::rename(f.repo.dir.with_extension("moved"), &f.repo.dir).unwrap();
}
