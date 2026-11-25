//! The public REST API under `/api/v1` (docs/design/rest-api.md). Types are
//! in `kiln-api`; the OpenAPI document is generated from the handlers'
//! `#[utoipa::path]` annotations and committed as `api/openapi.json`.
//!
//! Every route needs the admin token, except forge webhooks, which are
//! signed instead. Errors are RFC 9457 problem details.

use std::sync::{Arc, OnceLock};

use axum::extract::rejection::{JsonRejection, PathRejection, QueryRejection};
use axum::extract::{FromRequest, FromRequestParts, Request, State};
use axum::http::request::Parts;
use axum::http::{HeaderName, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router};
use kiln_api::{
    CreateRunnerToken, Delivery, DeliveryList, DeliveryStatus, Job, JobAttempt, JobStatus,
    LOG_COMPLETE, LOG_NEXT_OFFSET, PROBLEM_JSON, Problem, Project, ProjectList, RerunJobs,
    RerunRequest, Run, RunPage, RunStatus, RunnerList, RunnerSummary, RunnerToken, RunnerTokenList,
    ServerInfo, TriggerRun,
};
use kiln_forge::{Hook, WebhookError};
use kiln_store::NewDelivery;
use kiln_store::{OrgId, RunFilter};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use utoipa::openapi::security::{Http, HttpAuthScheme, SecurityScheme};
use utoipa::{IntoParams, Modify, OpenApi};
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use crate::auth::AuthError;
use crate::{App, VERSION, scheduler, trigger};

mod schedules;

/// Runs per page when the caller doesn't say.
const DEFAULT_LIMIT: u32 = 50;
/// The most runs per page.
const MAX_LIMIT: u32 = 500;

#[derive(OpenApi)]
#[openapi(
    info(
        title = "Kiln API",
        description = "The public API of a Kiln server: trigger, read, list, cancel and rerun runs, read jobs and their logs, and receive forge webhooks. Conventions: docs/design/rest-api.md. Until Kiln 0.1, v1 may change in ways that break clients.",
    ),
    modifiers(&AdminToken),
    security(("admin_token" = [])),
    components(schemas(Problem, kiln_api::LogText, kiln_api::LogEnd)),
)]
struct ApiDoc;

/// Declares the admin bearer token.
struct AdminToken;

impl Modify for AdminToken {
    fn modify(&self, openapi: &mut utoipa::openapi::OpenApi) {
        let components = openapi.components.get_or_insert_with(Default::default);
        components.add_security_scheme(
            "admin_token",
            SecurityScheme::Http(Http::new(HttpAuthScheme::Bearer)),
        );
    }
}

/// The API's routes, with their OpenAPI paths, under `/api/v1`.
fn routes() -> OpenApiRouter<Arc<App>> {
    let v1 = OpenApiRouter::new()
        .routes(routes!(server_info))
        .routes(routes!(trigger_run, list_runs))
        .routes(routes!(list_projects))
        .routes(routes!(list_project_runs))
        .routes(routes!(get_run))
        .routes(routes!(cancel_run))
        .routes(routes!(rerun_run))
        .routes(routes!(get_job))
        .routes(routes!(get_log))
        .routes(routes!(stream_log))
        .routes(routes!(get_service_log))
        .routes(routes!(stream_service_log))
        .routes(routes!(forgejo_webhook))
        .routes(routes!(github_webhook))
        .routes(routes!(list_deliveries))
        .routes(routes!(create_runner_token, list_runner_tokens))
        .routes(routes!(delete_runner_token))
        .routes(routes!(list_runners))
        .routes(routes!(delete_runner))
        .routes(routes!(schedules::list_schedules))
        .routes(routes!(schedules::create_schedule))
        .routes(routes!(
            schedules::get_schedule,
            schedules::update_schedule,
            schedules::delete_schedule
        ))
        .routes(routes!(schedules::pause_schedule))
        .routes(routes!(schedules::resume_schedule))
        .routes(routes!(schedules::run_schedule))
        .routes(routes!(schedules::list_fires));
    OpenApiRouter::with_openapi(ApiDoc::openapi()).nest(kiln_api::PREFIX, v1)
}

/// The OpenAPI document, as pretty JSON. Committed as `api/openapi.json`.
pub fn openapi_json() -> String {
    let mut doc = routes().into_openapi();
    // The API's version, not the server's: it changes only with the API.
    doc.info.version = "v1".into();
    doc.info.license = None;
    let mut s = doc
        .to_pretty_json()
        .expect("the OpenAPI document serializes");
    s.push('\n');
    s
}

/// The largest request body: webhook payloads list commits and can be big.
const MAX_BODY: usize = 5 << 20;

/// The API's axum routes.
pub(crate) fn router() -> Router<Arc<App>> {
    let (router, _) = routes().split_for_parts();
    router
        .layer(axum::extract::DefaultBodyLimit::max(MAX_BODY))
        .route(
            "/api/v1/openapi.json",
            axum::routing::get(|| async {
                static DOC: OnceLock<String> = OnceLock::new();
                (
                    [(header::CONTENT_TYPE, "application/json")],
                    DOC.get_or_init(openapi_json).clone(),
                )
            }),
        )
        .route(
            "/api/{*rest}",
            axum::routing::any(|| async { ApiError::not_found("no such API route") }),
        )
}

// ---- Errors -------------------------------------------------------------

/// An error response: RFC 9457 problem details.
#[derive(Debug)]
pub(crate) struct ApiError {
    status: StatusCode,
    detail: String,
}

impl ApiError {
    pub(crate) fn new(status: StatusCode, detail: impl Into<String>) -> Self {
        ApiError {
            status,
            detail: detail.into(),
        }
    }

    pub(crate) fn bad_request(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, detail)
    }

    pub(crate) fn not_found(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, detail)
    }

    fn from_scheduler(e: scheduler::Error) -> Self {
        match e {
            scheduler::Error::NotFound => ApiError::not_found("the run is gone"),
            scheduler::Error::Conflict(m) => Self::new(StatusCode::CONFLICT, m),
            scheduler::Error::Nothing(m) => Self::new(StatusCode::UNPROCESSABLE_ENTITY, m),
            e => ApiError::internal(e),
        }
    }

    /// Logs a server-side failure and returns a generic error, so database
    /// details don't reach callers.
    pub(crate) fn internal(e: impl std::fmt::Display) -> Self {
        tracing::error!(error = %e, "request failed");
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal error; see the server log",
        )
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let problem = Problem {
            kind: "about:blank".into(),
            title: self
                .status
                .canonical_reason()
                .unwrap_or("Error")
                .to_string(),
            status: self.status.as_u16(),
            detail: self.detail,
        };
        let mut r = (self.status, Json(problem)).into_response();
        r.headers_mut()
            .insert(header::CONTENT_TYPE, HeaderValue::from_static(PROBLEM_JSON));
        if self.status == StatusCode::UNAUTHORIZED {
            r.headers_mut()
                .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
        }
        r
    }
}

impl From<kiln_store::Error> for ApiError {
    fn from(e: kiln_store::Error) -> Self {
        ApiError::internal(e)
    }
}

// ---- Extractors ---------------------------------------------------------

/// The caller presented the admin token.
pub(crate) struct Admin;

