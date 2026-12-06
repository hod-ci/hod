//! The cache index against a real Postgres (hod_store::testing): first
//! entry wins, scope order, family fallbacks, the size cap and expiry.
//! Skipped when no Postgres is available.

use std::time::Duration;

use hod_store::cache::Kind;
use hod_store::testing::database;
use hod_store::{NewCacheEntry, OrgId, Store};
use uuid::Uuid;

const MAIN: &str = "refs/heads/main";
const PR: &str = "refs/pull/7";
const CAP: i64 = 1 << 30;

async fn setup(store: &Store) -> (OrgId, Uuid) {
    let org = store.ensure_org("acme").await.unwrap();
    let project = store
        .ensure_project(
            org,
            hod_store::RepoIdentity::Url("https://x.test/app"),
            "app",
            "main",
        )
        .await
        .unwrap()
        .0;
    (org, project.id)
}

fn entry(key: &str, size: i64) -> NewCacheEntry {
    NewCacheEntry {
        key: key.into(),
        kind: Kind::Step,
        family: String::new(),
        blob_key: format!("blob-{key}-{}", Uuid::now_v7()),
        size,
        sha256: "0".repeat(64),
        job_id: Uuid::now_v7(),
    }
}

fn dependency(key: &str, family: &str) -> NewCacheEntry {
    NewCacheEntry {
        kind: Kind::Dependency,
        family: family.into(),
        ..entry(key, 10)
    }
}

fn scopes(s: &[&str]) -> Vec<String> {
    s.iter().map(|s| s.to_string()).collect()
}

