//! Forges (docs/design/forges.md): webhook deliveries waiting to be
//! processed, and the commit statuses waiting to be posted.

use std::time::Duration;

use sqlx::postgres::PgListener;
use sqlx::types::time::OffsetDateTime;
use uuid::Uuid;

pub use kiln_api::DeliveryStatus;

use crate::runs::RunTx;
use crate::{Error, OrgId, Result, Store};

/// The `LISTEN` channel on which a pending webhook delivery is announced,
/// with its org's ID as the payload.
pub const WEBHOOKS_CHANNEL: &str = "kiln_webhooks";

/// The `LISTEN` channel on which a changed commit status is announced, with
/// its org's ID as the payload.
pub const STATUSES_CHANNEL: &str = "kiln_statuses";

/// The advisory lock that lets one server at a time process deliveries, in
/// the order they arrived.
const WEBHOOK_LOCK: i64 = 0x6b69_6c6e_686f_6f6b; // "kilnhook"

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
    /// `pending`, `success`, `failure`, `error` or `skipped`.
    pub state: String,
    /// A short explanation.
    pub description: String,
    /// Where to see more.
    pub target_url: String,
}

/// A commit status as stored.
#[derive(Debug, Clone, PartialEq)]
pub struct StoredStatus {
    /// Its org.
    pub org: OrgId,
    /// Kiln's ID for it.
    pub id: Uuid,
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
}

/// Announcements on [`WEBHOOKS_CHANNEL`] or [`STATUSES_CHANNEL`].
pub struct Listener(PgListener);

impl Listener {
    /// Waits for the next announcement. Reconnects by itself when the
    /// connection drops; announcements made meanwhile are lost, so a caller
    /// should treat an error as "anything may have happened".
    pub async fn recv(&mut self) -> Result<()> {
        self.0.recv().await?;
        Ok(())
    }
}

