//! Personal `kiln_pat_` tokens and the one-time codes `kiln login` trades for
//! them (design/auth.md, section 6). Tokens are stored only as hashes. A
//! token belongs to an org membership: leaving the org deletes it.

use kiln_auth::{TokenRole, UserId};
use sqlx::types::time::OffsetDateTime;
use uuid::Uuid;

use crate::users::{AccessChange, announce_access};
use crate::{Error, OrgId, Result, Store};

/// How long a `kiln login` code works.
pub const CLI_CODE_LIFETIME: std::time::Duration = std::time::Duration::from_secs(60);

/// A personal token, without its secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersonalToken {
    /// Its ID.
    pub id: Uuid,
    /// The org it works in.
    pub org: OrgId,
    /// Whose it is.
    pub user: UserId,
    /// The user's name, for owners listing everyone's.
    pub user_name: String,
    /// What it is for, as its user named it.
    pub name: String,
    /// The most it may do.
    pub role: TokenRole,
    /// When it was made.
    pub created_at: OffsetDateTime,
    /// When it stops working.
    pub expires_at: OffsetDateTime,
    /// When it was last used, to the minute.
    pub last_used_at: Option<OffsetDateTime>,
}

/// A live token, as a request presenting it is authenticated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TokenAuth {
    /// Its ID.
    pub id: Uuid,
    /// The org it works in.
    pub org: OrgId,
    /// Whose it is.
    pub user: UserId,
    /// The most it may do.
    pub role: TokenRole,
    /// When it stops working.
    pub expires_at: OffsetDateTime,
}

/// A new token.
#[derive(Debug, Clone, Copy)]
pub struct NewToken<'a> {
    /// The org it works in.
    pub org: OrgId,
    /// Whose it is: a member of `org`.
    pub user: UserId,
    /// What it is for.
    pub name: &'a str,
    /// The most it may do.
    pub role: TokenRole,
    /// How many days it lasts.
    pub days: u32,
}

/// A token the user approved for `kiln login`, until the CLI trades the
/// code for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliCode {
    /// The org it will work in.
    pub org: OrgId,
    /// Whose it will be.
    pub user: UserId,
    /// What it is for.
    pub name: String,
    /// The most it will do.
    pub role: TokenRole,
    /// How many days it will last.
    pub days: u32,
    /// The CLI's PKCE challenge: base64url SHA-256 of its verifier.
    pub pkce_challenge: String,
}

fn token_role(s: &str) -> Result<TokenRole> {
    s.parse()
        .map_err(|e: kiln_auth::UnknownRole| Error::Corrupt(e.to_string()))
}

fn days(d: u32) -> i32 {
    i32::try_from(d).unwrap_or(i32::MAX)
}

/// The constraint a token or code breaks when its user isn't a member.
fn not_member(e: &sqlx::Error) -> bool {
    matches!(e, sqlx::Error::Database(d)
        if d.constraint().is_some_and(|c| c.ends_with("_org_id_user_id_fkey")))
}

impl Store {
    /// Keeps a new token under `token_hash`. Refuses ([`Error::NotMember`])
    /// a user who isn't a member of the org.
    pub async fn create_token(&self, token_hash: &[u8], t: &NewToken<'_>) -> Result<TokenAuth> {
        let r = sqlx::query!(
            "INSERT INTO personal_tokens (org_id, user_id, name, role, token_hash, expires_at)
             VALUES ($1, $2, $3, $4, $5, kiln_now() + make_interval(days => $6))
             RETURNING id, expires_at",
            t.org.0,
            t.user.as_uuid(),
            t.name,
            t.role.as_str(),
            token_hash,
            days(t.days)
        )
        .fetch_one(&self.pool)
        .await;
        let r = match r {
            Err(e) if not_member(&e) => return Err(Error::NotMember),
            r => r?,
        };
        Ok(TokenAuth {
            id: r.id,
            org: t.org,
            user: t.user,
            role: t.role,
            expires_at: r.expires_at,
        })
    }