impl FromRequestParts<Arc<App>> for Admin {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, app: &Arc<App>) -> Result<Self, ApiError> {
        match app.admin.verify(&parts.headers) {
            Ok(()) => Ok(Admin),
            Err(AuthError::Missing) => Err(ApiError::new(
                StatusCode::UNAUTHORIZED,
                "missing bearer token (Authorization: Bearer <admin token>)",
            )),
            Err(AuthError::Invalid) => Err(ApiError::new(StatusCode::FORBIDDEN, "invalid token")),
        }
    }
}

/// `axum::Json`, with problem-details rejections.
pub(crate) struct ApiJson<T>(T);

impl<S: Send + Sync, T: DeserializeOwned> FromRequest<S> for ApiJson<T> {
    type Rejection = ApiError;

    async fn from_request(req: Request, state: &S) -> Result<Self, ApiError> {
        Json::<T>::from_request(req, state)
            .await
            .map(|Json(v)| ApiJson(v))
            // 400 for every malformed body (axum says 422 for missing or
            // unknown fields); 422 is kept for requests the server can't
            // carry out, such as a commit it can't fetch.
            .map_err(|e: JsonRejection| ApiError::bad_request(e.body_text()))
    }
}

/// `axum::extract::Path`, with problem-details rejections.
pub(crate) struct ApiPath<T>(T);

impl<S: Send + Sync, T: DeserializeOwned + Send> FromRequestParts<S> for ApiPath<T> {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, ApiError> {
        axum::extract::Path::<T>::from_request_parts(parts, state)
            .await
            .map(|p| ApiPath(p.0))
            .map_err(|e: PathRejection| ApiError::new(e.status(), e.body_text()))
    }
}

/// `axum::extract::Query`, with problem-details rejections.
pub(crate) struct ApiQuery<T>(T);

impl<S: Send + Sync, T: DeserializeOwned> FromRequestParts<S> for ApiQuery<T> {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, ApiError> {
        axum::extract::Query::<T>::from_request_parts(parts, state)
            .await
            .map(|q| ApiQuery(q.0))
            .map_err(|e: QueryRejection| ApiError::new(e.status(), e.body_text()))
    }
}

// ---- Handlers -----------------------------------------------------------

/// The server's version and default org.
#[utoipa::path(
    get,
    path = "/server",
    tag = "server",
    responses(
        (status = OK, body = ServerInfo),
        (status = UNAUTHORIZED, body = Problem, content_type = "application/problem+json", description = "No token"),
        (status = FORBIDDEN, body = Problem, content_type = "application/problem+json", description = "Wrong token"),
    )
)]
async fn server_info(State(app): State<Arc<App>>, _: Admin) -> Json<ServerInfo> {
    Json(ServerInfo {
        version: VERSION.to_string(),
        org: app.org_name.clone(),
    })
}

/// Start a manual run of a repository at a commit.
///
/// The server fetches `.kiln/pipeline.yaml` at that commit, compiles it, and
/// stores the run with its jobs; jobs with nothing to wait for are queued at
/// once. The project is created on the first trigger for a repository URL.
#[utoipa::path(
    post,
    path = "/orgs/{org}/runs",
    tag = "runs",
    params(("org" = String, Path, description = "Org name")),
    request_body = TriggerRun,
    responses(
        (status = CREATED, body = Run, description = "The new run, with its jobs",
         headers(("location" = String, description = "The run's URL path"))),
        (status = BAD_REQUEST, body = Problem, content_type = "application/problem+json",
         description = "Bad repository URL, SHA or ref, or a pipeline that doesn't compile"),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org"),
        (status = UNPROCESSABLE_ENTITY, body = Problem, content_type = "application/problem+json",
         description = "The repository, commit or pipeline file couldn't be fetched"),
    )
)]
async fn trigger_run(
    State(app): State<Arc<App>>,
    _: Admin,
    ApiPath(org): ApiPath<String>,
    ApiJson(req): ApiJson<TriggerRun>,
) -> Result<Response, ApiError> {
    let org_id = org_id(&app, &org).await?;
    let (repo_url, sha, git_ref) = (req.repo_url.trim(), req.sha.trim(), req.git_ref.trim());
    let id = trigger::trigger(&app, org_id, repo_url, sha, git_ref)
        .await
        .map_err(|e| match e {
            trigger::Error::Invalid(m) | trigger::Error::Pipeline(m) => ApiError::bad_request(m),
            trigger::Error::Fetch(m) | trigger::Error::NoPipeline(m) => {
                ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, m)
            }
            e @ (trigger::Error::Internal(_) | trigger::Error::AlreadyDone) => {
                ApiError::internal(e.to_string())
            }
        })?;
    tracing::info!(run = %id, repo = %repo_url, sha = %sha, "run triggered");
    let (run, jobs) = app
        .store
        .get_run(org_id, id)
        .await?
        .ok_or_else(|| ApiError::internal(format!("run {id} vanished")))?;
    let run = run_to_api(&app, &org, org_id, run, jobs).await?;
    let location = kiln_api::run_path(&org, &run.project, run.number);
    Ok((
        StatusCode::CREATED,
        [(header::LOCATION, location)],
        Json(run),
    )
        .into_response())
}

/// Paging through an org's runs.
#[derive(Debug, Deserialize, IntoParams)]
#[serde(deny_unknown_fields)]
#[into_params(parameter_in = Query)]
struct ListQuery {
    /// Only this project's runs.
    project: Option<String>,
    /// Only runs for this branch (`main`) or full ref (`refs/tags/v1.0`).
    #[serde(rename = "ref")]
    #[param(rename = "ref")]
    git_ref: Option<String>,
    /// Only runs of this commit (the full SHA).
    sha: Option<String>,
    /// Most runs to return: 50 by default, at most 500.
    limit: Option<u32>,
    /// `next_cursor` from the previous page.
    cursor: Option<String>,
}

/// The full ref a `ref` query parameter names: a bare branch name gets
/// `refs/heads/`. Empty means any.
fn full_ref(r: Option<&str>) -> Option<String> {
    let r = r.filter(|r| !r.is_empty())?;
    Some(if r.starts_with("refs/") {
        r.to_string()
    } else {
        format!("refs/heads/{r}")
    })
}

/// Paging through one project's runs.
#[derive(Debug, Deserialize, IntoParams)]
#[serde(deny_unknown_fields)]
#[into_params(parameter_in = Query)]
struct PageQuery {
    /// Only runs for this branch (`main`) or full ref (`refs/tags/v1.0`).
    #[serde(rename = "ref")]
    #[param(rename = "ref")]
    git_ref: Option<String>,
    /// Only runs of this commit (the full SHA).
    sha: Option<String>,
    /// Most runs to return: 50 by default, at most 500.
    limit: Option<u32>,
    /// `next_cursor` from the previous page.
    cursor: Option<String>,
}

/// List an org's runs, newest first, without their jobs.
#[utoipa::path(
    get,
    path = "/orgs/{org}/runs",
    tag = "runs",
    params(("org" = String, Path, description = "Org name"), ListQuery),
    responses(
        (status = OK, body = RunPage),
        (status = BAD_REQUEST, body = Problem, content_type = "application/problem+json", description = "Bad limit or cursor"),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org"),
    )
)]
async fn list_runs(
    State(app): State<Arc<App>>,
    _: Admin,
    ApiPath(org): ApiPath<String>,
    ApiQuery(q): ApiQuery<ListQuery>,
) -> Result<Json<RunPage>, ApiError> {
    let org_id = org_id(&app, &org).await?;
    let git_ref = full_ref(q.git_ref.as_deref());
    let filter = RunFilter {
        project: q.project.as_deref().filter(|p| !p.is_empty()),
        git_ref: git_ref.as_deref(),
        sha: q.sha.as_deref().filter(|s| !s.is_empty()),
    };
    page(&app, &org, org_id, &filter, q.limit, q.cursor.as_deref()).await
}

