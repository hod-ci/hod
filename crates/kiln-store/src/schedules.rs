//! Schedules (docs/design/scheduling.md, ADR-0017): created through the
//! API, fired by the server. This module only reads and writes rows; when a
//! schedule fires next is the server's to work out (its cron, `H` and time
//! zone), so callers pass fire times in.
//!
//! Each slot fires once, across servers: a tick claims due schedules with
//! `FOR UPDATE SKIP LOCKED`, records the slot as a fire and moves the
//! schedule on in one transaction ([`TickTx`]). A fire is then taken by one
//! server at a time ([`Store::claim_fire`]) and marked done in the
//! transaction that creates its run ([`RunTx::fire_done`]), like webhook
//! deliveries.

use std::time::Duration;

use sqlx::types::time::OffsetDateTime;
use uuid::Uuid;

pub use kiln_api::{FireStatus, Overlap};

use crate::runs::RunTx;
use crate::{OrgId, Result, Store, parse};

/// The `LISTEN` channel on which schedule changes and new pending fires are
/// announced, with the org's ID as the payload.
pub const SCHEDULES_CHANNEL: &str = "kiln_schedules";

/// A stored schedule.
#[derive(Debug, Clone, PartialEq)]
pub struct Schedule {
    /// Its ID.
    pub id: Uuid,
    /// The project's ID.
    pub project_id: Uuid,
    /// The project's name.
    pub project: String,
    /// Its name, unique in the project.
    pub name: String,
    /// The cron expression as written.
    pub cron: String,
    /// The IANA time zone the cron expression is read in.
    pub timezone: String,
    /// The branch it runs; empty for the project's default branch.
    pub branch: String,
    /// What a run does while the previous one is still going.
    pub overlap: Overlap,
    /// How late a slot may still fire.
    pub catch_up: Duration,
    /// Skip a slot when the branch hasn't moved since the last run.
    pub only_if_changed: bool,
    /// When it was paused; `None` while active.
    pub paused_at: Option<OffsetDateTime>,
    /// The next slot.
    pub next_fire_at: OffsetDateTime,
    /// Who created it.
    pub created_by: String,
    /// When it was created.
    pub created_at: OffsetDateTime,
    /// When it last changed.
    pub updated_at: OffsetDateTime,
    /// Its latest fire, if any.
    pub last_fire: Option<Fire>,
}

/// A schedule to create.
#[derive(Debug, Clone)]
pub struct NewSchedule {
    /// The project's ID.
    pub project_id: Uuid,
    /// Its name.
    pub name: String,
    /// The schedule itself.
    pub spec: ScheduleSpec,
    /// Its first slot.
    pub next_fire_at: OffsetDateTime,
    /// Who creates it.
    pub created_by: String,
}

/// What a schedule does: everything about it that can be changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScheduleSpec {
    /// The cron expression as written.
    pub cron: String,
    /// The IANA time zone.
    pub timezone: String,
    /// The branch; empty for the project's default branch.
    pub branch: String,
    /// What a run does while the previous one is still going.
    pub overlap: Overlap,
    /// How late a slot may still fire.
    pub catch_up: Duration,
    /// Skip a slot when the branch hasn't moved since the last run.
    pub only_if_changed: bool,
}

/// One slot of a schedule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fire {
    /// Its ID.
    pub id: Uuid,
    /// The slot.
    pub scheduled_for: OffsetDateTime,
    /// Started by hand.
    pub manual: bool,
    /// Where it is.
    pub status: FireStatus,
    /// Why it was skipped or failed, or why its last attempt failed.
    pub reason: String,
    /// The run it started: project and number.
    pub run: Option<(String, i64)>,
    /// Attempts to start its run.
    pub attempts: i32,
    /// When it ended.
    pub finished_at: Option<OffsetDateTime>,
}

