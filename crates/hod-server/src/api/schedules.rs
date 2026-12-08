//! Schedules through the API (design/scheduling.md, ADR-0017):
//! create, list, change, pause, resume, run now and delete, and each
//! schedule's fires.

use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use hod_api::{CreateSchedule, Fire, FireList, Problem, Schedule, ScheduleList, UpdateSchedule};
use hod_store::schedules::{NewSchedule, ScheduleSpec};
use hod_store::{OrgId, Project};
use serde::Deserialize;
use utoipa::IntoParams;

use super::{ApiError, ApiJson, ApiPath, ApiQuery, Caller, DEFAULT_LIMIT, MAX_LIMIT};
use crate::schedules::spec;
use crate::{App, trigger};
use hod_auth::Action;

/// The shortest catch-up window: a tick may come a little after its slot.
const MIN_CATCH_UP: u64 = 60;
/// The longest catch-up window.
const MAX_CATCH_UP: u64 = 7 * 86_400;

/// Which schedules to list.
#[derive(Debug, Deserialize, IntoParams)]
#[serde(deny_unknown_fields)]
#[into_params(parameter_in = Query)]
pub(super) struct SchedulesQuery {
    /// Only this project's schedules.
    project: Option<String>,
}

/// How many fires to list.
#[derive(Debug, Deserialize, IntoParams)]
#[serde(deny_unknown_fields)]
#[into_params(parameter_in = Query)]
pub(super) struct FiresQuery {
    /// Most fires to return: 50 by default, at most 500.
    limit: Option<u32>,
}

/// List the org's schedules, or one project's, by project and name, with
/// their next fire times and latest fire.
#[utoipa::path(
    get,
    path = "/orgs/{org}/schedules",
    // Public projects can be read without signing in (auth.md).
    security((), ("bearer_token" = []), ("session_cookie" = [])),
    tag = "schedules",
    params(("org" = String, Path, description = "Org name"), SchedulesQuery),
    responses(
        (status = OK, body = ScheduleList),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org"),
    )
)]
pub(super) async fn list_schedules(
    State(app): State<Arc<App>>,
    caller: Caller,
    ApiPath(org): ApiPath<String>,
    ApiQuery(q): ApiQuery<SchedulesQuery>,
) -> Result<Json<ScheduleList>, ApiError> {
    // A filter, not a path: a project the caller can't read lists nothing,
    // as one that doesn't exist does.
    let access = caller.org(&app, &org, Action::OrgBrowse).await?;
    let schedules = app
        .store
        .list_schedules(access.org(), q.project.as_deref())
        .await?
        .into_iter()
        .filter(|s| access.visible().contains(s.project_id))
        .map(|s| to_api(s, Vec::new()))
        .collect();
    Ok(Json(ScheduleList { schedules }))
}

