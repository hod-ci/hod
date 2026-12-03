//! The caller of an API request, and the proofs that it may act
//! (design/auth.md, section 4).
//!
//! [`Caller`] is an extractor: the admin token or a personal `hod_pat_` token
//! as a bearer token, else a web UI session's cookie, else nobody. Handlers then ask it for an
//! [`OrgAccess`] or a [`ProjectAccess`] for the action they carry out. Those
//! are made only here, after `hod_auth::authorize` allowed the action, and
//! carry the org's (and project's) IDs: a handler can't reach org data
//! without one. `Store::org`, the one way to look an org up by name, is a
//! disallowed method outside this file (clippy.toml).
//!
//! Step-up (design/auth.md, section 6): a change that
//! [`hod_auth::freshness`] marks needs a session signed in under
//! [`STEP_UP`] ago, else a 401 with the problem code `reauth`. Tokens and
//! the admin token act without one; minting a token needs a browser.

use std::net::IpAddr;
use std::sync::Arc;

use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use axum::http::{HeaderMap, Method, StatusCode};
use hod_auth::{
    Action, Denied, Grants, Principal, ProjectRole, Role, UserId, authorize, freshness,
};
use hod_store::{AuditActor, NewAuditEvent, OrgId, Project, Visible};

use super::admin::{AuthError, bearer, cookie, same_origin, session_cookie_name};
use crate::App;
use crate::api::ApiError;
use crate::stream_gate::{StreamEnd, StreamSession};
use crate::tokens::Kind;

/// How recent a session's sign-in a step-up change needs.
pub(crate) const STEP_UP: std::time::Duration = std::time::Duration::from_secs(10 * 60);

/// The problem code of a 401 asking a session to sign in again.
pub(crate) const REAUTH: &str = "reauth";

/// Who is calling.
#[derive(Debug, Clone)]
pub(crate) struct Caller {
    principal: Principal,
    /// The provider the caller's session signed in through, if one.
    provider: Option<String>,
    /// The session or personal token the caller authenticated with: its
    /// streams end when it does.
    session: Option<StreamSession>,
    /// A personal token's org and ID: it acts in that org only.
    token: Option<(OrgId, uuid::Uuid)>,
    /// A session whose sign-in is older than [`STEP_UP`].
    stale_sign_in: bool,
    /// The request changes something (not GET or HEAD): step-up applies.
    writes: bool,
    /// The client's IP address, when known (client_ip.rs), for the audit
    /// log.
    ip: Option<IpAddr>,
}

/// Proof that the caller may do an org-level action in an org.
#[derive(Debug, Clone)]
pub(crate) struct OrgAccess {
    org: OrgId,
    visible: Visible,
    principal: Principal,
    grants: Grants,
}

impl OrgAccess {
    /// The caller's role in the org (owner for server admins).
    pub(crate) fn my_role(&self) -> Option<Role> {
        hod_auth::org_role(self.principal, &self.grants)
    }

    /// The caller's role on a project of the org that is `public` or not,
    /// on which they were given `own` (from
    /// [`Store::user_project_roles`](hod_store::Store::user_project_roles)).
    pub(crate) fn project_role(
        &self,
        public: bool,
        own: Option<ProjectRole>,
    ) -> Option<ProjectRole> {
        let grants = Grants {
            project_role: own,
            public,
            ..self.grants
        };
        hod_auth::project_role(self.principal, &grants)
    }

    /// The projects of the org the caller was given a role on themselves.
    pub(crate) async fn own_project_roles(
        &self,
        app: &App,
    ) -> Result<std::collections::HashMap<uuid::Uuid, ProjectRole>, ApiError> {
        Ok(match self.principal.user() {
            Some(u) => app.store.user_project_roles(self.org, u).await?,
            None => Default::default(),
        })
    }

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
    role: Option<ProjectRole>,
}

impl ProjectAccess {
    /// The project's org.
    pub(crate) fn org(&self) -> OrgId {
        self.org
    }

    /// The caller's role on the project.
    pub(crate) fn my_role(&self) -> Option<ProjectRole> {
        self.role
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
        let ip = parts
            .extensions
            .get::<crate::client_ip::ClientIp>()
            .map(|c| c.0);
        let checked = Caller::from_request(app, &parts.method, &parts.headers, ip).await;
        // Requests a minute: by user, or by address when the credentials
        // failed (limits/rate.rs).
        crate::limits::rate::charge_caller(
            app,
            parts.extensions.get::<crate::limits::rate::Deferred>(),
            checked,
            |c: &Caller| c.principal,
        )
    }
}

