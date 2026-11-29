//! Forges (docs/design/forges.md): webhook deliveries waiting to be
//! processed, and the commit statuses waiting to be posted.

use std::time::Duration;

use sqlx::types::time::OffsetDateTime;
use uuid::Uuid;

pub use kiln_api::{DeliveryStatus, StatusState};

use crate::runs::RunTx;
use crate::{Error, OrgId, Result, Store, parse};

/// The `LISTEN` channel on which a pending webhook delivery is announced,
/// with its org's ID as the payload.
pub const WEBHOOKS_CHANNEL: &str = "kiln_webhooks";

/// The `LISTEN` channel on which a changed commit status is announced, with
/// its org's ID as the payload.
pub const STATUSES_CHANNEL: &str = "kiln_statuses";

/// The key space of the advisory locks, one per org ([`Store::try_named_lock`]
/// with the org's ID), that let one server at a time process an org's
/// deliveries, in the order they arrived: concurrency groups admit runs in
/// the order they were created. Different orgs' go in parallel.
pub const DELIVERY_LOCKS: i32 = 0x6b77_686b; // "kwhk"

/// A delivery to store.
#[derive(Debug, Clone)]
pub struct NewDelivery {
    /// The forge kind, such as `forgejo`.
    pub forge: String,
    /// The forge's delivery ID.
    pub delivery_id: String,
    /// The event name.
    pub event: String,
    /// The ref it is about, if known.
    pub git_ref: String,
    /// The commit it is about, if known.
    pub sha: String,
    /// The raw body.
    pub body: Vec<u8>,
    /// `Pending` to process it, or `Ignored`.
    pub status: DeliveryStatus,
    /// Why it was ignored.
    pub reason: String,
}

/// A stored delivery, without its body.
#[derive(Debug, Clone, PartialEq)]
pub struct Delivery {
    /// Kiln's ID for it.
    pub id: Uuid,
    /// The forge kind.
    pub forge: String,
    /// The forge's delivery ID.
    pub delivery_id: String,
    /// The event name.
    pub event: String,
    /// The ref it is about, if known.
    pub git_ref: String,
    /// The commit it is about, if known.
    pub sha: String,
    /// Where it is.
    pub status: DeliveryStatus,
    /// Why it was ignored or failed, or why the last attempt failed.
    pub reason: String,
    /// The run it started: project and number.
    pub run: Option<(String, i64)>,
    /// Processing attempts so far.
    pub attempts: i32,
    /// When it arrived.
    pub received_at: OffsetDateTime,
    /// When it was done, ignored or failed.
    pub finished_at: Option<OffsetDateTime>,
}

/// A delivery taken for processing.
#[derive(Debug, Clone)]
pub struct ClaimedDelivery {
    /// Its org.
    pub org: OrgId,
    /// Kiln's ID for it.
    pub id: Uuid,
    /// The forge kind.
    pub forge: String,
    /// The event name.
    pub event: String,
    /// The raw body.
    pub body: Vec<u8>,
    /// Attempts, this one included.
    pub attempts: i32,
}

/// A commit status Kiln wants the forge to show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewStatus {
    /// Such as `kiln/test`.
    pub context: String,
    /// The forge kind.
    pub forge: String,
    /// `owner/name` on the forge.
    pub forge_repo: String,
    /// The commit.
    pub sha: String,
    /// The state.
    pub state: StatusState,
    /// A short explanation.
    pub description: String,
    /// Where to see more.
    pub target_url: String,
    /// The job a run's status is about; empty for a delivery's.
    pub job: String,
    /// The job's run attempt, from 1. A new attempt gets a new report on
    /// forges that keep one per attempt (GitHub's check runs).
    pub attempt: i32,
    /// When the job started, if it has.
    pub started_at: Option<OffsetDateTime>,
    /// When the job ended, if it has.
    pub completed_at: Option<OffsetDateTime>,
}

