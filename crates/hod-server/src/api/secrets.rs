//! Stored secrets through the API (design/secrets.md, section 4;
//! ADR-0018): set, change the rule of, delete and list org-wide and project
//! secrets. Values are write-only: no response holds one, and no error
//! quotes one.

use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use hod_api::{Problem, Secret, SecretList, SetSecret, UpdateSecret};
use hod_store::OrgId;
use hod_store::secrets::{PutOutcome, PutSecret, next_version};
use serde::Deserialize;
use utoipa::IntoParams;
use uuid::Uuid;

use super::{ApiError, ApiJson, ApiPath, ApiQuery, Caller};
use crate::App;
use crate::secrets::{Keyring, MAX_VALUE, SecretContext};
use hod_auth::Action;

/// How often a write that lost a race is tried again.
const ATTEMPTS: usize = 5;

/// Which secrets to list.
#[derive(Debug, Deserialize, IntoParams)]
#[serde(deny_unknown_fields)]
#[into_params(parameter_in = Query)]
pub(super) struct SecretsQuery {
    /// Only what this project's runs see: its own secrets and the org's.
    project: Option<String>,
}

/// List secrets, without values: the whole org's, or what one project's
/// runs see.
#[utoipa::path(
    get,
    path = "/orgs/{org}/secrets",
    tag = "secrets",
    params(("org" = String, Path, description = "Org name"), SecretsQuery),
    responses(
        (status = OK, body = SecretList),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org or project"),
    )
)]
pub(super) async fn list_secrets(
    State(app): State<Arc<App>>,
    caller: Caller,
    ApiPath(org): ApiPath<String>,
    ApiQuery(q): ApiQuery<SecretsQuery>,
) -> Result<Json<SecretList>, ApiError> {
    let (org_id, project) = match q.project {
        Some(p) => {
            let access = caller
                .project(&app, &org, &p, Action::ProjectSecretRead)
                .await?;
            (access.org(), Some(access.project().id))
        }
        None => (
            caller.org(&app, &org, Action::OrgSecrets).await?.org(),
            None,
        ),
    };
    let secrets = app
        .store
        .list_secrets(org_id, project)
        .await?
        .into_iter()
        .map(to_api)
        .collect();
    Ok(Json(SecretList { secrets }))
}

/// An org-wide secret, without its value.
#[utoipa::path(
    get,
    path = "/orgs/{org}/secrets/{name}",
    tag = "secrets",
    params(
        ("org" = String, Path, description = "Org name"),
        ("name" = String, Path, description = "Secret name"),
    ),
    responses(
        (status = OK, body = Secret),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org or secret"),
    )
)]
pub(super) async fn get_org_secret(
    State(app): State<Arc<App>>,
    caller: Caller,
    ApiPath((org, name)): ApiPath<(String, String)>,
) -> Result<Json<Secret>, ApiError> {
    let org_id = caller.org(&app, &org, Action::OrgSecrets).await?.org();
    get(&app, org_id, None, &name).await.map(Json)
}

/// Create an org-wide secret or replace its value. 201 when created, 200
/// when replaced.
#[utoipa::path(
    put,
    path = "/orgs/{org}/secrets/{name}",
    tag = "secrets",
    params(
        ("org" = String, Path, description = "Org name"),
        ("name" = String, Path, description = "Secret name"),
    ),
    request_body = SetSecret,
    responses(
        (status = OK, body = Secret, description = "Replaced"),
        (status = CREATED, body = Secret, description = "Created"),
        (status = BAD_REQUEST, body = Problem, content_type = "application/problem+json", description = "Bad name, value or rule"),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org"),
        (status = CONFLICT, body = Problem, content_type = "application/problem+json", description = "It kept changing while it was set; try again"),
        (status = SERVICE_UNAVAILABLE, body = Problem, content_type = "application/problem+json", description = "The server has no key to store secrets with"),
    )
)]
pub(super) async fn set_org_secret(
    State(app): State<Arc<App>>,
    caller: Caller,
    ApiPath((org, name)): ApiPath<(String, String)>,
    ApiJson(req): ApiJson<SetSecret>,
) -> Result<(StatusCode, Json<Secret>), ApiError> {
    let org_id = caller.org(&app, &org, Action::OrgSecrets).await?.org();
    let w = Write::new(&app, &caller, org_id, None, &name).await?;
    set(&app, &w, req).await
}

