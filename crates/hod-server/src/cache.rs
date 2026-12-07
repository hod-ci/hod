//! The step and dependency caches on the server (runner-protocol.md,
//! section 8): which scopes a job may read and write, picked from its stored
//! run and never from a branch name alone; lookups and commits; and the
//! garbage collector that keeps the index and its blobs in bounds.

use hod_api::Chain;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use buffa::{EnumValue, Message};
use connectrpc::ConnectError;
use hod_pipeline::ir;
use hod_runner_proto::hod::runner::v1 as rp;
use hod_store::cache::{CACHE_GC_LOCK, Kind};
use hod_store::{NewCacheEntry, OrgId};
use uuid::Uuid;

use crate::App;
use crate::runners::{BLOB_URL_TTL, internal};

/// Cache limits and timings.
#[derive(Debug, Clone)]
pub struct CacheSettings {
    /// The most bytes one scope holds; committing more evicts the scope's
    /// least recently used entries.
    pub scope_limit: i64,
    /// How long an unused entry is kept.
    pub keep_unused: Duration,
    /// How often the garbage collector runs.
    pub collect_every: Duration,
    /// How old a blob no entry refers to must be before it's deleted: longer
    /// than an upload URL lives, so an upload in progress is never lost.
    pub orphan_grace: Duration,
}

impl Default for CacheSettings {
    fn default() -> Self {
        CacheSettings {
            scope_limit: 10 << 30,
            keep_unused: Duration::from_secs(7 * 86400),
            collect_every: Duration::from_secs(3600),
            orphan_grace: BLOB_URL_TTL + Duration::from_secs(3600),
        }
    }
}

impl CacheSettings {
    /// The defaults, with the limits from `config`.
    pub fn from_config(config: &crate::Config) -> Self {
        CacheSettings {
            scope_limit: i64::try_from(config.cache_scope_limit).unwrap_or(i64::MAX),
            keep_unused: Duration::from_secs(config.cache_keep_days * 86400),
            ..Default::default()
        }
    }
}

/// A job's access to the cache.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Access {
    /// No cache at all, and why.
    Off(&'static str),
    /// Reads `read` in order, and writes only `write`.
    On {
        /// The one scope it may write.
        write: String,
        /// The scopes it reads, its own first.
        read: Vec<String>,
    },
}

/// The cache access of a job in a run with `trigger` and `git_ref`, whose
/// event is `event`, in a project whose default branch is `default_branch`.
///
/// - Tag runs, and triggers not listed here, get none: releases are built
///   from scratch, and a new trigger has no cache until it's given a rule.
/// - A pull request writes `refs/pull/<number>` whatever its head branch is
///   called, and reads the default branch's scope after its own.
/// - Any other run on `refs/heads/<b>` writes that scope, and also reads the
///   default branch's. Only these runs on the default branch write its
///   scope.
pub fn access(trigger: &str, git_ref: &str, event: &ir::Event, default_branch: &str) -> Access {
    if trigger == "tag" || git_ref.starts_with("refs/tags/") {
        return Access::Off("tag runs don't use the cache");
    }
    let default = format!("refs/heads/{default_branch}");
    let own = match trigger {
        "pull_request" => match event.pull_request.as_option() {
            Some(pr) if pr.number > 0 => format!("refs/pull/{}", pr.number),
            _ => return Access::Off("the pull request has no number"),
        },
        "push" | "manual" | "schedule" => {
            if !git_ref.starts_with("refs/heads/") || default_branch.is_empty() {
                return Access::Off("the run isn't on a branch");
            }
            git_ref.to_string()
        }
        _ => return Access::Off("this trigger doesn't use the cache"),
    };
    let mut read = vec![own.clone()];
    if own != default && !default_branch.is_empty() {
        read.push(default);
    }
    Access::On { write: own, read }
}

/// Why a job that holds credentials gets no cache.
pub const CREDENTIALED: &str =
    "jobs holding secrets, identity or push build from scratch, with no cache";

/// Why a `fresh: true` job gets no cache.
pub const FRESH: &str = "the job is fresh: it builds from scratch, with no cache";

