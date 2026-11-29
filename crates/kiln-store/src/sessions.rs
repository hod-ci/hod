//! The web UI's sessions and the one-time codes that start them
//! (docs/design/rest-api.md, section 7). Not org data: a session is the
//! admin's, like the admin token. Tokens and codes are stored only as
//! hashes; `admin` is a hash of the admin token that made them, so a
//! session ends when the token changes.

use std::time::Duration;

use crate::{Result, Store};

/// How long sessions last.
#[derive(Debug, Clone, Copy)]
pub struct SessionLimits {
    /// Ends a session nobody used for this long.
    pub idle: Duration,
    /// Ends every session this long after it started.
    pub max: Duration,
}

impl Default for SessionLimits {
    /// Grafana's defaults: 7 days unused, 30 days in all.
    fn default() -> Self {
        SessionLimits {
            idle: Duration::from_secs(7 * 24 * 3600),
            max: Duration::from_secs(30 * 24 * 3600),
        }
    }
}

/// How long a login code works.
pub const LOGIN_CODE_LIFETIME: Duration = Duration::from_secs(60);

impl Store {
    /// Keeps a login code for [`LOGIN_CODE_LIFETIME`].
    pub async fn create_login_code(&self, code_hash: &[u8], admin: &[u8]) -> Result<()> {
        sqlx::query!(
            "INSERT INTO ui_login_codes (code_hash, admin, expires_at)
             VALUES ($1, $2, kiln_now() + make_interval(secs => $3))",
            code_hash,
            admin,
            LOGIN_CODE_LIFETIME.as_secs_f64()
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Uses up a login code: whether it existed, hadn't expired and was
    /// made with the admin token `admin`. A code works once, even when two
    /// requests race with it.
    pub async fn use_login_code(&self, code_hash: &[u8], admin: &[u8]) -> Result<bool> {
        let row = sqlx::query!(
            "DELETE FROM ui_login_codes WHERE code_hash = $1
             RETURNING expires_at > kiln_now() AS \"live!\", admin",
            code_hash
        )
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.is_some_and(|r| r.live && r.admin == admin))
    }

    /// Starts a session signed in by the admin token `admin`.
    pub async fn create_session(
        &self,
        token_hash: &[u8],
        admin: &[u8],
        limits: SessionLimits,
    ) -> Result<()> {
        sqlx::query!(
            "INSERT INTO ui_sessions (token_hash, admin, expires_at)
             VALUES ($1, $2, kiln_now() + make_interval(secs => $3))",
            token_hash,
            admin,
            limits.max.as_secs_f64()
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Whether the session whose token hashes to `token_hash` is live: not
    /// past its end, used within `limits.idle`, and made with the admin
    /// token `admin`. Marks it used, writing that at most once a minute.
    pub async fn session_is_live(
        &self,
        token_hash: &[u8],
        admin: &[u8],
        limits: SessionLimits,
    ) -> Result<bool> {
        let row = sqlx::query!(
            r#"WITH s AS (
                   SELECT token_hash,
                          last_used_at < kiln_now() - interval '1 minute' AS stale
                   FROM ui_sessions
                   WHERE token_hash = $1 AND admin = $2
                     AND expires_at > kiln_now()
                     AND last_used_at > kiln_now() - make_interval(secs => $3)
               ), touched AS (
                   UPDATE ui_sessions SET last_used_at = kiln_now()
                   WHERE token_hash IN (SELECT token_hash FROM s WHERE stale)
               )
               SELECT 1 AS "found!" FROM s"#,
            token_hash,
            admin,
            limits.idle.as_secs_f64()
        )
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.is_some())
    }

    /// Ends a session. Whether there was one.
    pub async fn delete_session(&self, token_hash: &[u8]) -> Result<bool> {
        let n = sqlx::query!("DELETE FROM ui_sessions WHERE token_hash = $1", token_hash)
            .execute(&self.pool)
            .await?
            .rows_affected();
        Ok(n == 1)
    }

    /// Deletes ended sessions and expired login codes. Sessions of an old
    /// admin token go when they would have expired anyway.
    pub async fn delete_expired_sessions(&self, limits: SessionLimits) -> Result<()> {
        sqlx::query!(
            "DELETE FROM ui_sessions
             WHERE expires_at < kiln_now()
                OR last_used_at < kiln_now() - make_interval(secs => $1)",
            limits.idle.as_secs_f64()
        )
        .execute(&self.pool)
        .await?;
        sqlx::query!("DELETE FROM ui_login_codes WHERE expires_at < kiln_now()")
            .execute(&self.pool)
            .await?;
        Ok(())
    }
}
