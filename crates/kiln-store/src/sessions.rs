//! The web UI's sessions and the one-time codes that start them
//! (design/rest-api.md, section 7). Not org data. A session is either
//! the admin token's or a user's (design/auth.md, section 2). Tokens
//! and codes are stored only as hashes; an admin session records a hash of
//! the admin token that made it, so it ends when the token changes. A
//! user's session ends when the user is disabled or deleted.

use std::time::Duration;

use kiln_auth::UserId;

use sqlx::types::time::OffsetDateTime;

use crate::users::{AccessChange, announce_access};
use crate::{Result, Store};

/// A live session ([`Store::live_session`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveSession {
    /// The user's, or `None` for the admin token's.
    pub owner: Option<UserId>,
    /// When it ends however much it is used.
    pub expires_at: OffsetDateTime,
    /// When its user last proved who they are: to the provider, or with a
    /// login code or the admin token (step-up, design/auth.md section 6).
    pub authenticated_at: OffsetDateTime,
    /// The provider it signed in through, if one.
    pub provider: Option<String>,
}

/// Whose a session is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionOwner<'a> {
    /// Signed in with the admin token whose fingerprint this is.
    Admin(&'a [u8]),
    /// A user's.
    User(UserId),
}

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
    /// Keeps a login code for [`LOGIN_CODE_LIFETIME`], made while the
    /// admin token was `admin`, by `user` (or by the admin token itself).
    /// A user's code signs the browser in as that user.
    pub async fn create_login_code(
        &self,
        code_hash: &[u8],
        admin: &[u8],
        user: Option<UserId>,
    ) -> Result<()> {
        sqlx::query!(
            "INSERT INTO ui_login_codes (code_hash, admin, user_id, expires_at)
             VALUES ($1, $2, $3, kiln_now() + make_interval(secs => $4))",
            code_hash,
            admin,
            user.map(UserId::as_uuid),
            LOGIN_CODE_LIFETIME.as_secs_f64()
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Uses up a login code: who made it (`Some(None)` for the admin
    /// token, `Some(Some(user))` for a user), if it existed, hadn't expired
    /// and was made with the admin token `admin`. A code works once, even
    /// when two requests race with it.
    pub async fn use_login_code(
        &self,
        code_hash: &[u8],
        admin: &[u8],
    ) -> Result<Option<Option<UserId>>> {
        let row = sqlx::query!(
            "DELETE FROM ui_login_codes WHERE code_hash = $1
             RETURNING expires_at > kiln_now() AS \"live!\", admin, user_id",
            code_hash
        )
        .fetch_optional(&self.pool)
        .await?;
        Ok(row
            .filter(|r| r.live && r.admin == admin)
            .map(|r| r.user_id.map(UserId::from_uuid)))
    }

    /// Starts a session for `owner`, signed in through `provider` if one.
    /// `authenticated_at` is when the provider says the user last proved
    /// who they are (OIDC's `auth_time`), for step-up; without it, or if
    /// it's in the future, now.
    pub async fn create_session(
        &self,
        token_hash: &[u8],
        owner: SessionOwner<'_>,
        provider: Option<&str>,
        authenticated_at: Option<OffsetDateTime>,
        limits: SessionLimits,
    ) -> Result<()> {
        let (admin, user) = match owner {
            SessionOwner::Admin(a) => (Some(a), None),
            SessionOwner::User(u) => (None, Some(u.as_uuid())),
        };
        sqlx::query!(
            "INSERT INTO ui_sessions
                 (token_hash, admin, user_id, expires_at, authenticated_at, provider)
             VALUES ($1, $2, $3, kiln_now() + make_interval(secs => $4),
                     LEAST(COALESCE($6, kiln_now()), kiln_now()), $5)",
            token_hash,
            admin,
            user,
            limits.max.as_secs_f64(),
            provider,
            authenticated_at
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Keeps the claims of the sign-in that made session `token_hash`, so
    /// its user can try a role rule on them (design/auth.md, phase A4).
    /// They go with the session.
    pub async fn set_session_claims(
        &self,
        token_hash: &[u8],
        claims: &serde_json::Value,
    ) -> Result<()> {
        sqlx::query!(
            "UPDATE ui_sessions SET claims = $2::text::jsonb WHERE token_hash = $1",
            token_hash,
            claims.to_string()
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// The claims of the sign-in that made session `token_hash`, if it was
    /// made by signing in through a provider.
    pub async fn session_claims(&self, token_hash: &[u8]) -> Result<Option<serde_json::Value>> {
        let claims = sqlx::query_scalar!(
            r#"SELECT claims::text AS "claims!" FROM ui_sessions
               WHERE token_hash = $1 AND claims IS NOT NULL"#,
            token_hash
        )
        .fetch_optional(&self.pool)
        .await?;
        claims
            .map(|c| serde_json::from_str(&c).map_err(|e| crate::Error::Corrupt(e.to_string())))
            .transpose()
    }

    /// The live session whose token hashes to `token_hash`, if there is
    /// one: not past its end and used within `limits.idle`, and either made
    /// with the admin token `admin` (owner `None`) or a user's whose
    /// account isn't disabled (owner `Some(user)`). Marks it used, writing
    /// that at most once a minute.
    pub async fn live_session(
        &self,
        token_hash: &[u8],
        admin: &[u8],
        limits: SessionLimits,
    ) -> Result<Option<LiveSession>> {
        let row = sqlx::query!(
            r#"WITH s AS (
                   SELECT s.token_hash, s.user_id, s.expires_at, s.provider,
                          COALESCE(s.authenticated_at, s.created_at) AS authenticated_at,
                          s.last_used_at < kiln_now() - interval '1 minute' AS stale
                   FROM ui_sessions s LEFT JOIN users u ON u.id = s.user_id
                   WHERE s.token_hash = $1
                     AND (s.admin = $2 OR (s.user_id IS NOT NULL AND u.disabled_at IS NULL))
                     AND s.expires_at > kiln_now()
                     AND s.last_used_at > kiln_now() - make_interval(secs => $3)
               ), touched AS (
                   UPDATE ui_sessions SET last_used_at = kiln_now()
                   WHERE token_hash IN (SELECT token_hash FROM s WHERE stale)
               )
               SELECT user_id, expires_at AS "expires_at!", provider,
                      authenticated_at AS "authenticated_at!"
               FROM s"#,
            token_hash,
            admin,
            limits.idle.as_secs_f64()
        )
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|r| LiveSession {
            owner: r.user_id.map(UserId::from_uuid),
            expires_at: r.expires_at,
            authenticated_at: r.authenticated_at,
            provider: r.provider,
        }))
    }

    /// Ends a session, announcing it on
    /// [`ACCESS_CHANNEL`](crate::users::ACCESS_CHANNEL) so its open streams
    /// end. Whether there was one.
    pub async fn delete_session(&self, token_hash: &[u8]) -> Result<bool> {
        let mut tx = self.pool.begin().await?;
        let n = sqlx::query!("DELETE FROM ui_sessions WHERE token_hash = $1", token_hash)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        if n == 1 {
            let change = AccessChange::Session(token_hash.to_vec());
            announce_access(&mut *tx, &change).await?;
        }
        tx.commit().await?;
        Ok(n == 1)
    }

    /// Deletes ended sessions, expired login codes, sign-ins that
    /// expired, and expired personal tokens and their `kiln login` codes. Sessions of an old
    /// admin token, or of a disabled user, go when they would have expired
    /// anyway.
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
        sqlx::query!("DELETE FROM login_attempts WHERE expires_at < kiln_now()")
            .execute(&self.pool)
            .await?;
        self.delete_expired_tokens().await
    }
}