/// A due schedule, claimed by a [`TickTx`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DueSchedule {
    /// Its org.
    pub org: OrgId,
    /// Its ID.
    pub id: Uuid,
    /// The project's ID.
    pub project_id: Uuid,
    /// Its name.
    pub name: String,
    /// The cron expression as written.
    pub cron: String,
    /// The IANA time zone.
    pub timezone: String,
    /// How late a slot may still fire.
    pub catch_up: Duration,
    /// The slot that is due (the earliest, if several are).
    pub next_fire_at: OffsetDateTime,
}

/// A fire a server took, with what starting its run needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimedFire {
    /// Its org.
    pub org: OrgId,
    /// Its ID.
    pub id: Uuid,
    /// The slot.
    pub scheduled_for: OffsetDateTime,
    /// Started by hand.
    pub manual: bool,
    /// Attempts so far, this one included.
    pub attempts: i32,
    /// The schedule's ID.
    pub schedule_id: Uuid,
    /// The schedule's name.
    pub schedule: String,
    /// The branch; empty for the project's default branch.
    pub branch: String,
    /// What the run does while the previous one is still going.
    pub overlap: Overlap,
    /// How late the slot may still fire.
    pub catch_up: Duration,
    /// Skip when the branch hasn't moved since the last run.
    pub only_if_changed: bool,
    /// The schedule is paused now (it may have been paused after the slot
    /// was recorded).
    pub paused: bool,
    /// The project's name.
    pub project: String,
    /// The repository.
    pub repo_url: String,
    /// The project's default branch.
    pub default_branch: String,
}

fn secs(d: Duration) -> i32 {
    i32::try_from(d.as_secs()).unwrap_or(i32::MAX)
}

fn duration(secs: i32) -> Duration {
    Duration::from_secs(u64::try_from(secs).unwrap_or(0))
}