/// A commit status as stored.
#[derive(Debug, Clone, PartialEq)]
pub struct StoredStatus {
    /// Its org.
    pub org: OrgId,
    /// Its org's name, for links.
    pub org_name: String,
    /// Kiln's ID for it.
    pub id: Uuid,
    /// The run it is about, if any.
    pub run: Option<Uuid>,
    /// What Kiln wants shown.
    pub status: NewStatus,
    /// Changes so far; the newest is the one to post.
    pub version: i64,
    /// The newest version posted, or given up on.
    pub sent_version: i64,
    /// Failed posts of the current version.
    pub attempts: i32,
    /// Why the last post failed.
    pub last_error: String,
    /// When it last changed.
    pub updated_at: OffsetDateTime,
    /// The forge's ID for what was last posted, such as a check run's;
    /// empty if none.
    pub external_id: String,
    /// The attempt `external_id` was posted for.
    pub external_attempt: i32,
    /// Until when it is claimed (by [`Store::next_statuses`]): what
    /// [`Store::status_sent`] and [`Store::status_failed`] check, so a
    /// claim that ran out changes nothing. The epoch for a row
    /// [`Store::run_statuses`] lists unclaimed.
    pub claimed_until: OffsetDateTime,
}

fn secs(d: Duration) -> f64 {
    d.as_secs_f64()
}