/// The 401 for a request that must sign in.
fn sign_in() -> ApiError {
    ApiError::new(
        StatusCode::UNAUTHORIZED,
        "sign in: send a bearer token (Authorization: Bearer <token>) or a session cookie",
    )
}

/// The 401 for a session cookie that is unknown, expired or malformed.
fn ended() -> ApiError {
    ApiError::new(
        StatusCode::UNAUTHORIZED,
        "the session has ended: sign in again",
    )
}

impl Caller {
    /// Who sent a request: the admin token as a bearer token (a wrong one
    /// is refused with 403), else a live session's cookie, else nobody. A
    /// cookie only counts for a change when it comes from the server's own
    /// pages (rest-api.md, section 7), and a cookie whose session has
    /// ended is refused rather than treated as nobody, so the browser
    /// learns to sign in again. `ip` is the client's address, if known.
    pub(crate) async fn from_request(
        app: &App,
        method: &Method,
        headers: &HeaderMap,
        ip: Option<IpAddr>,
    ) -> Result<Caller, ApiError> {
        let caller = Caller::identify(app, method, headers).await?;
        Ok(Caller { ip, ..caller })
    }

    /// [`Caller::from_request`], before the client's address is known.
    async fn identify(app: &App, method: &Method, headers: &HeaderMap) -> Result<Caller, ApiError> {
        let writes = !matches!(*method, Method::GET | Method::HEAD);
        let caller = |principal| Caller {
            principal,
            provider: None,
            session: None,
            token: None,
            stale_sign_in: false,
            writes,
            ip: None,
        };
        if let Some(t) = bearer(headers)
            && hod_auth::token::kind_of(t) == Some(Kind::Personal)
        {
            return Caller::from_token(app, t, writes).await;
        }
        match app.admin.verify(headers) {
            Ok(()) => return Ok(caller(Principal::ServerAdmin)),
            Err(AuthError::Invalid) => {
                return Err(ApiError::new(StatusCode::FORBIDDEN, "invalid token"));
            }
            Err(AuthError::Missing) => {}
        }
        let name = session_cookie_name(&app.public_url);
        let Some(session) = cookie(headers, &name) else {
            // Anonymous callers only ever read (public projects): refuse a
            // change before its body is even parsed.
            if writes {
                return Err(sign_in());
            }
            return Ok(caller(Principal::Anonymous));
        };
        if !crate::tokens::valid(Kind::Session, session) {
            return Err(ended());
        }
        let hash = crate::tokens::hash(session);
        let live = app
            .store
            .live_session(&hash, &app.admin.fingerprint(), app.sessions)
            .await?
            .ok_or_else(ended)?;
        if !same_origin(method, headers, &app.public_url) {
            return Err(crate::api::cross_site());
        }
        let now = app.store.clock().now();
        let idle_end = now + app.sessions.idle;
        let session = hash.try_into().ok().map(|hash| StreamSession {
            hash,
            ends_at: live.expires_at.min(idle_end),
        });
        Ok(Caller {
            session,
            provider: live.provider,
            stale_sign_in: now - live.authenticated_at > STEP_UP,
            ..caller(live.owner.map_or(Principal::ServerAdmin, Principal::User))
        })
    }

    /// A caller with personal token `token`: its user, capped at its role,
    /// in its org only. A malformed token is refused before any lookup.
    async fn from_token(app: &App, token: &str, writes: bool) -> Result<Caller, ApiError> {
        hod_auth::token::check(Kind::Personal, token)
            .map_err(|e| ApiError::new(StatusCode::UNAUTHORIZED, e.to_string()))?;
        let hash = crate::tokens::hash(token);
        let t = app.store.token_auth(&hash).await?.ok_or_else(|| {
            ApiError::new(
                StatusCode::UNAUTHORIZED,
                "the token has expired or was revoked: run hod login",
            )
        })?;
        Ok(Caller {
            principal: Principal::Token {
                user: t.user,
                cap: t.role,
            },
            provider: None,
            session: hash.try_into().ok().map(|hash| StreamSession {
                hash,
                ends_at: t.expires_at,
            }),
            token: Some((t.org, t.id)),
            stale_sign_in: false,
            writes,
            ip: None,
        })
    }

