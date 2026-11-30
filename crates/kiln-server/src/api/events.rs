//! `GET /orgs/{org}/events`: changes to runs and jobs, as Server-Sent
//! Events (crate::events).

use std::sync::Arc;

use axum::extract::State;
use axum::http::{HeaderName, HeaderValue, header};
use axum::response::{IntoResponse, Response};
use kiln_api::Problem;
use serde::Deserialize;
use utoipa::IntoParams;

use super::{ApiError, ApiPath, ApiQuery, Caller, find_run};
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
/// too. A comment every 15 s keeps idle streams open through proxies. The
/// stream ends when access in the org changes or the session ends:
/// reconnect, and be checked again.
#[utoipa::path(
    get,
    path = "/orgs/{org}/events",
    // Public projects can be read without signing in (auth.md).
    security((), ("bearer_token" = []), ("session_cookie" = [])),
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
    caller: Caller,
    ApiPath(org): ApiPath<String>,
    ApiQuery(q): ApiQuery<EventsQuery>,
) -> Result<Response, ApiError> {
    use kiln_auth::Action::{OrgBrowse, RunRead};
    let ended = caller.stream_end(&app, &org).await?;
    let (org, topic) = match (q.project, q.run) {
        (None, None) => {
            let access = caller.org(&app, &org, OrgBrowse).await?;
            let topic = match access.visible() {
                kiln_store::Visible::All => Topic::Org,
                v => Topic::Projects(
                    app.store
                        .list_projects(access.org(), v)
                        .await?
                        .into_iter()
                        .map(|p| p.name)
                        .collect(),
                ),
            };
            (access.org(), topic)
        }
        (None, Some(_)) => return Err(ApiError::bad_request("run needs project")),
        (Some(p), None) => {
            let access = caller.project(&app, &org, &p, RunRead).await?;
            (access.org(), Topic::Project(p))
        }
        (Some(p), Some(n)) => {
            let access = caller.project(&app, &org, &p, RunRead).await?;
            let run = find_run(&app, &access, n).await?.0.id;
            (access.org(), Topic::Run(run))
        }
    };
    let sse = crate::events::stream(app.clone(), org, topic, ended);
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
