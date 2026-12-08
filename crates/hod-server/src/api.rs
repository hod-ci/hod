//! The public REST API under `/api/v1` (design/rest-api.md). Types are
//! in `hod-api`; the OpenAPI document is generated from the handlers'
//! `#[utoipa::path]` annotations and committed as `api/openapi.json`.
//!
//! Every handler authorizes its caller through [`Caller`] (auth/caller.rs;
//! design/auth.md), except forge webhooks, which are signed instead,
//! and the runner downloads, which are public. Errors are RFC 9457 problem
//! details.

mod components;
mod events;
mod forges;
mod invites;
mod logs;
mod members;
mod projects;
mod rows;
mod runner_downloads;
mod runners;
mod runs;
mod schedules;
mod search;
mod secrets;
mod sessions;
mod tokens;
mod webhooks;

use hod_api::Chain;
use std::sync::{Arc, OnceLock};

use axum::extract::rejection::{JsonRejection, PathRejection, QueryRejection};
use axum::extract::{FromRequest, FromRequestParts, Request, State};
use axum::http::request::Parts;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router};
use hod_api::{PROBLEM_JSON, Problem, ServerInfo};
use serde::de::DeserializeOwned;
use utoipa::openapi::security::{ApiKey, ApiKeyValue, Http, HttpAuthScheme, SecurityScheme};
use utoipa::{Modify, OpenApi};
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

pub(crate) use crate::auth::Caller;
use crate::{App, VERSION, advance};

pub(crate) use logs::read_log;
pub(crate) use runs::{job_view, run_view};

/// Runs per page when the caller doesn't say.
const DEFAULT_LIMIT: u32 = 50;
/// The most runs per page.
const MAX_LIMIT: u32 = 500;

#[derive(OpenApi)]
#[openapi(
    info(
        title = "Hod API",
        description = "The public API of a Hod server: trigger, read, list, cancel and rerun runs, read jobs and their logs, and receive forge webhooks. Until Hod 0.1, v1 may change in ways that break clients.",
    ),
    modifiers(&Credentials),
    security(("bearer_token" = []), ("session_cookie" = [])),
    components(schemas(
        Problem,
        hod_api::LogText,
        hod_api::LogEnd,
        hod_api::Hello,
        hod_api::RunHint,
        hod_api::JobHint,
        hod_api::ProjectHint
    )),
)]
struct ApiDoc;

/// Declares the bearer token and the web UI's session cookie.
struct Credentials;

impl Modify for Credentials {
    fn modify(&self, openapi: &mut utoipa::openapi::OpenApi) {
        let components = openapi.components.get_or_insert_with(Default::default);
        let mut bearer = Http::new(HttpAuthScheme::Bearer);
        bearer.description = Some(
            "The admin token (`HOD_ADMIN_TOKEN`), or a personal token (`hod_pat_`) acting for its user in one org, capped at its role. What a caller may do follows its roles (design/auth.md).".into(),
        );
        components.add_security_scheme("bearer_token", SecurityScheme::Http(bearer));
        // The web UI's session (rest-api.md, section 7): `__Host-hod_session`
        // when the server's public URL is https, else `hod_session_<port>`.
        components.add_security_scheme(
            "session_cookie",
            SecurityScheme::ApiKey(ApiKey::Cookie(ApiKeyValue::with_description(
                "__Host-hod_session",
                "The web UI's session cookie: `__Host-hod_session` over https, `hod_session_<port>` over plain http. Changes must come from Hod's own pages.",
            ))),
        );
    }
}

