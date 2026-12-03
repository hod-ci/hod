//! Runner registration tokens and registered runners through the API.

use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use hod_api::{
    CreateRunnerToken, Problem, RunnerList, RunnerSummary, RunnerToken, RunnerTokenList,
};
use uuid::Uuid;

use super::{ApiError, ApiJson, ApiPath, Caller};
use crate::App;
use hod_auth::Action;

/// The longest a registration token may last: a year.
pub(super) const MAX_TOKEN_SECS: u64 = 366 * 24 * 3600;

/// Create a registration token for a runner pool.
///
/// `trust` says which runs its runners take: `protected` runners take only
/// the jobs of default-branch and tag runs, `unprotected` ones only the
/// others, such as pull requests'. Keep the two kinds on separate machines.
///
/// The response is the only place the secret (`token`, starting with
/// `hod_reg_`) appears; the server keeps only its hash. Runners register with
/// it (`HOD_RUNNER_TOKEN=<token> hod runner start`).
#[utoipa::path(
    post,
    path = "/orgs/{org}/runner-tokens",
    tag = "runners",
    params(("org" = String, Path, description = "Org name")),
    request_body = CreateRunnerToken,
    responses(
        (status = CREATED, body = RunnerToken, description = "The new token, with its secret"),
        (status = BAD_REQUEST, body = Problem, content_type = "application/problem+json", description = "Invalid pool name or expiry"),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org"),
    )
)]
pub(super) async fn create_runner_token(
    State(app): State<Arc<App>>,
    caller: Caller,
    ApiPath(org): ApiPath<String>,
    ApiJson(req): ApiJson<CreateRunnerToken>,
) -> Result<(StatusCode, Json<RunnerToken>), ApiError> {
    let org_id = caller.org(&app, &org, Action::Runners).await?.org();
    if !hod_api::is_valid_name(&req.pool) {
        return Err(ApiError::bad_request(format!(
            "{:?} is not a pool name: letters, digits, '.', '_' and '-'",
            req.pool
        )));
    }
    let expires_in = match req.expires_in {
        None => None,
        Some(0) => {
            return Err(ApiError::bad_request(
                "expires_in must be at least 1 second",
            ));
        }
        Some(s) if s > MAX_TOKEN_SECS => {
            return Err(ApiError::bad_request("expires_in may be a year at most"));
        }
        Some(s) => Some(std::time::Duration::from_secs(s)),
    };
    let secret = crate::tokens::new(crate::tokens::Kind::Registration)
        .map_err(|e| ApiError::internal(format!("random: {e}")))?;
    let t = app
        .store
        .create_registration_token(
            org_id,
            &req.pool,
            req.trust,
            &crate::tokens::hash(&secret),
            req.one_time,
            expires_in,
        )
        .await?;
    tracing::info!(token = %t.id, pool = %t.pool, trust = %t.trust, one_time = t.one_time, "registration token created");
    let details = serde_json::json!({"pool": t.pool, "trust": t.trust, "one_time": t.one_time});
    caller
        .audit(
            &app,
            org_id,
            Action::Runners,
            format!("runner-tokens/{}", t.id),
            details,
        )
        .await?;
    let mut t = runner_token_to_api(t);
    t.token = Some(secret);
    Ok((StatusCode::CREATED, Json(t)))
}

/// List an org's registration tokens, newest first, without their secrets.
#[utoipa::path(
    get,
    path = "/orgs/{org}/runner-tokens",
    tag = "runners",
    params(("org" = String, Path, description = "Org name")),
    responses(
        (status = OK, body = RunnerTokenList),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org"),
    )
)]
pub(super) async fn list_runner_tokens(
    State(app): State<Arc<App>>,
    caller: Caller,
    ApiPath(org): ApiPath<String>,
) -> Result<Json<RunnerTokenList>, ApiError> {
    let org_id = caller.org(&app, &org, Action::Runners).await?.org();
    let tokens = app
        .store
        .list_registration_tokens(org_id)
        .await?
        .into_iter()
        .map(runner_token_to_api)
        .collect();
    Ok(Json(RunnerTokenList { tokens }))
}

