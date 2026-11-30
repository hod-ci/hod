//! The audit log (docs/design/auth.md, section 2): who changed what in an
//! org. Org data. Rows name their target rather than reference it, so they
//! outlive it.

use kiln_auth::UserId;
use sqlx::types::time::OffsetDateTime;
use uuid::Uuid;

use crate::{OrgId, Result, Store};

/// Who did something.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuditActor {
    /// The admin token, or a session it signed in.
    AdminToken,
    /// A user.
    User(UserId),
}

/// An event to record.
#[derive(Debug, Clone)]
pub struct NewAuditEvent<'a> {
    /// Who did it.
    pub actor: AuditActor,
    /// What they did: a `kiln_auth::Action` name.
    pub action: &'a str,
    /// What they did it to, such as `app/runs/12`.
    pub target: String,
    /// More about it, as a JSON object.
    pub details: serde_json::Value,
}

/// A recorded event.
#[derive(Debug, Clone, PartialEq)]
pub struct AuditEvent {
    /// Event ID; later events have greater IDs.
    pub id: Uuid,
    /// When it happened.
    pub at: OffsetDateTime,
    /// Who did it.
    pub actor: AuditActor,
    /// The user's name, if a user did it and still exists.
    pub actor_name: Option<String>,
    /// What they did.
    pub action: String,
    /// What they did it to.
    pub target: String,
    /// More about it.
    pub details: serde_json::Value,
}

impl Store {
    /// Records an event in `org`'s audit log.
    pub async fn record_audit(&self, org: OrgId, e: &NewAuditEvent<'_>) -> Result<()> {
        let (kind, user) = match e.actor {
            AuditActor::AdminToken => ("admin_token", None),
            AuditActor::User(u) => ("user", Some(u.as_uuid())),
        };
        sqlx::query!(
            "INSERT INTO audit_events (org_id, id, actor_kind, actor_user_id, action, target, details)
             VALUES ($1, $2, $3, $4, $5, $6, $7::text::jsonb)",
            org.0,
            Uuid::now_v7(),
            kind,
            user,
            e.action,
            e.target,
            e.details.to_string()
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Up to `limit` of `org`'s audit events, newest first, older than
    /// `before` when it is given.
    pub async fn audit_events(
        &self,
        org: OrgId,
        before: Option<Uuid>,
        limit: i64,
    ) -> Result<Vec<AuditEvent>> {
        let rows = sqlx::query!(
            r#"SELECT e.id, e.at, e.actor_kind, e.actor_user_id, u.name AS "actor_name?",
                      e.action, e.target, e.details::text AS "details!"
               FROM audit_events e LEFT JOIN users u ON u.id = e.actor_user_id
               WHERE e.org_id = $1 AND ($2::uuid IS NULL OR e.id < $2)
               ORDER BY e.id DESC LIMIT $3"#,
            org.0,
            before,
            limit
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| AuditEvent {
                id: r.id,
                at: r.at,
                actor: match (r.actor_kind.as_str(), r.actor_user_id) {
                    ("user", Some(u)) => AuditActor::User(UserId::from_uuid(u)),
                    _ => AuditActor::AdminToken,
                },
                actor_name: r.actor_name,
                action: r.action,
                target: r.target,
                details: serde_json::from_str(&r.details).unwrap_or_default(),
            })
            .collect())
    }
}
