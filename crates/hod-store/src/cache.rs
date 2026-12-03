//! The step and dependency caches (runner-protocol.md, section 8): entries
//! by scope and key, the run context the server picks a job's scopes from,
//! and retention. Blobs are the server's; this only indexes them.

use std::collections::HashSet;
use std::time::Duration;

use sqlx::types::time::OffsetDateTime;
use uuid::Uuid;

use crate::{OrgId, Result, Store};

/// The advisory lock that lets one server at a time collect the cache's
/// garbage.
pub const CACHE_GC_LOCK: i64 = 0x686f_6463_6163_6865; // "hodcache"

/// What an entry is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A step's files, keyed by its cache key; a hit skips the step.
    Step,
    /// A job's dependency folders; a hit only makes the job faster.
    Dependency,
}

impl Kind {
    fn as_str(self) -> &'static str {
        match self {
            Kind::Step => "step",
            Kind::Dependency => "dependency",
        }
    }
}

/// What the server picks a job's cache scopes from.
#[derive(Debug, Clone)]
pub struct CacheContext {
    /// The run's project.
    pub project_id: Uuid,
    /// The job's name.
    pub job_name: String,
    /// The run's trigger: `push`, `tag`, `pull_request` or `manual`.
    pub trigger: String,
    /// The run's ref.
    pub git_ref: String,
    /// The run's event (`hod.v1.Event`, encoded).
    pub event: Vec<u8>,
    /// The project's default branch.
    pub default_branch: String,
    /// The job holds credentials in its run, so it uses no cache.
    pub credentialed: bool,
    /// The job is `fresh: true`, so it uses no cache.
    pub fresh: bool,
}

/// A stored entry.
#[derive(Debug, Clone, PartialEq)]
pub struct CacheEntry {
    /// The scope it is in.
    pub scope: String,
    /// Its key.
    pub key: String,
    /// The blob holding it.
    pub blob_key: String,
    /// The blob's size in bytes.
    pub size: i64,
    /// The blob's SHA-256, in hex.
    pub sha256: String,
    /// When it was stored.
    pub created_at: OffsetDateTime,
    /// When it was last restored (or stored).
    pub last_used_at: OffsetDateTime,
}

/// An entry to store.
#[derive(Debug, Clone)]
pub struct NewCacheEntry {
    /// Its key.
    pub key: String,
    /// What it is for.
    pub kind: Kind,
    /// Its family; empty for [`Kind::Step`].
    pub family: String,
    /// The uploaded blob.
    pub blob_key: String,
    /// The blob's size in bytes.
    pub size: i64,
    /// The blob's SHA-256, in hex.
    pub sha256: String,
    /// The job that wrote it.
    pub job_id: Uuid,
}

/// How often a restored entry's `last_used_at` is moved forward, at most:
/// lookups shouldn't all be writes.
const TOUCH_EVERY: Duration = Duration::from_secs(3600);

fn secs(d: Duration) -> f64 {
    d.as_secs_f64()
}

