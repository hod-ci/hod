//! Runners, leases and what runners report (runner-protocol.md,
//! server-state.md). The scheduler in hod-server decides; this module only
//! reads and writes rows.
//!
//! **Lock order.** Every transaction that changes a job's status locks its
//! run first ([`RunTx::lock_run`](crate::RunTx::lock_run) or
//! [`RunTx::try_lock_run`](crate::RunTx::try_lock_run)), then the job:
//! `advance` does the same, so two transactions never wait on each other in
//! a cycle. Renewing a lease and recording steps touch only the job's own
//! rows and take no run lock.
//!
//! Secrets (registration tokens, access tokens) arrive here already
//! hashed: the store never sees them in plain text.

mod assignment;
mod files;
mod job_tokens;
mod leases;

use std::time::Duration;

use sqlx::postgres::types::PgInterval;
use sqlx::types::time::OffsetDateTime;
use uuid::Uuid;

pub use hod_api::RunnerTrust;

use crate::{OrgId, Result, Store, parse};

pub use assignment::{AssignmentData, Attempt, JobFile, Need};
pub use files::Reservation;
pub use job_tokens::{JobRef, JobToken};
pub use leases::{
    AfterFailure, Candidate, JOBS_CHANNEL, JobLease, LEASE_WATCHER_LOCK, Lease, LeasedJob,
    MAX_UNSTARTED, OverdueJob, Released, Renewed, RetryFacts, RunnerLoad,
};

/// A runner, as its credential identifies it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Runner {
    /// Runner ID.
    pub id: Uuid,
    /// Its pool.
    pub pool: String,
    /// Which runs it takes, from its registration token.
    pub trust: RunnerTrust,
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
    /// Which runs its runners take.
    pub trust: RunnerTrust,
    /// It registers one runner only.
    pub one_time: bool,
    /// When it stops working; `None` if never.
    pub expires_at: Option<OffsetDateTime>,
    /// When a runner last registered with it.
    pub used_at: Option<OffsetDateTime>,
    /// When it was created.
    pub created_at: OffsetDateTime,
    /// It is one of the server's configured tokens (`HOD_RUNNER_TOKEN`,
    /// `HOD_RUNNER_TOKEN_UNPROTECTED`), which the API can't delete.
    pub configured: bool,
}

/// The columns a [`RegistrationToken`] is read from.
struct RegistrationTokenRow {
    id: Uuid,
    pool: String,
    trust: String,
    one_time: bool,
    expires_at: Option<OffsetDateTime>,
    used_at: Option<OffsetDateTime>,
    created_at: OffsetDateTime,
    source: String,
}

impl TryFrom<RegistrationTokenRow> for RegistrationToken {
    type Error = crate::Error;

    fn try_from(r: RegistrationTokenRow) -> Result<RegistrationToken> {
        Ok(RegistrationToken {
            id: r.id,
            pool: r.pool,
            trust: parse(&r.trust)?,
            one_time: r.one_time,
            expires_at: r.expires_at,
            used_at: r.used_at,
            created_at: r.created_at,
            configured: r.source == "config",
        })
    }
}

/// A registration token from the server's configuration.
#[derive(Debug, Clone, Copy)]
pub struct ConfiguredToken<'a> {
    /// The pool its runners join.
    pub pool: &'a str,
    /// Which runs its runners take.
    pub trust: RunnerTrust,
    /// SHA-256 of the token.
    pub token_hash: &'a [u8],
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
    /// Hod version.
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
    /// Which runs it takes.
    pub trust: RunnerTrust,
    /// What it said it is, last time it got an access token.
    pub info: RunnerInfo,
    /// It takes one job only.
    pub ephemeral: bool,
    /// `online`, `draining`, `offline` (not seen lately; listed only) or
    /// `gone`.
    pub status: String,
    /// When it registered.
    pub created_at: OffsetDateTime,
    /// When it last called the server.
    pub last_seen_at: OffsetDateTime,
    /// How many jobs it holds a lease on.
    pub busy: i64,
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

/// A runner's key, to verify its assertions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunnerKey {
    /// The runner's org.
    pub org: OrgId,
    /// Its Ed25519 public key, 32 bytes.
    pub public_key: Vec<u8>,
}

pub(crate) fn interval(d: Duration) -> PgInterval {
    PgInterval {
        months: 0,
        days: 0,
        microseconds: i64::try_from(d.as_micros()).unwrap_or(i64::MAX),
    }
}

