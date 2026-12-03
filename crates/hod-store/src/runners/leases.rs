//! Leases: queued jobs offered to runners, assigned, renewed, finished,
//! retried, released and expired. Changes to a job's status lock its run
//! first (see the parent module).

use std::time::Duration;

use hod_api::{JobResult, JobStatus, ReasonCode};
use uuid::Uuid;

use super::interval;
use super::job_tokens::JobRef;
use crate::{Ending, LockedRun, OrgId, Result, RunTx, Store, parse, parse_opt};

/// How many times a job may be assigned without starting in one run attempt
/// before it ends as an error: a runner that takes jobs and never starts
/// them mustn't loop forever.
pub const MAX_UNSTARTED: i64 = 10;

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

/// What happens to a job whose attempt ended without success, as its
/// pipeline's `retry:` and `allow_failure:` decide (pipeline-format.md,
/// section 13). The server decides; the store asks it when a job would end
/// ([`RunTx::release_job`], [`RunTx::expire_queued_job`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AfterFailure {
    /// `retry:` rule `n` runs it again.
    Retry(usize),
    /// It ends; `allowed` when `allow_failure:` allows the failure.
    End {
        /// Whether `allow_failure:` allows it.
        allowed: bool,
    },
}

impl AfterFailure {
    /// It ends, and the failure isn't allowed.
    pub const FAIL: AfterFailure = AfterFailure::End { allowed: false };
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
    /// Why it is being cancelled, while `canceling`: `timeout` when the
    /// lease watcher stopped it.
    pub cancel_code: Option<ReasonCode>,
    /// The cancel's reason, while `canceling`.
    pub cancel_reason: String,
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
    /// The attempt that ran past its limit: the server stops the job only
    /// while this is still its attempt.
    pub attempt: i32,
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
pub(super) fn human(d: Duration) -> String {
    let s = d.as_secs();
    if s >= 3600 && s.is_multiple_of(3600) {
        format!("{}h", s / 3600)
    } else if s >= 60 && s.is_multiple_of(60) {
        format!("{}m", s / 60)
    } else {
        format!("{s}s")
    }
}

/// The `LISTEN` channel on which a job being queued is announced, with its
/// org's ID as the payload.
pub const JOBS_CHANNEL: &str = "hod_jobs";

/// The advisory lock that lets one server at a time sweep expired leases.
pub const LEASE_WATCHER_LOCK: i64 = 0x686f_646c_6561_7365; // "hodlease"

/// A queued job a runner could take.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Candidate {
    /// The job.
    pub job: JobRef,
    /// It must run alone on its runner ([`NewJob::alone`](crate::NewJob)).
    pub alone: bool,
}

/// What a runner holds, for a dispatch to it ([`RunTx::runner_load`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunnerLoad {
    /// Jobs assigned to it, running on it or being cancelled there: a
    /// cancelled job's steps run on through the cancel grace.
    pub jobs: u64,
    /// One of them must run alone.
    pub alone: bool,
    /// It is `online`: a draining or gone runner gets no job.
    pub online: bool,
}

