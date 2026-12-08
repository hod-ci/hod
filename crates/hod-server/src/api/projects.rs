//! Adding a repository as a project before its first run
//! (design/connect-repository.md, section 3).

use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use hod_api::{CreateProject, CreatedProject, Problem};
use hod_auth::Action;
use serde_json::json;

use super::{ApiError, ApiJson, ApiPath, Caller};
use crate::{App, trigger};

/// Add a repository as a project, before its first run.
///
/// The repository is looked up as a run's is: on its forge when it is on a
/// configured one (by name, then kept by the forge's ID), else by its URL.
/// A repository that has a project already gets that project back, with
/// `created: false` and its `public` setting as it is. Needs the org's
/// `owner` role.
#[utoipa::path(
    post,
    path = "/orgs/{org}/projects",
    tag = "projects",
    params(("org" = String, Path, description = "Org name")),
    request_body = CreateProject,
    responses(
        (status = CREATED, body = CreatedProject, description = "A new project",
         headers(("location" = String, description = "The project's URL path"))),
        (status = OK, body = CreatedProject, description = "The repository's project, which existed already"),
        (status = BAD_REQUEST, body = Problem, content_type = "application/problem+json",
         description = "Not a repository URL, or one whose name another project holds"),
        (status = FORBIDDEN, body = Problem, content_type = "application/problem+json", description = "Not an owner of the org"),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org"),
        (status = UNPROCESSABLE_ENTITY, body = Problem, content_type = "application/problem+json",
         description = "The repository couldn't be read, or isn't on its forge as far as Hod can see. For a GitHub repository the App can't see, `code` is `not_installed` and `install_url` is where to add it to the App"),
    )
)]
pub(super) async fn create_project(
    State(app): State<Arc<App>>,
    caller: Caller,
    ApiPath(org): ApiPath<String>,
    ApiJson(req): ApiJson<CreateProject>,
) -> Result<Response, ApiError> {
    let repo_url = req.repo_url.trim();
    if repo_url.is_empty() {
        return Err(ApiError::bad_request("repo_url: the repository to add"));
    }
    let access = caller.org(&app, &org, Action::ProjectAdd).await?;
    let org_id = access.org();
    let repo = match trigger::resolve(&app, trigger::Target::Url(repo_url)).await {
        Ok(repo) => repo,
        Err(trigger::Error::NotVisible(why)) => {
            return Err(not_visible(&app, repo_url, why).await);
        }
        Err(e) => return Err(lookup_error(e)),
    };
    let (mut project, created) = trigger::add_project(&app, org_id, &repo, req.public)
        .await
        .map_err(lookup_error)?;
    // Looked up through the GitHub App: connected again if it was Not
    // connected (design/connect-repository.md, section 7).
    // Only a check: the project is there either way, so a failure leaves
    // it Not connected instead of failing the request.
    if project.disconnected_at.is_some() {
        if let Err(e) = trigger::reconnect_if_seen(&app, org_id, &project, &repo).await {
            tracing::warn!(project = %project.name, error = %e, "checking the App's access to the repository failed");
        } else if let Some(p) = app.store.project(org_id, &project.name).await? {
            project = p;
        }
    }
    if created {
        tracing::info!(project = %project.name, repo = %repo.repo_url, "project added");
        caller
            .audit(
                &app,
                org_id,
                Action::ProjectAdd,
                project.name.clone(),
                json!({"repo_url": repo.repo_url, "public": project.public}),
            )
            .await?;
    }
    let role = access.project_role(project.public, None);
    let location = format!(
        "{}/orgs/{}/projects/{}",
        hod_api::PREFIX,
        hod_api::path_segment(&org),
        hod_api::path_segment(&project.name)
    );
    let (install_url, webhook_url) = next_step(&app, &org, &repo).await;
    let body = Json(CreatedProject {
        project: super::members::project_to_api(project, role),
        created,
        install_url,
        webhook_url,
    });
    Ok(if created {
        (StatusCode::CREATED, [(header::LOCATION, location)], body).into_response()
    } else {
        (StatusCode::OK, body).into_response()
    })
}

/// What the repository still needs before its pushes start runs: the
/// GitHub App installed on it, or a webhook on Forgejo and GitLab.
async fn next_step(
    app: &App,
    org: &str,
    repo: &trigger::Resolved,
) -> (Option<String>, Option<String>) {
    let Some((forge, r)) = &repo.forge else {
        return (None, None);
    };
    let install = match forge.install_url().await {
        Ok(Some(url)) => url,
        Ok(None) => {
            return (
                None,
                Some(super::forges::webhook_url(app, org, forge.kind())),
            );
        }
        Err(e) => {
            tracing::warn!(error = %hod_api::Chain(&e), "finding the GitHub App's install page failed");
            return (None, None);
        }
    };
    // Found without the App's credential: a public repository it isn't
    // installed on.
    match forge.git_auth(&r.name).await {
        Ok(None) => (Some(install), None),
        Ok(Some(_)) => (None, None),
        Err(e) => {
            tracing::warn!(error = %hod_api::Chain(&e), "checking the GitHub App's installation failed");
            (None, None)
        }
    }
}

/// A repository its forge doesn't show Hod. On GitHub that is a private
/// repository the App isn't installed on, so the error carries the App's
/// install page, where it is added.
async fn not_visible(app: &App, repo_url: &str, why: String) -> ApiError {
    let err = ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, why);
    let Some((forge, name)) = app.forges.for_url(repo_url) else {
        return err;
    };
    match forge.install_url().await {
        Ok(Some(url)) => ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("the GitHub App can't see {name}: add it to the App's repositories at {url}"),
        )
        .with_code("not_installed")
        .with_install_url(url),
        Ok(None) => err,
        Err(e) => {
            tracing::warn!(error = %hod_api::Chain(&e), "finding the GitHub App's install page failed");
            err
        }
    }
}

/// What a failed lookup tells the caller: a wrong URL is theirs (400), a
/// repository that can't be read is 422, as for a manual run.
fn lookup_error(e: trigger::Error) -> ApiError {
    match e {
        trigger::Error::Invalid(m) => ApiError::bad_request(m),
        trigger::Error::Fetch(m) | trigger::Error::NotVisible(m) => {
            ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, m)
        }
        e => ApiError::internal(e.to_string()),
    }
}
