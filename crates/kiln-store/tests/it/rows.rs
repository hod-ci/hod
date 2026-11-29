//! Log rows built as batches are stored (rows.rs).

use kiln_api::GroupKind;
use kiln_store::logs::{DEFAULT_LOG_LIMIT, Event};
use kiln_store::rows::{Models, decode};
use kiln_store::testing::database;
use kiln_store::{OrgId, Store};
use sqlx::types::time::OffsetDateTime;
use uuid::Uuid;

use crate::runners::{dispatch, runner, setup};

async fn running_job(store: &Store) -> (OrgId, Uuid) {
    let (org, _, _) = setup(store, &[("a", &[])]).await;
    let (_, r) = store
        .register_runner(b"token", runner("r", &[], b"c1"))
        .await
        .unwrap()
        .unwrap();
    let (job, _, _) = dispatch(store, org, r, &[]).await.unwrap();
    (org, job)
}

fn log(offset: u64, data: &[u8], step: Option<u32>) -> Event<'_> {
    Event::Log {
        offset,
        data,
        at: OffsetDateTime::from_unix_timestamp(1_700_000_000).unwrap(),
        step,
        kiln: false,
    }
}

/// Every final row of the job's log so far.
async fn rows(store: &Store, org: OrgId, job: Uuid) -> Vec<kiln_api::LogRow> {
    let mut out = Vec::new();
    for s in store
        .log_segments(org, job, 1, None, 1, u64::MAX >> 1)
        .await
        .unwrap()
    {
        out.extend(decode(s.data.as_ref().unwrap()).unwrap());
    }
    out
}

#[tokio::test]
async fn batches_become_rows_with_styles_groups_and_marks() {
    let Some(store) = database().await else {
        return;
    };
    let (org, job) = running_job(&store).await;
    let models = Models::default();
    let a: &[u8] = b"pulling\n";
    let b: &[u8] =
        b"\x1b[31mbuild\x1b[0m 10%\r\x1b[2K\x1b[31mbuild\x1b[0m 100%\n::error file=x.rs,line=2::bad\nlast";
    let s = store
        .store_events(
            org,
            job,
            1,
            &[(1, log(0, a, None)), (2, log(a.len() as u64, b, Some(0)))],
            DEFAULT_LOG_LIMIT,
            &models,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(s.rows.len(), 1);
    // The setup's row is final (its part ended); the step's are live.
    assert_eq!(s.rows[0].rows.len(), 1);
    let live: Vec<&str> = s.rows[0].live.iter().map(|r| r.plain.as_str()).collect();
    assert_eq!(
        live,
        ["build 100%", "::error file=x.rs,line=2::bad", "last"]
    );

    let rows = rows(&store, org, job).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].plain, "pulling", "plain comes back from the spans");

    let m = store.log_model(org, job, 1, None).await.unwrap().unwrap();
    assert_eq!(
        (m.rows, m.fed, m.finished),
        (1, (a.len() + b.len()) as u64, false)
    );
    let groups = store.log_groups(org, job, 1, None).await.unwrap();
    // The step's group opens with its first final row.
    assert_eq!(groups.len(), 1);
    assert_eq!(
        (groups[0].kind, groups[0].last),
        (GroupKind::Setup, Some(1))
    );
    let styles = store.log_styles(org, job, 1, None, &[0, 1]).await.unwrap();
    assert_eq!(styles.len(), 2, "the default style and red: {styles:?}");
    assert!(
        store.log_marks(org, job, 1, None).await.unwrap().is_empty(),
        "still live"
    );
}