/// Delete a registration token. Runners that registered with it keep
/// running; no new runner can register with it.
#[utoipa::path(
    delete,
    path = "/orgs/{org}/runner-tokens/{id}",
    tag = "runners",
    params(
        ("org" = String, Path, description = "Org name"),
        ("id" = String, Path, description = "Token ID"),
    ),
    responses(
        (status = NO_CONTENT, description = "Deleted"),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org or token, or it is the server's configured token"),
    )
)]
pub(super) async fn delete_runner_token(
    State(app): State<Arc<App>>,
    caller: Caller,
    ApiPath((org, id)): ApiPath<(String, String)>,
) -> Result<StatusCode, ApiError> {
    let org_id = caller.org(&app, &org, Action::Runners).await?.org();
    let missing = || {
        ApiError::not_found(format!(
            "no registration token {id:?} created through the API"
        ))
    };
    let uuid = Uuid::parse_str(&id).map_err(|_| missing())?;
    if !app.store.delete_registration_token(org_id, uuid).await? {
        return Err(missing());
    }
    tracing::info!(token = %uuid, "registration token deleted");
    let details = serde_json::json!({"change": "delete"});
    caller
        .audit(
            &app,
            org_id,
            Action::Runners,
            format!("runner-tokens/{uuid}"),
            details,
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// List the org's runners: those not gone, then those gone in the last day.
#[utoipa::path(
    get,
    path = "/orgs/{org}/runners",
    tag = "runners",
    params(("org" = String, Path, description = "Org name")),
    responses(
        (status = OK, body = RunnerList),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org"),
    )
)]
pub(super) async fn list_runners(
    State(app): State<Arc<App>>,
    caller: Caller,
    ApiPath(org): ApiPath<String>,
) -> Result<Json<RunnerList>, ApiError> {
    let org_id = caller.org(&app, &org, Action::OrgRead).await?.org();
    let runners = app
        .store
        .list_runners(org_id)
        .await?
        .into_iter()
        .map(|r| RunnerSummary {
            id: r.id.to_string(),
            name: r.info.name,
            pool: r.pool,
            trust: r.trust,
            status: r.status,
            labels: r.info.labels,
            capabilities: r.info.capabilities,
            version: r.info.version,
            slots: r.info.slots,
            ephemeral: r.ephemeral,
            created_at: r.created_at,
            last_seen_at: r.last_seen_at,
            busy: r.busy,
        })
        .collect();
    Ok(Json(RunnerList { runners }))
}

/// Deregister a runner.
///
/// Its access tokens stop working at once and its key is refused, so it
/// can't get new ones; it has to register again with a registration token.
/// Jobs it was running are requeued when their leases expire.
#[utoipa::path(
    delete,
    path = "/orgs/{org}/runners/{id}",
    tag = "runners",
    params(
        ("org" = String, Path, description = "Org name"),
        ("id" = String, Path, description = "Runner ID"),
    ),
    responses(
        (status = NO_CONTENT, description = "Deregistered"),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org, or no registered runner with that ID"),
    )
)]
pub(super) async fn delete_runner(
    State(app): State<Arc<App>>,
    caller: Caller,
    ApiPath((org, id)): ApiPath<(String, String)>,
) -> Result<StatusCode, ApiError> {
    let org_id = caller.org(&app, &org, Action::Runners).await?.org();
    let missing = || ApiError::not_found(format!("no registered runner {id:?}"));
    let uuid = Uuid::parse_str(&id).map_err(|_| missing())?;
    if !app.store.deregister_runner(org_id, uuid).await? {
        return Err(missing());
    }
    tracing::info!(runner = %uuid, "runner deregistered");
    let details = serde_json::json!({"change": "deregister"});
    caller
        .audit(
            &app,
            org_id,
            Action::Runners,
            format!("runners/{uuid}"),
            details,
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) fn runner_token_to_api(t: hod_store::RegistrationToken) -> RunnerToken {
    RunnerToken {
        id: t.id.to_string(),
        pool: t.pool,
        trust: t.trust,
        one_time: t.one_time,
        configured: t.configured,
        expires_at: t.expires_at,
        used_at: t.used_at,
        created_at: t.created_at,
        token: None,
    }
}
