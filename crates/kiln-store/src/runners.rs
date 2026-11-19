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
//! Secrets (registration tokens, runner credentials) arrive here already
//! hashed: the store never sees them in plain text.

use std::time::Duration;

use sqlx::postgres::types::PgInterval;
use sqlx::types::time::OffsetDateTime;
use uuid::Uuid;

use crate::{OrgId, Result, RunTx, Store};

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
}

/// A runner registering.
#[derive(Debug, Clone)]
pub struct NewRunner {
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
    /// SHA-256 of the credential it will use.
    pub credential_hash: Vec<u8>,
    /// How long the credential is valid.
    pub credential_ttl: Duration,
}

/// A queued job a runner could take.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Candidate {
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
}

/// One of a runner's leased jobs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeasedJob {
    /// Job ID.
    pub job: Uuid,
    /// Its run.
    pub run: Uuid,
    /// `assigned` or `running`.
    pub status: String,
    /// The current lease.
    pub lease_seq: i64,
}

/// A lease renewed by `Sync`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Renewed {
    /// Job ID.
    pub job: Uuid,
    /// Whether its run was cancelled, so the runner should stop it.
    pub cancelled: bool,
}

/// A job whose lease expired, found by the lease watcher.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Expired {
    /// The job's org.
    pub org: OrgId,
    /// Job ID.
    pub job: Uuid,
    /// Its run.
    pub run: Uuid,
    /// The lease that expired.
    pub lease_seq: i64,
}

/// What happens to a job that lost its runner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Released {
    /// Back in the queue for another attempt.
    Requeued,
    /// Ended as `lost`: no attempts left, or a running job that mustn't be
    /// retried.
    Lost,
    /// Nothing to do: the lease had already changed.
    Stale,
}

/// An output archive of a finished job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Output {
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
    /// Its final status.
    pub status: String,
    /// Its output archives.
    pub outputs: Vec<Output>,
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

/// A job's state as `CompleteJob` and `PushJobEvents` check it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobLease {
    /// Its run.
    pub run: Uuid,
    /// Its status.
    pub status: String,
    /// The runner it is leased to, if any.
    pub runner: Option<Uuid>,
    /// The current lease.
    pub lease_seq: i64,
    /// Attempt number.
    pub attempt: i32,
}

fn interval(d: Duration) -> PgInterval {
    PgInterval {
        months: 0,
        days: 0,
        microseconds: i64::try_from(d.as_micros()).unwrap_or(i64::MAX),
    }
}