/// List a project's runs, newest first, without their jobs.
#[utoipa::path(
    get,
    path = "/orgs/{org}/projects/{project}/runs",
    tag = "runs",
    params(
        ("org" = String, Path, description = "Org name"),
        ("project" = String, Path, description = "Project name"),
        PageQuery,
    ),
    responses(
        (status = OK, body = RunPage),
        (status = BAD_REQUEST, body = Problem, content_type = "application/problem+json", description = "Bad limit or cursor"),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org or project"),
    )
)]
async fn list_project_runs(
    State(app): State<Arc<App>>,
    _: Admin,
    ApiPath((org, project)): ApiPath<(String, String)>,
    ApiQuery(q): ApiQuery<PageQuery>,
) -> Result<Json<RunPage>, ApiError> {
    let org_id = org_id(&app, &org).await?;
    if !app.store.project_exists(org_id, &project).await? {
        return Err(ApiError::not_found(format!("no project {project:?}")));
    }
    let git_ref = full_ref(q.git_ref.as_deref());
    let filter = RunFilter {
        project: Some(&project),
        git_ref: git_ref.as_deref(),
        sha: q.sha.as_deref().filter(|s| !s.is_empty()),
    };
    page(&app, &org, org_id, &filter, q.limit, q.cursor.as_deref()).await
}

/// Filtering an org's projects.
#[derive(Debug, Deserialize, IntoParams)]
#[serde(deny_unknown_fields)]
#[into_params(parameter_in = Query)]
struct ProjectQuery {
    /// Only the project for this repository, whatever URL names it:
    /// `git@github.com:acme/app.git` finds the project for
    /// `https://github.com/acme/app`. Host and path are compared without
    /// case, scheme, user, port or `.git`.
    repo: Option<String>,
}

/// List an org's projects, sorted by name.
#[utoipa::path(
    get,
    path = "/orgs/{org}/projects",
    tag = "projects",
    params(("org" = String, Path, description = "Org name"), ProjectQuery),
    responses(
        (status = OK, body = ProjectList),
        (status = BAD_REQUEST, body = Problem, content_type = "application/problem+json", description = "`repo` is not a repository URL"),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org"),
    )
)]
async fn list_projects(
    State(app): State<Arc<App>>,
    _: Admin,
    ApiPath(org): ApiPath<String>,
    ApiQuery(q): ApiQuery<ProjectQuery>,
) -> Result<Json<ProjectList>, ApiError> {
    let org_id = org_id(&app, &org).await?;
    let want = match q.repo.as_deref().filter(|r| !r.is_empty()) {
        None => None,
        Some(r) => Some(
            kiln_api::repo_key(r)
                .ok_or_else(|| ApiError::bad_request(format!("{r:?} is not a repository URL")))?,
        ),
    };
    let projects = app
        .store
        .list_projects(org_id)
        .await?
        .into_iter()
        .filter(|p| want.is_none() || kiln_api::repo_key(&p.repo_url) == want)
        .map(|p| Project {
            name: p.name,
            repo_url: p.repo_url,
            default_branch: p.default_branch,
        })
        .collect();
    Ok(Json(ProjectList { projects }))
}

/// Get a run and its jobs.
#[utoipa::path(
    get,
    path = "/orgs/{org}/projects/{project}/runs/{number}",
    tag = "runs",
    params(
        ("org" = String, Path, description = "Org name"),
        ("project" = String, Path, description = "Project name"),
        ("number" = i64, Path, description = "Run number within the project"),
    ),
    responses(
        (status = OK, body = Run),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org, project or run"),
    )
)]
async fn get_run(
    State(app): State<Arc<App>>,
    _: Admin,
    ApiPath((org, project, number)): ApiPath<(String, String, i64)>,
) -> Result<Json<Run>, ApiError> {
    let org_id = org_id(&app, &org).await?;
    let (run, jobs) = find_run(&app, org_id, &project, number).await?;
    Ok(Json(run_to_api(&app, &org, org_id, run, jobs).await?))
}

/// Cancel a run.
///
/// Jobs that haven't started never will, and running jobs are stopped.
/// Cancelling a finished run changes nothing.
#[utoipa::path(
    post,
    path = "/orgs/{org}/projects/{project}/runs/{number}/cancel",
    tag = "runs",
    params(
        ("org" = String, Path, description = "Org name"),
        ("project" = String, Path, description = "Project name"),
        ("number" = i64, Path, description = "Run number within the project"),
    ),
    responses(
        (status = OK, body = Run, description = "The run after cancelling"),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org, project or run"),
    )
)]
async fn cancel_run(
    State(app): State<Arc<App>>,
    _: Admin,
    ApiPath((org, project, number)): ApiPath<(String, String, i64)>,
) -> Result<Json<Run>, ApiError> {
    let org_id = org_id(&app, &org).await?;
    let (run, _) = find_run(&app, org_id, &project, number).await?;
    scheduler::cancel_run(&app.store, org_id, run.id)
        .await
        .map_err(ApiError::from_scheduler)?;
    tracing::info!(run = %run.id, "run cancelled");
    let (run, jobs) = find_run(&app, org_id, &project, number).await?;
    let id = run.id;
    let mut out = to_api(&org, run, jobs);
    with_outputs(&app, org_id, id, &mut out.jobs).await?;
    Ok(Json(out))
}

/// Rerun an ended run's failed jobs, or all of its jobs.
///
/// Starts the run's next attempt (`attempt` goes up by one). With
/// `{"jobs": "failed"}`, the default (an empty body works too), the jobs
/// that ended with `failure`, `error`, `cancelled` or `timed_out` run again,
/// with every job that needs them; jobs that succeeded keep their results
/// and outputs. With `{"jobs": "all"}`, every job runs again.
#[utoipa::path(
    post,
    path = "/orgs/{org}/projects/{project}/runs/{number}/rerun",
    tag = "runs",
    params(
        ("org" = String, Path, description = "Org name"),
        ("project" = String, Path, description = "Project name"),
        ("number" = i64, Path, description = "Run number within the project"),
    ),
    request_body(content = Option<RerunRequest>, description = "Which jobs; `failed` when absent"),
    responses(
        (status = OK, body = Run, description = "The run, in its new attempt"),
        (status = BAD_REQUEST, body = Problem, content_type = "application/problem+json", description = "Malformed body"),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org, project or run"),
        (status = CONFLICT, body = Problem, content_type = "application/problem+json", description = "The run hasn't ended"),
        (status = UNPROCESSABLE_ENTITY, body = Problem, content_type = "application/problem+json", description = "No job failed: nothing to rerun"),
    )
)]
async fn rerun_run(
    State(app): State<Arc<App>>,
    _: Admin,
    ApiPath((org, project, number)): ApiPath<(String, String, i64)>,
    body: axum::body::Bytes,
) -> Result<Json<Run>, ApiError> {
    let req: RerunRequest = if body.iter().all(u8::is_ascii_whitespace) {
        RerunRequest::default()
    } else {
        serde_json::from_slice(&body).map_err(|e| ApiError::bad_request(e.to_string()))?
    };
    let org_id = org_id(&app, &org).await?;
    let (run, _) = find_run(&app, org_id, &project, number).await?;
    let which = match req.jobs {
        RerunJobs::Failed => scheduler::Rerun::Failed,
        RerunJobs::All => scheduler::Rerun::All,
    };
    let attempt = scheduler::rerun(&app.store, org_id, run.id, which.clone())
        .await
        .map_err(ApiError::from_scheduler)?;
    tracing::info!(run = %run.id, attempt, ?which, "run rerun");
    let (run, jobs) = find_run(&app, org_id, &project, number).await?;
    Ok(Json(run_to_api(&app, &org, org_id, run, jobs).await?))
}

