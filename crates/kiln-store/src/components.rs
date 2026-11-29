//! Published components (docs/design/components.md, section 8): each org's
//! policy, the components the server fetched for it, whose signatures it
//! accepted on them, and which digest each locked version's tag named.

use time::OffsetDateTime;

use crate::{OrgId, Result, Store};

/// A fetched component.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Artifact {
    /// Its registry host and path.
    pub repository: String,
    /// The files layer's digest: the blob under `components/<hex>`.
    pub files_digest: String,
    /// The files layer's size.
    pub files_size: i64,
    /// When the server first fetched it.
    pub first_seen: OffsetDateTime,
}

/// An accepted signature.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verification {
    /// Who signed it, as the lock records it.
    pub signer: String,
    /// When it was signed, if the signature proved a time.
    pub signed_at: Option<OffsetDateTime>,
}

impl Store {
    /// Replaces `org`'s policy from the server's config (JSON).
    pub async fn set_component_policy(&self, org: OrgId, policy: &str) -> Result<()> {
        sqlx::query!(
            r#"INSERT INTO component_policies (org_id, source, policy)
               VALUES ($1, 'config', $2)
               ON CONFLICT (org_id, source) DO UPDATE SET policy = EXCLUDED.policy, updated_at = kiln_now()"#,
            org.0,
            policy
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// `org`'s policy (JSON): the API's if it set one, else the config's.
    pub async fn component_policy(&self, org: OrgId) -> Result<Option<String>> {
        Ok(sqlx::query_scalar!(
            r#"SELECT policy FROM component_policies WHERE org_id = $1
               ORDER BY source = 'api' DESC LIMIT 1"#,
            org.0
        )
        .fetch_optional(&self.pool)
        .await?)
    }

    /// The fetched component with manifest digest `digest`.
    pub async fn component_artifact(&self, org: OrgId, digest: &str) -> Result<Option<Artifact>> {
        Ok(sqlx::query_as!(
            Artifact,
            r#"SELECT repository, files_digest, files_size, first_seen
               FROM component_artifacts WHERE org_id = $1 AND digest = $2"#,
            org.0,
            digest
        )
        .fetch_optional(&self.pool)
        .await?)
    }

    /// Records a fetched component, once; returns it as stored (a
    /// concurrent fetch's row wins).
    pub async fn put_component_artifact(
        &self,
        org: OrgId,
        digest: &str,
        repository: &str,
        files_digest: &str,
        files_size: i64,
    ) -> Result<Artifact> {
        sqlx::query!(
            r#"INSERT INTO component_artifacts (org_id, digest, repository, files_digest, files_size)
               VALUES ($1, $2, $3, $4, $5) ON CONFLICT (org_id, digest) DO NOTHING"#,
            org.0,
            digest,
            repository,
            files_digest,
            files_size
        )
        .execute(&self.pool)
        .await?;
        self.component_artifact(org, digest)
            .await?
            .ok_or_else(|| crate::Error::Corrupt(format!("component {digest} wasn't stored")))
    }

    /// Whose signature `org` accepted on `digest`.
    pub async fn component_verification(
        &self,
        org: OrgId,
        digest: &str,
    ) -> Result<Option<Verification>> {
        Ok(sqlx::query_as!(
            Verification,
            r#"SELECT signer, signed_at FROM component_verifications
               WHERE org_id = $1 AND digest = $2"#,
            org.0,
            digest
        )
        .fetch_optional(&self.pool)
        .await?)
    }

    /// Records the signature `org` accepted on `digest`.
    pub async fn put_component_verification(
        &self,
        org: OrgId,
        digest: &str,
        v: &Verification,
    ) -> Result<()> {
        sqlx::query!(
            r#"INSERT INTO component_verifications (org_id, digest, signer, signed_at)
               VALUES ($1, $2, $3, $4)
               ON CONFLICT (org_id, digest) DO UPDATE
               SET signer = EXCLUDED.signer, signed_at = EXCLUDED.signed_at, verified_at = kiln_now()"#,
            org.0,
            digest,
            v.signer,
            v.signed_at
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// The digest `repository`'s tag for `version` named when `org` first
    /// checked it.
    pub async fn component_tag(
        &self,
        org: OrgId,
        repository: &str,
        version: &str,
    ) -> Result<Option<String>> {
        Ok(sqlx::query_scalar!(
            r#"SELECT digest FROM component_tags
               WHERE org_id = $1 AND repository = $2 AND version = $3"#,
            org.0,
            repository,
            version
        )
        .fetch_optional(&self.pool)
        .await?)
    }

    /// Records that `repository`'s tag for `version` names `digest`, once;
    /// returns the digest as stored (a concurrent check's row wins).
    pub async fn put_component_tag(
        &self,
        org: OrgId,
        repository: &str,
        version: &str,
        digest: &str,
    ) -> Result<String> {
        sqlx::query!(
            r#"INSERT INTO component_tags (org_id, repository, version, digest)
               VALUES ($1, $2, $3, $4) ON CONFLICT DO NOTHING"#,
            org.0,
            repository,
            version,
            digest
        )
        .execute(&self.pool)
        .await?;
        self.component_tag(org, repository, version)
            .await?
            .ok_or_else(|| crate::Error::Corrupt(format!("{repository} {version} wasn't stored")))
    }
}
