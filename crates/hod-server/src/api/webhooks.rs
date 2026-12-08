//! Forge webhooks (signed, not authenticated with the admin token) and
//! their stored deliveries.

use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use hod_api::{Delivery, DeliveryList, DeliveryStatus, Problem};
use hod_forge::{Hook, WebhookError};
use hod_store::NewDelivery;
use serde::Deserialize;
use utoipa::IntoParams;

use super::{ApiError, ApiPath, ApiQuery, Caller, DEFAULT_LIMIT, MAX_LIMIT};
use crate::App;

/// Receive a Forgejo (or Gitea) webhook.
///
/// Configure it on the repository (or org) in Forgejo: this URL, content type
/// `application/json`, the server's `HOD_FORGEJO_WEBHOOK_SECRET` as the
/// secret, and the push and pull request events. The body is signed with
/// HMAC-SHA256 (`X-Forgejo-Signature`) instead of an admin token. Hod
/// stores the delivery and answers at once; pushes and pull requests are
/// processed in the background (`GET …/webhooks/deliveries` shows what
/// happened). A delivery ID already stored returns that delivery and starts
/// nothing. Forgejo's "Redeliver" sends a new ID, so it starts a new run.
#[utoipa::path(
    post,
    path = "/orgs/{org}/webhooks/forgejo",
    tag = "webhooks",
    security(()),
    params(
        ("org" = String, Path, description = "Org name"),
        ("X-Forgejo-Signature" = String, Header, description = "Hex HMAC-SHA256 of the body, keyed by the webhook secret"),
        ("X-Forgejo-Event" = String, Header, description = "The event: push, pull_request, …"),
        ("X-Forgejo-Delivery" = String, Header, description = "The delivery's ID"),
    ),
    request_body(content = String, description = "The forge's JSON payload", content_type = "application/json"),
    responses(
        (status = ACCEPTED, body = Delivery, description = "Stored: pending, or ignored with the reason"),
        (status = OK, body = Delivery, description = "A delivery already received"),
        (status = BAD_REQUEST, body = Problem, content_type = "application/problem+json",
         description = "Not a webhook Forgejo sends, or a repository on another forge"),
        (status = UNAUTHORIZED, body = Problem, content_type = "application/problem+json",
         description = "Missing or wrong signature"),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json",
         description = "No such org, or no Forgejo configured"),
    )
)]
pub(super) async fn forgejo_webhook(
    State(app): State<Arc<App>>,
    ApiPath(org): ApiPath<String>,
    headers: axum::http::HeaderMap,
    body: axum::body::Bytes,
) -> Result<Response, ApiError> {
    receive_webhook(
        &app,
        &org,
        "forgejo",
        "no Forgejo is configured: set HOD_FORGEJO_URL, HOD_FORGEJO_TOKEN and HOD_FORGEJO_WEBHOOK_SECRET",
        &headers,
        &body,
    )
    .await
}