/// Get a job of a run, with its attempts.
#[utoipa::path(
    get,
    path = "/orgs/{org}/projects/{project}/runs/{number}/jobs/{job}",
    tag = "runs",
    params(
        ("org" = String, Path, description = "Org name"),
        ("project" = String, Path, description = "Project name"),
        ("number" = i64, Path, description = "Run number within the project"),
        ("job" = String, Path, description = "Job name"),
    ),
    responses(
        (status = OK, body = Job),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org, project, run or job"),
    )
)]
async fn get_job(
    State(app): State<Arc<App>>,
    _: Admin,
    ApiPath((org, project, number, job)): ApiPath<(String, String, i64, String)>,
) -> Result<Json<Job>, ApiError> {
    let org_id = org_id(&app, &org).await?;
    let (run, jobs) = find_run(&app, org_id, &project, number).await?;
    let job = jobs
        .into_iter()
        .find(|j| j.name == job)
        .ok_or_else(|| ApiError::not_found(format!("run {project}#{number} has no job {job:?}")))?;
    let job_id = job.id;
    let attempts = app.store.job_attempts(org_id, job_id).await?;
    let job = with_hints(&app, org_id, &project, vec![job])
        .await?
        .remove(0);
    let mut api = [job_to_api(job)];
    with_outputs(&app, org_id, run.id, &mut api).await?;
    let [mut api] = api;
    let mut out = Vec::with_capacity(attempts.len());
    for a in attempts {
        let steps = app.store.job_steps(org_id, job_id, a.attempt).await?;
        let services = app
            .store
            .job_services(org_id, job_id, a.attempt)
            .await?
            .into_iter()
            .map(service_to_api)
            .collect::<Result<_, _>>()
            .map_err(ApiError::internal)?;
        out.push(JobAttempt {
            attempt: a.attempt,
            run_attempt: a.run_attempt,
            runner_id: a.runner_id.map(|r| r.to_string()),
            assigned_at: a.assigned_at,
            started_at: a.started_at,
            finished_at: a.finished_at,
            result: a.result,
            reason_code: a.reason_code,
            reason: a.reason,
            steps,
            services,
        });
    }
    api.attempts = out;
    Ok(Json(api))
}

/// Where to read a job's log from.
#[derive(Debug, Deserialize, IntoParams)]
#[serde(deny_unknown_fields)]
#[into_params(parameter_in = Query)]
struct LogQuery {
    /// Byte offset to read from; 0 by default.
    offset: Option<u64>,
    /// Which attempt's log: the latest by default.
    attempt: Option<i32>,
}

/// Read a job's log from a byte offset.
///
/// Poll with the offset from the `kiln-log-next-offset` header to follow a
/// running job, until `kiln-log-complete` is `true`. Each attempt has its
/// own log; `attempt` picks an earlier one.
#[utoipa::path(
    get,
    path = "/orgs/{org}/projects/{project}/runs/{number}/jobs/{job}/log",
    tag = "runs",
    params(
        ("org" = String, Path, description = "Org name"),
        ("project" = String, Path, description = "Project name"),
        ("number" = i64, Path, description = "Run number within the project"),
        ("job" = String, Path, description = "Job name"),
        LogQuery,
    ),
    responses(
        (status = OK, content_type = "text/plain", body = String,
         description = "Log bytes from the offset, ANSI codes kept; may be empty",
         headers(
             ("kiln-log-next-offset" = u64, description = "Offset to read from next"),
             ("kiln-log-complete" = bool, description = "True when the attempt has ended and this response reaches the end of its log"),
         )),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org, project, run, job or attempt"),
    )
)]
async fn get_log(
    State(app): State<Arc<App>>,
    _: Admin,
    ApiPath((org, project, number, job)): ApiPath<(String, String, i64, String)>,
    ApiQuery(q): ApiQuery<LogQuery>,
) -> Result<Response, ApiError> {
    let (org_id, job, attempt) = log_attempt(&app, &org, &project, number, &job, q.attempt).await?;
    let offset = q.offset.unwrap_or(0);
    // A job back in the queue will have a new attempt: followers keep
    // following.
    let ended = attempt < job.attempt || job.status == JobStatus::Ended;
    let (data, complete) = read_log(&app, org_id, job.id, attempt, None, offset, ended)
        .await
        .map_err(ApiError::internal)?;
    let next = offset + data.len() as u64;
    Ok((
        [
            (
                header::CONTENT_TYPE,
                "text/plain; charset=utf-8".to_string(),
            ),
            (HeaderName::from_static(LOG_NEXT_OFFSET), next.to_string()),
            (HeaderName::from_static(LOG_COMPLETE), complete.to_string()),
        ],
        data,
    )
        .into_response())
}

/// `job`'s `attempt`'s log from `offset`, and whether that reaches the end
/// of an attempt that has ended. A running attempt's log is in the
/// database; an ended one's moves to blob storage (logs.rs). Any server can
/// read either.
/// The org, job and attempt a log request names: the latest attempt
/// unless `attempt` names another.
async fn log_attempt(
    app: &App,
    org: &str,
    project: &str,
    number: i64,
    job: &str,
    attempt: Option<i32>,
) -> Result<(OrgId, kiln_store::Job, i32), ApiError> {
    let org_id = org_id(app, org).await?;
    let (_, jobs) = find_run(app, org_id, project, number).await?;
    let job = jobs
        .into_iter()
        .find(|j| j.name == job)
        .ok_or_else(|| ApiError::not_found(format!("run {project}#{number} has no job {job:?}")))?;
    let attempt = match attempt {
        None => job.attempt,
        Some(a) if (1..=job.attempt).contains(&a) => a,
        Some(a) => {
            return Err(ApiError::not_found(format!(
                "job {:?} has no attempt {a} (it has {})",
                job.name, job.attempt
            )));
        }
    };
    Ok((org_id, job, attempt))
}

/// Follow a job's log as Server-Sent Events.
///
/// Sends the attempt's log from the offset, then live, as `log` events
/// (`LogText`) whose `id` is the byte offset after them; reconnecting with
/// `Last-Event-ID` resumes exactly there. Once the attempt has ended and
/// its whole log was sent, an `end` event (`LogEnd`) closes the stream. A
/// comment every 15 s keeps idle streams open through proxies.
#[utoipa::path(
    get,
    path = "/orgs/{org}/projects/{project}/runs/{number}/jobs/{job}/log/stream",
    tag = "runs",
    params(
        ("org" = String, Path, description = "Org name"),
        ("project" = String, Path, description = "Project name"),
        ("number" = i64, Path, description = "Run number within the project"),
        ("job" = String, Path, description = "Job name"),
        ("Last-Event-ID" = Option<u64>, Header, description = "Offset to resume from; wins over `offset`"),
        LogQuery,
    ),
    responses(
        (status = OK, content_type = "text/event-stream", body = String,
         description = "`log` events with `LogText` data, then one `end` event with `LogEnd` data"),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org, project, run, job or attempt"),
    )
)]
async fn stream_log(
    State(app): State<Arc<App>>,
    _: Admin,
    headers: axum::http::HeaderMap,
    ApiPath((org, project, number, job)): ApiPath<(String, String, i64, String)>,
    ApiQuery(q): ApiQuery<LogQuery>,
) -> Result<Response, ApiError> {
    let (org_id, job, attempt) = log_attempt(&app, &org, &project, number, &job, q.attempt).await?;
    let offset = headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse().ok())
        .or(q.offset)
        .unwrap_or(0);
    let sse = crate::log_stream::stream(app.clone(), org_id, job.id, attempt, None, offset);
    // nginx buffers responses unless told not to.
    Ok((
        [(
            HeaderName::from_static("x-accel-buffering"),
            HeaderValue::from_static("no"),
        )],
        sse,
    )
        .into_response())
}

