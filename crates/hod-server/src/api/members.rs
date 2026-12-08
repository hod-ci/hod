//! Users, org and project members, org and project settings, and the audit
//! log through the API (design/auth.md, sections 2 and 3).

use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use hod_api::{
    AuditEvent, AuditPage, CreateUser, Identity, Org, OrgMember, OrgMemberList, OrgRole, Problem,
    Project, ProjectMember, ProjectMemberList, ProjectRole, RoleRuleTrial, SetOrgMember,
    SetProjectMember, TryRoleRule, UpdateOrg, UpdateProject, UpdateUser, User, UserList,
};
use hod_auth::{Action, UserId};
use hod_store::{AuditActor, AuditFilter};
use serde::Deserialize;
use serde_json::json;
use utoipa::IntoParams;
use uuid::Uuid;

use super::{
    ApiError, ApiJson, ApiPath, ApiQuery, Caller, DEFAULT_LIMIT, MAX_LIMIT, page_limit,
    parse_cursor,
};
use crate::App;

/// The most an org may set `token_max_days` to: ten years.
const MAX_TOKEN_DAYS: u32 = 3650;

pub(super) fn org_role(r: OrgRole) -> hod_auth::Role {
    match r {
        OrgRole::Viewer => hod_auth::Role::Viewer,
        OrgRole::Member => hod_auth::Role::Member,
        OrgRole::Owner => hod_auth::Role::Owner,
    }
}

pub(super) fn org_role_to_api(r: hod_auth::Role) -> OrgRole {
    match r {
        hod_auth::Role::Viewer => OrgRole::Viewer,
        hod_auth::Role::Member => OrgRole::Member,
        hod_auth::Role::Owner => OrgRole::Owner,
    }
}

fn project_role(r: ProjectRole) -> hod_auth::ProjectRole {
    match r {
        ProjectRole::Read => hod_auth::ProjectRole::Read,
        ProjectRole::Run => hod_auth::ProjectRole::Run,
        ProjectRole::Manage => hod_auth::ProjectRole::Manage,
    }
}

pub(super) fn project_role_to_api(r: hod_auth::ProjectRole) -> ProjectRole {
    match r {
        hod_auth::ProjectRole::Read => ProjectRole::Read,
        hod_auth::ProjectRole::Run => ProjectRole::Run,
        hod_auth::ProjectRole::Manage => ProjectRole::Manage,
    }
}

pub(super) fn user_to_api(app: &App, u: hod_store::User, ids: Vec<hod_store::Identity>) -> User {
    User {
        id: u.id.to_string(),
        name: u.name,
        email: u.email,
        server_admin: u.server_admin,
        config_admin: u.config_admin,
        disabled: u.disabled,
        created_at: u.created_at,
        last_sign_in_at: u.last_sign_in_at,
        identities: identities_to_api(app, ids),
    }
}

/// A user's identities, each with its provider's configured name.
fn identities_to_api(app: &App, ids: Vec<hod_store::Identity>) -> Vec<Identity> {
    ids.into_iter()
        .map(|i| Identity {
            provider: app.sign_in.provider_name(&i.issuer),
            login: i.login,
        })
        .collect()
}

/// A project as the API shows it, without history, to a caller with
/// `my_role` on it.
pub(super) fn project_to_api(
    p: hod_store::Project,
    my_role: Option<hod_auth::ProjectRole>,
) -> Project {
    Project {
        name: p.name,
        repo_url: p.repo_url,
        default_branch: p.default_branch,
        public: p.public,
        forge: match (p.forge, p.forge_repo, p.forge_repo_id) {
            (Some(kind), Some(repo), Some(id)) => Some(hod_api::ProjectForge {
                kind,
                repo,
                repo_id: id.to_string(),
            }),
            _ => None,
        },
        connected: p.disconnected_at.is_none(),
        disconnected_reason: p.disconnected_reason,
        disconnected_at: p.disconnected_at,
        history: None,
        slowest_job: None,
        my_role: my_role.map(project_role_to_api),
    }
}

/// The user a path names, if it is one.
async fn find_user(app: &App, id: &str) -> Result<hod_store::User, ApiError> {
    let missing = || ApiError::not_found(format!("no user {id:?}"));
    let id = Uuid::parse_str(id).map_err(|_| missing())?;
    app.store
        .user(UserId::from_uuid(id))
        .await?
        .ok_or_else(missing)
}