#[tokio::test]
async fn a_restarted_server_carries_on_mid_sequence() {
    let Some(store) = database().await else {
        return;
    };
    let (org, job) = running_job(&store).await;
    let mut lines = Vec::new();
    for i in 0..60 {
        lines.extend_from_slice(format!("\x1b[3{}mline {i}\x1b[0m\n", i % 8).as_bytes());
    }
    // Cut inside an escape sequence and inside a character.
    let cut = lines.len() / 2 - 3;
    let (first, rest) = lines.split_at(cut);
    let mut tail = rest.to_vec();
    tail.extend_from_slice("ü\n".as_bytes());
    let tail_cut = tail.len() - 2;
    let (second, third) = tail.split_at(tail_cut);
    let batches = [first, second, third];
    let mut offset = 0;
    for (seq, bytes) in batches.iter().enumerate() {
        // A new server each time: no cached model.
        store
            .store_events(
                org,
                job,
                1,
                &[(seq as u64 + 1, log(offset, bytes, Some(0)))],
                DEFAULT_LOG_LIMIT,
                &Models::default(),
            )
            .await
            .unwrap()
            .unwrap();
        offset += bytes.len() as u64;
    }
    let rows = rows(&store, org, job).await;
    let plain: Vec<&str> = rows.iter().map(|r| r.plain.as_str()).collect();
    let want: Vec<String> = (0..12).map(|i| format!("line {i}")).collect();
    assert_eq!(plain, want, "the 12 rows that left the live area");
    let m = store.log_model(org, job, 1, None).await.unwrap().unwrap();
    let live = kiln_log::Model::restore(&m.state).unwrap().live();
    assert_eq!(live.last().unwrap().plain, "ü");
    assert_eq!(live[0].plain, "line 12");
}

#[tokio::test]
async fn a_cached_model_that_fell_behind_is_not_used() {
    let Some(store) = database().await else {
        return;
    };
    let (org, job) = running_job(&store).await;
    let (here, there) = (Models::default(), Models::default());
    // Another server stores the second batch: this one's cached model is
    // behind, and must not be used.
    for (seq, (bytes, models)) in [
        (b"a\n".as_slice(), &here),
        (b"b\n", &there),
        (b"c\n", &here),
    ]
    .into_iter()
    .enumerate()
    {
        store
            .store_events(
                org,
                job,
                1,
                &[(seq as u64 + 1, log(seq as u64 * 2, bytes, None))],
                DEFAULT_LOG_LIMIT,
                models,
            )
            .await
            .unwrap()
            .unwrap();
    }
    let m = store.log_model(org, job, 1, None).await.unwrap().unwrap();
    let live: Vec<String> = kiln_log::Model::restore(&m.state)
        .unwrap()
        .live()
        .into_iter()
        .map(|r| r.plain)
        .collect();
    assert_eq!(live, ["a", "b", "c"]);
}

#[tokio::test]
async fn the_log_limit_is_noted_by_kiln_and_stays_passed() {
    let Some(store) = database().await else {
        return;
    };
    let (org, job) = running_job(&store).await;
    let models = Models::default();
    let limit = 1 << 20;
    let big = vec![b'x'; (limit + 10) as usize];
    let s = store
        .store_events(org, job, 1, &[(1, log(0, &big, None))], limit, &models)
        .await
        .unwrap()
        .unwrap();
    assert!(s.over_limit);
    let live = &s.rows[0].live;
    let notice = live.last().unwrap();
    assert!(
        notice.kiln && notice.plain.contains("passed the limit of 1 MiB"),
        "{notice:?}"
    );
    let s = store
        .store_events(
            org,
            job,
            1,
            &[(2, log(big.len() as u64, b"more", None))],
            limit,
            &models,
        )
        .await
        .unwrap()
        .unwrap();
    assert!(
        s.over_limit,
        "still past it: a stop that failed after the crossing batch is tried again"
    );
    assert!(s.rows.is_empty(), "nothing past the limit is stored");
}

#[tokio::test]
async fn services_have_rows_of_their_own() {
    let Some(store) = database().await else {
        return;
    };
    let (org, job) = running_job(&store).await;
    let s = store
        .store_events(
            org,
            job,
            1,
            &[(
                1,
                Event::ServiceLog {
                    service: "db",
                    offset: 0,
                    data: b"ready\n",
                    at: OffsetDateTime::now_utc(),
                },
            )],
            DEFAULT_LOG_LIMIT,
            &Models::default(),
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(s.rows[0].service.as_deref(), Some("db"));
    assert_eq!(s.rows[0].live[0].plain, "ready");
    assert!(store.log_model(org, job, 1, None).await.unwrap().is_none());
    assert!(
        store
            .log_model(org, job, 1, Some("db"))
            .await
            .unwrap()
            .is_some()
    );
}
