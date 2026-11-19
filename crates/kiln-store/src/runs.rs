//! Projects, runs and jobs (docs/design/server-state.md). The scheduler in
//! kiln-server decides what happens to jobs; this module only reads and
//! writes rows, and [`RunTx`] lets it do that in one transaction.

use sqlx::types::time::OffsetDateTime;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::{OrgId, Result, Store};

/// A project: one repository's pipeline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Project {
    /// Project ID.
    pub id: Uuid,
    /// Name, unique in its org.
    pub name: String,
    /// Repository URL.
    pub repo_url: String,
    /// Default branch name.
    pub default_branch: String,
}

/// A job to create with a run.
#[derive(Debug, Clone)]
pub struct NewJob {
    /// Job name.
    pub name: String,
    /// Names of the jobs it needs.
    pub needs: Vec<String>,
    /// Runner labels it needs.
    pub runs_on: Vec<String>,
    /// Runner capabilities it needs.
    pub capabilities: Vec<String>,
}

/// A run to create.
#[derive(Debug, Clone)]
pub struct NewRun {
    /// Its project.
    pub project_id: Uuid,
    /// What started it, for example "manual".
    pub trigger: String,
    /// Commit.
    pub sha: String,
    /// Full git ref.
    pub git_ref: String,
    /// The event, as encoded `kiln.v1.Event`.
    pub event: Vec<u8>,
    /// The pipeline IR snapshot, as encoded `kiln.v1.Pipeline`.
    pub pipeline_ir: Vec<u8>,
    /// Its jobs, created `pending`.
    pub jobs: Vec<NewJob>,
}

/// A run as stored, without the event and IR.
#[derive(Debug, Clone)]
pub struct Run {
    /// Run ID.
    pub id: Uuid,
    /// Project name.
    pub project: String,
    /// Project repository URL.
    pub repo_url: String,
    /// Number within the project.
    pub number: i64,
    /// Derived status.
    pub status: String,
    /// What started it.
    pub trigger: String,
    /// Commit.
    pub sha: String,
    /// Full git ref.
    pub git_ref: String,
    /// When it was created.
    pub created_at: OffsetDateTime,
    /// When its first job was assigned.
    pub started_at: Option<OffsetDateTime>,
    /// When its last job ended.
    pub finished_at: Option<OffsetDateTime>,
    /// Whether it was cancelled.
    pub cancelled: bool,
}

/// A job as stored.
#[derive(Debug, Clone)]
pub struct Job {
    /// Job ID.
    pub id: Uuid,
    /// Job name.
    pub name: String,
    /// Names of the jobs it needs.
    pub needs: Vec<String>,
    /// Status (server-state.md, section 3).
    pub status: String,
    /// Why it ended as it did.
    pub reason: String,
    /// Attempt number.
    pub attempt: i32,
    /// When it was queued.
    pub queued_at: Option<OffsetDateTime>,
    /// When it started.
    pub started_at: Option<OffsetDateTime>,
    /// When it ended.
    pub finished_at: Option<OffsetDateTime>,
}

/// What the scheduler needs of a run it has locked.
#[derive(Debug, Clone)]
pub struct LockedRun {
    /// Current status.
    pub status: String,
    /// The event, as encoded `kiln.v1.Event`.
    pub event: Vec<u8>,
    /// The pipeline IR snapshot, as encoded `kiln.v1.Pipeline`.
    pub pipeline_ir: Vec<u8>,
    /// Whether it was cancelled.
    pub cancelled: bool,
}

/// Job statuses that are final.
pub const TERMINAL: [&str; 5] = ["succeeded", "failed", "cancelled", "skipped", "lost"];

/// Whether a job status is final.
pub fn is_terminal(status: &str) -> bool {
    TERMINAL.contains(&status)
}

impl Store {
    /// The project for `repo_url`, created if it doesn't exist yet. A new
    /// project is named `name`, or `name-<n>` if another repository already
    /// has that name. An existing project's default branch is updated.
    pub async fn ensure_project(
        &self,
        org: OrgId,
        repo_url: &str,
        name: &str,
        default_branch: &str,
    ) -> Result<Project> {
        for n in 1.. {
            let candidate = if n == 1 {
                name.to_string()
            } else {
                format!("{name}-{n}")
            };
            let row = sqlx::query!(
                r#"INSERT INTO projects (org_id, id, name, repo_url, default_branch)
                   VALUES ($1, $2, $3, $4, $5)
                   ON CONFLICT (org_id, repo_url)
                     DO UPDATE SET default_branch = EXCLUDED.default_branch
                   RETURNING id, name, repo_url, default_branch"#,
                org.0,
                Uuid::now_v7(),
                candidate,
                repo_url,
                default_branch
            )
            .fetch_one(&self.pool)
            .await;
            match row {
                Ok(r) => {
                    return Ok(Project {
                        id: r.id,
                        name: r.name,
                        repo_url: r.repo_url,
                        default_branch: r.default_branch,
                    });
                }
                Err(sqlx::Error::Database(e))
                    if e.constraint() == Some("projects_org_id_name_key") =>
                {
                    continue;
                }
                Err(e) => return Err(e.into()),
            }
        }
        unreachable!("the name loop only ends by returning")
    }