/// The API's answer to the store refusing a membership change.
fn membership_error(e: hod_store::Error) -> ApiError {
    match e {
        hod_store::Error::LastOwner => ApiError::new(
            StatusCode::CONFLICT,
            "an org needs an owner: make someone else an owner first",
        ),
        hod_store::Error::NotMember => ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "the user isn't a member of the org: give them an org role first",
        ),
        hod_store::Error::NoSuchUser => ApiError::not_found("no such user"),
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
    let users = app.store.list_users().await?;
    let ids: Vec<Uuid> = users.iter().map(|u| u.id.as_uuid()).collect();
    let mut identities = app.store.identities(&ids).await?;
    let users = users
        .into_iter()
        .map(|u| {
            let ids = identities.remove(&u.id.as_uuid()).unwrap_or_default();
            user_to_api(&app, u, ids)
        })
        .collect();
    Ok(Json(UserList { users }))
}

/// Disable or enable a user, or make them a server admin.
///
/// A disabled user is treated as signed out everywhere: their sessions and
/// personal tokens stop working and their open streams end. Nobody may
/// disable themselves, and a server admin named in config is changed in
/// config.
#[utoipa::path(
    patch,
    path = "/users/{user}",
    tag = "users",
    params(("user" = String, Path, description = "User ID")),
    request_body = UpdateUser,
    responses(
        (status = OK, body = User),
        (status = FORBIDDEN, body = Problem, content_type = "application/problem+json", description = "Not a server admin"),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such user"),
        (status = CONFLICT, body = Problem, content_type = "application/problem+json", description = "Yourself, or a server admin from config"),
    )
)]
pub(super) async fn update_user(
    State(app): State<Arc<App>>,
    caller: Caller,
    ApiPath(user): ApiPath<String>,
    ApiJson(req): ApiJson<UpdateUser>,
) -> Result<Json<User>, ApiError> {
    caller.server(&app, Action::Users).await?;
    let user = find_user(&app, &user).await?;
    let changes_self = caller.user() == Some(user.id);
    if req.disabled == Some(true) && changes_self {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "you can't disable yourself",
        ));
    }
    if req.server_admin == Some(false) && changes_self {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "you can't stop being a server admin yourself: ask another one",
        ));
    }
    if user.config_admin && (req.disabled == Some(true) || req.server_admin == Some(false)) {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "the server's config makes this user a server admin: take them out of [auth] server_admins first",
        ));
    }
    if let Some(admin) = req.server_admin {
        app.store.set_user_server_admin(user.id, admin).await?;
    }
    if let Some(disabled) = req.disabled {
        app.store.set_user_disabled(user.id, disabled).await?;
    }
    tracing::info!(user = %user.id, disabled = ?req.disabled, server_admin = ?req.server_admin, "user changed");
    let user = find_user(&app, &user.id.to_string()).await?;
    let ids = app
        .store
        .identities(&[user.id.as_uuid()])
        .await?
        .remove(&user.id.as_uuid())
        .unwrap_or_default();
    Ok(Json(user_to_api(&app, user, ids)))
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
    Ok((
        StatusCode::CREATED,
        Json(user_to_api(&app, user, Vec::new())),
    ))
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
    let access = caller.org(&app, &org, Action::OrgRead).await?;
    org_to_api(&app, org, &access).await.map(Json)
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
    let access = caller.org(&app, &org, Action::OrgSettings).await?;
    let org_id = access.org();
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
    org_to_api(&app, org, &access).await.map(Json)
}

async fn org_to_api(
    app: &App,
    name: String,
    access: &crate::auth::OrgAccess,
) -> Result<Org, ApiError> {
    let org = access.org();
    Ok(Org {
        name,
        default_project_role: project_role_to_api(app.store.default_project_role(org).await?),
        role_rule: app.store.role_rule(org).await?,
        token_max_days: app.store.token_max_days(org).await?,
        my_role: access.my_role().map(org_role_to_api),
    })
}

