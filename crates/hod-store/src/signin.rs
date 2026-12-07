//! Signing in through identity providers (design/auth.md, section 5):
//! sign-ins under way, finding or creating a user by `(issuer, subject)`,
//! the orgs' role rules and the memberships they write, and server admins
//! from config.

use std::time::Duration;

use hod_auth::{Role, UserId};
use sqlx::types::time::OffsetDateTime;
use uuid::Uuid;

use crate::users::{AccessChange, User, announce_access};
use crate::{Error, OrgId, Result, Store};

/// How long a sign-in may take, from leaving for the provider to coming
/// back.
pub const LOGIN_ATTEMPT_LIFETIME: Duration = Duration::from_secs(10 * 60);

/// A sign-in under way.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginAttempt {
    /// The provider's name in `/login/<name>`.
    pub provider: String,
    /// The PKCE verifier.
    pub pkce_verifier: String,
    /// The OIDC nonce.
    pub nonce: String,
    /// Where the browser goes after: a path on this server.
    pub return_to: String,
    /// The provider is asked to sign the user in again, for step-up.
    pub reauth: bool,
}

/// Who signed in, as the provider says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignedInIdentity<'a> {
    /// The OIDC issuer, or the GitHub App's web URL.
    pub issuer: &'a str,
    /// The provider's stable ID for them.
    pub subject: &'a str,
    /// Their login there, for display.
    pub login: &'a str,
    /// Their name, for display.
    pub name: &'a str,
    /// Their email, for display.
    pub email: Option<&'a str>,
    /// Config names this identity as a server admin.
    pub config_admin: bool,
}

/// An org with a role rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrgRule {
    /// The org.
    pub org: OrgId,
    /// Its name.
    pub name: String,
    /// The rule: CEL over `claims`.
    pub rule: String,
}