fn service_to_api(s: kiln_store::logs::Service) -> Result<kiln_api::Service, String> {
    Ok(kiln_api::Service {
        name: s.name,
        image: s.image,
        status: s.status.parse()?,
        exit_code: s.exit_code,
        ready_at: s.ready_at,
        exited_at: s.exited_at,
    })
}

/// The job a service log request names, checked against its pipeline:
/// the service must be one of the job's.
async fn service_attempt(
    app: &App,
    org: &str,
    project: &str,
    number: i64,
    job: &str,
    service: &str,
    attempt: Option<i32>,
) -> Result<(OrgId, kiln_store::Job, i32), ApiError> {
    let (org_id, job, attempt) = log_attempt(app, org, project, number, job, attempt).await?;
    let data = app
        .store
        .assignment_data(org_id, job.id)
        .await?
        .ok_or_else(|| ApiError::not_found(format!("no job {:?}", job.name)))?;
    let pipeline =
        <kiln_pipeline::ir::Pipeline as buffa::Message>::decode_from_slice(&data.pipeline_ir)
            .map_err(|e| ApiError::internal(format!("the run's pipeline is unreadable: {e}")))?;
    let declared = pipeline
        .jobs
        .iter()
        .find(|j| j.name == job.name)
        .is_some_and(|j| j.services.iter().any(|s| s.name == service));
    if !declared {
        return Err(ApiError::not_found(format!(
            "job {:?} has no service {service:?}",
            job.name
        )));
    }
    Ok((org_id, job, attempt))
}

/// Read a job's service's log from a byte offset.
///
/// Like the job's log (`…/jobs/{job}/log`): poll with the offset from the
/// `kiln-log-next-offset` header until `kiln-log-complete` is `true`. A
/// service's log is what it wrote while its job ran.
#[utoipa::path(
    get,
    path = "/orgs/{org}/projects/{project}/runs/{number}/jobs/{job}/services/{service}/log",
    tag = "runs",
    params(
        ("org" = String, Path, description = "Org name"),
        ("project" = String, Path, description = "Project name"),
        ("number" = i64, Path, description = "Run number within the project"),
        ("job" = String, Path, description = "Job name"),
        ("service" = String, Path, description = "Service name"),
        LogQuery,
    ),
    responses(
        (status = OK, content_type = "text/plain", body = String,
         description = "Log bytes from the offset, ANSI codes kept; may be empty",
         headers(
             ("kiln-log-next-offset" = u64, description = "Offset to read from next"),
             ("kiln-log-complete" = bool, description = "True when the attempt has ended and this response reaches the end of the log"),
         )),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org, project, run, job, service or attempt"),
    )
)]
async fn get_service_log(
    State(app): State<Arc<App>>,
    _: Admin,
    ApiPath((org, project, number, job, service)): ApiPath<(String, String, i64, String, String)>,
    ApiQuery(q): ApiQuery<LogQuery>,
) -> Result<Response, ApiError> {
    let (org_id, job, attempt) =
        service_attempt(&app, &org, &project, number, &job, &service, q.attempt).await?;
    let offset = q.offset.unwrap_or(0);
    let ended = attempt < job.attempt || job.status == JobStatus::Ended;
    let (data, complete) = read_log(&app, org_id, job.id, attempt, Some(&service), offset, ended)
        .await
        .map_err(ApiError::internal)?;
    let next = offset + data.len() as u64;
    Ok((
        [
            (
                header::CONTENT_TYPE,
                "text/plain; charset=utf-8".to_string(),
            ),
            (HeaderName::from_static(LOG_NEXT_OFFSET), next.to_string()),
            (HeaderName::from_static(LOG_COMPLETE), complete.to_string()),
        ],
        data,
    )
        .into_response())
}

/// Follow a job's service's log as Server-Sent Events.
///
/// The same events as the job's log stream (`…/jobs/{job}/log/stream`).
#[utoipa::path(
    get,
    path = "/orgs/{org}/projects/{project}/runs/{number}/jobs/{job}/services/{service}/log/stream",
    tag = "runs",
    params(
        ("org" = String, Path, description = "Org name"),
        ("project" = String, Path, description = "Project name"),
        ("number" = i64, Path, description = "Run number within the project"),
        ("job" = String, Path, description = "Job name"),
        ("service" = String, Path, description = "Service name"),
        ("Last-Event-ID" = Option<u64>, Header, description = "Offset to resume from; wins over `offset`"),
        LogQuery,
    ),
    responses(
        (status = OK, content_type = "text/event-stream", body = String,
         description = "`log` events with `LogText` data, then one `end` event with `LogEnd` data"),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org, project, run, job, service or attempt"),
    )
)]
async fn stream_service_log(
    State(app): State<Arc<App>>,
    _: Admin,
    headers: axum::http::HeaderMap,
    ApiPath((org, project, number, job, service)): ApiPath<(String, String, i64, String, String)>,
    ApiQuery(q): ApiQuery<LogQuery>,
) -> Result<Response, ApiError> {
    let (org_id, job, attempt) =
        service_attempt(&app, &org, &project, number, &job, &service, q.attempt).await?;
    let offset = headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse().ok())
        .or(q.offset)
        .unwrap_or(0);
    let sse =
        crate::log_stream::stream(app.clone(), org_id, job.id, attempt, Some(service), offset);
    Ok((
        [(
            HeaderName::from_static("x-accel-buffering"),
            HeaderValue::from_static("no"),
        )],
        sse,
    )
        .into_response())
}

/// Where an attempt's log is, or its service's.
async fn log_state(
    app: &App,
    org: OrgId,
    job: Uuid,
    attempt: i32,
    service: Option<&str>,
) -> Result<Option<kiln_store::logs::LogState>, crate::Error> {
    Ok(match service {
        None => app.store.log_state(org, job, attempt).await?,
        Some(name) => app.store.service_log_state(org, job, attempt, name).await?,
    })
}

