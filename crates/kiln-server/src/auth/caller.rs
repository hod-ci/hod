//! The caller of an API request, and the proofs that it may act
//! (docs/design/auth.md, section 4).
//!
//! [`Caller`] is an extractor: the admin token as a bearer token, else a
//! web UI session's cookie, else nobody. Handlers then ask it for an
//! [`OrgAccess`] or a [`ProjectAccess`] for the action they carry out. Those
//! are made only here, after `kiln_auth::authorize` allowed the action, and
//! carry the org's (and project's) IDs: a handler can't reach org data
//! without one. `Store::org`, the one way to look an org up by name, is a
//! disallowed method outside this file (clippy.toml).

use std::sync::Arc;

use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use axum::http::{HeaderMap, Method, StatusCode};
use kiln_auth::{Action, Denied, Grants, Principal, UserId, authorize};
use kiln_store::{AuditActor, NewAuditEvent, OrgId, Project, Visible};

use super::admin::{AuthError, cookie, same_origin, session_cookie_name};
use crate::App;
use crate::api::ApiError;
use crate::stream_gate::{StreamEnd, StreamSession};

/// Who is calling.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Caller {
    principal: Principal,
    /// The session the caller signed in with, if a session cookie.
    session: Option<StreamSession>,
}

/// Proof that the caller may do an org-level action in an org.
#[derive(Debug, Clone)]
pub(crate) struct OrgAccess {
    org: OrgId,
    visible: Visible,
}

impl OrgAccess {
    /// The org.
    pub(crate) fn org(&self) -> OrgId {
        self.org
    }

    /// The org's projects the caller may read: lists filter by it.
    pub(crate) fn visible(&self) -> &Visible {
        &self.visible
    }
}

/// Proof that the caller may do a project-level action on a project.
#[derive(Debug, Clone)]
pub(crate) struct ProjectAccess {
    org: OrgId,
    project: Project,
}

impl ProjectAccess {
    /// The project's org.
    pub(crate) fn org(&self) -> OrgId {
        self.org
    }

    /// The project.
    pub(crate) fn project(&self) -> &Project {
        &self.project
    }
}

/// The org named `name`, for a request already authorized another way: a
/// forge webhook, which is authorized by its signature (forges.md).
#[expect(
    clippy::disallowed_methods,
    reason = "callers check a webhook's signature before asking"
)]
pub(crate) async fn org_of_signed_request(app: &App, name: &str) -> Result<OrgId, ApiError> {
    app.store
        .org(name)
        .await?
        .ok_or_else(|| ApiError::not_found(format!("no org {name:?}")))
}

impl FromRequestParts<Arc<App>> for Caller {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, app: &Arc<App>) -> Result<Self, ApiError> {
        Caller::from_request(app, &parts.method, &parts.headers).await
    }
}

/// The 401 for a request that must sign in.
fn sign_in() -> ApiError {
    ApiError::new(
        StatusCode::UNAUTHORIZED,
        "sign in: send a bearer token (Authorization: Bearer <token>) or a session cookie",
    )
}

impl Caller {
    /// Who sent a request: the admin token as a bearer token (a wrong one
    /// is refused with 403), else a live session's cookie, else nobody. A
    /// cookie only counts for a change when it comes from the server's own
    /// pages (rest-api.md, section 7), and a cookie whose session has
    /// ended is refused rather than treated as nobody, so the browser
    /// learns to sign in again.
    pub(crate) async fn from_request(
        app: &App,
        method: &Method,
        headers: &HeaderMap,
    ) -> Result<Caller, ApiError> {
        match app.admin.verify(headers) {
            Ok(()) => {
                return Ok(Caller {
                    principal: Principal::ServerAdmin,
                    session: None,
                });
            }
            Err(AuthError::Invalid) => {
                return Err(ApiError::new(StatusCode::FORBIDDEN, "invalid token"));
            }
            Err(AuthError::Missing) => {}
        }
        let name = session_cookie_name(&app.public_url);
        let Some(session) = cookie(headers, &name) else {
            // Anonymous callers only ever read (public projects): refuse a
            // change before its body is even parsed.
            if !matches!(*method, Method::GET | Method::HEAD) {
                return Err(sign_in());
            }
            return Ok(Caller {
                principal: Principal::Anonymous,
                session: None,
            });
        };
        let hash = crate::tokens::hash(session);
        let live = app
            .store
            .live_session(&hash, &app.admin.fingerprint(), app.sessions)
            .await?
            .ok_or_else(|| {
                ApiError::new(
                    StatusCode::UNAUTHORIZED,
                    "the session has ended: sign in again",
                )
            })?;
        if !same_origin(method, headers, &app.public_url) {
            return Err(crate::api::cross_site());
        }
        let idle_end = app.store.clock().now() + app.sessions.idle;
        let session = hash.try_into().ok().map(|hash| StreamSession {
            hash,
            ends_at: live.expires_at.min(idle_end),
        });
        Ok(Caller {
            principal: live.owner.map_or(Principal::ServerAdmin, Principal::User),
            session,
        })
    }

    /// The token that ends the caller's stream of the org named `org`
    /// ([`StreamGate::open`](crate::stream_gate::StreamGate::open)). Take it
    /// before the stream's own check.
    pub(crate) async fn stream_end(&self, app: &App, org: &str) -> Result<StreamEnd, ApiError> {
        let org = self.find_org(app, org).await?;
        let now = app.store.clock().now();
        let ended = app.streams.open(&app.stopping, org, self.session, now);
        // The session was checked before the stream could hear of its end:
        // a sign-out in between would be missed, so check it again.
        if let Some(session) = self.session {
            app.store
                .live_session(&session.hash, &app.admin.fingerprint(), app.sessions)
                .await?
                .ok_or_else(|| {
                    ApiError::new(
                        StatusCode::UNAUTHORIZED,
                        "the session has ended: sign in again",
                    )
                })?;
        }
        Ok(ended)
    }

