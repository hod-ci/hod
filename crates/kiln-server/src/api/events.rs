//! `GET /orgs/{org}/events`: changes to runs and jobs, as Server-Sent
//! Events (crate::events).

use std::sync::Arc;

use axum::extract::State;
use axum::http::{HeaderName, HeaderValue, header};
use axum::response::{IntoResponse, Response};
use kiln_api::Problem;
use serde::Deserialize;
use utoipa::IntoParams;

use super::{Admin, ApiError, ApiPath, ApiQuery, find_run, org_id};
use crate::App;
use crate::events::Topic;

/// Which changes to follow: the whole org's by default.
#[derive(Debug, Deserialize, IntoParams)]
#[serde(deny_unknown_fields)]
#[into_params(parameter_in = Query)]
pub(super) struct EventsQuery {
    /// Only this project's runs and jobs.
    project: Option<String>,
    /// Only this run of `project` and its jobs.
    run: Option<i64>,
}

/// Follow changes to runs and jobs as Server-Sent Events. Experimental.
///
/// Events hint at changes rather than carry them: `run` (`RunHint`) and
/// `job` (`JobHint`) events give a row's new `version` and the fields a
/// list shows, and anything else is fetched. Hints may come more than
/// once and out of order; drop any older than the version held. The
/// stream starts with `hello` (`Hello`, with the server's time); fetch
/// what is shown after it. `resync` means changes may have been missed:
/// fetch again. Nothing is replayed, so after a reconnect, fetch again
/// too. A comment every 15 s keeps idle streams open through proxies.
#[utoipa::path(
    get,
    path = "/orgs/{org}/events",
    tag = "runs",
    // Public and documented, but may still change (ui.md, section 3).
    extensions(("x-kiln-stability" = json!("experimental"))),
    params(
        ("org" = String, Path, description = "Org name"),
        EventsQuery,
    ),
    responses(
        (status = OK, content_type = "text/event-stream", body = String,
         description = "`hello`, then `run` (`RunHint`), `job` (`JobHint`) and `resync` events"),
        (status = BAD_REQUEST, body = Problem, content_type = "application/problem+json", description = "`run` without `project`"),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org, project or run"),
    )
)]
pub(super) async fn stream_events(
    State(app): State<Arc<App>>,
    _: Admin,
    ApiPath(org): ApiPath<String>,
    ApiQuery(q): ApiQuery<EventsQuery>,
) -> Result<Response, ApiError> {
    let org = org_id(&app, &org).await?;
    let topic = match (q.project, q.run) {
        (None, None) => Topic::Org,
        (None, Some(_)) => return Err(ApiError::bad_request("run needs project")),
        (Some(p), None) => {
            if !app.store.project_exists(org, &p).await? {
                return Err(ApiError::not_found(format!("no project {p:?}")));
            }
            Topic::Project(p)
        }
        (Some(p), Some(n)) => Topic::Run(find_run(&app, org, &p, n).await?.0.id),
    };
    let sse = crate::events::stream(app.clone(), org, topic);
    Ok((
        [
            // nginx buffers responses unless told not to.
            (
                HeaderName::from_static("x-accel-buffering"),
                HeaderValue::from_static("no"),
            ),
            (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
        ],
        sse,
    )
        .into_response())
}
