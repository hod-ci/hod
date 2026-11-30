//! Users, org and project members, org and project settings, and the audit
//! log through the API (design/auth.md, sections 2 and 3).

use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use kiln_api::{
    AuditEvent, AuditPage, CreateUser, Org, OrgMember, OrgMemberList, OrgRole, Problem, Project,
    ProjectMember, ProjectMemberList, ProjectRole, SetOrgMember, SetProjectMember, UpdateOrg,
    UpdateProject, User, UserList,
};
use kiln_auth::{Action, UserId};
use kiln_store::{AuditActor, OrgId};
use serde::Deserialize;
use serde_json::json;
use utoipa::IntoParams;
use uuid::Uuid;

use super::{ApiError, ApiJson, ApiPath, ApiQuery, Caller, DEFAULT_LIMIT, MAX_LIMIT};
use crate::App;

/// The most an org may set `token_max_days` to: ten years.
const MAX_TOKEN_DAYS: u32 = 3650;

fn org_role(r: OrgRole) -> kiln_auth::Role {
    match r {
        OrgRole::Viewer => kiln_auth::Role::Viewer,
        OrgRole::Member => kiln_auth::Role::Member,
        OrgRole::Owner => kiln_auth::Role::Owner,
    }
}

pub(super) fn org_role_to_api(r: kiln_auth::Role) -> OrgRole {
    match r {
        kiln_auth::Role::Viewer => OrgRole::Viewer,
        kiln_auth::Role::Member => OrgRole::Member,
        kiln_auth::Role::Owner => OrgRole::Owner,
    }
}

fn project_role(r: ProjectRole) -> kiln_auth::ProjectRole {
    match r {
        ProjectRole::Read => kiln_auth::ProjectRole::Read,
        ProjectRole::Run => kiln_auth::ProjectRole::Run,
        ProjectRole::Manage => kiln_auth::ProjectRole::Manage,
    }
}

fn project_role_to_api(r: kiln_auth::ProjectRole) -> ProjectRole {
    match r {
        kiln_auth::ProjectRole::Read => ProjectRole::Read,
        kiln_auth::ProjectRole::Run => ProjectRole::Run,
        kiln_auth::ProjectRole::Manage => ProjectRole::Manage,
    }
}

pub(super) fn user_to_api(u: kiln_store::User) -> User {
    User {
        id: u.id.to_string(),
        name: u.name,
        email: u.email,
        server_admin: u.server_admin,
        config_admin: u.config_admin,
        disabled: u.disabled,
        created_at: u.created_at,
    }
}

/// The user a path names, if it is one.
async fn find_user(app: &App, id: &str) -> Result<kiln_store::User, ApiError> {
    let missing = || ApiError::not_found(format!("no user {id:?}"));
    let id = Uuid::parse_str(id).map_err(|_| missing())?;
    app.store
        .user(UserId::from_uuid(id))
        .await?
        .ok_or_else(missing)
}

/// The API's answer to the store refusing a membership change.
fn membership_error(e: kiln_store::Error) -> ApiError {
    match e {
        kiln_store::Error::LastOwner => ApiError::new(
            StatusCode::CONFLICT,
            "an org needs an owner: make someone else an owner first",
        ),
        kiln_store::Error::NotMember => ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "the user isn't a member of the org: give them an org role first",
        ),
        kiln_store::Error::NoSuchUser => ApiError::not_found("no such user"),
        e => e.into(),
    }
}

/// List users.
#[utoipa::path(
    get,
    path = "/users",
    tag = "users",
    responses(
        (status = OK, body = UserList),
        (status = FORBIDDEN, body = Problem, content_type = "application/problem+json", description = "Not a server admin"),
    )
)]
pub(super) async fn list_users(
    State(app): State<Arc<App>>,
    caller: Caller,
) -> Result<Json<UserList>, ApiError> {
    caller.server(&app, Action::Users).await?;
    let users = app
        .store
        .list_users()
        .await?
        .into_iter()
        .map(user_to_api)
        .collect();
    Ok(Json(UserList { users }))
}