/// A job's project and cache access, from its stored run. A job that holds
/// credentials gets none: any job of its branch could have written what it
/// would restore, and a compromised one could plant code there for the
/// release job to run (KIL-197). Nor does a `fresh: true` job, which builds
/// what such a job releases. Tag runs already get none.
pub(crate) async fn job_access(
    app: &App,
    org: OrgId,
    job: Uuid,
) -> Result<(Uuid, Access), crate::Error> {
    let ctx = app
        .store
        .cache_context(org, job)
        .await?
        .ok_or_else(|| format!("no job {job}"))?;
    let event = ir::Event::decode_from_slice(&ctx.event)
        .map_err(|e| format!("the run's event is unreadable: {e}"))?;
    let a = if ctx.fresh {
        Access::Off(FRESH)
    } else if ctx.credentialed {
        Access::Off(CREDENTIALED)
    } else {
        access(&ctx.trigger, &ctx.git_ref, &event, &ctx.default_branch)
    };
    Ok((ctx.project_id, a))
}

/// What goes in a job's assignment: its scopes, or `None` for no cache.
pub(crate) fn assignment(a: &Access) -> Option<rp::CacheAccess> {
    match a {
        Access::Off(_) => None,
        Access::On { write, read } => Some(rp::CacheAccess {
            write_scope: write.clone(),
            read_scopes: read.clone(),
            ..Default::default()
        }),
    }
}

fn kind(k: EnumValue<rp::CacheKind>, family: &str) -> Result<Kind, ConnectError> {
    let kind = match k {
        EnumValue::Known(rp::CacheKind::CACHE_KIND_DEPENDENCY) => Kind::Dependency,
        EnumValue::Known(_) => Kind::Step,
        EnumValue::Unknown(n) => {
            return Err(ConnectError::invalid_argument(format!(
                "unknown cache kind {n}"
            )));
        }
    };
    match kind {
        Kind::Dependency if !hex64(family) => Err(ConnectError::invalid_argument(
            "a dependency cache needs its family: hex SHA-256",
        )),
        Kind::Step if !family.is_empty() => Err(ConnectError::invalid_argument(
            "a step cache entry has no family",
        )),
        _ => Ok(kind),
    }
}

/// A hex SHA-256.
pub(crate) fn hex64(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn scopes<'a>(a: &'a Access, what: &str) -> Result<(&'a String, &'a [String]), ConnectError> {
    match a {
        Access::Off(why) => Err(ConnectError::failed_precondition(format!(
            "the job has no cache to {what}: {why}"
        ))),
        Access::On { write, read } => Ok((write, read)),
    }
}

/// `LookupCache` for `job`, whose lease the caller checked.
pub(crate) async fn lookup(
    app: &App,
    org: OrgId,
    job: Uuid,
    req: &rp::LookupCacheRequest,
) -> Result<rp::LookupCacheResponse, ConnectError> {
    let kind = kind(req.kind, &req.family)?;
    if !hex64(&req.key) {
        return Err(ConnectError::invalid_argument(
            "the cache key isn't hex SHA-256",
        ));
    }
    let (project, a) = job_access(app, org, job).await.map_err(internal)?;
    let (_, read) = scopes(&a, "read")?;
    let family = (kind == Kind::Dependency).then_some(req.family.as_str());
    let found = app
        .store
        .lookup_cache(org, project, read, kind, &req.key, family)
        .await
        .map_err(internal)?;
    let Some((e, exact)) = found else {
        return Ok(rp::LookupCacheResponse::default());
    };
    let url = app
        .blobs
        .get_url(&e.blob_key, BLOB_URL_TTL)
        .await
        .map_err(internal)?;
    Ok(rp::LookupCacheResponse {
        hit: buffa::MessageField::some(rp::CacheHit {
            blob: buffa::MessageField::some(rp::Blob {
                key: e.blob_key,
                size: e.size,
                sha256: e.sha256,
                url,
                ..Default::default()
            }),
            exact,
            scope: e.scope,
            ..Default::default()
        }),
        ..Default::default()
    })
}