impl Store {
    /// The run context of `job`, if the job exists.
    pub async fn cache_context(&self, org: OrgId, job: Uuid) -> Result<Option<CacheContext>> {
        let row = sqlx::query!(
            r#"SELECT r.project_id, j.name, r.trigger, r.ref, r.event, p.default_branch,
                      j.credentialed, j.fresh
               FROM jobs j
               JOIN runs r ON r.org_id = j.org_id AND r.id = j.run_id
               JOIN projects p ON p.org_id = r.org_id AND p.id = r.project_id
               WHERE j.org_id = $1 AND j.id = $2"#,
            org.0,
            job
        )
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|r| CacheContext {
            project_id: r.project_id,
            job_name: r.name,
            trigger: r.trigger,
            git_ref: r.r#ref,
            event: r.event,
            default_branch: r.default_branch,
            credentialed: r.credentialed,
            fresh: r.fresh,
        }))
    }

    /// Looks `key` up in `scopes`, in order. Failing that, and with a
    /// `family`, the newest entry of that family, again by scope order.
    /// Returns the entry and whether it matched `key`. A hit counts as a
    /// use, for retention.
    pub async fn lookup_cache(
        &self,
        org: OrgId,
        project: Uuid,
        scopes: &[String],
        kind: Kind,
        key: &str,
        family: Option<&str>,
    ) -> Result<Option<(CacheEntry, bool)>> {
        let exact = sqlx::query_as!(
            CacheEntry,
            r#"SELECT scope, key, blob_key, size, sha256, created_at, last_used_at
               FROM cache_entries
               WHERE org_id = $1 AND project_id = $2 AND scope = ANY($3) AND key = $4
                 AND kind = $5
               ORDER BY array_position($3, scope)
               LIMIT 1"#,
            org.0,
            project,
            scopes,
            key,
            kind.as_str()
        )
        .fetch_optional(&self.pool)
        .await?;
        let found = match (exact, family) {
            (Some(e), _) => Some((e, true)),
            (None, Some(family)) => sqlx::query_as!(
                CacheEntry,
                r#"SELECT scope, key, blob_key, size, sha256, created_at, last_used_at
                   FROM cache_entries
                   WHERE org_id = $1 AND project_id = $2 AND scope = ANY($3) AND family = $4
                     AND kind = $5
                   ORDER BY array_position($3, scope), created_at DESC
                   LIMIT 1"#,
                org.0,
                project,
                scopes,
                family,
                kind.as_str()
            )
            .fetch_optional(&self.pool)
            .await?
            .map(|e| (e, false)),
            (None, None) => None,
        };
        if let Some((e, _)) = &found {
            sqlx::query!(
                r#"UPDATE cache_entries SET last_used_at = hod_now()
                   WHERE org_id = $1 AND project_id = $2 AND scope = $3 AND key = $4
                     AND last_used_at < hod_now() - make_interval(secs => $5)"#,
                org.0,
                project,
                e.scope,
                e.key,
                secs(TOUCH_EVERY)
            )
            .execute(&self.pool)
            .await?;
        }
        Ok(found)
    }

    /// Stores `entry` in `scope`, unless the scope already has its key: the
    /// first entry for a key wins. Then evicts the scope's least recently
    /// used entries until it holds at most `cap` bytes, never the new one.
    /// Returns whether `entry` was stored. Evicted entries' blobs are left
    /// for [`Store::unreferenced_cache_blobs`].
    pub async fn insert_cache_entry(
        &self,
        org: OrgId,
        project: Uuid,
        scope: &str,
        entry: &NewCacheEntry,
        cap: i64,
    ) -> Result<bool> {
        let mut tx = self.pool.begin().await?;
        let stored = sqlx::query!(
            r#"INSERT INTO cache_entries
                   (org_id, project_id, scope, key, kind, family, blob_key, size, sha256, job_id)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
               ON CONFLICT (org_id, project_id, scope, key) DO NOTHING"#,
            org.0,
            project,
            scope,
            entry.key,
            entry.kind.as_str(),
            entry.family,
            entry.blob_key,
            entry.size,
            entry.sha256,
            entry.job_id
        )
        .execute(&mut *tx)
        .await?
        .rows_affected()
            == 1;
        if stored {
            sqlx::query!(
                r#"DELETE FROM cache_entries c
                   USING (SELECT key, (sum(size) OVER (
                                ORDER BY last_used_at DESC, created_at DESC, key))::bigint AS total
                          FROM cache_entries
                          WHERE org_id = $1 AND project_id = $2 AND scope = $3) t
                   WHERE c.org_id = $1 AND c.project_id = $2 AND c.scope = $3
                     AND c.key = t.key AND t.total > $4 AND c.key <> $5"#,
                org.0,
                project,
                scope,
                cap,
                entry.key
            )
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(stored)
    }

    /// Deletes entries, in every org, not used for `age`, and evicts the
    /// least recently used entries of every scope holding more than `cap`
    /// bytes. Returns how many entries went.
    pub async fn collect_cache_entries(&self, age: Duration, cap: i64) -> Result<u64> {
        let mut tx = self.maintenance().await?;
        let expired = sqlx::query!(
            "DELETE FROM cache_entries WHERE last_used_at < hod_now() - make_interval(secs => $1)",
            secs(age)
        )
        .execute(&mut *tx)
        .await?
        .rows_affected();
        let evicted = sqlx::query!(
            r#"DELETE FROM cache_entries c
               USING (SELECT org_id, project_id, scope, key, (sum(size) OVER (
                            PARTITION BY org_id, project_id, scope
                            ORDER BY last_used_at DESC, created_at DESC, key))::bigint AS total
                      FROM cache_entries) t
               WHERE c.org_id = t.org_id AND c.project_id = t.project_id
                 AND c.scope = t.scope AND c.key = t.key AND t.total > $1"#,
            cap
        )
        .execute(&mut *tx)
        .await?
        .rows_affected();
        tx.commit().await?;
        Ok(expired + evicted)
    }

    /// The keys among `blob_keys` that no entry refers to.
    pub async fn unreferenced_cache_blobs(&self, blob_keys: &[String]) -> Result<Vec<String>> {
        let used: HashSet<String> = sqlx::query_scalar!(
            "SELECT blob_key FROM cache_entries WHERE blob_key = ANY($1)",
            blob_keys
        )
        .fetch_all(&self.pool)
        .await?
        .into_iter()
        .collect();
        Ok(blob_keys
            .iter()
            .filter(|k| !used.contains(*k))
            .cloned()
            .collect())
    }

    /// Every org.
    pub async fn orgs(&self) -> Result<Vec<OrgId>> {
        let ids = sqlx::query_scalar!("SELECT id FROM orgs ORDER BY id")
            .fetch_all(&self.pool)
            .await?;
        Ok(ids.into_iter().map(OrgId).collect())
    }
}