/// Moves every entry's `last_used_at` (and `created_at`) back by `ago`, for
/// keys in order: the first key gets the oldest time.
async fn age(store: &Store, keys: &[&str], ago: Duration) {
    for (i, key) in keys.iter().enumerate() {
        let secs = ago.as_secs_f64() - i as f64;
        sqlx::query(
            "UPDATE cache_entries SET last_used_at = now() - make_interval(secs => $1),
                                      created_at = now() - make_interval(secs => $1)
             WHERE key = $2",
        )
        .bind(secs)
        .bind(key)
        .execute(store.pool())
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn the_first_entry_for_a_key_wins() {
    let Some(store) = database().await else {
        return;
    };
    let (org, project) = setup(&store).await;
    let first = entry("k", 10);
    let second = entry("k", 20);
    assert!(
        store
            .insert_cache_entry(org, project, MAIN, &first, CAP)
            .await
            .unwrap()
    );
    assert!(
        !store
            .insert_cache_entry(org, project, MAIN, &second, CAP)
            .await
            .unwrap()
    );
    let (hit, exact) = store
        .lookup_cache(org, project, &scopes(&[MAIN]), Kind::Step, "k", None)
        .await
        .unwrap()
        .unwrap();
    assert!(exact);
    assert_eq!(hit.blob_key, first.blob_key);
    // The loser's blob is nobody's.
    let unref = store
        .unreferenced_cache_blobs(&[first.blob_key.clone(), second.blob_key.clone()])
        .await
        .unwrap();
    assert_eq!(unref, vec![second.blob_key]);
}

#[tokio::test]
async fn lookups_read_scopes_in_order_and_only_those() {
    let Some(store) = database().await else {
        return;
    };
    let (org, project) = setup(&store).await;
    let main = entry("k", 10);
    let pr = entry("k", 10);
    store
        .insert_cache_entry(org, project, MAIN, &main, CAP)
        .await
        .unwrap();
    store
        .insert_cache_entry(org, project, PR, &pr, CAP)
        .await
        .unwrap();
    let find = |s: Vec<String>| {
        let store = store.clone();
        async move {
            store
                .lookup_cache(org, project, &s, Kind::Step, "k", None)
                .await
                .unwrap()
                .map(|(e, _)| e.blob_key)
        }
    };
    assert_eq!(find(scopes(&[PR, MAIN])).await, Some(pr.blob_key.clone()));
    assert_eq!(find(scopes(&[MAIN])).await, Some(main.blob_key.clone()));
    assert_eq!(
        find(scopes(&["refs/heads/other", MAIN])).await,
        Some(main.blob_key)
    );
    assert_eq!(find(scopes(&["refs/heads/other"])).await, None);
    // Another kind with the same key is another entry.
    assert!(
        store
            .lookup_cache(org, project, &scopes(&[MAIN]), Kind::Dependency, "k", None)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn a_dependency_lookup_falls_back_to_the_newest_of_its_family() {
    let Some(store) = database().await else {
        return;
    };
    let (org, project) = setup(&store).await;
    for (scope, key) in [(MAIN, "old"), (MAIN, "new"), (PR, "mine")] {
        store
            .insert_cache_entry(org, project, scope, &dependency(key, "fam"), CAP)
            .await
            .unwrap();
    }
    store
        .insert_cache_entry(org, project, MAIN, &dependency("other", "fam2"), CAP)
        .await
        .unwrap();
    age(&store, &["old", "new", "other"], Duration::from_secs(600)).await;
    let look = |s: &[&str], key: &str| {
        let store = store.clone();
        let s = scopes(s);
        let key = key.to_string();
        async move {
            store
                .lookup_cache(org, project, &s, Kind::Dependency, &key, Some("fam"))
                .await
                .unwrap()
                .map(|(e, exact)| (e.key, exact))
        }
    };
    assert_eq!(look(&[MAIN], "old").await, Some(("old".into(), true)));
    assert_eq!(look(&[MAIN], "nope").await, Some(("new".into(), false)));
    // Its own scope first, even when the default branch's is newer.
    assert_eq!(
        look(&[PR, MAIN], "nope").await,
        Some(("mine".into(), false))
    );
    assert_eq!(look(&["refs/heads/x"], "nope").await, None);
}

#[tokio::test]
async fn the_cap_evicts_only_the_scopes_own_least_recently_used_entries() {
    let Some(store) = database().await else {
        return;
    };
    let (org, project) = setup(&store).await;
    for key in ["m1", "m2"] {
        store
            .insert_cache_entry(org, project, MAIN, &entry(key, 40), 100)
            .await
            .unwrap();
    }
    for key in ["p1", "p2"] {
        store
            .insert_cache_entry(org, project, PR, &entry(key, 40), 100)
            .await
            .unwrap();
    }
    age(&store, &["m1", "m2", "p1", "p2"], Duration::from_secs(600)).await;
    // m1 is used again, so m2 is now the least recently used of main.
    sqlx::query("UPDATE cache_entries SET last_used_at = now() WHERE key = 'm1'")
        .execute(store.pool())
        .await
        .unwrap();
    // The pull request fills its scope: only its own oldest entry goes.
    store
        .insert_cache_entry(org, project, PR, &entry("p3", 40), 100)
        .await
        .unwrap();
    store
        .insert_cache_entry(org, project, MAIN, &entry("m3", 40), 100)
        .await
        .unwrap();
    let keys: Vec<String> = sqlx::query_scalar("SELECT key FROM cache_entries ORDER BY scope, key")
        .fetch_all(store.pool())
        .await
        .unwrap();
    assert_eq!(keys, ["m1", "m3", "p2", "p3"]);
}

#[tokio::test]
async fn unused_entries_expire_and_scopes_over_the_cap_shrink() {
    let Some(store) = database().await else {
        return;
    };
    let (org, project) = setup(&store).await;
    for key in ["old", "a", "b", "c"] {
        store
            .insert_cache_entry(org, project, MAIN, &entry(key, 40), CAP)
            .await
            .unwrap();
    }
    age(&store, &["old"], Duration::from_secs(8 * 86400)).await;
    age(&store, &["a", "b", "c"], Duration::from_secs(60)).await;
    let gone = store
        .collect_cache_entries(Duration::from_secs(7 * 86400), 100)
        .await
        .unwrap();
    assert_eq!(gone, 2); // old expired; a evicted (a, b, c = 120 > 100)
    let keys: Vec<String> = sqlx::query_scalar("SELECT key FROM cache_entries ORDER BY key")
        .fetch_all(store.pool())
        .await
        .unwrap();
    assert_eq!(keys, ["b", "c"]);
}

#[tokio::test]
async fn the_cache_context_comes_from_the_run_and_project() {
    let Some(store) = database().await else {
        return;
    };
    let (org, project) = setup(&store).await;
    let mut tx = store.begin(org).await.unwrap();
    let (run, _) = tx
        .create_run(hod_store::NewRun {
            project_id: project,
            group: None,
            actor_user: None,
            title: String::new(),
            actor: String::new(),
            trigger: "pull_request".into(),
            sha: "a".repeat(40),
            git_ref: "refs/pull/7/head".into(),
            event: vec![1, 2, 3],
            pipeline_ir: vec![],
            jobs: vec![hod_store::NewJob {
                name: "test".into(),
                needs: vec![],
                runs_on: vec![],
                capabilities: vec![],
                ..Default::default()
            }],
        })
        .await
        .unwrap();
    let job = tx.jobs(run).await.unwrap()[0].id;
    tx.commit().await.unwrap();
    let c = store.cache_context(org, job).await.unwrap().unwrap();
    assert_eq!(c.project_id, project);
    assert_eq!(c.job_name, "test");
    assert_eq!(c.trigger, "pull_request");
    assert_eq!(c.git_ref, "refs/pull/7/head");
    assert_eq!(c.event, vec![1, 2, 3]);
    assert_eq!(c.default_branch, "main");
    assert!(
        store
            .cache_context(org, Uuid::now_v7())
            .await
            .unwrap()
            .is_none()
    );
}
