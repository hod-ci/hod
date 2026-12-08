//! The forges a server is connected to, and the repositories its GitHub
//! App can see: what the UI's "Add repository" offers
//! (design/connect-repository.md, sections 4 and 5).

use std::collections::HashMap;
use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use hod_api::{
    ForgejoForge, GitHubForge, GitHubRepositories, GitHubRepository, GitLabForge, OrgForges,
    Problem,
};
use hod_auth::Action;
use hod_forge::{ForgeSetup, StatusError};
use serde::Deserialize;
use utoipa::IntoParams;

use super::{ApiError, ApiPath, ApiQuery, Caller};
use crate::App;

/// The URL of `org`'s webhook for forge `kind`, at the server's public
/// URL: where the forge sends its events.
pub(super) fn webhook_url(app: &App, org: &str, kind: &str) -> String {
    format!(
        "{}{}/orgs/{}/webhooks/{kind}",
        app.public_url,
        hod_api::PREFIX,
        hod_api::path_segment(org)
    )
}

/// A forge that didn't answer: the server's upstream failed.
fn forge_error(doing: &str, e: &StatusError) -> ApiError {
    tracing::warn!(error = %e, "{doing}");
    ApiError::new(StatusCode::BAD_GATEWAY, format!("{doing}: {e}"))
}

/// List the forges the server is connected to. Experimental.
///
/// For each, how a repository on it is connected to Hod: the GitHub App's
/// install page, or the webhook to add on GitLab and Forgejo. A forge the
/// server has no settings for is left out. When GitHub doesn't say what the
/// App is called, its entry has no slug or install page, and `note` says
/// why. Needs the org's `owner` role.
#[utoipa::path(
    get,
    path = "/orgs/{org}/forges",
    tag = "projects",
    extensions(("x-hod-stability" = json!("experimental"))),
    params(("org" = String, Path, description = "Org name")),
    responses(
        (status = OK, body = OrgForges),
        (status = FORBIDDEN, body = Problem, content_type = "application/problem+json", description = "Not an owner of the org"),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org"),
    )
)]
pub(super) async fn list_forges(
    State(app): State<Arc<App>>,
    caller: Caller,
    ApiPath(org): ApiPath<String>,
) -> Result<Json<OrgForges>, ApiError> {
    caller.org(&app, &org, Action::ProjectAdd).await?;
    let mut out = OrgForges::default();
    for forge in app.forges.iter() {
        let kind = forge.kind();
        let webhook_url = webhook_url(&app, &org, kind);
        let setup = match forge.setup().await {
            Ok(setup) => setup,
            // GitHub's `GET /app` failed: the App is still there, without
            // its install page.
            Err(e) if kind == "github" => {
                tracing::warn!(error = %e, "asking GitHub about the App failed");
                out.github = Some(GitHubForge {
                    app_slug: None,
                    install_url: None,
                    webhook_url,
                    note: Some(format!("GitHub didn't say what the App is called: {e}")),
                });
                continue;
            }
            Err(e) => {
                tracing::warn!(kind, error = %e, "asking a forge how to connect to it failed");
                continue;
            }
        };
        let strings = |v: Vec<&'static str>| v.into_iter().map(String::from).collect();
        match (kind, setup) {
            ("github", ForgeSetup::App { slug, install_url }) => {
                out.github = Some(GitHubForge {
                    app_slug: Some(slug),
                    install_url: Some(install_url),
                    webhook_url,
                    note: None,
                });
            }
            ("gitlab", ForgeSetup::Webhook { url, events, auth }) => {
                out.gitlab = Some(GitLabForge {
                    url,
                    webhook_url,
                    events: strings(events),
                    auth: strings(auth),
                });
            }
            ("forgejo", ForgeSetup::Webhook { url, events, .. }) => {
                out.forgejo = Some(ForgejoForge {
                    url,
                    webhook_url,
                    events: strings(events),
                });
            }
            (kind, setup) => {
                tracing::warn!(kind, ?setup, "a forge Hod can't describe to the UI");
            }
        }
    }
    Ok(Json(out))
}

/// Asking for the GitHub App's repositories.
#[derive(Debug, Deserialize, IntoParams)]
#[serde(deny_unknown_fields)]
#[into_params(parameter_in = Query)]
pub(super) struct RepositoriesQuery {
    /// Ask GitHub again, instead of the list kept for a minute.
    #[serde(default)]
    refresh: bool,
}

/// List the repositories the GitHub App can see. Experimental.
///
/// Every repository of every installation of the App, sorted by name, each
/// with the project it is in this org, if it is one. Archived repositories
/// are listed too, marked `archived`. An installation whose repositories
/// couldn't be listed is named in `failed`, and the others are listed. The
/// list is kept for a minute; `refresh=true` asks GitHub again. Needs the
/// org's `owner` role.
#[utoipa::path(
    get,
    path = "/orgs/{org}/forges/github/repositories",
    tag = "projects",
    extensions(("x-hod-stability" = json!("experimental"))),
    params(("org" = String, Path, description = "Org name"), RepositoriesQuery),
    responses(
        (status = OK, body = GitHubRepositories),
        (status = FORBIDDEN, body = Problem, content_type = "application/problem+json", description = "Not an owner of the org"),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org, or no GitHub App configured"),
        (status = BAD_GATEWAY, body = Problem, content_type = "application/problem+json", description = "GitHub refused or didn't answer, for every installation"),
    )
)]
pub(super) async fn list_github_repositories(
    State(app): State<Arc<App>>,
    caller: Caller,
    ApiPath(org): ApiPath<String>,
    ApiQuery(q): ApiQuery<RepositoriesQuery>,
) -> Result<Json<GitHubRepositories>, ApiError> {
    let access = caller.org(&app, &org, Action::ProjectAdd).await?;
    let Some(github) = app.forges.by_kind("github") else {
        return Err(ApiError::not_found("no GitHub App is configured"));
    };
    let listed = github
        .app_repositories(q.refresh)
        .await
        .map_err(|e| forge_error("listing the GitHub App's repositories", &e))?;
    for f in &listed.failed {
        tracing::warn!(account = %f.account, reason = %f.reason, "listing a GitHub App installation's repositories failed");
    }
    let repos = listed.repos;
    // A repository is a project by its GitHub ID, or, for a project from
    // before Hod knew the ID, by its URL, which a run would adopt.
    let mut by_id = HashMap::new();
    let mut by_key = HashMap::new();
    for p in app
        .store
        .list_projects(access.org(), &hod_store::Visible::All, None)
        .await?
    {
        match (p.forge.as_deref(), p.forge_repo_id) {
            (Some("github"), Some(id)) => {
                by_id.insert(id, p.name);
            }
            (None, _) => {
                if let Ok(key) = hod_store::repo_key(&p.repo_url) {
                    by_key.insert(key, p.name);
                }
            }
            _ => {}
        }
    }
    let repositories = repos
        .into_iter()
        .map(|r| {
            let project = by_id.get(&r.id).cloned().or_else(|| {
                let key = hod_store::repo_key(&r.clone_url).ok()?;
                by_key.get(&key).cloned()
            });
            GitHubRepository {
                id: r.id.to_string(),
                full_name: r.full_name,
                url: r.clone_url,
                private: r.private,
                archived: r.archived,
                project,
            }
        })
        .collect();
    let failed = listed
        .failed
        .into_iter()
        .map(|f| hod_api::FailedInstallation {
            account: f.account,
            reason: f.reason,
        })
        .collect();
    Ok(Json(GitHubRepositories {
        repositories,
        failed,
    }))
}
