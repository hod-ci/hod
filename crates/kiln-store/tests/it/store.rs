//! The store against a real Postgres (kiln_store::testing). Skipped when no
//! Postgres is available.

use kiln_api::{ReasonCode, RunResult, RunStatus};
use kiln_store::testing::database;
use kiln_store::{Ending, RunFilter};

#[tokio::test]
async fn migrations_are_idempotent() {
    let Some(store) = database().await else {
        return;
    };
    store.migrate().await.unwrap();
    store.ping().await.unwrap();
}

#[tokio::test]
#[expect(
    clippy::disallowed_methods,
    reason = "the store's own test of the lookup kiln-server keeps to its auth module"
)]
async fn ensure_org_creates_once() {
    let Some(store) = database().await else {
        return;
    };
    assert_eq!(store.org("acme").await.unwrap(), None);
    let a = store.ensure_org("acme").await.unwrap();
    let b = store.ensure_org("acme").await.unwrap();
    assert_eq!(a, b);
    assert_eq!(store.org("acme").await.unwrap(), Some(a));
    let other = store.ensure_org("globex").await.unwrap();
    assert_ne!(a, other);
}

#[tokio::test]
async fn server_keys_are_generated_once() {
    let Some(store) = database().await else {
        return;
    };
    let k1 = store.server_key("blob-urls").await.unwrap();
    let k2 = store.server_key("blob-urls").await.unwrap();
    assert_eq!(k1.len(), 32);
    assert_eq!(k1, k2);
    assert_ne!(k1, store.server_key("other").await.unwrap());
}

#[tokio::test]
async fn schema_has_the_dispatch_index_and_org_first_keys() {
    let Some(store) = database().await else {
        return;
    };
    let indexes: Vec<String> =
        sqlx::query_scalar("SELECT indexdef FROM pg_indexes WHERE tablename = 'jobs'")
            .fetch_all(store.pool())
            .await
            .unwrap();
    assert!(
        indexes
            .iter()
            .any(|d| d.contains("(org_id, queued_at)") && d.contains("'queued'")),
        "{indexes:#?}"
    );
    // Every org-data table's primary key starts with org_id (ADR-0011).
    // Server-wide tables are not org data: server_keys, oidc_keys, the
    // signing keys every org's issuer publishes, the web UI's sessions and
    // login codes, `kiln login` codes (found by the code alone), sign-ins
    // under way, and users and their identities,
    // which can belong to several orgs.
    let firsts: Vec<(String, String)> = sqlx::query_as(
        "SELECT t.relname::text, a.attname::text
         FROM pg_index i
         JOIN pg_class t ON t.oid = i.indrelid
         JOIN pg_namespace n ON n.oid = t.relnamespace
         JOIN pg_attribute a ON a.attrelid = t.oid AND a.attnum = i.indkey[0]
         WHERE i.indisprimary AND n.nspname = 'public'
           AND t.relname NOT IN ('orgs', 'server_keys', 'oidc_keys', 'reason_codes',
                                 'ui_sessions', 'ui_login_codes', 'login_attempts', 'users',
                                 'identities', 'cli_codes',
                                 '_sqlx_migrations')",
    )
    .fetch_all(store.pool())
    .await
    .unwrap();
    assert!(firsts.len() >= 8, "{firsts:?}");
    for (table, first) in firsts {
        assert_eq!(
            first, "org_id",
            "{table}'s primary key must start with org_id"
        );
    }
    // Every foreign key has an index that starts with its columns, so
    // deleting what it refers to (retention, cascades) doesn't scan the
    // table. Reason codes are never deleted.
    let unindexed: Vec<String> = sqlx::query_scalar(
        "SELECT c.conrelid::regclass::text || ' ' || c.conname
         FROM pg_constraint c
         WHERE c.contype = 'f' AND c.confrelid <> 'reason_codes'::regclass
           AND NOT EXISTS (
               SELECT 1 FROM pg_index i
               WHERE i.indrelid = c.conrelid
                 AND (SELECT array_agg(k ORDER BY k)
                      FROM unnest((i.indkey::int2[])[0:cardinality(c.conkey) - 1]) k)
                   = (SELECT array_agg(k ORDER BY k) FROM unnest(c.conkey) k))",
    )
    .fetch_all(store.pool())
    .await
    .unwrap();
    assert!(
        unindexed.is_empty(),
        "foreign keys without an index: {unindexed:?}"
    );
}