impl Store {
    /// Makes `tokens` the configured registration tokens
    /// (`HOD_RUNNER_TOKEN`, `HOD_RUNNER_TOKEN_UNPROTECTED`) of `org`. The
    /// configuration is the source of truth: every other configured token
    /// is deleted, in any org, so unsetting a variable revokes its token
    /// and a new `HOD_ORG` moves them. Tokens created through the API are
    /// kept.
    pub async fn set_registration_tokens(
        &self,
        org: OrgId,
        tokens: &[ConfiguredToken<'_>],
    ) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        let hashes: Vec<Vec<u8>> = tokens.iter().map(|t| t.token_hash.to_vec()).collect();
        let pools: Vec<String> = tokens.iter().map(|t| t.pool.to_string()).collect();
        let trusts: Vec<String> = tokens
            .iter()
            .map(|t| t.trust.as_str().to_string())
            .collect();
        // A configured row is kept only if it is still configured as it is.
        sqlx::query!(
            r#"DELETE FROM registration_tokens r
               WHERE source = 'config'
                 AND NOT (org_id = $1 AND EXISTS (
                     SELECT 1 FROM unnest($2::bytea[], $3::text[], $4::text[]) AS c(hash, pool, trust)
                     WHERE c.hash = r.token_hash AND c.pool = r.pool AND c.trust = r.trust))"#,
            org.0,
            &hashes,
            &pools,
            &trusts
        )
        .execute(&mut *tx)
        .await?;
        for t in tokens {
            // Only this org's configured row, as configured, or an API token
            // with the same hash can be left. The API token must say the
            // same: its trust decides which jobs its runners get.
            sqlx::query!(
                r#"INSERT INTO registration_tokens
                       (org_id, id, pool, trust, token_hash, one_time, source)
                   VALUES ($1, $2, $3, $4, $5, false, 'config')
                   ON CONFLICT (token_hash) DO NOTHING"#,
                org.0,
                Uuid::now_v7(),
                t.pool,
                t.trust.as_str(),
                t.token_hash
            )
            .execute(&mut *tx)
            .await?;
            let stored = sqlx::query!(
                r#"SELECT org_id, pool, trust FROM registration_tokens WHERE token_hash = $1"#,
                t.token_hash
            )
            .fetch_one(&mut *tx)
            .await?;
            if (stored.org_id, stored.pool.as_str(), stored.trust.as_str())
                != (org.0, t.pool, t.trust.as_str())
            {
                return Err(crate::Error::TokenConflict(format!(
                    "a configured runner token is also a registration token made through the API, of pool {:?} and trust {}: use another secret, or delete that token",
                    stored.pool, stored.trust
                )));
            }
        }
        tx.commit().await?;
        Ok(())
    }

    /// Creates a registration token for `pool` in `org`, for runners of
    /// `trust`, valid for `expires_in` if given.
    pub async fn create_registration_token(
        &self,
        org: OrgId,
        pool: &str,
        trust: RunnerTrust,
        token_hash: &[u8],
        one_time: bool,
        expires_in: Option<Duration>,
    ) -> Result<RegistrationToken> {
        let r = sqlx::query_as!(
            RegistrationTokenRow,
            r#"INSERT INTO registration_tokens
                   (org_id, id, pool, trust, token_hash, one_time, expires_at, source)
               VALUES ($1, $2, $3, $4, $5, $6, hod_now() + $7, 'api')
               RETURNING id, pool, trust, one_time, expires_at, used_at, created_at, source"#,
            org.0,
            Uuid::now_v7(),
            pool,
            trust.as_str(),
            token_hash,
            one_time,
            expires_in.map(interval) as Option<PgInterval>
        )
        .fetch_one(&self.pool)
        .await?;
        r.try_into()
    }

    /// The registration tokens of `org`, newest first. Used one-time tokens
    /// and expired tokens are listed too, until they are deleted.
    pub async fn list_registration_tokens(&self, org: OrgId) -> Result<Vec<RegistrationToken>> {
        let rows = sqlx::query_as!(
            RegistrationTokenRow,
            r#"SELECT id, pool, trust, one_time, expires_at, used_at, created_at, source
               FROM registration_tokens WHERE org_id = $1
               ORDER BY created_at DESC, id DESC"#,
            org.0
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter().map(RegistrationToken::try_from).collect()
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
            r#"UPDATE registration_tokens SET used_at = hod_now()
               WHERE token_hash = $1
                 AND (expires_at IS NULL OR expires_at > hod_now())
                 AND (NOT one_time OR used_at IS NULL)
               RETURNING org_id, pool, trust"#,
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
            r#"INSERT INTO runners (org_id, id, pool, trust, name, labels, capabilities, os,
                                    arch, version, slots, ephemeral, status, public_key)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, 'online', $13)"#,
            token.org_id,
            id,
            token.pool,
            token.trust,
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
               VALUES ($1, $2, $3, hod_now() + $4)"#,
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

