//! Users and their roles in orgs and projects (design/auth.md,
//! section 2; ADR-0020). Users are server-wide; org and project memberships
//! are org data. The store keeps what was granted; `kiln_auth::authorize`
//! decides what that allows.

use kiln_auth::{Grants, ProjectRole, Role, UserId};
use sqlx::types::time::OffsetDateTime;
use uuid::Uuid;

use crate::{Error, OrgId, Result, Store};

/// The `LISTEN` channel on which a change to who may see what is
/// announced: `org <org ID>` when an org's memberships, its default
/// project role or a project's visibility changed, `session <hex token
/// hash>` when a session ended. Open streams of that org or session end,
/// and their clients reconnect and are checked again.
pub const ACCESS_CHANNEL: &str = "kiln_access";

/// What a [`ACCESS_CHANNEL`] payload announces.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AccessChange {
    /// Access to the org's projects changed.
    Org(OrgId),
    /// The session with this token hash ended.
    Session(Vec<u8>),
}

/// Parses a [`ACCESS_CHANNEL`] payload.
pub fn parse_access_change(payload: &str) -> Option<AccessChange> {
    match payload.split_once(' ')? {
        ("org", id) => Some(AccessChange::Org(OrgId(id.parse().ok()?))),
        ("session", hash) => Some(AccessChange::Session(hex::decode(hash).ok()?)),
        _ => None,
    }
}

/// Announces `change` on [`ACCESS_CHANNEL`], when `e`'s transaction (if
/// any) commits.
pub(crate) async fn announce_access<'e>(
    e: impl sqlx::PgExecutor<'e>,
    change: &AccessChange,
) -> Result<()> {
    let payload = match change {
        AccessChange::Org(org) => format!("org {}", org.0),
        AccessChange::Session(hash) => format!("session {}", hex::encode(hash)),
    };
    sqlx::query!("SELECT pg_notify($1, $2)", ACCESS_CHANNEL, payload)
        .execute(e)
        .await?;
    Ok(())
}

/// A user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct User {
    /// User ID.
    pub id: UserId,
    /// Display name.
    pub name: String,
    /// Email, for display only.
    pub email: Option<String>,
    /// May do anything in every org: granted through the API.
    pub server_admin: bool,
    /// May do anything in every org because config names one of the
    /// user's identities (`[auth] server_admins`).
    pub config_admin: bool,
    /// Treated as signed out everywhere.
    pub disabled: bool,
    /// When the user was created.
    pub created_at: OffsetDateTime,
    /// When the user last signed in through a provider.
    pub last_sign_in_at: Option<OffsetDateTime>,
}

/// One of a user's identities at a provider, for display.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    /// The provider's issuer: its OIDC issuer URL, or GitHub's web URL.
    pub issuer: String,
    /// The user's login there, if the provider gives one.
    pub login: String,
}

impl User {
    /// Whether the user is a server admin, by the API or by config, and
    /// not disabled.
    pub fn is_server_admin(&self) -> bool {
        (self.server_admin || self.config_admin) && !self.disabled
    }
}

/// A user's membership of an org.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrgMember {
    /// The user.
    pub user: UserId,
    /// The user's name.
    pub name: String,
    /// The user's role in the org.
    pub role: Role,
    /// `manual` (granted by a person) or `rule` (by the org's role rule).
    pub source: String,
    /// The role the rule gives a member who also has a manual grant; they
    /// get the higher of the two.
    pub rule_role: Option<Role>,
    /// When the membership was created.
    pub created_at: OffsetDateTime,
    /// The user's email, for display.
    pub email: Option<String>,
    /// When the user last signed in through a provider.
    pub last_sign_in_at: Option<OffsetDateTime>,
    /// The user's identities.
    pub identities: Vec<Identity>,
}

/// A member's own role on a project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectMember {
    /// The user.
    pub user: UserId,
    /// The user's name.
    pub name: String,
    /// The role granted on the project.
    pub role: ProjectRole,
    /// The user's identities.
    pub identities: Vec<Identity>,
}

fn role(s: &str) -> Result<Role> {
    s.parse()
        .map_err(|e: kiln_auth::UnknownRole| Error::Corrupt(e.to_string()))
}

fn project_role(s: &str) -> Result<ProjectRole> {
    s.parse()
        .map_err(|e: kiln_auth::UnknownRole| Error::Corrupt(e.to_string()))
}