impl Store {
    /// Stores a delivery, unless one with the same forge and delivery ID is
    /// already stored. Returns the stored one and whether it is new, or a
    /// failed one that will be processed again. A new pending one is
    /// announced on [`WEBHOOKS_CHANNEL`].
    pub async fn insert_delivery(&self, org: OrgId, d: NewDelivery) -> Result<(Delivery, bool)> {
        let mut tx = self.pool.begin().await?;
        let id = Uuid::now_v7();
        let (finished, status) = (d.status != DeliveryStatus::Pending, d.status.as_str());
        let inserted = sqlx::query!(
            r#"INSERT INTO webhook_deliveries (org_id, id, forge, delivery_id, event, ref, sha,
                                               body, status, reason, finished_at)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10,
                       CASE WHEN $11 THEN kiln_now() END)
               ON CONFLICT (org_id, forge, delivery_id) DO NOTHING"#,
            org.0,
            id,
            d.forge,
            d.delivery_id,
            d.event,
            d.git_ref,
            d.sha,
            d.body,
            status,
            d.reason,
            finished
        )
        .execute(&mut *tx)
        .await?
        .rows_affected()
            == 1;
        // A repeat of a delivery that failed is processed again: GitHub's
        // "Redeliver" keeps the delivery ID, and is how an admin retries one
        // after fixing what made it fail. Other repeats change nothing.
        let requeued = !inserted
            && d.status == DeliveryStatus::Pending
            && sqlx::query!(
                r#"UPDATE webhook_deliveries
                   SET status = 'pending', reason = '', attempts = 0, next_attempt_at = kiln_now(),
                       finished_at = NULL
                   WHERE org_id = $1 AND forge = $2 AND delivery_id = $3 AND status = 'failed'"#,
                org.0,
                d.forge,
                d.delivery_id,
            )
            .execute(&mut *tx)
            .await?
            .rows_affected()
                == 1;
        let inserted = inserted || requeued;
        if inserted && d.status == DeliveryStatus::Pending {
            sqlx::query!(
                "SELECT pg_notify($1, $2)",
                WEBHOOKS_CHANNEL,
                org.0.to_string()
            )
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        let stored = self
            .delivery_by_forge_id(org, &d.forge, &d.delivery_id)
            .await?
            .ok_or_else(|| Error::Corrupt("a stored delivery vanished".into()))?;
        Ok((stored, inserted))
    }

    async fn delivery_by_forge_id(
        &self,
        org: OrgId,
        forge: &str,
        delivery_id: &str,
    ) -> Result<Option<Delivery>> {
        let id = sqlx::query_scalar!(
            "SELECT id FROM webhook_deliveries WHERE org_id = $1 AND forge = $2 AND delivery_id = $3",
            org.0,
            forge,
            delivery_id
        )
        .fetch_optional(&self.pool)
        .await?;
        match id {
            Some(id) => self.get_delivery(org, id).await,
            None => Ok(None),
        }
    }

    /// One delivery.
    pub async fn get_delivery(&self, org: OrgId, id: Uuid) -> Result<Option<Delivery>> {
        let r = sqlx::query!(
            r#"SELECT d.id, d.forge, d.delivery_id, d.event, d.ref, d.sha, d.status, d.reason,
                      d.attempts, d.received_at, d.finished_at,
                      p.name AS "project?", r.number AS "number?"
               FROM webhook_deliveries d
               LEFT JOIN runs r ON r.org_id = d.org_id AND r.id = d.run_id
               LEFT JOIN projects p ON p.org_id = r.org_id AND p.id = r.project_id
               WHERE d.org_id = $1 AND d.id = $2"#,
            org.0,
            id
        )
        .fetch_optional(&self.pool)
        .await?;
        r.map(|r| {
            Ok(Delivery {
                id: r.id,
                forge: r.forge,
                delivery_id: r.delivery_id,
                event: r.event,
                git_ref: r.r#ref,
                sha: r.sha,
                status: crate::parse(&r.status)?,
                reason: r.reason,
                run: r.project.zip(r.number),
                attempts: r.attempts,
                received_at: r.received_at,
                finished_at: r.finished_at,
            })
        })
        .transpose()
    }

    /// A delivery's event name and raw body, as received. For tests.
    pub async fn delivery_body(&self, org: OrgId, id: Uuid) -> Result<Option<(String, Vec<u8>)>> {
        let r = sqlx::query!(
            "SELECT event, body FROM webhook_deliveries WHERE org_id = $1 AND id = $2",
            org.0,
            id
        )
        .fetch_optional(&self.pool)
        .await?;
        Ok(r.map(|r| (r.event, r.body)))
    }

    /// The newest deliveries first, at most `limit`.
    pub async fn list_deliveries(&self, org: OrgId, limit: i64) -> Result<Vec<Delivery>> {
        let rows = sqlx::query!(
            r#"SELECT d.id, d.forge, d.delivery_id, d.event, d.ref, d.sha, d.status, d.reason,
                      d.attempts, d.received_at, d.finished_at,
                      p.name AS "project?", r.number AS "number?"
               FROM webhook_deliveries d
               LEFT JOIN runs r ON r.org_id = d.org_id AND r.id = d.run_id
               LEFT JOIN projects p ON p.org_id = r.org_id AND p.id = r.project_id
               WHERE d.org_id = $1
               ORDER BY d.received_at DESC, d.id DESC
               LIMIT $2"#,
            org.0,
            limit
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|r| {
                Ok(Delivery {
                    id: r.id,
                    forge: r.forge,
                    delivery_id: r.delivery_id,
                    event: r.event,
                    git_ref: r.r#ref,
                    sha: r.sha,
                    status: crate::parse(&r.status)?,
                    reason: r.reason,
                    run: r.project.zip(r.number),
                    attempts: r.attempts,
                    received_at: r.received_at,
                    finished_at: r.finished_at,
                })
            })
            .collect()
    }

    /// Orgs whose oldest pending delivery is due, the longest waiting
    /// first, at most `limit`. An org whose oldest waits to retry isn't
    /// listed, as its newer deliveries wait for it (see
    /// [`next_delivery`](Self::next_delivery)).
    pub async fn orgs_with_due_deliveries(&self, limit: i64) -> Result<Vec<OrgId>> {
        let orgs = sqlx::query_scalar!(
            r#"SELECT org_id AS "org_id!" FROM (
                   SELECT DISTINCT ON (org_id) org_id, received_at, next_attempt_at
                   FROM webhook_deliveries WHERE status = 'pending'
                   ORDER BY org_id, received_at, id) oldest
               WHERE next_attempt_at <= kiln_now()
               ORDER BY received_at LIMIT $1"#,
            limit
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(orgs.into_iter().map(OrgId).collect())
    }

    /// Takes `org`'s oldest pending delivery if it is due, counting the
    /// attempt. One that waits to retry holds back the newer ones (`None`),
    /// so the org's runs start in the order its pushes came: concurrency
    /// groups admit in that order. Call it holding the org's
    /// [`DELIVERY_LOCKS`] lock, and end or reschedule the delivery before
    /// taking the next: it stays due until then. If this server dies
    /// meanwhile, the lock goes with its connection, and another server
    /// takes the delivery at once.
    pub async fn next_delivery(&self, org: OrgId) -> Result<Option<ClaimedDelivery>> {
        let r = sqlx::query!(
            r#"UPDATE webhook_deliveries d
               SET attempts = d.attempts + 1
               FROM (SELECT org_id, id, next_attempt_at FROM webhook_deliveries
                     WHERE org_id = $1 AND status = 'pending'
                     ORDER BY received_at, id LIMIT 1
                     FOR UPDATE) n
               WHERE d.org_id = n.org_id AND d.id = n.id AND n.next_attempt_at <= kiln_now()
               RETURNING d.org_id, d.id, d.forge, d.event, d.body, d.attempts"#,
            org.0
        )
        .fetch_optional(&self.pool)
        .await?;
        Ok(r.map(|r| ClaimedDelivery {
            org: OrgId(r.org_id),
            id: r.id,
            forge: r.forge,
            event: r.event,
            body: r.body,
            attempts: r.attempts,
        }))
    }

    /// Ends a pending delivery as `Ignored` or `Failed`. Returns whether it
    /// was still pending.
    pub async fn end_delivery(
        &self,
        org: OrgId,
        id: Uuid,
        status: DeliveryStatus,
        reason: &str,
    ) -> Result<bool> {
        assert!(matches!(
            status,
            DeliveryStatus::Ignored | DeliveryStatus::Failed
        ));
        Ok(sqlx::query!(
            r#"UPDATE webhook_deliveries SET status = $3, reason = $4, finished_at = kiln_now()
               WHERE org_id = $1 AND id = $2 AND status = 'pending'"#,
            org.0,
            id,
            status.as_str(),
            reason
        )
        .execute(&self.pool)
        .await?
        .rows_affected()
            == 1)
    }

    /// Ends a pending delivery that reran `run` (a "Re-run" from the forge),
    /// noting what it did. Returns whether it was still pending.
    pub async fn delivery_reran(
        &self,
        org: OrgId,
        id: Uuid,
        run: Uuid,
        reason: &str,
    ) -> Result<bool> {
        Ok(sqlx::query!(
            r#"UPDATE webhook_deliveries
               SET status = 'done', run_id = $3, reason = $4, finished_at = kiln_now()
               WHERE org_id = $1 AND id = $2 AND status = 'pending'"#,
            org.0,
            id,
            run,
            reason
        )
        .execute(&self.pool)
        .await?
        .rows_affected()
            == 1)
    }

    /// Tries a pending delivery again after `after`, noting why this attempt
    /// failed.
    pub async fn retry_delivery(
        &self,
        org: OrgId,
        id: Uuid,
        after: Duration,
        reason: &str,
    ) -> Result<()> {
        sqlx::query!(
            r#"UPDATE webhook_deliveries
               SET next_attempt_at = kiln_now() + make_interval(secs => $3), reason = $4
               WHERE org_id = $1 AND id = $2 AND status = 'pending'"#,
            org.0,
            id,
            secs(after),
            reason
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Deletes deliveries that ended more than `age` ago, with the statuses
    /// that belong to them. Returns how many deliveries went.
    pub async fn prune_deliveries(&self, age: Duration) -> Result<u64> {
        // Their delivery-only commit statuses go with them (ON DELETE CASCADE).
        let mut tx = self.maintenance().await?;
        let n = sqlx::query!(
            r#"DELETE FROM webhook_deliveries
               WHERE status <> 'pending' AND received_at < kiln_now() - make_interval(secs => $1)"#,
            secs(age)
        )
        .execute(&mut *tx)
        .await?
        .rows_affected();
        tx.commit().await?;
        Ok(n)
    }

    /// Sets the commit status for a delivery that never became a run (a
    /// pipeline that doesn't compile), and announces it.
    pub async fn set_delivery_status(
        &self,
        org: OrgId,
        delivery: Uuid,
        s: &NewStatus,
    ) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        sqlx::query!(
            r#"INSERT INTO commit_statuses (org_id, id, delivery_id, context, forge, forge_repo,
                                            sha, state, description, target_url, attempt,
                                            started_at, completed_at)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)
               ON CONFLICT (org_id, delivery_id, context) WHERE delivery_id IS NOT NULL
               DO UPDATE SET state = excluded.state, description = excluded.description,
                   target_url = excluded.target_url, started_at = excluded.started_at,
                   completed_at = excluded.completed_at, version = commit_statuses.version + 1,
                   attempts = 0, next_attempt_at = kiln_now(), last_error = '', updated_at = kiln_now()"#,
            org.0,
            Uuid::now_v7(),
            delivery,
            s.context,
            s.forge,
            s.forge_repo,
            s.sha,
            s.state.as_str(),
            s.description,
            s.target_url,
            s.attempt,
            s.started_at,
            s.completed_at
        )
        .execute(&mut *tx)
        .await?;
        notify(&mut tx, org, STATUSES_CHANNEL).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Takes up to `limit` statuses whose newest version hasn't been posted
    /// and that are due, in any org, and claims them for `lease`. A claimed
    /// row isn't returned again until [`Store::status_sent`] or
    /// [`Store::status_failed`] releases it, or the claim runs out, even if
    /// a newer version makes it due meanwhile. Only statuses for the forge
    /// kinds in `forges` are taken: the others wait, untouched, until their
    /// forge can be posted to.
    pub async fn next_statuses(
        &self,
        limit: i64,
        lease: Duration,
        forges: &[String],
    ) -> Result<Vec<StoredStatus>> {
        let rows = sqlx::query!(
            r#"UPDATE commit_statuses c
               SET claimed_until = kiln_now() + make_interval(secs => $2)
               FROM (SELECT org_id, id FROM commit_statuses
                     WHERE version > sent_version AND next_attempt_at <= kiln_now()
                       AND claimed_until <= kiln_now() AND forge = ANY($3)
                     ORDER BY updated_at LIMIT $1
                     FOR UPDATE SKIP LOCKED) n, orgs o
               WHERE c.org_id = n.org_id AND c.id = n.id AND o.id = c.org_id
               RETURNING c.org_id, o.name AS org_name, c.id, c.context, c.forge, c.forge_repo, c.sha, c.state,
                         c.description, c.target_url, c.run_id, c.job, c.attempt, c.started_at, c.completed_at,
                         c.version, c.sent_version, c.attempts, c.last_error, c.updated_at,
                         c.external_id, c.external_attempt, c.claimed_until"#,
            limit,
            secs(lease),
            forges
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|r| {
                Ok(StoredStatus {
                    org: OrgId(r.org_id),
                    org_name: r.org_name,
                    id: r.id,
                    run: r.run_id,
                    status: NewStatus {
                        context: r.context,
                        forge: r.forge,
                        forge_repo: r.forge_repo,
                        sha: r.sha,
                        state: parse(&r.state)?,
                        description: r.description,
                        target_url: r.target_url,
                        job: r.job,
                        attempt: r.attempt,
                        started_at: r.started_at,
                        completed_at: r.completed_at,
                    },
                    version: r.version,
                    sent_version: r.sent_version,
                    attempts: r.attempts,
                    last_error: r.last_error,
                    updated_at: r.updated_at,
                    external_id: r.external_id,
                    external_attempt: r.external_attempt,
                    claimed_until: r.claimed_until,
                })
            })
            .collect()
    }

    /// Records that `version` of a status was posted, or given up on with
    /// `error`, under the claim `claimed` (the row's `claimed_until` from
    /// [`Store::next_statuses`]). `posted` is the forge's ID for what was
    /// posted and the attempt it was for, when the forge returned one. A
    /// newer version, if one came meanwhile, is due at once. Returns false,
    /// changing nothing, if the claim had run out and the row was claimed
    /// again: the newer claim's post decides.
    pub async fn status_sent(
        &self,
        org: OrgId,
        id: Uuid,
        claimed: OffsetDateTime,
        version: i64,
        error: &str,
        posted: Option<(&str, i32)>,
    ) -> Result<bool> {
        let r = sqlx::query!(
            r#"UPDATE commit_statuses
               SET sent_version = greatest(sent_version, $4), attempts = 0, last_error = $5,
                   next_attempt_at = kiln_now(), claimed_until = '-infinity',
                   external_id = coalesce($6, external_id),
                   external_attempt = coalesce($7, external_attempt)
               WHERE org_id = $1 AND id = $2 AND claimed_until = $3"#,
            org.0,
            id,
            claimed,
            version,
            error,
            posted.map(|p| p.0),
            posted.map(|p| p.1)
        )
        .execute(&self.pool)
        .await?;
        Ok(r.rows_affected() == 1)
    }

    /// Records a failed post of a status under the claim `claimed`, to try
    /// again after `after`. Returns false, changing nothing, if the claim
    /// had run out and the row was claimed again.
    pub async fn status_failed(
        &self,
        org: OrgId,
        id: Uuid,
        claimed: OffsetDateTime,
        after: Duration,
        error: &str,
    ) -> Result<bool> {
        let r = sqlx::query!(
            r#"UPDATE commit_statuses
               SET attempts = attempts + 1, last_error = $5,
                   next_attempt_at = kiln_now() + make_interval(secs => $4), claimed_until = '-infinity'
               WHERE org_id = $1 AND id = $2 AND claimed_until = $3"#,
            org.0,
            id,
            claimed,
            secs(after),
            error
        )
        .execute(&self.pool)
        .await?;
        Ok(r.rows_affected() == 1)
    }

    /// A run's statuses, by context. For tests.
    pub async fn run_statuses(&self, org: OrgId, run: Uuid) -> Result<Vec<StoredStatus>> {
        let rows = sqlx::query!(
            r#"SELECT c.org_id, o.name AS org_name, c.id, c.context, c.forge, c.forge_repo, c.sha,
                      c.state, c.description, c.target_url, c.run_id, c.job, c.attempt,
                      c.started_at, c.completed_at, c.version, c.sent_version, c.attempts,
                      c.last_error, c.updated_at, c.external_id, c.external_attempt,
                      CASE WHEN isfinite(c.claimed_until) THEN c.claimed_until ELSE 'epoch' END
                          AS "claimed_until!"
               FROM commit_statuses c JOIN orgs o ON o.id = c.org_id
               WHERE c.org_id = $1 AND c.run_id = $2 ORDER BY c.context"#,
            org.0,
            run
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|r| {
                Ok(StoredStatus {
                    org: OrgId(r.org_id),
                    org_name: r.org_name,
                    id: r.id,
                    run: r.run_id,
                    status: NewStatus {
                        context: r.context,
                        forge: r.forge,
                        forge_repo: r.forge_repo,
                        sha: r.sha,
                        state: parse(&r.state)?,
                        description: r.description,
                        target_url: r.target_url,
                        job: r.job,
                        attempt: r.attempt,
                        started_at: r.started_at,
                        completed_at: r.completed_at,
                    },
                    version: r.version,
                    sent_version: r.sent_version,
                    attempts: r.attempts,
                    last_error: r.last_error,
                    updated_at: r.updated_at,
                    external_id: r.external_id,
                    external_attempt: r.external_attempt,
                    claimed_until: r.claimed_until,
                })
            })
            .collect()
    }
}