/// Receive a GitLab webhook (design/forges.md, section 9).
///
/// Configure it on the project (or group) in GitLab: this URL, the push,
/// tag push and merge request events, and the server's
/// `HOD_GITLAB_SIGNING_TOKEN` as its signing token (GitLab 19.0 and
/// later: `webhook-signature`, checked with `webhook-id` and a
/// `webhook-timestamp` at most 5 minutes off) or `HOD_GITLAB_WEBHOOK_SECRET`
/// as its secret token (`X-Gitlab-Token`), or both. Answered at once; pushes
/// and merge requests are processed in the background. GitLab's "Resend
/// Request" keeps the delivery's ID (`webhook-id`), so it starts nothing
/// new.
#[utoipa::path(
    post,
    path = "/orgs/{org}/webhooks/gitlab",
    tag = "webhooks",
    security(()),
    params(
        ("org" = String, Path, description = "Org name"),
        ("webhook-signature" = Option<String>, Header, description = "Standard Webhooks signature: `v1,` and the base64 HMAC-SHA256 of `{webhook-id}.{webhook-timestamp}.{body}`"),
        ("webhook-id" = String, Header, description = "The delivery's ID; a retry or resend repeats it (or `Idempotency-Key`)"),
        ("webhook-timestamp" = Option<String>, Header, description = "When GitLab sent it, in Unix seconds"),
        ("X-Gitlab-Token" = Option<String>, Header, description = "The webhook's secret token"),
        ("X-Gitlab-Event" = String, Header, description = "The event: Push Hook, Tag Push Hook, Merge Request Hook, …"),
    ),
    request_body(content = String, description = "GitLab's JSON payload", content_type = "application/json"),
    responses(
        (status = ACCEPTED, body = Delivery, description = "Stored: pending, or ignored with the reason"),
        (status = OK, body = Delivery, description = "A delivery already received"),
        (status = BAD_REQUEST, body = Problem, content_type = "application/problem+json",
         description = "Not a webhook GitLab sends, or a project on another forge"),
        (status = UNAUTHORIZED, body = Problem, content_type = "application/problem+json",
         description = "Missing or wrong signature or secret token, or a stale timestamp"),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json",
         description = "No such org, or no GitLab configured"),
    )
)]
pub(super) async fn gitlab_webhook(
    State(app): State<Arc<App>>,
    ApiPath(org): ApiPath<String>,
    headers: axum::http::HeaderMap,
    body: axum::body::Bytes,
) -> Result<Response, ApiError> {
    receive_webhook(
        &app,
        &org,
        "gitlab",
        "no GitLab is configured: set HOD_GITLAB_URL, HOD_GITLAB_TOKEN and HOD_GITLAB_SIGNING_TOKEN or HOD_GITLAB_WEBHOOK_SECRET",
        &headers,
        &body,
    )
    .await
}

/// Receive a GitHub App's webhook (design/forges.md, section 8).
///
/// Signed with the App's webhook secret. Answered at once: pushes and pull
/// requests are stored and become runs in the background; "Re-run" on a
/// check run or suite reruns jobs. A repeat of a delivery that failed (GitHub's
/// "Redeliver" keeps the ID) is processed again. The check run and suite
/// events that Hod's own check runs cause are answered without being
/// stored.
#[utoipa::path(
    post,
    path = "/orgs/{org}/webhooks/github",
    tag = "webhooks",
    security(()),
    params(
        ("org" = String, Path, description = "Org name"),
        ("X-Hub-Signature-256" = String, Header, description = "`sha256=` and the hex HMAC-SHA256 of the body, keyed by the App's webhook secret"),
        ("X-GitHub-Event" = String, Header, description = "The event: push, pull_request, check_run, check_suite, …"),
        ("X-GitHub-Delivery" = String, Header, description = "The delivery's ID; a redelivery repeats it"),
    ),
    request_body(content = String, description = "GitHub's JSON payload", content_type = "application/json"),
    responses(
        (status = ACCEPTED, body = Delivery, description = "Stored: pending, or ignored with the reason; or a failed delivery, to process again"),
        (status = OK, body = Delivery, description = "A delivery already received"),
        (status = NO_CONTENT, description = "Nothing to do, and not stored: a check run or suite event that Hod's own check runs caused"),
        (status = BAD_REQUEST, body = Problem, content_type = "application/problem+json",
         description = "Not a webhook GitHub sends, or a repository elsewhere"),
        (status = UNAUTHORIZED, body = Problem, content_type = "application/problem+json",
         description = "Missing or wrong signature"),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json",
         description = "No such org, or no GitHub App configured"),
    )
)]
pub(super) async fn github_webhook(
    State(app): State<Arc<App>>,
    ApiPath(org): ApiPath<String>,
    headers: axum::http::HeaderMap,
    body: axum::body::Bytes,
) -> Result<Response, ApiError> {
    receive_webhook(
        &app,
        &org,
        "github",
        "no GitHub App is configured: set HOD_GITHUB_APP_ID, HOD_GITHUB_PRIVATE_KEY_FILE and HOD_GITHUB_WEBHOOK_SECRET (hod github setup prints them)",
        &headers,
        &body,
    )
    .await
}

