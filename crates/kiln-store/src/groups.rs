//! Concurrency groups (docs/design/pipeline-format.md, section 12): the
//! rows that admission in kiln-server reads and writes. A run or a job is a
//! member of a group named when its run was planned; it joins when it is
//! ready to go and holds the group from its admission until it ends.

use kiln_api::{JobStatus, ReasonCode};
use sqlx::types::time::OffsetDateTime;
use uuid::Uuid;

use crate::{Ending, OrgId, Result, RunTx, Store, parse};

/// The `LISTEN` channel on which a change to a group's members (one
/// joined, or one that held a group ended) is announced, with the org's ID
/// as the payload.
pub const GROUPS_CHANNEL: &str = "kiln_groups";

/// The first key of the two-key advisory locks on groups
/// (`pg_advisory_xact_lock(int, int)`), a key space apart from the
/// one-key locks such as the lease watcher's.
const GROUP_LOCK: i32 = 0x6b67_7270; // "kgrp"

/// What is a member of a group.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemberKind {
    /// A whole run (the pipeline's group).
    Run,
    /// One job (the job's own group).
    Job(Uuid),
}

/// A member of a group that hasn't ended.
#[derive(Debug, Clone)]
pub struct Member {
    /// A run or one of its jobs.
    pub kind: MemberKind,
    /// The run, or the job's run.
    pub run: Uuid,
    /// The run's number in its project.
    pub number: i64,
    /// The run's project's name.
    pub project: String,
    /// The job's name, for a job.
    pub job: String,
    /// The member's policy, as written (`buffer_all`, …).
    pub policy: String,
    /// When it joined; `None` for a job not ready yet.
    pub joined_at: Option<OffsetDateTime>,
    /// It holds the group.
    pub admitted: bool,
    /// It is being cancelled already (its run, or the job).
    pub cancelled: bool,
}

impl Store {
    /// Groups with members waiting to be admitted, across orgs, at most
    /// `limit` of them.
    pub async fn waiting_groups(&self, limit: i64) -> Result<Vec<(OrgId, String)>> {
        let rows = sqlx::query!(
            r#"SELECT org_id AS "org_id!", concurrency_group AS "group!" FROM (
                   SELECT org_id, concurrency_group FROM runs
                   WHERE status = 'waiting' AND cancelled_at IS NULL
                   UNION
                   SELECT org_id, concurrency_group FROM jobs
                   WHERE status = 'waiting' AND group_joined_at IS NOT NULL
                     AND group_admitted_at IS NULL
               ) g LIMIT $1"#,
            limit
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| (OrgId(r.org_id), r.group))
            .collect())
    }
}

impl Store {
    /// The member holding group `name`, for messages: its project, run
    /// number and job name (empty for a run). `None` if none does.
    pub async fn group_holder(
        &self,
        org: OrgId,
        name: &str,
    ) -> Result<Option<(String, i64, String)>> {
        let row = sqlx::query!(
            r#"SELECT p.name AS "project!", r.number AS "number!", '' AS "job!"
               FROM runs r JOIN projects p ON p.org_id = r.org_id AND p.id = r.project_id
               WHERE r.org_id = $1 AND r.concurrency_group = $2 AND r.status <> 'ended'
                 AND r.group_admitted_at IS NOT NULL
               UNION ALL
               SELECT p.name, r.number, j.name
               FROM jobs j
               JOIN runs r ON r.org_id = j.org_id AND r.id = j.run_id
               JOIN projects p ON p.org_id = r.org_id AND p.id = r.project_id
               WHERE j.org_id = $1 AND j.concurrency_group = $2 AND j.status <> 'ended'
                 AND j.group_admitted_at IS NOT NULL
               LIMIT 1"#,
            org.0,
            name
        )
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|r| (r.project, r.number, r.job)))
    }
}

impl RunTx {
    /// Locks the group `name` until the transaction ends: only admission
    /// takes it, before locking any run, so a group's members are admitted
    /// and superseded one transaction at a time.
    pub async fn lock_group(&mut self, name: &str) -> Result<()> {
        sqlx::query!(
            "SELECT pg_advisory_xact_lock($1, hashtext($2::text || '/' || $3::text))",
            GROUP_LOCK,
            self.org.0.to_string(),
            name
        )
        .execute(&mut *self.tx)
        .await?;
        Ok(())
    }

