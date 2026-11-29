//! Log rows through the API (docs/design/logs.md, section 5): a job's or a
//! service's log as numbered rows, its live area, its groups, and a stream
//! of them. Experimental: public and documented, but may still change.

use std::collections::BTreeSet;
use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderName, HeaderValue};
use axum::response::{IntoResponse, Response};
use kiln_api::{LogGroups, LogRows, Problem};
use serde::Deserialize;
use utoipa::IntoParams;

use super::logs::{log_attempt, service_attempt};
use super::{Admin, ApiError, ApiPath, ApiQuery};
use crate::App;
use crate::rows::{LogRef, MAX_PAGE, RowsState};

/// Which rows to read.
#[derive(Debug, Default, Deserialize, IntoParams)]
#[serde(deny_unknown_fields)]
#[into_params(parameter_in = Query)]
pub(super) struct RowsQuery {
    /// The first row, from 1; 1 by default.
    from: Option<u64>,
    /// The last row; at most 5,000 rows after `from` by default and at most.
    to: Option<u64>,
    /// The last `tail` final rows instead (at most 5,000), and the live
    /// area: for opening a log at its end.
    tail: Option<u64>,
    /// `plain` leaves out spans and styles: rows' text only.
    fields: Option<String>,
    /// Which attempt's log: the latest by default.
    attempt: Option<i32>,
}

/// Which attempt's groups, or stream.
#[derive(Debug, Default, Deserialize, IntoParams)]
#[serde(deny_unknown_fields)]
#[into_params(parameter_in = Query)]
pub(super) struct AttemptQuery {
    /// Which attempt's log: the latest by default.
    attempt: Option<i32>,
}

/// Where a rows stream starts.
#[derive(Debug, Default, Deserialize, IntoParams)]
#[serde(deny_unknown_fields)]
#[into_params(parameter_in = Query)]
pub(super) struct StreamQuery {
    /// The last row already held: the stream starts after it; 0 by
    /// default. `Last-Event-ID` wins over it.
    after: Option<u64>,
    /// `plain` leaves out spans and styles.
    fields: Option<String>,
    /// Which attempt's log: the latest by default.
    attempt: Option<i32>,
}

fn plain(fields: Option<&str>) -> Result<bool, ApiError> {
    match fields {
        None => Ok(false),
        Some("plain") => Ok(true),
        Some(f) => Err(ApiError::bad_request(format!(
            "fields={f}: the only choice is plain"
        ))),
    }
}

async fn job_log(
    app: &App,
    (org, project, number, job): &(String, String, i64, String),
    attempt: Option<i32>,
) -> Result<LogRef, ApiError> {
    let (org, job, attempt) = log_attempt(app, org, project, *number, job, attempt).await?;
    Ok(LogRef {
        org,
        job: job.id,
        attempt,
        service: None,
    })
}

async fn service_log(
    app: &App,
    (org, project, number, job, service): &(String, String, i64, String, String),
    attempt: Option<i32>,
) -> Result<LogRef, ApiError> {
    let (org, job, attempt) =
        service_attempt(app, org, project, *number, job, service, attempt).await?;
    Ok(LogRef {
        org,
        job: job.id,
        attempt,
        service: Some(service.clone()),
    })
}

async fn read(app: &App, log: &LogRef, q: &RowsQuery) -> Result<LogRows, ApiError> {
    let plain = plain(q.fields.as_deref())?;
    let RowsState {
        total,
        complete,
        live,
    } = log.state(app).await.map_err(ApiError::internal)?;
    let (from, to) = match (q.tail, q.from, q.to) {
        (Some(_), Some(_), _) | (Some(_), _, Some(_)) => {
            return Err(ApiError::bad_request("tail can't go with from or to"));
        }
        (Some(n), None, None) => (total.saturating_sub(n.min(MAX_PAGE)) + 1, total),
        (None, from, to) => {
            let from = from.unwrap_or(1).max(1);
            let last = from.saturating_add(MAX_PAGE - 1);
            (from, to.unwrap_or(last).min(last).min(total))
        }
    };
    let mut rows = log.rows(app, from, to).await.map_err(ApiError::internal)?;
    // The live area follows the last final row.
    let mut live = if to >= total { live } else { Vec::new() };
    let styles = if plain {
        crate::rows::plain(&mut rows);
        crate::rows::plain(&mut live);
        Default::default()
    } else {
        log.styles(app, &[&rows, &live], &BTreeSet::new())
            .await
            .map_err(ApiError::internal)?
    };
    Ok(LogRows {
        rows,
        styles,
        live,
        total,
        complete,
    })
}