impl Store {
    /// Keeps a sign-in under way for [`LOGIN_ATTEMPT_LIFETIME`], under hashes
    /// of its OAuth `state` and of the browser's cookie.
    pub async fn create_login_attempt(
        &self,
        state_hash: &[u8],
        browser_hash: &[u8],
        attempt: &LoginAttempt,
    ) -> Result<()> {
        sqlx::query!(
            "INSERT INTO login_attempts
                 (state_hash, browser_hash, provider, pkce_verifier, nonce, return_to, reauth,
                  expires_at)
             VALUES ($1, $2, $3, $4, $5, $6, $8, hod_now() + make_interval(secs => $7))",
            state_hash,
            browser_hash,
            attempt.provider,
            attempt.pkce_verifier,
            attempt.nonce,
            attempt.return_to,
            LOGIN_ATTEMPT_LIFETIME.as_secs_f64(),
            attempt.reauth
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Uses up the sign-in with OAuth state `state_hash`: it and when it
    /// started, if it hadn't expired and was started by the browser whose cookie hashes to
    /// `browser_hash`. It works once, even when two callbacks race, and a
    /// callback from another browser uses it up too.
    pub async fn take_login_attempt(
        &self,
        state_hash: &[u8],
        browser_hash: &[u8],
    ) -> Result<Option<(LoginAttempt, OffsetDateTime)>> {
        let row = sqlx::query!(
            r#"DELETE FROM login_attempts WHERE state_hash = $1
               RETURNING expires_at > hod_now() AS "live!", browser_hash, provider,
                         pkce_verifier, nonce, return_to, reauth,
                         expires_at - make_interval(secs => $2) AS "started_at!""#,
            state_hash,
            LOGIN_ATTEMPT_LIFETIME.as_secs_f64()
        )
        .fetch_optional(&self.pool)
        .await?;
        Ok(row
            .filter(|r| r.live && r.browser_hash == browser_hash)
            .map(|r| {
                (
                    LoginAttempt {
                        provider: r.provider,
                        pkce_verifier: r.pkce_verifier,
                        nonce: r.nonce,
                        return_to: r.return_to,
                        reauth: r.reauth,
                    },
                    r.started_at,
                )
            }))
    }

    /// The user with identity `id`, created on first sign-in. Their name,
    /// email, login and config admin flag are brought up to date. A
    /// disabled user is returned as such: the caller refuses them.
    pub async fn sign_in_user(&self, id: &SignedInIdentity<'_>) -> Result<User> {
        // Two first sign-ins of one identity can race: the loser's insert
        // finds the winner's identity, and it tries again.
        for _ in 0..2 {
            let mut tx = self.pool.begin().await?;
            let found = sqlx::query_scalar!(
                "SELECT user_id FROM identities WHERE issuer = $1 AND subject = $2",
                id.issuer,
                id.subject
            )
            .fetch_optional(&mut *tx)
            .await?;
            let user = match found {
                Some(u) => u,
                None => {
                    let u = Uuid::now_v7();
                    sqlx::query!(
                        "INSERT INTO users (id, name, email) VALUES ($1, $2, $3)",
                        u,
                        id.name,
                        id.email
                    )
                    .execute(&mut *tx)
                    .await?;
                    let n = sqlx::query!(
                        "INSERT INTO identities (issuer, subject, user_id, login)
                         VALUES ($1, $2, $3, $4) ON CONFLICT DO NOTHING",
                        id.issuer,
                        id.subject,
                        u,
                        id.login
                    )
                    .execute(&mut *tx)
                    .await?
                    .rows_affected();
                    if n == 0 {
                        tx.rollback().await?;
                        continue;
                    }
                    u
                }
            };
            sqlx::query!(
                "UPDATE identities SET login = $3 WHERE issuer = $1 AND subject = $2",
                id.issuer,
                id.subject,
                id.login
            )
            .execute(&mut *tx)
            .await?;
            sqlx::query!(
                // Config only changes at a restart, which reconciles every
                // user's flag over all their identities: a sign-in with
                // another identity mustn't clear it.
                "UPDATE users SET name = $2, email = COALESCE($3, email),
                                  config_admin = config_admin OR $4,
                                  -- A disabled user's attempt isn't a sign-in.
                                  last_sign_in_at = CASE WHEN disabled_at IS NULL
                                                         THEN hod_now() ELSE last_sign_in_at END
                 WHERE id = $1",
                user,
                id.name,
                id.email,
                id.config_admin
            )
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            return self
                .user(UserId::from_uuid(user))
                .await?
                .ok_or_else(|| Error::Corrupt(format!("user {user} vanished at sign-in")));
        }
        Err(Error::Corrupt(format!(
            "identity {}|{} is being created and deleted at once",
            id.issuer, id.subject
        )))
    }

    /// The user who linked the identity `subject` at `issuer`, if any. A
    /// trailing slash on the issuer doesn't matter: forges' OIDC issuers
    /// are their web URLs, with one or without.
    pub async fn user_by_identity(&self, issuer: &str, subject: &str) -> Result<Option<UserId>> {
        let issuer = issuer.trim_end_matches('/');
        Ok(sqlx::query_scalar!(
            "SELECT user_id FROM identities
             WHERE issuer IN ($1, $1 || '/') AND subject = $2
             ORDER BY created_at LIMIT 1",
            issuer,
            subject
        )
        .fetch_optional(&self.pool)
        .await?
        .map(UserId::from_uuid))
    }

    /// The Hod user behind run `run` of `org`, if known.
    pub async fn run_actor_user(&self, org: OrgId, run: Uuid) -> Result<Option<UserId>> {
        Ok(sqlx::query_scalar!(
            "SELECT actor_user_id FROM runs WHERE org_id = $1 AND id = $2",
            org.0,
            run
        )
        .fetch_optional(&self.pool)
        .await?
        .flatten()
        .map(UserId::from_uuid))
    }

    /// Makes exactly the users with one of `admins`' identities (issuer,
    /// subject) config admins. How many users changed.
    pub async fn reconcile_config_admins(&self, admins: &[(String, String)]) -> Result<u64> {
        let (issuers, subjects): (Vec<String>, Vec<String>) = admins.iter().cloned().unzip();
        Ok(sqlx::query!(
            "WITH want AS (
                 SELECT DISTINCT i.user_id FROM identities i
                 JOIN unnest($1::text[], $2::text[]) AS a(issuer, subject)
                   ON a.issuer = i.issuer AND a.subject = i.subject
             )
             UPDATE users u SET config_admin = (u.id IN (SELECT user_id FROM want))
             WHERE u.config_admin <> (u.id IN (SELECT user_id FROM want))",
            &issuers,
            &subjects
        )
        .execute(&self.pool)
        .await?
        .rows_affected())
    }

    /// Disables or enables `user`. A disabled user is treated as signed out
    /// everywhere and can't sign in: the streams their sessions and
    /// personal tokens opened end. Whether the user exists.
    pub async fn set_user_disabled(&self, user: UserId, disabled: bool) -> Result<bool> {
        let mut tx = self.pool.begin().await?;
        let found = sqlx::query!(
            "UPDATE users SET disabled_at = CASE WHEN $2 THEN COALESCE(disabled_at, hod_now()) END
             WHERE id = $1",
            user.as_uuid(),
            disabled
        )
        .execute(&mut *tx)
        .await?
        .rows_affected()
            == 1;
        if found && disabled {
            end_user_streams(&mut tx, user).await?;
        }
        tx.commit().await?;
        Ok(found)
    }

    /// Makes `user` a server admin through the API, or not. Taking it away
    /// ends the streams their sessions and tokens opened, so they are
    /// checked again. Whether the user exists.
    pub async fn set_user_server_admin(&self, user: UserId, admin: bool) -> Result<bool> {
        let mut tx = self.pool.begin().await?;
        let was = sqlx::query_scalar!(
            "UPDATE users u SET server_admin = $2 FROM users old
             WHERE u.id = $1 AND old.id = u.id RETURNING old.server_admin",
            user.as_uuid(),
            admin
        )
        .fetch_optional(&mut *tx)
        .await?;
        if was == Some(true) && !admin {
            end_user_streams(&mut tx, user).await?;
        }
        tx.commit().await?;
        Ok(was.is_some())
    }

    /// The orgs `user` has a role in, by name, with that role.
    pub async fn user_orgs(&self, user: UserId) -> Result<Vec<(String, Role)>> {
        let rows = sqlx::query!(
            r#"SELECT o.name, hod_org_role(m.role, m.rule_role) AS "role!"
               FROM org_members m JOIN orgs o ON o.id = m.org_id
               WHERE m.user_id = $1 ORDER BY o.name"#,
            user.as_uuid()
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|r| Ok((r.name, crate::parse_role(&r.role)?)))
            .collect()
    }

    /// The orgs that have a role rule.
    pub async fn orgs_with_rules(&self) -> Result<Vec<OrgRule>> {
        let rows = sqlx::query!(
            r#"SELECT id, name, role_rule AS "role_rule!" FROM orgs
               WHERE role_rule IS NOT NULL ORDER BY name"#
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| OrgRule {
                org: OrgId(r.id),
                name: r.name,
                rule: r.role_rule,
            })
            .collect())
    }