async fn notify(
    tx: &mut sqlx::Transaction<'static, sqlx::Postgres>,
    org: OrgId,
    channel: &str,
) -> Result<()> {
    sqlx::query!("SELECT pg_notify($1, $2)", channel, org.0.to_string())
        .execute(&mut **tx)
        .await?;
    Ok(())
}

impl RunTx {
    /// Marks a pending delivery done: it started `run`. Returns false if it
    /// wasn't pending any more (another server got there first); the caller
    /// then rolls back, so one delivery never starts two runs.
    pub async fn delivery_done(&mut self, delivery: Uuid, run: Uuid) -> Result<bool> {
        Ok(sqlx::query!(
            r#"UPDATE webhook_deliveries
               SET status = 'done', run_id = $3, reason = '', finished_at = kiln_now()
               WHERE org_id = $1 AND id = $2 AND status = 'pending'"#,
            self.org.0,
            delivery,
            run
        )
        .execute(&mut *self.tx)
        .await?
        .rows_affected()
            == 1)
    }

    /// Sets the statuses Kiln wants shown for the run's contexts, in one
    /// statement. Only rows that changed get a new version. Returns whether
    /// any did; [`RunTx::notify_statuses`] then wakes the sender.
    pub async fn set_statuses(&mut self, run: Uuid, statuses: &[NewStatus]) -> Result<bool> {
        if statuses.is_empty() {
            return Ok(false);
        }
        let col = |f: fn(&NewStatus) -> &str| -> Vec<String> {
            statuses.iter().map(|s| f(s).to_string()).collect()
        };
        let ids: Vec<Uuid> = statuses.iter().map(|_| Uuid::now_v7()).collect();
        Ok(sqlx::query!(
            r#"INSERT INTO commit_statuses (org_id, id, run_id, context, forge, forge_repo, sha,
                                            state, description, target_url, job, attempt,
                                            started_at, completed_at)
               SELECT $1, n.id, $2, n.context, n.forge, n.forge_repo, n.sha, n.state,
                      n.description, n.target_url, n.job, n.attempt, n.started_at,
                      n.completed_at
               FROM unnest($3::uuid[], $4::text[], $5::text[], $6::text[], $7::text[],
                           $8::text[], $9::text[], $10::text[], $14::text[], $11::int4[],
                           $12::timestamptz[], $13::timestamptz[])
                    AS n(id, context, forge, forge_repo, sha, state, description, target_url,
                         job, attempt, started_at, completed_at)
               ON CONFLICT (org_id, run_id, context) WHERE run_id IS NOT NULL
               DO UPDATE SET state = excluded.state, description = excluded.description,
                   target_url = excluded.target_url, sha = excluded.sha,
                   attempt = excluded.attempt, started_at = excluded.started_at,
                   completed_at = excluded.completed_at,
                   version = commit_statuses.version + 1, attempts = 0, next_attempt_at = kiln_now(),
                   last_error = '', updated_at = kiln_now()
               WHERE (commit_statuses.state, commit_statuses.description,
                      commit_statuses.target_url, commit_statuses.sha, commit_statuses.attempt,
                      commit_statuses.started_at, commit_statuses.completed_at)
                     IS DISTINCT FROM
                     (excluded.state, excluded.description, excluded.target_url, excluded.sha,
                      excluded.attempt, excluded.started_at, excluded.completed_at)"#,
            self.org.0,
            run,
            &ids,
            &col(|s| &s.context),
            &col(|s| &s.forge),
            &col(|s| &s.forge_repo),
            &col(|s| &s.sha),
            &col(|s| s.state.as_str()),
            &col(|s| &s.description),
            &col(|s| &s.target_url),
            &statuses.iter().map(|s| s.attempt).collect::<Vec<_>>(),
            &statuses.iter().map(|s| s.started_at).collect::<Vec<_>>()
                as &[Option<OffsetDateTime>],
            &statuses.iter().map(|s| s.completed_at).collect::<Vec<_>>()
                as &[Option<OffsetDateTime>],
            &col(|s| &s.job),
        )
        .execute(&mut *self.tx)
        .await?
        .rows_affected()
            > 0)
    }

    /// Wakes the status sender once the transaction commits.
    pub async fn notify_statuses(&mut self) -> Result<()> {
        notify(&mut self.tx, self.org, STATUSES_CHANNEL).await
    }
}
