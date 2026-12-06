//! Schedules firing runs (design/scheduling.md): ticks and fires with
//! the clock moved by hand, against a `file://` repository. Times are far in
//! the future, so the test server's own loops, on the real clock, never
//! touch these schedules. Skipped when no Postgres is available.

use std::time::Duration;

use buffa::Message;
use hod_pipeline::ir;
use hod_server::schedules::{process_fires, tick};
use hod_server::testing::{GitRepo, TestServer};
use hod_store::schedules::{FireStatus, NewSchedule, Overlap, ScheduleSpec};
use hod_store::{OrgId, Run};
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
        let repo = GitRepo::new(name, &[(".hod/pipeline.yaml", pipeline)]);
        let org = s.app.org;
        let project = s
            .app
            .store
            .ensure_project(
                org,
                hod_store::RepoIdentity::Url(&repo.url()),
                "app",
                "trunk",
            )
            .await
            .unwrap()
            .0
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

    async fn fires(&self, schedule: Uuid) -> Vec<hod_store::schedules::Fire> {
        self.s
            .app
            .store
            .list_fires(self.org, schedule, 10)
            .await
            .unwrap()
    }

    async fn next_fire_at(&self, name: &str) -> OffsetDateTime {
        self.s
            .app
            .store
            .get_schedule(self.org, "app", name)
            .await
            .unwrap()
            .unwrap()
            .next_fire_at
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
async fn skip_overlap_skips_the_slot_while_a_run_holds_the_group() {
    let Some(f) = Fixture::new("sched-skip", PIPELINE).await else {
        return;
    };
    let id = f.schedule("nightly", spec()).await;
    // No runner: the first run stays in the group.
    f.at(T).await;
    hod_server::concurrency::admit_waiting(&f.s.app.store)
        .await
        .unwrap();
    f.at(T + DAY).await;
    let fires = f.fires(id).await;
    assert_eq!(fires.len(), 2);
    // No second run: its statuses would hide the first's on the commit.
    assert_eq!(
        (
            fires[0].status,
            fires[0].run.clone(),
            fires[0].reason.as_str()
        ),
        (
            FireStatus::Skipped,
            None,
            "app#1 is still running (overlap: skip)"
        )
    );
    assert_eq!(fires[1].status, FireStatus::Done);
    assert!(
        f.s.app
            .store
            .get_run_by_number(f.org, "app", 2)
            .await
            .unwrap()
            .is_none()
    );
    assert!(!f.run(1).await.cancelled);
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
async fn a_parked_schedule_fires_at_its_next_slot_not_its_parking_time() {
    let Some(f) = Fixture::new("sched-parked", PIPELINE).await else {
        return;
    };
    let id = f.schedule("nightly", spec()).await;
    let set_tz = |tz: &'static str| {
        sqlx::query("UPDATE schedules SET timezone = $1 WHERE id = $2")
            .bind(tz)
            .bind(id)
            .execute(f.s.app.store.pool())
    };
    // A time zone the server doesn't know: the slot is skipped and the
    // schedule parked an hour on, which is not a slot.
    set_tz("Nowhere/Town").await.unwrap();
    let parked_at = T + Duration::from_secs(5);
    f.at(parked_at).await;
    let fires = f.fires(id).await;
    assert_eq!(fires.len(), 1);
    assert_eq!(fires[0].status, FireStatus::Skipped);
    let parking = parked_at + Duration::from_secs(3600);
    assert_eq!(f.next_fire_at("nightly").await, parking);

    // It parses again: the parking time passes without a fire, and the
    // schedule moves on to the next real slot.
    set_tz("UTC").await.unwrap();
    f.at(parking + Duration::from_secs(1)).await;
    assert_eq!(f.fires(id).await.len(), 1);
    assert_eq!(f.next_fire_at("nightly").await, T + DAY);
    f.at(T + DAY + Duration::from_secs(5)).await;
    let fires = f.fires(id).await;
    assert_eq!(fires.len(), 2);
    assert_eq!(
        (fires[0].status, fires[0].scheduled_for),
        (FireStatus::Done, T + DAY),
        "{}",
        fires[0].reason
    );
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

mod api {
    use hod_api::{Fire, FireList, FireStatus, Problem, Schedule, ScheduleList};
    use hod_server::testing::{GitRepo, TEST_TOKEN, TestServer};
    use reqwest::{Method, StatusCode};
    use serde_json::{Value, json};

    struct Api {
        s: TestServer,
        c: reqwest::Client,
    }

    impl Api {
        async fn send(&self, method: Method, path: &str, body: Option<Value>) -> reqwest::Response {
            let mut r = self
                .c
                .request(method, format!("{}/api/v1/orgs/acme/{path}", self.s.url))
                .bearer_auth(TEST_TOKEN);
            if let Some(b) = body {
                r = r.json(&b);
            }
            r.send().await.unwrap()
        }

        async fn ok<T: serde::de::DeserializeOwned>(
            &self,
            method: Method,
            path: &str,
            body: Option<Value>,
            want: StatusCode,
        ) -> T {
            let r = self.send(method.clone(), path, body).await;
            let status = r.status();
            let text = r.text().await.unwrap();
            assert_eq!(status, want, "{method} {path}: {text}");
            serde_json::from_str(&text).unwrap()
        }

        async fn problem(
            &self,
            method: Method,
            path: &str,
            body: Option<Value>,
        ) -> (StatusCode, String) {
            let r = self.send(method, path, body).await;
            let status = r.status();
            (status, r.json::<Problem>().await.unwrap().detail)
        }
    }

    #[tokio::test]
    async fn schedules_through_the_api() {
        let Some(s) = TestServer::start().await else {
            return;
        };
        let repo = GitRepo::new("sched-api", &[(".hod/pipeline.yaml", super::PIPELINE)]);
        s.app
            .store
            .ensure_project(
                s.app.org,
                hod_store::RepoIdentity::Url(&repo.url()),
                "app",
                "trunk",
            )
            .await
            .unwrap();
        let api = Api {
            s,
            c: hod_tls::client(),
        };
        let base = "projects/app/schedules";

        // Created with defaults, its next three fire times, no warnings.
        let created: Schedule = api
            .ok(
                Method::POST,
                base,
                Some(json!({"name": "nightly", "cron": "H 3 * * *"})),
                StatusCode::CREATED,
            )
            .await;
        assert_eq!(
            (created.timezone.as_str(), created.branch.as_str()),
            ("UTC", "")
        );
        assert_eq!((created.catch_up, created.only_if_changed), (3600, false));
        assert_eq!(created.overlap, hod_api::Overlap::Skip);
        assert_eq!(created.next.len(), 3);
        assert!(created.warnings.is_empty(), "{:?}", created.warnings);
        assert_eq!(created.next[1] - created.next[0], time::Duration::DAY);

        // Refused: a second "nightly", bad cron, bad zone, a missing branch,
        // a short catch-up, no such project.
        let (code, why) = api
            .problem(
                Method::POST,
                base,
                Some(json!({"name": "nightly", "cron": "@daily"})),
            )
            .await;
        assert_eq!(
            (code, why.as_str()),
            (
                StatusCode::CONFLICT,
                "app already has a schedule \"nightly\""
            )
        );
        for (body, want) in [
            (json!({"name": "a", "cron": "* * *"}), "want 5 fields"),
            (
                json!({"name": "a", "cron": "@daily", "timezone": "Nowhere/Town"}),
                "unknown time zone",
            ),
            (
                json!({"name": "a", "cron": "@daily", "branch": "nope"}),
                "refs/heads/nope doesn't exist",
            ),
            (
                json!({"name": "a", "cron": "@daily", "catch_up": 5}),
                "catch_up must be",
            ),
            (
                json!({"name": "a b", "cron": "@daily"}),
                "is not a schedule name",
            ),
        ] {
            let (code, why) = api.problem(Method::POST, base, Some(body)).await;
            assert_eq!(code, StatusCode::BAD_REQUEST, "{why}");
            assert!(why.contains(want), "{why}");
        }
        let (code, _) = api
            .problem(
                Method::POST,
                "projects/nope/schedules",
                Some(json!({"name": "a", "cron": "@daily"})),
            )
            .await;
        assert_eq!(code, StatusCode::NOT_FOUND);

        // A pipeline that doesn't compile is a warning, not a refusal.
        repo.commit(&[(
            ".hod/pipeline.yaml",
            "version: 0\njobs: {a: {steps: [{run: x}], bogus: 1}}\n",
        )]);
        let broken: Schedule = api
            .ok(
                Method::POST,
                base,
                Some(json!({"name": "hourly", "cron": "@hourly"})),
                StatusCode::CREATED,
            )
            .await;
        assert_eq!(broken.warnings.len(), 1, "{:?}", broken.warnings);
        repo.commit(&[(".hod/pipeline.yaml", super::PIPELINE)]);

        // Changed: a new cron moves the next fire time; other fields stay.
        let changed: Schedule = api
            .ok(
                Method::PATCH,
                &format!("{base}/nightly"),
                Some(json!({"cron": "0 4 * * *", "only_if_changed": true})),
                StatusCode::OK,
            )
            .await;
        assert_eq!(
            (changed.cron.as_str(), changed.only_if_changed),
            ("0 4 * * *", true)
        );
        assert_eq!(changed.next[0].hour(), 4);
        assert_eq!(changed.timezone, "UTC");

        // Paused: no next times. Resumed: back.
        let paused: Schedule = api
            .ok(
                Method::POST,
                &format!("{base}/nightly/pause"),
                None,
                StatusCode::OK,
            )
            .await;
        assert!(paused.paused_at.is_some() && paused.next.is_empty());
        let resumed: Schedule = api
            .ok(
                Method::POST,
                &format!("{base}/nightly/resume"),
                None,
                StatusCode::OK,
            )
            .await;
        assert!(resumed.paused_at.is_none() && resumed.next.len() == 3);

        // Run now: the server's own fire loop starts the run.
        let fire: Fire = api
            .ok(
                Method::POST,
                &format!("{base}/nightly/run"),
                None,
                StatusCode::ACCEPTED,
            )
            .await;
        assert!(fire.manual);
        let mut fires = Vec::new();
        for _ in 0..100 {
            let list: FireList = api
                .ok(
                    Method::GET,
                    &format!("{base}/nightly/fires"),
                    None,
                    StatusCode::OK,
                )
                .await;
            fires = list.fires;
            if fires
                .first()
                .is_some_and(|f| f.status != FireStatus::Pending)
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        assert_eq!(fires[0].status, FireStatus::Done, "{:?}", fires[0]);
        assert_eq!(fires[0].run.as_deref(), Some("app#1"));

        let list: ScheduleList = api.ok(Method::GET, "schedules", None, StatusCode::OK).await;
        let names: Vec<&str> = list.schedules.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["hourly", "nightly"]);
        assert_eq!(
            list.schedules[1].last_fire.as_ref().unwrap().run.as_deref(),
            Some("app#1")
        );
        let list: ScheduleList = api
            .ok(Method::GET, "schedules?project=other", None, StatusCode::OK)
            .await;
        assert!(list.schedules.is_empty());

        let r = api
            .send(Method::DELETE, &format!("{base}/nightly"), None)
            .await;
        assert_eq!(r.status(), StatusCode::NO_CONTENT);
        let (code, why) = api
            .problem(Method::GET, &format!("{base}/nightly"), None)
            .await;
        assert_eq!(
            (code, why.as_str()),
            (StatusCode::NOT_FOUND, "app has no schedule \"nightly\"")
        );
    }
}

#[tokio::test]
async fn a_fire_waiting_for_a_retry_is_skipped_once_paused() {
    let Some(f) = Fixture::new("sched-paused", PIPELINE).await else {
        return;
    };
    let id = f.schedule("nightly", spec()).await;
    std::fs::rename(&f.repo.dir, f.repo.dir.with_extension("moved")).unwrap();
    f.at(T).await;
    assert_eq!(f.fires(id).await[0].status, FireStatus::Pending);
    std::fs::rename(f.repo.dir.with_extension("moved"), &f.repo.dir).unwrap();
    f.s.app
        .store
        .set_schedule_paused(f.org, id, true, T + DAY)
        .await
        .unwrap();
    process_fires(&f.s.app, T + Duration::from_secs(10))
        .await
        .unwrap();
    let fires = f.fires(id).await;
    assert_eq!(
        (fires[0].status, fires[0].reason.as_str()),
        (FireStatus::Skipped, "the schedule was paused")
    );
}
