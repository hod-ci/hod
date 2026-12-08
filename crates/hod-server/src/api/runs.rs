//! Runs and jobs through the API: trigger, list, read, cancel and rerun.

use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use hod_api::{
    Job, JobAttempt, JobStatus, Problem, Project, ProjectList, RerunJobs, RerunRequest, Run,
    RunPage, RunStatus, TriggerRun,
};
use hod_store::{OrgId, RunFilter, RunnerTrust};
use serde::Deserialize;
use utoipa::IntoParams;
use uuid::Uuid;

use super::logs::service_to_api;
use super::{
    ApiError, ApiJson, ApiPath, ApiQuery, Caller, DEFAULT_LIMIT, MAX_LIMIT, find_job, find_run,
    page_limit, parse_cursor,
};
use crate::auth::ProjectAccess;
use crate::{App, advance, trigger};
use hod_auth::Action;

/// Start a manual run of a repository's branch or tag.
///
/// The run is of the ref's current commit; a `sha` that isn't it is
/// refused, so a commit can't run with a ref's secrets, OIDC claims and
/// cache. The server fetches `.hod/pipeline.yaml` at that commit, compiles it, and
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
         description = "Bad repository URL, SHA or ref, a SHA that isn't the ref's tip, or a pipeline that doesn't compile"),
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
    let project = req.project.trim();
    if repo_url.is_empty() == project.is_empty() {
        return Err(ApiError::bad_request(
            "give repo_url or project: the repository to run",
        ));
    }
    let browse = caller.org(&app, &org, Action::OrgBrowse).await?;
    let org_id = browse.org();
    let actor = caller.actor_name(&app).await?;
    // The repository as its forge has it now, so the project checked is
    // the one the run goes to (ADR-0023).
    let named = match project {
        "" => None,
        name => Some(caller.project(&app, &org, name, Action::RunTrigger).await?),
    };
    let target = match &named {
        Some(p) => trigger::Target::Project(p.project()),
        None => trigger::Target::Url(repo_url),
    };
    let repo = trigger::resolve(&app, target)
        .await
        .map_err(trigger_error)?;
    let repo_url = repo.repo_url.clone();
    let trigger = async |new_project_only| {
        trigger::trigger(
            &app,
            org_id,
            repo.clone(),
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
        .project_for(&app, &browse, repo.identity(), Action::RunTrigger)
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
                        .project_for(&app, &browse, repo.identity(), Action::RunTrigger)
                        .await?;
                    trigger(false).await
                }
                r => r,
            }
        }
    };
    let id = triggered.map_err(trigger_error)?;
    let (run, jobs) = app
        .store
        .get_run(org_id, id)
        .await?
        .ok_or_else(|| ApiError::internal(format!("run {id} vanished")))?;
    let run = run_to_api(&app, &org, org_id, run, jobs).await?;
    tracing::info!(run = %id, repo = %repo_url, sha = %run.sha, "run triggered");
    caller
        .audit(
            &app,
            org_id,
            Action::RunTrigger,
            format!("{}/runs/{}", run.project, run.number),
            // The requested commit (empty for a branch's head) and the one that ran.
            serde_json::json!({"repo_url": repo_url, "sha": sha, "ref": git_ref, "commit": run.sha}),
        )
        .await?;
    let location = hod_api::run_path(&org, &run.project, run.number);
    Ok((
        StatusCode::CREATED,
        [(header::LOCATION, location)],
        Json(run),
    )
        .into_response())
}