    /// Starts a transaction for changing runs and jobs in `org`.
    pub async fn begin(&self, org: OrgId) -> Result<RunTx> {
        Ok(RunTx {
            tx: self.pool.begin().await?,
            org,
        })
    }

    /// A run and its jobs (sorted by name), if it exists in `org`.
    pub async fn get_run(&self, org: OrgId, id: Uuid) -> Result<Option<(Run, Vec<Job>)>> {
        let Some(run) = self.list(org, None, Some(id), None, 1).await?.pop() else {
            return Ok(None);
        };
        let mut conn = self.pool.acquire().await?;
        let jobs = jobs(&mut conn, org, id).await?;
        Ok(Some((run, jobs)))
    }

    /// A run and its jobs, by project name and run number.
    pub async fn get_run_by_number(
        &self,
        org: OrgId,
        project: &str,
        number: i64,
    ) -> Result<Option<(Run, Vec<Job>)>> {
        let id = sqlx::query_scalar!(
            r#"SELECT r.id FROM runs r
               JOIN projects p ON p.org_id = r.org_id AND p.id = r.project_id
               WHERE r.org_id = $1 AND p.name = $2 AND r.number = $3"#,
            org.0,
            project,
            number
        )
        .fetch_optional(&self.pool)
        .await?;
        match id {
            Some(id) => self.get_run(org, id).await,
            None => Ok(None),
        }
    }

    /// Whether a project named `name` exists in `org`.
    pub async fn project_exists(&self, org: OrgId, name: &str) -> Result<bool> {
        Ok(sqlx::query_scalar!(
            r#"SELECT EXISTS (SELECT 1 FROM projects WHERE org_id = $1 AND name = $2) AS "e!""#,
            org.0,
            name
        )
        .fetch_one(&self.pool)
        .await?)
    }

    /// Up to `limit` runs, newest first, optionally of one project, older
    /// than `before` when it is given.
    pub async fn list_runs(
        &self,
        org: OrgId,
        project: Option<&str>,
        before: Option<Uuid>,
        limit: i64,
    ) -> Result<Vec<Run>> {
        self.list(org, project, None, before, limit).await
    }

    async fn list(
        &self,
        org: OrgId,
        project: Option<&str>,
        id: Option<Uuid>,
        before: Option<Uuid>,
        limit: i64,
    ) -> Result<Vec<Run>> {
        let rows = sqlx::query!(
            r#"SELECT r.id, p.name AS project, p.repo_url, r.number, r.status, r.trigger,
                      r.sha, r.ref, r.created_at, r.started_at, r.finished_at, r.cancelled_at
               FROM runs r JOIN projects p ON p.org_id = r.org_id AND p.id = r.project_id
               WHERE r.org_id = $1
                 AND ($2::text IS NULL OR p.name = $2)
                 AND ($3::uuid IS NULL OR r.id = $3)
                 AND ($4::uuid IS NULL OR r.id < $4)
               ORDER BY r.id DESC
               LIMIT $5"#,
            org.0,
            project,
            id,
            before,
            limit
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| Run {
                id: r.id,
                project: r.project,
                repo_url: r.repo_url,
                number: r.number,
                status: r.status,
                trigger: r.trigger,
                sha: r.sha,
                git_ref: r.r#ref,
                created_at: r.created_at,
                started_at: r.started_at,
                finished_at: r.finished_at,
                cancelled: r.cancelled_at.is_some(),
            })
            .collect())
    }

    /// The run a job belongs to, if the job exists in `org`.
    pub async fn run_of_job(&self, org: OrgId, job: Uuid) -> Result<Option<Uuid>> {
        Ok(sqlx::query_scalar!(
            "SELECT run_id FROM jobs WHERE org_id = $1 AND id = $2",
            org.0,
            job
        )
        .fetch_optional(&self.pool)
        .await?)
    }
}

async fn jobs(conn: &mut sqlx::PgConnection, org: OrgId, run: Uuid) -> Result<Vec<Job>> {
    let rows = sqlx::query!(
        r#"SELECT id, name, needs, status, reason, attempt, queued_at, started_at, finished_at
           FROM jobs WHERE org_id = $1 AND run_id = $2 ORDER BY name"#,
        org.0,
        run
    )
    .fetch_all(conn)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| Job {
            id: r.id,
            name: r.name,
            needs: r.needs,
            status: r.status,
            reason: r.reason,
            attempt: r.attempt,
            queued_at: r.queued_at,
            started_at: r.started_at,
            finished_at: r.finished_at,
        })
        .collect())
}