async fn stream(
    app: Arc<App>,
    log: LogRef,
    headers: &HeaderMap,
    q: &StreamQuery,
) -> Result<Response, ApiError> {
    let plain = plain(q.fields.as_deref())?;
    let after = headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse().ok())
        .or(q.after)
        .unwrap_or(0);
    let sse = crate::rows_stream::stream(app, log, after, plain);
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

async fn groups(app: &App, log: &LogRef) -> Result<LogGroups, ApiError> {
    let state = log.state(app).await.map_err(ApiError::internal)?;
    Ok(LogGroups {
        groups: log.groups(app).await.map_err(ApiError::internal)?,
        complete: state.complete,
    })
}

/// Read a job's log as rows. Experimental.
///
/// The log as the server's terminal model left it: one row per line, with
/// a line number that never changes, its text as styled spans and as
/// `plain` text, its step and group, and the program's marks
/// (`::error::`, `::warning::`, `::notice::`). A progress bar redrawn many
/// times is one row in its last state. Rows reaching the end of a running
/// log come with its `live` area, the last lines, which may still change.
/// `tail` opens a log at its end.
#[utoipa::path(
    get,
    path = "/orgs/{org}/projects/{project}/runs/{number}/jobs/{job}/rows",
    tag = "runs",
    extensions(("x-kiln-stability" = json!("experimental"))),
    params(
        ("org" = String, Path, description = "Org name"),
        ("project" = String, Path, description = "Project name"),
        ("number" = i64, Path, description = "Run number within the project"),
        ("job" = String, Path, description = "Job name"),
        RowsQuery,
    ),
    responses(
        (status = OK, body = LogRows, description = "The rows, the styles they use, and the live area"),
        (status = BAD_REQUEST, body = Problem, content_type = "application/problem+json", description = "`tail` with `from` or `to`, or an unknown `fields`"),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org, project, run, job or attempt"),
    )
)]
pub(super) async fn get_rows(
    State(app): State<Arc<App>>,
    _: Admin,
    ApiPath(path): ApiPath<(String, String, i64, String)>,
    ApiQuery(q): ApiQuery<RowsQuery>,
) -> Result<Json<LogRows>, ApiError> {
    let log = job_log(&app, &path, q.attempt).await?;
    Ok(Json(read(&app, &log, &q).await?))
}

/// Follow a job's log rows as Server-Sent Events. Experimental.
///
/// `rows` events (`LogRowsEvent`) carry rows that became final, in order,
/// with the styles they use that the stream hasn't sent; their `id` is the
/// last row's number, so reconnecting with `Last-Event-ID` resumes exactly
/// there. `live` events (`LogLive`) carry the live area whenever it
/// changes, replacing the one before. Once the attempt has ended and every
/// row was sent, an `end` event (`LogEnd`) closes the stream.
#[utoipa::path(
    get,
    path = "/orgs/{org}/projects/{project}/runs/{number}/jobs/{job}/rows/stream",
    tag = "runs",
    extensions(("x-kiln-stability" = json!("experimental"))),
    params(
        ("org" = String, Path, description = "Org name"),
        ("project" = String, Path, description = "Project name"),
        ("number" = i64, Path, description = "Run number within the project"),
        ("job" = String, Path, description = "Job name"),
        ("Last-Event-ID" = Option<u64>, Header, description = "The last row held; wins over `after`"),
        StreamQuery,
    ),
    responses(
        (status = OK, content_type = "text/event-stream", body = String,
         description = "`rows` (`LogRowsEvent`) and `live` (`LogLive`) events, then one `end` event (`LogEnd`)"),
        (status = BAD_REQUEST, body = Problem, content_type = "application/problem+json", description = "An unknown `fields`"),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org, project, run, job or attempt"),
    )
)]
pub(super) async fn stream_rows(
    State(app): State<Arc<App>>,
    _: Admin,
    headers: HeaderMap,
    ApiPath(path): ApiPath<(String, String, i64, String)>,
    ApiQuery(q): ApiQuery<StreamQuery>,
) -> Result<Response, ApiError> {
    let log = job_log(&app, &path, q.attempt).await?;
    stream(app, log, &headers, &q).await
}

/// Read a job's log's groups. Experimental.
///
/// The setup and each step are top-level groups; groups the program made
/// (`::group::`) are inside its step. Each has its row range; a group that
/// is still open has no `last`. Steps' groups are titled with their names.
#[utoipa::path(
    get,
    path = "/orgs/{org}/projects/{project}/runs/{number}/jobs/{job}/groups",
    tag = "runs",
    extensions(("x-kiln-stability" = json!("experimental"))),
    params(
        ("org" = String, Path, description = "Org name"),
        ("project" = String, Path, description = "Project name"),
        ("number" = i64, Path, description = "Run number within the project"),
        ("job" = String, Path, description = "Job name"),
        AttemptQuery,
    ),
    responses(
        (status = OK, body = LogGroups, description = "The group tree"),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org, project, run, job or attempt"),
    )
)]
pub(super) async fn get_groups(
    State(app): State<Arc<App>>,
    _: Admin,
    ApiPath(path): ApiPath<(String, String, i64, String)>,
    ApiQuery(q): ApiQuery<AttemptQuery>,
) -> Result<Json<LogGroups>, ApiError> {
    let log = job_log(&app, &path, q.attempt).await?;
    Ok(Json(groups(&app, &log).await?))
}

