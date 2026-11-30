//! Runs and jobs through the API: trigger, list, read, cancel and rerun.

use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use kiln_api::{
    Job, JobAttempt, JobStatus, Problem, Project, ProjectList, RerunJobs, RerunRequest, Run,
    RunPage, RunStatus, TriggerRun,
};
use kiln_store::{OrgId, RunFilter};
use serde::Deserialize;
use utoipa::IntoParams;
use uuid::Uuid;

use super::logs::service_to_api;
use super::{ApiError, ApiJson, ApiPath, ApiQuery, Caller, DEFAULT_LIMIT, MAX_LIMIT, find_run};
use crate::auth::ProjectAccess;
use crate::{App, advance, trigger};
use kiln_auth::Action;

/// Start a manual run of a repository at a commit.
///
/// The server fetches `.kiln/pipeline.yaml` at that commit, compiles it, and
/// stores the run with its jobs; jobs with nothing to wait for are queued at
/// once. The project is created on the first trigger for a repository URL,
/// which needs the org's `member` role; an existing project's runs need its
/// `run` role, also when another trigger created the project meanwhile.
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
pub(super) async fn trigger_run(
    State(app): State<Arc<App>>,
    caller: Caller,
    ApiPath(org): ApiPath<String>,
    ApiJson(req): ApiJson<TriggerRun>,
) -> Result<Response, ApiError> {
    let (repo_url, sha, git_ref) = (req.repo_url.trim(), req.sha.trim(), req.git_ref.trim());
    let browse = caller.org(&app, &org, Action::OrgBrowse).await?;
    let org_id = browse.org();
    let actor = caller.actor_name(&app).await?;
    let trigger = async |new_project_only| {
        trigger::trigger(
            &app,
            org_id,
            repo_url,
            sha,
            git_ref,
            trigger::ManualActor {
                name: &actor,
                user: caller.user(),
            },
            new_project_only,
        )
        .await
    };
    let triggered = match caller
        .project_by_repo(&app, &browse, repo_url, Action::RunTrigger)
        .await?
    {
        Some(_) => trigger(false).await,
        None => {
            caller.org(&app, &org, Action::ProjectCreate).await?;
            // Checked only for creating the project: if another trigger
            // created it meanwhile, check the run role on it after all.
            match trigger(true).await {
                Err(trigger::Error::ProjectExists) => {
                    caller
                        .project_by_repo(&app, &browse, repo_url, Action::RunTrigger)
                        .await?;
                    trigger(false).await
                }
                r => r,
            }
        }
    };
    let id = triggered.map_err(|e| match e {
        trigger::Error::Invalid(m) | trigger::Error::Pipeline(m) => ApiError::bad_request(m),
        trigger::Error::Fetch(m) | trigger::Error::NoPipeline(m) => {
            ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, m)
        }
        e @ (trigger::Error::Internal(_)
        | trigger::Error::AlreadyDone
        | trigger::Error::ProjectExists) => ApiError::internal(e.to_string()),
    })?;
    tracing::info!(run = %id, repo = %repo_url, sha = %sha, "run triggered");
    let (run, jobs) = app
        .store
        .get_run(org_id, id)
        .await?
        .ok_or_else(|| ApiError::internal(format!("run {id} vanished")))?;
    let run = run_to_api(&app, &org, org_id, run, jobs).await?;
    caller
        .audit(
            &app,
            org_id,
            Action::RunTrigger,
            format!("{}/runs/{}", run.project, run.number),
            serde_json::json!({"repo_url": repo_url, "sha": sha, "ref": git_ref}),
        )
        .await?;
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
pub(super) struct ListQuery {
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
pub(super) fn full_ref(r: Option<&str>) -> Option<String> {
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
pub(super) struct PageQuery {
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
    // Public projects can be read without signing in (auth.md).
    security((), ("bearer_token" = []), ("session_cookie" = [])),
    tag = "runs",
    params(("org" = String, Path, description = "Org name"), ListQuery),
    responses(
        (status = OK, body = RunPage),
        (status = BAD_REQUEST, body = Problem, content_type = "application/problem+json", description = "Bad limit or cursor"),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org"),
    )
)]
pub(super) async fn list_runs(
    State(app): State<Arc<App>>,
    caller: Caller,
    ApiPath(org): ApiPath<String>,
    ApiQuery(q): ApiQuery<ListQuery>,
) -> Result<Json<RunPage>, ApiError> {
    let access = caller.org(&app, &org, Action::OrgBrowse).await?;
    let git_ref = full_ref(q.git_ref.as_deref());
    let filter = RunFilter {
        project: q.project.as_deref().filter(|p| !p.is_empty()),
        git_ref: git_ref.as_deref(),
        sha: q.sha.as_deref().filter(|s| !s.is_empty()),
        projects: access.visible().ids(),
    };
    page(
        &app,
        &org,
        access.org(),
        &filter,
        q.limit,
        q.cursor.as_deref(),
    )
    .await
}

/// List a project's runs, newest first, without their jobs.
#[utoipa::path(
    get,
    path = "/orgs/{org}/projects/{project}/runs",
    // Public projects can be read without signing in (auth.md).
    security((), ("bearer_token" = []), ("session_cookie" = [])),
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
pub(super) async fn list_project_runs(
    State(app): State<Arc<App>>,
    caller: Caller,
    ApiPath((org, project)): ApiPath<(String, String)>,
    ApiQuery(q): ApiQuery<PageQuery>,
) -> Result<Json<RunPage>, ApiError> {
    let access = caller
        .project(&app, &org, &project, Action::RunRead)
        .await?;
    let git_ref = full_ref(q.git_ref.as_deref());
    let filter = RunFilter {
        project: Some(&project),
        git_ref: git_ref.as_deref(),
        sha: q.sha.as_deref().filter(|s| !s.is_empty()),
        projects: None,
    };
    page(
        &app,
        &org,
        access.org(),
        &filter,
        q.limit,
        q.cursor.as_deref(),
    )
    .await
}

/// Filtering an org's projects.
#[derive(Debug, Deserialize, IntoParams)]
#[serde(deny_unknown_fields)]
#[into_params(parameter_in = Query)]
pub(super) struct ProjectQuery {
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
    // Public projects can be read without signing in (auth.md).
    security((), ("bearer_token" = []), ("session_cookie" = [])),
    tag = "projects",
    params(("org" = String, Path, description = "Org name"), ProjectQuery),
    responses(
        (status = OK, body = ProjectList),
        (status = BAD_REQUEST, body = Problem, content_type = "application/problem+json", description = "`repo` is not a repository URL"),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org"),
    )
)]
pub(super) async fn list_projects(
    State(app): State<Arc<App>>,
    caller: Caller,
    ApiPath(org): ApiPath<String>,
    ApiQuery(q): ApiQuery<ProjectQuery>,
) -> Result<Json<ProjectList>, ApiError> {
    let access = caller.org(&app, &org, Action::OrgBrowse).await?;
    let want = match q.repo.as_deref().filter(|r| !r.is_empty()) {
        None => None,
        Some(r) => Some(
            kiln_api::repo_key(r)
                .ok_or_else(|| ApiError::bad_request(format!("{r:?} is not a repository URL")))?,
        ),
    };
    let projects = app
        .store
        .list_projects(access.org(), access.visible())
        .await?
        .into_iter()
        .filter(|p| want.is_none() || kiln_api::repo_key(&p.repo_url) == want)
        .map(|p| Project {
            name: p.name,
            repo_url: p.repo_url,
            default_branch: p.default_branch,
            public: p.public,
        })
        .collect();
    Ok(Json(ProjectList { projects }))
}