    /// The client's IP address, when known.
    pub(crate) fn ip(&self) -> Option<IpAddr> {
        self.ip
    }

    /// The provider the caller's session signed in through, if one.
    pub(crate) fn provider(&self) -> Option<&str> {
        self.provider.as_deref()
    }

    /// The hash of the browser session the caller authenticated with, if
    /// one (not a personal token, nor the admin token as a bearer).
    pub(crate) fn session_hash(&self) -> Option<&[u8]> {
        match (&self.session, self.token) {
            (Some(s), None) => Some(&s.hash),
            _ => None,
        }
    }

    /// The personal token the caller authenticated with: its org and ID.
    pub(crate) fn token(&self) -> Option<(OrgId, uuid::Uuid)> {
        self.token
    }

    /// The token that ends the caller's stream of the org named `org`
    /// ([`StreamGate::open`](crate::stream_gate::StreamGate::open)). Take it
    /// before the stream's own check.
    /// Refused with a 429 past the stream caps (limits/streams.rs).
    pub(crate) async fn stream_end(&self, app: &App, org: &str) -> Result<StreamEnd, ApiError> {
        let place = app
            .stream_caps
            .take(crate::limits::streams::key(self.principal, self.ip))?;
        let org = self.find_org(app, org).await?;
        let now = app.store.clock().now();
        let ended = app
            .streams
            .open(&app.stopping, org, self.session, now, place);
        // The session was checked before the stream could hear of its end:
        // a sign-out in between would be missed, so check it again.
        if let Some(session) = self.session
            && self.token.is_none()
        {
            app.store
                .live_session(&session.hash, &app.admin.fingerprint(), app.sessions)
                .await?
                .ok_or_else(|| {
                    ApiError::new(
                        StatusCode::UNAUTHORIZED,
                        "the session has ended: sign in again",
                    )
                })?;
        } else if let Some(session) = self.session {
            app.store.token_auth(&session.hash).await?.ok_or_else(|| {
                ApiError::new(
                    StatusCode::UNAUTHORIZED,
                    "the token has expired or was revoked: run hod login",
                )
            })?;
        }
        Ok(ended)
    }

    /// The signed-in user, if the caller is one, through a session or a
    /// personal token (not the admin token).
    pub(crate) fn user(&self) -> Option<UserId> {
        self.principal.user()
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
        let visible = if hod_auth::org_role(self.principal, &grants).is_some() {
            Visible::All
        } else {
            Visible::Projects(app.store.public_projects(org).await?)
        };
        Ok(OrgAccess {
            org,
            visible,
            principal: self.principal,
            grants,
        })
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
                "no project {project:?}: projects are created by their first run (hod run trigger)"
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
            role: hod_auth::project_role(self.principal, &grants),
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
            role: hod_auth::project_role(self.principal, &grants),
        }))
    }

    /// Ok if the caller may do the server-wide `action`.
    pub(crate) async fn server(&self, app: &App, action: Action) -> Result<(), ApiError> {
        let server_admin = match self.user() {
            Some(u) => app
                .store
                .user(u)
                .await?
                .is_some_and(|u| u.is_server_admin()),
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
        match self.principal.user() {
            Some(u) => AuditActor::User(u),
            None => AuditActor::AdminToken,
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
    /// log, from the caller's IP address.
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
                    ip: self.ip,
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
            // A token answers for its own org only: others don't exist.
            Some(org) if self.token.is_some_and(|(t, _)| t != org) => {
                Err(ApiError::not_found(format!("no org {name:?}")))
            }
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
            Denied::NeedsBrowser => ApiError::new(
                StatusCode::FORBIDDEN,
                "a token can't do this: sign in with a browser",
            ),
        })?;
        if self.writes && self.stale_sign_in && freshness(action).needs_recent() {
            return Err(reauth());
        }
        Ok(())
    }
}

/// The 401 asking a session to sign in again before a step-up change.
pub(crate) fn reauth() -> ApiError {
    ApiError::new(
        StatusCode::UNAUTHORIZED,
        "this change needs a recent sign-in: sign in again, then retry",
    )
    .with_code(REAUTH)
}