/// `CommitCache` for `job`, whose lease the caller checked.
pub(crate) async fn commit(
    app: &App,
    org: OrgId,
    job: Uuid,
    req: &rp::CommitCacheRequest,
) -> Result<rp::CommitCacheResponse, ConnectError> {
    let kind = kind(req.kind, &req.family)?;
    if !hex64(&req.key) {
        return Err(ConnectError::invalid_argument(
            "the cache key isn't hex SHA-256",
        ));
    }
    let blob = req
        .blob
        .as_option()
        .ok_or_else(|| ConnectError::invalid_argument("no blob"))?;
    // Only this job's own uploads, so a runner can't commit another job's
    // blob, or one that is still changing hands.
    if !blob.key.starts_with(&format!("{org}/cache/{job}/")) {
        return Err(ConnectError::invalid_argument(format!(
            "blob {:?} wasn't uploaded for this job's cache",
            blob.key
        )));
    }
    if !hex64(&blob.sha256) || blob.size < 0 {
        return Err(ConnectError::invalid_argument(
            "the blob needs its size and hex SHA-256",
        ));
    }
    let (project, a) = job_access(app, org, job).await.map_err(internal)?;
    let (write, _) = scopes(&a, "write")?;
    // One blob, one entry: deleting a losing blob must never take another
    // entry's.
    let fresh = app
        .store
        .unreferenced_cache_blobs(std::slice::from_ref(&blob.key))
        .await
        .map_err(internal)?;
    if fresh.is_empty() {
        return Err(ConnectError::invalid_argument(
            "the blob is already a cache entry",
        ));
    }
    match app.blobs.size(&blob.key).await.map_err(internal)? {
        Some(size) if i64::try_from(size).ok() == Some(blob.size) => {}
        Some(size) => {
            return Err(ConnectError::invalid_argument(format!(
                "the blob has {size} bytes, not {}",
                blob.size
            )));
        }
        None => {
            return Err(ConnectError::failed_precondition(
                "the blob wasn't uploaded",
            ));
        }
    }
    let entry = NewCacheEntry {
        key: req.key.clone(),
        kind,
        family: req.family.clone(),
        blob_key: blob.key.clone(),
        size: blob.size,
        sha256: blob.sha256.clone(),
        job_id: job,
    };
    let stored = app
        .store
        .insert_cache_entry(org, project, write, &entry, app.cache.scope_limit)
        .await
        .map_err(internal)?;
    if stored {
        tracing::info!(%job, scope = %write, key = %req.key, ?kind, size = blob.size,
            "cache entry stored");
    } else if let Err(e) = app.blobs.delete(&blob.key).await {
        // The garbage collector gets it later.
        tracing::warn!(%job, key = %blob.key, error = %Chain(&*e), "deleting a cache blob that lost");
    }
    Ok(rp::CommitCacheResponse {
        stored,
        ..Default::default()
    })
}

/// What one round of the garbage collector removed.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Collected {
    /// Entries expired or evicted.
    pub entries: u64,
    /// Blobs no entry referred to.
    pub blobs: u64,
}

/// The cache's garbage collector: every `collect_every`, one server expires
/// unused entries, shrinks scopes over the limit, and deletes blobs no entry
/// refers to. Runs for as long as the server runs.
pub async fn collect(app: Arc<App>) {
    let mut tick = tokio::time::interval(app.cache.collect_every);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        let lock = match app.store.try_advisory_lock(CACHE_GC_LOCK).await {
            Ok(Some(lock)) => lock,
            Ok(None) => continue,
            Err(e) => {
                tracing::warn!(error = %Chain(&e), "cache garbage collector");
                continue;
            }
        };
        match collect_once(&app, &app.cache).await {
            Ok(c) if c != Collected::default() => {
                tracing::info!(
                    entries = c.entries,
                    blobs = c.blobs,
                    "cache garbage collected"
                );
            }
            Ok(_) => {}
            Err(e) => tracing::warn!(error = %Chain(&*e), "cache garbage collector"),
        }
        if let Err(e) = lock.release().await {
            tracing::warn!(error = %Chain(&e), "cache garbage collector");
        }
    }
}

