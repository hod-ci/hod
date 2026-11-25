//! Runners, leases and what runners report (runner-protocol.md,
//! server-state.md). The scheduler in kiln-server decides; this module only
//! reads and writes rows.
//!
//! **Lock order.** Every transaction that changes a job's status locks its
//! run first ([`RunTx::lock_run`] or [`RunTx::try_lock_run`]), then the job:
//! `advance` does the same, so two transactions never wait on each other in
//! a cycle. Renewing a lease and recording steps touch only the job's own
//! rows and take no run lock.
//!
//! Secrets (registration tokens, access tokens) arrive here already
//! hashed: the store never sees them in plain text.

use std::time::Duration;

use sqlx::postgres::types::PgInterval;
use sqlx::types::time::OffsetDateTime;
use uuid::Uuid;

use kiln_api::{JobResult, JobStatus, ReasonCode, Step};

use crate::{Ending, LockedRun, OrgId, Result, RunTx, Store, parse, parse_opt};

/// How many times a job may be assigned without starting in one run attempt
/// before it ends as an error: a runner that takes jobs and never starts
/// them mustn't loop forever.
pub const MAX_UNSTARTED: i64 = 10;

/// A runner, as its credential identifies it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Runner {
    /// Runner ID.
    pub id: Uuid,
    /// Its pool.
    pub pool: String,
    /// Display name.
    pub name: String,
    /// Labels it offers; a job's `runs-on` must be a subset.
    pub labels: Vec<String>,
    /// Features it supports; a job's capabilities must be a subset.
    pub capabilities: Vec<String>,
    /// It is `draining`: it finishes its jobs but takes no new ones.
    pub draining: bool,
    /// It takes one job, then is gone.
    pub ephemeral: bool,
}

/// A registration token, without its secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegistrationToken {
    /// Token ID.
    pub id: Uuid,
    /// The pool runners join with it.
    pub pool: String,
    /// It registers one runner only.
    pub one_time: bool,
    /// When it stops working; `None` if never.
    pub expires_at: Option<OffsetDateTime>,
    /// When a runner last registered with it.
    pub used_at: Option<OffsetDateTime>,
    /// When it was created.
    pub created_at: OffsetDateTime,
    /// It is the server's configured token (`KILN_RUNNER_TOKEN`), which the
    /// API can't delete.
    pub configured: bool,
}

/// What a runner says it is, when it registers and each time it gets an
/// access token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunnerInfo {
    /// Display name.
    pub name: String,
    /// Labels it offers.
    pub labels: Vec<String>,
    /// Features it supports.
    pub capabilities: Vec<String>,
    /// Operating system.
    pub os: String,
    /// CPU architecture.
    pub arch: String,
    /// Kiln version.
    pub version: String,
    /// Jobs it runs at once.
    pub slots: i32,
}

/// A runner registering.
#[derive(Debug, Clone)]
pub struct NewRunner {
    /// What it is.
    pub info: RunnerInfo,
    /// Its Ed25519 public key, 32 bytes.
    pub public_key: Vec<u8>,
    /// It takes one job and is deregistered when that job ends.
    pub ephemeral: bool,
    /// SHA-256 of its first access token.
    pub access_token_hash: Vec<u8>,
    /// How long access tokens are valid.
    pub access_token_ttl: Duration,
}

/// A runner, as listed for admins.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunnerRow {
    /// Runner ID.
    pub id: Uuid,
    /// Its pool.
    pub pool: String,
    /// What it said it is, last time it got an access token.
    pub info: RunnerInfo,
    /// It takes one job only.
    pub ephemeral: bool,
    /// `online`, `draining` or `gone`.
    pub status: String,
    /// When it registered.
    pub created_at: OffsetDateTime,
    /// When it last called the server.
    pub last_seen_at: OffsetDateTime,
}

/// An accepted assertion, remembered until it expires so it is never
/// accepted twice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AssertionId<'a> {
    /// Its `jti`.
    pub jti: &'a str,
    /// Its `exp`.
    pub expires_at: OffsetDateTime,
}

/// A valid job token: the job and lease it stands for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobToken {
    /// The job's org.
    pub org: OrgId,
    /// Job ID.
    pub job: Uuid,
    /// Its run.
    pub run: Uuid,
    /// The lease it was issued for, which the job still holds.
    pub lease_seq: i64,
    /// For a push token: the step's index and the ref patterns it may
    /// update.
    pub push: Option<(i32, Vec<String>)>,
}

/// A runner's key, to verify its assertions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunnerKey {
    /// The runner's org.
    pub org: OrgId,
    /// Its Ed25519 public key, 32 bytes.
    pub public_key: Vec<u8>,
}

/// A job and where it belongs: a queued job a runner could take, or one
/// that has waited in the queue too long.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JobRef {
    /// The job's org.
    pub org: OrgId,
    /// Job ID.
    pub job: Uuid,
    /// Its run.
    pub run: Uuid,
}

/// A job just leased to a runner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Lease {
    /// The lease: increases with every grant for this job.
    pub seq: i64,
    /// Attempt number, from 1.
    pub attempt: i32,
    /// The run's attempt.
    pub run_attempt: i32,
}

/// A leased job: one of a runner's, or one whose lease expired.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeasedJob {
    /// The job's org.
    pub org: OrgId,
    /// Job ID.
    pub job: Uuid,
    /// Its run.
    pub run: Uuid,
    /// `assigned`, `running` or `canceling`.
    pub status: JobStatus,
    /// The current lease.
    pub lease_seq: i64,
    /// The lease's attempt.
    pub attempt: i32,
}

/// A lease renewed by `Sync` or `PushJobEvents`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Renewed {
    /// The lease's attempt.
    pub attempt: i32,
    /// The job's run.
    pub run: Uuid,
    /// Whether the job is being cancelled, so the runner should stop it.
    pub cancelled: bool,
    /// Whether this renewal moved the job from `assigned` to `running`, so
    /// its commit status should change.
    pub started: bool,
}

/// What happens to a job that lost its runner (server-state.md, section 3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Released {
    /// Back in the queue for another attempt.
    Requeued,
    /// Ended: no attempts left, a running job that mustn't be retried, or
    /// a job being cancelled.
    Ended(Ending),
    /// Nothing to do: the lease had already changed.
    Stale,
}

/// One assignment of a job, from `job_attempts`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attempt {
    /// Attempt number, from 1.
    pub attempt: i32,
    /// The run attempt it belongs to.
    pub run_attempt: i32,
    /// The runner it was assigned to.
    pub runner_id: Option<Uuid>,
    /// When it was assigned.
    pub assigned_at: OffsetDateTime,
    /// When the runner confirmed it had it; `None` if it never did.
    pub started_at: Option<OffsetDateTime>,
    /// When it ended.
    pub finished_at: Option<OffsetDateTime>,
    /// How it ended; `None` while it is going.
    pub result: Option<JobResult>,
    /// Why, for programs.
    pub reason_code: Option<ReasonCode>,
    /// Why, for people.
    pub reason: String,
}

/// A file archive of a finished job (`files:`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobFile {
    /// Object key in blob storage.
    pub blob_key: String,
    /// Size in bytes.
    pub size: i64,
    /// SHA-256 of the content, hex.
    pub sha256: String,
}

/// A job that this job needs, as its assignment describes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Need {
    /// Job name.
    pub name: String,
    /// Its result, once ended.
    pub result: Option<JobResult>,
    /// Its file archives.
    pub files: Vec<JobFile>,
    /// Its output values, `(name, value as JSON)`: only when it succeeded.
    pub outputs: Vec<(String, String)>,
}