    /// The live token whose hash is `token_hash`: not expired, and its user
    /// not disabled. Marks it used, writing that at most once a minute.
    pub async fn token_auth(&self, token_hash: &[u8]) -> Result<Option<TokenAuth>> {
        let row = sqlx::query!(
            r#"WITH t AS (
                   SELECT t.id, t.org_id, t.user_id, t.role, t.expires_at,
                          t.last_used_at IS NULL
                              OR t.last_used_at < kiln_now() - interval '1 minute' AS stale
                   FROM personal_tokens t JOIN users u ON u.id = t.user_id
                   WHERE t.token_hash = $1
                     AND t.expires_at > kiln_now()
                     AND u.disabled_at IS NULL
               ), touched AS (
                   UPDATE personal_tokens SET last_used_at = kiln_now()
                   WHERE token_hash = $1 AND EXISTS (SELECT 1 FROM t WHERE stale)
               )
               SELECT id AS "id!", org_id AS "org_id!", user_id AS "user_id!", role AS "role!",
                      expires_at AS "expires_at!"
               FROM t"#,
            token_hash
        )
        .fetch_optional(&self.pool)
        .await?;
        row.map(|r| {
            Ok(TokenAuth {
                id: r.id,
                org: OrgId(r.org_id),
                user: UserId::from_uuid(r.user_id),
                role: token_role(&r.role)?,
                expires_at: r.expires_at,
            })
        })
        .transpose()
    }

    /// The org's tokens, newest first: `user`'s only, or everyone's.
    /// Expired tokens are listed until they are cleaned up.
    pub async fn list_tokens(
        &self,
        org: OrgId,
        user: Option<UserId>,
    ) -> Result<Vec<PersonalToken>> {
        let rows = sqlx::query!(
            "SELECT t.id, t.user_id, u.name AS user_name, t.name, t.role, t.created_at,
                    t.expires_at, t.last_used_at
             FROM personal_tokens t JOIN users u ON u.id = t.user_id
             WHERE t.org_id = $1 AND ($2::uuid IS NULL OR t.user_id = $2)
             ORDER BY t.id DESC",
            org.0,
            user.map(UserId::as_uuid)
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|r| {
                Ok(PersonalToken {
                    id: r.id,
                    org,
                    user: UserId::from_uuid(r.user_id),
                    user_name: r.user_name,
                    name: r.name,
                    role: token_role(&r.role)?,
                    created_at: r.created_at,
                    expires_at: r.expires_at,
                    last_used_at: r.last_used_at,
                })
            })
            .collect()
    }

    /// `user`'s tokens in every org they belong to, newest first, with
    /// each org's name.
    pub async fn list_user_tokens(&self, user: UserId) -> Result<Vec<(String, PersonalToken)>> {
        let rows = sqlx::query!(
            "SELECT t.id, t.org_id, o.name AS org_name, u.name AS user_name, t.name, t.role,
                    t.created_at, t.expires_at, t.last_used_at
             FROM personal_tokens t
                  JOIN users u ON u.id = t.user_id
                  JOIN orgs o ON o.id = t.org_id
             WHERE t.user_id = $1
             ORDER BY t.id DESC",
            user.as_uuid()
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|r| {
                Ok((
                    r.org_name,
                    PersonalToken {
                        id: r.id,
                        org: OrgId(r.org_id),
                        user,
                        user_name: r.user_name,
                        name: r.name,
                        role: token_role(&r.role)?,
                        created_at: r.created_at,
                        expires_at: r.expires_at,
                        last_used_at: r.last_used_at,
                    },
                ))
            })
            .collect()
    }

    /// Token `id` of `org`, if `user` (when given) owns it.
    pub async fn token(
        &self,
        org: OrgId,
        id: Uuid,
        user: Option<UserId>,
    ) -> Result<Option<PersonalToken>> {
        let tokens = self.list_tokens(org, user).await?;
        Ok(tokens.into_iter().find(|t| t.id == id))
    }

    /// Revokes token `id` of `org`, if `user` (when given) owns it, and
    /// ends the streams it opened. Whether there was one.
    pub async fn revoke_token(&self, org: OrgId, id: Uuid, user: Option<UserId>) -> Result<bool> {
        let mut tx = self.pool.begin().await?;
        let hash = sqlx::query_scalar!(
            "DELETE FROM personal_tokens
             WHERE org_id = $1 AND id = $2 AND ($3::uuid IS NULL OR user_id = $3)
             RETURNING token_hash",
            org.0,
            id,
            user.map(UserId::as_uuid)
        )
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(hash) = &hash {
            announce_access(&mut *tx, &AccessChange::Session(hash.clone())).await?;
        }
        tx.commit().await?;
        Ok(hash.is_some())
    }

    /// The name of org `org`.
    pub async fn org_name(&self, org: OrgId) -> Result<String> {
        Ok(
            sqlx::query_scalar!("SELECT name FROM orgs WHERE id = $1", org.0)
                .fetch_one(&self.pool)
                .await?,
        )
    }

    /// The longest a token in `org` may last, in days.
    pub async fn token_max_days(&self, org: OrgId) -> Result<u32> {
        let d = sqlx::query_scalar!("SELECT token_max_days FROM orgs WHERE id = $1", org.0)
            .fetch_one(&self.pool)
            .await?;
        Ok(u32::try_from(d).unwrap_or(1))
    }

    /// Sets the longest a token in `org` may last. Tokens made before keep
    /// their expiry.
    pub async fn set_token_max_days(&self, org: OrgId, max: u32) -> Result<()> {
        sqlx::query!(
            "UPDATE orgs SET token_max_days = $2 WHERE id = $1",
            org.0,
            days(max)
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Keeps an approved `kiln login` code for [`CLI_CODE_LIFETIME`].
    pub async fn create_cli_code(&self, code_hash: &[u8], c: &CliCode) -> Result<()> {
        let r = sqlx::query!(
            "INSERT INTO cli_codes
                 (code_hash, org_id, user_id, name, role, days, pkce_challenge, expires_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, kiln_now() + make_interval(secs => $8))",
            code_hash,
            c.org.0,
            c.user.as_uuid(),
            c.name,
            c.role.as_str(),
            days(c.days),
            c.pkce_challenge,
            CLI_CODE_LIFETIME.as_secs_f64()
        )
        .execute(&self.pool)
        .await;
        match r {
            Err(e) if not_member(&e) => Err(Error::NotMember),
            r => r.map(|_| ()).map_err(Error::from),
        }
    }

    /// Uses up a `kiln login` code: what was approved, if it existed and
    /// hadn't expired. It works once, even when two requests race.
    pub async fn take_cli_code(&self, code_hash: &[u8]) -> Result<Option<CliCode>> {
        let row = sqlx::query!(
            r#"DELETE FROM cli_codes WHERE code_hash = $1
               RETURNING expires_at > kiln_now() AS "live!", org_id, user_id, name, role, days,
                         pkce_challenge"#,
            code_hash
        )
        .fetch_optional(&self.pool)
        .await?;
        row.filter(|r| r.live)
            .map(|r| {
                Ok(CliCode {
                    org: OrgId(r.org_id),
                    user: UserId::from_uuid(r.user_id),
                    name: r.name,
                    role: token_role(&r.role)?,
                    days: u32::try_from(r.days).unwrap_or(1),
                    pkce_challenge: r.pkce_challenge,
                })
            })
            .transpose()
    }

    /// Deletes expired tokens and `kiln login` codes.
    pub async fn delete_expired_tokens(&self) -> Result<()> {
        sqlx::query!("DELETE FROM personal_tokens WHERE expires_at < kiln_now()")
            .execute(&self.pool)
            .await?;
        sqlx::query!("DELETE FROM cli_codes WHERE expires_at < kiln_now()")
            .execute(&self.pool)
            .await?;
        Ok(())
    }
}