/// Create a user.
///
/// Until people sign in through an identity provider (design/auth.md,
/// phase A2), a server admin creates users and gives them roles.
#[utoipa::path(
    post,
    path = "/users",
    tag = "users",
    request_body = CreateUser,
    responses(
        (status = CREATED, body = User),
        (status = BAD_REQUEST, body = Problem, content_type = "application/problem+json", description = "An empty name"),
        (status = FORBIDDEN, body = Problem, content_type = "application/problem+json", description = "Not a server admin"),
    )
)]
pub(super) async fn create_user(
    State(app): State<Arc<App>>,
    caller: Caller,
    ApiJson(req): ApiJson<CreateUser>,
) -> Result<(StatusCode, Json<User>), ApiError> {
    caller.server(&app, Action::Users).await?;
    let name = req.name.trim();
    if name.is_empty() {
        return Err(ApiError::bad_request("a user needs a name"));
    }
    let email = req
        .email
        .as_deref()
        .map(str::trim)
        .filter(|e| !e.is_empty());
    let user = app.store.create_user(name, email, req.server_admin).await?;
    tracing::info!(user = %user.id, server_admin = user.server_admin, "user created");
    Ok((StatusCode::CREATED, Json(user_to_api(user))))
}

/// Get an org's settings.
#[utoipa::path(
    get,
    path = "/orgs/{org}",
    tag = "members",
    params(("org" = String, Path, description = "Org name")),
    responses(
        (status = OK, body = Org),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org"),
    )
)]
pub(super) async fn get_org(
    State(app): State<Arc<App>>,
    caller: Caller,
    ApiPath(org): ApiPath<String>,
) -> Result<Json<Org>, ApiError> {
    let org_id = caller.org(&app, &org, Action::OrgRead).await?.org();
    org_to_api(&app, org, org_id).await.map(Json)
}

/// Change an org's settings.
#[utoipa::path(
    patch,
    path = "/orgs/{org}",
    tag = "members",
    params(("org" = String, Path, description = "Org name")),
    request_body = UpdateOrg,
    responses(
        (status = OK, body = Org),
        (status = BAD_REQUEST, body = Problem, content_type = "application/problem+json", description = "A role rule that doesn't check"),
        (status = FORBIDDEN, body = Problem, content_type = "application/problem+json", description = "Not an owner of the org"),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org"),
    )
)]
pub(super) async fn update_org(
    State(app): State<Arc<App>>,
    caller: Caller,
    ApiPath(org): ApiPath<String>,
    ApiJson(req): ApiJson<UpdateOrg>,
) -> Result<Json<Org>, ApiError> {
    let org_id = caller.org(&app, &org, Action::OrgSettings).await?.org();
    // Checked before anything is saved, so a bad rule changes nothing.
    let role_rule = req.role_rule.map(|r| (!r.trim().is_empty()).then_some(r));
    if let Some(Some(r)) = &role_rule {
        crate::auth::rule::check(r)
            .await
            .map_err(|e| ApiError::bad_request(format!("role_rule: {e}")))?;
    }
    if let Some(days) = req.token_max_days
        && !(1..=MAX_TOKEN_DAYS).contains(&days)
    {
        return Err(ApiError::bad_request(format!(
            "token_max_days: {days} isn't between 1 and {MAX_TOKEN_DAYS}"
        )));
    }
    if let Some(role) = req.default_project_role {
        app.store
            .set_default_project_role(org_id, project_role(role))
            .await?;
        let details = json!({ "default_project_role": project_role(role).as_str() });
        caller
            .audit(&app, org_id, Action::OrgSettings, "settings", details)
            .await?;
    }
    if let Some(days) = req.token_max_days {
        app.store.set_token_max_days(org_id, days).await?;
        let details = json!({ "token_max_days": days });
        caller
            .audit(&app, org_id, Action::OrgSettings, "settings", details)
            .await?;
    }
    if let Some(rule) = role_rule {
        app.store.set_role_rule(org_id, rule.as_deref()).await?;
        let details = json!({ "role_rule": rule });
        caller
            .audit(&app, org_id, Action::OrgSettings, "settings", details)
            .await?;
    }
    org_to_api(&app, org, org_id).await.map(Json)
}