/// Holds the delivery processor's lock until dropped or released.
pub struct WebhookLock(sqlx::Transaction<'static, sqlx::Postgres>);

impl WebhookLock {
    /// Releases the lock.
    pub async fn release(self) -> Result<()> {
        self.0.commit().await?;
        Ok(())
    }
}

fn secs(d: Duration) -> f64 {
    d.as_secs_f64()
}

impl Store {
    /// Listens on one of the channels above.
    pub async fn listener(&self, channel: &str) -> Result<Listener> {
        let mut l = PgListener::connect_with(&self.pool).await?;
        l.listen(channel).await?;
        Ok(Listener(l))
    }

    /// Stores a delivery, unless one with the same forge and delivery ID is
    /// already stored. Returns the stored one and whether it is new. A new
    /// pending one is announced on [`WEBHOOKS_CHANNEL`].
    pub async fn insert_delivery(&self, org: OrgId, d: NewDelivery) -> Result<(Delivery, bool)> {
        let mut tx = self.pool.begin().await?;
        let id = Uuid::now_v7();
        let (finished, status) = (d.status != DeliveryStatus::Pending, d.status.as_str());
        let inserted = sqlx::query!(
            r#"INSERT INTO webhook_deliveries (org_id, id, forge, delivery_id, event, ref, sha,
                                               body, status, reason, finished_at)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10,
                       CASE WHEN $11 THEN now() END)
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

    /// A delivery's event name and raw body, as received.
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

    /// The delivery processor's lock, or `None` if another server holds it.
    pub async fn try_webhook_lock(&self) -> Result<Option<WebhookLock>> {
        let mut tx = self.pool.begin().await?;
        let got = sqlx::query_scalar!(
            r#"SELECT pg_try_advisory_xact_lock($1) AS "got!""#,
            WEBHOOK_LOCK
        )
        .fetch_one(&mut *tx)
        .await?;
        Ok(got.then_some(WebhookLock(tx)))
    }

    /// Takes the oldest pending delivery that is due, in any org, and
    /// leases it for `lease`: if this server dies while processing it, it is
    /// taken again after that.
    pub async fn next_delivery(&self, lease: Duration) -> Result<Option<ClaimedDelivery>> {
        let r = sqlx::query!(
            r#"UPDATE webhook_deliveries d
               SET attempts = d.attempts + 1,
                   next_attempt_at = now() + make_interval(secs => $1)
               FROM (SELECT org_id, id FROM webhook_deliveries
                     WHERE status = 'pending' AND next_attempt_at <= now()
                     ORDER BY received_at, id LIMIT 1
                     FOR UPDATE SKIP LOCKED) n
               WHERE d.org_id = n.org_id AND d.id = n.id
               RETURNING d.org_id, d.id, d.forge, d.event, d.body, d.attempts"#,
            secs(lease)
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

    /// Records what a pending delivery turned out to be: its ref and commit,
    /// once parsed.
    pub async fn describe_delivery(
        &self,
        org: OrgId,
        id: Uuid,
        git_ref: &str,
        sha: &str,
    ) -> Result<()> {
        sqlx::query!(
            "UPDATE webhook_deliveries SET ref = $3, sha = $4 WHERE org_id = $1 AND id = $2",
            org.0,
            id,
            git_ref,
            sha
        )
        .execute(&self.pool)
        .await?;
        Ok(())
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
            r#"UPDATE webhook_deliveries SET status = $3, reason = $4, finished_at = now()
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
               SET next_attempt_at = now() + make_interval(secs => $3), reason = $4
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
        let mut tx = self.pool.begin().await?;
        sqlx::query!(
            r#"DELETE FROM commit_statuses c USING webhook_deliveries d
               WHERE c.org_id = d.org_id AND c.delivery_id = d.id
                 AND d.status <> 'pending'
                 AND d.received_at < now() - make_interval(secs => $1)"#,
            secs(age)
        )
        .execute(&mut *tx)
        .await?;
        let n = sqlx::query!(
            r#"DELETE FROM webhook_deliveries
               WHERE status <> 'pending' AND received_at < now() - make_interval(secs => $1)"#,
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
                                            sha, state, description, target_url)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
               ON CONFLICT (org_id, delivery_id, context) WHERE delivery_id IS NOT NULL
               DO UPDATE SET state = excluded.state, description = excluded.description,
                   target_url = excluded.target_url, version = commit_statuses.version + 1,
                   attempts = 0, next_attempt_at = now(), last_error = '', updated_at = now()"#,
            org.0,
            Uuid::now_v7(),
            delivery,
            s.context,
            s.forge,
            s.forge_repo,
            s.sha,
            s.state,
            s.description,
            s.target_url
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
    /// a newer version makes it due meanwhile.
    pub async fn next_statuses(&self, limit: i64, lease: Duration) -> Result<Vec<StoredStatus>> {
        let rows = sqlx::query!(
            r#"UPDATE commit_statuses c
               SET claimed_until = now() + make_interval(secs => $2)
               FROM (SELECT org_id, id FROM commit_statuses
                     WHERE version > sent_version AND next_attempt_at <= now()
                       AND claimed_until <= now()
                     ORDER BY updated_at LIMIT $1
                     FOR UPDATE SKIP LOCKED) n
               WHERE c.org_id = n.org_id AND c.id = n.id
               RETURNING c.org_id, c.id, c.context, c.forge, c.forge_repo, c.sha, c.state,
                         c.description, c.target_url, c.version, c.sent_version, c.attempts,
                         c.last_error, c.updated_at"#,
            limit,
            secs(lease)
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| StoredStatus {
                org: OrgId(r.org_id),
                id: r.id,
                status: NewStatus {
                    context: r.context,
                    forge: r.forge,
                    forge_repo: r.forge_repo,
                    sha: r.sha,
                    state: r.state,
                    description: r.description,
                    target_url: r.target_url,
                },
                version: r.version,
                sent_version: r.sent_version,
                attempts: r.attempts,
                last_error: r.last_error,
                updated_at: r.updated_at,
            })
            .collect())
    }

    /// Records that `version` of a status was posted, or given up on with
    /// `error`. A newer version, if one came meanwhile, is due at once.
    pub async fn status_sent(&self, org: OrgId, id: Uuid, version: i64, error: &str) -> Result<()> {
        sqlx::query!(
            r#"UPDATE commit_statuses
               SET sent_version = greatest(sent_version, $3), attempts = 0, last_error = $4,
                   next_attempt_at = now(), claimed_until = '-infinity'
               WHERE org_id = $1 AND id = $2"#,
            org.0,
            id,
            version,
            error
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Records a failed post of a status, to try again after `after`.
    pub async fn status_failed(
        &self,
        org: OrgId,
        id: Uuid,
        after: Duration,
        error: &str,
    ) -> Result<()> {
        sqlx::query!(
            r#"UPDATE commit_statuses
               SET attempts = attempts + 1, last_error = $4,
                   next_attempt_at = now() + make_interval(secs => $3), claimed_until = '-infinity'
               WHERE org_id = $1 AND id = $2"#,
            org.0,
            id,
            secs(after),
            error
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// A run's statuses, by context.
    pub async fn run_statuses(&self, org: OrgId, run: Uuid) -> Result<Vec<StoredStatus>> {
        let rows = sqlx::query!(
            r#"SELECT org_id, id, context, forge, forge_repo, sha, state, description, target_url,
                      version, sent_version, attempts, last_error, updated_at
               FROM commit_statuses WHERE org_id = $1 AND run_id = $2 ORDER BY context"#,
            org.0,
            run
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| StoredStatus {
                org: OrgId(r.org_id),
                id: r.id,
                status: NewStatus {
                    context: r.context,
                    forge: r.forge,
                    forge_repo: r.forge_repo,
                    sha: r.sha,
                    state: r.state,
                    description: r.description,
                    target_url: r.target_url,
                },
                version: r.version,
                sent_version: r.sent_version,
                attempts: r.attempts,
                last_error: r.last_error,
                updated_at: r.updated_at,
            })
            .collect())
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
               SET status = 'done', run_id = $3, reason = '', finished_at = now()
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

    /// Sets the status Kiln wants shown for one of the run's contexts.
    /// Returns whether it changed; [`RunTx::notify_statuses`] then wakes the
    /// sender.
    pub async fn set_status(&mut self, run: Uuid, s: &NewStatus) -> Result<bool> {
        Ok(sqlx::query!(
            r#"INSERT INTO commit_statuses (org_id, id, run_id, context, forge, forge_repo, sha,
                                            state, description, target_url)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
               ON CONFLICT (org_id, run_id, context) WHERE run_id IS NOT NULL
               DO UPDATE SET state = excluded.state, description = excluded.description,
                   target_url = excluded.target_url, sha = excluded.sha,
                   version = commit_statuses.version + 1, attempts = 0, next_attempt_at = now(),
                   last_error = '', updated_at = now()
               WHERE (commit_statuses.state, commit_statuses.description,
                      commit_statuses.target_url, commit_statuses.sha)
                     IS DISTINCT FROM
                     (excluded.state, excluded.description, excluded.target_url, excluded.sha)"#,
            self.org.0,
            Uuid::now_v7(),
            run,
            s.context,
            s.forge,
            s.forge_repo,
            s.sha,
            s.state,
            s.description,
            s.target_url
        )
        .execute(&mut *self.tx)
        .await?
        .rows_affected()
            == 1)
    }

    /// Wakes the status sender once the transaction commits.
    pub async fn notify_statuses(&mut self) -> Result<()> {
        notify(&mut self.tx, self.org, STATUSES_CHANNEL).await
    }
}
