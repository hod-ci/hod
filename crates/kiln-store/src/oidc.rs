//! The server's OIDC signing keys (docs/design/secrets.md, phase S6;
//! ADR-0019). Rows only: private keys arrive sealed by the server's keyring
//! ([`Sealed`]) and leave sealed.
//!
//! A key is published (in the JWKS) from when it is created until it
//! retires, and signs from when it activates. Times are the database's
//! (`kiln_now()`), so tests move them with the clock.

use std::time::Duration;

use sqlx::types::time::OffsetDateTime;

use uuid::Uuid;

use crate::secrets::Sealed;
use crate::{OrgId, Result, Store};

/// A signing key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OidcKey {
    /// Its RFC 7638 thumbprint, the JWT's `kid`.
    pub kid: String,
    /// The public key, DER-encoded PKCS#1 RSAPublicKey.
    pub public_der: Vec<u8>,
    /// The private key, sealed.
    pub sealed: Sealed,
    /// When it was created, and published.
    pub created_at: OffsetDateTime,
    /// When it starts to sign.
    pub activates_at: OffsetDateTime,
    /// When it leaves the JWKS; `None` while it is the newest key.
    pub retires_at: Option<OffsetDateTime>,
}

/// A key to store.
#[derive(Debug, Clone)]
pub struct NewOidcKey {
    /// Its RFC 7638 thumbprint.
    pub kid: String,
    /// The public key, DER-encoded PKCS#1 RSAPublicKey.
    pub public_der: Vec<u8>,
    /// The private key, sealed for `kid`.
    pub sealed: Sealed,
}

/// A token signed for a step: the audit trail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdentityRelease {
    /// The job.
    pub job_id: Uuid,
    /// The job's attempt.
    pub attempt: i32,
    /// The step, by index in the job.
    pub step: i32,
    /// The grant's name.
    pub name: String,
    /// The token's audience.
    pub audience: String,
    /// The token's `jti`.
    pub jti: Uuid,
    /// The key that signed it.
    pub kid: String,
    /// When it was signed.
    pub issued_at: OffsetDateTime,
    /// When it expires.
    pub expires_at: OffsetDateTime,
}

/// Serialises creating and rotating keys across servers.
const KEYS_LOCK: &str = "kiln-oidc-keys";