/// With `service`, that service's log instead of the job's; a service
/// that hasn't written anything yet has an empty log, complete once the
/// attempt has ended.
/// An attempt that was never assigned has an empty log, complete if
/// `unassigned_ended`.
pub(crate) async fn read_log(
    app: &App,
    org: OrgId,
    job: Uuid,
    attempt: i32,
    service: Option<&str>,
    offset: u64,
    unassigned_ended: bool,
) -> Result<(Vec<u8>, bool), crate::Error> {
    let Some(state_now) = log_state(app, org, job, attempt, service).await? else {
        if service.is_some() {
            let ended = match app.store.log_state(org, job, attempt).await? {
                Some(s) => s.ended,
                None => unassigned_ended,
            };
            return Ok((Vec::new(), ended));
        }
        return Ok((Vec::new(), unassigned_ended));
    };
    if !state_now.stored {
        let data = match service {
            None => app.store.read_log(org, job, attempt, offset).await?,
            Some(name) => {
                app.store
                    .read_service_log(org, job, attempt, name, offset)
                    .await?
            }
        };
        // Archived between the two reads: its chunks are gone, so read the
        // blob instead.
        let short = offset + (data.len() as u64) < state_now.len;
        if !short
            || !log_state(app, org, job, attempt, service)
                .await?
                .is_some_and(|s| s.stored)
        {
            return Ok((data, state_now.ended && !short));
        }
    }
    let key = crate::logs::blob_key(org, job, attempt, service)?;
    let stored = app.blobs.read(&key).await?.unwrap_or_default();
    let start = usize::try_from(offset)
        .unwrap_or(usize::MAX)
        .min(stored.len());
    Ok((stored[start..].to_vec(), true))
}

// ---- Helpers ------------------------------------------------------------

// ---- Forges ---------------------------------------------------------------

/// Receive a Forgejo (or Gitea) webhook.
///
/// Configure it on the repository (or org) in Forgejo: this URL, content type
/// `application/json`, the server's `KILN_FORGEJO_WEBHOOK_SECRET` as the
/// secret, and the push and pull request events. The body is signed with
/// HMAC-SHA256 (`X-Forgejo-Signature`) instead of an admin token. Kiln
/// stores the delivery and answers at once; pushes and pull requests are
/// processed in the background (`GET …/webhooks/deliveries` shows what
/// happened). A delivery ID already stored returns that delivery and starts
/// nothing. Forgejo's "Redeliver" sends a new ID, so it starts a new run.
#[utoipa::path(
    post,
    path = "/orgs/{org}/webhooks/forgejo",
    tag = "webhooks",
    security(()),
    params(
        ("org" = String, Path, description = "Org name"),
        ("X-Forgejo-Signature" = String, Header, description = "Hex HMAC-SHA256 of the body, keyed by the webhook secret"),
        ("X-Forgejo-Event" = String, Header, description = "The event: push, pull_request, …"),
        ("X-Forgejo-Delivery" = String, Header, description = "The delivery's ID"),
    ),
    request_body(content = String, description = "The forge's JSON payload", content_type = "application/json"),
    responses(
        (status = ACCEPTED, body = Delivery, description = "Stored: pending, or ignored with the reason"),
        (status = OK, body = Delivery, description = "A delivery already received"),
        (status = BAD_REQUEST, body = Problem, content_type = "application/problem+json",
         description = "Not a webhook Forgejo sends, or a repository on another forge"),
        (status = UNAUTHORIZED, body = Problem, content_type = "application/problem+json",
         description = "Missing or wrong signature"),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json",
         description = "No such org, or no Forgejo configured"),
    )
)]
async fn forgejo_webhook(
    State(app): State<Arc<App>>,
    ApiPath(org): ApiPath<String>,
    headers: axum::http::HeaderMap,
    body: axum::body::Bytes,
) -> Result<Response, ApiError> {
    receive_webhook(
        &app,
        &org,
        "forgejo",
        "no Forgejo is configured: set KILN_FORGEJO_URL, KILN_FORGEJO_TOKEN and KILN_FORGEJO_WEBHOOK_SECRET",
        &headers,
        &body,
    )
    .await
}

/// Receive a GitHub App's webhook (docs/design/forges.md, section 8).
///
/// Signed with the App's webhook secret. Answered at once: pushes and pull
/// requests are stored and become runs in the background; "Re-run" on a
/// check run or suite reruns jobs. A repeat of a delivery that failed (GitHub's
/// "Redeliver" keeps the ID) is processed again.
#[utoipa::path(
    post,
    path = "/orgs/{org}/webhooks/github",
    tag = "webhooks",
    security(()),
    params(
        ("org" = String, Path, description = "Org name"),
        ("X-Hub-Signature-256" = String, Header, description = "`sha256=` and the hex HMAC-SHA256 of the body, keyed by the App's webhook secret"),
        ("X-GitHub-Event" = String, Header, description = "The event: push, pull_request, check_run, check_suite, …"),
        ("X-GitHub-Delivery" = String, Header, description = "The delivery's ID; a redelivery repeats it"),
    ),
    request_body(content = String, description = "GitHub's JSON payload", content_type = "application/json"),
    responses(
        (status = ACCEPTED, body = Delivery, description = "Stored: pending, or ignored with the reason; or a failed delivery, to process again"),
        (status = OK, body = Delivery, description = "A delivery already received"),
        (status = BAD_REQUEST, body = Problem, content_type = "application/problem+json",
         description = "Not a webhook GitHub sends, or a repository elsewhere"),
        (status = UNAUTHORIZED, body = Problem, content_type = "application/problem+json",
         description = "Missing or wrong signature"),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json",
         description = "No such org, or no GitHub App configured"),
    )
)]
async fn github_webhook(
    State(app): State<Arc<App>>,
    ApiPath(org): ApiPath<String>,
    headers: axum::http::HeaderMap,
    body: axum::body::Bytes,
) -> Result<Response, ApiError> {
    receive_webhook(
        &app,
        &org,
        "github",
        "no GitHub App is configured: set KILN_GITHUB_APP_ID, KILN_GITHUB_PRIVATE_KEY_FILE and KILN_GITHUB_WEBHOOK_SECRET (kiln github setup prints them)",
        &headers,
        &body,
    )
    .await
}

/// Verifies, parses and stores a webhook from the forge of kind `kind`.
async fn receive_webhook(
    app: &App,
    org: &str,
    kind: &str,
    not_configured: &str,
    headers: &axum::http::HeaderMap,
    body: &[u8],
) -> Result<Response, ApiError> {
    let Some(forge) = app.forges.by_kind(kind) else {
        return Err(ApiError::not_found(not_configured));
    };
    let reject = |e: WebhookError| match e {
        WebhookError::Signature(m) => {
            tracing::warn!(reason = %m, "webhook refused");
            ApiError::new(StatusCode::UNAUTHORIZED, m)
        }
        WebhookError::Invalid(m) => ApiError::bad_request(m),
    };
    // The signature first: callers that can't sign learn nothing, not even
    // which orgs exist.
    forge.verify(headers, body).map_err(reject)?;
    let org_id = org_id(app, org).await?;
    let delivery_id = forge.delivery_id(headers).map_err(reject)?;
    let event = forge.event_name(headers).map_err(reject)?;
    let mut new = NewDelivery {
        forge: forge.kind().into(),
        delivery_id,
        event: event.clone(),
        git_ref: String::new(),
        sha: String::new(),
        body: body.to_vec(),
        status: DeliveryStatus::Pending,
        reason: String::new(),
    };
    match forge.parse(&event, body).map_err(reject)? {
        Hook::Ignore(why) => {
            new.status = DeliveryStatus::Ignored;
            new.reason = why;
        }
        // Checked against the run when it is processed.
        Hook::Rerun(_) => {}
        Hook::Run(r) => {
            if forge.repo_for_url(&r.clone_url).is_none() {
                return Err(ApiError::bad_request(format!(
                    "repository {} is not on this server's {kind} forge",
                    r.clone_url
                )));
            }
            new.git_ref = r.event.r#ref.clone();
            new.sha = r.event.sha.clone();
        }
    }
    let (stored, inserted) = app.store.insert_delivery(org_id, new).await?;
    tracing::info!(
        delivery = %stored.id, event = %stored.event, status = %stored.status,
        reason = %stored.reason, new = inserted, "webhook received"
    );
    let code = if inserted {
        StatusCode::ACCEPTED
    } else {
        StatusCode::OK
    };
    Ok((code, Json(delivery_to_api(stored))).into_response())
}