fn new_run(project: uuid::Uuid, jobs: &[&str]) -> kiln_store::NewRun {
    kiln_store::NewRun {
        project_id: project,
        forge: None,
        group: None,
        actor_user: None,
        title: String::new(),
        actor: String::new(),
        trigger: "manual".into(),
        sha: "a".repeat(40),
        git_ref: "refs/heads/main".into(),
        event: vec![1, 2, 3],
        pipeline_ir: vec![4, 5],
        jobs: jobs
            .iter()
            .map(|n| kiln_store::NewJob {
                name: n.to_string(),
                needs: vec![],
                runs_on: vec![],
                capabilities: vec![],
                ..Default::default()
            })
            .collect(),
    }
}

#[tokio::test]
async fn projects_are_found_by_repo_url() {
    let Some(store) = database().await else {
        return;
    };
    let org = store.ensure_org("acme").await.unwrap();
    let (a, created) = store
        .ensure_project(org, "https://x.test/a/app", "app", "main")
        .await
        .unwrap();
    assert!(created);
    // The same repository again: found, not created, its branch updated.
    let (again, created) = store
        .ensure_project(org, "https://x.test/a/app", "app", "trunk")
        .await
        .unwrap();
    assert!(!created);
    assert_eq!(a.id, again.id);
    assert_eq!(again.default_branch, "trunk");
    // Another repository with the same last path segment gets a new name.
    let b = store
        .ensure_project(org, "https://x.test/b/app", "app", "main")
        .await
        .unwrap()
        .0;
    assert_ne!(a.id, b.id);
    assert_eq!(b.name, "app-2");
    let names: Vec<_> = store
        .list_projects(org, &kiln_store::Visible::All)
        .await
        .unwrap()
        .into_iter()
        .map(|p| p.name)
        .collect();
    assert_eq!(names, ["app", "app-2"]);
}

#[tokio::test]
async fn runs_are_numbered_listed_and_org_scoped() {
    let Some(store) = database().await else {
        return;
    };
    let org = store.ensure_org("acme").await.unwrap();
    let other = store.ensure_org("globex").await.unwrap();
    let p = store
        .ensure_project(org, "https://x.test/app", "app", "main")
        .await
        .unwrap()
        .0;
    let mut ids = Vec::new();
    for i in 1..=3 {
        let mut run = new_run(p.id, &["b", "a"]);
        if i == 2 {
            run.git_ref = "refs/heads/feat".into();
            run.sha = "b".repeat(40);
        }
        let mut tx = store.begin(org).await.unwrap();
        let (id, number) = tx.create_run(run).await.unwrap();
        tx.commit().await.unwrap();
        assert_eq!(number, i);
        ids.push(id);
    }
    // A transaction dropped without commit leaves nothing behind, and its
    // number is not used.
    {
        let mut tx = store.begin(org).await.unwrap();
        tx.create_run(new_run(p.id, &["a"])).await.unwrap();
    }
    let (run, jobs) = store.get_run(org, ids[0]).await.unwrap().unwrap();
    assert_eq!(
        (run.number, run.status.as_str(), run.project.as_str()),
        (1, "queued", "app")
    );
    let names: Vec<_> = jobs
        .iter()
        .map(|j| (j.name.as_str(), j.status.as_str()))
        .collect();
    assert_eq!(names, [("a", "pending"), ("b", "pending")]);

    let (by_number, _) = store
        .get_run_by_number(org, "app", 2)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(by_number.id, ids[1]);
    assert!(
        store
            .get_run_by_number(org, "app", 9)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        store
            .get_run_by_number(other, "app", 2)
            .await
            .unwrap()
            .is_none()
    );
    assert!(store.project(org, "app").await.unwrap().is_some());
    assert!(store.project(other, "app").await.unwrap().is_none());

    let all = RunFilter::default();
    let app = RunFilter {
        project: Some("app"),
        ..all
    };
    let page = store.list_runs(org, &all, None, 2).await.unwrap();
    assert_eq!(page.iter().map(|r| r.number).collect::<Vec<_>>(), [3, 2]);
    let next = store
        .list_runs(org, &app, Some(page[1].id), 2)
        .await
        .unwrap();
    assert_eq!(next.iter().map(|r| r.number).collect::<Vec<_>>(), [1]);
    let numbers = |runs: Vec<kiln_store::Run>| runs.iter().map(|r| r.number).collect::<Vec<_>>();
    let main = RunFilter {
        git_ref: Some("refs/heads/main"),
        ..app
    };
    assert_eq!(
        numbers(store.list_runs(org, &main, None, 10).await.unwrap()),
        [3, 1]
    );
    let b = "b".repeat(40);
    let feat_b = RunFilter {
        git_ref: Some("refs/heads/feat"),
        sha: Some(&b),
        ..app
    };
    assert_eq!(
        numbers(store.list_runs(org, &feat_b, None, 10).await.unwrap()),
        [2]
    );
    let main_b = RunFilter {
        sha: Some(&b),
        ..main
    };
    assert!(
        store
            .list_runs(org, &main_b, None, 10)
            .await
            .unwrap()
            .is_empty()
    );
    let nope = RunFilter {
        project: Some("nope"),
        ..all
    };
    assert!(
        store
            .list_runs(org, &nope, None, 10)
            .await
            .unwrap()
            .is_empty()
    );

    // Another org sees none of it.
    assert!(store.get_run(other, ids[0]).await.unwrap().is_none());
    assert!(
        store
            .list_runs(other, &RunFilter::default(), None, 10)
            .await
            .unwrap()
            .is_empty()
    );
    let mut tx = store.begin(other).await.unwrap();
    assert!(tx.lock_run(ids[0]).await.unwrap().is_none());
    assert!(store.job_lease(other, jobs[0].id).await.unwrap().is_none());
    assert_eq!(
        store.job_lease(org, jobs[0].id).await.unwrap().unwrap().run,
        ids[0]
    );
}