/// The API's routes, with their OpenAPI paths, under `/api/v1`.
fn routes() -> OpenApiRouter<Arc<App>> {
    let v1 = OpenApiRouter::new()
        .routes(routes!(server_info))
        .routes(routes!(members::list_users, members::create_user))
        .routes(routes!(members::get_org, members::update_org))
        .routes(routes!(members::update_project))
        .routes(routes!(members::list_org_members))
        .routes(routes!(members::set_org_member, members::remove_org_member))
        .routes(routes!(members::list_project_members))
        .routes(routes!(
            members::set_project_member,
            members::remove_project_member
        ))
        .routes(routes!(members::list_audit))
        .routes(routes!(members::update_user))
        .routes(routes!(members::try_role_rule))
        .routes(routes!(invites::list_invites, invites::create_invite))
        .routes(routes!(invites::revoke_invite))
        .routes(routes!(invites::accept_invite))
        .routes(routes!(sessions::create_login_code))
        .routes(routes!(sessions::sign_in))
        .routes(routes!(sessions::sign_out))
        .routes(routes!(sessions::providers))
        .routes(routes!(sessions::current))
        .routes(routes!(tokens::create_token, tokens::list_tokens))
        .routes(routes!(tokens::revoke_token))
        .routes(routes!(tokens::current_token))
        .routes(routes!(tokens::list_my_tokens))
        .routes(routes!(tokens::create_cli_code))
        .routes(routes!(tokens::exchange_cli_code))
        .routes(routes!(runs::trigger_run, runs::list_runs))
        .routes(routes!(projects::create_project, runs::list_projects))
        .routes(routes!(forges::list_forges))
        .routes(routes!(forges::list_github_repositories))
        .routes(routes!(runs::list_project_runs))
        .routes(routes!(search::search))
        .routes(routes!(runs::get_run))
        .routes(routes!(runs::cancel_run))
        .routes(routes!(runs::rerun_run))
        .routes(routes!(runs::get_job))
        .routes(routes!(logs::get_log))
        .routes(routes!(logs::stream_log))
        .routes(routes!(logs::get_service_log))
        .routes(routes!(logs::stream_service_log))
        .routes(routes!(rows::get_rows))
        .routes(routes!(rows::stream_rows))
        .routes(routes!(rows::get_groups))
        .routes(routes!(rows::get_service_rows))
        .routes(routes!(rows::stream_service_rows))
        .routes(routes!(rows::get_service_groups))
        .routes(routes!(rows::search_rows))
        .routes(routes!(rows::get_overview))
        .routes(routes!(rows::search_service_rows))
        .routes(routes!(rows::get_service_overview))
        .routes(routes!(events::stream_events))
        .routes(routes!(webhooks::forgejo_webhook))
        .routes(routes!(webhooks::gitlab_webhook))
        .routes(routes!(webhooks::github_webhook))
        .routes(routes!(webhooks::list_deliveries))
        .routes(routes!(
            runners::create_runner_token,
            runners::list_runner_tokens
        ))
        .routes(routes!(runners::delete_runner_token))
        .routes(routes!(runners::list_runners))
        .routes(routes!(runners::delete_runner))
        .routes(routes!(runner_downloads::list_runner_downloads))
        .routes(routes!(runner_downloads::get_runner_download))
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
        .routes(routes!(schedules::list_fires))
        .routes(routes!(components::resolve_components))
        .routes(routes!(components::get_component_files))
        .routes(routes!(secrets::list_secrets))
        .routes(routes!(
            secrets::get_org_secret,
            secrets::set_org_secret,
            secrets::update_org_secret,
            secrets::delete_org_secret
        ))
        .routes(routes!(
            secrets::get_project_secret,
            secrets::set_project_secret,
            secrets::update_project_secret,
            secrets::delete_project_secret
        ));
    OpenApiRouter::with_openapi(ApiDoc::openapi()).nest(hod_api::PREFIX, v1)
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
    code: Option<&'static str>,
    /// Seconds to wait before trying again (`Retry-After`).
    retry_after: Option<u32>,
    /// [`Problem::install_url`].
    install_url: Option<String>,
}

impl ApiError {
    pub(crate) fn new(status: StatusCode, detail: impl Into<String>) -> Self {
        ApiError {
            status,
            detail: detail.into(),
            code: None,
            retry_after: None,
            install_url: None,
        }
    }

    /// The same error, telling the client to try again in `seconds`.
    pub(crate) fn with_retry_after(self, seconds: u32) -> Self {
        ApiError {
            retry_after: Some(seconds),
            ..self
        }
    }

    /// The same error with a code programs act on ([`Problem::code`]).
    pub(crate) fn with_code(self, code: &'static str) -> Self {
        ApiError {
            code: Some(code),
            ..self
        }
    }

    /// The same error, with where to install the GitHub App
    /// ([`Problem::install_url`]).
    pub(crate) fn with_install_url(self, url: String) -> Self {
        ApiError {
            install_url: Some(url),
            ..self
        }
    }

