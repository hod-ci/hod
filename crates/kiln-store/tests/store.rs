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