/// How many deliveries to list.
#[derive(Debug, Deserialize, IntoParams)]
#[serde(deny_unknown_fields)]
#[into_params(parameter_in = Query)]
struct DeliveriesQuery {
    /// Most deliveries to return: 50 by default, at most 500.
    limit: Option<u32>,
}

/// List webhook deliveries, newest first: what each forge event did, and
/// why an event started no run.
#[utoipa::path(
    get,
    path = "/orgs/{org}/webhooks/deliveries",
    tag = "webhooks",
    params(("org" = String, Path, description = "Org name"), DeliveriesQuery),
    responses(
        (status = OK, body = DeliveryList),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org"),
    )
)]
async fn list_deliveries(
    State(app): State<Arc<App>>,
    _: Admin,
    ApiPath(org): ApiPath<String>,
    ApiQuery(q): ApiQuery<DeliveriesQuery>,
) -> Result<Json<DeliveryList>, ApiError> {
    let org_id = org_id(&app, &org).await?;
    let limit = q.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
    let deliveries = app
        .store
        .list_deliveries(org_id, i64::from(limit))
        .await?
        .into_iter()
        .map(delivery_to_api)
        .collect();
    Ok(Json(DeliveryList { deliveries }))
}

fn delivery_to_api(d: kiln_store::Delivery) -> Delivery {
    Delivery {
        id: d.id.to_string(),
        forge: d.forge,
        delivery_id: d.delivery_id,
        event: d.event,
        git_ref: d.git_ref,
        sha: d.sha,
        status: d.status,
        reason: d.reason,
        run: d.run.map(|(p, n)| format!("{p}#{n}")),
        attempts: d.attempts,
        received_at: d.received_at,
        finished_at: d.finished_at,
    }
}

/// The longest a registration token may last: a year.
const MAX_TOKEN_SECS: u64 = 366 * 24 * 3600;

/// Create a registration token for a runner pool.
///
/// The response is the only place the secret (`token`, starting with
/// `kreg_`) appears; the server keeps only its hash. Runners register with
/// it (`KILN_RUNNER_TOKEN=<token> kiln runner start`).
#[utoipa::path(
    post,
    path = "/orgs/{org}/runner-tokens",
    tag = "runners",
    params(("org" = String, Path, description = "Org name")),
    request_body = CreateRunnerToken,
    responses(
        (status = CREATED, body = RunnerToken, description = "The new token, with its secret"),
        (status = BAD_REQUEST, body = Problem, content_type = "application/problem+json", description = "Invalid pool name or expiry"),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org"),
    )
)]
async fn create_runner_token(
    State(app): State<Arc<App>>,
    _: Admin,
    ApiPath(org): ApiPath<String>,
    ApiJson(req): ApiJson<CreateRunnerToken>,
) -> Result<(StatusCode, Json<RunnerToken>), ApiError> {
    let org_id = org_id(&app, &org).await?;
    if !kiln_api::is_valid_name(&req.pool) {
        return Err(ApiError::bad_request(format!(
            "{:?} is not a pool name: letters, digits, '.', '_' and '-'",
            req.pool
        )));
    }
    let expires_in = match req.expires_in {
        None => None,
        Some(0) => {
            return Err(ApiError::bad_request(
                "expires_in must be at least 1 second",
            ));
        }
        Some(s) if s > MAX_TOKEN_SECS => {
            return Err(ApiError::bad_request("expires_in may be a year at most"));
        }
        Some(s) => Some(std::time::Duration::from_secs(s)),
    };
    let secret =
        crate::tokens::new(crate::tokens::Kind::Registration).map_err(ApiError::internal)?;
    let t = app
        .store
        .create_registration_token(
            org_id,
            &req.pool,
            &crate::tokens::hash(&secret),
            req.one_time,
            expires_in,
        )
        .await?;
    tracing::info!(token = %t.id, pool = %t.pool, one_time = t.one_time, "registration token created");
    let mut t = runner_token_to_api(t);
    t.token = Some(secret);
    Ok((StatusCode::CREATED, Json(t)))
}

/// List an org's registration tokens, newest first, without their secrets.
#[utoipa::path(
    get,
    path = "/orgs/{org}/runner-tokens",
    tag = "runners",
    params(("org" = String, Path, description = "Org name")),
    responses(
        (status = OK, body = RunnerTokenList),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org"),
    )
)]
async fn list_runner_tokens(
    State(app): State<Arc<App>>,
    _: Admin,
    ApiPath(org): ApiPath<String>,
) -> Result<Json<RunnerTokenList>, ApiError> {
    let org_id = org_id(&app, &org).await?;
    let tokens = app
        .store
        .list_registration_tokens(org_id)
        .await?
        .into_iter()
        .map(runner_token_to_api)
        .collect();
    Ok(Json(RunnerTokenList { tokens }))
}

/// Delete a registration token. Runners that registered with it keep
/// running; no new runner can register with it.
#[utoipa::path(
    delete,
    path = "/orgs/{org}/runner-tokens/{id}",
    tag = "runners",
    params(
        ("org" = String, Path, description = "Org name"),
        ("id" = String, Path, description = "Token ID"),
    ),
    responses(
        (status = NO_CONTENT, description = "Deleted"),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org or token, or it is the server's configured token"),
    )
)]
async fn delete_runner_token(
    State(app): State<Arc<App>>,
    _: Admin,
    ApiPath((org, id)): ApiPath<(String, String)>,
) -> Result<StatusCode, ApiError> {
    let org_id = org_id(&app, &org).await?;
    let missing = || {
        ApiError::not_found(format!(
            "no registration token {id:?} created through the API"
        ))
    };
    let uuid = Uuid::parse_str(&id).map_err(|_| missing())?;
    if !app.store.delete_registration_token(org_id, uuid).await? {
        return Err(missing());
    }
    tracing::info!(token = %uuid, "registration token deleted");
    Ok(StatusCode::NO_CONTENT)
}

/// List the org's runners: those not gone, then those gone in the last day.
#[utoipa::path(
    get,
    path = "/orgs/{org}/runners",
    tag = "runners",
    params(("org" = String, Path, description = "Org name")),
    responses(
        (status = OK, body = RunnerList),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org"),
    )
)]
async fn list_runners(
    State(app): State<Arc<App>>,
    _: Admin,
    ApiPath(org): ApiPath<String>,
) -> Result<Json<RunnerList>, ApiError> {
    let org_id = org_id(&app, &org).await?;
    let runners = app
        .store
        .list_runners(org_id)
        .await?
        .into_iter()
        .map(|r| RunnerSummary {
            id: r.id.to_string(),
            name: r.info.name,
            pool: r.pool,
            status: r.status,
            labels: r.info.labels,
            capabilities: r.info.capabilities,
            version: r.info.version,
            slots: r.info.slots,
            ephemeral: r.ephemeral,
            created_at: r.created_at,
            last_seen_at: r.last_seen_at,
        })
        .collect();
    Ok(Json(RunnerList { runners }))
}