/// Everything about a job that its assignment needs.
#[derive(Debug, Clone)]
pub struct AssignmentData {
    /// The run.
    pub run: Uuid,
    /// Job name.
    pub job_name: String,
    /// The event, as encoded `kiln.v1.Event`.
    pub event: Vec<u8>,
    /// The pipeline IR snapshot, as encoded `kiln.v1.Pipeline`.
    pub pipeline_ir: Vec<u8>,
    /// Repository to clone.
    pub repo_url: String,
    /// Commit.
    pub sha: String,
    /// The jobs it needs.
    pub needs: Vec<Need>,
}

/// What deciding whether to retry a job needs ([`RunTx::retry_facts`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetryFacts {
    /// The job's name.
    pub name: String,
    /// Its status.
    pub status: JobStatus,
    /// The exit code of the step that failed its current attempt.
    pub exit_code: Option<i32>,
    /// Attempts each `retry:` rule added in this run attempt, by rule.
    pub used: Vec<u32>,
}

/// A running job past its time limit ([`Store::overdue_jobs`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverdueJob {
    /// Its org.
    pub org: OrgId,
    /// Its run.
    pub run: Uuid,
    /// The job.
    pub job: Uuid,
    /// The limit it ran past, in milliseconds.
    pub timeout_ms: i64,
}

/// A job's state as `CompleteJob` and `PushJobEvents` check it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobLease {
    /// Its run.
    pub run: Uuid,
    /// Its status.
    pub status: JobStatus,
    /// Its result, once ended.
    pub result: Option<JobResult>,
    /// The runner it is leased to, if any.
    pub runner: Option<Uuid>,
    /// The current lease.
    pub lease_seq: i64,
    /// Attempt number.
    pub attempt: i32,
}

/// A duration for people: `90s`, `10m`, `24h`.
fn human(d: Duration) -> String {
    let s = d.as_secs();
    if s >= 3600 && s.is_multiple_of(3600) {
        format!("{}h", s / 3600)
    } else if s >= 60 && s.is_multiple_of(60) {
        format!("{}m", s / 60)
    } else {
        format!("{s}s")
    }
}

pub(crate) fn interval(d: Duration) -> PgInterval {
    PgInterval {
        months: 0,
        days: 0,
        microseconds: i64::try_from(d.as_micros()).unwrap_or(i64::MAX),
    }
}

impl Store {
    /// Makes `token_hash` the configured registration token of `pool` in
    /// `org` (`KILN_RUNNER_TOKEN`), replacing the configured token it had
    /// before. Tokens created through the API are kept.
    pub async fn set_registration_token(
        &self,
        org: OrgId,
        pool: &str,
        token_hash: &[u8],
    ) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        sqlx::query!(
            r#"DELETE FROM registration_tokens
               WHERE org_id = $1 AND pool = $2 AND source = 'config' AND token_hash <> $3"#,
            org.0,
            pool,
            token_hash
        )
        .execute(&mut *tx)
        .await?;
        sqlx::query!(
            r#"INSERT INTO registration_tokens (org_id, id, pool, token_hash, one_time, source)
               VALUES ($1, $2, $3, $4, false, 'config')
               ON CONFLICT (token_hash) DO NOTHING"#,
            org.0,
            Uuid::now_v7(),
            pool,
            token_hash
        )
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Creates a registration token for `pool` in `org`, valid for
    /// `expires_in` if given.
    pub async fn create_registration_token(
        &self,
        org: OrgId,
        pool: &str,
        token_hash: &[u8],
        one_time: bool,
        expires_in: Option<Duration>,
    ) -> Result<RegistrationToken> {
        let r = sqlx::query!(
            r#"INSERT INTO registration_tokens
                   (org_id, id, pool, token_hash, one_time, expires_at, source)
               VALUES ($1, $2, $3, $4, $5, now() + $6, 'api')
               RETURNING id, pool, one_time, expires_at, used_at, created_at, source"#,
            org.0,
            Uuid::now_v7(),
            pool,
            token_hash,
            one_time,
            expires_in.map(interval) as Option<PgInterval>
        )
        .fetch_one(&self.pool)
        .await?;
        Ok(RegistrationToken {
            id: r.id,
            pool: r.pool,
            one_time: r.one_time,
            expires_at: r.expires_at,
            used_at: r.used_at,
            created_at: r.created_at,
            configured: r.source == "config",
        })
    }

