//! Secrets stored on the server (design/secrets.md, section 4;
//! ADR-0018). This module only reads and writes rows: values arrive sealed
//! by the server ([`Sealed`]) and leave sealed, so nothing here ever holds
//! plaintext or a key.
//!
//! A secret is org-wide (`project_id` `None`) or belongs to one project, and
//! is named uniquely in that scope. Only its current value is kept; each new
//! value counts the version up. A value is sealed for a version, so callers
//! read the current version first and write with it as the expected one
//! ([`PutSecret::expected`]); a write that lost a race returns
//! [`PutOutcome::Conflict`] and is retried.

use sqlx::types::time::OffsetDateTime;
use uuid::Uuid;

use crate::{OrgId, Result, Store};

/// A stored secret's metadata. Never its value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Secret {
    /// Its ID.
    pub id: Uuid,
    /// Its project's ID; `None` for an org-wide secret.
    pub project_id: Option<Uuid>,
    /// Its project's name; `None` for an org-wide secret.
    pub project: Option<String>,
    /// Its name, unique in its scope.
    pub name: String,
    /// The CEL rule over the run's event that must hold for the secret to
    /// be released; empty for none.
    pub rule: String,
    /// The published components whose steps alone get it (the seal);
    /// empty for any step granted it.
    pub components: Vec<String>,
    /// The values those steps may give their components' inputs.
    pub pins: Pins,
    /// Counts up with every value.
    pub version: i32,
    /// Who created it.
    pub created_by: String,
    /// Who set its value or rule last.
    pub updated_by: String,
    /// When it was created.
    pub created_at: OffsetDateTime,
    /// When its value or rule last changed.
    pub updated_at: OffsetDateTime,
}

/// A sealed value: what the server's keyring made of it.
#[derive(Clone, PartialEq, Eq)]
pub struct Sealed {
    /// How it is sealed (1: AES-256-GCM envelope).
    pub format: i16,
    /// Which key-encryption key wrapped the data key.
    pub kek_id: String,
    /// The wrapped data key.
    pub wrapped_key: Vec<u8>,
    /// The encrypted value.
    pub ciphertext: Vec<u8>,
}

impl std::fmt::Debug for Sealed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Sealed")
            .field("format", &self.format)
            .field("kek_id", &self.kek_id)
            .field(
                "wrapped_key",
                &format_args!("{} bytes", self.wrapped_key.len()),
            )
            .field(
                "ciphertext",
                &format_args!("{} bytes", self.ciphertext.len()),
            )
            .finish()
    }
}

/// A sealed value with what identifies it: what opening it needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SealedRow {
    /// The secret's org.
    pub org: OrgId,
    /// The secret's ID.
    pub id: Uuid,
    /// Its project's ID; `None` for an org-wide secret.
    pub project_id: Option<Uuid>,
    /// Its name.
    pub name: String,
    /// The version the value was sealed for.
    pub version: i32,
    /// The CEL rule over the run's event that must hold for the secret to
    /// be released; empty for none.
    pub rule: String,
    /// The published components (`hod/deploy`) whose steps alone get it:
    /// the seal (design/components.md, section 8). Empty for any step
    /// granted it.
    pub components: Vec<String>,
    /// The values those steps may give their components' inputs.
    pub pins: Pins,
    /// The value.
    pub sealed: Sealed,
}

/// A value to store.
#[derive(Debug, Clone)]
pub struct PutSecret {
    /// The project's ID; `None` for an org-wide secret.
    pub project_id: Option<Uuid>,
    /// The secret's name.
    pub name: String,
    /// The version the caller read: `None` to create the secret, `Some` to
    /// replace that version's value.
    pub expected: Option<i32>,
    /// The value, sealed for the next version ([`next_version`]).
    pub sealed: Sealed,
    /// A new rule; `None` keeps the current one (none, when creating).
    pub rule: Option<String>,
    /// New components it's sealed to; `None` keeps the current ones (none,
    /// when creating).
    pub components: Option<Vec<String>>,
    /// New input pins; `None` keeps the current ones (none, when creating).
    pub pins: Option<Pins>,
    /// Who sets it.
    pub by: String,
}

/// A sealed secret's input pins: an input's name to the values its steps
/// may give it (design/components.md, section 8).
pub type Pins = std::collections::BTreeMap<String, Vec<String>>;

