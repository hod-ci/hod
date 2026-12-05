//! Job and service logs through the API: read from an offset, or follow
//! as Server-Sent Events.

use std::sync::Arc;

use axum::extract::State;
use axum::http::{HeaderName, HeaderValue, header};
use axum::response::{IntoResponse, Response};
use hod_api::{JobStatus, LOG_COMPLETE, LOG_NEXT_OFFSET, Problem};
use hod_store::OrgId;
use serde::Deserialize;
use utoipa::IntoParams;
use uuid::Uuid;

use super::{ApiError, ApiPath, ApiQuery, Caller, find_run};
use crate::App;

/// Where to read a job's log from.
#[derive(Debug, Deserialize, IntoParams)]
#[serde(deny_unknown_fields)]
#[into_params(parameter_in = Query)]
pub(super) struct LogQuery {
    /// Byte offset to read from; 0 by default.
    offset: Option<u64>,
    /// Which attempt's log: the latest by default.
    attempt: Option<i32>,
}

/// Read a job's log from a byte offset.
///
/// Poll with the offset from the `hod-log-next-offset` header to follow a
/// running job, until `hod-log-complete` is `true`. Each attempt has its
/// own log; `attempt` picks an earlier one.
#[utoipa::path(
    get,
    path = "/orgs/{org}/projects/{project}/runs/{number}/jobs/{job}/log",
    // Public projects can be read without signing in (auth.md).
    security((), ("bearer_token" = []), ("session_cookie" = [])),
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
             ("hod-log-next-offset" = u64, description = "Offset to read from next"),
             ("hod-log-complete" = bool, description = "True when the attempt has ended and this response reaches the end of its log"),
         )),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org, project, run, job or attempt"),
    )
)]
pub(super) async fn get_log(
    State(app): State<Arc<App>>,
    caller: Caller,
    ApiPath((org, project, number, job)): ApiPath<(String, String, i64, String)>,
    ApiQuery(q): ApiQuery<LogQuery>,
) -> Result<Response, ApiError> {
    let (org_id, job, attempt) =
        log_attempt(&app, &caller, &org, &project, number, &job, q.attempt).await?;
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

/// The org, job and attempt a log request names: the latest attempt
/// unless `attempt` names another. The caller must be able to read the
/// project.
pub(super) async fn log_attempt(
    app: &App,
    caller: &Caller,
    org: &str,
    project: &str,
    number: i64,
    job: &str,
    attempt: Option<i32>,
) -> Result<(OrgId, hod_store::Job, i32), ApiError> {
    let access = caller
        .project(app, org, project, hod_auth::Action::RunRead)
        .await?;
    let org_id = access.org();
    let (_, jobs) = find_run(app, &access, number).await?;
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
/// The stream also ends when access in the org changes or the session
/// ends: reconnect from the last event, and be checked again.
#[utoipa::path(
    get,
    path = "/orgs/{org}/projects/{project}/runs/{number}/jobs/{job}/log/stream",
    // Public projects can be read without signing in (auth.md).
    security((), ("bearer_token" = []), ("session_cookie" = [])),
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
pub(super) async fn stream_log(
    State(app): State<Arc<App>>,
    caller: Caller,
    headers: axum::http::HeaderMap,
    ApiPath((org, project, number, job)): ApiPath<(String, String, i64, String)>,
    ApiQuery(q): ApiQuery<LogQuery>,
) -> Result<Response, ApiError> {
    let ended = caller.stream_end(&app, &org).await?;
    let (org_id, job, attempt) =
        log_attempt(&app, &caller, &org, &project, number, &job, q.attempt).await?;
    let offset = headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse().ok())
        .or(q.offset)
        .unwrap_or(0);
    let sse = crate::log_stream::stream(app.clone(), org_id, job.id, attempt, None, offset, ended);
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

pub(super) fn service_to_api(s: hod_store::logs::Service) -> Result<hod_api::Service, String> {
    Ok(hod_api::Service {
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
#[expect(
    clippy::too_many_arguments,
    reason = "the path's parts, as log_attempt"
)]
pub(super) async fn service_attempt(
    app: &App,
    caller: &Caller,
    org: &str,
    project: &str,
    number: i64,
    job: &str,
    service: &str,
    attempt: Option<i32>,
) -> Result<(OrgId, hod_store::Job, i32), ApiError> {
    let (org_id, job, attempt) =
        log_attempt(app, caller, org, project, number, job, attempt).await?;
    let data = app
        .store
        .assignment_data(org_id, job.id)
        .await?
        .ok_or_else(|| ApiError::not_found(format!("no job {:?}", job.name)))?;
    let pipeline =
        <hod_pipeline::ir::Pipeline as buffa::Message>::decode_from_slice(&data.pipeline_ir)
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
/// `hod-log-next-offset` header until `hod-log-complete` is `true`. A
/// service's log is what it wrote while its job ran.
#[utoipa::path(
    get,
    path = "/orgs/{org}/projects/{project}/runs/{number}/jobs/{job}/services/{service}/log",
    // Public projects can be read without signing in (auth.md).
    security((), ("bearer_token" = []), ("session_cookie" = [])),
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
             ("hod-log-next-offset" = u64, description = "Offset to read from next"),
             ("hod-log-complete" = bool, description = "True when the attempt has ended and this response reaches the end of the log"),
         )),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org, project, run, job, service or attempt"),
    )
)]
pub(super) async fn get_service_log(
    State(app): State<Arc<App>>,
    caller: Caller,
    ApiPath((org, project, number, job, service)): ApiPath<(String, String, i64, String, String)>,
    ApiQuery(q): ApiQuery<LogQuery>,
) -> Result<Response, ApiError> {
    let (org_id, job, attempt) = service_attempt(
        &app, &caller, &org, &project, number, &job, &service, q.attempt,
    )
    .await?;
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
    // Public projects can be read without signing in (auth.md).
    security((), ("bearer_token" = []), ("session_cookie" = [])),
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
pub(super) async fn stream_service_log(
    State(app): State<Arc<App>>,
    caller: Caller,
    headers: axum::http::HeaderMap,
    ApiPath((org, project, number, job, service)): ApiPath<(String, String, i64, String, String)>,
    ApiQuery(q): ApiQuery<LogQuery>,
) -> Result<Response, ApiError> {
    let ended = caller.stream_end(&app, &org).await?;
    let (org_id, job, attempt) = service_attempt(
        &app, &caller, &org, &project, number, &job, &service, q.attempt,
    )
    .await?;
    let offset = headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse().ok())
        .or(q.offset)
        .unwrap_or(0);
    let sse = crate::log_stream::stream(
        app.clone(),
        org_id,
        job.id,
        attempt,
        Some(service),
        offset,
        ended,
    );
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
pub(super) async fn log_state(
    app: &App,
    org: OrgId,
    job: Uuid,
    attempt: i32,
    service: Option<&str>,
) -> Result<Option<hod_store::logs::LogState>, crate::Error> {
    Ok(match service {
        None => app.store.log_state(org, job, attempt).await?,
        Some(name) => app.store.service_log_state(org, job, attempt, name).await?,
    })
}

/// `job`'s `attempt`'s log from `offset`, and whether that reaches the end
/// of an attempt that has ended. A running attempt's log is in the
/// database; an ended one's moves to blob storage (logs.rs). Any server can
/// read either.
///
/// With `service`, that service's log instead of the job's; a service
/// that hasn't written anything yet has an empty log, complete once the
/// attempt has ended.
///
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
        // A silent service's log ends with its attempt.
        let attempt_now = match service {
            Some(_) => app.store.log_state(org, job, attempt).await?,
            None => None,
        };
        return Ok((
            Vec::new(),
            attempt_now.map_or(unassigned_ended, |s| s.ended),
        ));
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