    /// The registration tokens of `org`, newest first. Used one-time tokens
    /// and expired tokens are listed too, until they are deleted.
    pub async fn list_registration_tokens(&self, org: OrgId) -> Result<Vec<RegistrationToken>> {
        let rows = sqlx::query!(
            r#"SELECT id, pool, one_time, expires_at, used_at, created_at, source
               FROM registration_tokens WHERE org_id = $1
               ORDER BY created_at DESC, id DESC"#,
            org.0
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| RegistrationToken {
                id: r.id,
                pool: r.pool,
                one_time: r.one_time,
                expires_at: r.expires_at,
                used_at: r.used_at,
                created_at: r.created_at,
                configured: r.source == "config",
            })
            .collect())
    }

    /// Deletes a registration token created through the API. Runners that
    /// registered with it keep running. Returns whether it existed.
    pub async fn delete_registration_token(&self, org: OrgId, id: Uuid) -> Result<bool> {
        let r = sqlx::query!(
            r#"DELETE FROM registration_tokens
               WHERE org_id = $1 AND id = $2 AND source = 'api'"#,
            org.0,
            id
        )
        .execute(&self.pool)
        .await?;
        Ok(r.rows_affected() > 0)
    }

    /// Registers a runner with the registration token whose hash is
    /// `token_hash`. Returns its org and ID, or `None` if the token is
    /// unknown, expired or used up.
    pub async fn register_runner(
        &self,
        token_hash: &[u8],
        runner: NewRunner,
    ) -> Result<Option<(OrgId, Uuid)>> {
        let mut tx = self.pool.begin().await?;
        let token = sqlx::query!(
            r#"UPDATE registration_tokens SET used_at = now()
               WHERE token_hash = $1
                 AND (expires_at IS NULL OR expires_at > now())
                 AND (NOT one_time OR used_at IS NULL)
               RETURNING org_id, pool"#,
            token_hash
        )
        .fetch_optional(&mut *tx)
        .await?;
        let Some(token) = token else {
            return Ok(None);
        };
        let id = Uuid::now_v7();
        let info = &runner.info;
        sqlx::query!(
            r#"INSERT INTO runners (org_id, id, pool, name, labels, capabilities, os, arch,
                                    version, slots, ephemeral, status, public_key)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, 'online', $12)"#,
            token.org_id,
            id,
            token.pool,
            info.name,
            &info.labels,
            &info.capabilities,
            info.os,
            info.arch,
            info.version,
            info.slots,
            runner.ephemeral,
            runner.public_key
        )
        .execute(&mut *tx)
        .await?;
        sqlx::query!(
            r#"INSERT INTO runner_access_tokens (token_hash, org_id, runner_id, expires_at)
               VALUES ($1, $2, $3, now() + $4)"#,
            runner.access_token_hash,
            token.org_id,
            id,
            interval(runner.access_token_ttl)
        )
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(Some((OrgId(token.org_id), id)))
    }

    /// The key of runner `id`, if it is online or draining.
    pub async fn runner_key(&self, id: Uuid) -> Result<Option<RunnerKey>> {
        let row = sqlx::query!(
            r#"SELECT org_id, public_key AS "public_key!" FROM runners
               WHERE id = $1 AND status IN ('online', 'draining') AND public_key IS NOT NULL"#,
            id
        )
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|r| RunnerKey {
            org: OrgId(r.org_id),
            public_key: r.public_key,
        }))
    }

    /// Gives runner `id` of `org` a new access token for `assertion`, and
    /// records what the runner says it is now. Returns `false`, changing
    /// nothing, if that assertion was used before or the runner is no longer
    /// online or draining.
    pub async fn issue_access_token(
        &self,
        org: OrgId,
        id: Uuid,
        assertion: &AssertionId<'_>,
        info: &RunnerInfo,
        token_hash: &[u8],
        ttl: Duration,
    ) -> Result<bool> {
        let (jti, jti_expires_at) = (assertion.jti, assertion.expires_at);
        let mut tx = self.pool.begin().await?;
        let fresh = sqlx::query!(
            r#"INSERT INTO runner_assertions (org_id, runner_id, jti, expires_at)
               VALUES ($1, $2, $3, $4)
               ON CONFLICT DO NOTHING"#,
            org.0,
            id,
            jti,
            jti_expires_at
        )
        .execute(&mut *tx)
        .await?
        .rows_affected()
            == 1;
        if !fresh {
            return Ok(false);
        }
        let updated = sqlx::query!(
            r#"UPDATE runners SET name = $3, labels = $4, capabilities = $5, os = $6, arch = $7,
                                  version = $8, slots = $9, last_seen_at = now()
               WHERE org_id = $1 AND id = $2 AND status IN ('online', 'draining')"#,
            org.0,
            id,
            info.name,
            &info.labels,
            &info.capabilities,
            info.os,
            info.arch,
            info.version,
            info.slots
        )
        .execute(&mut *tx)
        .await?
        .rows_affected()
            == 1;
        if !updated {
            return Ok(false);
        }
        sqlx::query!(
            r#"INSERT INTO runner_access_tokens (token_hash, org_id, runner_id, expires_at)
               VALUES ($1, $2, $3, now() + $4)"#,
            token_hash,
            org.0,
            id,
            interval(ttl)
        )
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(true)
    }

    /// The runners of `org` that aren't gone, by name, plus the runners
    /// that went in the last day.
    pub async fn list_runners(&self, org: OrgId) -> Result<Vec<RunnerRow>> {
        let rows = sqlx::query!(
            r#"SELECT id, pool, name, labels, capabilities, os, arch, version, slots, ephemeral,
                      status, created_at, last_seen_at
               FROM runners
               WHERE org_id = $1 AND (status <> 'gone' OR last_seen_at > now() - interval '1 day')
               ORDER BY status = 'gone', name, id"#,
            org.0
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| RunnerRow {
                id: r.id,
                pool: r.pool,
                info: RunnerInfo {
                    name: r.name,
                    labels: r.labels,
                    capabilities: r.capabilities,
                    os: r.os,
                    arch: r.arch,
                    version: r.version,
                    slots: r.slots,
                },
                ephemeral: r.ephemeral,
                status: r.status,
                created_at: r.created_at,
                last_seen_at: r.last_seen_at,
            })
            .collect())
    }

    /// Deregisters runner `id` of `org`: it is `gone`, its access tokens
    /// stop working, and its key is refused. Its running jobs come back
    /// when their leases expire. Returns whether it was registered.
    pub async fn deregister_runner(&self, org: OrgId, id: Uuid) -> Result<bool> {
        let mut tx = self.pool.begin().await?;
        let found = sqlx::query!(
            r#"UPDATE runners SET status = 'gone' WHERE org_id = $1 AND id = $2 AND status <> 'gone'"#,
            org.0,
            id
        )
        .execute(&mut *tx)
        .await?
        .rows_affected()
            == 1;
        sqlx::query!(
            "DELETE FROM runner_access_tokens WHERE org_id = $1 AND runner_id = $2",
            org.0,
            id
        )
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(found)
    }

    /// Deletes expired access tokens and the IDs of expired assertions.
    pub async fn delete_expired_runner_tokens(&self) -> Result<()> {
        sqlx::query!("DELETE FROM runner_access_tokens WHERE expires_at < now()")
            .execute(&self.pool)
            .await?;
        sqlx::query!("DELETE FROM runner_assertions WHERE expires_at < now()")
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// The online or draining runner whose access token hashes to `hash`, if
    /// the token is valid. Marks the runner as seen now, writing that at
    /// most every 30 s ([`Store::mark_gone_runners`] works in minutes).
    pub async fn runner_by_access_token(&self, hash: &[u8]) -> Result<Option<(OrgId, Runner)>> {
        let row = sqlx::query!(
            r#"WITH r AS (
                   SELECT r.org_id, r.id, r.pool, r.name, r.labels, r.capabilities,
                          r.status = 'draining' AS draining, r.ephemeral,
                          r.last_seen_at < now() - interval '30 seconds' AS stale
                   FROM runner_access_tokens t
                   JOIN runners r ON r.org_id = t.org_id AND r.id = t.runner_id
                   WHERE t.token_hash = $1 AND t.expires_at > now()
                     AND r.status IN ('online', 'draining')
               ), seen AS (
                   UPDATE runners u SET last_seen_at = now()
                   FROM r WHERE r.stale AND u.org_id = r.org_id AND u.id = r.id
               )
               SELECT org_id AS "org_id!", id AS "id!", pool AS "pool!", name AS "name!",
                      labels AS "labels!", capabilities AS "capabilities!",
                      draining AS "draining!", ephemeral AS "ephemeral!"
               FROM r"#,
            hash
        )
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|r| {
            (
                OrgId(r.org_id),
                Runner {
                    id: r.id,
                    pool: r.pool,
                    name: r.name,
                    labels: r.labels,
                    capabilities: r.capabilities,
                    draining: r.draining,
                    ephemeral: r.ephemeral,
                },
            )
        }))
    }

    /// Stops giving runner `id` new jobs: it finishes the ones it has.
    pub async fn drain_runner(&self, org: OrgId, id: Uuid) -> Result<()> {
        sqlx::query!(
            "UPDATE runners SET status = 'draining' WHERE org_id = $1 AND id = $2 AND status = 'online'",
            org.0,
            id
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Ephemeral runners whose job has ended are gone: their tokens stop
    /// working and their keys are refused. Returns how many.
    pub async fn retire_ephemeral_runners(&self) -> Result<u64> {
        let mut tx = self.pool.begin().await?;
        let gone = sqlx::query_scalar!(
            r#"UPDATE runners r SET status = 'gone'
               WHERE r.ephemeral AND r.status = 'draining'
                 AND NOT EXISTS (SELECT 1 FROM job_leases l
                                 WHERE l.org_id = r.org_id AND l.runner_id = r.id)
               RETURNING r.id"#
        )
        .fetch_all(&mut *tx)
        .await?;
        sqlx::query!(
            r#"DELETE FROM runner_access_tokens t USING runners r
               WHERE r.id = ANY($1) AND t.org_id = r.org_id AND t.runner_id = r.id"#,
            &gone
        )
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(gone.len() as u64)
    }

    /// Up to `limit` queued jobs whose `runs-on` labels and capabilities are
    /// covered by `labels` and `capabilities`, oldest first. Nothing is
    /// locked: [`RunTx::assign_job`] claims one.
    pub async fn queued_candidates(
        &self,
        org: OrgId,
        labels: &[String],
        capabilities: &[String],
        limit: i64,
    ) -> Result<Vec<JobRef>> {
        let rows = sqlx::query!(
            r#"SELECT id, run_id FROM jobs
               WHERE org_id = $1 AND status = 'queued'
                 AND runs_on <@ $2 AND capabilities <@ $3
               ORDER BY queued_at, id
               LIMIT $4"#,
            org.0,
            labels,
            capabilities,
            limit
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| JobRef {
                org,
                job: r.id,
                run: r.run_id,
            })
            .collect())
    }

    /// The jobs leased to `runner`.
    pub async fn leased_jobs(&self, org: OrgId, runner: Uuid) -> Result<Vec<LeasedJob>> {
        let rows = sqlx::query!(
            r#"SELECT j.id, j.run_id, j.status, j.lease_seq, j.attempt
               FROM job_leases l JOIN jobs j ON j.org_id = l.org_id AND j.id = l.job_id
               WHERE l.org_id = $1 AND l.runner_id = $2 AND j.lease_seq = l.lease_seq"#,
            org.0,
            runner
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|r| {
                Ok(LeasedJob {
                    org,
                    job: r.id,
                    run: r.run_id,
                    status: parse(&r.status)?,
                    lease_seq: r.lease_seq,
                    attempt: r.attempt,
                })
            })
            .collect()
    }

    /// Renews the lease of `job` for `ttl` if `runner` still holds lease
    /// `lease_seq`, moving it from `assigned` to `running` and stamping its
    /// attempt's `started_at` (the runner has it). `None` when the lease is
    /// stale. `Sync` renews this way: the runner times its leases by it.
    pub async fn renew_lease(
        &self,
        org: OrgId,
        runner: Option<Uuid>,
        job: Uuid,
        lease_seq: i64,
        ttl: Duration,
    ) -> Result<Option<Renewed>> {
        self.renew(org, runner, job, lease_seq, ttl, ttl).await
    }

    /// Like [`Store::renew_lease`], but extends the lease only when less
    /// than half of `ttl` is left, so the frequent calls that renew on the
    /// side (`PushJobEvents`) mostly write nothing.
    pub async fn renew_lease_lazily(
        &self,
        org: OrgId,
        runner: Option<Uuid>,
        job: Uuid,
        lease_seq: i64,
        ttl: Duration,
    ) -> Result<Option<Renewed>> {
        self.renew(org, runner, job, lease_seq, ttl, ttl / 2).await
    }

    /// Checks the lease, and extends it to `ttl` from now if less than
    /// `below` is left. The first renewal also starts the job. `cur` reads
    /// without locking, so the writes recheck: a lease released meanwhile
    /// ([`RunTx::release_job`]) is stale, and its closed attempt isn't
    /// stamped as started.
    async fn renew(
        &self,
        org: OrgId,
        runner: Option<Uuid>,
        job: Uuid,
        lease_seq: i64,
        ttl: Duration,
        below: Duration,
    ) -> Result<Option<Renewed>> {
        let row = sqlx::query!(
            r#"WITH cur AS (
                   SELECT j.id, j.run_id, j.attempt, j.status,
                          j.status = 'assigned' OR l.expires_at < now() + $6 AS extend
                   FROM jobs j JOIN job_leases l ON l.org_id = j.org_id AND l.job_id = j.id
                   WHERE j.org_id = $1 AND j.id = $3 AND j.lease_seq = $4
                     AND l.lease_seq = $4 AND ($2::uuid IS NULL OR l.runner_id = $2)
                     AND j.status IN ('assigned', 'running', 'canceling')
               ), lease AS (
                   UPDATE job_leases l SET expires_at = now() + $5
                   FROM cur WHERE cur.extend AND l.org_id = $1 AND l.job_id = cur.id
                     AND l.lease_seq = $4
                   RETURNING l.job_id
               ), started AS (
                   -- The runner has the job: assigned becomes running. A job
                   -- cancelled before this first renewal stays canceling,
                   -- but has started too.
                   UPDATE jobs j SET status = CASE j.status WHEN 'assigned' THEN 'running'
                                                            ELSE j.status END,
                       started_at = coalesce(j.started_at, now()), version = j.version + 1
                   FROM cur WHERE j.org_id = $1 AND j.id = cur.id AND j.status = cur.status
                     AND j.lease_seq = $4
                     AND (j.status = 'assigned' OR (j.status = 'canceling' AND j.started_at IS NULL))
                   RETURNING j.id, old.status = 'assigned' AS moved
               ), a AS (
                   UPDATE job_attempts a SET started_at = coalesce(a.started_at, now())
                   FROM cur JOIN started ON started.id = cur.id
                   WHERE a.org_id = $1 AND a.job_id = cur.id AND a.attempt = cur.attempt
               )
               SELECT run_id, attempt, status = 'canceling' AS "cancelled!",
                      EXISTS (SELECT 1 FROM started WHERE moved) AS "started!"
               FROM cur
               WHERE NOT cur.extend OR EXISTS (SELECT 1 FROM lease)"#,
            org.0,
            runner,
            job,
            lease_seq,
            interval(ttl),
            interval(below)
        )
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|r| Renewed {
            attempt: r.attempt,
            run: r.run_id,
            cancelled: r.cancelled,
            started: r.started,
        }))
    }

    /// Stores a job token for `job`'s lease `lease_seq`: a plain one, or
    /// with `push`, a push token for one step and the refs it may update.
    pub async fn put_job_token(
        &self,
        org: OrgId,
        job: Uuid,
        lease_seq: i64,
        token_hash: &[u8],
        push: Option<(i32, &[String])>,
    ) -> Result<()> {
        let (kind, step, refs) = match push {
            None => ("job", None, &[][..]),
            Some((step, refs)) => ("push", Some(step), refs),
        };
        sqlx::query!(
            r#"INSERT INTO job_tokens (org_id, token_hash, job_id, lease_seq, kind, step_idx, push_refs)
               VALUES ($1, $2, $3, $4, $5, $6, $7)"#,
            org.0,
            token_hash,
            job,
            lease_seq,
            kind,
            step,
            refs
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// The job whose token hashes to `hash`, if the token is valid: its job
    /// still holds the lease it was issued for and hasn't ended.
    pub async fn job_by_token(&self, hash: &[u8]) -> Result<Option<JobToken>> {
        let row = sqlx::query!(
            r#"SELECT t.org_id, t.job_id, t.lease_seq, t.kind, t.step_idx, t.push_refs, j.run_id
               FROM job_tokens t
               JOIN job_leases l ON l.org_id = t.org_id AND l.job_id = t.job_id
               JOIN jobs j ON j.org_id = t.org_id AND j.id = t.job_id
               WHERE t.token_hash = $1 AND l.lease_seq = t.lease_seq"#,
            hash
        )
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|r| JobToken {
            org: OrgId(r.org_id),
            job: r.job_id,
            run: r.run_id,
            lease_seq: r.lease_seq,
            push: (r.kind == "push").then(|| (r.step_idx.unwrap_or(-1), r.push_refs)),
        }))
    }

    /// The repository URL of `job`'s run.
    pub async fn job_repo_url(&self, org: OrgId, job: Uuid) -> Result<Option<String>> {
        Ok(sqlx::query_scalar!(
            r#"SELECT p.repo_url FROM jobs j
               JOIN runs r ON r.org_id = j.org_id AND r.id = j.run_id
               JOIN projects p ON p.org_id = r.org_id AND p.id = r.project_id
               WHERE j.org_id = $1 AND j.id = $2"#,
            org.0,
            job
        )
        .fetch_optional(&self.pool)
        .await?)
    }

    /// Records that `job` pushes `sha` to `git_ref` of `repo_url`, so the
    /// forge's event for it starts no run.
    pub async fn record_kiln_push(
        &self,
        org: OrgId,
        repo_url: &str,
        git_ref: &str,
        sha: &str,
        job: Uuid,
    ) -> Result<()> {
        sqlx::query!(
            r#"INSERT INTO kiln_pushes (org_id, repo_url, git_ref, sha, job_id)
               VALUES ($1, $2, $3, $4, $5)
               ON CONFLICT (org_id, repo_url, git_ref, sha) DO UPDATE SET created_at = now()"#,
            org.0,
            repo_url,
            git_ref,
            sha,
            job
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// The job that pushed `sha` to `git_ref` of `repo_url` in the last day,
    /// if a Kiln job did.
    pub async fn kiln_push(
        &self,
        org: OrgId,
        repo_url: &str,
        git_ref: &str,
        sha: &str,
    ) -> Result<Option<Uuid>> {
        Ok(sqlx::query_scalar!(
            r#"SELECT job_id FROM kiln_pushes
               WHERE org_id = $1 AND repo_url = $2 AND git_ref = $3 AND sha = $4
                 AND created_at > now() - interval '1 day'"#,
            org.0,
            repo_url,
            git_ref,
            sha
        )
        .fetch_optional(&self.pool)
        .await?)
    }

    /// The job whose token hashes to `hash`, also for a while after its
    /// lease ended ([`Store::delete_dead_job_tokens`]): what `CompleteJob`
    /// takes, so a runner that retries it after a lost reply hears that the
    /// job was completed. Any other use needs [`Store::job_by_token`].
    pub async fn job_by_token_for_completion(&self, hash: &[u8]) -> Result<Option<JobToken>> {
        let row = sqlx::query!(
            r#"SELECT t.org_id, t.job_id, t.lease_seq, t.kind, t.step_idx, t.push_refs, j.run_id
               FROM job_tokens t
               JOIN jobs j ON j.org_id = t.org_id AND j.id = t.job_id
               WHERE t.token_hash = $1"#,
            hash
        )
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|r| JobToken {
            org: OrgId(r.org_id),
            job: r.job_id,
            run: r.run_id,
            lease_seq: r.lease_seq,
            push: (r.kind == "push").then(|| (r.step_idx.unwrap_or(-1), r.push_refs)),
        }))
    }

    /// Forgets Kiln's pushes older than a day.
    pub async fn delete_old_kiln_pushes(&self) -> Result<()> {
        sqlx::query!("DELETE FROM kiln_pushes WHERE created_at < now() - interval '1 day'")
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Deletes the tokens of jobs that ended or moved to another lease, 10
    /// minutes after their attempt ended: until then a `CompleteJob` sent
    /// again still finds its token ([`Store::job_by_token_for_completion`]).
    pub async fn delete_dead_job_tokens(&self) -> Result<u64> {
        Ok(sqlx::query!(
            r#"DELETE FROM job_tokens t
               WHERE NOT EXISTS (SELECT 1 FROM job_leases l
                                 WHERE l.org_id = t.org_id AND l.job_id = t.job_id
                                   AND l.lease_seq = t.lease_seq)
                 AND NOT EXISTS (SELECT 1 FROM job_attempts a
                                 WHERE a.org_id = t.org_id AND a.job_id = t.job_id
                                   AND a.lease_seq = t.lease_seq
                                   AND a.finished_at > now() - interval '10 minutes')"#
        )
        .execute(&self.pool)
        .await?
        .rows_affected())
    }

    /// A job's lease state, if it exists in `org`. The runner is the one
    /// holding its lease, or once that ended, the one its last attempt had.
    pub async fn job_lease(&self, org: OrgId, job: Uuid) -> Result<Option<JobLease>> {
        let row = sqlx::query!(
            r#"SELECT j.run_id, j.status, j.result, coalesce(l.runner_id, a.runner_id) AS runner_id,
                      j.lease_seq, j.attempt
               FROM jobs j
               LEFT JOIN job_leases l
                 ON l.org_id = j.org_id AND l.job_id = j.id AND l.lease_seq = j.lease_seq
               LEFT JOIN job_attempts a
                 ON a.org_id = j.org_id AND a.job_id = j.id AND a.attempt = j.attempt
               WHERE j.org_id = $1 AND j.id = $2"#,
            org.0,
            job
        )
        .fetch_optional(&self.pool)
        .await?;
        row.map(|r| {
            Ok(JobLease {
                run: r.run_id,
                status: parse(&r.status)?,
                result: parse_opt(r.result.as_deref())?,
                runner: r.runner_id,
                lease_seq: r.lease_seq,
                attempt: r.attempt,
            })
        })
        .transpose()
    }

    /// How the attempt that held lease `lease_seq` of `job` ended, if it
    /// has: a `CompleteJob` sent again after the job was retried finds it.
    pub async fn attempt_result(
        &self,
        org: OrgId,
        job: Uuid,
        lease_seq: i64,
    ) -> Result<Option<JobResult>> {
        let r = sqlx::query_scalar!(
            r#"SELECT result FROM job_attempts
               WHERE org_id = $1 AND job_id = $2 AND lease_seq = $3 AND finished_at IS NOT NULL"#,
            org.0,
            job,
            lease_seq
        )
        .fetch_optional(&self.pool)
        .await?
        .flatten();
        parse_opt(r.as_deref())
    }

    /// Up to `limit` running jobs, in every org, that have run past their
    /// time limit by more than `slack`: their own `timeout:`, else
    /// `default`, at most `max`. Their runners should have stopped them.
    pub async fn overdue_jobs(
        &self,
        default: Duration,
        max: Option<Duration>,
        slack: Duration,
        limit: i64,
    ) -> Result<Vec<OverdueJob>> {
        let ms = |d: Duration| i64::try_from(d.as_millis()).unwrap_or(i64::MAX);
        let rows = sqlx::query!(
            r#"SELECT j.org_id, j.run_id, j.id,
                      least(CASE j.timeout_ms WHEN 0 THEN $1 ELSE j.timeout_ms END, $2)
                          AS "timeout_ms!"
               FROM job_leases l JOIN jobs j ON j.org_id = l.org_id AND j.id = l.job_id
               WHERE j.status = 'running' AND j.started_at IS NOT NULL
                 AND j.started_at + make_interval(secs =>
                       (least(CASE j.timeout_ms WHEN 0 THEN $1 ELSE j.timeout_ms END, $2) + $3)
                       / 1000.0) < now()
               LIMIT $4"#,
            ms(default),
            max.map_or(i64::MAX, ms),
            ms(slack),
            limit
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| OverdueJob {
                org: OrgId(r.org_id),
                run: r.run_id,
                job: r.id,
                timeout_ms: r.timeout_ms,
            })
            .collect())
    }

    /// Up to `limit` jobs whose leases have expired, in every org. Nothing is
    /// locked: [`RunTx::release_job`] rechecks the lease.
    pub async fn expired_leases(&self, limit: i64) -> Result<Vec<LeasedJob>> {
        let rows = sqlx::query!(
            r#"SELECT j.org_id, j.id, j.run_id, j.status, j.lease_seq, j.attempt
               FROM job_leases l JOIN jobs j ON j.org_id = l.org_id AND j.id = l.job_id
               WHERE l.expires_at < now()
               ORDER BY l.expires_at
               LIMIT $1"#,
            limit
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|r| {
                Ok(LeasedJob {
                    org: OrgId(r.org_id),
                    job: r.id,
                    run: r.run_id,
                    status: parse(&r.status)?,
                    lease_seq: r.lease_seq,
                    attempt: r.attempt,
                })
            })
            .collect()
    }

    /// What a job's assignment carries: its run's snapshot, where to get the
    /// source, and the jobs it needs with their files.
    pub async fn assignment_data(&self, org: OrgId, job: Uuid) -> Result<Option<AssignmentData>> {
        let row = sqlx::query!(
            r#"SELECT j.run_id, j.name, j.needs, r.event, r.pipeline_ir, r.sha, p.repo_url
               FROM jobs j
               JOIN runs r ON r.org_id = j.org_id AND r.id = j.run_id
               JOIN projects p ON p.org_id = r.org_id AND p.id = r.project_id
               WHERE j.org_id = $1 AND j.id = $2"#,
            org.0,
            job
        )
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let needed = sqlx::query!(
            r#"SELECT j.name, j.result, o.blob_key AS "blob_key?", o.size AS "size?",
                      o.sha256 AS "sha256?"
               FROM jobs j
               LEFT JOIN job_files o ON o.org_id = j.org_id AND o.job_id = j.id
               WHERE j.org_id = $1 AND j.run_id = $2 AND j.name = ANY($3)
               ORDER BY j.name, o.blob_key"#,
            org.0,
            row.run_id,
            &row.needs
        )
        .fetch_all(&self.pool)
        .await?;
        let mut needs: Vec<Need> = Vec::new();
        for n in needed {
            if needs.last().is_none_or(|last| last.name != n.name) {
                needs.push(Need {
                    name: n.name.clone(),
                    result: parse_opt(n.result.as_deref())?,
                    files: Vec::new(),
                    outputs: Vec::new(),
                });
            }
            if let (Some(blob_key), Some(size), Some(sha256)) = (n.blob_key, n.size, n.sha256)
                && let Some(last) = needs.last_mut()
            {
                last.files.push(JobFile {
                    blob_key,
                    size,
                    sha256,
                });
            }
        }
        let values = sqlx::query!(
            r#"SELECT j.name AS job, v.name, v.value::text AS "value!"
               FROM job_output_values v
               JOIN jobs j ON j.org_id = v.org_id AND j.id = v.job_id
               WHERE v.org_id = $1 AND j.run_id = $2 AND j.name = ANY($3)"#,
            org.0,
            row.run_id,
            &row.needs
        )
        .fetch_all(&self.pool)
        .await?;
        for v in values {
            if let Some(n) = needs.iter_mut().find(|n| n.name == v.job) {
                n.outputs.push((v.name, v.value));
            }
        }
        Ok(Some(AssignmentData {
            run: row.run_id,
            job_name: row.name,
            event: row.event,
            pipeline_ir: row.pipeline_ir,
            repo_url: row.repo_url,
            sha: row.sha,
            needs,
        }))
    }

    /// Marks runners not seen for `older_than` as `gone`; returns how many.
    /// Their jobs are taken from them when their leases expire.
    pub async fn mark_gone_runners(&self, older_than: Duration) -> Result<u64> {
        Ok(sqlx::query!(
            r#"UPDATE runners SET status = 'gone'
               WHERE status <> 'gone' AND last_seen_at < now() - $1::interval"#,
            interval(older_than)
        )
        .execute(&self.pool)
        .await?
        .rows_affected())
    }

    /// Up to `limit` jobs queued for longer than `older_than`, in every org.
    /// Nothing is locked: [`RunTx::expire_queued_job`] rechecks.
    pub async fn expired_queued(&self, older_than: Duration, limit: i64) -> Result<Vec<JobRef>> {
        let rows = sqlx::query!(
            r#"SELECT org_id, id, run_id FROM jobs
               WHERE status = 'queued' AND queued_at < now() - $1::interval
               ORDER BY queued_at
               LIMIT $2"#,
            interval(older_than),
            limit
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| JobRef {
                org: OrgId(r.org_id),
                job: r.id,
                run: r.run_id,
            })
            .collect())
    }

    /// Whether an online runner in `org` offers `labels` and `capabilities`,
    /// so a queued job that needs them can be taken.
    pub async fn online_runner_covers(
        &self,
        org: OrgId,
        labels: &[String],
        capabilities: &[String],
    ) -> Result<bool> {
        Ok(sqlx::query_scalar!(
            r#"SELECT EXISTS (
                   SELECT 1 FROM runners
                   WHERE org_id = $1 AND status = 'online'
                     AND labels @> $2 AND capabilities @> $3) AS "e!""#,
            org.0,
            labels,
            capabilities
        )
        .fetch_one(&self.pool)
        .await?)
    }

    /// The output values of a run's jobs, for the REST API: `(job, name,
    /// value as JSON)`.
    pub async fn run_output_values(
        &self,
        org: OrgId,
        run: Uuid,
    ) -> Result<Vec<(Uuid, String, String)>> {
        let rows = sqlx::query!(
            r#"SELECT v.job_id, v.name, v.value::text AS "value!"
               FROM job_output_values v
               JOIN jobs j ON j.org_id = v.org_id AND j.id = v.job_id
               WHERE v.org_id = $1 AND j.run_id = $2
               ORDER BY v.job_id, v.name"#,
            org.0,
            run
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| (r.job_id, r.name, r.value))
            .collect())
    }

    /// A job's attempts, oldest first.
    pub async fn job_attempts(&self, org: OrgId, job: Uuid) -> Result<Vec<Attempt>> {
        let rows = sqlx::query!(
            r#"SELECT attempt, run_attempt, runner_id, assigned_at, started_at, finished_at,
                      result, reason_code, reason
               FROM job_attempts WHERE org_id = $1 AND job_id = $2 ORDER BY attempt"#,
            org.0,
            job
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|r| {
                Ok(Attempt {
                    attempt: r.attempt,
                    run_attempt: r.run_attempt,
                    runner_id: r.runner_id,
                    assigned_at: r.assigned_at,
                    started_at: r.started_at,
                    finished_at: r.finished_at,
                    result: parse_opt(r.result.as_deref())?,
                    reason_code: parse_opt(r.reason_code.as_deref())?,
                    reason: r.reason,
                })
            })
            .collect()
    }

    /// The steps of `job`'s attempt, in order.
    pub async fn job_steps(&self, org: OrgId, job: Uuid, attempt: i32) -> Result<Vec<Step>> {
        let rows = sqlx::query!(
            r#"SELECT idx, name, outcome, allowed, exit_code, reason, duration_ms
               FROM steps WHERE org_id = $1 AND job_id = $2 AND attempt = $3 ORDER BY idx"#,
            org.0,
            job,
            attempt
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|r| {
                Ok(Step {
                    index: r.idx,
                    name: r.name,
                    outcome: parse_opt(r.outcome.as_deref())?,
                    allowed: r.allowed,
                    exit_code: r.exit_code,
                    reason: r.reason,
                    duration_ms: r.duration_ms,
                })
            })
            .collect()
    }
}