impl Store {
    /// Makes `token_hash` the registration token of `pool` in `org`,
    /// replacing the pool's other reusable tokens: the server's configured
    /// token (`KILN_RUNNER_TOKEN`) is the only one until tokens can be
    /// created through the API.
    pub async fn set_registration_token(
        &self,
        org: OrgId,
        pool: &str,
        token_hash: &[u8],
    ) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        sqlx::query!(
            r#"DELETE FROM registration_tokens
               WHERE org_id = $1 AND pool = $2 AND NOT one_time AND token_hash <> $3"#,
            org.0,
            pool,
            token_hash
        )
        .execute(&mut *tx)
        .await?;
        sqlx::query!(
            r#"INSERT INTO registration_tokens (org_id, id, pool, token_hash, one_time)
               VALUES ($1, $2, $3, $4, false)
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
        sqlx::query!(
            r#"INSERT INTO runners (org_id, id, pool, name, labels, capabilities, os, arch,
                                    version, slots, ephemeral, status, credential_hash,
                                    credential_expires_at)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, false, 'online', $11,
                       now() + $12)"#,
            token.org_id,
            id,
            token.pool,
            runner.name,
            &runner.labels,
            &runner.capabilities,
            runner.os,
            runner.arch,
            runner.version,
            runner.slots,
            runner.credential_hash,
            interval(runner.credential_ttl)
        )
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(Some((OrgId(token.org_id), id)))
    }

    /// The online runner whose credential hashes to `hash`, if the
    /// credential is valid. Marks the runner as seen now.
    pub async fn runner_by_credential(&self, hash: &[u8]) -> Result<Option<(OrgId, Runner)>> {
        let row = sqlx::query!(
            r#"UPDATE runners SET last_seen_at = now()
               WHERE credential_hash = $1 AND credential_expires_at > now()
                 AND status = 'online'
               RETURNING org_id, id, pool, name, labels, capabilities"#,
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
                },
            )
        }))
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
    ) -> Result<Vec<Candidate>> {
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
            .map(|r| Candidate {
                job: r.id,
                run: r.run_id,
            })
            .collect())
    }

    /// The jobs leased to `runner`.
    pub async fn leased_jobs(&self, org: OrgId, runner: Uuid) -> Result<Vec<LeasedJob>> {
        let rows = sqlx::query!(
            r#"SELECT id, run_id, status, lease_seq FROM jobs
               WHERE org_id = $1 AND runner_id = $2 AND status IN ('assigned', 'running')"#,
            org.0,
            runner
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| LeasedJob {
                job: r.id,
                run: r.run_id,
                status: r.status,
                lease_seq: r.lease_seq,
            })
            .collect())
    }

    /// Renews the lease of `job` for `ttl` if `runner` still holds lease
    /// `lease_seq`, moving it from `assigned` to `running` (the runner has
    /// it). `None` when the lease is stale.
    pub async fn renew_lease(
        &self,
        org: OrgId,
        runner: Uuid,
        job: Uuid,
        lease_seq: i64,
        ttl: Duration,
    ) -> Result<Option<Renewed>> {
        let row = sqlx::query!(
            r#"UPDATE jobs j SET lease_expires_at = now() + $5,
                   status = 'running',
                   started_at = coalesce(j.started_at, now()),
                   version = j.version + (CASE WHEN j.status = 'assigned' THEN 1 ELSE 0 END)
               FROM runs r
               WHERE j.org_id = $1 AND j.id = $3 AND j.runner_id = $2 AND j.lease_seq = $4
                 AND j.status IN ('assigned', 'running')
                 AND r.org_id = j.org_id AND r.id = j.run_id
               RETURNING j.id, r.cancelled_at IS NOT NULL AS "cancelled!""#,
            org.0,
            runner,
            job,
            lease_seq,
            interval(ttl)
        )
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|r| Renewed {
            job: r.id,
            cancelled: r.cancelled,
        }))
    }

    /// A job's lease state, if it exists in `org`.
    pub async fn job_lease(&self, org: OrgId, job: Uuid) -> Result<Option<JobLease>> {
        let row = sqlx::query!(
            r#"SELECT run_id, status, runner_id, lease_seq, attempt FROM jobs
               WHERE org_id = $1 AND id = $2"#,
            org.0,
            job
        )
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|r| JobLease {
            run: r.run_id,
            status: r.status,
            runner: r.runner_id,
            lease_seq: r.lease_seq,
            attempt: r.attempt,
        }))
    }

    /// Whether a run was cancelled.
    pub async fn run_cancelled(&self, org: OrgId, run: Uuid) -> Result<bool> {
        Ok(sqlx::query_scalar!(
            r#"SELECT cancelled_at IS NOT NULL AS "c!" FROM runs WHERE org_id = $1 AND id = $2"#,
            org.0,
            run
        )
        .fetch_optional(&self.pool)
        .await?
        .unwrap_or(false))
    }

    /// Up to `limit` jobs whose leases have expired, in every org. Nothing is
    /// locked: [`RunTx::release_job`] rechecks the lease.
    pub async fn expired_leases(&self, limit: i64) -> Result<Vec<Expired>> {
        let rows = sqlx::query!(
            r#"SELECT org_id, id, run_id, lease_seq FROM jobs
               WHERE status IN ('assigned', 'running') AND lease_expires_at < now()
               ORDER BY lease_expires_at
               LIMIT $1"#,
            limit
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| Expired {
                org: OrgId(r.org_id),
                job: r.id,
                run: r.run_id,
                lease_seq: r.lease_seq,
            })
            .collect())
    }

    /// What a job's assignment carries: its run's snapshot, where to get the
    /// source, and the jobs it needs with their outputs.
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
            r#"SELECT j.name, j.status, o.blob_key AS "blob_key?", o.size AS "size?",
                      o.sha256 AS "sha256?"
               FROM jobs j
               LEFT JOIN job_outputs o ON o.org_id = j.org_id AND o.job_id = j.id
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
                    status: n.status.clone(),
                    outputs: Vec::new(),
                });
            }
            if let (Some(blob_key), Some(size), Some(sha256)) = (n.blob_key, n.size, n.sha256)
                && let Some(last) = needs.last_mut()
            {
                last.outputs.push(Output {
                    blob_key,
                    size,
                    sha256,
                });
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

    /// Records that step `idx` of `job`'s attempt started, at `log_offset`
    /// in the job's log. A retried report changes nothing.
    #[allow(clippy::too_many_arguments)]
    pub async fn step_started(
        &self,
        org: OrgId,
        job: Uuid,
        attempt: i32,
        idx: i32,
        name: &str,
        started_at: OffsetDateTime,
        log_offset: i64,
    ) -> Result<()> {
        sqlx::query!(
            r#"INSERT INTO steps (org_id, job_id, attempt, idx, name, started_at, log_offset)
               VALUES ($1, $2, $3, $4, $5, $6, $7)
               ON CONFLICT (org_id, job_id, attempt, idx) DO NOTHING"#,
            org.0,
            job,
            attempt,
            idx,
            name,
            started_at,
            log_offset
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Records how step `idx` of `job`'s attempt ended. A step that ended
    /// without starting (skipped) gets its row here.
    #[allow(clippy::too_many_arguments)]
    pub async fn step_finished(
        &self,
        org: OrgId,
        job: Uuid,
        attempt: i32,
        idx: i32,
        name: &str,
        outcome: &str,
        exit_code: Option<i32>,
        reason: &str,
        duration_ms: i64,
    ) -> Result<()> {
        sqlx::query!(
            r#"INSERT INTO steps (org_id, job_id, attempt, idx, name, outcome, exit_code, reason,
                                  duration_ms)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
               ON CONFLICT (org_id, job_id, attempt, idx) DO UPDATE
                 SET outcome = EXCLUDED.outcome, exit_code = EXCLUDED.exit_code,
                     reason = EXCLUDED.reason, duration_ms = EXCLUDED.duration_ms"#,
            org.0,
            job,
            attempt,
            idx,
            name,
            outcome,
            exit_code,
            reason,
            duration_ms
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}

impl RunTx {
    /// Locks a run like [`RunTx::lock_run`], but returns `false` at once if
    /// another transaction holds it, so dispatch can try another job.
    pub async fn try_lock_run(&mut self, run: Uuid) -> Result<bool> {
        Ok(sqlx::query_scalar!(
            "SELECT id FROM runs WHERE org_id = $1 AND id = $2 FOR UPDATE SKIP LOCKED",
            self.org.0,
            run
        )
        .fetch_optional(&mut *self.tx)
        .await?
        .is_some())
    }

    /// Leases `job` to `runner` for `ttl` if it is still queued: `assigned`,
    /// with the next lease and attempt. Lock its run first.
    pub async fn assign_job(
        &mut self,
        job: Uuid,
        runner: Uuid,
        ttl: Duration,
    ) -> Result<Option<Lease>> {
        let row = sqlx::query!(
            r#"UPDATE jobs SET status = 'assigned', runner_id = $3, lease_seq = lease_seq + 1,
                   lease_expires_at = now() + $4, attempt = attempt + 1, version = version + 1
               WHERE org_id = $1 AND id = $2 AND status = 'queued'
               RETURNING lease_seq, attempt"#,
            self.org.0,
            job,
            runner,
            interval(ttl)
        )
        .fetch_optional(&mut *self.tx)
        .await?;
        Ok(row.map(|r| Lease {
            seq: r.lease_seq,
            attempt: r.attempt,
        }))
    }

    /// Ends a leased job with a final `status`, if `runner` still holds lease
    /// `lease_seq` (the fencing in runner-protocol.md, section 5). Returns
    /// `false` when the lease is stale. Lock its run first.
    pub async fn finish_leased_job(
        &mut self,
        job: Uuid,
        runner: Uuid,
        lease_seq: i64,
        status: &str,
        reason: &str,
    ) -> Result<bool> {
        let done = sqlx::query!(
            r#"UPDATE jobs SET status = $5, reason = $6, finished_at = now(),
                   lease_expires_at = NULL, version = version + 1
               WHERE org_id = $1 AND id = $2 AND runner_id = $3 AND lease_seq = $4
                 AND status IN ('assigned', 'running')"#,
            self.org.0,
            job,
            runner,
            lease_seq,
            status,
            reason
        )
        .execute(&mut *self.tx)
        .await?;
        Ok(done.rows_affected() == 1)
    }

    /// Takes a job away from its runner if it still holds lease `lease_seq`:
    /// back to `queued` for another attempt, or `lost` when it has no
    /// attempts left or was running and mustn't be retried (deploy and
    /// concurrency-group jobs, runner-protocol.md section 5). Lock its run
    /// first.
    pub async fn release_job(&mut self, job: Uuid, lease_seq: i64, why: &str) -> Result<Released> {
        let row = sqlx::query!(
            r#"UPDATE jobs SET
                   status = CASE
                       WHEN attempt < max_attempts AND (status = 'assigned' OR retry_running)
                       THEN 'queued' ELSE 'lost' END,
                   reason = CASE
                       WHEN attempt < max_attempts AND (status = 'assigned' OR retry_running)
                       THEN '' ELSE $4 END,
                   queued_at = CASE
                       WHEN attempt < max_attempts AND (status = 'assigned' OR retry_running)
                       THEN now() ELSE queued_at END,
                   finished_at = CASE
                       WHEN attempt < max_attempts AND (status = 'assigned' OR retry_running)
                       THEN NULL ELSE now() END,
                   lease_expires_at = NULL, version = version + 1
               WHERE org_id = $1 AND id = $2 AND lease_seq = $3
                 AND status IN ('assigned', 'running')
               RETURNING status"#,
            self.org.0,
            job,
            lease_seq,
            why
        )
        .fetch_optional(&mut *self.tx)
        .await?;
        Ok(match row.map(|r| r.status).as_deref() {
            Some("queued") => Released::Requeued,
            Some(_) => Released::Lost,
            None => Released::Stale,
        })
    }

    /// Records a finished job's output archives.
    pub async fn put_outputs(&mut self, job: Uuid, outputs: &[Output]) -> Result<()> {
        for o in outputs {
            sqlx::query!(
                r#"INSERT INTO job_outputs (org_id, job_id, blob_key, size, sha256)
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
const LEASE_WATCHER_LOCK: i64 = 0x6b69_6c6e_6c65_6173; // "kilnleas"

/// Announcements of queued jobs, from `LISTEN` on [`JOBS_CHANNEL`].
pub struct JobListener(sqlx::postgres::PgListener);

impl JobListener {
    /// The org of the next announcement. Reconnects by itself when the
    /// connection drops; announcements made meanwhile are lost, so a caller
    /// should treat an error as "anything may have been queued".
    pub async fn recv(&mut self) -> Result<Option<Uuid>> {
        let n = self.0.recv().await?;
        Ok(n.payload().parse().ok())
    }
}

/// Holds the lease watcher's lock until dropped or [`SweepLock::release`]d.
pub struct SweepLock(sqlx::Transaction<'static, sqlx::Postgres>);

impl SweepLock {
    /// Releases the lock.
    pub async fn release(self) -> Result<()> {
        self.0.commit().await?;
        Ok(())
    }
}

impl Store {
    /// Listens for queued jobs in every org.
    pub async fn job_listener(&self) -> Result<JobListener> {
        let mut l = sqlx::postgres::PgListener::connect_with(&self.pool).await?;
        l.listen(JOBS_CHANNEL).await?;
        Ok(JobListener(l))
    }

    /// The lease watcher's lock, or `None` if another server holds it. It
    /// is held by an open transaction, so it ends with that connection even
    /// if this server dies.
    pub async fn try_sweep_lock(&self) -> Result<Option<SweepLock>> {
        let mut tx = self.pool.begin().await?;
        let got = sqlx::query_scalar!(
            r#"SELECT pg_try_advisory_xact_lock($1) AS "got!""#,
            LEASE_WATCHER_LOCK
        )
        .fetch_one(&mut *tx)
        .await?;
        Ok(got.then_some(SweepLock(tx)))
    }
}