/// Deregister a runner.
///
/// Its access tokens stop working at once and its key is refused, so it
/// can't get new ones; it has to register again with a registration token.
/// Jobs it was running are requeued when their leases expire.
#[utoipa::path(
    delete,
    path = "/orgs/{org}/runners/{id}",
    tag = "runners",
    params(
        ("org" = String, Path, description = "Org name"),
        ("id" = String, Path, description = "Runner ID"),
    ),
    responses(
        (status = NO_CONTENT, description = "Deregistered"),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org, or no registered runner with that ID"),
    )
)]
async fn delete_runner(
    State(app): State<Arc<App>>,
    _: Admin,
    ApiPath((org, id)): ApiPath<(String, String)>,
) -> Result<StatusCode, ApiError> {
    let org_id = org_id(&app, &org).await?;
    let missing = || ApiError::not_found(format!("no registered runner {id:?}"));
    let uuid = Uuid::parse_str(&id).map_err(|_| missing())?;
    if !app.store.deregister_runner(org_id, uuid).await? {
        return Err(missing());
    }
    tracing::info!(runner = %uuid, "runner deregistered");
    Ok(StatusCode::NO_CONTENT)
}

fn runner_token_to_api(t: kiln_store::RegistrationToken) -> RunnerToken {
    RunnerToken {
        id: t.id.to_string(),
        pool: t.pool,
        one_time: t.one_time,
        configured: t.configured,
        expires_at: t.expires_at,
        used_at: t.used_at,
        created_at: t.created_at,
        token: None,
    }
}

/// The org named in the path.
async fn org_id(app: &App, name: &str) -> Result<OrgId, ApiError> {
    app.store
        .org(name)
        .await?
        .ok_or_else(|| ApiError::not_found(format!("no org {name:?}")))
}

async fn find_run(
    app: &App,
    org: OrgId,
    project: &str,
    number: i64,
) -> Result<(kiln_store::Run, Vec<kiln_store::Job>), ApiError> {
    app.store
        .get_run_by_number(org, project, number)
        .await?
        .ok_or_else(|| ApiError::not_found(format!("no run {project}#{number}")))
}

async fn page(
    app: &App,
    org: &str,
    org_id: OrgId,
    filter: &RunFilter<'_>,
    limit: Option<u32>,
    cursor: Option<&str>,
) -> Result<Json<RunPage>, ApiError> {
    let limit = match limit {
        None => DEFAULT_LIMIT,
        Some(0) => return Err(ApiError::bad_request("limit must be at least 1")),
        Some(n) => n.min(MAX_LIMIT),
    };
    let before = match cursor.filter(|c| !c.is_empty()) {
        None => None,
        Some(c) => Some(Uuid::parse_str(c).map_err(|_| ApiError::bad_request("invalid cursor"))?),
    };
    let mut runs = app
        .store
        .list_runs(org_id, filter, before, i64::from(limit) + 1)
        .await?;
    let more = runs.len() > limit as usize;
    runs.truncate(limit as usize);
    let next_cursor = runs.last().filter(|_| more).map(|r| r.id.to_string());
    let runs = runs
        .into_iter()
        .map(|r| to_api(org, r, Vec::new()))
        .collect();
    Ok(Json(RunPage { runs, next_cursor }))
}

/// A run with its jobs for the API, with [`with_hints`], and for a waiting
/// run, what it waits for.
async fn run_to_api(
    app: &App,
    org: &str,
    org_id: OrgId,
    run: kiln_store::Run,
    jobs: Vec<kiln_store::Job>,
) -> Result<Run, ApiError> {
    let waiting = (run.status == RunStatus::Waiting)
        .then(|| run.group.clone())
        .flatten();
    let (project, id) = (run.project.clone(), run.id);
    let mut out = to_api(org, run, with_hints(app, org_id, &project, jobs).await?);
    with_outputs(app, org_id, id, &mut out.jobs).await?;
    if let Some(group) = waiting {
        out.reason = waiting_for(app, org_id, &group, &out.project).await?;
    }
    Ok(out)
}

/// Why a member of `group` waits: "waiting for concurrency group prod
/// (web run #12 holds it)". `project` is the waiting member's, left out of
/// the holder's name when the same.
async fn waiting_for(
    app: &App,
    org: OrgId,
    group: &str,
    project: &str,
) -> Result<String, ApiError> {
    let holder = match app.store.group_holder(org, group).await? {
        None => String::new(),
        Some((p, number, job)) => {
            let run = if p == project {
                format!("run #{number}")
            } else {
                format!("{p} run #{number}")
            };
            let who = if job.is_empty() {
                run
            } else {
                format!("{job} in {run}")
            };
            format!(" ({who} holds it)")
        }
    };
    Ok(format!("waiting for concurrency group {group}{holder}"))
}

/// Explains why queued jobs may be waiting: no online runner offers what
/// they need (the `no_runner` hint; they end that way after the queue
/// timeout), or their concurrency group is held.
async fn with_hints(
    app: &App,
    org: OrgId,
    project: &str,
    mut jobs: Vec<kiln_store::Job>,
) -> Result<Vec<kiln_store::Job>, ApiError> {
    for j in jobs
        .iter_mut()
        .filter(|j| j.status == JobStatus::Waiting && j.group_joined && !j.group_admitted)
    {
        let group = j.group.clone().unwrap_or_default();
        j.reason = waiting_for(app, org, &group, project).await?;
    }
    for j in jobs.iter_mut().filter(|j| j.status == JobStatus::Queued) {
        if !app
            .store
            .online_runner_covers(org, &j.runs_on, &j.capabilities)
            .await?
        {
            let mut wants: Vec<String> = j.runs_on.clone();
            wants.extend(j.capabilities.iter().map(|c| format!("capability {c}")));
            j.reason = if wants.is_empty() {
                "no runner is online".into()
            } else {
                format!("no online runner offers {}", wants.join(", "))
            };
        }
    }
    Ok(jobs)
}

fn job_to_api(j: kiln_store::Job) -> Job {
    Job {
        id: j.id.to_string(),
        name: j.name,
        matrix_of: Some(j.matrix_of).filter(|m| !m.is_empty()),
        concurrency_group: j.group,
        needs: j.needs,
        status: j.status,
        result: j.result,
        reason_code: j.reason_code,
        allowed: j.allowed,
        reason: j.reason,
        attempt: j.attempt,
        run_attempt: j.run_attempt,
        queued_at: j.queued_at,
        started_at: j.started_at,
        finished_at: j.finished_at,
        outputs: Default::default(),
        attempts: Vec::new(),
    }
}

/// Fills in the jobs' output values.
async fn with_outputs(app: &App, org: OrgId, run: Uuid, jobs: &mut [Job]) -> Result<(), ApiError> {
    for (job, name, json) in app.store.run_output_values(org, run).await? {
        let id = job.to_string();
        if let Some(j) = jobs.iter_mut().find(|j| j.id == id) {
            let value = serde_json::from_str(&json).map_err(ApiError::internal)?;
            j.outputs.insert(name, value);
        }
    }
    Ok(())
}

fn to_api(org: &str, r: kiln_store::Run, jobs: Vec<kiln_store::Job>) -> Run {
    let jobs = jobs.into_iter().map(job_to_api).collect();
    Run {
        id: r.id.to_string(),
        org: org.to_string(),
        project: r.project,
        number: r.number,
        repo_url: r.repo_url,
        status: r.status,
        result: r.result,
        attempt: r.attempt,
        trigger: r.trigger,
        sha: r.sha,
        git_ref: r.git_ref,
        created_at: r.created_at,
        started_at: r.started_at,
        finished_at: r.finished_at,
        concurrency_group: r.group,
        reason: String::new(),
        jobs,
    }
}