impl RunTx {
    /// Locks a run like [`RunTx::lock_run`], but returns `None` at once if
    /// another transaction holds it (or it doesn't exist), so dispatch can
    /// try another job.
    pub async fn try_lock_run(&mut self, run: Uuid) -> Result<Option<LockedRun>> {
        let row = sqlx::query!(
            r#"SELECT r.status, r.result, r.event, r.pipeline_ir, r.cancelled_at, r.started_at,
                      p.name AS project, r.number, r.sha, r.trigger, r.forge, r.forge_repo,
                      r.attempt, r.concurrency_group, r.group_admitted_at, r.cancel_code,
                      r.cancel_reason
               FROM runs r JOIN projects p ON p.org_id = r.org_id AND p.id = r.project_id
               WHERE r.org_id = $1 AND r.id = $2 FOR UPDATE OF r SKIP LOCKED"#,
            self.org.0,
            run
        )
        .fetch_optional(&mut *self.tx)
        .await?;
        row.map(|r| {
            Ok(LockedRun {
                status: parse(&r.status)?,
                result: parse_opt(r.result.as_deref())?,
                event: r.event,
                pipeline_ir: r.pipeline_ir,
                cancelled: r.cancelled_at.is_some(),
                started: r.started_at.is_some(),
                project: r.project,
                number: r.number,
                sha: r.sha,
                trigger: r.trigger,
                forge: r.forge.zip(r.forge_repo),
                attempt: r.attempt,
                group: r.concurrency_group,
                group_admitted: r.group_admitted_at.is_some(),
                cancel: Ending::new(parse(&r.cancel_code)?, r.cancel_reason),
            })
        })
        .transpose()
    }