/// Try a role rule on the claims of your own sign-in, without saving it.
///
/// The claims are those the provider gave at the sign-in that made the
/// caller's browser session; sessions from sign-in codes or the admin
/// token have none. GitHub teams are only fetched at sign-in once a saved
/// rule names `teams`.
#[utoipa::path(
    post,
    path = "/orgs/{org}/role-rule/try",
    tag = "members",
    params(("org" = String, Path, description = "Org name")),
    request_body = TryRoleRule,
    responses(
        (status = OK, body = RoleRuleTrial),
        (status = BAD_REQUEST, body = Problem, content_type = "application/problem+json", description = "A rule that doesn't check, or a session without sign-in claims (`no_claims`)"),
        (status = FORBIDDEN, body = Problem, content_type = "application/problem+json", description = "Not an owner of the org"),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org"),
    )
)]
pub(super) async fn try_role_rule(
    State(app): State<Arc<App>>,
    caller: Caller,
    ApiPath(org): ApiPath<String>,
    ApiJson(req): ApiJson<TryRoleRule>,
) -> Result<Json<RoleRuleTrial>, ApiError> {
    caller.org(&app, &org, Action::OrgSettings).await?;
    crate::auth::rule::check(&req.rule)
        .await
        .map_err(|e| ApiError::bad_request(format!("rule: {e}")))?;
    let no_claims = || {
        ApiError::bad_request(
            "this session has no sign-in claims: sign in through a provider to try a rule",
        )
        .with_code("no_claims")
    };
    let hash = caller.session_hash().ok_or_else(no_claims)?;
    let claims = app
        .store
        .session_claims(hash)
        .await?
        .ok_or_else(no_claims)?;
    let (rule, c) = (req.rule, claims.clone());
    let role = tokio::task::spawn_blocking(move || crate::auth::rule::eval(&rule, &c))
        .await
        .map_err(|e| ApiError::internal(format!("trying the rule: {e}")))?
        .map_err(|e| ApiError::bad_request(format!("rule: {e}")))?;
    Ok(Json(RoleRuleTrial {
        role: role.map(org_role_to_api),
        claims,
    }))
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
    Ok(Json(project_to_api(p, access.my_role())))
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
            rule_role: m.rule_role.map(org_role_to_api),
            created_at: m.created_at,
            email: m.email,
            last_sign_in_at: m.last_sign_in_at,
            identities: identities_to_api(&app, m.identities),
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
            identities: identities_to_api(&app, m.identities),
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
    /// Only events done by this user (an ID), by the admin token
    /// (`admin`), or by Hod itself (`server`).
    actor: Option<String>,
    /// Only these actions, comma-separated, such as `OrgMembers,Runners`.
    action: Option<String>,
    /// Only events whose target starts with this, such as `app/`.
    target: Option<String>,
    /// Only events at or after this time (RFC 3339).
    #[serde(default, with = "time::serde::rfc3339::option")]
    #[param(value_type = Option<String>, format = DateTime)]
    after: Option<time::OffsetDateTime>,
    /// Only events before this time (RFC 3339).
    #[serde(default, with = "time::serde::rfc3339::option")]
    #[param(value_type = Option<String>, format = DateTime)]
    before: Option<time::OffsetDateTime>,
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
    let limit = page_limit(q.limit, DEFAULT_LIMIT, MAX_LIMIT)?;
    let before = parse_cursor(q.cursor.as_deref())?;
    let actor = match q.actor.as_deref().filter(|a| !a.is_empty()) {
        None => None,
        Some("admin") => Some(AuditActor::AdminToken),
        Some("server") => Some(AuditActor::Server),
        Some(a) => Some(AuditActor::User(UserId::from_uuid(
            Uuid::parse_str(a)
                .map_err(|_| ApiError::bad_request("actor: a user ID, `admin` or `server`"))?,
        ))),
    };
    let actions = q
        .action
        .as_deref()
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|a| !a.is_empty())
        .map(|a| {
            hod_auth::Action::ALL
                .iter()
                .find(|x| x.as_str() == a)
                .map(|x| x.as_str().to_string())
                .ok_or_else(|| ApiError::bad_request(format!("action: no action {a:?}")))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let filter = AuditFilter {
        actor,
        actions,
        target_prefix: q.target.filter(|t| !t.is_empty()),
        after: q.after,
        before: q.before,
    };
    let events = app
        .store
        .audit_events(org_id, &filter, before, i64::from(limit))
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
                AuditActor::Server => "server".to_string(),
                AuditActor::User(u) => u.to_string(),
            },
            actor_name: e.actor_name,
            action: e.action,
            target: e.target,
            details: e.details,
            ip: e.ip,
        })
        .collect();
    Ok(Json(AuditPage {
        events,
        next_cursor,
    }))
}