impl Store {
    /// Creates a schedule and announces it. `None` if the project already
    /// has one with that name.
    pub async fn create_schedule(&self, org: OrgId, s: NewSchedule) -> Result<Option<Uuid>> {
        let mut tx = self.pool.begin().await?;
        let id = sqlx::query_scalar!(
            r#"INSERT INTO schedules (org_id, project_id, name, cron, timezone, branch, overlap,
                                      catch_up_secs, only_if_changed, next_fire_at, created_by)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)
               ON CONFLICT (org_id, project_id, name) DO NOTHING
               RETURNING id"#,
            org.0,
            s.project_id,
            s.name,
            s.spec.cron,
            s.spec.timezone,
            s.spec.branch,
            s.spec.overlap.as_str(),
            secs(s.spec.catch_up),
            s.spec.only_if_changed,
            s.next_fire_at,
            s.created_by
        )
        .fetch_optional(&mut *tx)
        .await?;
        if id.is_some() {
            notify(&mut tx, org).await?;
        }
        tx.commit().await?;
        Ok(id)
    }

    /// A project's schedule by name.
    pub async fn get_schedule(
        &self,
        org: OrgId,
        project: &str,
        name: &str,
    ) -> Result<Option<Schedule>> {
        Ok(self.schedules(org, Some(project), Some(name)).await?.pop())
    }

    /// An org's schedules, or one project's, by project and name.
    pub async fn list_schedules(&self, org: OrgId, project: Option<&str>) -> Result<Vec<Schedule>> {
        self.schedules(org, project, None).await
    }

    /// Schedules with their project's name and their latest fire, filtered
    /// by project and schedule name when given.
    async fn schedules(
        &self,
        org: OrgId,
        project: Option<&str>,
        name: Option<&str>,
    ) -> Result<Vec<Schedule>> {
        let rows = sqlx::query!(
            r#"SELECT s.id, s.project_id, p.name AS project, s.name, s.cron, s.timezone, s.branch,
                      s.overlap, s.catch_up_secs, s.only_if_changed, s.paused_at, s.next_fire_at,
                      s.created_by, s.created_at, s.updated_at,
                      f.id AS "fire_id?", f.scheduled_for AS "fire_scheduled_for?",
                      f.manual AS "fire_manual?", f.status AS "fire_status?",
                      f.reason AS "fire_reason?", f.attempts AS "fire_attempts?",
                      f.finished_at AS "fire_finished_at?", fp.name AS "fire_project?",
                      r.number AS "fire_number?"
               FROM schedules s
               JOIN projects p ON p.org_id = s.org_id AND p.id = s.project_id
               LEFT JOIN LATERAL (
                   SELECT * FROM schedule_fires
                   WHERE org_id = s.org_id AND schedule_id = s.id
                   ORDER BY scheduled_for DESC, id DESC LIMIT 1
               ) f ON true
               LEFT JOIN runs r ON r.org_id = f.org_id AND r.id = f.run_id
               LEFT JOIN projects fp ON fp.org_id = r.org_id AND fp.id = r.project_id
               WHERE s.org_id = $1 AND ($2::text IS NULL OR p.name = $2)
                 AND ($3::text IS NULL OR s.name = $3)
               ORDER BY p.name, s.name"#,
            org.0,
            project,
            name
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|r| {
                let last_fire = match (r.fire_id, r.fire_scheduled_for, r.fire_status) {
                    (Some(id), Some(scheduled_for), Some(status)) => Some(Fire {
                        id,
                        scheduled_for,
                        manual: r.fire_manual.unwrap_or(false),
                        status: parse(&status)?,
                        reason: r.fire_reason.unwrap_or_default(),
                        run: r.fire_project.zip(r.fire_number),
                        attempts: r.fire_attempts.unwrap_or(0),
                        finished_at: r.fire_finished_at,
                    }),
                    _ => None,
                };
                Ok(Schedule {
                    id: r.id,
                    project_id: r.project_id,
                    project: r.project,
                    name: r.name,
                    cron: r.cron,
                    timezone: r.timezone,
                    branch: r.branch,
                    overlap: parse(&r.overlap)?,
                    catch_up: duration(r.catch_up_secs),
                    only_if_changed: r.only_if_changed,
                    paused_at: r.paused_at,
                    next_fire_at: r.next_fire_at,
                    created_by: r.created_by,
                    created_at: r.created_at,
                    updated_at: r.updated_at,
                    last_fire,
                })
            })
            .collect()
    }

    /// Replaces what a schedule does, with its next slot worked out from the
    /// new spec, and announces it. Returns whether it exists.
    pub async fn update_schedule(
        &self,
        org: OrgId,
        id: Uuid,
        spec: &ScheduleSpec,
        next_fire_at: OffsetDateTime,
    ) -> Result<bool> {
        let mut tx = self.pool.begin().await?;
        let found = sqlx::query!(
            r#"UPDATE schedules
               SET cron = $3, timezone = $4, branch = $5, overlap = $6, catch_up_secs = $7,
                   only_if_changed = $8, next_fire_at = $9, updated_at = kiln_now()
               WHERE org_id = $1 AND id = $2"#,
            org.0,
            id,
            spec.cron,
            spec.timezone,
            spec.branch,
            spec.overlap.as_str(),
            secs(spec.catch_up),
            spec.only_if_changed,
            next_fire_at
        )
        .execute(&mut *tx)
        .await?
        .rows_affected()
            == 1;
        if found {
            notify(&mut tx, org).await?;
        }
        tx.commit().await?;
        Ok(found)
    }

    /// Pauses a schedule, or resumes it with its next slot from now (slots
    /// while it was paused don't catch up). Returns whether it exists.
    pub async fn set_schedule_paused(
        &self,
        org: OrgId,
        id: Uuid,
        paused: bool,
        next_fire_at: OffsetDateTime,
    ) -> Result<bool> {
        let mut tx = self.pool.begin().await?;
        let found = sqlx::query!(
            r#"UPDATE schedules
               SET paused_at = CASE WHEN $3 THEN coalesce(paused_at, kiln_now()) END,
                   next_fire_at = CASE WHEN $3 THEN next_fire_at ELSE $4 END,
                   updated_at = kiln_now()
               WHERE org_id = $1 AND id = $2"#,
            org.0,
            id,
            paused,
            next_fire_at
        )
        .execute(&mut *tx)
        .await?
        .rows_affected()
            == 1;
        if found {
            notify(&mut tx, org).await?;
        }
        tx.commit().await?;
        Ok(found)
    }

    /// Deletes a schedule with its fires; their runs stay. Returns whether it
    /// existed.
    pub async fn delete_schedule(&self, org: OrgId, id: Uuid) -> Result<bool> {
        Ok(sqlx::query!(
            "DELETE FROM schedules WHERE org_id = $1 AND id = $2",
            org.0,
            id
        )
        .execute(&self.pool)
        .await?
        .rows_affected()
            == 1)
    }

    /// The earliest slot of any active schedule, across orgs: when the tick
    /// loop has work next.
    pub async fn next_slot(&self) -> Result<Option<OffsetDateTime>> {
        Ok(sqlx::query_scalar!(
            r#"SELECT min(next_fire_at) AS "at" FROM schedules WHERE paused_at IS NULL"#
        )
        .fetch_one(&self.pool)
        .await?)
    }

    /// Starts a tick: a transaction that claims due schedules.
    pub async fn begin_tick(&self) -> Result<TickTx> {
        Ok(TickTx {
            tx: self.pool.begin().await?,
            announce: Vec::new(),
        })
    }

    /// Records a fire asked for by hand, at `at`, and announces it. `None`
    /// if the schedule doesn't exist.
    pub async fn run_schedule_now(
        &self,
        org: OrgId,
        schedule: Uuid,
        at: OffsetDateTime,
    ) -> Result<Option<Uuid>> {
        let mut tx = self.pool.begin().await?;
        let id = sqlx::query_scalar!(
            r#"INSERT INTO schedule_fires (org_id, schedule_id, scheduled_for, manual, status,
                                           next_attempt_at)
               SELECT org_id, id, $3, true, 'pending', $3 FROM schedules
               WHERE org_id = $1 AND id = $2
               ON CONFLICT (org_id, schedule_id, scheduled_for) DO NOTHING
               RETURNING id"#,
            org.0,
            schedule,
            at
        )
        .fetch_optional(&mut *tx)
        .await?;
        if id.is_some() {
            notify(&mut tx, org).await?;
        }
        tx.commit().await?;
        Ok(id)
    }

    /// Takes the oldest pending fire that is due at `now`, across orgs, and
    /// keeps others off it for `hold` while it is worked on: a fire that
    /// isn't ended or retried by then is taken again.
    pub async fn claim_fire(
        &self,
        now: OffsetDateTime,
        hold: Duration,
    ) -> Result<Option<ClaimedFire>> {
        let r = sqlx::query!(
            r#"WITH n AS (
                   SELECT org_id, id FROM schedule_fires
                   WHERE status = 'pending' AND next_attempt_at <= $1
                   ORDER BY next_attempt_at, id LIMIT 1
                   FOR UPDATE SKIP LOCKED
               ), f AS (
                   UPDATE schedule_fires f
                   SET attempts = f.attempts + 1,
                       next_attempt_at = $1 + make_interval(secs => $2)
                   FROM n WHERE f.org_id = n.org_id AND f.id = n.id
                   RETURNING f.org_id, f.id, f.scheduled_for, f.manual, f.attempts, f.schedule_id
               )
               SELECT f.org_id, f.id, f.scheduled_for, f.manual, f.attempts, f.schedule_id,
                      s.name AS schedule, s.branch, s.overlap, s.catch_up_secs,
                      s.only_if_changed, s.paused_at IS NOT NULL AS "paused!",
                      p.name AS project, p.repo_url, p.default_branch
               FROM f
               JOIN schedules s ON s.org_id = f.org_id AND s.id = f.schedule_id
               JOIN projects p ON p.org_id = s.org_id AND p.id = s.project_id"#,
            now,
            hold.as_secs_f64()
        )
        .fetch_optional(&self.pool)
        .await?;
        let Some(r) = r else { return Ok(None) };
        Ok(Some(ClaimedFire {
            org: OrgId(r.org_id),
            id: r.id,
            scheduled_for: r.scheduled_for,
            manual: r.manual,
            attempts: r.attempts,
            schedule_id: r.schedule_id,
            schedule: r.schedule,
            branch: r.branch,
            overlap: parse(&r.overlap)?,
            catch_up: duration(r.catch_up_secs),
            only_if_changed: r.only_if_changed,
            paused: r.paused,
            project: r.project,
            repo_url: r.repo_url,
            default_branch: r.default_branch,
        }))
    }

    /// Leaves a pending fire for another attempt at `at`, with why this one
    /// failed.
    pub async fn retry_fire(
        &self,
        org: OrgId,
        id: Uuid,
        at: OffsetDateTime,
        reason: &str,
    ) -> Result<()> {
        sqlx::query!(
            r#"UPDATE schedule_fires SET next_attempt_at = $3, reason = $4
               WHERE org_id = $1 AND id = $2 AND status = 'pending'"#,
            org.0,
            id,
            at,
            reason
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Ends a pending fire as `Skipped` or `Failed`. Returns whether it was
    /// still pending.
    pub async fn end_fire(
        &self,
        org: OrgId,
        id: Uuid,
        status: FireStatus,
        reason: &str,
    ) -> Result<bool> {
        Ok(sqlx::query!(
            r#"UPDATE schedule_fires SET status = $3, reason = $4, finished_at = kiln_now()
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

    /// The commit of the schedule's latest run, if it has one.
    pub async fn last_scheduled_sha(&self, org: OrgId, schedule: Uuid) -> Result<Option<String>> {
        Ok(sqlx::query_scalar!(
            r#"SELECT r.sha FROM schedule_fires f
               JOIN runs r ON r.org_id = f.org_id AND r.id = f.run_id
               WHERE f.org_id = $1 AND f.schedule_id = $2 AND f.status = 'done'
               ORDER BY f.scheduled_for DESC, f.id DESC LIMIT 1"#,
            org.0,
            schedule
        )
        .fetch_optional(&self.pool)
        .await?)
    }

    /// A schedule's latest fires, newest first.
    pub async fn list_fires(&self, org: OrgId, schedule: Uuid, limit: i64) -> Result<Vec<Fire>> {
        let rows = sqlx::query!(
            r#"SELECT f.id, f.scheduled_for, f.manual, f.status, f.reason, f.attempts,
                      f.finished_at, p.name AS "project?", r.number AS "number?"
               FROM schedule_fires f
               LEFT JOIN runs r ON r.org_id = f.org_id AND r.id = f.run_id
               LEFT JOIN projects p ON p.org_id = r.org_id AND p.id = r.project_id
               WHERE f.org_id = $1 AND f.schedule_id = $2
               ORDER BY f.scheduled_for DESC, f.id DESC
               LIMIT $3"#,
            org.0,
            schedule,
            limit
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|r| {
                Ok(Fire {
                    id: r.id,
                    scheduled_for: r.scheduled_for,
                    manual: r.manual,
                    status: parse(&r.status)?,
                    reason: r.reason,
                    run: r.project.zip(r.number),
                    attempts: r.attempts,
                    finished_at: r.finished_at,
                })
            })
            .collect()
    }

    /// Deletes fires that ended more than `age` ago, across orgs. Returns
    /// how many went.
    pub async fn prune_fires(&self, age: Duration) -> Result<u64> {
        let mut tx = self.maintenance().await?;
        let n = sqlx::query!(
            r#"DELETE FROM schedule_fires
               WHERE status <> 'pending' AND created_at < kiln_now() - make_interval(secs => $1)"#,
            age.as_secs_f64()
        )
        .execute(&mut *tx)
        .await?
        .rows_affected();
        tx.commit().await?;
        Ok(n)
    }
}

/// A tick: claims due schedules, records their fires and moves them on, in
/// one transaction. Dropped without [`TickTx::commit`], it rolls back and
/// the schedules stay due.
pub struct TickTx {
    tx: sqlx::Transaction<'static, sqlx::Postgres>,
    announce: Vec<OrgId>,
}

impl TickTx {
    /// Up to `limit` active schedules due at `now`, across orgs, locked
    /// until the tick commits. Schedules another tick holds are skipped.
    pub async fn due(&mut self, now: OffsetDateTime, limit: i64) -> Result<Vec<DueSchedule>> {
        let rows = sqlx::query!(
            r#"SELECT org_id, id, project_id, name, cron, timezone, catch_up_secs, next_fire_at
               FROM schedules
               WHERE paused_at IS NULL AND next_fire_at <= $1
               ORDER BY next_fire_at, id
               LIMIT $2
               FOR UPDATE SKIP LOCKED"#,
            now,
            limit
        )
        .fetch_all(&mut *self.tx)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| DueSchedule {
                org: OrgId(r.org_id),
                id: r.id,
                project_id: r.project_id,
                name: r.name,
                cron: r.cron,
                timezone: r.timezone,
                catch_up: duration(r.catch_up_secs),
                next_fire_at: r.next_fire_at,
            })
            .collect())
    }

    /// Records a slot: `Pending` to start its run (announced at commit), or
    /// `Skipped` with the reason. A slot already recorded is left alone.
    pub async fn record(
        &mut self,
        s: &DueSchedule,
        scheduled_for: OffsetDateTime,
        status: FireStatus,
        reason: &str,
    ) -> Result<()> {
        let pending = status == FireStatus::Pending;
        let inserted = sqlx::query!(
            r#"INSERT INTO schedule_fires (org_id, schedule_id, scheduled_for, status, reason,
                                           next_attempt_at, finished_at)
               VALUES ($1, $2, $3, $4, $5, $3, CASE WHEN $6 THEN NULL ELSE kiln_now() END)
               ON CONFLICT (org_id, schedule_id, scheduled_for) DO NOTHING"#,
            s.org.0,
            s.id,
            scheduled_for,
            status.as_str(),
            reason,
            pending
        )
        .execute(&mut *self.tx)
        .await?
        .rows_affected()
            == 1;
        if inserted && pending && !self.announce.contains(&s.org) {
            self.announce.push(s.org);
        }
        Ok(())
    }

    /// Moves a schedule on to its next slot.
    pub async fn advance(&mut self, s: &DueSchedule, next: OffsetDateTime) -> Result<()> {
        sqlx::query!(
            "UPDATE schedules SET next_fire_at = $3 WHERE org_id = $1 AND id = $2",
            s.org.0,
            s.id,
            next
        )
        .execute(&mut *self.tx)
        .await?;
        Ok(())
    }

    /// Commits, announcing the orgs that got pending fires.
    pub async fn commit(mut self) -> Result<()> {
        for org in std::mem::take(&mut self.announce) {
            notify(&mut self.tx, org).await?;
        }
        self.tx.commit().await?;
        Ok(())
    }
}

async fn notify(tx: &mut sqlx::Transaction<'static, sqlx::Postgres>, org: OrgId) -> Result<()> {
    sqlx::query!(
        "SELECT pg_notify($1, $2)",
        SCHEDULES_CHANNEL,
        org.0.to_string()
    )
    .execute(&mut **tx)
    .await?;
    Ok(())
}

impl RunTx {
    /// Marks a pending fire done: it started `run`. Returns false if it
    /// wasn't pending any more, so the run must not be committed.
    pub async fn fire_done(&mut self, fire: Uuid, run: Uuid) -> Result<bool> {
        Ok(sqlx::query!(
            r#"UPDATE schedule_fires
               SET status = 'done', run_id = $3, reason = '', finished_at = kiln_now()
               WHERE org_id = $1 AND id = $2 AND status = 'pending'"#,
            self.org.0,
            fire,
            run
        )
        .execute(&mut *self.tx)
        .await?
        .rows_affected()
            == 1)
    }
}
