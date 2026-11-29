//! Log rows through the API: `…/rows`, `…/groups` and `…/rows/stream`.

use kiln_api::{GroupKind, LogGroups, LogRows, MarkLevel, Run};
use kiln_pipeline::ir;
use kiln_runner_proto::kiln::runner::v1 as rp;
use kiln_server::testing::TEST_TOKEN;

use crate::runners::{Fixture, Runner, event};
use crate::sse::SseStream;

/// A chunk of `step`'s output (`None`: the setup), `kiln` if Kiln says it.
fn chunk(seq: u64, step: Option<u32>, offset: u64, data: &str, kiln: bool) -> rp::JobEvent {
    use rp::__buffa::oneof::log_chunk::Stream;
    event(
        seq,
        rp::LogChunk {
            stream: Some(match step {
                Some(i) => Stream::Step(i),
                None => Stream::Setup(true),
            }),
            offset,
            data: data.as_bytes().to_vec(),
            kiln,
            ..Default::default()
        }
        .into(),
    )
}

fn started(seq: u64, step: u32) -> rp::JobEvent {
    event(
        seq,
        ir::StepStarted {
            step,
            ..Default::default()
        }
        .into(),
    )
}

async fn rows(f: &Fixture, run: &Run, query: &str) -> LogRows {
    let r = f
        .get(&format!(
            "/api/v1/orgs/acme/projects/{}/runs/{}/jobs/build/rows{query}",
            run.project, run.number
        ))
        .await;
    assert_eq!(r.status(), 200, "{query}");
    r.json().await.unwrap()
}

async fn groups(f: &Fixture, run: &Run) -> LogGroups {
    f.get(&format!(
        "/api/v1/orgs/acme/projects/{}/runs/{}/jobs/build/groups",
        run.project, run.number
    ))
    .await
    .json()
    .await
    .unwrap()
}

const SETUP: &str = "kiln: running on host\n";
const STEP: &str = "\x1b[32mok\x1b[0m 10%\r\x1b[2K\x1b[32mok\x1b[0m 100%\n::group::Deps\nfetching\n::endgroup::\n::error file=src/a.rs,line=3::boom\ntail 50%";

#[tokio::test]
async fn a_logs_rows_groups_and_live_area() {
    let Some(f) = Fixture::new("rows-api").await else {
        return;
    };
    let run = f.trigger().await;
    let r = Runner::register(&f.s, &["linux"]).await;
    let a = r.take().await;
    r.push(
        &a,
        vec![
            chunk(1, None, 0, SETUP, true),
            started(2, 0),
            chunk(3, Some(0), SETUP.len() as u64, STEP, false),
        ],
    )
    .await
    .unwrap();

    // While it runs: the setup's row is final, the step's are live.
    let now = rows(&f, &run, "").await;
    assert_eq!((now.total, now.complete), (1, false));
    assert_eq!(now.rows[0].plain, "kiln: running on host");
    assert!(now.rows[0].kiln);
    let live: Vec<&str> = now.live.iter().map(|r| r.plain.as_str()).collect();
    assert_eq!(live[0], "ok 100%");
    assert_eq!(*live.last().unwrap(), "tail 50%");
    assert!(now.live.iter().all(|r| r.n == 0));
    assert!(!now.styles.is_empty(), "green");

    r.push(
        &a,
        vec![chunk(
            4,
            Some(0),
            (SETUP.len() + STEP.len()) as u64,
            " 100%\n",
            false,
        )],
    )
    .await
    .unwrap();
    r.complete(&a, "failure").await.unwrap();

    let done = rows(&f, &run, "").await;
    assert!(done.complete && done.live.is_empty());
    let plain: Vec<&str> = done.rows.iter().map(|r| r.plain.as_str()).collect();
    assert_eq!(
        plain,
        [
            "kiln: running on host",
            "ok 100%",
            "Deps",
            "fetching",
            "boom",
            "tail 50% 100%"
        ]
    );
    let ns: Vec<u64> = done.rows.iter().map(|r| r.n).collect();
    assert_eq!(ns, [1, 2, 3, 4, 5, 6]);
    assert_eq!(done.rows[1].rewritten, 1);
    let mark = done.rows[4].mark.as_ref().unwrap();
    assert_eq!(
        (mark.level, mark.file.as_deref(), mark.line),
        (MarkLevel::Error, Some("src/a.rs"), Some(3))
    );
    let green = done.rows[1].spans[0].style;
    assert!(done.styles.contains_key(&green), "{:?}", done.styles);

    // Pages, the tail, and text only.
    let page = rows(&f, &run, "?from=2&to=3").await;
    assert_eq!(page.rows.iter().map(|r| r.n).collect::<Vec<_>>(), [2, 3]);
    let tail = rows(&f, &run, "?tail=2").await;
    assert_eq!(tail.rows.iter().map(|r| r.n).collect::<Vec<_>>(), [5, 6]);
    let text = rows(&f, &run, "?fields=plain").await;
    assert!(text.rows.iter().all(|r| r.spans.is_empty()) && text.styles.is_empty());
    assert_eq!(text.rows[1].plain, "ok 100%");
    let bad = f
        .get(&format!(
            "/api/v1/orgs/acme/projects/{}/runs/{}/jobs/build/rows?tail=1&from=1",
            run.project, run.number
        ))
        .await;
    assert_eq!(bad.status(), 400);

    // The setup and the step, titled with its name, and the program's
    // group inside it.
    let g = groups(&f, &run).await;
    assert!(g.complete);
    let tree: Vec<(GroupKind, &str, u64, Option<u64>)> = g
        .groups
        .iter()
        .map(|g| (g.kind, g.title.as_str(), g.first, g.last))
        .collect();
    assert_eq!(
        tree,
        [
            (GroupKind::Setup, "", 1, Some(1)),
            (GroupKind::Step, "compile", 2, Some(6)),
            (GroupKind::Group, "Deps", 3, Some(4)),
        ]
    );
    assert_eq!(g.groups[2].parent, Some(g.groups[1].id));
}