/// Read a job's service's log as rows. Experimental.
///
/// Like the job's (`…/jobs/{job}/rows`); a service's log has no steps.
#[utoipa::path(
    get,
    path = "/orgs/{org}/projects/{project}/runs/{number}/jobs/{job}/services/{service}/rows",
    tag = "runs",
    extensions(("x-kiln-stability" = json!("experimental"))),
    params(
        ("org" = String, Path, description = "Org name"),
        ("project" = String, Path, description = "Project name"),
        ("number" = i64, Path, description = "Run number within the project"),
        ("job" = String, Path, description = "Job name"),
        ("service" = String, Path, description = "Service name"),
        RowsQuery,
    ),
    responses(
        (status = OK, body = LogRows, description = "The rows, the styles they use, and the live area"),
        (status = BAD_REQUEST, body = Problem, content_type = "application/problem+json", description = "`tail` with `from` or `to`, or an unknown `fields`"),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org, project, run, job, service or attempt"),
    )
)]
pub(super) async fn get_service_rows(
    State(app): State<Arc<App>>,
    _: Admin,
    ApiPath(path): ApiPath<(String, String, i64, String, String)>,
    ApiQuery(q): ApiQuery<RowsQuery>,
) -> Result<Json<LogRows>, ApiError> {
    let log = service_log(&app, &path, q.attempt).await?;
    Ok(Json(read(&app, &log, &q).await?))
}

/// Follow a job's service's log rows as Server-Sent Events. Experimental.
///
/// The same events as the job's (`…/jobs/{job}/rows/stream`).
#[utoipa::path(
    get,
    path = "/orgs/{org}/projects/{project}/runs/{number}/jobs/{job}/services/{service}/rows/stream",
    tag = "runs",
    extensions(("x-kiln-stability" = json!("experimental"))),
    params(
        ("org" = String, Path, description = "Org name"),
        ("project" = String, Path, description = "Project name"),
        ("number" = i64, Path, description = "Run number within the project"),
        ("job" = String, Path, description = "Job name"),
        ("service" = String, Path, description = "Service name"),
        ("Last-Event-ID" = Option<u64>, Header, description = "The last row held; wins over `after`"),
        StreamQuery,
    ),
    responses(
        (status = OK, content_type = "text/event-stream", body = String,
         description = "`rows` (`LogRowsEvent`) and `live` (`LogLive`) events, then one `end` event (`LogEnd`)"),
        (status = BAD_REQUEST, body = Problem, content_type = "application/problem+json", description = "An unknown `fields`"),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org, project, run, job, service or attempt"),
    )
)]
pub(super) async fn stream_service_rows(
    State(app): State<Arc<App>>,
    _: Admin,
    headers: HeaderMap,
    ApiPath(path): ApiPath<(String, String, i64, String, String)>,
    ApiQuery(q): ApiQuery<StreamQuery>,
) -> Result<Response, ApiError> {
    let log = service_log(&app, &path, q.attempt).await?;
    stream(app, log, &headers, &q).await
}

/// Read a job's service's log's groups. Experimental.
///
/// The groups the service's program made (`::group::`).
#[utoipa::path(
    get,
    path = "/orgs/{org}/projects/{project}/runs/{number}/jobs/{job}/services/{service}/groups",
    tag = "runs",
    extensions(("x-kiln-stability" = json!("experimental"))),
    params(
        ("org" = String, Path, description = "Org name"),
        ("project" = String, Path, description = "Project name"),
        ("number" = i64, Path, description = "Run number within the project"),
        ("job" = String, Path, description = "Job name"),
        ("service" = String, Path, description = "Service name"),
        AttemptQuery,
    ),
    responses(
        (status = OK, body = LogGroups, description = "The group tree"),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org, project, run, job, service or attempt"),
    )
)]
pub(super) async fn get_service_groups(
    State(app): State<Arc<App>>,
    _: Admin,
    ApiPath(path): ApiPath<(String, String, i64, String, String)>,
    ApiQuery(q): ApiQuery<AttemptQuery>,
) -> Result<Json<LogGroups>, ApiError> {
    let log = service_log(&app, &path, q.attempt).await?;
    Ok(Json(groups(&app, &log).await?))
}