/// Create a schedule. The cron, time zone and branch are checked, and the
/// pipeline at the branch's head is compiled: if it doesn't compile, or the
/// repository can't be read now, the schedule is still created, with
/// `warnings`.
#[utoipa::path(
    post,
    path = "/orgs/{org}/projects/{project}/schedules",
    tag = "schedules",
    params(
        ("org" = String, Path, description = "Org name"),
        ("project" = String, Path, description = "Project name"),
    ),
    request_body = CreateSchedule,
    responses(
        (status = CREATED, body = Schedule),
        (status = BAD_REQUEST, body = Problem, content_type = "application/problem+json", description = "Bad name, cron, time zone, catch-up or branch"),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org or project"),
        (status = CONFLICT, body = Problem, content_type = "application/problem+json", description = "The project has a schedule with that name"),
    )
)]
pub(super) async fn create_schedule(
    State(app): State<Arc<App>>,
    caller: Caller,
    ApiPath((org, project)): ApiPath<(String, String)>,
    ApiJson(req): ApiJson<CreateSchedule>,
) -> Result<(StatusCode, Json<Schedule>), ApiError> {
    let access = caller
        .project(&app, &org, &project, Action::ScheduleWrite)
        .await?;
    let (org_id, project) = (access.org(), access.project().clone());
    if !hod_api::is_valid_name(&req.name) {
        return Err(ApiError::bad_request(format!(
            "{:?} is not a schedule name: letters, digits, '.', '_' and '-'",
            req.name
        )));
    }
    let new = ScheduleSpec {
        cron: req.cron.trim().to_string(),
        timezone: req.timezone.trim().to_string(),
        branch: req.branch.trim().to_string(),
        overlap: req.overlap,
        catch_up: catch_up(req.catch_up)?,
        only_if_changed: req.only_if_changed,
    };
    let parsed =
        spec(project.id, &req.name, &new.cron, &new.timezone).map_err(ApiError::bad_request)?;
    let warnings = check(&app, &project, &new.branch, &req.name).await?;
    let now = app.clock.now();
    let next_fire_at = parsed
        .next_after(now)
        .ok_or_else(|| ApiError::bad_request(format!("cron {:?} never fires again", new.cron)))?;
    let created = app
        .store
        .create_schedule(
            org_id,
            NewSchedule {
                project_id: project.id,
                name: req.name.clone(),
                spec: new,
                next_fire_at,
                created_by: caller.actor_name(&app).await?,
            },
        )
        .await?;
    if created.is_none() {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            format!("{} already has a schedule {:?}", project.name, req.name),
        ));
    }
    tracing::info!(project = %project.name, schedule = %req.name, "schedule created");
    audit(&app, &caller, org_id, &project.name, &req.name, "create").await?;
    let s = get(&app, org_id, &project.name, &req.name).await?;
    Ok((StatusCode::CREATED, Json(to_api(s, warnings))))
}

/// A schedule, with its next fire times and latest fire.
#[utoipa::path(
    get,
    path = "/orgs/{org}/projects/{project}/schedules/{name}",
    // Public projects can be read without signing in (auth.md).
    security((), ("bearer_token" = []), ("session_cookie" = [])),
    tag = "schedules",
    params(
        ("org" = String, Path, description = "Org name"),
        ("project" = String, Path, description = "Project name"),
        ("name" = String, Path, description = "Schedule name"),
    ),
    responses(
        (status = OK, body = Schedule),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org, project or schedule"),
    )
)]
pub(super) async fn get_schedule(
    State(app): State<Arc<App>>,
    caller: Caller,
    ApiPath((org, project, name)): ApiPath<(String, String, String)>,
) -> Result<Json<Schedule>, ApiError> {
    let org_id = caller
        .project(&app, &org, &project, Action::ScheduleRead)
        .await?
        .org();
    Ok(Json(to_api(
        get(&app, org_id, &project, &name).await?,
        Vec::new(),
    )))
}