/// One round of the garbage collector with settings `s`, without the lock.
pub async fn collect_once(app: &App, s: &CacheSettings) -> Result<Collected, crate::Error> {
    let entries = app
        .store
        .collect_cache_entries(s.keep_unused, s.scope_limit)
        .await?;
    let cutoff = SystemTime::now()
        .checked_sub(s.orphan_grace)
        .unwrap_or(SystemTime::UNIX_EPOCH);
    let mut blobs = 0;
    for org in app.store.orgs().await? {
        let old: Vec<String> = app
            .blobs
            .list(&format!("{org}/cache"))
            .await?
            .into_iter()
            .filter(|(_, written)| *written < cutoff)
            .map(|(key, _)| key)
            .collect();
        for chunk in old.chunks(1000) {
            for key in app.store.unreferenced_cache_blobs(chunk).await? {
                match app.blobs.delete(&key).await {
                    Ok(()) => blobs += 1,
                    Err(e) => tracing::warn!(%key, error = %Chain(&*e), "deleting a cache blob"),
                }
            }
        }
    }
    Ok(Collected { entries, blobs })
}

#[cfg(test)]
mod tests {
    use super::*;
    use buffa::MessageField;

    fn pr(number: i64, head: &str, fork: bool) -> ir::Event {
        ir::Event {
            r#type: "pull_request".into(),
            pull_request: MessageField::some(ir::PullRequest {
                number,
                head_branch: head.into(),
                base_branch: "main".into(),
                from_fork: fork,
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    fn on(write: &str, read: &[&str]) -> Access {
        Access::On {
            write: write.into(),
            read: read.iter().map(|s| s.to_string()).collect(),
        }
    }

    #[test]
    fn the_default_branch_reads_and_writes_its_own_scope() {
        let e = ir::Event::default();
        let a = access("push", "refs/heads/main", &e, "main");
        assert_eq!(a, on("refs/heads/main", &["refs/heads/main"]));
        let a = access("manual", "refs/heads/main", &e, "main");
        assert_eq!(a, on("refs/heads/main", &["refs/heads/main"]));
    }

    #[test]
    fn other_branches_write_their_own_and_read_the_default() {
        let e = ir::Event::default();
        let a = access("push", "refs/heads/feature/x", &e, "main");
        assert_eq!(
            a,
            on(
                "refs/heads/feature/x",
                &["refs/heads/feature/x", "refs/heads/main"]
            )
        );
    }

    #[test]
    fn a_pull_request_never_writes_the_default_branch() {
        for fork in [false, true] {
            // Its head branch is called main, from a fork or not.
            let a = access(
                "pull_request",
                "refs/pull/7/head",
                &pr(7, "main", fork),
                "main",
            );
            assert_eq!(a, on("refs/pull/7", &["refs/pull/7", "refs/heads/main"]));
        }
        let a = access(
            "pull_request",
            "refs/heads/main",
            &pr(7, "main", true),
            "main",
        );
        assert_eq!(a, on("refs/pull/7", &["refs/pull/7", "refs/heads/main"]));
    }

    #[test]
    fn tags_and_unknown_triggers_get_no_cache() {
        let e = ir::Event::default();
        assert!(matches!(
            access("tag", "refs/tags/v1", &e, "main"),
            Access::Off(_)
        ));
        assert!(matches!(
            access("manual", "refs/tags/v1", &e, "main"),
            Access::Off(_)
        ));
        assert!(matches!(
            access("push", "refs/tags/v1", &e, "main"),
            Access::Off(_)
        ));
        assert!(matches!(
            access("api", "refs/heads/main", &e, "main"),
            Access::Off(_)
        ));
        // Scheduled runs use their branch's scope, like pushes.
        assert!(matches!(
            access("schedule", "refs/heads/main", &e, "main"),
            Access::On { .. }
        ));
        assert!(matches!(access("push", "", &e, "main"), Access::Off(_)));
        let no_number = pr(0, "x", false);
        assert!(matches!(
            access("pull_request", "refs/pull/0/head", &no_number, "main"),
            Access::Off(_)
        ));
    }
}