#[tokio::test]
async fn rows_stream_live_and_resume_by_row() {
    let Some(f) = Fixture::new("rows-stream").await else {
        return;
    };
    let run = f.trigger().await;
    let r = Runner::register(&f.s, &["linux"]).await;
    let a = r.take().await;
    let url = format!(
        "{}/api/v1/orgs/acme/projects/{}/runs/{}/jobs/build/rows/stream",
        f.s.url, run.project, run.number
    );
    let open = |last: Option<&str>| {
        let mut req = f.http.get(&url).bearer_auth(TEST_TOKEN);
        if let Some(id) = last {
            req = req.header("last-event-id", id);
        }
        SseStream::open(req)
    };
    let mut s = open(None).await;

    r.push(
        &a,
        vec![
            chunk(1, None, 0, "one\ntwo\n", false),
            chunk(2, Some(0), 8, "work 5%", false),
        ],
    )
    .await
    .unwrap();
    // The setup's rows become final once the step starts; the step's line
    // is live.
    let e = s.next().await.unwrap();
    assert_eq!(
        (e.event.as_str(), e.id.as_deref()),
        ("rows", Some("2")),
        "{e:?}"
    );
    assert_eq!(e.data["rows"][1]["plain"], "two");
    let e = s.next().await.unwrap();
    assert_eq!(e.event, "live");
    assert_eq!(e.data["rows"][0]["plain"], "work 5%");

    r.push(&a, vec![chunk(3, Some(0), 15, "\rwork 100%\n", false)])
        .await
        .unwrap();
    let e = s.next().await.unwrap();
    assert_eq!(e.event, "live");
    assert_eq!(e.data["rows"][0]["plain"], "work 100%");

    // A reconnect after row 1 gets row 2 again, then the live area.
    let mut again = open(Some("1")).await;
    let e = again.next().await.unwrap();
    assert_eq!((e.event.as_str(), e.id.as_deref()), ("rows", Some("2")));
    assert_eq!(e.data["rows"].as_array().unwrap().len(), 1);
    assert_eq!(again.next().await.unwrap().event, "live");
    drop(again);

    r.complete(&a, "success").await.unwrap();
    let e = s.next().await.unwrap();
    assert_eq!(
        (e.event.as_str(), e.id.as_deref()),
        ("rows", Some("3")),
        "{e:?}"
    );
    assert_eq!(e.data["rows"][0]["plain"], "work 100%");
    let e = s.next().await.unwrap();
    assert_eq!(e.event, "live");
    assert_eq!(
        e.data["rows"],
        serde_json::json!([]),
        "the live area is gone"
    );
    let e = s.next().await.unwrap();
    assert_eq!(e.event, "end");
    assert_eq!(e.data["result"], "success");
    assert!(s.next().await.is_none());
}