/// Change an org-wide secret's rule, keeping its value.
#[utoipa::path(
    patch,
    path = "/orgs/{org}/secrets/{name}",
    tag = "secrets",
    params(
        ("org" = String, Path, description = "Org name"),
        ("name" = String, Path, description = "Secret name"),
    ),
    request_body = UpdateSecret,
    responses(
        (status = OK, body = Secret),
        (status = BAD_REQUEST, body = Problem, content_type = "application/problem+json", description = "Bad rule"),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org or secret"),
    )
)]
pub(super) async fn update_org_secret(
    State(app): State<Arc<App>>,
    caller: Caller,
    ApiPath((org, name)): ApiPath<(String, String)>,
    ApiJson(req): ApiJson<UpdateSecret>,
) -> Result<Json<Secret>, ApiError> {
    let org_id = caller.org(&app, &org, Action::OrgSecrets).await?.org();
    let w = Write::new(&app, &caller, org_id, None, &name).await?;
    update(&app, &w, req).await.map(Json)
}

/// Delete an org-wide secret. Its releases stay in the audit trail.
#[utoipa::path(
    delete,
    path = "/orgs/{org}/secrets/{name}",
    tag = "secrets",
    params(
        ("org" = String, Path, description = "Org name"),
        ("name" = String, Path, description = "Secret name"),
    ),
    responses(
        (status = NO_CONTENT, description = "Deleted"),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org or secret"),
    )
)]
pub(super) async fn delete_org_secret(
    State(app): State<Arc<App>>,
    caller: Caller,
    ApiPath((org, name)): ApiPath<(String, String)>,
) -> Result<StatusCode, ApiError> {
    let org_id = caller.org(&app, &org, Action::OrgSecrets).await?.org();
    let w = Write::new(&app, &caller, org_id, None, &name).await?;
    delete(&app, &w).await
}

/// A project's secret, without its value.
#[utoipa::path(
    get,
    path = "/orgs/{org}/projects/{project}/secrets/{name}",
    tag = "secrets",
    params(
        ("org" = String, Path, description = "Org name"),
        ("project" = String, Path, description = "Project name"),
        ("name" = String, Path, description = "Secret name"),
    ),
    responses(
        (status = OK, body = Secret),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org, project or secret"),
    )
)]
pub(super) async fn get_project_secret(
    State(app): State<Arc<App>>,
    caller: Caller,
    ApiPath((org, project, name)): ApiPath<(String, String, String)>,
) -> Result<Json<Secret>, ApiError> {
    let access = caller
        .project(&app, &org, &project, Action::ProjectSecretRead)
        .await?;
    get(&app, access.org(), Some(access.project().id), &name)
        .await
        .map(Json)
}

/// Create a project's secret or replace its value. It wins over an
/// org-wide secret of the same name. 201 when created, 200 when replaced.
#[utoipa::path(
    put,
    path = "/orgs/{org}/projects/{project}/secrets/{name}",
    tag = "secrets",
    params(
        ("org" = String, Path, description = "Org name"),
        ("project" = String, Path, description = "Project name"),
        ("name" = String, Path, description = "Secret name"),
    ),
    request_body = SetSecret,
    responses(
        (status = OK, body = Secret, description = "Replaced"),
        (status = CREATED, body = Secret, description = "Created"),
        (status = BAD_REQUEST, body = Problem, content_type = "application/problem+json", description = "Bad name, value or rule"),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org or project"),
        (status = CONFLICT, body = Problem, content_type = "application/problem+json", description = "It kept changing while it was set; try again"),
        (status = SERVICE_UNAVAILABLE, body = Problem, content_type = "application/problem+json", description = "The server has no key to store secrets with"),
    )
)]
pub(super) async fn set_project_secret(
    State(app): State<Arc<App>>,
    caller: Caller,
    ApiPath((org, project, name)): ApiPath<(String, String, String)>,
    ApiJson(req): ApiJson<SetSecret>,
) -> Result<(StatusCode, Json<Secret>), ApiError> {
    let access = caller
        .project(&app, &org, &project, Action::ProjectSecretWrite)
        .await?;
    let w = Write::new(&app, &caller, access.org(), Some(access.project()), &name).await?;
    set(&app, &w, req).await
}

