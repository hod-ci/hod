//! Invite links (design/auth.md, phase A4): an org owner makes one with a
//! role, and whoever opens `/invite#kiln_inv_…` signed in joins the org with
//! that role. Owners get no directory of the server's users: on a shared
//! server it would list everyone's accounts.

use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use kiln_api::{
    AcceptInvite, AcceptedInvite, CreateInvite, CreatedInvite, Invite, InviteList, InviteState,
    Problem,
};
use kiln_auth::Action;
use kiln_store::NewInvite;
use serde_json::json;
use time::OffsetDateTime;
use uuid::Uuid;

use super::members::org_role_to_api;
use super::{ApiError, ApiJson, ApiPath, Caller};
use crate::App;
use crate::tokens::{self, Kind};

/// How long an invite works when its maker doesn't say.
const DEFAULT_DAYS: u32 = 7;
/// The longest an invite may work.
const MAX_DAYS: u32 = 30;
/// The most people one invite may let in.
const MAX_USES: u32 = 1000;

fn invite_to_api(i: kiln_store::Invite, now: OffsetDateTime) -> Invite {
    let state = if i.revoked_at.is_some() {
        InviteState::Revoked
    } else if i.uses >= i.max_uses {
        InviteState::UsedUp
    } else if i.expires_at <= now {
        InviteState::Expired
    } else {
        InviteState::Live
    };
    Invite {
        id: i.id.to_string(),
        role: org_role_to_api(i.role),
        max_uses: i.max_uses,
        uses: i.uses,
        state,
        expires_at: i.expires_at,
        created_by: i
            .created_by
            .map_or_else(|| "admin".to_string(), |u| u.to_string()),
        created_by_name: i.created_by_name,
        created_at: i.created_at,
    }
}

/// List an org's invite links, newest first, used and revoked ones
/// included. Never their secrets.
#[utoipa::path(
    get,
    path = "/orgs/{org}/invites",
    tag = "members",
    params(("org" = String, Path, description = "Org name")),
    responses(
        (status = OK, body = InviteList),
        (status = FORBIDDEN, body = Problem, content_type = "application/problem+json", description = "Not an owner of the org"),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org"),
    )
)]
pub(super) async fn list_invites(
    State(app): State<Arc<App>>,
    caller: Caller,
    ApiPath(org): ApiPath<String>,
) -> Result<Json<InviteList>, ApiError> {
    let org_id = caller.org(&app, &org, Action::OrgMembers).await?.org();
    let now = app.store.clock().now();
    let invites = app
        .store
        .list_invites(org_id)
        .await?
        .into_iter()
        .map(|i| invite_to_api(i, now))
        .collect();
    Ok(Json(InviteList { invites }))
}

/// Make an invite link.
///
/// The answer holds the link, with its secret after `#`, this once. Send
/// it to the people to invite: whoever opens it and signs in joins the org
/// with its role, as many times as it allows, until it expires.
#[utoipa::path(
    post,
    path = "/orgs/{org}/invites",
    tag = "members",
    params(("org" = String, Path, description = "Org name")),
    request_body = CreateInvite,
    responses(
        (status = CREATED, body = CreatedInvite),
        (status = BAD_REQUEST, body = Problem, content_type = "application/problem+json", description = "Uses or days out of range"),
        (status = FORBIDDEN, body = Problem, content_type = "application/problem+json", description = "Not an owner of the org"),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org"),
    )
)]
pub(super) async fn create_invite(
    State(app): State<Arc<App>>,
    caller: Caller,
    ApiPath(org): ApiPath<String>,
    ApiJson(req): ApiJson<CreateInvite>,
) -> Result<(StatusCode, Json<CreatedInvite>), ApiError> {
    let org_id = caller.org(&app, &org, Action::OrgMembers).await?.org();
    let max_uses = req.max_uses.unwrap_or(1);
    if !(1..=MAX_USES).contains(&max_uses) {
        return Err(ApiError::bad_request(format!(
            "max_uses: an invite lets in 1 to {MAX_USES} people"
        )));
    }
    let days = req.days.unwrap_or(DEFAULT_DAYS);
    if !(1..=MAX_DAYS).contains(&days) {
        return Err(ApiError::bad_request(format!(
            "days: an invite works for 1 to {MAX_DAYS} days"
        )));
    }
    let role = super::members::org_role(req.role);
    let secret =
        tokens::new(Kind::Invite).map_err(|e| ApiError::internal(format!("random: {e}")))?;
    let invite = app
        .store
        .create_invite(
            org_id,
            &tokens::hash(&secret),
            &NewInvite {
                role,
                max_uses,
                days,
                created_by: caller.user(),
            },
        )
        .await?;
    tracing::info!(invite = %invite.id, %role, max_uses, days, "invite created");
    caller
        .audit(
            &app,
            org_id,
            Action::OrgMembers,
            format!("invites/{}", invite.id),
            json!({ "role": role.as_str(), "max_uses": max_uses, "days": days }),
        )
        .await?;
    let url = format!("{}/invite#{secret}", app.public_url.trim_end_matches('/'));
    let now = app.store.clock().now();
    Ok((
        StatusCode::CREATED,
        Json(CreatedInvite {
            info: invite_to_api(invite, now),
            url,
        }),
    ))
}