#[tokio::test]
async fn search_and_overview() {
    let Some(f) = Fixture::new("rows-search").await else {
        return;
    };
    let run = f.trigger().await;
    let r = Runner::register(&f.s, &["linux"]).await;
    let a = r.take().await;
    let step = "::group::Deps\nfetching\n::endgroup::\nBoom here and boom there\n::warning::careful\n::error::BOOM\ndone\n";
    r.push(
        &a,
        vec![
            chunk(1, None, 0, SETUP, true),
            started(2, 0),
            chunk(3, Some(0), SETUP.len() as u64, step, false),
        ],
    )
    .await
    .unwrap();
    r.complete(&a, "failure").await.unwrap();
    // Rows: 1 setup, 2 Deps, 3 fetching, 4 Boom..., 5 careful, 6 BOOM, 7 done.
    let get = |query: String| {
        let f = &f;
        let run = &run;
        async move {
            f.get(&format!(
                "/api/v1/orgs/acme/projects/{}/runs/{}/jobs/build/rows/{query}",
                run.project, run.number
            ))
            .await
        }
    };
    let search = |query: &'static str| {
        let get = &get;
        async move {
            let r = get(format!("search?{query}")).await;
            assert_eq!(r.status(), 200, "{query}");
            r.json::<kiln_api::LogSearch>().await.unwrap()
        }
    };

    // Inside a folded group too.
    let s = search("q=fetch").await;
    assert_eq!((s.hits.len(), s.hits[0].n, s.total), (1, 3, 7));
    // Case is ignored unless asked for; ranges are in characters.
    let s = search("q=boom").await;
    let hits: Vec<(u64, Vec<[u32; 2]>)> = s.hits.iter().map(|h| (h.n, h.ranges.clone())).collect();
    assert_eq!(hits, [(4, vec![[0, 4], [14, 18]]), (6, vec![[0, 4]])]);
    let s = search("q=boom&case=true").await;
    assert_eq!(s.hits.iter().map(|h| h.n).collect::<Vec<_>>(), [4]);
    let s = search("q=%5Ef.*g%24&regex=true").await;
    assert_eq!(s.hits.iter().map(|h| h.n).collect::<Vec<_>>(), [3]);
    // A page at a time.
    let s = search("q=boom&limit=1").await;
    assert_eq!((s.hits[0].n, s.next), (4, Some(5)));
    let s = search("q=boom&limit=1&from=5").await;
    assert_eq!((s.hits[0].n, s.next), (6, Some(7)));
    assert_eq!(get("search?q=(&regex=true".into()).await.status(), 400);
    assert_eq!(get("search?q=".into()).await.status(), 400);

    let o: kiln_api::LogOverview = get("overview?buckets=3".into()).await.json().await.unwrap();
    assert_eq!((o.total, o.first_error), (7, Some(6)));
    let b: Vec<(u64, u64, u32, u32, Option<u32>)> = o
        .buckets
        .iter()
        .map(|b| (b.first, b.last, b.errors, b.warnings, b.step))
        .collect();
    assert_eq!(
        b,
        [
            (1, 2, 0, 0, None),
            (3, 4, 0, 0, Some(0)),
            (5, 7, 1, 1, Some(0))
        ]
    );
    assert!(
        o.buckets
            .iter()
            .all(|b| b.first_ts > 0 && b.last_ts >= b.first_ts)
    );
    assert_eq!(get("overview?buckets=0".into()).await.status(), 400);
    // More buckets than rows: one row each.
    let o: kiln_api::LogOverview = get("overview?buckets=50".into())
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(o.buckets.len(), 7);
}