impl Store {
    /// Creates a user.
    pub async fn create_user(
        &self,
        name: &str,
        email: Option<&str>,
        server_admin: bool,
    ) -> Result<User> {
        let r = sqlx::query!(
            "INSERT INTO users (id, name, email, server_admin) VALUES ($1, $2, $3, $4)
             RETURNING id, name, email, server_admin, config_admin,
                       disabled_at IS NOT NULL AS \"disabled!\",
                       created_at, last_sign_in_at",
            Uuid::now_v7(),
            name,
            email,
            server_admin
        )
        .fetch_one(&self.pool)
        .await?;
        Ok(User {
            id: UserId::from_uuid(r.id),
            name: r.name,
            email: r.email,
            server_admin: r.server_admin,
            config_admin: r.config_admin,
            disabled: r.disabled,
            created_at: r.created_at,
            last_sign_in_at: r.last_sign_in_at,
        })
    }

    /// A user, if it exists.
    pub async fn user(&self, id: UserId) -> Result<Option<User>> {
        let r = sqlx::query!(
            "SELECT id, name, email, server_admin, config_admin,
                       disabled_at IS NOT NULL AS \"disabled!\",
                    created_at, last_sign_in_at
             FROM users WHERE id = $1",
            id.as_uuid()
        )
        .fetch_optional(&self.pool)
        .await?;
        Ok(r.map(|r| User {
            id: UserId::from_uuid(r.id),
            name: r.name,
            email: r.email,
            server_admin: r.server_admin,
            config_admin: r.config_admin,
            disabled: r.disabled,
            created_at: r.created_at,
            last_sign_in_at: r.last_sign_in_at,
        }))
    }