/// Pins from their `jsonb` column. Ones that don't parse are an error, not
/// "no pins", which would let sealed steps set those inputs freely.
fn pins_from_db(text: &str) -> Result<Pins> {
    serde_json::from_str(text).map_err(|e| crate::Error::Corrupt(format!("secret pins: {e}")))
}

fn pins_to_db(pins: &Pins) -> String {
    serde_json::to_string(pins).unwrap_or_else(|_| "{}".into())
}

/// The version a value is sealed for, after `expected`.
pub fn next_version(expected: Option<i32>) -> i32 {
    expected.map_or(1, |v| v.saturating_add(1))
}

/// What [`Store::put_secret`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PutOutcome {
    /// It created the secret.
    Created,
    /// It replaced the secret's value.
    Replaced,
    /// The secret changed since the caller read it (or was created or
    /// deleted meanwhile): read again and retry.
    Conflict,
}

/// A release of a secret to a job, for the audit trail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    /// The job.
    pub job_id: Uuid,
    /// The job's attempt it was released to, from 1.
    pub attempt: i32,
    /// The step, by index in the job.
    pub step: i32,
    /// Where the secret was found: `None` for the org's.
    pub project_id: Option<Uuid>,
    /// The secret's name.
    pub secret_name: String,
    /// The version released.
    pub version: i32,
}

impl Store {
    /// The current version of a secret, if it exists.
    pub async fn secret_version(
        &self,
        org: OrgId,
        project_id: Option<Uuid>,
        name: &str,
    ) -> Result<Option<i32>> {
        Ok(sqlx::query_scalar!(
            "SELECT version FROM secrets
             WHERE org_id = $1 AND project_id IS NOT DISTINCT FROM $2 AND name = $3",
            org.0,
            project_id,
            name
        )
        .fetch_optional(&self.pool)
        .await?)
    }