/// Change a schedule. Absent fields stay as they are. A new cron or time
/// zone moves the next fire time; checks and warnings are as on create.
#[utoipa::path(
    patch,
    path = "/orgs/{org}/projects/{project}/schedules/{name}",
    tag = "schedules",
    params(
        ("org" = String, Path, description = "Org name"),
        ("project" = String, Path, description = "Project name"),
        ("name" = String, Path, description = "Schedule name"),
    ),
    request_body = UpdateSchedule,
    responses(
        (status = OK, body = Schedule),
        (status = BAD_REQUEST, body = Problem, content_type = "application/problem+json", description = "Bad cron, time zone, catch-up or branch"),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org, project or schedule"),
    )
)]
pub(super) async fn update_schedule(
    State(app): State<Arc<App>>,
    caller: Caller,
    ApiPath((org, project, name)): ApiPath<(String, String, String)>,
    ApiJson(req): ApiJson<UpdateSchedule>,
) -> Result<Json<Schedule>, ApiError> {
    let access = caller
        .project(&app, &org, &project, Action::ScheduleWrite)
        .await?;
    let (org_id, p) = (access.org(), access.project().clone());
    let old = get(&app, org_id, &p.name, &name).await?;
    let trimmed =
        |v: Option<String>, old: &str| v.map_or_else(|| old.to_string(), |v| v.trim().to_string());
    let new = ScheduleSpec {
        cron: trimmed(req.cron, &old.cron),
        timezone: trimmed(req.timezone, &old.timezone),
        branch: trimmed(req.branch, &old.branch),
        overlap: req.overlap.unwrap_or(old.overlap),
        catch_up: match req.catch_up {
            Some(c) => catch_up(c)?,
            None => old.catch_up,
        },
        only_if_changed: req.only_if_changed.unwrap_or(old.only_if_changed),
    };
    let parsed = spec(p.id, &name, &new.cron, &new.timezone).map_err(ApiError::bad_request)?;
    // A branch that is gone only refuses the change that names it: other
    // fields of the schedule can still be changed, with a warning.
    let warnings = match check(&app, &p, &new.branch, &name).await {
        Err(e) if new.branch == old.branch && e.status == StatusCode::BAD_REQUEST => {
            vec![e.detail]
        }
        other => other?,
    };
    // The next slot stays unless when it fires changed: moving it from now
    // could skip a slot that is due but not ticked yet.
    let next_fire_at = if new.cron == old.cron && new.timezone == old.timezone {
        old.next_fire_at
    } else {
        parsed.next_after(app.clock.now()).ok_or_else(|| {
            ApiError::bad_request(format!("cron {:?} never fires again", new.cron))
        })?
    };
    app.store
        .update_schedule(org_id, old.id, &new, next_fire_at)
        .await?;
    tracing::info!(project = %p.name, schedule = %name, "schedule changed");
    audit(&app, &caller, org_id, &p.name, &name, "update").await?;
    let s = get(&app, org_id, &p.name, &name).await?;
    Ok(Json(to_api(s, warnings)))
}

/// Delete a schedule and its fires. Its runs stay.
#[utoipa::path(
    delete,
    path = "/orgs/{org}/projects/{project}/schedules/{name}",
    tag = "schedules",
    params(
        ("org" = String, Path, description = "Org name"),
        ("project" = String, Path, description = "Project name"),
        ("name" = String, Path, description = "Schedule name"),
    ),
    responses(
        (status = NO_CONTENT, description = "Deleted"),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org, project or schedule"),
    )
)]
pub(super) async fn delete_schedule(
    State(app): State<Arc<App>>,
    caller: Caller,
    ApiPath((org, project, name)): ApiPath<(String, String, String)>,
) -> Result<StatusCode, ApiError> {
    let org_id = caller
        .project(&app, &org, &project, Action::ScheduleWrite)
        .await?
        .org();
    let s = get(&app, org_id, &project, &name).await?;
    app.store.delete_schedule(org_id, s.id).await?;
    tracing::info!(project = %project, schedule = %name, "schedule deleted");
    audit(&app, &caller, org_id, &project, &name, "delete").await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Pause a schedule: no slot fires until it resumes. Idempotent.
#[utoipa::path(
    post,
    path = "/orgs/{org}/projects/{project}/schedules/{name}/pause",
    tag = "schedules",
    params(
        ("org" = String, Path, description = "Org name"),
        ("project" = String, Path, description = "Project name"),
        ("name" = String, Path, description = "Schedule name"),
    ),
    responses(
        (status = OK, body = Schedule),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org, project or schedule"),
    )
)]
pub(super) async fn pause_schedule(
    State(app): State<Arc<App>>,
    caller: Caller,
    ApiPath((org, project, name)): ApiPath<(String, String, String)>,
) -> Result<Json<Schedule>, ApiError> {
    set_paused(&app, &caller, &org, &project, &name, true).await
}

