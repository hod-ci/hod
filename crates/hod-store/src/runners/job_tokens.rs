//! Job tokens: the credential a job's process uses for the git proxy, and
//! the pushes made with it.

use uuid::Uuid;

use crate::{OrgId, Result, Store};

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

/// The columns a [`JobToken`] is read from.
struct JobTokenRow {
    org_id: Uuid,
    job_id: Uuid,
    lease_seq: i64,
    kind: String,
    step_idx: Option<i32>,
    push_refs: Vec<String>,
    run_id: Uuid,
}

impl From<JobTokenRow> for JobToken {
    fn from(r: JobTokenRow) -> JobToken {
        JobToken {
            org: OrgId(r.org_id),
            job: r.job_id,
            run: r.run_id,
            lease_seq: r.lease_seq,
            push: (r.kind == "push").then(|| (r.step_idx.unwrap_or(-1), r.push_refs)),
        }
    }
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

impl Store {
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
    /// still holds the lease it was issued for, hasn't ended, and its
    /// runner hasn't been deregistered (a suspect runner loses its jobs'
    /// secrets, identities and pushes at once).
    pub async fn job_by_token(&self, hash: &[u8]) -> Result<Option<JobToken>> {
        let row = sqlx::query_as!(
            JobTokenRow,
            r#"SELECT t.org_id, t.job_id, t.lease_seq, t.kind, t.step_idx, t.push_refs, j.run_id
               FROM job_tokens t
               JOIN job_leases l ON l.org_id = t.org_id AND l.job_id = t.job_id
               JOIN runners r ON r.org_id = l.org_id AND r.id = l.runner_id
               JOIN jobs j ON j.org_id = t.org_id AND j.id = t.job_id
               WHERE t.token_hash = $1 AND l.lease_seq = t.lease_seq AND r.status <> 'gone'"#,
            hash
        )
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(JobToken::from))
    }

    /// The project of `job`'s run.
    pub async fn job_project(&self, org: OrgId, job: Uuid) -> Result<Option<crate::Project>> {
        Ok(sqlx::query_as!(
            crate::Project,
            r#"SELECT p.id, p.name, p.repo_url, p.default_branch, p.public, p.forge,
                      p.forge_repo_id, p.forge_repo, p.disconnected_at, p.disconnected_reason
               FROM jobs j
               JOIN runs r ON r.org_id = j.org_id AND r.id = j.run_id
               JOIN projects p ON p.org_id = r.org_id AND p.id = r.project_id
               WHERE j.org_id = $1 AND j.id = $2"#,
            org.0,
            job
        )
        .fetch_optional(&self.pool)
        .await?)
    }

    /// Records that `job` pushes `sha` to `git_ref` of project `project`'s
    /// repository, so the forge's event for it starts no run.
    pub async fn record_hod_push(
        &self,
        org: OrgId,
        project: Uuid,
        git_ref: &str,
        sha: &str,
        job: Uuid,
    ) -> Result<()> {
        sqlx::query!(
            r#"INSERT INTO hod_pushes (org_id, project_id, git_ref, sha, job_id)
               VALUES ($1, $2, $3, $4, $5)
               ON CONFLICT (org_id, project_id, git_ref, sha) DO UPDATE SET created_at = hod_now()"#,
            org.0,
            project,
            git_ref,
            sha,
            job
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// The job that pushed `sha` to `git_ref` of project `project`'s
    /// repository in the last day, if a Hod job did.
    pub async fn hod_push(
        &self,
        org: OrgId,
        project: Uuid,
        git_ref: &str,
        sha: &str,
    ) -> Result<Option<Uuid>> {
        Ok(sqlx::query_scalar!(
            r#"SELECT job_id FROM hod_pushes
               WHERE org_id = $1 AND project_id = $2 AND git_ref = $3 AND sha = $4
                 AND created_at > hod_now() - interval '1 day'"#,
            org.0,
            project,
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
        let row = sqlx::query_as!(
            JobTokenRow,
            r#"SELECT t.org_id, t.job_id, t.lease_seq, t.kind, t.step_idx, t.push_refs, j.run_id
               FROM job_tokens t
               JOIN jobs j ON j.org_id = t.org_id AND j.id = t.job_id
               WHERE t.token_hash = $1"#,
            hash
        )
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(JobToken::from))
    }

    /// Forgets Hod's pushes older than a day.
    pub async fn delete_old_hod_pushes(&self) -> Result<()> {
        sqlx::query!("DELETE FROM hod_pushes WHERE created_at < hod_now() - interval '1 day'")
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
                                   AND a.finished_at > hod_now() - interval '10 minutes')"#
        )
        .execute(&self.pool)
        .await?
        .rows_affected())
    }
}
