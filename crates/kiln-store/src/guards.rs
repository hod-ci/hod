//! What a job attempt's gateway guard saw (`job_guard_hosts`).

use uuid::Uuid;

use crate::{OrgId, Result, Store};

/// One host a guard saw, during one step, as stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuardHost {
    /// The guard's component.
    pub origin: String,
    /// `audit` or `block`.
    pub mode: String,
    /// From 1; 0 outside every step.
    pub step: i32,
    /// The name looked up or sent; empty for an address alone.
    pub name: String,
    /// The address connected to; empty for a lookup alone.
    pub address: String,
    /// The port; 0 for a lookup.
    pub port: i32,
    /// `tcp`, `udp` or `dns`.
    pub protocol: String,
    /// `allowed` or `blocked`.
    pub verdict: String,
    /// How many times.
    pub count: i32,
}

/// The most rows kept per attempt; a guard that saw more keeps the first.
pub const MAX_GUARD_HOSTS: usize = 2000;

impl Store {
    /// Records what `job`'s `attempt`'s guard saw, replacing what was there.
    pub async fn set_guard_hosts(
        &self,
        org: OrgId,
        job: Uuid,
        attempt: i32,
        hosts: &[GuardHost],
    ) -> Result<()> {
        let hosts = &hosts[..hosts.len().min(MAX_GUARD_HOSTS)];
        let mut tx = self.pool.begin().await?;
        // The guard's report is shown with its job: a change of the job,
        // announced with its run (RUNS_CHANNEL).
        sqlx::query!(
            "UPDATE jobs SET version = version + 1 WHERE org_id = $1 AND id = $2",
            org.0,
            job
        )
        .execute(&mut *tx)
        .await?;
        sqlx::query!(
            "DELETE FROM job_guard_hosts WHERE org_id = $1 AND job_id = $2 AND attempt = $3",
            org.0,
            job,
            attempt
        )
        .execute(&mut *tx)
        .await?;
        let col = |f: fn(&GuardHost) -> String| hosts.iter().map(f).collect::<Vec<String>>();
        let num = |f: fn(&GuardHost) -> i32| hosts.iter().map(f).collect::<Vec<i32>>();
        let idx: Vec<i32> = (0..hosts.len())
            .map(|i| i32::try_from(i).unwrap_or(i32::MAX))
            .collect();
        sqlx::query!(
            r#"INSERT INTO job_guard_hosts
                 (org_id, job_id, attempt, idx, origin, mode, step, name, address, port, protocol, verdict, count)
               SELECT $1, $2, $3, * FROM UNNEST(
                 $4::int[], $5::text[], $6::text[], $7::int[], $8::text[], $9::text[],
                 $10::int[], $11::text[], $12::text[], $13::int[])"#,
            org.0,
            job,
            attempt,
            &idx,
            &col(|h| h.origin.clone()),
            &col(|h| h.mode.clone()),
            &num(|h| h.step),
            &col(|h| h.name.clone()),
            &col(|h| h.address.clone()),
            &num(|h| h.port),
            &col(|h| h.protocol.clone()),
            &col(|h| h.verdict.clone()),
            &num(|h| h.count),
        )
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// What `job`'s `attempt`'s guard saw, in the order it was sent.
    pub async fn guard_hosts(&self, org: OrgId, job: Uuid, attempt: i32) -> Result<Vec<GuardHost>> {
        let rows = sqlx::query_as!(
            GuardHost,
            r#"SELECT origin, mode, step, name, address, port, protocol, verdict, count
               FROM job_guard_hosts WHERE org_id = $1 AND job_id = $2 AND attempt = $3
               ORDER BY idx"#,
            org.0,
            job,
            attempt
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }
}