    /// The key of runner `id`, if it is online or draining, however long ago
    /// it was seen: an offline runner keeps its key.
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
                                  version = $8, slots = $9, last_seen_at = hod_now()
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
               VALUES ($1, $2, $3, hod_now() + $4)"#,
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
    /// that went in the last day. A runner not seen for `offline` is listed
    /// as `offline`, after the online and draining ones.
    pub async fn list_runners(&self, org: OrgId, offline: Duration) -> Result<Vec<RunnerRow>> {
        let rows = sqlx::query!(
            r#"WITH r AS (
                   SELECT *, CASE WHEN status <> 'gone' AND last_seen_at < hod_now() - $2::interval
                                  THEN 'offline' ELSE status END AS shown
                   FROM runners
                   WHERE org_id = $1
                     AND (status <> 'gone' OR last_seen_at > hod_now() - interval '1 day')
               )
               SELECT id, pool, trust, name, labels, capabilities, os, arch, version, slots,
                      ephemeral, shown AS "status!", created_at, last_seen_at,
                      (SELECT count(*) FROM job_leases l
                       WHERE l.org_id = r.org_id AND l.runner_id = r.id) AS "busy!"
               FROM r
               ORDER BY shown = 'gone', shown = 'offline', name, id"#,
            org.0,
            interval(offline)
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|r| {
                Ok(RunnerRow {
                    id: r.id,
                    pool: r.pool,
                    trust: parse(&r.trust)?,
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
                    busy: r.busy,
                })
            })
            .collect()
    }

    /// Deregisters runner `id` of `org`: it is `gone`, its access tokens
    /// stop working, and its key is refused. Its running jobs' leases stop
    /// renewing and their job tokens stop working at once, so a suspect
    /// runner loses their secrets, identities and pushes; the jobs come
    /// back when their leases expire, by when an honest runner has stopped
    /// them. Returns whether it was registered.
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
        sqlx::query!("DELETE FROM runner_access_tokens WHERE expires_at < hod_now()")
            .execute(&self.pool)
            .await?;
        sqlx::query!("DELETE FROM runner_assertions WHERE expires_at < hod_now()")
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
                   SELECT r.org_id, r.id, r.pool, r.trust, r.name, r.labels, r.capabilities,
                          r.status = 'draining' AS draining, r.ephemeral,
                          r.last_seen_at < hod_now() - interval '30 seconds' AS stale
                   FROM runner_access_tokens t
                   JOIN runners r ON r.org_id = t.org_id AND r.id = t.runner_id
                   WHERE t.token_hash = $1 AND t.expires_at > hod_now()
                     AND r.status IN ('online', 'draining')
               ), seen AS (
                   UPDATE runners u SET last_seen_at = hod_now()
                   FROM r WHERE r.stale AND u.org_id = r.org_id AND u.id = r.id
               )
               SELECT org_id AS "org_id!", id AS "id!", pool AS "pool!", trust AS "trust!",
                      name AS "name!",
                      labels AS "labels!", capabilities AS "capabilities!",
                      draining AS "draining!", ephemeral AS "ephemeral!"
               FROM r"#,
            hash
        )
        .fetch_optional(&self.pool)
        .await?;
        row.map(|r| {
            Ok((
                OrgId(r.org_id),
                Runner {
                    id: r.id,
                    pool: r.pool,
                    trust: parse(&r.trust)?,
                    name: r.name,
                    labels: r.labels,
                    capabilities: r.capabilities,
                    draining: r.draining,
                    ephemeral: r.ephemeral,
                },
            ))
        })
        .transpose()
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

    /// Marks ephemeral runners not seen for `ephemeral` and other runners
    /// not seen for `persistent` as `gone`, refusing their keys; returns
    /// how many. Their jobs are taken from them when their leases expire.
    pub async fn mark_gone_runners(
        &self,
        ephemeral: Duration,
        persistent: Duration,
    ) -> Result<u64> {
        Ok(sqlx::query!(
            r#"UPDATE runners SET status = 'gone'
               WHERE status <> 'gone'
                 AND last_seen_at < hod_now() - CASE WHEN ephemeral THEN $1::interval
                                                     ELSE $2::interval END"#,
            interval(ephemeral),
            interval(persistent)
        )
        .execute(&self.pool)
        .await?
        .rows_affected())
    }

    /// Whether an online runner of `trust` in `org`, seen within
    /// `offline`, offers `labels` and `capabilities`, so a queued job that
    /// needs them can be taken.
    pub async fn online_runner_covers(
        &self,
        org: OrgId,
        labels: &[String],
        capabilities: &[String],
        trust: RunnerTrust,
        offline: Duration,
    ) -> Result<bool> {
        Ok(sqlx::query_scalar!(
            r#"SELECT EXISTS (
                   SELECT 1 FROM runners
                   WHERE org_id = $1 AND status = 'online' AND trust = $4
                     AND last_seen_at >= hod_now() - $5::interval
                     AND labels @> $2 AND capabilities @> $3) AS "e!""#,
            org.0,
            labels,
            capabilities,
            trust.as_str(),
            interval(offline)
        )
        .fetch_one(&self.pool)
        .await?)
    }
}