    /// An org's role rule, if it has one.
    pub async fn role_rule(&self, org: OrgId) -> Result<Option<String>> {
        Ok(
            sqlx::query_scalar!("SELECT role_rule FROM orgs WHERE id = $1", org.0)
                .fetch_one(&self.pool)
                .await?,
        )
    }

    /// Sets or (with `None`) removes an org's role rule. Removing it leaves
    /// the memberships it wrote: the next sign-ins don't change them. Either
    /// way the org has had a rule, so [`Store::seed_role_rule`] leaves it be.
    pub async fn set_role_rule(&self, org: OrgId, rule: Option<&str>) -> Result<()> {
        sqlx::query!(
            "UPDATE orgs SET role_rule = $2, role_rule_set_at = hod_now() WHERE id = $1",
            org.0,
            rule
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Whether an org's role rule was ever set or removed.
    pub async fn role_rule_ever_set(&self, org: OrgId) -> Result<bool> {
        Ok(sqlx::query_scalar!(
            r#"SELECT role_rule_set_at IS NOT NULL AS "set!" FROM orgs WHERE id = $1"#,
            org.0
        )
        .fetch_one(&self.pool)
        .await?)
    }

    /// Sets `rule` as the org's role rule if it has never had one (design/
    /// auth.md, section 5, the default rule from GitHub), and records that
    /// Hod did. Whether it did.
    pub async fn seed_role_rule(&self, org: OrgId, rule: &str) -> Result<bool> {
        let mut tx = self.pool.begin().await?;
        let seeded = sqlx::query!(
            "UPDATE orgs SET role_rule = $2, role_rule_set_at = hod_now()
             WHERE id = $1 AND role_rule_set_at IS NULL",
            org.0,
            rule
        )
        .execute(&mut *tx)
        .await?
        .rows_affected()
            == 1;
        if seeded {
            let details = serde_json::json!({ "role_rule": rule, "seeded": true });
            sqlx::query!(
                "INSERT INTO audit_events (org_id, id, actor_kind, action, target, details)
                 VALUES ($1, $2, 'server', 'OrgSettings', 'settings', $3::text::jsonb)",
                org.0,
                Uuid::now_v7(),
                details.to_string()
            )
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(seeded)
    }

    /// Writes what `org`'s role rule gave `user` at sign-in: `role`, or no
    /// role. Only ever changes what the rule gave: a manual grant stays,
    /// and the member gets the higher of the two. Removing the org's last
    /// owner is refused ([`Error::LastOwner`]). Whether anything changed.
    pub async fn set_rule_role(
        &self,
        org: OrgId,
        user: UserId,
        role: Option<Role>,
    ) -> Result<bool> {
        let mut tx = self.pool.begin().await?;
        let current = sqlx::query!(
            "SELECT role, source, rule_role FROM org_members
             WHERE org_id = $1 AND user_id = $2 FOR UPDATE",
            org.0,
            user.as_uuid()
        )
        .fetch_optional(&mut *tx)
        .await?;
        let role = role.map(Role::as_str);
        let changed = match current {
            None => match role {
                None => false,
                Some(r) => {
                    sqlx::query!(
                        "INSERT INTO org_members (org_id, user_id, role, source)
                         VALUES ($1, $2, $3, 'rule')",
                        org.0,
                        user.as_uuid(),
                        r
                    )
                    .execute(&mut *tx)
                    .await?;
                    true
                }
            },
            Some(m) if m.source == "rule" => match role {
                Some(r) if r == m.role => false,
                Some(r) => {
                    if r != "owner" && m.role == "owner" {
                        crate::users::last_owner_check(&mut tx, org, user).await?;
                    }
                    sqlx::query!(
                        "UPDATE org_members SET role = $3 WHERE org_id = $1 AND user_id = $2",
                        org.0,
                        user.as_uuid(),
                        r
                    )
                    .execute(&mut *tx)
                    .await?;
                    true
                }
                None => {
                    crate::users::last_owner_check(&mut tx, org, user).await?;
                    sqlx::query!(
                        "DELETE FROM org_members WHERE org_id = $1 AND user_id = $2",
                        org.0,
                        user.as_uuid()
                    )
                    .execute(&mut *tx)
                    .await?;
                    true
                }
            },
            Some(m) => {
                if m.rule_role.as_deref() == role {
                    false
                } else {
                    if m.rule_role.as_deref() == Some("owner") && m.role != "owner" {
                        crate::users::last_owner_check(&mut tx, org, user).await?;
                    }
                    sqlx::query!(
                        "UPDATE org_members SET rule_role = $3 WHERE org_id = $1 AND user_id = $2",
                        org.0,
                        user.as_uuid(),
                        role
                    )
                    .execute(&mut *tx)
                    .await?;
                    true
                }
            }
        };
        if changed {
            announce_access(&mut *tx, &AccessChange::Org(org)).await?;
        }
        tx.commit().await?;
        Ok(changed)
    }
}

/// Ends the streams `user`'s sessions and personal tokens opened, when
/// `tx` commits: they are checked again (disabled, or no longer an admin).
async fn end_user_streams(tx: &mut sqlx::PgConnection, user: UserId) -> Result<()> {
    let hashes = sqlx::query_scalar!(
        r#"SELECT token_hash AS "hash!" FROM ui_sessions WHERE user_id = $1
                   UNION ALL
                   SELECT token_hash FROM personal_tokens WHERE user_id = $1"#,
        user.as_uuid()
    )
    .fetch_all(&mut *tx)
    .await?;
    for hash in hashes {
        announce_access(&mut *tx, &AccessChange::Session(hash)).await?;
    }
    Ok(())
}
