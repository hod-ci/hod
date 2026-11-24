//! The store against a real Postgres (kiln_store::testing). Skipped when no
//! Postgres is available.

use kiln_api::{JobStatus, ReasonCode, RunResult, RunStatus};
use kiln_store::testing::{database, database_migrated_to};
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
    let firsts: Vec<(String, String)> = sqlx::query_as(
        "SELECT t.relname::text, a.attname::text
         FROM pg_index i
         JOIN pg_class t ON t.oid = i.indrelid
         JOIN pg_namespace n ON n.oid = t.relnamespace
         JOIN pg_attribute a ON a.attrelid = t.oid AND a.attnum = i.indkey[0]
         WHERE i.indisprimary AND n.nspname = 'public'
           AND t.relname NOT IN ('orgs', 'server_keys', '_sqlx_migrations')",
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
}

fn new_run(project: uuid::Uuid, jobs: &[&str]) -> kiln_store::NewRun {
    kiln_store::NewRun {
        project_id: project,
        forge: None,
        group: None,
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
    let a = store
        .ensure_project(org, "https://x.test/a/app", "app", "main")
        .await
        .unwrap();
    let again = store
        .ensure_project(org, "https://x.test/a/app", "app", "trunk")
        .await
        .unwrap();
    assert_eq!(a.id, again.id);
    assert_eq!(again.default_branch, "trunk");
    // Another repository with the same last path segment gets a new name.
    let b = store
        .ensure_project(org, "https://x.test/b/app", "app", "main")
        .await
        .unwrap();
    assert_ne!(a.id, b.id);
    assert_eq!(b.name, "app-2");
    let names: Vec<_> = store
        .list_projects(org)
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
        .unwrap();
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
    assert!(store.project_exists(org, "app").await.unwrap());
    assert!(!store.project_exists(other, "app").await.unwrap());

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
        .unwrap();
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

/// The job model migration rewrites rows written with the old statuses.
#[tokio::test]
async fn old_statuses_become_status_result_and_code() {
    let Some(store) = database_migrated_to(3).await else {
        return;
    };
    let pool = store.pool();
    let org = store.ensure_org("acme").await.unwrap();
    let p = store
        .ensure_project(org, "https://x.test/app", "app", "main")
        .await
        .unwrap();
    let run = |n: i64, status: &str, cancelled: bool| {
        sqlx::query(
            "INSERT INTO runs (org_id, id, project_id, number, status, trigger, sha, ref, event,
                               pipeline_ir, cancelled_at)
             VALUES ($1, $2, $3, $4, $5, 'manual', 'a', 'refs/heads/main', '', '',
                     CASE WHEN $6 THEN now() END)
             RETURNING id",
        )
        .bind(org.as_uuid())
        .bind(uuid::Uuid::now_v7())
        .bind(p.id)
        .bind(n)
        .bind(status.to_string())
        .bind(cancelled)
    };
    let failed: uuid::Uuid =
        sqlx::Row::get(&run(1, "failed", false).fetch_one(pool).await.unwrap(), 0);
    let winding: uuid::Uuid =
        sqlx::Row::get(&run(2, "running", true).fetch_one(pool).await.unwrap(), 0);
    for (run, name, status, reason, attempt) in [
        (failed, "ok", "succeeded", "", 1),
        (
            failed,
            "script",
            "failed",
            "step 1 (x) failed with exit code 1",
            1,
        ),
        (failed, "cond", "failed", "if: no such key", 0),
        (failed, "checkout", "failed", "checkout failed: nope", 1),
        (
            failed,
            "dep",
            "skipped",
            "needs script, which ended with failure",
            0,
        ),
        (
            failed,
            "lost",
            "lost",
            "its runner stopped renewing the lease",
            3,
        ),
        (winding, "busy", "running", "", 1),
    ] {
        sqlx::query(
            "INSERT INTO jobs (org_id, id, run_id, name, needs, runs_on, capabilities, status,
                               reason, attempt, started_at, finished_at)
             VALUES ($1, $2, $3, $4, '{}', '{}', '{}', $5, $6, $7,
                     CASE WHEN $7 > 0 THEN now() END,
                     CASE WHEN $5 NOT IN ('running') THEN now() END)",
        )
        .bind(org.as_uuid())
        .bind(uuid::Uuid::now_v7())
        .bind(run)
        .bind(name)
        .bind(status)
        .bind(reason)
        .bind(attempt)
        .execute(pool)
        .await
        .unwrap();
    }
    store.migrate().await.unwrap();

    let (r, jobs) = store.get_run(org, failed).await.unwrap().unwrap();
    assert_eq!(
        (r.status.as_str(), r.result.map(|v| v.as_str()), r.attempt),
        ("ended", Some("failure"), 1)
    );
    let got: Vec<(String, String, Option<String>, Option<String>)> = jobs
        .into_iter()
        .map(|j| {
            (
                j.name,
                j.status.to_string(),
                j.result.map(|v| v.to_string()),
                j.reason_code.map(|v| v.to_string()),
            )
        })
        .collect();
    let s = |v: &str| Some(v.to_string());
    let want = [
        ("checkout", "ended", s("error"), s("checkout")),
        ("cond", "ended", s("failure"), s("expression")),
        ("dep", "ended", s("skipped"), s("dependency")),
        ("lost", "ended", s("error"), s("runner_lost")),
        ("ok", "ended", s("success"), None),
        ("script", "ended", s("failure"), s("script")),
    ];
    assert_eq!(
        got,
        want.map(|(a, b, c, d)| (a.to_string(), b.to_string(), c, d))
    );
    let (r, jobs) = store.get_run(org, winding).await.unwrap().unwrap();
    assert_eq!(r.status, RunStatus::Canceling);
    assert_eq!(jobs[0].status, JobStatus::Canceling);
    // Jobs that had been assigned get a row for their latest attempt.
    let lost = store.get_run(org, failed).await.unwrap().unwrap().1;
    let lost = lost.iter().find(|j| j.name == "lost").unwrap();
    let attempts = store.job_attempts(org, lost.id).await.unwrap();
    assert_eq!(attempts.len(), 1);
    assert_eq!(
        (
            attempts[0].attempt,
            attempts[0].reason_code.map(|v| v.as_str())
        ),
        (3, Some("runner_lost"))
    );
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
