//! The store against a real Postgres (kiln_store::testing). Skipped when no
//! Postgres is available.

use kiln_store::testing::database;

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
        let mut tx = store.begin(org).await.unwrap();
        let (id, number) = tx.create_run(new_run(p.id, &["b", "a"])).await.unwrap();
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

    let page = store.list_runs(org, None, None, 2).await.unwrap();
    assert_eq!(page.iter().map(|r| r.number).collect::<Vec<_>>(), [3, 2]);
    let next = store
        .list_runs(org, Some("app"), Some(page[1].id), 2)
        .await
        .unwrap();
    assert_eq!(next.iter().map(|r| r.number).collect::<Vec<_>>(), [1]);
    assert!(
        store
            .list_runs(org, Some("nope"), None, 10)
            .await
            .unwrap()
            .is_empty()
    );

    // Another org sees none of it.
    assert!(store.get_run(other, ids[0]).await.unwrap().is_none());
    assert!(
        store
            .list_runs(other, None, None, 10)
            .await
            .unwrap()
            .is_empty()
    );
    let mut tx = store.begin(other).await.unwrap();
    assert!(tx.lock_run(ids[0]).await.unwrap().is_none());
    assert!(store.run_of_job(other, jobs[0].id).await.unwrap().is_none());
    assert_eq!(
        store.run_of_job(org, jobs[0].id).await.unwrap(),
        Some(ids[0])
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
    tx.set_job_status(job, "queued", "").await.unwrap();
    tx.set_job_status(job, "cancelled", "the run was cancelled")
        .await
        .unwrap();
    tx.mark_cancelled(run).await.unwrap();
    tx.set_run_status(run, "cancelled", false, true)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let (r, jobs) = store.get_run(org, run).await.unwrap().unwrap();
    assert!(r.cancelled && r.finished_at.is_some() && r.started_at.is_none());
    assert_eq!(r.status, "cancelled");
    let j = &jobs[0];
    assert!(j.queued_at.is_some() && j.finished_at.is_some(), "{j:?}");
    assert_eq!(j.reason, "the run was cancelled");
}