/// Resume a paused schedule from its next slot after now: slots while it
/// was paused don't catch up. Idempotent.
#[utoipa::path(
    post,
    path = "/orgs/{org}/projects/{project}/schedules/{name}/resume",
    tag = "schedules",
    params(
        ("org" = String, Path, description = "Org name"),
        ("project" = String, Path, description = "Project name"),
        ("name" = String, Path, description = "Schedule name"),
    ),
    responses(
        (status = OK, body = Schedule),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org, project or schedule"),
    )
)]
pub(super) async fn resume_schedule(
    State(app): State<Arc<App>>,
    caller: Caller,
    ApiPath((org, project, name)): ApiPath<(String, String, String)>,
) -> Result<Json<Schedule>, ApiError> {
    set_paused(&app, &caller, &org, &project, &name, false).await
}

async fn set_paused(
    app: &App,
    caller: &Caller,
    org: &str,
    project: &str,
    name: &str,
    paused: bool,
) -> Result<Json<Schedule>, ApiError> {
    let org_id = caller
        .project(app, org, project, Action::ScheduleWrite)
        .await?
        .org();
    let s = get(app, org_id, project, name).await?;
    let next = if paused || s.paused_at.is_none() {
        s.next_fire_at
    } else {
        // A spec that no longer parses resumes now: the tick records why
        // and tries again later, rather than catching up paused slots.
        let now = app.clock.now();
        spec(s.project_id, &s.name, &s.cron, &s.timezone)
            .ok()
            .and_then(|p| p.next_after(now))
            .unwrap_or(now.max(s.next_fire_at))
    };
    app.store
        .set_schedule_paused(org_id, s.id, paused, next)
        .await?;
    let verb = if paused { "paused" } else { "resumed" };
    tracing::info!(project = %project, schedule = %name, "schedule {verb}");
    audit(app, caller, org_id, project, name, verb).await?;
    Ok(Json(to_api(
        get(app, org_id, project, name).await?,
        Vec::new(),
    )))
}

/// Run a schedule now, paused or not, whatever `only_if_changed` says. The
/// run starts in the background; its fire says which run it is.
#[utoipa::path(
    post,
    path = "/orgs/{org}/projects/{project}/schedules/{name}/run",
    tag = "schedules",
    params(
        ("org" = String, Path, description = "Org name"),
        ("project" = String, Path, description = "Project name"),
        ("name" = String, Path, description = "Schedule name"),
    ),
    responses(
        (status = ACCEPTED, body = Fire, description = "The fire, pending"),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org, project or schedule"),
    )
)]
pub(super) async fn run_schedule(
    State(app): State<Arc<App>>,
    caller: Caller,
    ApiPath((org, project, name)): ApiPath<(String, String, String)>,
) -> Result<(StatusCode, Json<Fire>), ApiError> {
    let org_id = caller
        .project(&app, &org, &project, Action::ScheduleWrite)
        .await?
        .org();
    let s = get(&app, org_id, &project, &name).await?;
    let at = app.clock.now();
    let id = app
        .store
        .run_schedule_now(org_id, s.id, at)
        .await?
        .ok_or_else(|| ApiError::not_found("the schedule is gone"))?;
    tracing::info!(project = %project, schedule = %name, "schedule run by hand");
    audit(&app, &caller, org_id, &project, &name, "run").await?;
    Ok((
        StatusCode::ACCEPTED,
        Json(Fire {
            id: id.to_string(),
            scheduled_for: at,
            manual: true,
            status: hod_api::FireStatus::Pending,
            reason: String::new(),
            run: None,
            attempts: 0,
            finished_at: None,
        }),
    ))
}

