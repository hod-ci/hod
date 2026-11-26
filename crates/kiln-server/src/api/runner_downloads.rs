//! `/runner-downloads`: the kiln-runner builds the server hands out
//! (runner_downloads.rs). Public, like Jenkins' `agent.jar` and Concourse's
//! `fly`: `kiln runner start` reaches them before the runner has any token,
//! and after a server upgrade, when the runner has its key but no
//! registration token.

use std::sync::Arc;

use axum::Json;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderValue, header};
use axum::response::{IntoResponse, Response};
use kiln_api::{RunnerDownload, RunnerDownloads};

use super::{ApiError, ApiPath};
use crate::{App, VERSION};

/// The kiln-runner builds this server hands out: its version, and each
/// build's target, SHA-256 and size. Needs no token.
#[utoipa::path(
    get,
    path = "/runner-downloads",
    tag = "runners",
    security(()),
    responses(
        (status = OK, body = RunnerDownloads),
    )
)]
pub(crate) async fn list_runner_downloads(State(app): State<Arc<App>>) -> Json<RunnerDownloads> {
    Json(RunnerDownloads {
        version: VERSION.to_string(),
        downloads: app
            .runner_downloads
            .builds()
            .iter()
            .map(|b| RunnerDownload {
                target: b.target.clone(),
                sha256: b.sha256.clone(),
                size: b.size,
            })
            .collect(),
    })
}

/// One kiln-runner build, for a target from the list. Needs no token.
#[utoipa::path(
    get,
    path = "/runner-downloads/{target}",
    tag = "runners",
    security(()),
    params(("target" = String, Path, description = "Rust target triple, such as `x86_64-unknown-linux-musl`")),
    responses(
        (status = OK, content_type = "application/octet-stream", description = "The kiln-runner binary"),
        (status = NOT_FOUND, body = kiln_api::Problem, content_type = "application/problem+json", description = "No build for this target"),
    )
)]
pub(crate) async fn get_runner_download(
    State(app): State<Arc<App>>,
    ApiPath(target): ApiPath<String>,
) -> Result<Response, ApiError> {
    let Some(build) = app.runner_downloads.get(&target) else {
        return Err(ApiError::not_found(format!(
            "this server has no kiln-runner for {target}"
        )));
    };
    let file = tokio::fs::File::open(&build.path).await.map_err(|e| {
        tracing::error!(path = %build.path.display(), "opening a runner build: {e}");
        ApiError::not_found(format!("this server has no kiln-runner for {target}"))
    })?;
    let body = Body::from_stream(tokio_util::io::ReaderStream::new(file));
    let mut resp = body.into_response();
    let headers = resp.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from(build.size));
    headers.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_static("attachment; filename=\"kiln-runner\""),
    );
    Ok(resp)
}