async fn org_to_api(app: &App, name: String, org: OrgId) -> Result<Org, ApiError> {
    Ok(Org {
        name,
        default_project_role: project_role_to_api(app.store.default_project_role(org).await?),
        role_rule: app.store.role_rule(org).await?,
        token_max_days: app.store.token_max_days(org).await?,
    })
}

/// Change a project's settings, such as whether it is public.
#[utoipa::path(
    patch,
    path = "/orgs/{org}/projects/{project}",
    tag = "projects",
    params(
        ("org" = String, Path, description = "Org name"),
        ("project" = String, Path, description = "Project name"),
    ),
    request_body = UpdateProject,
    responses(
        (status = OK, body = Project),
        (status = FORBIDDEN, body = Problem, content_type = "application/problem+json", description = "No manage role on the project"),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org or project"),
    )
)]
pub(super) async fn update_project(
    State(app): State<Arc<App>>,
    caller: Caller,
    ApiPath((org, project)): ApiPath<(String, String)>,
    ApiJson(req): ApiJson<UpdateProject>,
) -> Result<Json<Project>, ApiError> {
    let access = caller
        .project(&app, &org, &project, Action::ProjectSettings)
        .await?;
    let mut p = access.project().clone();
    if let Some(public) = req.public {
        app.store
            .set_project_public(access.org(), p.id, public)
            .await?;
        p.public = public;
        tracing::info!(project = %p.name, public, "project visibility changed");
        caller
            .audit(
                &app,
                access.org(),
                Action::ProjectSettings,
                p.name.clone(),
                json!({ "public": public }),
            )
            .await?;
    }
    Ok(Json(Project {
        name: p.name,
        repo_url: p.repo_url,
        default_branch: p.default_branch,
        public: p.public,
        history: None,
        slowest_job: None,
    }))
}

/// List an org's members.
#[utoipa::path(
    get,
    path = "/orgs/{org}/members",
    tag = "members",
    params(("org" = String, Path, description = "Org name")),
    responses(
        (status = OK, body = OrgMemberList),
        (status = FORBIDDEN, body = Problem, content_type = "application/problem+json", description = "Not an owner of the org"),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org"),
    )
)]
pub(super) async fn list_org_members(
    State(app): State<Arc<App>>,
    caller: Caller,
    ApiPath(org): ApiPath<String>,
) -> Result<Json<OrgMemberList>, ApiError> {
    let org_id = caller.org(&app, &org, Action::OrgMembers).await?.org();
    let members = app
        .store
        .org_members(org_id)
        .await?
        .into_iter()
        .map(|m| OrgMember {
            user: m.user.to_string(),
            name: m.name,
            role: org_role_to_api(m.role),
            source: m.source,
            created_at: m.created_at,
        })
        .collect();
    Ok(Json(OrgMemberList { members }))
}