    /// The group's members that haven't ended: runs, and jobs that have
    /// joined or hold it, in the order they joined.
    pub async fn group_members(&mut self, name: &str) -> Result<Vec<Member>> {
        let runs = sqlx::query!(
            r#"SELECT r.id, r.number, p.name AS project, r.concurrency_policy AS "policy!",
                      r.group_joined_at, r.group_admitted_at IS NOT NULL AS "admitted!",
                      r.cancelled_at IS NOT NULL AS "cancelled!"
               FROM runs r JOIN projects p ON p.org_id = r.org_id AND p.id = r.project_id
               WHERE r.org_id = $1 AND r.concurrency_group = $2 AND r.status <> 'ended'"#,
            self.org.0,
            name
        )
        .fetch_all(&mut *self.tx)
        .await?;
        let jobs = sqlx::query!(
            r#"SELECT j.id, j.run_id, j.name, r.number, p.name AS project,
                      j.concurrency_policy AS "policy!", j.group_joined_at,
                      j.group_admitted_at IS NOT NULL AS "admitted!", j.status,
                      r.cancelled_at IS NOT NULL AS "run_cancelled!"
               FROM jobs j
               JOIN runs r ON r.org_id = j.org_id AND r.id = j.run_id
               JOIN projects p ON p.org_id = r.org_id AND p.id = r.project_id
               WHERE j.org_id = $1 AND j.concurrency_group = $2 AND j.status <> 'ended'
                 AND (j.group_joined_at IS NOT NULL OR j.group_admitted_at IS NOT NULL)"#,
            self.org.0,
            name
        )
        .fetch_all(&mut *self.tx)
        .await?;
        let mut out: Vec<Member> = runs
            .into_iter()
            .map(|r| Member {
                kind: MemberKind::Run,
                run: r.id,
                number: r.number,
                project: r.project,
                job: String::new(),
                policy: r.policy,
                joined_at: r.group_joined_at,
                admitted: r.admitted,
                cancelled: r.cancelled,
            })
            .collect();
        for j in jobs {
            let status: JobStatus = parse(&j.status)?;
            out.push(Member {
                kind: MemberKind::Job(j.id),
                run: j.run_id,
                number: j.number,
                project: j.project,
                job: j.name,
                policy: j.policy,
                joined_at: j.group_joined_at,
                admitted: j.admitted,
                cancelled: j.run_cancelled || status == JobStatus::Canceling,
            });
        }
        out.sort_by_key(|m| (m.joined_at, m.run, m.kind == MemberKind::Run));
        Ok(out)
    }

    /// Admits a waiting run into its group: its jobs can be decided.
    pub async fn admit_run(&mut self, run: Uuid) -> Result<()> {
        sqlx::query!(
            r#"UPDATE runs SET group_admitted_at = now(), version = version + 1
               WHERE org_id = $1 AND id = $2 AND group_admitted_at IS NULL"#,
            self.org.0,
            run
        )
        .execute(&mut *self.tx)
        .await?;
        Ok(())
    }

    /// Admits a waiting job into its group: it can be queued.
    pub async fn admit_job(&mut self, job: Uuid) -> Result<()> {
        sqlx::query!(
            r#"UPDATE jobs SET group_admitted_at = now(), version = version + 1
               WHERE org_id = $1 AND id = $2 AND group_admitted_at IS NULL"#,
            self.org.0,
            job
        )
        .execute(&mut *self.tx)
        .await?;
        Ok(())
    }

    /// Cancels a job a newer member of its group superseded: it ends at
    /// once if no runner has it, else becomes `canceling` and ends as `why`
    /// says once its runner has stopped it. Lock its run first.
    pub async fn supersede_job(&mut self, job: Uuid, why: &Ending) -> Result<()> {
        let code = why.code.map(ReasonCode::as_str);
        sqlx::query!(
            r#"UPDATE jobs SET status = 'ended', result = $3, reason_code = $4, reason = $5,
                   finished_at = now(), lease_expires_at = NULL, version = version + 1
               WHERE org_id = $1 AND id = $2 AND status IN ('pending', 'waiting', 'queued')"#,
            self.org.0,
            job,
            why.result.as_str(),
            code,
            why.reason
        )
        .execute(&mut *self.tx)
        .await?;
        sqlx::query!(
            r#"UPDATE jobs SET status = 'canceling', cancel_code = $3, cancel_reason = $4,
                   version = version + 1
               WHERE org_id = $1 AND id = $2 AND status IN ('assigned', 'running')"#,
            self.org.0,
            job,
            code,
            why.reason
        )
        .execute(&mut *self.tx)
        .await?;
        Ok(())
    }

    /// Wakes admission, once the transaction commits: a member joined a
    /// group, or one that held a group ended. The channel is
    /// [`GROUPS_CHANNEL`]; the payload is the org ID.
    pub async fn notify_groups(&mut self) -> Result<()> {
        sqlx::query!(
            "SELECT pg_notify($1, $2)",
            GROUPS_CHANNEL,
            self.org.0.to_string()
        )
        .execute(&mut *self.tx)
        .await?;
        Ok(())
    }
}