    /// Creates a secret or replaces its value, if it is still at the
    /// version the caller read.
    pub async fn put_secret(&self, org: OrgId, p: PutSecret) -> Result<PutOutcome> {
        let version = next_version(p.expected);
        let Some(expected) = p.expected else {
            let id = sqlx::query_scalar!(
                r#"INSERT INTO secrets (org_id, project_id, name, rule, version, format, kek_id,
                                        wrapped_key, ciphertext, created_by, updated_by, components,
                                        pins)
                   VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $10, $11, $12::text::jsonb)
                   ON CONFLICT (org_id, project_id, name) DO NOTHING
                   RETURNING id"#,
                org.0,
                p.project_id,
                p.name,
                p.rule.unwrap_or_default(),
                version,
                p.sealed.format,
                p.sealed.kek_id,
                p.sealed.wrapped_key,
                p.sealed.ciphertext,
                p.by,
                &p.components.clone().unwrap_or_default(),
                pins_to_db(&p.pins.clone().unwrap_or_default())
            )
            .fetch_optional(&self.pool)
            .await?;
            return Ok(match id {
                Some(_) => PutOutcome::Created,
                None => PutOutcome::Conflict,
            });
        };
        let replaced = sqlx::query!(
            r#"UPDATE secrets
               SET version = $5, format = $6, kek_id = $7, wrapped_key = $8, ciphertext = $9,
                   rule = coalesce($10, rule), updated_by = $11, updated_at = hod_now(),
                   components = coalesce($12, components),
                   pins = coalesce($13::text::jsonb, pins)
               WHERE org_id = $1 AND project_id IS NOT DISTINCT FROM $2 AND name = $3
                 AND version = $4"#,
            org.0,
            p.project_id,
            p.name,
            expected,
            version,
            p.sealed.format,
            p.sealed.kek_id,
            p.sealed.wrapped_key,
            p.sealed.ciphertext,
            p.rule,
            p.by,
            p.components.as_deref(),
            p.pins.as_ref().map(pins_to_db)
        )
        .execute(&self.pool)
        .await?
        .rows_affected()
            == 1;
        Ok(if replaced {
            PutOutcome::Replaced
        } else {
            PutOutcome::Conflict
        })
    }

    /// Sets a secret's rule (empty for none), keeping its value. Returns
    /// whether it exists.
    pub async fn update_secret_rule(
        &self,
        org: OrgId,
        project_id: Option<Uuid>,
        name: &str,
        rule: &str,
        by: &str,
    ) -> Result<bool> {
        Ok(sqlx::query!(
            "UPDATE secrets SET rule = $4, updated_by = $5, updated_at = hod_now()
             WHERE org_id = $1 AND project_id IS NOT DISTINCT FROM $2 AND name = $3",
            org.0,
            project_id,
            name,
            rule,
            by
        )
        .execute(&self.pool)
        .await?
        .rows_affected()
            == 1)
    }

    /// Deletes a secret. Its releases stay in the audit trail. Returns
    /// whether it existed.
    pub async fn delete_secret(
        &self,
        org: OrgId,
        project_id: Option<Uuid>,
        name: &str,
    ) -> Result<bool> {
        Ok(sqlx::query!(
            "DELETE FROM secrets
             WHERE org_id = $1 AND project_id IS NOT DISTINCT FROM $2 AND name = $3",
            org.0,
            project_id,
            name
        )
        .execute(&self.pool)
        .await?
        .rows_affected()
            == 1)
    }

    /// One secret's metadata.
    pub async fn get_secret(
        &self,
        org: OrgId,
        project_id: Option<Uuid>,
        name: &str,
    ) -> Result<Option<Secret>> {
        let r = sqlx::query!(
            r#"SELECT s.id, s.project_id, p.name AS "project?", s.name, s.rule, s.components,
                      s.pins::text AS "pins!", s.version, s.created_by, s.updated_by, s.created_at, s.updated_at
               FROM secrets s
               LEFT JOIN projects p ON p.org_id = s.org_id AND p.id = s.project_id
               WHERE s.org_id = $1 AND s.project_id IS NOT DISTINCT FROM $2 AND s.name = $3"#,
            org.0,
            project_id,
            name
        )
        .fetch_optional(&self.pool)
        .await?;
        let Some(r) = r else {
            return Ok(None);
        };
        Ok(Some(Secret {
            id: r.id,
            project_id: r.project_id,
            project: r.project,
            name: r.name,
            rule: r.rule,
            components: r.components,
            pins: pins_from_db(&r.pins)?,
            version: r.version,
            created_by: r.created_by,
            updated_by: r.updated_by,
            created_at: r.created_at,
            updated_at: r.updated_at,
        }))
    }

    /// Secrets' metadata: the whole org's, or with `project` the ones a run
    /// of that project can see (its own and the org's). Org-wide first, then
    /// by project and name.
    pub async fn list_secrets(&self, org: OrgId, project: Option<Uuid>) -> Result<Vec<Secret>> {
        let rows = sqlx::query!(
            r#"SELECT s.id, s.project_id, p.name AS "project?", s.name, s.rule, s.components,
                      s.pins::text AS "pins!", s.version, s.created_by, s.updated_by, s.created_at, s.updated_at
               FROM secrets s
               LEFT JOIN projects p ON p.org_id = s.org_id AND p.id = s.project_id
               WHERE s.org_id = $1
                 AND ($2::uuid IS NULL OR s.project_id IS NULL OR s.project_id = $2)
               ORDER BY p.name NULLS FIRST, s.name"#,
            org.0,
            project
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|r| {
                Ok(Secret {
                    id: r.id,
                    project_id: r.project_id,
                    project: r.project,
                    name: r.name,
                    rule: r.rule,
                    components: r.components,
                    pins: pins_from_db(&r.pins)?,
                    version: r.version,
                    created_by: r.created_by,
                    updated_by: r.updated_by,
                    created_at: r.created_at,
                    updated_at: r.updated_at,
                })
            })
            .collect()
    }

    /// A secret's sealed value, to open.
    pub async fn sealed_secret(
        &self,
        org: OrgId,
        project_id: Option<Uuid>,
        name: &str,
    ) -> Result<Option<SealedRow>> {
        let r = sqlx::query!(
            r#"SELECT id, project_id, name, rule, components, pins::text AS "pins!", version, format,
                      kek_id, wrapped_key, ciphertext
               FROM secrets
               WHERE org_id = $1 AND project_id IS NOT DISTINCT FROM $2 AND name = $3"#,
            org.0,
            project_id,
            name
        )
        .fetch_optional(&self.pool)
        .await?;
        let Some(r) = r else {
            return Ok(None);
        };
        Ok(Some(SealedRow {
            org,
            id: r.id,
            project_id: r.project_id,
            name: r.name,
            rule: r.rule,
            components: r.components,
            pins: pins_from_db(&r.pins)?,
            version: r.version,
            sealed: Sealed {
                format: r.format,
                kek_id: r.kek_id,
                wrapped_key: r.wrapped_key,
                ciphertext: r.ciphertext,
            },
        }))
    }

    /// The secret a job of `project` gets for `name`: the project's own,
    /// or else the org-wide one (design/secrets.md, section 5).
    pub async fn find_secret(
        &self,
        org: OrgId,
        project_id: Uuid,
        name: &str,
    ) -> Result<Option<SealedRow>> {
        if let Some(row) = self.sealed_secret(org, Some(project_id), name).await? {
            return Ok(Some(row));
        }
        self.sealed_secret(org, None, name).await
    }

    /// How many secrets each key-encryption key wrapped, across orgs.
    pub async fn secret_kek_counts(&self) -> Result<Vec<(String, u64)>> {
        let rows = sqlx::query!(
            r#"SELECT kek_id, count(*) AS "n!" FROM secrets GROUP BY kek_id ORDER BY kek_id"#
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| (r.kek_id, crate::from_db(r.n)))
            .collect())
    }

    /// Up to `limit` sealed values whose data key isn't wrapped by `kek_id`,
    /// across orgs, after `after` in ID order: rotation's next batch.
    pub async fn secrets_not_under(
        &self,
        kek_id: &str,
        after: Option<(OrgId, Uuid)>,
        limit: u32,
    ) -> Result<Vec<SealedRow>> {
        let (after_org, after_id) = after.map_or((None, None), |(o, i)| (Some(o.0), Some(i)));
        let rows = sqlx::query!(
            "SELECT org_id, id, project_id, name, rule, version, format, kek_id, wrapped_key,
                    ciphertext
             FROM secrets
             WHERE kek_id <> $1
               AND ($2::uuid IS NULL OR (org_id, id) > ($2, $3::uuid))
             ORDER BY org_id, id
             LIMIT $4",
            kek_id,
            after_org,
            after_id,
            i64::from(limit)
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| SealedRow {
                org: OrgId(r.org_id),
                id: r.id,
                project_id: r.project_id,
                name: r.name,
                rule: r.rule,
                // Rotation rewraps keys; it never releases the value.
                components: Vec::new(),
                pins: Pins::new(),
                version: r.version,
                sealed: Sealed {
                    format: r.format,
                    kek_id: r.kek_id,
                    wrapped_key: r.wrapped_key,
                    ciphertext: r.ciphertext,
                },
            })
            .collect())
    }

    /// Replaces a data key's wrap, if the secret still holds the value it
    /// was read with (same version, same key). Returns whether it did.
    pub async fn rewrap_secret(
        &self,
        row: &SealedRow,
        kek_id: &str,
        wrapped_key: &[u8],
    ) -> Result<bool> {
        Ok(sqlx::query!(
            "UPDATE secrets SET kek_id = $5, wrapped_key = $6
             WHERE org_id = $1 AND id = $2 AND version = $3 AND kek_id = $4",
            row.org.0,
            row.id,
            row.version,
            row.sealed.kek_id,
            kek_id,
            wrapped_key
        )
        .execute(&self.pool)
        .await?
        .rows_affected()
            == 1)
    }

    /// Records that a secret was released to a job.
    pub async fn record_secret_release(&self, org: OrgId, r: &Release) -> Result<()> {
        sqlx::query!(
            "INSERT INTO secret_releases
                 (org_id, job_id, attempt, step, project_id, secret_name, version)
             VALUES ($1, $2, $3, $4, $5, $6, $7)",
            org.0,
            r.job_id,
            r.attempt,
            r.step,
            r.project_id,
            r.secret_name,
            r.version
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// A job's secret releases, in the order they were recorded.
    pub async fn secret_releases(&self, org: OrgId, job_id: Uuid) -> Result<Vec<Release>> {
        let rows = sqlx::query!(
            "SELECT job_id, attempt, step, project_id, secret_name, version FROM secret_releases
             WHERE org_id = $1 AND job_id = $2 ORDER BY id",
            org.0,
            job_id
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| Release {
                job_id: r.job_id,
                attempt: r.attempt,
                step: r.step,
                project_id: r.project_id,
                secret_name: r.secret_name,
                version: r.version,
            })
            .collect())
    }
}