    /// Every user, oldest first.
    pub async fn list_users(&self) -> Result<Vec<User>> {
        let rows = sqlx::query!(
            "SELECT id, name, email, server_admin, config_admin,
                       disabled_at IS NOT NULL AS \"disabled!\",
                    created_at, last_sign_in_at
             FROM users ORDER BY id"
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| User {
                id: UserId::from_uuid(r.id),
                name: r.name,
                email: r.email,
                server_admin: r.server_admin,
                config_admin: r.config_admin,
                disabled: r.disabled,
                created_at: r.created_at,
                last_sign_in_at: r.last_sign_in_at,
            })
            .collect())
    }

    /// Gives `user` the role `role` in `org`, as a manual grant. Refuses
    /// ([`Error::LastOwner`]) to demote the org's last owner, and
    /// ([`Error::NoSuchUser`]) a user that doesn't exist.
    pub async fn set_org_member(&self, org: OrgId, user: UserId, role: Role) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        // An owner by the org's role rule stays one whatever the manual
        // grant is: the member gets the higher of the two.
        let rule_owner = sqlx::query_scalar!(
            r#"SELECT (source = 'rule' AND role = 'owner')
                      OR COALESCE(rule_role = 'owner', false) AS "owner!"
               FROM org_members WHERE org_id = $1 AND user_id = $2"#,
            org.0,
            user.as_uuid()
        )
        .fetch_optional(&mut *tx)
        .await?
        .unwrap_or(false);
        if role != Role::Owner && !rule_owner {
            last_owner_check(&mut tx, org, user).await?;
        }
        let r = sqlx::query!(
            "INSERT INTO org_members (org_id, user_id, role) VALUES ($1, $2, $3)
             ON CONFLICT (org_id, user_id) DO UPDATE
             SET role = EXCLUDED.role, source = 'manual',
                 -- A role the rule gave stays, as the rule's.
                 rule_role = CASE WHEN org_members.source = 'rule' THEN org_members.role
                                  ELSE org_members.rule_role END",
            org.0,
            user.as_uuid(),
            role.as_str()
        )
        .execute(&mut *tx)
        .await;
        match r {
            Err(sqlx::Error::Database(e)) if e.constraint() == Some("org_members_user_id_fkey") => {
                return Err(Error::NoSuchUser);
            }
            r => r?,
        };
        announce_access(&mut *tx, &AccessChange::Org(org)).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Removes `user` from `org`, and with it their project roles there.
    /// Whether they were a member. Refuses ([`Error::LastOwner`]) to remove
    /// the org's last owner.
    pub async fn remove_org_member(&self, org: OrgId, user: UserId) -> Result<bool> {
        let mut tx = self.pool.begin().await?;
        last_owner_check(&mut tx, org, user).await?;
        let n = sqlx::query!(
            "DELETE FROM org_members WHERE org_id = $1 AND user_id = $2",
            org.0,
            user.as_uuid()
        )
        .execute(&mut *tx)
        .await?
        .rows_affected();
        announce_access(&mut *tx, &AccessChange::Org(org)).await?;
        tx.commit().await?;
        Ok(n == 1)
    }

    /// An org's members, by name.
    pub async fn org_members(&self, org: OrgId) -> Result<Vec<OrgMember>> {
        let rows = sqlx::query!(
            "SELECT m.user_id, u.name, kiln_org_role(m.role, m.rule_role) AS \"role!\", m.source,
                    m.rule_role, m.created_at, u.email, u.last_sign_in_at
             FROM org_members m JOIN users u ON u.id = m.user_id
             WHERE m.org_id = $1 ORDER BY u.name, m.user_id",
            org.0
        )
        .fetch_all(&self.pool)
        .await?;
        let ids: Vec<Uuid> = rows.iter().map(|r| r.user_id).collect();
        let mut identities = self.identities(&ids).await?;
        rows.into_iter()
            .map(|r| {
                Ok(OrgMember {
                    user: UserId::from_uuid(r.user_id),
                    name: r.name,
                    role: role(&r.role)?,
                    source: r.source,
                    rule_role: r.rule_role.as_deref().map(role).transpose()?,
                    created_at: r.created_at,
                    email: r.email,
                    last_sign_in_at: r.last_sign_in_at,
                    identities: identities.remove(&r.user_id).unwrap_or_default(),
                })
            })
            .collect()
    }

    /// Gives org member `user` the role `role` on project `project`. Refuses
    /// ([`Error::NotMember`]) a user who isn't a member of the org.
    pub async fn set_project_member(
        &self,
        org: OrgId,
        project: Uuid,
        user: UserId,
        role: ProjectRole,
    ) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        let r = sqlx::query!(
            "INSERT INTO project_members (org_id, project_id, user_id, role) VALUES ($1, $2, $3, $4)
             ON CONFLICT (org_id, project_id, user_id) DO UPDATE SET role = EXCLUDED.role",
            org.0,
            project,
            user.as_uuid(),
            role.as_str()
        )
        .execute(&mut *tx)
        .await;
        match r {
            Err(sqlx::Error::Database(e))
                if e.constraint() == Some("project_members_org_id_user_id_fkey") =>
            {
                return Err(Error::NotMember);
            }
            r => r?,
        };
        announce_access(&mut *tx, &AccessChange::Org(org)).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Takes `user`'s own role on `project` away. Whether they had one.
    pub async fn remove_project_member(
        &self,
        org: OrgId,
        project: Uuid,
        user: UserId,
    ) -> Result<bool> {
        let mut tx = self.pool.begin().await?;
        let n = sqlx::query!(
            "DELETE FROM project_members WHERE org_id = $1 AND project_id = $2 AND user_id = $3",
            org.0,
            project,
            user.as_uuid()
        )
        .execute(&mut *tx)
        .await?
        .rows_affected();
        announce_access(&mut *tx, &AccessChange::Org(org)).await?;
        tx.commit().await?;
        Ok(n == 1)
    }

    /// The roles granted on a project, by name.
    pub async fn project_members(&self, org: OrgId, project: Uuid) -> Result<Vec<ProjectMember>> {
        let rows = sqlx::query!(
            "SELECT m.user_id, u.name, m.role
             FROM project_members m JOIN users u ON u.id = m.user_id
             WHERE m.org_id = $1 AND m.project_id = $2 ORDER BY u.name, m.user_id",
            org.0,
            project
        )
        .fetch_all(&self.pool)
        .await?;
        let ids: Vec<Uuid> = rows.iter().map(|r| r.user_id).collect();
        let mut identities = self.identities(&ids).await?;
        rows.into_iter()
            .map(|r| {
                Ok(ProjectMember {
                    user: UserId::from_uuid(r.user_id),
                    name: r.name,
                    role: project_role(&r.role)?,
                    identities: identities.remove(&r.user_id).unwrap_or_default(),
                })
            })
            .collect()
    }

    /// The identities of `users`, oldest first for each.
    pub async fn identities(
        &self,
        users: &[Uuid],
    ) -> Result<std::collections::HashMap<Uuid, Vec<Identity>>> {
        let rows = sqlx::query!(
            "SELECT user_id, issuer, login FROM identities
             WHERE user_id = ANY($1) ORDER BY user_id, created_at",
            users
        )
        .fetch_all(&self.pool)
        .await?;
        let mut out = std::collections::HashMap::<Uuid, Vec<Identity>>::new();
        for r in rows {
            out.entry(r.user_id).or_default().push(Identity {
                issuer: r.issuer,
                login: r.login,
            });
        }
        Ok(out)
    }

    /// Makes a project public, or private again.
    pub async fn set_project_public(&self, org: OrgId, project: Uuid, public: bool) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        sqlx::query!(
            "UPDATE projects SET public = $3 WHERE org_id = $1 AND id = $2",
            org.0,
            project,
            public
        )
        .execute(&mut *tx)
        .await?;
        announce_access(&mut *tx, &AccessChange::Org(org)).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Sets the project role every member of `org` gets.
    pub async fn set_default_project_role(&self, org: OrgId, role: ProjectRole) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        sqlx::query!(
            "UPDATE orgs SET default_project_role = $2 WHERE id = $1",
            org.0,
            role.as_str()
        )
        .execute(&mut *tx)
        .await?;
        announce_access(&mut *tx, &AccessChange::Org(org)).await?;
        tx.commit().await?;
        Ok(())
    }

    /// The project role every member of `org` gets.
    pub async fn default_project_role(&self, org: OrgId) -> Result<ProjectRole> {
        let r = sqlx::query_scalar!("SELECT default_project_role FROM orgs WHERE id = $1", org.0)
            .fetch_one(&self.pool)
            .await?;
        project_role(&r)
    }

    /// What `user` (or nobody, for an anonymous caller) was granted in
    /// `org`, on `project` when one is given. Without a project, `public`
    /// says whether any project of the org is public. A disabled user's
    /// server-admin flag doesn't count.
    pub async fn grants(
        &self,
        org: OrgId,
        project: Option<Uuid>,
        user: Option<UserId>,
    ) -> Result<Grants> {
        let user = user.map(UserId::as_uuid);
        let r = sqlx::query!(
            r#"SELECT o.default_project_role,
                      (SELECT kiln_org_role(role, rule_role) FROM org_members
                       WHERE org_id = $1 AND user_id = $3) AS org_role,
                      (SELECT role FROM project_members
                       WHERE org_id = $1 AND project_id = $2 AND user_id = $3) AS project_role,
                      CASE WHEN $2::uuid IS NULL
                           THEN EXISTS (SELECT 1 FROM projects WHERE org_id = $1 AND public)
                           ELSE COALESCE((SELECT public FROM projects WHERE org_id = $1 AND id = $2),
                                         false)
                      END AS "public!",
                      COALESCE((SELECT server_admin OR config_admin FROM users
                                WHERE id = $3 AND disabled_at IS NULL), false) AS "server_admin!"
               FROM orgs o WHERE o.id = $1"#,
            org.0,
            project,
            user
        )
        .fetch_one(&self.pool)
        .await?;
        Ok(Grants {
            server_admin: r.server_admin,
            org_role: r.org_role.as_deref().map(role).transpose()?,
            org_default: project_role(&r.default_project_role)?,
            project_role: r.project_role.as_deref().map(project_role).transpose()?,
            public: r.public,
        })
    }

    /// The projects of `org` on which `user` has a role of their own.
    pub async fn user_project_roles(
        &self,
        org: OrgId,
        user: UserId,
    ) -> Result<std::collections::HashMap<Uuid, ProjectRole>> {
        let rows = sqlx::query!(
            "SELECT project_id, role FROM project_members WHERE org_id = $1 AND user_id = $2",
            org.0,
            user.as_uuid()
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|r| Ok((r.project_id, project_role(&r.role)?)))
            .collect()
    }

    /// The IDs of an org's public projects.
    pub async fn public_projects(&self, org: OrgId) -> Result<Vec<Uuid>> {
        Ok(sqlx::query_scalar!(
            "SELECT id FROM projects WHERE org_id = $1 AND public ORDER BY id",
            org.0
        )
        .fetch_all(&self.pool)
        .await?)
    }
}

/// Fails with [`Error::LastOwner`] if `user` is the only owner of `org`.
/// Locks the org's owner rows, so two changes can't each leave the other
/// as the last owner and remove it.
pub(crate) async fn last_owner_check(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    org: OrgId,
    user: UserId,
) -> Result<()> {
    let owners = sqlx::query_scalar!(
        "SELECT user_id FROM org_members
         WHERE org_id = $1 AND kiln_org_role(role, rule_role) = 'owner' FOR UPDATE",
        org.0
    )
    .fetch_all(&mut **tx)
    .await?;
    if owners == [user.as_uuid()] {
        return Err(Error::LastOwner);
    }
    Ok(())
}