#[tokio::test]
async fn job_and_run_transitions_stamp_times() {
    let Some(store) = database().await else {
        return;
    };
    let org = store.ensure_org("acme").await.unwrap();
    let p = store
        .ensure_project(org, "https://x.test/app", "app", "main")
        .await
        .unwrap()
        .0;
    let mut tx = store.begin(org).await.unwrap();
    let (run, _) = tx.create_run(new_run(p.id, &["a"])).await.unwrap();
    let locked = tx.lock_run(run).await.unwrap().unwrap();
    assert_eq!(
        (locked.event, locked.pipeline_ir, locked.cancelled),
        (vec![1, 2, 3], vec![4, 5], false)
    );
    let job = tx.jobs(run).await.unwrap()[0].id;
    tx.queue_job(job).await.unwrap();
    tx.end_job(
        job,
        &Ending::new(ReasonCode::Cancelled, "the run was cancelled"),
    )
    .await
    .unwrap();
    tx.mark_cancelled(
        run,
        &kiln_store::Ending::new(kiln_api::ReasonCode::Cancelled, "the run was cancelled"),
    )
    .await
    .unwrap();
    tx.set_run_status(run, RunStatus::Ended, Some(RunResult::Cancelled), false)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let (r, jobs) = store.get_run(org, run).await.unwrap().unwrap();
    assert!(r.cancelled && r.finished_at.is_some() && r.started_at.is_none());
    assert_eq!(
        (r.status.as_str(), r.result.map(|v| v.as_str()), r.attempt),
        ("ended", Some("cancelled"), 1)
    );
    let j = &jobs[0];
    assert!(j.queued_at.is_some() && j.finished_at.is_some(), "{j:?}");
    assert_eq!(
        (
            j.status.as_str(),
            j.result.map(|v| v.as_str()),
            j.reason_code.map(|v| v.as_str())
        ),
        ("ended", Some("cancelled"), Some("cancelled"))
    );
    assert_eq!(j.reason, "the run was cancelled");

    // A rerun: the run's next attempt, and the job back to pending.
    let mut tx = store.begin(org).await.unwrap();
    tx.lock_run(run).await.unwrap();
    assert_eq!(tx.next_run_attempt(run).await.unwrap(), 2);
    tx.reset_job(job, 2).await.unwrap();
    tx.set_run_status(run, RunStatus::Queued, None, false)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let (r, jobs) = store.get_run(org, run).await.unwrap().unwrap();
    assert!(!r.cancelled && r.finished_at.is_none());
    assert_eq!((r.status.as_str(), r.attempt), ("queued", 2));
    let j = &jobs[0];
    assert_eq!(
        (
            j.status.as_str(),
            j.result.map(|v| v.as_str()),
            j.run_attempt
        ),
        ("pending", None, 2)
    );
    assert!(j.reason.is_empty() && j.finished_at.is_none() && j.queued_at.is_none());
}

