//! `GET /orgs/{org}/events`: changes to runs and jobs as hints.

use std::collections::HashMap;
use std::time::Duration;

use hod_api::{JobHint, Run, RunHint};
use hod_pipeline::ir;
use hod_server::events::{Change, Hint};
use hod_server::testing::{GitRepo, TEST_TOKEN};
use serde_json::json;

use crate::runners::{Fixture, Runner, event, job_name};
use crate::sse::SseStream;

/// Opens `query`'s stream of `org` on `url`, and reads its `hello`.
async fn open(f: &Fixture, url: &str, org: &str, query: &str) -> SseStream {
    let req = f
        .http
        .get(format!("{url}/api/v1/orgs/{org}/events{query}"))
        .bearer_auth(TEST_TOKEN);
    let mut s = SseStream::open(req).await;
    let hello = s.next().await.expect("hello");
    assert_eq!(hello.event, "hello", "{hello:?}");
    assert!(hello.data["server_time"].is_string(), "{hello:?}");
    s
}

/// Hints read so far, with the newest version of each row.
#[derive(Default)]
struct Seen {
    runs: HashMap<String, RunHint>,
    jobs: HashMap<String, JobHint>,
    /// Projects created, in order, and how many runs were seen before
    /// each.
    projects: Vec<(String, usize)>,
}

impl Seen {
    /// Reads hints until `done` holds of what was seen.
    async fn until(&mut self, s: &mut SseStream, done: impl Fn(&Seen) -> bool) {
        while !done(self) {
            let e = s.next().await.expect("an event");
            match e.event.as_str() {
                "run" => {
                    let h: RunHint = serde_json::from_value(e.data).unwrap();
                    if let Some(old) = self.runs.get(&h.id) {
                        assert!(h.version >= old.version, "{h:?} after {old:?}");
                    }
                    self.runs.insert(h.id.clone(), h);
                }
                "job" => {
                    let h: JobHint = serde_json::from_value(e.data).unwrap();
                    if let Some(old) = self.jobs.get(&h.id) {
                        assert!(h.version >= old.version, "{h:?} after {old:?}");
                    }
                    self.jobs.insert(h.id.clone(), h);
                }
                "project" => {
                    let h: hod_api::ProjectHint = serde_json::from_value(e.data).unwrap();
                    self.projects.push((h.name, self.runs.len()));
                }
                other => panic!("unexpected {other} event: {e:?}"),
            }
        }
    }

    fn run(&self, run: &Run) -> Option<&RunHint> {
        self.runs.get(&run.id)
    }

    fn job(&self, name: &str) -> Option<&JobHint> {
        self.jobs.values().find(|j| j.name == name)
    }
}

#[tokio::test]
async fn runs_and_jobs_stream_as_hints_with_growing_versions() {
    let Some(f) = Fixture::new("events-flow").await else {
        return;
    };
    let mut s = open(&f, &f.s.url, "acme", "").await;
    let run = f.trigger().await;
    let mut seen = Seen::default();
    seen.until(&mut s, |s| {
        s.run(&run).is_some() && ["build", "test", "gpu"].iter().all(|j| s.job(j).is_some())
    })
    .await;
    assert_eq!(seen.run(&run).unwrap().number, run.number);
    assert_eq!(seen.job("build").unwrap().run, run.id);
    // Its project was new: announced before its first run (KIL-166).
    assert_eq!(seen.projects, [(run.project.clone(), 0)]);

    // A runner takes build; a step starting is a change of its job.
    let r = Runner::register(&f.s, &["linux"]).await;
    let a = r.take().await;
    assert_eq!(job_name(&a), "build");
    seen.until(&mut s, |s| {
        s.job("build").unwrap().status.as_str() != "queued"
    })
    .await;
    let before = seen.job("build").unwrap().version;
    let started = event(
        1,
        ir::StepStarted {
            step: 0,
            ..Default::default()
        }
        .into(),
    );
    r.push(&a, vec![started]).await.unwrap();
    seen.until(&mut s, |s| s.job("build").unwrap().version > before)
        .await;

    // A service's first log adds its row: a change of the job too.
    let before = seen.job("build").unwrap().version;
    let service_log = event(
        2,
        hod_runner_proto::hod::runner::v1::LogChunk {
            stream: Some(
                hod_runner_proto::hod::runner::v1::__buffa::oneof::log_chunk::Stream::Service(
                    "db".into(),
                ),
            ),
            offset: 0,
            data: b"ready\n".to_vec(),
            ..Default::default()
        }
        .into(),
    );
    r.push(&a, vec![service_log]).await.unwrap();
    seen.until(&mut s, |s| s.job("build").unwrap().version > before)
        .await;

    // Cancelled: the run's hint ends it.
    f.cancel(&run).await;
    r.complete(&a, "cancelled").await.unwrap();
    seen.until(&mut s, |s| s.run(&run).unwrap().status.as_str() == "ended")
        .await;
    assert_eq!(
        seen.run(&run).unwrap().result.map(|r| r.as_str()),
        Some("cancelled")
    );
}