/// A schedule's fires, newest first: when each slot fired and what came of
/// it, skipped slots included.
#[utoipa::path(
    get,
    path = "/orgs/{org}/projects/{project}/schedules/{name}/fires",
    // Public projects can be read without signing in (auth.md).
    security((), ("bearer_token" = []), ("session_cookie" = [])),
    tag = "schedules",
    params(
        ("org" = String, Path, description = "Org name"),
        ("project" = String, Path, description = "Project name"),
        ("name" = String, Path, description = "Schedule name"),
        FiresQuery,
    ),
    responses(
        (status = OK, body = FireList),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org, project or schedule"),
    )
)]
pub(super) async fn list_fires(
    State(app): State<Arc<App>>,
    caller: Caller,
    ApiPath((org, project, name)): ApiPath<(String, String, String)>,
    ApiQuery(q): ApiQuery<FiresQuery>,
) -> Result<Json<FireList>, ApiError> {
    let org_id = caller
        .project(&app, &org, &project, Action::ScheduleRead)
        .await?
        .org();
    let s = get(&app, org_id, &project, &name).await?;
    let limit = q.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
    let fires = app
        .store
        .list_fires(org_id, s.id, i64::from(limit))
        .await?
        .into_iter()
        .map(fire_to_api)
        .collect();
    Ok(Json(FireList { fires }))
}

/// Records a change to schedule `name` of `project` in the audit log.
async fn audit(
    app: &App,
    caller: &Caller,
    org: OrgId,
    project: &str,
    name: &str,
    change: &str,
) -> Result<(), ApiError> {
    let target = format!("{project}/schedules/{name}");
    let details = serde_json::json!({ "change": change });
    caller
        .audit(app, org, Action::ScheduleWrite, target, details)
        .await
}

async fn get(
    app: &App,
    org: OrgId,
    project: &str,
    name: &str,
) -> Result<hod_store::schedules::Schedule, ApiError> {
    app.store
        .get_schedule(org, project, name)
        .await?
        .ok_or_else(|| ApiError::not_found(format!("{project} has no schedule {name:?}")))
}

fn catch_up(secs: u64) -> Result<Duration, ApiError> {
    if (MIN_CATCH_UP..=MAX_CATCH_UP).contains(&secs) {
        Ok(Duration::from_secs(secs))
    } else {
        Err(ApiError::bad_request(format!(
            "catch_up must be from {MIN_CATCH_UP} seconds to a week"
        )))
    }
}

/// The branch must exist; anything else that would stop runs is a warning.
async fn check(
    app: &App,
    project: &Project,
    branch: &str,
    name: &str,
) -> Result<Vec<String>, ApiError> {
    let repo = match trigger::resolve(app, trigger::Target::Project(project)).await {
        Ok(repo) => repo,
        Err(trigger::Error::Invalid(m) | trigger::Error::NotVisible(m)) => {
            return Err(ApiError::bad_request(m));
        }
        // The forge may answer later: its runs would wait for it.
        Err(e) => return Ok(vec![e.to_string()]),
    };
    match trigger::check_schedule(app, &repo, branch, name).await {
        Ok(w) => Ok(w),
        Err(trigger::Error::Invalid(m)) => Err(ApiError::bad_request(m)),
        Err(e) => Err(ApiError::internal(e)),
    }
}

fn to_api(s: hod_store::schedules::Schedule, warnings: Vec<String>) -> Schedule {
    let next = if s.paused_at.is_some() {
        Vec::new()
    } else {
        let mut next = vec![s.next_fire_at];
        if let Ok(p) = spec(s.project_id, &s.name, &s.cron, &s.timezone) {
            next.extend(p.next_n(s.next_fire_at, 2));
        }
        next
    };
    Schedule {
        project: s.project,
        name: s.name,
        cron: s.cron,
        timezone: s.timezone,
        branch: s.branch,
        overlap: s.overlap,
        catch_up: s.catch_up.as_secs(),
        only_if_changed: s.only_if_changed,
        paused_at: s.paused_at,
        next,
        last_fire: s.last_fire.map(fire_to_api),
        created_by: s.created_by,
        created_at: s.created_at,
        warnings,
    }
}

fn fire_to_api(f: hod_store::schedules::Fire) -> Fire {
    Fire {
        id: f.id.to_string(),
        scheduled_for: f.scheduled_for,
        manual: f.manual,
        status: f.status,
        reason: f.reason,
        run: f.run.map(|(p, n)| format!("{p}#{n}")),
        attempts: f.attempts,
        finished_at: f.finished_at,
    }
}