impl Store {
    /// Up to `limit` queued jobs whose `runs-on` labels and capabilities are
    /// covered by `labels` and `capabilities`, and whose run a runner of
    /// `trust` takes, oldest first. Nothing is locked: [`RunTx::assign_job`]
    /// claims one.
    pub async fn queued_candidates(
        &self,
        org: OrgId,
        labels: &[String],
        capabilities: &[String],
        trust: super::RunnerTrust,
        limit: i64,
    ) -> Result<Vec<Candidate>> {
        let rows = sqlx::query!(
            r#"SELECT id, run_id, alone FROM jobs
               WHERE org_id = $1 AND status = 'queued'
                 AND runs_on <@ $2 AND capabilities <@ $3 AND protected = $5
               ORDER BY queued_at, id
               LIMIT $4"#,
            org.0,
            labels,
            capabilities,
            limit,
            trust == super::RunnerTrust::Protected
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| Candidate {
                job: JobRef {
                    org,
                    job: r.id,
                    run: r.run_id,
                },
                alone: r.alone,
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

    /// Checks the lease (held by a runner that isn't gone), and extends it
    /// to `ttl` from now if less than `below` is left. The first renewal
    /// also starts the job. `cur` reads without locking, so the writes
    /// recheck: a lease released meanwhile
    /// ([`RunTx::release_job`]) is stale, and its closed attempt isn't
    /// stamped as started.
    pub(super) async fn renew(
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
                          j.status = 'assigned' OR l.expires_at < hod_now() + $6 AS extend
                   FROM jobs j JOIN job_leases l ON l.org_id = j.org_id AND l.job_id = j.id
                   -- A deregistered runner renews nothing: its jobs come
                   -- back when their leases run out.
                   JOIN runners r ON r.org_id = l.org_id AND r.id = l.runner_id
                                 AND r.status <> 'gone'
                   WHERE j.org_id = $1 AND j.id = $3 AND j.lease_seq = $4
                     AND l.lease_seq = $4 AND ($2::uuid IS NULL OR l.runner_id = $2)
                     AND j.status IN ('assigned', 'running', 'canceling')
               ), lease AS (
                   UPDATE job_leases l SET expires_at = hod_now() + $5
                   FROM cur WHERE cur.extend AND l.org_id = $1 AND l.job_id = cur.id
                     AND l.lease_seq = $4
                   RETURNING l.job_id
               ), started AS (
                   -- The runner has the job: assigned becomes running. A job
                   -- cancelled before this first renewal stays canceling,
                   -- but has started too.
                   UPDATE jobs j SET status = CASE j.status WHEN 'assigned' THEN 'running'
                                                            ELSE j.status END,
                       started_at = coalesce(j.started_at, hod_now()), version = j.version + 1
                   FROM cur WHERE j.org_id = $1 AND j.id = cur.id AND j.status = cur.status
                     AND j.lease_seq = $4
                     AND (j.status = 'assigned' OR (j.status = 'canceling' AND j.started_at IS NULL))
                   RETURNING j.id, old.status = 'assigned' AS moved
               ), a AS (
                   UPDATE job_attempts a SET started_at = coalesce(a.started_at, hod_now())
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
            r#"SELECT j.org_id, j.run_id, j.id, j.attempt,
                      least(CASE j.timeout_ms WHEN 0 THEN $1 ELSE j.timeout_ms END, $2)
                          AS "timeout_ms!"
               FROM job_leases l JOIN jobs j ON j.org_id = l.org_id AND j.id = l.job_id
               WHERE j.status = 'running' AND j.started_at IS NOT NULL
                 AND j.started_at + make_interval(secs =>
                       (least(CASE j.timeout_ms WHEN 0 THEN $1 ELSE j.timeout_ms END, $2)
                        + $3 + j.post_ms) / 1000.0) < hod_now()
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
                attempt: r.attempt,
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
               WHERE l.expires_at < hod_now()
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

    /// Up to `limit` jobs queued for longer than `older_than`, in every org.
    /// Nothing is locked: [`RunTx::expire_queued_job`] rechecks.
    pub async fn expired_queued(&self, older_than: Duration, limit: i64) -> Result<Vec<JobRef>> {
        let rows = sqlx::query!(
            r#"SELECT org_id, id, run_id FROM jobs
               WHERE status = 'queued' AND queued_at < hod_now() - $1::interval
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

    /// What `runner` holds now, and whether it may get more (it is
    /// `online`: not draining or gone, which can change during a long poll
    /// that started before), for a dispatch to it. Takes a lock on
    /// dispatches to `runner` until the transaction ends, so two dispatches
    /// can't both find it free and lease it a job that must run alone beside
    /// another. The lock is taken after the run's, and only here.
    pub async fn runner_load(&mut self, runner: Uuid) -> Result<RunnerLoad> {
        sqlx::query!(
            "SELECT pg_advisory_xact_lock(hashtextextended('hod-dispatch:' || $1::uuid::text, 0))",
            runner
        )
        .execute(&mut *self.tx)
        .await?;
        let row = sqlx::query!(
            r#"SELECT count(*) AS "jobs!", coalesce(bool_or(j.alone), false) AS "alone!"
               FROM job_leases l JOIN jobs j ON j.org_id = l.org_id AND j.id = l.job_id
               WHERE l.org_id = $1 AND l.runner_id = $2 AND j.lease_seq = l.lease_seq
                 AND j.status IN ('assigned', 'running', 'canceling')"#,
            self.org.0,
            runner
        )
        .fetch_one(&mut *self.tx)
        .await?;
        let online = sqlx::query_scalar!(
            "SELECT status = 'online' AS \"online!\" FROM runners WHERE org_id = $1 AND id = $2",
            self.org.0,
            runner
        )
        .fetch_optional(&mut *self.tx)
        .await?
        .unwrap_or(false);
        Ok(RunnerLoad {
            jobs: crate::from_db(row.jobs),
            alone: row.alone,
            online,
        })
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
               VALUES ($1, $2, $3, $4, hod_now() + $5)"#,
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
                   finished_at = hod_now(), version = version + 1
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
            r#"SELECT j.name, j.status, j.cancel_code, j.cancel_reason,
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
                cancel_code: parse_opt(r.cancel_code.as_deref())?,
                cancel_reason: r.cancel_reason,
            })
        })
        .transpose()
    }

    /// Ends the attempt of a leased job as `end` says and queues the job
    /// again: `retry:` rule `rule` matched. Fenced like
    /// [`RunTx::finish_leased_job`]; never for a job being cancelled, except
    /// one the lease watcher timed out (`cancel_code = timeout`), whose
    /// runner has stopped it. Returns `false` when the lease is stale. Lock
    /// its run first.
    pub async fn retry_leased_job(
        &mut self,
        job: Uuid,
        runner: Uuid,
        lease_seq: i64,
        end: &Ending,
        rule: usize,
    ) -> Result<bool> {
        let attempt = sqlx::query_scalar!(
            r#"UPDATE jobs SET status = 'queued', queued_at = hod_now(), started_at = NULL,
                   cancel_code = NULL, cancel_reason = '', version = version + 1
               WHERE org_id = $1 AND id = $2 AND lease_seq = $4
                 AND (status IN ('assigned', 'running')
                      OR (status = 'canceling' AND cancel_code = 'timeout'))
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
    pub(super) async fn close_attempt(
        &mut self,
        job: Uuid,
        attempt: i32,
        end: &Ending,
        retry_rule: Option<i16>,
    ) -> Result<()> {
        sqlx::query!(
            r#"UPDATE job_attempts a SET finished_at = hod_now(), result = $4, reason_code = $5,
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
    ///   error. Attempts that a `retry:` rule ran again don't count: they
    ///   ended, and the rule's own limit already applied to them.
    ///
    /// A job that would end is `decide`d with its ending and whether it may
    /// run again (it never started, or may be retried while running): a
    /// `retry:` rule queues it again, else it ends, allowed or not.
    ///
    /// Lock its run first.
    pub async fn release_job(
        &mut self,
        job: Uuid,
        lease_seq: i64,
        why: &str,
        decide: impl FnOnce(&Ending, bool) -> AfterFailure,
    ) -> Result<Released> {
        let row = sqlx::query!(
            r#"SELECT j.status, j.attempt, j.run_attempt, j.max_attempts, j.retry_running,
                      j.cancel_code, j.cancel_reason,
                      a.started_at AS "started_at?",
                      (SELECT count(*) FROM job_attempts s
                       WHERE s.org_id = j.org_id AND s.job_id = j.id
                         AND s.run_attempt = j.run_attempt AND s.started_at IS NOT NULL
                         AND s.retry_rule IS NULL)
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
        // A job that may still be running somewhere is never queued again,
        // nor one that runners keep taking without starting: the limit
        // stops a broken runner looping, and a rule would only extend it.
        let looping = !started && row.unstarted >= MAX_UNSTARTED;
        let may_retry = (!started || row.retry_running) && !looping;
        let after = job_end.as_ref().map(|end| decide(end, may_retry));
        let rule = match after {
            Some(AfterFailure::Retry(rule)) => Some(i16::try_from(rule).unwrap_or(i16::MAX)),
            _ => None,
        };
        self.end_lease(job).await?;
        self.close_attempt(job, row.attempt, &attempt_end, rule)
            .await?;
        match (job_end, after) {
            (Some(end), Some(AfterFailure::End { allowed })) => {
                sqlx::query!(
                    r#"UPDATE jobs SET status = 'ended', result = $3, reason_code = $4,
                           reason = $5, allowed_failure = $6, finished_at = hod_now(),
                           version = version + 1
                       WHERE org_id = $1 AND id = $2"#,
                    self.org.0,
                    job,
                    end.result.as_str(),
                    end.code.map(ReasonCode::as_str),
                    end.reason,
                    allowed
                )
                .execute(&mut *self.tx)
                .await?;
                Ok(Released::Ended(end))
            }
            _ => {
                sqlx::query!(
                    r#"UPDATE jobs SET status = 'queued', queued_at = hod_now(), started_at = NULL,
                           cancel_code = NULL, cancel_reason = '', version = version + 1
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
    /// (`no_runner`), if it is still queued: allowed if `allowed` says so
    /// for that ending. It is never retried: no runner would take it now
    /// either. Lock its run first.
    pub async fn expire_queued_job(
        &mut self,
        job: Uuid,
        older_than: Duration,
        allowed: impl FnOnce(&Ending) -> bool,
    ) -> Result<bool> {
        let end = Ending::new(
            ReasonCode::NoRunner,
            format!("no runner took the job within {}", human(older_than)),
        );
        let allowed = allowed(&end);
        let done = sqlx::query!(
            r#"UPDATE jobs SET status = 'ended', result = $3, reason_code = $4, reason = $5,
                   allowed_failure = $7, finished_at = hod_now(), version = version + 1
               WHERE org_id = $1 AND id = $2 AND status = 'queued'
                 AND queued_at < hod_now() - $6::interval"#,
            self.org.0,
            job,
            end.result.as_str(),
            end.code.map(ReasonCode::as_str),
            end.reason,
            interval(older_than),
            allowed
        )
        .execute(&mut *self.tx)
        .await?;
        Ok(done.rows_affected() == 1)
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