    pub(crate) fn bad_request(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, detail)
    }

    pub(crate) fn not_found(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, detail)
    }

    fn from_advance(e: advance::Error) -> Self {
        match e {
            advance::Error::NotFound => ApiError::not_found("the run is gone"),
            advance::Error::Conflict(m) => Self::new(StatusCode::CONFLICT, m),
            advance::Error::Nothing(m) => Self::new(StatusCode::UNPROCESSABLE_ENTITY, m),
            e => ApiError::internal(e),
        }
    }

    /// Logs a server-side failure and returns a generic error, so database
    /// details don't reach callers.
    pub(crate) fn internal(e: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> Self {
        let e = e.into();
        tracing::error!(error = %Chain(&*e), "request failed");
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
            code: self.code.map(str::to_string),
            install_url: self.install_url,
        };
        let mut r = (self.status, Json(problem)).into_response();
        r.headers_mut()
            .insert(header::CONTENT_TYPE, HeaderValue::from_static(PROBLEM_JSON));
        if let Some(seconds) = self.retry_after {
            r.headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from(seconds));
        }
        if self.status == StatusCode::UNAUTHORIZED {
            r.headers_mut()
                .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
        }
        r
    }
}

impl From<hod_store::Error> for ApiError {
    fn from(e: hod_store::Error) -> Self {
        match e {
            // The caller's URL, such as a trigger's or a `?repo=` filter's.
            hod_store::Error::NotRepoUrl(_) => ApiError::bad_request(e.to_string()),
            e => ApiError::internal(e),
        }
    }
}

// ---- Extractors ---------------------------------------------------------

/// A new random token of `kind` (tokens.rs).
pub(crate) fn new_secret(kind: crate::tokens::Kind) -> Result<String, ApiError> {
    crate::tokens::new(kind).map_err(|e| ApiError::internal(format!("random: {e}")))
}

/// 404 as problem details, for paths nothing serves.
pub(crate) fn not_found_problem() -> Response {
    ApiError::not_found("nothing here").into_response()
}

/// A change asked for by another site's page, refused.
pub(crate) fn cross_site() -> ApiError {
    ApiError::new(
        StatusCode::FORBIDDEN,
        "cross-site request refused: changes signed in by the session cookie must come from Hod's own pages",
    )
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

/// The server's version, where its source is, and its default org.
///
/// Anyone may read it, signed in or not: the web UI's footer links to the
/// source for everyone who uses the server (AGPL-3.0, section 13).
#[utoipa::path(
    get,
    path = "/server",
    tag = "server",
    security(()),
    responses(
        (status = OK, body = ServerInfo),
        (status = FORBIDDEN, body = Problem, content_type = "application/problem+json", description = "Wrong token"),
    )
)]
async fn server_info(
    State(app): State<Arc<App>>,
    caller: Caller,
) -> Result<Json<ServerInfo>, ApiError> {
    caller.server(&app, hod_auth::Action::ServerInfo).await?;
    Ok(Json(ServerInfo {
        version: VERSION.to_string(),
        source: crate::source_url(),
        org: app.org_name.clone(),
    }))
}

/// Run `number` of the project the caller was allowed into, with its jobs.
async fn find_run(
    app: &App,
    access: &crate::auth::ProjectAccess,
    number: i64,
) -> Result<(hod_store::Run, Vec<hod_store::Job>), ApiError> {
    let project = &access.project().name;
    app.store
        .get_run_by_number(access.org(), project, number)
        .await?
        .ok_or_else(|| ApiError::not_found(format!("no run {project}#{number}")))
}

/// Job `name` of run `number`, with the run.
async fn find_job(
    app: &App,
    access: &crate::auth::ProjectAccess,
    number: i64,
    name: &str,
) -> Result<(hod_store::Run, hod_store::Job), ApiError> {
    let (run, jobs) = find_run(app, access, number).await?;
    let project = &access.project().name;
    let job = jobs.into_iter().find(|j| j.name == name).ok_or_else(|| {
        ApiError::not_found(format!("run {project}#{number} has no job {name:?}"))
    })?;
    Ok((run, job))
}

/// A page's size: `limit`, else `default`, and at most `max`. A limit of 0
/// is refused.
fn page_limit(limit: Option<u32>, default: u32, max: u32) -> Result<u32, ApiError> {
    match limit {
        None => Ok(default),
        Some(0) => Err(ApiError::bad_request("limit must be at least 1")),
        Some(n) => Ok(n.min(max)),
    }
}

/// Where a page starts: the `next_cursor` of the page before, if any.
fn parse_cursor(cursor: Option<&str>) -> Result<Option<uuid::Uuid>, ApiError> {
    cursor
        .filter(|c| !c.is_empty())
        .map(|c| uuid::Uuid::parse_str(c).map_err(|_| ApiError::bad_request("invalid cursor")))
        .transpose()
}