/// What a manual trigger's failure tells the caller.
fn trigger_error(e: trigger::Error) -> ApiError {
    match e {
        trigger::Error::Invalid(m)
        | trigger::Error::NotVisible(m)
        | trigger::Error::Pipeline(m) => ApiError::bad_request(m),
        trigger::Error::Fetch(m) | trigger::Error::NoPipeline(m) => {
            ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, m)
        }
        e @ (trigger::Error::Internal(_)
        | trigger::Error::AlreadyDone
        | trigger::Error::ProjectExists) => ApiError::internal(e.to_string()),
    }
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
    /// Only runs in one of these states, comma-separated: `waiting`,
    /// `running`, `passed`, `failed`, `cancelled`.
    status: Option<String>,
    /// Only runs this event type started: `push`, `pull_request`, `tag`,
    /// `schedule` or `manual`.
    trigger: Option<String>,
    /// Only runs the caller started (`true`).
    mine: Option<bool>,
    /// Text to match: `#12` or `12` the run number, 4 or more hex digits a
    /// commit SHA prefix, and otherwise a substring of the branch or title,
    /// ignoring case.
    q: Option<String>,
    /// Leave out runs on branches this glob matches, such as `renovate/*`
    /// (`*` is any run of characters).
    branch_not: Option<String>,
    /// Most runs to return: 50 by default, at most 500.
    limit: Option<u32>,
    /// `next_cursor` from the previous page.
    cursor: Option<String>,
}

/// Each project's slowest job over its history runs: the highest mean
/// duration among jobs that started and ended.
async fn slowest_jobs(
    app: &App,
    org: OrgId,
    history: &std::collections::HashMap<Uuid, Vec<hod_store::HistoryRun>>,
) -> Result<std::collections::HashMap<Uuid, hod_api::SlowJob>, ApiError> {
    let ids: Vec<Uuid> = history.values().flatten().map(|h| h.id).collect();
    let jobs = app.store.jobs_of_runs(org, &ids).await?;
    let mut out = std::collections::HashMap::new();
    for (project, runs) in history {
        let mut totals: std::collections::BTreeMap<&str, (i64, i64)> = Default::default();
        for job in runs.iter().filter_map(|r| jobs.get(&r.id)).flatten() {
            if let (Some(start), Some(end)) = (job.started_at, job.finished_at) {
                let t = totals.entry(job.name.as_str()).or_default();
                t.0 += (end - start).whole_seconds().max(0);
                t.1 += 1;
            }
        }
        // Ties go to the first name, so the answer doesn't flicker.
        let best = totals
            .into_iter()
            .map(|(name, (sum, n))| (name, sum / n))
            .max_by_key(|&(name, mean)| (mean, std::cmp::Reverse(name)));
        if let Some((name, seconds)) = best {
            out.insert(
                *project,
                hod_api::SlowJob {
                    name: name.to_string(),
                    seconds,
                },
            );
        }
    }
    Ok(out)
}

/// The run filters both lists share, parsed from their query parameters.
#[derive(Debug, Default)]
pub(super) struct Filters {
    states: Option<Vec<hod_store::RunState>>,
    trigger: Option<String>,
    actor_user: Option<Uuid>,
    text: Option<hod_store::TextQuery>,
    branch_not: Option<String>,
}

/// Event types a run can start from.
const TRIGGERS: [&str; 5] = ["push", "pull_request", "tag", "schedule", "manual"];

impl Filters {
    pub(super) fn new(
        caller: &Caller,
        status: Option<&str>,
        trigger: Option<&str>,
        mine: Option<bool>,
        q: Option<&str>,
        branch_not: Option<&str>,
    ) -> Result<Filters, ApiError> {
        let states = match status.map(str::trim).filter(|s| !s.is_empty()) {
            None => None,
            Some(list) => Some(
                list.split(',')
                    .map(|s| {
                        hod_store::RunState::parse(s.trim()).ok_or_else(|| {
                            ApiError::bad_request(format!(
                                "status {s:?}: want waiting, running, passed, failed or cancelled"
                            ))
                        })
                    })
                    .collect::<Result<Vec<_>, _>>()?,
            ),
        };
        let trigger = match trigger.map(str::trim).filter(|t| !t.is_empty()) {
            None => None,
            Some(t) if TRIGGERS.contains(&t) => Some(t.to_string()),
            Some(t) => {
                return Err(ApiError::bad_request(format!(
                    "trigger {t:?}: want one of {}",
                    TRIGGERS.join(", ")
                )));
            }
        };
        // Someone not signed in as a user started no runs.
        let actor_user = match mine {
            Some(true) => Some(caller.user().map_or(Uuid::nil(), |u| u.as_uuid())),
            _ => None,
        };
        Ok(Filters {
            states,
            trigger,
            actor_user,
            text: q.and_then(hod_store::TextQuery::parse),
            branch_not: branch_not
                .map(str::trim)
                .filter(|b| !b.is_empty())
                .map(str::to_string),
        })
    }