    /// The signed-in user, if the caller is one (not the admin token).
    pub(crate) fn user(&self) -> Option<UserId> {
        match self.principal {
            Principal::User(u) => Some(u),
            Principal::Anonymous | Principal::ServerAdmin => None,
        }
    }

    /// The org named `name`, if the caller may do `action` there.
    pub(crate) async fn org(
        &self,
        app: &App,
        name: &str,
        action: Action,
    ) -> Result<OrgAccess, ApiError> {
        let org = self.find_org(app, name).await?;
        let grants = app.store.grants(org, None, self.user()).await?;
        self.allow(&grants, action, || format!("no org {name:?}"))?;
        let visible = if kiln_auth::org_role(self.principal, &grants).is_some() {
            Visible::All
        } else {
            Visible::Projects(app.store.public_projects(org).await?)
        };
        Ok(OrgAccess { org, visible })
    }

    /// Project `project` of the org named `org`, if the caller may do
    /// `action` on it. A project that doesn't exist is answered like one
    /// the caller can't see.
    pub(crate) async fn project(
        &self,
        app: &App,
        org: &str,
        project: &str,
        action: Action,
    ) -> Result<ProjectAccess, ApiError> {
        let missing = || {
            format!(
                "no project {project:?}: projects are created by their first run (kiln run trigger)"
            )
        };
        let org_id = self.find_org(app, org).await?;
        let Some(p) = app.store.project(org_id, project).await? else {
            return Err(match self.principal {
                Principal::Anonymous => sign_in(),
                _ => ApiError::not_found(missing()),
            });
        };
        let grants = app.store.grants(org_id, Some(p.id), self.user()).await?;
        self.allow(&grants, action, missing)?;
        Ok(ProjectAccess {
            org: org_id,
            project: p,
        })
    }

    /// The project of `org_id` with repository `repo_url`, if it exists and
    /// the caller may do `action` on it; `Ok(None)` if no project has that
    /// repository.
    pub(crate) async fn project_by_repo(
        &self,
        app: &App,
        org: &OrgAccess,
        repo_url: &str,
        action: Action,
    ) -> Result<Option<ProjectAccess>, ApiError> {
        let Some(p) = app.store.project_by_repo(org.org, repo_url).await? else {
            return Ok(None);
        };
        let grants = app.store.grants(org.org, Some(p.id), self.user()).await?;
        let name = p.name.clone();
        self.allow(&grants, action, || format!("no project {name:?}"))?;
        Ok(Some(ProjectAccess {
            org: org.org,
            project: p,
        }))
    }

    /// Ok if the caller may do the server-wide `action`.
    pub(crate) async fn server(&self, app: &App, action: Action) -> Result<(), ApiError> {
        let server_admin = match self.user() {
            Some(u) => app
                .store
                .user(u)
                .await?
                .is_some_and(|u| u.server_admin && !u.disabled),
            None => false,
        };
        let grants = Grants {
            server_admin,
            ..Grants::NONE
        };
        self.allow(&grants, action, String::new)
    }

    /// Who to record as having done something.
    pub(crate) fn audit_actor(&self) -> AuditActor {
        match self.principal {
            Principal::User(u) => AuditActor::User(u),
            Principal::ServerAdmin | Principal::Anonymous => AuditActor::AdminToken,
        }
    }

    /// The caller's name as a run's actor: the user's name, or `admin`
    /// for the admin token.
    pub(crate) async fn actor_name(&self, app: &App) -> Result<String, ApiError> {
        Ok(match self.user() {
            Some(u) => app
                .store
                .user(u)
                .await?
                .map_or_else(|| u.to_string(), |u| u.name),
            None => "admin".to_string(),
        })
    }

    /// Records that the caller did `action` to `target` in `org`'s audit
    /// log.
    pub(crate) async fn audit(
        &self,
        app: &App,
        org: OrgId,
        action: Action,
        target: impl Into<String>,
        details: serde_json::Value,
    ) -> Result<(), ApiError> {
        app.store
            .record_audit(
                org,
                &NewAuditEvent {
                    actor: self.audit_actor(),
                    action: action.as_str(),
                    target: target.into(),
                    details,
                },
            )
            .await?;
        Ok(())
    }

    #[expect(
        clippy::disallowed_methods,
        reason = "the one place an org is looked up by name: callers get its ID through a proof"
    )]
    async fn find_org(&self, app: &App, name: &str) -> Result<OrgId, ApiError> {
        match app.store.org(name).await? {
            Some(org) => Ok(org),
            None if self.principal == Principal::Anonymous => Err(sign_in()),
            None => Err(ApiError::not_found(format!("no org {name:?}"))),
        }
    }

    fn allow(
        &self,
        grants: &Grants,
        action: Action,
        missing: impl FnOnce() -> String,
    ) -> Result<(), ApiError> {
        authorize(self.principal, grants, action).map_err(|d| match d {
            Denied::SignIn => sign_in(),
            Denied::NotVisible => ApiError::not_found(missing()),
            Denied::Needs(need) => ApiError::new(StatusCode::FORBIDDEN, format!("needs {need}")),
        })
    }
}