/// A transaction over one org's runs and jobs. Dropped without
/// [`RunTx::commit`], it rolls back.
pub struct RunTx {
    pub(crate) tx: Transaction<'static, Postgres>,
    pub(crate) org: OrgId,
}

impl RunTx {
    /// Creates a run and its `pending` jobs. Returns the run's ID and number.
    pub async fn create_run(&mut self, run: NewRun) -> Result<(Uuid, i64)> {
        let org = self.org.0;
        let number = sqlx::query_scalar!(
            r#"UPDATE projects SET next_run_number = next_run_number + 1
               WHERE org_id = $1 AND id = $2
               RETURNING next_run_number - 1 AS "number!""#,
            org,
            run.project_id
        )
        .fetch_one(&mut *self.tx)
        .await?;
        let id = Uuid::now_v7();
        sqlx::query!(
            r#"INSERT INTO runs (org_id, id, project_id, number, status, trigger, sha, ref,
                                 event, pipeline_ir)
               VALUES ($1, $2, $3, $4, 'queued', $5, $6, $7, $8, $9)"#,
            org,
            id,
            run.project_id,
            number,
            run.trigger,
            run.sha,
            run.git_ref,
            run.event,
            run.pipeline_ir
        )
        .execute(&mut *self.tx)
        .await?;
        for job in run.jobs {
            sqlx::query!(
                r#"INSERT INTO jobs (org_id, id, run_id, name, needs, runs_on, capabilities,
                                     status)
                   VALUES ($1, $2, $3, $4, $5, $6, $7, 'pending')"#,
                org,
                Uuid::now_v7(),
                id,
                job.name,
                &job.needs,
                &job.runs_on,
                &job.capabilities
            )
            .execute(&mut *self.tx)
            .await?;
        }
        Ok((id, number))
    }

    /// Locks a run until the transaction ends, so changes to its jobs are
    /// decided one at a time. `None` if it doesn't exist in this org.
    pub async fn lock_run(&mut self, run: Uuid) -> Result<Option<LockedRun>> {
        let row = sqlx::query!(
            r#"SELECT status, event, pipeline_ir, cancelled_at FROM runs
               WHERE org_id = $1 AND id = $2 FOR UPDATE"#,
            self.org.0,
            run
        )
        .fetch_optional(&mut *self.tx)
        .await?;
        Ok(row.map(|r| LockedRun {
            status: r.status,
            event: r.event,
            pipeline_ir: r.pipeline_ir,
            cancelled: r.cancelled_at.is_some(),
        }))
    }

    /// The run's jobs, sorted by name.
    pub async fn jobs(&mut self, run: Uuid) -> Result<Vec<Job>> {
        jobs(&mut self.tx, self.org, run).await
    }

    /// Moves a job to `status` with `reason`, stamping `queued_at` when it is
    /// queued and `finished_at` when the status is final.
    pub async fn set_job_status(&mut self, job: Uuid, status: &str, reason: &str) -> Result<()> {
        let terminal = is_terminal(status);
        sqlx::query!(
            r#"UPDATE jobs SET status = $3, reason = $4,
                   queued_at = CASE WHEN $3 = 'queued' THEN now() ELSE queued_at END,
                   finished_at = CASE WHEN $5 THEN now() ELSE finished_at END,
                   version = version + 1
               WHERE org_id = $1 AND id = $2"#,
            self.org.0,
            job,
            status,
            reason,
            terminal
        )
        .execute(&mut *self.tx)
        .await?;
        Ok(())
    }

    /// Sets a run's status. `started_at` is stamped the first time `started`
    /// is true, and `finished_at` when `finished` is true.
    pub async fn set_run_status(
        &mut self,
        run: Uuid,
        status: &str,
        started: bool,
        finished: bool,
    ) -> Result<()> {
        sqlx::query!(
            r#"UPDATE runs SET status = $3,
                   started_at = CASE WHEN $4 THEN coalesce(started_at, now()) ELSE started_at END,
                   finished_at = CASE WHEN $5 THEN coalesce(finished_at, now()) ELSE NULL END,
                   version = version + 1
               WHERE org_id = $1 AND id = $2"#,
            self.org.0,
            run,
            status,
            started,
            finished
        )
        .execute(&mut *self.tx)
        .await?;
        Ok(())
    }

    /// Marks a run cancelled. Idempotent.
    pub async fn mark_cancelled(&mut self, run: Uuid) -> Result<()> {
        sqlx::query!(
            r#"UPDATE runs SET cancelled_at = coalesce(cancelled_at, now()), version = version + 1
               WHERE org_id = $1 AND id = $2"#,
            self.org.0,
            run
        )
        .execute(&mut *self.tx)
        .await?;
        Ok(())
    }

    /// Commits.
    pub async fn commit(self) -> Result<()> {
        self.tx.commit().await?;
        Ok(())
    }
}