#[tokio::test]
async fn streams_get_only_their_project_run_and_org() {
    let Some(f) = Fixture::new("events-topics").await else {
        return;
    };
    let first = f.trigger().await;
    let mut one_run = open(
        &f,
        &f.s.url,
        "acme",
        &format!("?project={}&run={}", first.project, first.number),
    )
    .await;
    let mut project = open(&f, &f.s.url, "acme", &format!("?project={}", first.project)).await;
    f.s.app.store.ensure_org("other").await.unwrap();
    let mut other_org = open(&f, &f.s.url, "other", "").await;

    // A run in another project: none of these see it.
    let elsewhere = GitRepo::new(
        "events-topics-elsewhere",
        &[(
            ".hod/pipeline.yaml",
            "version: 0\non: [push]\njobs:\n  a:\n    steps: [{run: x}]\n",
        )],
    );
    let sha = elsewhere.git(&["rev-parse", "HEAD"]);
    f.s.create_run(json!({"repo_url": elsewhere.url(), "sha": sha}))
        .await;
    let wait = Duration::from_millis(800);
    assert!(one_run.next_within(wait).await.is_err());
    assert!(project.next_within(wait).await.is_err());
    assert!(other_org.next_within(wait).await.is_err());

    // A second run of the project: the project's stream sees it, the first
    // run's doesn't.
    let second = f.trigger().await;
    let e = project.next().await.unwrap();
    assert_eq!(run_of(&e), second.id, "{e:?}");
    assert!(one_run.next_within(wait).await.is_err());

    // The first run changing: its stream sees it.
    f.cancel(&first).await;
    let e = one_run.next().await.unwrap();
    assert_eq!(run_of(&e), first.id, "{e:?}");
    assert!(other_org.next_within(wait).await.is_err());
}

/// The run a hint is about.
fn run_of(e: &crate::sse::SseEvent) -> String {
    let id = if e.event == "run" {
        &e.data["id"]
    } else {
        &e.data["run"]
    };
    id.as_str().unwrap().to_string()
}

#[tokio::test]
async fn bad_requests_are_refused() {
    let Some(f) = Fixture::new("events-errors").await else {
        return;
    };
    let get = |path: &str, token: bool| {
        let mut req = f.http.get(format!("{}/api/v1{path}", f.s.url));
        if token {
            req = req.bearer_auth(TEST_TOKEN);
        }
        req.send()
    };
    let status = |r: reqwest::Response| r.status().as_u16();
    assert_eq!(status(get("/orgs/acme/events", false).await.unwrap()), 401);
    assert_eq!(status(get("/orgs/nope/events", true).await.unwrap()), 404);
    assert_eq!(
        status(get("/orgs/acme/events?run=1", true).await.unwrap()),
        400
    );
    assert_eq!(
        status(get("/orgs/acme/events?project=nope", true).await.unwrap()),
        404
    );
    assert_eq!(
        status(get("/orgs/acme/events?nope=1", true).await.unwrap()),
        400
    );
    let run = f.trigger().await;
    let path = format!("/orgs/acme/events?project={}&run=99", run.project);
    assert_eq!(status(get(&path, true).await.unwrap()), 404);
    let r = get("/orgs/acme/events", true).await.unwrap();
    assert_eq!(r.headers()["cache-control"], "no-store");
}

#[tokio::test]
async fn a_stream_that_falls_behind_is_told_to_resync() {
    let Some(f) = Fixture::new("events-lag").await else {
        return;
    };
    let mut s = open(&f, &f.s.url, "acme", "").await;
    let hint = RunHint {
        id: "r".into(),
        project: "p".into(),
        number: 1,
        version: 1,
        status: hod_api::RunStatus::Queued,
        result: None,
        attempt: 1,
        started_at: None,
        finished_at: None,
    };
    // Far more than the stream's backlog, before it can read any.
    for _ in 0..5000 {
        f.s.app.events.publish(
            f.s.app.org,
            Change::Row {
                project: "p".into(),
                run: uuid::Uuid::nil(),
                hint: Hint::Run(hint.clone()),
            },
        );
    }
    loop {
        let e = s.next().await.expect("an event");
        if e.event == "resync" {
            break;
        }
        assert_eq!(e.event, "run", "{e:?}");
    }
}

#[tokio::test]
async fn a_change_through_one_server_reaches_another_and_stopping_ends_streams() {
    let Some(mut f) = Fixture::new("events-servers").await else {
        return;
    };
    let mut other = f.s.another().await;
    let mut s = open(&f, &other.url, "acme", "").await;
    let run = f.trigger().await;
    let mut seen = Seen::default();
    seen.until(&mut s, |s| s.run(&run).is_some()).await;
    // The project the run made, announced on the other server too.
    assert_eq!(seen.projects, [(run.project.clone(), 0)]);

    // Stopping ends the stream rather than holding the server up.
    let (done, took) = other.stop().await;
    done.unwrap();
    assert!(took < Duration::from_secs(5), "{took:?}");
    while let Some(e) = s.next().await {
        assert!(
            matches!(e.event.as_str(), "run" | "job" | "project"),
            "{e:?}"
        );
    }
    let _ = f.s.stop().await;
}
