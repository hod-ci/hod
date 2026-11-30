//! `/orgs/{org}/components`: published components under the org's policy
//! (docs/design/components.md, section 8), for `kiln component update`
//! and `kiln local run` on a machine logged in to the server.

use std::sync::Arc;

use axum::Json;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use kiln_api::{Problem, ResolveComponents, ResolvedComponents};

use super::{ApiError, ApiJson, ApiPath, Caller};
use crate::App;

/// Resolve published components under the org's policy: the version each
/// reference takes, or why it can't be locked.
#[utoipa::path(
    post,
    path = "/orgs/{org}/components/resolve",
    tag = "components",
    params(("org" = String, Path, description = "Org name")),
    request_body = ResolveComponents,
    responses(
        (status = OK, body = ResolvedComponents),
        (status = BAD_REQUEST, body = Problem, content_type = "application/problem+json", description = "Too many references"),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org"),
    )
)]
pub(super) async fn resolve_components(
    State(app): State<Arc<App>>,
    caller: Caller,
    ApiPath(org): ApiPath<String>,
    ApiJson(req): ApiJson<ResolveComponents>,
) -> Result<Json<ResolvedComponents>, ApiError> {
    let org = caller
        .org(&app, &org, kiln_auth::Action::OrgRead)
        .await?
        .org();
    if req.refs.len() > 64 {
        return Err(ApiError::bad_request(
            "resolve at most 64 components at once",
        ));
    }
    let out = crate::components::resolve(&app, org, &req)
        .await
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.0))?;
    Ok(Json(out))
}

/// A component's files, a gzipped tar, from the server's cache: for
/// `kiln local run` on a machine that can't reach the registry.
#[utoipa::path(
    get,
    path = "/orgs/{org}/components/{digest}/files",
    tag = "components",
    params(
        ("org" = String, Path, description = "Org name"),
        ("digest" = String, Path, description = "The manifest digest, sha256:<hex>"),
    ),
    responses(
        (status = OK, content_type = "application/gzip", description = "The files layer"),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "Not in the org's cache: lock it with kiln component update"),
    )
)]
pub(super) async fn get_component_files(
    State(app): State<Arc<App>>,
    caller: Caller,
    ApiPath((org, digest)): ApiPath<(String, String)>,
) -> Result<Response, ApiError> {
    let org = caller
        .org(&app, &org, kiln_auth::Action::OrgRead)
        .await?
        .org();
    if !kiln_pipeline::lock::valid_digest(&digest) {
        return Err(ApiError::bad_request(format!(
            "{digest:?} isn't sha256:<hex>"
        )));
    }
    let missing = || ApiError::not_found(format!("component {digest} isn't in the org's cache"));
    app.store
        .component_artifact(org, &digest)
        .await?
        .ok_or_else(missing)?;
    let key = crate::blobs::Blobs::key(
        org,
        &format!("components/{}", kiln_pipeline::Published::dir(&digest)),
    )
    .map_err(ApiError::internal)?;
    let bytes = app
        .blobs
        .read(&key)
        .await
        .map_err(ApiError::internal)?
        .ok_or_else(missing)?;
    let mut resp = Body::from(bytes).into_response();
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/gzip"),
    );
    Ok(resp)
}