impl Store {
    /// The keys that haven't retired, oldest first: the JWKS, and the
    /// keys a token may be signed with.
    pub async fn oidc_keys(&self) -> Result<Vec<OidcKey>> {
        let rows = sqlx::query!(
            "SELECT kid, public_der, format, kek_id, wrapped_key, ciphertext, created_at,
                    activates_at, retires_at
             FROM oidc_keys
             WHERE retires_at IS NULL OR retires_at > kiln_now()
             ORDER BY activates_at, created_at, kid"
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| OidcKey {
                kid: r.kid,
                public_der: r.public_der,
                sealed: Sealed {
                    format: r.format,
                    kek_id: r.kek_id,
                    wrapped_key: r.wrapped_key,
                    ciphertext: r.ciphertext,
                },
                created_at: r.created_at,
                activates_at: r.activates_at,
                retires_at: r.retires_at,
            })
            .collect())
    }

    /// Stores `key`, signing at once, if no key is live: the first key of a
    /// new server. Returns whether it did. Servers starting together store
    /// one key between them.
    pub async fn add_first_oidc_key(&self, key: &NewOidcKey) -> Result<bool> {
        let mut tx = self.pool.begin().await?;
        sqlx::query!(
            "SELECT pg_advisory_xact_lock(hashtextextended($1, 0))",
            KEYS_LOCK
        )
        .execute(&mut *tx)
        .await?;
        let live: i64 = sqlx::query_scalar!(
            r#"SELECT count(*) AS "n!" FROM oidc_keys
               WHERE retires_at IS NULL OR retires_at > kiln_now()"#
        )
        .fetch_one(&mut *tx)
        .await?;
        if live > 0 {
            return Ok(false);
        }
        sqlx::query!(
            "INSERT INTO oidc_keys (kid, public_der, format, kek_id, wrapped_key, ciphertext,
                                    activates_at)
             VALUES ($1, $2, $3, $4, $5, $6, kiln_now())",
            key.kid,
            key.public_der,
            key.sealed.format,
            key.sealed.kek_id,
            key.sealed.wrapped_key,
            key.sealed.ciphertext,
        )
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(true)
    }

    /// Adds `key`, signing after `activate_in`, and retires every other key
    /// `retire_after` once it activates. Keys retired before now are
    /// deleted. With both zero (a leaked key), the new key signs at once
    /// and the others leave the JWKS now.
    pub async fn rotate_oidc_key(
        &self,
        key: &NewOidcKey,
        activate_in: Duration,
        retire_after: Duration,
    ) -> Result<()> {
        let activate_in = crate::runners::interval(activate_in);
        let retire_after = crate::runners::interval(retire_after);
        let mut tx = self.pool.begin().await?;
        sqlx::query!(
            "SELECT pg_advisory_xact_lock(hashtextextended($1, 0))",
            KEYS_LOCK
        )
        .execute(&mut *tx)
        .await?;
        sqlx::query!("DELETE FROM oidc_keys WHERE retires_at <= kiln_now()")
            .execute(&mut *tx)
            .await?;
        sqlx::query!(
            "UPDATE oidc_keys
             SET retires_at = least(coalesce(retires_at, 'infinity'),
                                    kiln_now() + $1::interval + $2::interval)",
            activate_in,
            retire_after
        )
        .execute(&mut *tx)
        .await?;
        sqlx::query!(
            "INSERT INTO oidc_keys (kid, public_der, format, kek_id, wrapped_key, ciphertext,
                                    activates_at)
             VALUES ($1, $2, $3, $4, $5, $6, kiln_now() + $7::interval)",
            key.kid,
            key.public_der,
            key.sealed.format,
            key.sealed.kek_id,
            key.sealed.wrapped_key,
            key.sealed.ciphertext,
            activate_in,
        )
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// How many signing keys each key-encryption key wrapped.
    pub async fn oidc_kek_counts(&self) -> Result<Vec<(String, u64)>> {
        let rows = sqlx::query!(
            r#"SELECT kek_id, count(*) AS "n!" FROM oidc_keys GROUP BY kek_id ORDER BY kek_id"#
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| (r.kek_id, crate::from_db(r.n)))
            .collect())
    }

    /// Replaces a signing key's wrap, if it is still wrapped by the key it
    /// was read with. Returns whether it did.
    pub async fn rewrap_oidc_key(
        &self,
        kid: &str,
        old_kek_id: &str,
        kek_id: &str,
        wrapped_key: &[u8],
    ) -> Result<bool> {
        Ok(sqlx::query!(
            "UPDATE oidc_keys SET kek_id = $3, wrapped_key = $4 WHERE kid = $1 AND kek_id = $2",
            kid,
            old_kek_id,
            kek_id,
            wrapped_key
        )
        .execute(&self.pool)
        .await?
        .rows_affected()
            == 1)
    }

    /// Every signing key, retired ones included: what rotating the KEK
    /// rewraps.
    pub async fn all_oidc_keys(&self) -> Result<Vec<OidcKey>> {
        let rows = sqlx::query!(
            "SELECT kid, public_der, format, kek_id, wrapped_key, ciphertext, created_at,
                    activates_at, retires_at
             FROM oidc_keys ORDER BY activates_at, kid"
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| OidcKey {
                kid: r.kid,
                public_der: r.public_der,
                sealed: Sealed {
                    format: r.format,
                    kek_id: r.kek_id,
                    wrapped_key: r.wrapped_key,
                    ciphertext: r.ciphertext,
                },
                created_at: r.created_at,
                activates_at: r.activates_at,
                retires_at: r.retires_at,
            })
            .collect())
    }

    /// Records a token signed for a step.
    pub async fn record_identity_release(&self, org: OrgId, r: &IdentityRelease) -> Result<()> {
        sqlx::query!(
            "INSERT INTO identity_releases
                 (org_id, job_id, attempt, step, name, audience, jti, kid, issued_at, expires_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
            org.0,
            r.job_id,
            r.attempt,
            r.step,
            r.name,
            r.audience,
            r.jti,
            r.kid,
            r.issued_at,
            r.expires_at
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// A job's signed tokens, in the order they were signed.
    pub async fn identity_releases(
        &self,
        org: OrgId,
        job_id: Uuid,
    ) -> Result<Vec<IdentityRelease>> {
        let rows = sqlx::query!(
            "SELECT job_id, attempt, step, name, audience, jti, kid, issued_at, expires_at
             FROM identity_releases WHERE org_id = $1 AND job_id = $2 ORDER BY id",
            org.0,
            job_id
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| IdentityRelease {
                job_id: r.job_id,
                attempt: r.attempt,
                step: r.step,
                name: r.name,
                audience: r.audience,
                jti: r.jti,
                kid: r.kid,
                issued_at: r.issued_at,
                expires_at: r.expires_at,
            })
            .collect())
    }
}