/// Give a user a role in an org, or change it.
#[utoipa::path(
    put,
    path = "/orgs/{org}/members/{user}",
    tag = "members",
    params(
        ("org" = String, Path, description = "Org name"),
        ("user" = String, Path, description = "User ID"),
    ),
    request_body = SetOrgMember,
    responses(
        (status = NO_CONTENT, description = "The user has the role"),
        (status = FORBIDDEN, body = Problem, content_type = "application/problem+json", description = "Not an owner of the org"),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org or user"),
        (status = CONFLICT, body = Problem, content_type = "application/problem+json", description = "It would leave the org without an owner"),
    )
)]
pub(super) async fn set_org_member(
    State(app): State<Arc<App>>,
    caller: Caller,
    ApiPath((org, user)): ApiPath<(String, String)>,
    ApiJson(req): ApiJson<SetOrgMember>,
) -> Result<StatusCode, ApiError> {
    let org_id = caller.org(&app, &org, Action::OrgMembers).await?.org();
    let user = find_user(&app, &user).await?;
    let role = org_role(req.role);
    app.store
        .set_org_member(org_id, user.id, role)
        .await
        .map_err(membership_error)?;
    tracing::info!(user = %user.id, %role, "org role set");
    caller
        .audit(
            &app,
            org_id,
            Action::OrgMembers,
            format!("members/{}", user.id),
            json!({ "role": role.as_str() }),
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Remove a user from an org, with their roles on its projects.
#[utoipa::path(
    delete,
    path = "/orgs/{org}/members/{user}",
    tag = "members",
    params(
        ("org" = String, Path, description = "Org name"),
        ("user" = String, Path, description = "User ID"),
    ),
    responses(
        (status = NO_CONTENT, description = "Removed"),
        (status = FORBIDDEN, body = Problem, content_type = "application/problem+json", description = "Not an owner of the org"),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org, user or membership"),
        (status = CONFLICT, body = Problem, content_type = "application/problem+json", description = "The org's last owner"),
    )
)]
pub(super) async fn remove_org_member(
    State(app): State<Arc<App>>,
    caller: Caller,
    ApiPath((org, user)): ApiPath<(String, String)>,
) -> Result<StatusCode, ApiError> {
    let org_id = caller.org(&app, &org, Action::OrgMembers).await?.org();
    let user = find_user(&app, &user).await?;
    if !app
        .store
        .remove_org_member(org_id, user.id)
        .await
        .map_err(membership_error)?
    {
        return Err(ApiError::not_found("the user isn't a member of the org"));
    }
    tracing::info!(user = %user.id, "removed from the org");
    caller
        .audit(
            &app,
            org_id,
            Action::OrgMembers,
            format!("members/{}", user.id),
            json!({ "removed": true }),
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// List the roles granted on a project.
#[utoipa::path(
    get,
    path = "/orgs/{org}/projects/{project}/members",
    tag = "members",
    params(
        ("org" = String, Path, description = "Org name"),
        ("project" = String, Path, description = "Project name"),
    ),
    responses(
        (status = OK, body = ProjectMemberList),
        (status = FORBIDDEN, body = Problem, content_type = "application/problem+json", description = "No manage role on the project"),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org or project"),
    )
)]
pub(super) async fn list_project_members(
    State(app): State<Arc<App>>,
    caller: Caller,
    ApiPath((org, project)): ApiPath<(String, String)>,
) -> Result<Json<ProjectMemberList>, ApiError> {
    let access = caller
        .project(&app, &org, &project, Action::ProjectMembers)
        .await?;
    let members = app
        .store
        .project_members(access.org(), access.project().id)
        .await?
        .into_iter()
        .map(|m| ProjectMember {
            user: m.user.to_string(),
            name: m.name,
            role: project_role_to_api(m.role),
        })
        .collect();
    Ok(Json(ProjectMemberList { members }))
}