/// The database's reason codes, and the result each gives, are the API's.
#[tokio::test]
async fn reason_codes_match_the_api() {
    let Some(store) = database().await else {
        return;
    };
    let mut rows: Vec<(String, String)> =
        sqlx::query_as("SELECT code, result FROM reason_codes ORDER BY code")
            .fetch_all(store.pool())
            .await
            .unwrap();
    rows.sort();
    let mut api: Vec<(String, String)> = ReasonCode::ALL
        .iter()
        .map(|c| (c.as_str().to_string(), c.result().as_str().to_string()))
        .collect();
    api.sort();
    assert_eq!(rows, api);
}

#[tokio::test]
async fn old_test_databases_are_pruned() {
    use std::time::{Duration, SystemTime};

    use sqlx::Connection;
    use uuid::{NoContext, Timestamp, Uuid};

    let Some(admin) = kiln_store::testing::admin_url() else {
        return;
    };
    let at = |t: SystemTime| {
        let d = t.duration_since(SystemTime::UNIX_EPOCH).unwrap();
        let ts = Timestamp::from_unix(NoContext, d.as_secs(), d.subsec_nanos());
        format!("kiln_test_{}", Uuid::new_v7(ts).simple())
    };
    let now = SystemTime::now();
    let old = at(now - Duration::from_secs(2 * 3600));
    let new = at(now);
    let mut conn = sqlx::PgConnection::connect(&admin).await.unwrap();
    for name in [&old, &new] {
        sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {name}")))
            .execute(&mut conn)
            .await
            .unwrap();
    }

    kiln_store::testing::prune_databases(&admin, now - Duration::from_secs(3600)).await;

    let exists = |name: String| {
        let admin = admin.clone();
        async move {
            let mut conn = sqlx::PgConnection::connect(&admin).await.unwrap();
            sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS (SELECT FROM pg_database WHERE datname = $1)",
            )
            .bind(name)
            .fetch_one(&mut conn)
            .await
            .unwrap()
        }
    };
    assert!(!exists(old).await, "the old database is dropped");
    assert!(exists(new.clone()).await, "a recent database is kept");
    sqlx::query(sqlx::AssertSqlSafe(format!("DROP DATABASE {new}")))
        .execute(&mut conn)
        .await
        .unwrap();
}

#[tokio::test]
async fn advisory_locks_are_held_by_one_holder_until_released_or_dropped() {
    let Some(store) = database().await else {
        return;
    };
    let lock = store.try_advisory_lock(42).await.unwrap().unwrap();
    assert!(store.try_advisory_lock(42).await.unwrap().is_none());
    lock.release().await.unwrap();

    // Dropped (its holder panicked, say): Postgres releases it with the
    // closed connection, which takes it a moment to notice.
    let named = store.try_named_lock(7, "org-a").await.unwrap().unwrap();
    assert!(store.try_named_lock(7, "org-a").await.unwrap().is_none());
    assert!(
        store.try_named_lock(7, "org-b").await.unwrap().is_some(),
        "another name is another lock"
    );
    drop(named);
    let mut again = None;
    for _ in 0..50 {
        again = store.try_named_lock(7, "org-a").await.unwrap();
        if again.is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(again.is_some(), "a dropped lock is released");
}

#[tokio::test]
async fn connections_are_named_and_have_timeouts() {
    let Some(store) = database().await else {
        return;
    };
    let show = |name: &'static str| {
        let store = store.clone();
        async move {
            sqlx::query_scalar::<_, String>("SELECT current_setting($1)")
                .bind(name)
                .fetch_one(store.pool())
                .await
                .unwrap()
        }
    };
    assert_eq!(show("application_name").await, "kiln-server");
    assert_eq!(show("statement_timeout").await, "30s");
    assert_eq!(show("lock_timeout").await, "10s");
    assert_eq!(show("idle_in_transaction_session_timeout").await, "1min");
}