    /// The store filter for these, to complete with the list's own fields.
    pub(super) fn filter(&self) -> RunFilter<'_> {
        RunFilter {
            states: self.states.as_deref(),
            trigger: self.trigger.as_deref(),
            actor_user: self.actor_user,
            text: self.text.as_ref(),
            branch_not: self.branch_not.as_deref(),
            ..RunFilter::default()
        }
    }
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
    /// Only runs in one of these states, comma-separated: `waiting`,
    /// `running`, `passed`, `failed`, `cancelled`.
    status: Option<String>,
    /// Only runs this event type started: `push`, `pull_request`, `tag`,
    /// `schedule` or `manual`.
    trigger: Option<String>,
    /// Only runs the caller started (`true`).
    mine: Option<bool>,
    /// Text to match: `#12` or `12` the run number, 4 or more hex digits a
    /// commit SHA prefix, and otherwise a substring of the branch or title,
    /// ignoring case.
    q: Option<String>,
    /// Leave out runs on branches this glob matches, such as `renovate/*`
    /// (`*` is any run of characters).
    branch_not: Option<String>,
    /// Most runs to return: 50 by default, at most 500.
    limit: Option<u32>,
    /// `next_cursor` from the previous page.
    cursor: Option<String>,
}

/// List an org's runs, newest first, with their jobs' summaries.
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
    let more = Filters::new(
        &caller,
        q.status.as_deref(),
        q.trigger.as_deref(),
        q.mine,
        q.q.as_deref(),
        q.branch_not.as_deref(),
    )?;
    let filter = RunFilter {
        project: q.project.as_deref().filter(|p| !p.is_empty()),
        git_ref: git_ref.as_deref(),
        sha: q.sha.as_deref().filter(|s| !s.is_empty()),
        projects: access.visible().ids(),
        ..more.filter()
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

/// List a project's runs, newest first, with their jobs' summaries.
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
    let more = Filters::new(
        &caller,
        q.status.as_deref(),
        q.trigger.as_deref(),
        q.mine,
        q.q.as_deref(),
        q.branch_not.as_deref(),
    )?;
    let filter = RunFilter {
        project: Some(&project),
        git_ref: git_ref.as_deref(),
        sha: q.sha.as_deref().filter(|s| !s.is_empty()),
        projects: None,
        ..more.filter()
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
    /// Add each project's last N runs on its default branch (at most 50),
    /// and the job slowest on average over them.
    history: Option<u32>,
}

/// The most runs `history=` returns per project.
const MAX_HISTORY: u32 = 50;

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
    let repo = q.repo.as_deref().filter(|r| !r.is_empty());
    let projects = app
        .store
        .list_projects(access.org(), access.visible(), repo)
        .await?;
    let history_n = q.history.filter(|&n| n > 0);
    let mut history = match history_n {
        None => Default::default(),
        Some(n) => {
            let ids: Vec<Uuid> = projects.iter().map(|p| p.id).collect();
            app.store
                .default_branch_history(access.org(), &ids, i64::from(n.min(MAX_HISTORY)))
                .await?
        }
    };
    let mut slowest = match history_n {
        None => Default::default(),
        Some(_) => slowest_jobs(&app, access.org(), &history).await?,
    };
    let own = access.own_project_roles(&app).await?;
    let projects = projects
        .into_iter()
        .map(|p| {
            let id = p.id;
            let role = access.project_role(p.public, own.get(&id).copied());
            Project {
                history: history_n.map(|_| {
                    history
                        .remove(&id)
                        .unwrap_or_default()
                        .into_iter()
                        .map(|h| hod_api::HistoryRun {
                            number: h.number,
                            status: h.status,
                            result: h.result,
                            attempt: h.attempt,
                            started_at: h.started_at,
                            finished_at: h.finished_at,
                        })
                        .collect()
                }),
                slowest_job: slowest.remove(&id),
                ..super::members::project_to_api(p, role)
            }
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
    let details = serde_json::json!({"attempt": attempt, "jobs": req.jobs});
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
    let (run, job) = find_job(app, access, number, job).await?;
    let job_id = job.id;
    let attempts = app.store.job_attempts(org_id, job_id).await?;
    let job = with_hints(app, org_id, project, vec![job]).await?.remove(0);
    let mut api = job_to_api(job);
    with_outputs(app, org_id, run.id, std::slice::from_mut(&mut api)).await?;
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
        let guard = hosts.first().map(|first| hod_api::Guard {
            origin: first.origin.clone(),
            mode: first.mode.clone(),
            hosts: hosts
                .iter()
                .map(|h| hod_api::GuardHost {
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
    let limit = page_limit(limit, DEFAULT_LIMIT, MAX_LIMIT)?;
    let before = parse_cursor(cursor)?;
    let mut runs = app
        .store
        .list_runs(org_id, filter, before, i64::from(limit) + 1)
        .await?;
    let more = runs.len() > limit as usize;
    runs.truncate(limit as usize);
    let next_cursor = runs.last().filter(|_| more).map(|r| r.id.to_string());
    let ids: Vec<Uuid> = runs.iter().map(|r| r.id).collect();
    let mut jobs = app.store.jobs_of_runs(org_id, &ids).await?;
    let runs = runs
        .into_iter()
        .map(|r| {
            let js = jobs.remove(&r.id).unwrap_or_default();
            to_api(org, r, js)
        })
        .collect();
    Ok(Json(RunPage { runs, next_cursor }))
}

/// A run with its jobs for the API, with [`with_hints`], and for a waiting
/// run, what it waits for.
pub(super) async fn run_to_api(
    app: &App,
    org: &str,
    org_id: OrgId,
    run: hod_store::Run,
    jobs: Vec<hod_store::Job>,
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
    mut jobs: Vec<hod_store::Job>,
) -> Result<Vec<hod_store::Job>, ApiError> {
    for j in jobs
        .iter_mut()
        .filter(|j| j.status == JobStatus::Waiting && j.group_joined && !j.group_admitted)
    {
        let group = j.group.clone().unwrap_or_default();
        j.reason = waiting_for(app, org, &group, project).await?;
    }
    for j in jobs.iter_mut().filter(|j| j.status == JobStatus::Queued) {
        let trust = if j.protected {
            RunnerTrust::Protected
        } else {
            RunnerTrust::Unprotected
        };
        if !app
            .store
            .online_runner_covers(
                org,
                &j.runs_on,
                &j.capabilities,
                trust,
                app.runner.runner_offline,
            )
            .await?
        {
            j.reason = no_runner(j, trust);
        }
    }
    Ok(jobs)
}

/// Why no online runner takes `j`, a job for runners of `trust`.
fn no_runner(j: &hod_store::Job, trust: RunnerTrust) -> String {
    let mut wants: Vec<String> = j.runs_on.clone();
    wants.extend(j.capabilities.iter().map(|c| format!("capability {c}")));
    let why = match trust {
        RunnerTrust::Protected => "default-branch and tag jobs run only on protected runners",
        RunnerTrust::Unprotected => {
            "pull request and other-branch jobs run only on unprotected runners"
        }
    };
    if wants.is_empty() {
        format!("no {trust} runner is online: {why}")
    } else {
        format!(
            "no online {trust} runner offers {}: {why}",
            wants.join(", ")
        )
    }
}

pub(super) fn job_to_api(j: hod_store::Job) -> Job {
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

pub(super) fn to_api(org: &str, r: hod_store::Run, jobs: Vec<hod_store::Job>) -> Run {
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
        title: r.title,
        actor: r.actor,
        created_at: r.created_at,
        started_at: r.started_at,
        finished_at: r.finished_at,
        concurrency_group: r.group,
        reason: String::new(),
        jobs,
    }
}
