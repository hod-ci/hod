//! Invite links (design/auth.md, phase A4): an owner makes one with a role,
//! and whoever opens it, signed in, joins the org with that role. Stored
//! only as the hash of their `kiln_inv_` secret.

use kiln_auth::{Role, UserId};
use sqlx::types::time::OffsetDateTime;
use uuid::Uuid;

use crate::users::{AccessChange, announce_access};
use crate::{Error, OrgId, Result, Store};

/// An invite link, without its secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invite {
    /// Its ID.
    pub id: Uuid,
    /// The role it gives.
    pub role: Role,
    /// How many people may join with it.
    pub max_uses: u32,
    /// How many have.
    pub uses: u32,
    /// When it stops working.
    pub expires_at: OffsetDateTime,
    /// Who made it: `None` for the admin token, or a user since deleted.
    pub created_by: Option<UserId>,
    /// Their name.
    pub created_by_name: Option<String>,
    /// When it was made.
    pub created_at: OffsetDateTime,
    /// When it was revoked, if it was.
    pub revoked_at: Option<OffsetDateTime>,
}

/// A new invite link.
#[derive(Debug, Clone, Copy)]
pub struct NewInvite {
    /// The role it gives.
    pub role: Role,
    /// How many people may join with it.
    pub max_uses: u32,
    /// How many days it works.
    pub days: u32,
    /// Who makes it: `None` for the admin token.
    pub created_by: Option<UserId>,
}

/// What joining through an invite gave.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Accepted {
    /// The invite.
    pub invite: Uuid,
    /// The org joined.
    pub org: OrgId,
    /// Its name.
    pub org_name: String,
    /// The role the invite gives.
    pub invite_role: Role,
    /// The user's role there now: the invite's, or a higher one they had.
    pub role: Role,
}

fn role(s: &str) -> Result<Role> {
    s.parse()
        .map_err(|e: kiln_auth::UnknownRole| Error::Corrupt(e.to_string()))
}

fn count(n: u32) -> i32 {
    i32::try_from(n).unwrap_or(i32::MAX)
}

fn uncount(n: i32) -> u32 {
    u32::try_from(n).unwrap_or(0)
}

impl Store {
    /// Keeps a new invite link of `org` under `token_hash`.
    pub async fn create_invite(
        &self,
        org: OrgId,
        token_hash: &[u8],
        new: &NewInvite,
    ) -> Result<Invite> {
        let id = sqlx::query_scalar!(
            "INSERT INTO org_invites (org_id, token_hash, role, max_uses, expires_at, created_by)
             VALUES ($1, $2, $3, $4, kiln_now() + make_interval(days => $5), $6)
             RETURNING id",
            org.0,
            token_hash,
            new.role.as_str(),
            count(new.max_uses),
            count(new.days),
            new.created_by.map(UserId::as_uuid)
        )
        .fetch_one(&self.pool)
        .await?;
        self.invites(org, Some(id))
            .await?
            .pop()
            .ok_or_else(|| Error::Corrupt(format!("invite {id} vanished")))
    }

    /// The org's invite links, newest first, revoked and used-up ones
    /// included.
    pub async fn list_invites(&self, org: OrgId) -> Result<Vec<Invite>> {
        self.invites(org, None).await
    }

    async fn invites(&self, org: OrgId, id: Option<Uuid>) -> Result<Vec<Invite>> {
        let rows = sqlx::query!(
            r#"SELECT i.id, i.role, i.max_uses, i.uses, i.expires_at, i.created_by,
                      u.name AS "created_by_name?", i.created_at, i.revoked_at
               FROM org_invites i LEFT JOIN users u ON u.id = i.created_by
               WHERE i.org_id = $1 AND ($2::uuid IS NULL OR i.id = $2)
               ORDER BY i.id DESC"#,
            org.0,
            id
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|r| {
                Ok(Invite {
                    id: r.id,
                    role: role(&r.role)?,
                    max_uses: uncount(r.max_uses),
                    uses: uncount(r.uses),
                    expires_at: r.expires_at,
                    created_by: r.created_by.map(UserId::from_uuid),
                    created_by_name: r.created_by_name,
                    created_at: r.created_at,
                    revoked_at: r.revoked_at,
                })
            })
            .collect()
    }

    /// Revokes invite `id` of `org`. Whether it was live until now.
    pub async fn revoke_invite(&self, org: OrgId, id: Uuid) -> Result<bool> {
        let n = sqlx::query!(
            "UPDATE org_invites SET revoked_at = kiln_now()
             WHERE org_id = $1 AND id = $2 AND revoked_at IS NULL",
            org.0,
            id
        )
        .execute(&self.pool)
        .await?
        .rows_affected();
        Ok(n == 1)
    }

    /// Joins `user` to the org of the invite whose secret hashes to
    /// `token_hash`, using it once. `None` when there's no such invite, it
    /// is revoked, expired or used up, or the user is disabled: the caller
    /// says the same for all of them.
    ///
    /// A member keeps any higher role they had. A manual grant only rises;
    /// a membership the role rule gave becomes a manual grant of the
    /// invite's role, with the rule's role kept beside it, as
    /// [`Store::set_org_member`] does.
    pub async fn accept_invite(&self, token_hash: &[u8], user: UserId) -> Result<Option<Accepted>> {
        let mut tx = self.pool.begin().await?;
        let invite = sqlx::query!(
            "UPDATE org_invites i SET uses = uses + 1
             FROM users u
             WHERE i.token_hash = $1 AND u.id = $2 AND u.disabled_at IS NULL
               AND i.revoked_at IS NULL AND i.expires_at > kiln_now() AND i.uses < i.max_uses
             RETURNING i.org_id, i.id, i.role",
            token_hash,
            user.as_uuid()
        )
        .fetch_optional(&mut *tx)
        .await?;
        let Some(invite) = invite else {
            return Ok(None);
        };
        let r = sqlx::query!(
            r#"WITH m AS (
                   INSERT INTO org_members (org_id, user_id, role) VALUES ($1, $2, $3)
                   ON CONFLICT (org_id, user_id) DO UPDATE
                   SET role = CASE
                           WHEN org_members.source = 'manual'
                                AND array_position(ARRAY['viewer', 'member', 'owner'], org_members.role)
                                    > array_position(ARRAY['viewer', 'member', 'owner'], EXCLUDED.role)
                           THEN org_members.role
                           ELSE EXCLUDED.role END,
                       source = 'manual',
                       rule_role = CASE WHEN org_members.source = 'rule' THEN org_members.role
                                        ELSE org_members.rule_role END
                   RETURNING kiln_org_role(role, rule_role) AS role
               )
               SELECT m.role AS "role!", o.name FROM m, orgs o WHERE o.id = $1"#,
            invite.org_id,
            user.as_uuid(),
            invite.role
        )
        .fetch_one(&mut *tx)
        .await?;
        let org = OrgId(invite.org_id);
        announce_access(&mut *tx, &AccessChange::Org(org)).await?;
        tx.commit().await?;
        Ok(Some(Accepted {
            invite: invite.id,
            org,
            org_name: r.name,
            invite_role: role(&invite.role)?,
            role: role(&r.role)?,
        }))
    }
}
