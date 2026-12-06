//! What a job's assignment carries (its needs' outputs, its files) and what
//! its attempts and steps recorded.

use hod_api::{JobResult, ReasonCode, Step};
use sqlx::types::time::OffsetDateTime;
use uuid::Uuid;

use crate::{OrgId, Result, RunTx, Store, parse_opt};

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
    /// Whether its failure is one its `allow_failure:` allows: it reads as
    /// a success ([`JobResult::cel_allowed`]).
    pub allowed: bool,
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
    /// The run's number in its project.
    pub run_number: i64,
    /// The run's attempt.
    pub run_attempt: i32,
    /// The run's project.
    pub project_id: Uuid,
    /// The project's name.
    pub project: String,
    /// Job name.
    pub job_name: String,
    /// The event, as encoded `hod.v1.Event`.
    pub event: Vec<u8>,
    /// The pipeline IR snapshot, as encoded `hod.v1.Pipeline`.
    pub pipeline_ir: Vec<u8>,
    /// Repository to clone.
    pub repo_url: String,
    /// The forge its project's repository is on (ADR-0023), if any.
    pub forge: Option<String>,
    /// Commit.
    pub sha: String,
    /// The jobs it needs.
    pub needs: Vec<Need>,
}

impl Store {
    /// How the attempt that held lease `lease_seq` of `job` ended, if it
    /// has: a `CompleteJob` sent again after the job was retried finds it.
    pub async fn attempt_result(
        &self,
        org: OrgId,
        job: Uuid,
        lease_seq: i64,
    ) -> Result<Option<(JobResult, Option<ReasonCode>)>> {
        let Some(r) = sqlx::query!(
            r#"SELECT result, reason_code FROM job_attempts
               WHERE org_id = $1 AND job_id = $2 AND lease_seq = $3 AND finished_at IS NOT NULL"#,
            org.0,
            job,
            lease_seq
        )
        .fetch_optional(&self.pool)
        .await?
        else {
            return Ok(None);
        };
        let result: Option<JobResult> = parse_opt(r.result.as_deref())?;
        let code: Option<ReasonCode> = parse_opt(r.reason_code.as_deref())?;
        Ok(result.map(|res| (res, code)))
    }

    /// What a job's assignment carries: its run's snapshot, where to get the
    /// source, and the jobs it needs with their files.
    pub async fn assignment_data(&self, org: OrgId, job: Uuid) -> Result<Option<AssignmentData>> {
        let row = sqlx::query!(
            r#"SELECT j.run_id, j.name, j.needs, r.number, r.attempt, r.event, r.pipeline_ir, r.sha,
                      p.repo_url, p.forge,
                      p.id AS project_id, p.name AS project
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
            r#"SELECT j.name, j.result, j.allowed_failure, o.blob_key AS "blob_key?", o.size AS "size?",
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
                    allowed: n.allowed_failure,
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
            run_number: row.number,
            run_attempt: row.attempt,
            project_id: row.project_id,
            project: row.project,
            job_name: row.name,
            event: row.event,
            pipeline_ir: row.pipeline_ir,
            repo_url: row.repo_url,
            forge: row.forge,
            sha: row.sha,
            needs,
        }))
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
}