/// Change a project's secret's rule, keeping its value.
#[utoipa::path(
    patch,
    path = "/orgs/{org}/projects/{project}/secrets/{name}",
    tag = "secrets",
    params(
        ("org" = String, Path, description = "Org name"),
        ("project" = String, Path, description = "Project name"),
        ("name" = String, Path, description = "Secret name"),
    ),
    request_body = UpdateSecret,
    responses(
        (status = OK, body = Secret),
        (status = BAD_REQUEST, body = Problem, content_type = "application/problem+json", description = "Bad rule"),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org, project or secret"),
    )
)]
pub(super) async fn update_project_secret(
    State(app): State<Arc<App>>,
    caller: Caller,
    ApiPath((org, project, name)): ApiPath<(String, String, String)>,
    ApiJson(req): ApiJson<UpdateSecret>,
) -> Result<Json<Secret>, ApiError> {
    let access = caller
        .project(&app, &org, &project, Action::ProjectSecretWrite)
        .await?;
    let w = Write::new(&app, &caller, access.org(), Some(access.project()), &name).await?;
    update(&app, &w, req).await.map(Json)
}

/// Delete a project's secret. Its releases stay in the audit trail.
#[utoipa::path(
    delete,
    path = "/orgs/{org}/projects/{project}/secrets/{name}",
    tag = "secrets",
    params(
        ("org" = String, Path, description = "Org name"),
        ("project" = String, Path, description = "Project name"),
        ("name" = String, Path, description = "Secret name"),
    ),
    responses(
        (status = NO_CONTENT, description = "Deleted"),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org, project or secret"),
    )
)]
pub(super) async fn delete_project_secret(
    State(app): State<Arc<App>>,
    caller: Caller,
    ApiPath((org, project, name)): ApiPath<(String, String, String)>,
) -> Result<StatusCode, ApiError> {
    let access = caller
        .project(&app, &org, &project, Action::ProjectSecretWrite)
        .await?;
    let w = Write::new(&app, &caller, access.org(), Some(access.project()), &name).await?;
    delete(&app, &w).await
}

/// A change to one secret: where it is, who makes it, and how it is
/// recorded in the audit log.
struct Write<'a> {
    caller: &'a Caller,
    org: OrgId,
    project: Option<Uuid>,
    name: &'a str,
    /// The caller's name, recorded on the secret.
    by: String,
    /// The audit log's target: `secrets/NAME` or `PROJECT/secrets/NAME`.
    target: String,
}

impl<'a> Write<'a> {
    async fn new(
        app: &App,
        caller: &'a Caller,
        org: OrgId,
        project: Option<&hod_store::Project>,
        name: &'a str,
    ) -> Result<Write<'a>, ApiError> {
        Ok(Write {
            caller,
            org,
            project: project.map(|p| p.id),
            name,
            by: caller.actor_name(app).await?,
            target: match project {
                Some(p) => format!("{}/secrets/{name}", p.name),
                None => format!("secrets/{name}"),
            },
        })
    }

    fn action(&self) -> Action {
        match self.project {
            Some(_) => Action::ProjectSecretWrite,
            None => Action::OrgSecrets,
        }
    }

    async fn audit(&self, app: &App, what: &str) -> Result<(), ApiError> {
        let details = serde_json::json!({ "change": what });
        self.caller
            .audit(app, self.org, self.action(), self.target.clone(), details)
            .await
    }
}

fn keys(app: &App) -> Result<&Keyring, ApiError> {
    app.secrets.as_ref().ok_or_else(|| {
        ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "this server has no key to store secrets with: write one with \
             hod-server generate-key FILE, and set HOD_SECRETS_KEY_FILE (or secrets.key_file)",
        )
    })
}

fn check_name(name: &str) -> Result<(), ApiError> {
    if hod_api::is_valid_secret_name(name) {
        Ok(())
    } else {
        Err(ApiError::bad_request(format!(
            "{name:?} is not a secret name: a letter or '_', then letters, digits and '_', \
             such as NPM_TOKEN"
        )))
    }
}

/// Checks a value without ever quoting it.
fn check_value(name: &str, value: &str) -> Result<(), ApiError> {
    if value.len() > MAX_VALUE {
        return Err(ApiError::bad_request(format!(
            "{name} can't be stored: it is {} bytes; the limit is {MAX_VALUE}",
            value.len()
        )));
    }
    if let Some(why) = hod_executor::unmaskable(value) {
        return Err(ApiError::bad_request(format!(
            "{name} can't be stored: {why}"
        )));
    }
    Ok(())
}

/// A component a secret is sealed to: a published component's name,
/// without a version (`hod/deploy`, `ghcr.io/acme/deploy`, or a short name
/// under one of the org's prefixes), as the seal resolves it at release.
fn check_component(c: &str, prefixes: &hod_oci::Prefixes) -> Result<(), ApiError> {
    let ok = !c.is_empty()
        && c.len() <= 256
        && !c.contains('@')
        && !c.starts_with("./")
        && hod_oci::Ref::parse(&format!("{c}@v1"), prefixes).is_ok();
    if ok {
        Ok(())
    } else {
        Err(ApiError::bad_request(format!(
            "component {c:?}: name a published component without its version, such as hod/deploy or ghcr.io/acme/deploy"
        )))
    }
}

