//! Search for the UI's ⌘K palette (design/ui.md, section 5): projects, runs
//! and the failed jobs of those runs, by text, among what the caller may
//! read.

use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use kiln_api::{JobResult, Problem, Project, SearchJob, SearchResults};
use kiln_auth::Action;
use kiln_store::{RunFilter, TextQuery};
use serde::Deserialize;
use utoipa::IntoParams;
use uuid::Uuid;

use super::runs::to_api;
use super::{ApiError, ApiPath, ApiQuery, Caller};
use crate::App;

/// What to search for.
#[derive(Debug, Deserialize, IntoParams)]
#[serde(deny_unknown_fields)]
#[into_params(parameter_in = Query)]
pub(super) struct SearchQuery {
    /// The text: a project's name or repository; a run's number (`#12`),
    /// commit SHA prefix, branch or title.
    q: String,
    /// Only this project's runs and jobs.
    project: Option<String>,
    /// Most results of each kind: 10 by default, at most 50.
    limit: Option<u32>,
}

const DEFAULT_LIMIT: u32 = 10;
const MAX_LIMIT: u32 = 50;

/// Search projects, runs and failed jobs.
///
/// Projects match by name or repository URL; runs as the run lists' `q`
/// filter matches them; jobs are the failed jobs of the runs that matched.
/// Only what the caller may read is returned.
#[utoipa::path(
    get,
    path = "/orgs/{org}/search",
    // Public projects can be read without signing in (auth.md).
    security((), ("bearer_token" = []), ("session_cookie" = [])),
    tag = "runs",
    // Public and documented, but may still change (ui.md, section 3).
    extensions(("x-kiln-stability" = json!("experimental"))),
    params(("org" = String, Path, description = "Org name"), SearchQuery),
    responses(
        (status = OK, body = SearchResults),
        (status = BAD_REQUEST, body = Problem, content_type = "application/problem+json", description = "Bad limit"),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org"),
    )
)]
pub(super) async fn search(
    State(app): State<Arc<App>>,
    caller: Caller,
    ApiPath(org): ApiPath<String>,
    ApiQuery(q): ApiQuery<SearchQuery>,
) -> Result<Json<SearchResults>, ApiError> {
    let access = caller.org(&app, &org, Action::OrgBrowse).await?;
    let limit = match q.limit {
        None => DEFAULT_LIMIT,
        Some(0) => return Err(ApiError::bad_request("limit must be at least 1")),
        Some(n) => n.min(MAX_LIMIT),
    };
    let Some(text) = TextQuery::parse(&q.q) else {
        return Ok(Json(SearchResults::default()));
    };
    let scope = q.project.as_deref().filter(|p| !p.is_empty());

    let needle = q.q.trim().to_lowercase();
    let projects: Vec<Project> = app
        .store
        .list_projects(access.org(), access.visible())
        .await?
        .into_iter()
        .filter(|p| scope.is_none_or(|s| s == p.name))
        .filter(|p| {
            p.name.to_lowercase().contains(&needle) || p.repo_url.to_lowercase().contains(&needle)
        })
        .take(limit as usize)
        .map(|p| Project {
            name: p.name,
            repo_url: p.repo_url,
            default_branch: p.default_branch,
            public: p.public,
            history: None,
            slowest_job: None,
        })
        .collect();

    let filter = RunFilter {
        project: scope,
        projects: access.visible().ids(),
        text: Some(&text),
        ..RunFilter::default()
    };
    let runs = app
        .store
        .list_runs(access.org(), &filter, None, i64::from(limit))
        .await?;
    let ids: Vec<Uuid> = runs.iter().map(|r| r.id).collect();
    let mut jobs_by_run = app.store.jobs_of_runs(access.org(), &ids).await?;
    let mut jobs = Vec::new();
    let mut out_runs = Vec::with_capacity(runs.len());
    for run in runs {
        let run_jobs = jobs_by_run.remove(&run.id).unwrap_or_default();
        for j in &run_jobs {
            let failed = matches!(
                j.result,
                Some(JobResult::Failure | JobResult::Error | JobResult::TimedOut)
            ) && !j.allowed;
            if failed && jobs.len() < limit as usize {
                jobs.push(SearchJob {
                    project: run.project.clone(),
                    number: run.number,
                    run_title: run.title.clone(),
                    name: j.name.clone(),
                    result: j.result,
                    reason_code: j.reason_code,
                    reason: j.reason.clone(),
                    finished_at: j.finished_at,
                });
            }
        }
        out_runs.push(to_api(&org, run, run_jobs));
    }
    Ok(Json(SearchResults {
        projects,
        runs: out_runs,
        jobs,
    }))
}
