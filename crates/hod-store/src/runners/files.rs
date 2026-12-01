//! What a job attempt may upload as its files: reserved when the upload URL
//! is signed, so the limit holds for URLs not yet used.

use uuid::Uuid;

use crate::{OrgId, Result, Store};

/// What [`Store::reserve_job_file`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reservation {
    /// The archive is reserved (now, or by an earlier try of the same
    /// upload).
    Reserved,
    /// The attempt's archives would be this many bytes, over the limit.
    OverLimit(i64),
}

impl Store {
    /// Reserves `size` bytes for an archive with content `sha256` in
    /// attempt `attempt` of `job`, unless the attempt's archives would then
    /// be over `limit` bytes. The same content is reserved once, however
    /// often it is prepared, at the largest size it was prepared with: a
    /// runner can't reserve a big archive's content with a small size and
    /// then sign its real size for nothing.
    pub async fn reserve_job_file(
        &self,
        org: OrgId,
        job: Uuid,
        attempt: i32,
        sha256: &str,
        size: i64,
        limit: i64,
    ) -> Result<Reservation> {
        let mut tx = self.pool.begin().await?;
        // One reservation at a time per attempt, so two can't both fit.
        sqlx::query!(
            r#"SELECT 1 AS "one!" FROM job_attempts
               WHERE org_id = $1 AND job_id = $2 AND attempt = $3 FOR UPDATE"#,
            org.0,
            job,
            attempt
        )
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| crate::Error::Corrupt(format!("job {job} has no attempt {attempt}")))?;
        let row = sqlx::query!(
            r#"SELECT coalesce(sum(size) FILTER (WHERE sha256 <> $4), 0)::bigint AS "others!",
                      max(size) FILTER (WHERE sha256 = $4) AS "have: i64"
               FROM job_file_reservations
               WHERE org_id = $1 AND job_id = $2 AND attempt = $3"#,
            org.0,
            job,
            attempt,
            sha256
        )
        .fetch_one(&mut *tx)
        .await?;
        if row.have.is_some_and(|h| h >= size) {
            return Ok(Reservation::Reserved);
        }
        let total = row.others.saturating_add(size);
        if total > limit {
            return Ok(Reservation::OverLimit(total));
        }
        sqlx::query!(
            r#"INSERT INTO job_file_reservations (org_id, job_id, attempt, sha256, size)
               VALUES ($1, $2, $3, $4, $5)
               ON CONFLICT (org_id, job_id, attempt, sha256) DO UPDATE SET size = excluded.size"#,
            org.0,
            job,
            attempt,
            sha256,
            size
        )
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(Reservation::Reserved)
    }
}