/// What a set does to a secret's pins.
enum PinChange {
    /// Leave them as they are.
    Keep,
    /// Replace them.
    Set(std::collections::BTreeMap<String, Vec<String>>),
    /// Keep them if the request's components are the secret's, else clear
    /// them.
    KeepIfSameComponents,
}

/// Whether two component lists name the same components, in any order.
fn same_set(a: &[String], b: &[String]) -> bool {
    use std::collections::BTreeSet;
    a.iter().collect::<BTreeSet<_>>() == b.iter().collect::<BTreeSet<_>>()
}

/// Input pins: input names, each with one or more exact values.
fn check_pins(pins: &std::collections::BTreeMap<String, Vec<String>>) -> Result<(), ApiError> {
    const MAX_INPUTS: usize = 32;
    const MAX_VALUES: usize = 32;
    const MAX_LEN: usize = 2048;
    if pins.len() > MAX_INPUTS {
        return Err(ApiError::bad_request(format!(
            "pins: at most {MAX_INPUTS} inputs"
        )));
    }
    for (input, values) in pins {
        let ident = input.len() <= 64
            && input.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
            && input.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
        if !ident {
            return Err(ApiError::bad_request(format!(
                "pins: {input:?} isn't an input name: letters, digits and _, not starting with a digit"
            )));
        }
        if values.is_empty() || values.len() > MAX_VALUES {
            return Err(ApiError::bad_request(format!(
                "pins: {input}: one to {MAX_VALUES} values"
            )));
        }
        for v in values {
            if v.len() > MAX_LEN || v.trim() != v || v.contains('\n') {
                return Err(ApiError::bad_request(format!(
                    "pins: {input}: {v:?}: a value is one line of at most {MAX_LEN} bytes, with no spaces around it; it's compared exactly"
                )));
            }
        }
    }
    Ok(())
}

/// Type-checks a rule: a bool over `event`, cheap enough to evaluate.
async fn check_rule(rule: &str) -> Result<(), ApiError> {
    if rule.is_empty() {
        return Ok(());
    }
    if rule.len() > 4096 {
        return Err(ApiError::bad_request("the rule is over 4096 bytes"));
    }
    let src = rule.to_string();
    let checked = crate::trigger::with_checker(move |c| {
        c.check(&src, &[hod_cel::Decl::new("event", "hod.v1.Event")])
    })
    .await
    .map_err(ApiError::internal)?
    .map_err(ApiError::internal)?;
    if let Some(issue) = checked.issues.first() {
        return Err(ApiError::bad_request(format!(
            "rule {rule:?}: {} (at byte {})",
            issue.message, issue.offset
        )));
    }
    match checked.result_type.as_deref() {
        Some("bool") => {}
        other => {
            return Err(ApiError::bad_request(format!(
                "rule {rule:?} is a {}, not a bool, such as event.is_default_branch",
                other.unwrap_or("value of unknown type")
            )));
        }
    }
    if checked.cost.max > hod_cel::COST_LIMIT {
        return Err(ApiError::bad_request(format!(
            "rule {rule:?} may be too expensive to evaluate: estimated cost up to {}, limit {}",
            checked.cost.max,
            hod_cel::COST_LIMIT
        )));
    }
    Ok(())
}

async fn get(app: &App, org: OrgId, project: Option<Uuid>, name: &str) -> Result<Secret, ApiError> {
    app.store
        .get_secret(org, project, name)
        .await?
        .map(to_api)
        .ok_or_else(|| not_found(project, name))
}

fn not_found(project: Option<Uuid>, name: &str) -> ApiError {
    ApiError::not_found(match project {
        Some(_) => format!("the project has no secret {name}"),
        None => format!("the org has no secret {name}"),
    })
}