    /// Leases `job` to `runner` for `ttl` if it is still queued: `assigned`,
    /// with the next lease and attempt, and a row in `job_attempts`. Lock its
    /// run first.
    pub async fn assign_job(
        &mut self,
        job: Uuid,
        runner: Uuid,
        ttl: Duration,
    ) -> Result<Option<Lease>> {
        let row = sqlx::query!(
            r#"UPDATE jobs SET status = 'assigned', lease_seq = lease_seq + 1,
                   attempt = attempt + 1, version = version + 1
               WHERE org_id = $1 AND id = $2 AND status = 'queued'
               RETURNING lease_seq, attempt, run_attempt"#,
            self.org.0,
            job
        )
        .fetch_optional(&mut *self.tx)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        sqlx::query!(
            r#"INSERT INTO job_leases (org_id, job_id, runner_id, lease_seq, expires_at)
               VALUES ($1, $2, $3, $4, now() + $5)"#,
            self.org.0,
            job,
            runner,
            row.lease_seq,
            interval(ttl)
        )
        .execute(&mut *self.tx)
        .await?;
        sqlx::query!(
            r#"INSERT INTO job_attempts (org_id, job_id, attempt, run_attempt, runner_id,
                                        lease_seq)
               VALUES ($1, $2, $3, $4, $5, $6)"#,
            self.org.0,
            job,
            row.attempt,
            row.run_attempt,
            runner,
            row.lease_seq
        )
        .execute(&mut *self.tx)
        .await?;
        Ok(Some(Lease {
            seq: row.lease_seq,
            attempt: row.attempt,
            run_attempt: row.run_attempt,
        }))
    }

    /// Ends a leased job as `end` says, if `runner` still holds lease
    /// `lease_seq` (the fencing in runner-protocol.md, section 5), and
    /// closes its attempt. Returns `false` when the lease is stale. Lock its
    /// run first.
    pub async fn finish_leased_job(
        &mut self,
        job: Uuid,
        runner: Uuid,
        lease_seq: i64,
        end: &Ending,
        allowed: bool,
    ) -> Result<bool> {
        // A job cancelled while with its runner ends with the cancel's code
        // and reason (`superseded`, `fail_fast: …`, or `timeout` from the
        // lease watcher), not the runner's generic one.
        let row = sqlx::query!(
            r#"UPDATE jobs SET status = 'ended',
                   result = CASE WHEN status = 'canceling' AND $5 = 'cancelled'
                                  AND cancel_code = 'timeout'
                                 THEN 'timed_out' ELSE $5 END,
                   reason_code = CASE WHEN status = 'canceling' AND $5 = 'cancelled'
                                       AND cancel_code IS NOT NULL
                                      THEN cancel_code ELSE $6 END,
                   reason = CASE WHEN status = 'canceling' AND $5 = 'cancelled'
                                  AND cancel_code IS NOT NULL
                                 THEN cancel_reason ELSE $7 END,
                   allowed_failure = $8,
                   finished_at = now(), version = version + 1
               WHERE org_id = $1 AND id = $2 AND lease_seq = $4
                 AND status IN ('assigned', 'running', 'canceling')
                 AND EXISTS (SELECT 1 FROM job_leases l
                             WHERE l.org_id = $1 AND l.job_id = $2 AND l.runner_id = $3
                               AND l.lease_seq = $4)
               RETURNING attempt, result AS "result!", reason_code, reason"#,
            self.org.0,
            job,
            runner,
            lease_seq,
            end.result.as_str(),
            end.code.map(ReasonCode::as_str),
            end.reason,
            allowed
        )
        .fetch_optional(&mut *self.tx)
        .await?;
        let Some(row) = row else {
            return Ok(false);
        };
        let end = Ending {
            result: parse(&row.result)?,
            code: parse_opt(row.reason_code.as_deref())?,
            reason: row.reason,
        };
        self.end_lease(job).await?;
        self.close_attempt(job, row.attempt, &end, None).await?;
        Ok(true)
    }

    /// What deciding a retry of `job`'s current attempt needs: its name, its
    /// status, the exit code of the step that failed the attempt (if one
    /// did, and wasn't allowed to), and how many attempts each `retry:`
    /// rule has added in this run attempt. Lock its run first.
    pub async fn retry_facts(&mut self, job: Uuid) -> Result<Option<RetryFacts>> {
        let row = sqlx::query!(
            r#"SELECT j.name, j.status,
                      (SELECT s.exit_code FROM steps s
                       WHERE s.org_id = j.org_id AND s.job_id = j.id AND s.attempt = j.attempt
                         AND s.outcome = 'failure' AND NOT s.allowed
                       ORDER BY s.idx LIMIT 1) AS exit_code,
                      coalesce((SELECT array_agg(a.retry_rule ORDER BY a.attempt)
                                FROM job_attempts a
                                WHERE a.org_id = j.org_id AND a.job_id = j.id
                                  AND a.run_attempt = j.run_attempt
                                  AND a.retry_rule IS NOT NULL), '{}') AS "rules!: Vec<i16>"
               FROM jobs j WHERE j.org_id = $1 AND j.id = $2"#,
            self.org.0,
            job
        )
        .fetch_optional(&mut *self.tx)
        .await?;
        row.map(|r| {
            let mut used = Vec::new();
            for rule in r.rules {
                let i = usize::try_from(rule).unwrap_or(0);
                used.resize(used.len().max(i + 1), 0u32);
                used[i] += 1;
            }
            Ok(RetryFacts {
                name: r.name,
                status: parse(&r.status)?,
                exit_code: r.exit_code,
                used,
            })
        })
        .transpose()
    }

    /// Ends the attempt of a leased job as `end` says and queues the job
    /// again: `retry:` rule `rule` matched. Fenced like
    /// [`RunTx::finish_leased_job`]; never for a job being cancelled.
    /// Returns `false` when the lease is stale. Lock its run first.
    pub async fn retry_leased_job(
        &mut self,
        job: Uuid,
        runner: Uuid,
        lease_seq: i64,
        end: &Ending,
        rule: usize,
    ) -> Result<bool> {
        let attempt = sqlx::query_scalar!(
            r#"UPDATE jobs SET status = 'queued', queued_at = now(), started_at = NULL,
                   version = version + 1
               WHERE org_id = $1 AND id = $2 AND lease_seq = $4
                 AND status IN ('assigned', 'running')
                 AND EXISTS (SELECT 1 FROM job_leases l
                             WHERE l.org_id = $1 AND l.job_id = $2 AND l.runner_id = $3
                               AND l.lease_seq = $4)
               RETURNING attempt"#,
            self.org.0,
            job,
            runner,
            lease_seq
        )
        .fetch_optional(&mut *self.tx)
        .await?;
        let Some(attempt) = attempt else {
            return Ok(false);
        };
        let rule = i16::try_from(rule).unwrap_or(i16::MAX);
        self.end_lease(job).await?;
        self.close_attempt(job, attempt, end, Some(rule)).await?;
        Ok(true)
    }

    /// Deletes `job`'s lease: its runner no longer has it.
    pub(crate) async fn end_lease(&mut self, job: Uuid) -> Result<()> {
        sqlx::query!(
            "DELETE FROM job_leases WHERE org_id = $1 AND job_id = $2",
            self.org.0,
            job
        )
        .execute(&mut *self.tx)
        .await?;
        Ok(())
    }

    /// Ends an attempt, with the exit code of the step that failed it and
    /// the `retry:` rule that runs the job again, if any. An attempt row is
    /// never changed after this.
    async fn close_attempt(
        &mut self,
        job: Uuid,
        attempt: i32,
        end: &Ending,
        retry_rule: Option<i16>,
    ) -> Result<()> {
        sqlx::query!(
            r#"UPDATE job_attempts a SET finished_at = now(), result = $4, reason_code = $5,
                   reason = $6, retry_rule = $7,
                   exit_code = (SELECT s.exit_code FROM steps s
                                WHERE s.org_id = a.org_id AND s.job_id = a.job_id
                                  AND s.attempt = a.attempt AND s.outcome = 'failure'
                                  AND NOT s.allowed
                                ORDER BY s.idx LIMIT 1)
               WHERE org_id = $1 AND job_id = $2 AND attempt = $3 AND finished_at IS NULL"#,
            self.org.0,
            job,
            attempt,
            end.result.as_str(),
            end.code.map(ReasonCode::as_str),
            end.reason,
            retry_rule
        )
        .execute(&mut *self.tx)
        .await?;
        Ok(())
    }

    /// Takes a job away from its runner if it still holds lease `lease_seq`
    /// (server-state.md, section 3). The attempt ends as an `error`
    /// (`runner_lost`), or `cancelled` if the job was being cancelled, and
    /// the job:
    /// - ends `cancelled` if it was being cancelled;
    /// - goes back to the queue for free if the attempt never started,
    ///   unless that happened [`MAX_UNSTARTED`] times in this run attempt
    ///   (then it ends as an error, `runner_error`);
    /// - goes back to the queue if it started, has started fewer than
    ///   `max_attempts` times in this run attempt and may be retried while
    ///   running (`retry_running`); otherwise it ends with the attempt's
    ///   error.
    ///
    /// Lock its run first.
    pub async fn release_job(&mut self, job: Uuid, lease_seq: i64, why: &str) -> Result<Released> {
        let row = sqlx::query!(
            r#"SELECT j.status, j.attempt, j.run_attempt, j.max_attempts, j.retry_running,
                      j.cancel_code, j.cancel_reason,
                      a.started_at AS "started_at?",
                      (SELECT count(*) FROM job_attempts s
                       WHERE s.org_id = j.org_id AND s.job_id = j.id
                         AND s.run_attempt = j.run_attempt AND s.started_at IS NOT NULL)
                          AS "started!",
                      (SELECT count(*) FROM job_attempts s
                       WHERE s.org_id = j.org_id AND s.job_id = j.id
                         AND s.run_attempt = j.run_attempt AND s.started_at IS NULL)
                          AS "unstarted!"
               FROM jobs j
               LEFT JOIN job_attempts a
                 ON a.org_id = j.org_id AND a.job_id = j.id AND a.attempt = j.attempt
               WHERE j.org_id = $1 AND j.id = $2 AND j.lease_seq = $3
                 AND j.status IN ('assigned', 'running', 'canceling')
               FOR UPDATE OF j"#,
            self.org.0,
            job,
            lease_seq
        )
        .fetch_optional(&mut *self.tx)
        .await?;
        let Some(row) = row else {
            return Ok(Released::Stale);
        };
        let started = row.started_at.is_some();
        // How the attempt ends, and how the job does (`None`: it goes back
        // to the queue).
        let lost = Ending::new(ReasonCode::RunnerLost, why);
        let (attempt_end, job_end) = if parse::<JobStatus>(&row.status)? == JobStatus::Canceling {
            let code = parse_opt(row.cancel_code.as_deref())?.unwrap_or(ReasonCode::Cancelled);
            let reason = match row.cancel_reason.as_str() {
                "" => "the run was cancelled",
                r => r,
            };
            let cancelled = Ending::new(code, format!("{reason}; {why}"));
            (cancelled.clone(), Some(cancelled))
        } else if !started && row.unstarted >= MAX_UNSTARTED {
            let reason = format!("assigned {} times without starting; {why}", row.unstarted);
            (lost, Some(Ending::new(ReasonCode::RunnerError, reason)))
        } else if !started {
            (lost, None)
        } else if !row.retry_running {
            (lost.clone(), Some(lost))
        } else if row.started >= i64::from(row.max_attempts) {
            let reason = format!("{why}, {} times", row.started);
            (lost, Some(Ending::new(ReasonCode::RunnerLost, reason)))
        } else {
            (lost, None)
        };
        self.end_lease(job).await?;
        self.close_attempt(job, row.attempt, &attempt_end, None)
            .await?;
        match job_end {
            Some(end) => {
                sqlx::query!(
                    r#"UPDATE jobs SET status = 'ended', result = $3, reason_code = $4,
                           reason = $5, finished_at = now(), version = version + 1
                       WHERE org_id = $1 AND id = $2"#,
                    self.org.0,
                    job,
                    end.result.as_str(),
                    end.code.map(ReasonCode::as_str),
                    end.reason
                )
                .execute(&mut *self.tx)
                .await?;
                Ok(Released::Ended(end))
            }
            None => {
                sqlx::query!(
                    r#"UPDATE jobs SET status = 'queued', queued_at = now(), started_at = NULL,
                           version = version + 1
                       WHERE org_id = $1 AND id = $2"#,
                    self.org.0,
                    job
                )
                .execute(&mut *self.tx)
                .await?;
                Ok(Released::Requeued)
            }
        }
    }

    /// Ends a job queued for longer than `older_than` as an error
    /// (`no_runner`), if it is still queued. Lock its run first.
    pub async fn expire_queued_job(&mut self, job: Uuid, older_than: Duration) -> Result<bool> {
        let end = Ending::new(
            ReasonCode::NoRunner,
            format!("no runner took the job within {}", human(older_than)),
        );
        let done = sqlx::query!(
            r#"UPDATE jobs SET status = 'ended', result = $3, reason_code = $4, reason = $5,
                   finished_at = now(), version = version + 1
               WHERE org_id = $1 AND id = $2 AND status = 'queued'
                 AND queued_at < now() - $6::interval"#,
            self.org.0,
            job,
            end.result.as_str(),
            end.code.map(ReasonCode::as_str),
            end.reason,
            interval(older_than)
        )
        .execute(&mut *self.tx)
        .await?;
        Ok(done.rows_affected() == 1)
    }

    /// Records a finished job's file archives.
    pub async fn put_files(&mut self, job: Uuid, files: &[JobFile]) -> Result<()> {
        for o in files {
            sqlx::query!(
                r#"INSERT INTO job_files (org_id, job_id, blob_key, size, sha256)
                   VALUES ($1, $2, $3, $4, $5)
                   ON CONFLICT (org_id, job_id, blob_key) DO NOTHING"#,
                self.org.0,
                job,
                o.blob_key,
                o.size,
                o.sha256
            )
            .execute(&mut *self.tx)
            .await?;
        }
        Ok(())
    }

    /// Records a finished job's output values: `(name, value as JSON)`.
    pub async fn put_output_values(
        &mut self,
        job: Uuid,
        values: &[(String, String)],
    ) -> Result<()> {
        for (name, value) in values {
            sqlx::query!(
                r#"INSERT INTO job_output_values (org_id, job_id, name, value)
                   VALUES ($1, $2, $3, $4::text::jsonb)
                   ON CONFLICT (org_id, job_id, name) DO NOTHING"#,
                self.org.0,
                job,
                name,
                value
            )
            .execute(&mut *self.tx)
            .await?;
        }
        Ok(())
    }

    /// The output values of a run's jobs: `(job, name, value as JSON)`.
    pub async fn output_values(&mut self, run: Uuid) -> Result<Vec<(Uuid, String, String)>> {
        let rows = sqlx::query!(
            r#"SELECT v.job_id, v.name, v.value::text AS "value!"
               FROM job_output_values v
               JOIN jobs j ON j.org_id = v.org_id AND j.id = v.job_id
               WHERE v.org_id = $1 AND j.run_id = $2
               ORDER BY v.job_id, v.name"#,
            self.org.0,
            run
        )
        .fetch_all(&mut *self.tx)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| (r.job_id, r.name, r.value))
            .collect())
    }

    /// Wakes runners waiting for work in this org, once the transaction
    /// commits (Postgres delivers `NOTIFY` at commit, and drops it on
    /// rollback). The channel is [`JOBS_CHANNEL`]; the payload is the org ID.
    pub async fn notify_queued(&mut self) -> Result<()> {
        sqlx::query!(
            "SELECT pg_notify($1, $2)",
            JOBS_CHANNEL,
            self.org.0.to_string()
        )
        .execute(&mut *self.tx)
        .await?;
        Ok(())
    }
}

/// The `LISTEN` channel on which a job being queued is announced, with its
/// org's ID as the payload.
pub const JOBS_CHANNEL: &str = "kiln_jobs";

/// The advisory lock that lets one server at a time sweep expired leases.
pub const LEASE_WATCHER_LOCK: i64 = 0x6b69_6c6e_6c65_6173; // "kilnleas"