/// Give an org member a role on a project, or change it.
#[utoipa::path(
    put,
    path = "/orgs/{org}/projects/{project}/members/{user}",
    tag = "members",
    params(
        ("org" = String, Path, description = "Org name"),
        ("project" = String, Path, description = "Project name"),
        ("user" = String, Path, description = "User ID"),
    ),
    request_body = SetProjectMember,
    responses(
        (status = NO_CONTENT, description = "The user has the role"),
        (status = FORBIDDEN, body = Problem, content_type = "application/problem+json", description = "No manage role on the project"),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org, project or user"),
        (status = UNPROCESSABLE_ENTITY, body = Problem, content_type = "application/problem+json", description = "The user isn't a member of the org"),
    )
)]
pub(super) async fn set_project_member(
    State(app): State<Arc<App>>,
    caller: Caller,
    ApiPath((org, project, user)): ApiPath<(String, String, String)>,
    ApiJson(req): ApiJson<SetProjectMember>,
) -> Result<StatusCode, ApiError> {
    let access = caller
        .project(&app, &org, &project, Action::ProjectMembers)
        .await?;
    let user = find_user(&app, &user).await?;
    let role = project_role(req.role);
    app.store
        .set_project_member(access.org(), access.project().id, user.id, role)
        .await
        .map_err(membership_error)?;
    tracing::info!(user = %user.id, %project, %role, "project role set");
    caller
        .audit(
            &app,
            access.org(),
            Action::ProjectMembers,
            format!("{project}/members/{}", user.id),
            json!({ "role": role.as_str() }),
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Take a member's own role on a project away. The org's default project
/// role still applies.
#[utoipa::path(
    delete,
    path = "/orgs/{org}/projects/{project}/members/{user}",
    tag = "members",
    params(
        ("org" = String, Path, description = "Org name"),
        ("project" = String, Path, description = "Project name"),
        ("user" = String, Path, description = "User ID"),
    ),
    responses(
        (status = NO_CONTENT, description = "Removed"),
        (status = FORBIDDEN, body = Problem, content_type = "application/problem+json", description = "No manage role on the project"),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org, project, user or role"),
    )
)]
pub(super) async fn remove_project_member(
    State(app): State<Arc<App>>,
    caller: Caller,
    ApiPath((org, project, user)): ApiPath<(String, String, String)>,
) -> Result<StatusCode, ApiError> {
    let access = caller
        .project(&app, &org, &project, Action::ProjectMembers)
        .await?;
    let user = find_user(&app, &user).await?;
    if !app
        .store
        .remove_project_member(access.org(), access.project().id, user.id)
        .await?
    {
        return Err(ApiError::not_found(
            "the user has no role of their own on the project",
        ));
    }
    tracing::info!(user = %user.id, %project, "project role removed");
    caller
        .audit(
            &app,
            access.org(),
            Action::ProjectMembers,
            format!("{project}/members/{}", user.id),
            json!({ "removed": true }),
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Paging through an org's audit log.
#[derive(Debug, Deserialize, IntoParams)]
#[serde(deny_unknown_fields)]
#[into_params(parameter_in = Query)]
pub(super) struct AuditQuery {
    /// Most events to return: 50 by default, at most 500.
    limit: Option<u32>,
    /// `next_cursor` from the previous page.
    cursor: Option<String>,
}

/// Read an org's audit log, newest first.
#[utoipa::path(
    get,
    path = "/orgs/{org}/audit",
    tag = "members",
    params(("org" = String, Path, description = "Org name"), AuditQuery),
    responses(
        (status = OK, body = AuditPage),
        (status = BAD_REQUEST, body = Problem, content_type = "application/problem+json", description = "Bad limit or cursor"),
        (status = FORBIDDEN, body = Problem, content_type = "application/problem+json", description = "Not an owner of the org"),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org"),
    )
)]
pub(super) async fn list_audit(
    State(app): State<Arc<App>>,
    caller: Caller,
    ApiPath(org): ApiPath<String>,
    ApiQuery(q): ApiQuery<AuditQuery>,
) -> Result<Json<AuditPage>, ApiError> {
    let org_id = caller.org(&app, &org, Action::Audit).await?.org();
    let limit = match q.limit {
        None => DEFAULT_LIMIT,
        Some(0) => return Err(ApiError::bad_request("limit must be at least 1")),
        Some(n) => n.min(MAX_LIMIT),
    };
    let before = match q.cursor.as_deref().filter(|c| !c.is_empty()) {
        None => None,
        Some(c) => Some(Uuid::parse_str(c).map_err(|_| ApiError::bad_request("bad cursor"))?),
    };
    let events = app
        .store
        .audit_events(org_id, before, i64::from(limit))
        .await?;
    let next_cursor = (events.len() == limit as usize)
        .then(|| events.last().map(|e| e.id.to_string()))
        .flatten();
    let events = events
        .into_iter()
        .map(|e| AuditEvent {
            id: e.id.to_string(),
            at: e.at,
            actor: match e.actor {
                AuditActor::AdminToken => "admin".to_string(),
                AuditActor::User(u) => u.to_string(),
            },
            actor_name: e.actor_name,
            action: e.action,
            target: e.target,
            details: e.details,
        })
        .collect();
    Ok(Json(AuditPage {
        events,
        next_cursor,
    }))
}