async fn set(
    app: &App,
    w: &Write<'_>,
    req: SetSecret,
) -> Result<(StatusCode, Json<Secret>), ApiError> {
    let (org, project, name) = (w.org, w.project, w.name);
    let keys = keys(app)?;
    check_name(name)?;
    check_value(name, req.value.expose())?;
    let rule = req.rule.map(|r| r.trim().to_string());
    if let Some(r) = &rule {
        check_rule(r).await?;
    }
    if let Some(cs) = req.components.as_ref().filter(|cs| !cs.is_empty()) {
        let prefixes = crate::components::policy(app, org)
            .await
            .map_err(|e| ApiError::internal(e.0))?
            .prefixes()
            .map_err(|e| ApiError::internal(e.to_string()))?;
        for c in cs {
            check_component(c, &prefixes)?;
        }
    }
    // Pins without the seal would pin nothing: they come with components.
    // Other components without pins clear them, so pins set for one
    // component's inputs never carry over to another's of the same name;
    // the same components without pins keep them, so rotating a value
    // with its --component doesn't lose them.
    let pins = match (&req.components, req.pins) {
        (Some(cs), Some(p)) if cs.is_empty() && !p.is_empty() => {
            return Err(ApiError::bad_request(
                "pins come with the components they pin: an empty components list takes none",
            ));
        }
        (Some(cs), _) if cs.is_empty() => PinChange::Set(Default::default()),
        (_, Some(p)) if p.is_empty() => PinChange::Set(p),
        (Some(_), Some(p)) => {
            check_pins(&p)?;
            PinChange::Set(p)
        }
        (None, Some(_)) => {
            return Err(ApiError::bad_request(
                "pins come with the components they pin: give components too",
            ));
        }
        (Some(_), None) => PinChange::KeepIfSameComponents,
        (None, None) => PinChange::Keep,
    };
    for _ in 0..ATTEMPTS {
        let (expected, pins) = match &pins {
            PinChange::Keep => (app.store.secret_version(org, project, name).await?, None),
            PinChange::Set(p) => (
                app.store.secret_version(org, project, name).await?,
                Some(p.clone()),
            ),
            // The version comes from the same read as the components it's
            // compared with: if they change before the write, it's refused
            // and this runs again.
            PinChange::KeepIfSameComponents => {
                let now = app.store.get_secret(org, project, name).await?;
                let same = now.as_ref().is_some_and(|s| {
                    same_set(&s.components, req.components.as_deref().unwrap_or_default())
                });
                let pins = if same { None } else { Some(Default::default()) };
                (now.map(|s| s.version), pins)
            }
        };
        let ctx = SecretContext {
            org,
            project,
            name,
            version: next_version(expected),
        };
        let sealed = keys
            .seal(ctx, req.value.expose().as_bytes())
            .await
            .map_err(ApiError::internal)?;
        let put = PutSecret {
            project_id: project,
            name: name.to_string(),
            expected,
            sealed,
            rule: rule.clone(),
            components: req.components.clone(),
            pins,
            by: w.by.clone(),
        };
        let status = match app.store.put_secret(org, put).await? {
            PutOutcome::Created => StatusCode::CREATED,
            PutOutcome::Replaced => StatusCode::OK,
            PutOutcome::Conflict => continue,
        };
        // The write is in: record it before reading it back, so a read
        // that fails still leaves the change in the audit log.
        w.audit(app, "set").await?;
        let s = get(app, org, project, name).await?;
        tracing::info!(secret = name, version = s.version, project = ?s.project, "secret set");
        return Ok((status, Json(s)));
    }
    Err(ApiError::new(
        StatusCode::CONFLICT,
        format!("{name} kept changing while it was set; try again"),
    ))
}

async fn update(app: &App, w: &Write<'_>, req: UpdateSecret) -> Result<Secret, ApiError> {
    let (org, project, name) = (w.org, w.project, w.name);
    let rule = req.rule.trim();
    check_rule(rule).await?;
    if !app
        .store
        .update_secret_rule(org, project, name, rule, &w.by)
        .await?
    {
        return Err(not_found(project, name));
    }
    tracing::info!(secret = name, rule, "secret rule changed");
    w.audit(app, "rule").await?;
    get(app, org, project, name).await
}

async fn delete(app: &App, w: &Write<'_>) -> Result<StatusCode, ApiError> {
    let (org, project, name) = (w.org, w.project, w.name);
    if !app.store.delete_secret(org, project, name).await? {
        return Err(not_found(project, name));
    }
    tracing::info!(secret = name, "secret deleted");
    w.audit(app, "delete").await?;
    Ok(StatusCode::NO_CONTENT)
}

fn to_api(s: hod_store::secrets::Secret) -> Secret {
    Secret {
        name: s.name,
        project: s.project,
        rule: s.rule,
        components: s.components,
        pins: s.pins,
        version: s.version,
        created_by: s.created_by,
        updated_by: s.updated_by,
        created_at: s.created_at,
        updated_at: s.updated_at,
    }
}
