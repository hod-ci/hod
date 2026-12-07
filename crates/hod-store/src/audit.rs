//! The audit log (design/auth.md, section 2): who changed what in an
//! org. Org data. Rows name their target rather than reference it, so they
//! outlive it.

use std::net::IpAddr;

use hod_auth::UserId;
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
    /// Hod itself, such as seeding the default role rule.
    Server,
}

/// An event to record.
#[derive(Debug, Clone)]
pub struct NewAuditEvent<'a> {
    /// Who did it.
    pub actor: AuditActor,
    /// What they did: a `hod_auth::Action` name.
    pub action: &'a str,
    /// What they did it to, such as `app/runs/12`.
    pub target: String,
    /// More about it, as a JSON object.
    pub details: serde_json::Value,
    /// The client's IP address, when known (design/public-exposure.md,
    /// section 1).
    pub ip: Option<IpAddr>,
}

/// Which events to list: each field narrows the list when it is set.
#[derive(Debug, Clone, Default)]
pub struct AuditFilter {
    /// Done by this user, or by the admin token (`Some(AuditActor::AdminToken)`).
    pub actor: Option<AuditActor>,
    /// One of these actions, when not empty.
    pub actions: Vec<String>,
    /// To a target starting with this.
    pub target_prefix: Option<String>,
    /// At or after this time.
    pub after: Option<OffsetDateTime>,
    /// Before this time.
    pub before: Option<OffsetDateTime>,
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
    /// The client's IP address, when it was known.
    pub ip: Option<IpAddr>,
}

impl Store {
    /// Records an event in `org`'s audit log.
    pub async fn record_audit(&self, org: OrgId, e: &NewAuditEvent<'_>) -> Result<()> {
        let (kind, user) = match e.actor {
            AuditActor::AdminToken => ("admin_token", None),
            AuditActor::User(u) => ("user", Some(u.as_uuid())),
            AuditActor::Server => ("server", None),
        };
        sqlx::query!(
            "INSERT INTO audit_events (org_id, id, actor_kind, actor_user_id, action, target, details, ip)
             VALUES ($1, $2, $3, $4, $5, $6, $7::text::jsonb, $8::text::inet)",
            org.0,
            Uuid::now_v7(),
            kind,
            user,
            e.action,
            e.target,
            e.details.to_string(),
            e.ip.map(|ip| ip.to_string())
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Up to `limit` of `org`'s audit events that `filter` lets through,
    /// newest first, older than event `before` when it is given.
    pub async fn audit_events(
        &self,
        org: OrgId,
        filter: &AuditFilter,
        before: Option<Uuid>,
        limit: i64,
    ) -> Result<Vec<AuditEvent>> {
        let (actor_kind, actor_user) = match filter.actor {
            None => (None, None),
            Some(AuditActor::AdminToken) => (Some("admin_token"), None),
            Some(AuditActor::User(u)) => (Some("user"), Some(u.as_uuid())),
            Some(AuditActor::Server) => (Some("server"), None),
        };
        // `LIKE` with the prefix's own wildcards escaped.
        let target = filter
            .target_prefix
            .as_deref()
            .map(|p| format!("{}%", crate::runs::like_escape(p)));
        let rows = sqlx::query!(
            r#"SELECT e.id, e.at, e.actor_kind, e.actor_user_id, u.name AS "actor_name?",
                      e.action, e.target, e.details::text AS "details!", host(e.ip) AS ip
               FROM audit_events e LEFT JOIN users u ON u.id = e.actor_user_id
               WHERE e.org_id = $1 AND ($2::uuid IS NULL OR e.id < $2)
                 AND ($4::text IS NULL OR e.actor_kind = $4)
                 AND ($5::uuid IS NULL OR e.actor_user_id = $5)
                 AND (cardinality($6::text[]) = 0 OR e.action = ANY($6))
                 AND ($7::text IS NULL OR e.target LIKE $7)
                 AND ($8::timestamptz IS NULL OR e.at >= $8)
                 AND ($9::timestamptz IS NULL OR e.at < $9)
               ORDER BY e.id DESC LIMIT $3"#,
            org.0,
            before,
            limit,
            actor_kind,
            actor_user,
            &filter.actions,
            target,
            filter.after,
            filter.before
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
                    ("server", _) => AuditActor::Server,
                    _ => AuditActor::AdminToken,
                },
                actor_name: r.actor_name,
                action: r.action,
                target: r.target,
                details: serde_json::from_str(&r.details).unwrap_or_default(),
                ip: r.ip.and_then(|ip| ip.parse().ok()),
            })
            .collect())
    }
}