/// Get a run and its jobs.
#[utoipa::path(
    get,
    path = "/orgs/{org}/projects/{project}/runs/{number}",
    // Public projects can be read without signing in (auth.md).
    security((), ("bearer_token" = []), ("session_cookie" = [])),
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
pub(super) async fn get_run(
    State(app): State<Arc<App>>,
    caller: Caller,
    ApiPath((org, project, number)): ApiPath<(String, String, i64)>,
) -> Result<Json<Run>, ApiError> {
    let access = caller
        .project(&app, &org, &project, Action::RunRead)
        .await?;
    Ok(Json(run_view(&app, &org, &access, number).await?))
}

/// A run and its jobs, as `GET …/runs/{number}` returns it; also what the
/// web UI's run pages carry (ui.rs).
pub(crate) async fn run_view(
    app: &App,
    org: &str,
    access: &ProjectAccess,
    number: i64,
) -> Result<Run, ApiError> {
    let (run, jobs) = find_run(app, access, number).await?;
    run_to_api(app, org, access.org(), run, jobs).await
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
pub(super) async fn cancel_run(
    State(app): State<Arc<App>>,
    caller: Caller,
    ApiPath((org, project, number)): ApiPath<(String, String, i64)>,
) -> Result<Json<Run>, ApiError> {
    let access = caller
        .project(&app, &org, &project, Action::RunCancel)
        .await?;
    let org_id = access.org();
    let (run, _) = find_run(&app, &access, number).await?;
    advance::cancel_run(&app.store, org_id, run.id)
        .await
        .map_err(ApiError::from_advance)?;
    tracing::info!(run = %run.id, "run cancelled");
    let target = format!("{project}/runs/{number}");
    caller
        .audit(
            &app,
            org_id,
            Action::RunCancel,
            target,
            serde_json::json!({}),
        )
        .await?;
    let (run, jobs) = find_run(&app, &access, number).await?;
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
pub(super) async fn rerun_run(
    State(app): State<Arc<App>>,
    caller: Caller,
    ApiPath((org, project, number)): ApiPath<(String, String, i64)>,
    body: axum::body::Bytes,
) -> Result<Json<Run>, ApiError> {
    let req: RerunRequest = if body.iter().all(u8::is_ascii_whitespace) {
        RerunRequest::default()
    } else {
        serde_json::from_slice(&body).map_err(|e| ApiError::bad_request(e.to_string()))?
    };
    let access = caller
        .project(&app, &org, &project, Action::RunRerun)
        .await?;
    let org_id = access.org();
    let (run, _) = find_run(&app, &access, number).await?;
    let which = match req.jobs {
        RerunJobs::Failed => advance::Rerun::Failed,
        RerunJobs::All => advance::Rerun::All,
    };
    let attempt = advance::rerun(&app.store, org_id, run.id, which.clone())
        .await
        .map_err(ApiError::from_advance)?;
    tracing::info!(run = %run.id, attempt, ?which, "run rerun");
    let target = format!("{project}/runs/{number}");
    let details =
        serde_json::json!({"attempt": attempt, "jobs": format!("{which:?}").to_lowercase()});
    caller
        .audit(&app, org_id, Action::RunRerun, target, details)
        .await?;
    let (run, jobs) = find_run(&app, &access, number).await?;
    Ok(Json(run_to_api(&app, &org, org_id, run, jobs).await?))
}

/// Get a job of a run, with its attempts.
#[utoipa::path(
    get,
    path = "/orgs/{org}/projects/{project}/runs/{number}/jobs/{job}",
    // Public projects can be read without signing in (auth.md).
    security((), ("bearer_token" = []), ("session_cookie" = [])),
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
pub(super) async fn get_job(
    State(app): State<Arc<App>>,
    caller: Caller,
    ApiPath((org, project, number, job)): ApiPath<(String, String, i64, String)>,
) -> Result<Json<Job>, ApiError> {
    let access = caller
        .project(&app, &org, &project, Action::RunRead)
        .await?;
    Ok(Json(job_view(&app, &access, number, &job).await?))
}

/// A job of a run with its attempts, as `GET …/jobs/{job}` returns it.
pub(crate) async fn job_view(
    app: &App,
    access: &ProjectAccess,
    number: i64,
    job: &str,
) -> Result<Job, ApiError> {
    let (org_id, project) = (access.org(), &access.project().name);
    let (run, jobs) = find_run(app, access, number).await?;
    let job = jobs
        .into_iter()
        .find(|j| j.name == job)
        .ok_or_else(|| ApiError::not_found(format!("run {project}#{number} has no job {job:?}")))?;
    let job_id = job.id;
    let attempts = app.store.job_attempts(org_id, job_id).await?;
    let job = with_hints(app, org_id, project, vec![job]).await?.remove(0);
    let mut api = [job_to_api(job)];
    with_outputs(app, org_id, run.id, &mut api).await?;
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
        let hosts = app.store.guard_hosts(org_id, job_id, a.attempt).await?;
        let guard = hosts.first().map(|first| kiln_api::Guard {
            origin: first.origin.clone(),
            mode: first.mode.clone(),
            hosts: hosts
                .iter()
                .map(|h| kiln_api::GuardHost {
                    step: h.step,
                    name: h.name.clone(),
                    address: h.address.clone(),
                    port: h.port,
                    protocol: h.protocol.clone(),
                    verdict: h.verdict.clone(),
                    count: h.count,
                })
                .collect(),
        });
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
            guard,
        });
    }
    api.attempts = out;
    Ok(api)
}

pub(super) async fn page(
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
pub(super) async fn run_to_api(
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
pub(super) async fn waiting_for(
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
pub(super) async fn with_hints(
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

pub(super) fn job_to_api(j: kiln_store::Job) -> Job {
    Job {
        id: j.id.to_string(),
        version: j.version,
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
pub(super) async fn with_outputs(
    app: &App,
    org: OrgId,
    run: Uuid,
    jobs: &mut [Job],
) -> Result<(), ApiError> {
    for (job, name, json) in app.store.run_output_values(org, run).await? {
        let id = job.to_string();
        if let Some(j) = jobs.iter_mut().find(|j| j.id == id) {
            let value = serde_json::from_str(&json).map_err(ApiError::internal)?;
            j.outputs.insert(name, value);
        }
    }
    Ok(())
}

pub(super) fn to_api(org: &str, r: kiln_store::Run, jobs: Vec<kiln_store::Job>) -> Run {
    let jobs = jobs.into_iter().map(job_to_api).collect();
    Run {
        id: r.id.to_string(),
        version: r.version,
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