#[tokio::test]
async fn a_test_clock_moves_the_databases_time_on_every_connection() {
    use kiln_store::Clock;
    let clock = Clock::test();
    let Some(store) = kiln_store::testing::database_with_clock(clock.clone()).await else {
        return;
    };
    let now = || async {
        sqlx::query_scalar::<_, time::OffsetDateTime>("SELECT kiln_now()")
            .fetch_one(store.pool())
            .await
            .unwrap()
    };
    let before = now().await;
    // Hold a few connections, so the pool has more than one to hand out.
    let held = hold_connections(&store, 4).await;
    drop(held);
    clock.advance(std::time::Duration::from_secs(3600));
    for _ in 0..8 {
        let after = now().await;
        assert!(
            after - before >= time::Duration::hours(1),
            "{before} → {after}"
        );
    }
    // The Rust side agrees with Postgres.
    assert!((clock.now() - now().await).abs() < time::Duration::seconds(5));
}

async fn hold_connections(
    store: &kiln_store::Store,
    n: usize,
) -> Vec<sqlx::pool::PoolConnection<sqlx::Postgres>> {
    let mut held = Vec::new();
    for _ in 0..n {
        held.push(store.pool().acquire().await.unwrap());
    }
    held
}

/// Every query reads the time from `kiln_now()`, which a test clock moves
/// (kiln_store::clock), never from `now()` itself.
#[test]
fn queries_read_the_time_from_kiln_now() {
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut bad = Vec::new();
    let mut stack = vec![src];
    while let Some(dir) = stack.pop() {
        for e in std::fs::read_dir(&dir).unwrap() {
            let path = e.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|x| x == "rs") {
                let text = std::fs::read_to_string(&path).unwrap();
                for (i, line) in text.lines().enumerate() {
                    if line.trim_start().starts_with("//") {
                        continue;
                    }
                    let mut rest = line;
                    while let Some(at) = rest.find("now()") {
                        let before = rest[..at].chars().next_back();
                        if !before.is_some_and(|c| {
                            c == '_' || c == ':' || c == '.' || c.is_alphanumeric()
                        }) {
                            bad.push(format!("{}:{}: {}", path.display(), i + 1, line.trim()));
                        }
                        rest = &rest[at + 5..];
                    }
                }
            }
        }
    }
    assert!(
        bad.is_empty(),
        "use kiln_now() instead of now():\n{}",
        bad.join("\n")
    );
}

/// Every committed change to a run or its jobs is announced on
/// RUNS_CHANNEL, once per run per transaction; a rollback announces
/// nothing.
#[tokio::test]
async fn run_changes_are_announced_once_per_transaction() {
    use kiln_store::runs::{RUNS_CHANNEL, parse_run_change};
    use std::time::Duration;
    let Some(store) = database().await else {
        return;
    };
    let org = store.ensure_org("acme").await.unwrap();
    let p = store
        .ensure_project(org, "https://x.test/app", "app", "main")
        .await
        .unwrap()
        .0;
    let mut l = store.listener(&[RUNS_CHANNEL]).await.unwrap();
    let mut next = async || {
        tokio::time::timeout(Duration::from_millis(300), l.recv())
            .await
            .ok()
            .map(|n| parse_run_change(&n.unwrap().payload).unwrap())
    };

    // A run and its two jobs: one announcement.
    let mut tx = store.begin(org).await.unwrap();
    let (run, _) = tx.create_run(new_run(p.id, &["a", "b"])).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(next().await, Some((org, run)));
    assert_eq!(next().await, None);
    let (r, jobs) = store.get_run(org, run).await.unwrap().unwrap();
    let (v0, j0) = (r.version, jobs[0].version);

    // Rolled back: nothing.
    let mut tx = store.begin(org).await.unwrap();
    tx.lock_run(run).await.unwrap();
    tx.queue_job(jobs[0].id).await.unwrap();
    drop(tx);
    assert_eq!(next().await, None);

    // Both jobs and the run in one transaction: one announcement, and the
    // versions grew.
    let mut tx = store.begin(org).await.unwrap();
    tx.lock_run(run).await.unwrap();
    tx.queue_job(jobs[0].id).await.unwrap();
    tx.queue_job(jobs[1].id).await.unwrap();
    tx.set_run_status(run, RunStatus::Queued, None, false)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(next().await, Some((org, run)));
    assert_eq!(next().await, None);
    let (r, jobs) = store.get_run(org, run).await.unwrap().unwrap();
    assert!(r.version > v0 && jobs[0].version > j0, "{r:?} {jobs:?}");
}