/// Verifies, parses and stores a webhook from the forge of kind `kind`.
pub(super) async fn receive_webhook(
    app: &App,
    org: &str,
    kind: &str,
    not_configured: &str,
    headers: &axum::http::HeaderMap,
    body: &[u8],
) -> Result<Response, ApiError> {
    let Some(forge) = app.forges.by_kind(kind) else {
        return Err(ApiError::not_found(not_configured));
    };
    let reject = |e: WebhookError| match e {
        WebhookError::Signature(m) => {
            tracing::warn!(reason = %m, "webhook refused");
            ApiError::new(StatusCode::UNAUTHORIZED, m)
        }
        WebhookError::Invalid(m) => ApiError::bad_request(m),
    };
    // The signature first: callers that can't sign learn nothing, not even
    // which orgs exist.
    forge.verify(headers, body).map_err(reject)?;
    let org_id = crate::auth::org_of_signed_request(app, org).await?;
    let delivery_id = forge.delivery_id(headers).map_err(reject)?;
    let event = forge.event_name(headers).map_err(reject)?;
    let mut new = NewDelivery {
        forge: forge.kind().into(),
        delivery_id,
        event: event.clone(),
        git_ref: String::new(),
        sha: String::new(),
        body: body.to_vec(),
        status: DeliveryStatus::Pending,
        reason: String::new(),
    };
    match forge.parse(&event, body).map_err(reject)? {
        Hook::Discard(why) => {
            tracing::debug!(delivery = %new.delivery_id, %event, reason = %why, "webhook discarded");
            return Ok(StatusCode::NO_CONTENT.into_response());
        }
        Hook::Ignore(why) => {
            new.status = DeliveryStatus::Ignored;
            new.reason = why;
        }
        // Checked against the run when it is processed.
        Hook::Rerun(_) => {}
        // Looked up on the forge when it is processed.
        Hook::Repositories(_) => {}
        Hook::Run(r) => {
            if forge.repo_for_url(&r.repo.clone_url).is_none() {
                return Err(ApiError::bad_request(format!(
                    "repository {} is not on this server's {kind} forge",
                    r.repo.clone_url
                )));
            }
            new.git_ref = r.event.r#ref.clone();
            new.sha = r.event.sha.clone();
        }
    }
    let (stored, inserted) = app.store.insert_delivery(org_id, new).await?;
    tracing::info!(
        delivery = %stored.id, event = %stored.event, status = %stored.status,
        reason = %stored.reason, new = inserted, "webhook received"
    );
    let code = if inserted {
        StatusCode::ACCEPTED
    } else {
        StatusCode::OK
    };
    Ok((code, Json(delivery_to_api(stored))).into_response())
}

/// How many deliveries to list.
#[derive(Debug, Deserialize, IntoParams)]
#[serde(deny_unknown_fields)]
#[into_params(parameter_in = Query)]
pub(super) struct DeliveriesQuery {
    /// Most deliveries to return: 50 by default, at most 500.
    limit: Option<u32>,
}

/// List webhook deliveries, newest first: what each forge event did, and
/// why an event started no run.
#[utoipa::path(
    get,
    path = "/orgs/{org}/webhooks/deliveries",
    tag = "webhooks",
    params(("org" = String, Path, description = "Org name"), DeliveriesQuery),
    responses(
        (status = OK, body = DeliveryList),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org"),
    )
)]
pub(super) async fn list_deliveries(
    State(app): State<Arc<App>>,
    caller: Caller,
    ApiPath(org): ApiPath<String>,
    ApiQuery(q): ApiQuery<DeliveriesQuery>,
) -> Result<Json<DeliveryList>, ApiError> {
    let org_id = caller
        .org(&app, &org, hod_auth::Action::Deliveries)
        .await?
        .org();
    let limit = q.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
    let deliveries = app
        .store
        .list_deliveries(org_id, i64::from(limit))
        .await?
        .into_iter()
        .map(delivery_to_api)
        .collect();
    Ok(Json(DeliveryList { deliveries }))
}

pub(super) fn delivery_to_api(d: hod_store::Delivery) -> Delivery {
    Delivery {
        id: d.id.to_string(),
        forge: d.forge,
        delivery_id: d.delivery_id,
        event: d.event,
        git_ref: d.git_ref,
        sha: d.sha,
        status: d.status,
        reason: d.reason,
        run: d.run.map(|(p, n)| format!("{p}#{n}")),
        attempts: d.attempts,
        received_at: d.received_at,
        finished_at: d.finished_at,
    }
}