/// Revoke an invite link: nobody else joins with it. Those who joined stay.
#[utoipa::path(
    delete,
    path = "/orgs/{org}/invites/{id}",
    tag = "members",
    params(
        ("org" = String, Path, description = "Org name"),
        ("id" = String, Path, description = "Invite ID"),
    ),
    responses(
        (status = NO_CONTENT, description = "Revoked"),
        (status = FORBIDDEN, body = Problem, content_type = "application/problem+json", description = "Not an owner of the org"),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org, or no live invite with that ID"),
    )
)]
pub(super) async fn revoke_invite(
    State(app): State<Arc<App>>,
    caller: Caller,
    ApiPath((org, id)): ApiPath<(String, String)>,
) -> Result<StatusCode, ApiError> {
    let org_id = caller.org(&app, &org, Action::OrgMembers).await?.org();
    let missing = || ApiError::not_found(format!("no unrevoked invite {id:?}"));
    let uuid = Uuid::parse_str(&id).map_err(|_| missing())?;
    if !app.store.revoke_invite(org_id, uuid).await? {
        return Err(missing());
    }
    tracing::info!(invite = %uuid, "invite revoked");
    caller
        .audit(
            &app,
            org_id,
            Action::OrgMembers,
            format!("invites/{uuid}"),
            json!({ "revoked": true }),
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Join an org through an invite link.
///
/// Only from a signed-in browser session: a personal token or the admin
/// token can't. A member keeps any higher role they had. An invite that
/// doesn't exist, is used up, has expired or was revoked gets one answer,
/// 404 with the code `invite_invalid`.
#[utoipa::path(
    post,
    path = "/invites/accept",
    tag = "members",
    request_body = AcceptInvite,
    responses(
        (status = OK, body = AcceptedInvite),
        (status = FORBIDDEN, body = Problem, content_type = "application/problem+json", description = "Not a user's browser session"),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No live invite with that secret (`invite_invalid`)"),
    )
)]
pub(super) async fn accept_invite(
    State(app): State<Arc<App>>,
    caller: Caller,
    ApiJson(req): ApiJson<AcceptInvite>,
) -> Result<Json<AcceptedInvite>, ApiError> {
    caller.server(&app, Action::InviteAccept).await?;
    let Some(user) = caller.user() else {
        return Err(ApiError::internal(
            "InviteAccept allowed a caller who isn't a user",
        ));
    };
    let invalid = || {
        ApiError::not_found(
            "this invite link doesn't work: it may be used up, expired or revoked. Ask for a new one",
        )
        .with_code("invite_invalid")
    };
    let token = req.token.trim();
    if !tokens::valid(Kind::Invite, token) {
        return Err(invalid());
    }
    let accepted = app
        .store
        .accept_invite(&tokens::hash(token), user)
        .await?
        .ok_or_else(invalid)?;
    tracing::info!(invite = %accepted.invite, org = %accepted.org_name, role = %accepted.role, "invite accepted");
    caller
        .audit(
            &app,
            accepted.org,
            Action::InviteAccept,
            format!("invites/{}", accepted.invite),
            // The invite's role; `kept` when the user already had a higher one.
            if accepted.role == accepted.invite_role {
                json!({ "role": accepted.invite_role.as_str() })
            } else {
                json!({ "role": accepted.invite_role.as_str(), "kept": accepted.role.as_str() })
            },
        )
        .await?;
    Ok(Json(AcceptedInvite {
        org: accepted.org_name,
        role: org_role_to_api(accepted.role),
    }))
}
