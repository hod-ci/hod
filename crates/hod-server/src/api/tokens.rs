//! Personal `hod_pat_` tokens (design/auth.md, section 6): minting one in a
//! browser session, listing and revoking them, and `hod login`'s loopback
//! flow, in which the browser approves a token and the CLI trades a
//! one-time code and its PKCE verifier for it.

use std::net::IpAddr;
use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use axum::{Extension, Json};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hod_api::{
    CliCodeRedirect, CreateCliCode, CreateToken, CreatedToken, ExchangeCliCode, PersonalToken,
    PersonalTokenList, Problem, TokenRole,
};
use hod_auth::{Action, Principal, UserId};
use hod_store::tokens::{CliCode, NewToken, TokenAuth};
use hod_store::{AuditActor, NewAuditEvent, OrgId};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::{ApiError, ApiJson, ApiPath, ApiQuery, Caller};
use crate::App;
use crate::client_ip::ClientIp;
use crate::tokens::{self, Kind};

/// How long a token lasts when its maker doesn't say.
const DEFAULT_DAYS: u32 = 30;

/// The longest a token's name may be, in characters.
const MAX_NAME: usize = 100;

fn role(r: TokenRole) -> hod_auth::TokenRole {
    match r {
        TokenRole::Read => hod_auth::TokenRole::Read,
        TokenRole::Run => hod_auth::TokenRole::Run,
        TokenRole::Manage => hod_auth::TokenRole::Manage,
        TokenRole::Owner => hod_auth::TokenRole::Owner,
    }
}

fn role_to_api(r: hod_auth::TokenRole) -> TokenRole {
    match r {
        hod_auth::TokenRole::Read => TokenRole::Read,
        hod_auth::TokenRole::Run => TokenRole::Run,
        hod_auth::TokenRole::Manage => TokenRole::Manage,
        hod_auth::TokenRole::Owner => TokenRole::Owner,
    }
}

fn token_to_api(org: &str, t: hod_store::tokens::PersonalToken) -> PersonalToken {
    PersonalToken {
        id: t.id.to_string(),
        org: org.to_string(),
        name: t.name,
        role: role_to_api(t.role),
        user: t.user.to_string(),
        user_name: t.user_name,
        created_at: t.created_at,
        expires_at: t.expires_at,
        last_used_at: t.last_used_at,
    }
}

/// What a token asked for, checked: its name, its cap (by default the most
/// the user's org role allows, and never more) and how many days it lasts
/// (by default 30, at most the org's maximum).
struct Asked {
    name: String,
    role: hod_auth::TokenRole,
    days: u32,
}

async fn check_asked(
    app: &App,
    org: OrgId,
    user: UserId,
    name: &str,
    asked_role: Option<TokenRole>,
    days: Option<u32>,
) -> Result<Asked, ApiError> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > MAX_NAME {
        return Err(ApiError::bad_request(format!(
            "name: give the token a name of 1 to {MAX_NAME} characters"
        )));
    }
    let grants = app.store.grants(org, None, Some(user)).await?;
    let Some(have) = hod_auth::org_role(Principal::User(user), &grants) else {
        return Err(ApiError::bad_request(
            "only members of the org get personal tokens there",
        ));
    };
    let highest = hod_auth::TokenRole::highest_for(have);
    let role = asked_role.map_or(highest, role);
    if role > highest {
        return Err(ApiError::bad_request(format!(
            "role: you're {have} in the org, so a token may be {highest} at most"
        )));
    }
    let max = app.store.token_max_days(org).await?;
    let days = days.unwrap_or(DEFAULT_DAYS.min(max));
    if days == 0 || days > max {
        return Err(ApiError::bad_request(format!(
            "days: tokens in this org last 1 to {max} days"
        )));
    }
    Ok(Asked {
        name: name.to_string(),
        role,
        days,
    })
}

/// The user acting, or a 403 for the admin token, which has no tokens of
/// its own.
fn user_of(caller: &Caller) -> Result<UserId, ApiError> {
    caller.user().ok_or_else(|| {
        ApiError::new(
            StatusCode::FORBIDDEN,
            "the admin token has no personal tokens: sign in as a user",
        )
    })
}

/// Mints and keeps a token, and records it in the org's audit log as done
/// by its user, from `ip`.
async fn mint(
    app: &App,
    org: OrgId,
    org_name: &str,
    user: UserId,
    asked: &Asked,
    how: &str,
    ip: Option<IpAddr>,
) -> Result<CreatedToken, ApiError> {
    let secret =
        tokens::new(Kind::Personal).map_err(|e| ApiError::internal(format!("random: {e}")))?;
    let t: TokenAuth = app
        .store
        .create_token(
            &tokens::hash(&secret),
            &NewToken {
                org,
                user,
                name: &asked.name,
                role: asked.role,
                days: asked.days,
            },
        )
        .await
        .map_err(|e| match e {
            hod_store::Error::NotMember => {
                ApiError::bad_request("only members of the org get personal tokens there")
            }
            e => e.into(),
        })?;
    app.store
        .record_audit(
            org,
            &NewAuditEvent {
                actor: AuditActor::User(user),
                action: Action::TokenCreate.as_str(),
                target: format!("tokens/{}", t.id),
                details: json!({
                    "name": asked.name,
                    "role": asked.role.as_str(),
                    "days": asked.days,
                    "via": how,
                }),
                ip,
            },
        )
        .await?;
    tracing::info!(token = %t.id, %user, role = %asked.role, days = asked.days, how, "personal token created");
    let info = app
        .store
        .token(org, t.id, None)
        .await?
        .ok_or_else(|| ApiError::internal("a token vanished as it was made"))?;
    Ok(CreatedToken {
        token: secret,
        info: token_to_api(org_name, info),
    })
}

/// Mint a personal token for yourself.
///
/// Needs a browser session signed in under 10 minutes ago: a token can't
/// mint another. The response is the only place the token appears.
#[utoipa::path(
    post,
    path = "/orgs/{org}/tokens",
    tag = "tokens",
    params(("org" = String, Path, description = "Org name")),
    request_body = CreateToken,
    responses(
        (status = CREATED, body = CreatedToken, description = "The new token, shown this once"),
        (status = BAD_REQUEST, body = Problem, content_type = "application/problem+json", description = "A role above your own, or more days than the org allows"),
        (status = UNAUTHORIZED, body = Problem, content_type = "application/problem+json", description = "Not signed in, or signed in too long ago (code `reauth`)"),
        (status = FORBIDDEN, body = Problem, content_type = "application/problem+json", description = "A token, or the admin token"),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org"),
    )
)]
pub(super) async fn create_token(
    State(app): State<Arc<App>>,
    caller: Caller,
    ApiPath(org): ApiPath<String>,
    ApiJson(req): ApiJson<CreateToken>,
) -> Result<(StatusCode, Json<CreatedToken>), ApiError> {
    let org_id = caller.org(&app, &org, Action::TokenCreate).await?.org();
    let user = user_of(&caller)?;
    let asked = check_asked(&app, org_id, user, &req.name, req.role, req.days).await?;
    let t = mint(&app, org_id, &org, user, &asked, "api", caller.ip()).await?;
    Ok((StatusCode::CREATED, Json(t)))
}

#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(super) struct ListQuery {
    /// Everyone's tokens in the org (owners only), not just yours.
    all: Option<bool>,
}

/// List personal tokens in an org, newest first: yours, or with
/// `all=true` everyone's (owners only). Never their secrets.
#[utoipa::path(
    get,
    path = "/orgs/{org}/tokens",
    tag = "tokens",
    params(("org" = String, Path, description = "Org name"), ListQuery),
    responses(
        (status = OK, body = PersonalTokenList),
        (status = FORBIDDEN, body = Problem, content_type = "application/problem+json", description = "`all` without the owner role"),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org"),
    )
)]
pub(super) async fn list_tokens(
    State(app): State<Arc<App>>,
    caller: Caller,
    ApiPath(org): ApiPath<String>,
    ApiQuery(q): ApiQuery<ListQuery>,
) -> Result<Json<PersonalTokenList>, ApiError> {
    let (org_id, user) = if q.all.unwrap_or(false) {
        (caller.org(&app, &org, Action::OrgTokens).await?.org(), None)
    } else {
        let org_id = caller.org(&app, &org, Action::OwnTokens).await?.org();
        (org_id, Some(user_of(&caller)?))
    };
    let tokens = app.store.list_tokens(org_id, user).await?;
    Ok(Json(PersonalTokenList {
        tokens: tokens.into_iter().map(|t| token_to_api(&org, t)).collect(),
    }))
}

/// Revoke a personal token: your own, or as an owner anyone's in the org.
/// It stops working at once, and the streams it opened end.
#[utoipa::path(
    delete,
    path = "/orgs/{org}/tokens/{id}",
    tag = "tokens",
    params(
        ("org" = String, Path, description = "Org name"),
        ("id" = String, Path, description = "Token ID"),
    ),
    responses(
        (status = NO_CONTENT, description = "Revoked"),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org, or no such token of yours"),
    )
)]
pub(super) async fn revoke_token(
    State(app): State<Arc<App>>,
    caller: Caller,
    ApiPath((org, id)): ApiPath<(String, String)>,
) -> Result<StatusCode, ApiError> {
    // Owners revoke anyone's; everyone else only their own.
    let (org_id, user, action) = match caller.org(&app, &org, Action::OrgTokens).await {
        Ok(access) => (access.org(), None, Action::OrgTokens),
        // Not an owner: their own tokens only. Other errors stand.
        Err(e) if matches!(e.status, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND) => {
            let access = caller.org(&app, &org, Action::OwnTokens).await?;
            (access.org(), Some(user_of(&caller)?), Action::OwnTokens)
        }
        Err(e) => return Err(e),
    };
    let missing = || ApiError::not_found(format!("no token {id:?}"));
    let uuid = Uuid::parse_str(&id).map_err(|_| missing())?;
    if !app.store.revoke_token(org_id, uuid, user).await? {
        return Err(missing());
    }
    tracing::info!(token = %uuid, "personal token revoked");
    caller
        .audit(&app, org_id, action, format!("tokens/{uuid}"), json!({}))
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// List your personal tokens in every org you belong to, newest first.
/// Never their secrets. Only from a browser session: a token works in one
/// org and doesn't see the others.
#[utoipa::path(
    get,
    path = "/tokens",
    tag = "tokens",
    responses(
        (status = OK, body = PersonalTokenList),
        (status = FORBIDDEN, body = Problem, content_type = "application/problem+json", description = "A personal token or the admin token: sign in with a browser"),
    )
)]
pub(super) async fn list_my_tokens(
    State(app): State<Arc<App>>,
    caller: Caller,
) -> Result<Json<PersonalTokenList>, ApiError> {
    caller.server(&app, Action::OwnAccount).await?;
    let Some(user) = caller.user() else {
        return Err(ApiError::internal(
            "OwnAccount allowed a caller who isn't a user",
        ));
    };
    let tokens = app
        .store
        .list_user_tokens(user)
        .await?
        .into_iter()
        .map(|(org, t)| token_to_api(&org, t))
        .collect();
    Ok(Json(PersonalTokenList { tokens }))
}

/// The personal token this request was sent with: its org, cap and expiry.
#[utoipa::path(
    get,
    path = "/tokens/current",
    tag = "tokens",
    responses(
        (status = OK, body = PersonalToken),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "The request wasn't sent with a personal token"),
    )
)]
pub(super) async fn current_token(
    State(app): State<Arc<App>>,
    caller: Caller,
) -> Result<Json<PersonalToken>, ApiError> {
    caller.server(&app, Action::Whoami).await?;
    let missing = || ApiError::not_found("not sent with a personal token");
    let (org, id) = caller.token().ok_or_else(missing)?;
    let t = app.store.token(org, id, None).await?.ok_or_else(missing)?;
    let name = app.store.org_name(org).await?;
    Ok(Json(token_to_api(&name, t)))
}

/// Whether `state` is safe to hand back in a URL as it is.
fn plain(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 256
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~'))
}

/// Approve a token `hod login` asked for.
///
/// Needs a browser session signed in under 10 minutes ago. Answers where
/// to send the browser: `hod login`'s address on 127.0.0.1, with a code
/// the CLI trades for the token within a minute.
#[utoipa::path(
    post,
    path = "/orgs/{org}/tokens/cli-codes",
    tag = "tokens",
    params(("org" = String, Path, description = "Org name")),
    request_body = CreateCliCode,
    responses(
        (status = CREATED, body = CliCodeRedirect),
        (status = BAD_REQUEST, body = Problem, content_type = "application/problem+json", description = "A bad port, state or challenge; a role above your own, or more days than the org allows"),
        (status = UNAUTHORIZED, body = Problem, content_type = "application/problem+json", description = "Not signed in, or signed in too long ago (code `reauth`)"),
        (status = FORBIDDEN, body = Problem, content_type = "application/problem+json", description = "A token, or the admin token"),
        (status = NOT_FOUND, body = Problem, content_type = "application/problem+json", description = "No such org"),
    )
)]
pub(super) async fn create_cli_code(
    State(app): State<Arc<App>>,
    caller: Caller,
    ApiPath(org): ApiPath<String>,
    ApiJson(req): ApiJson<CreateCliCode>,
) -> Result<(StatusCode, Json<CliCodeRedirect>), ApiError> {
    let org_id = caller.org(&app, &org, Action::TokenCreate).await?.org();
    let user = user_of(&caller)?;
    if req.port < 1024 {
        return Err(ApiError::bad_request(
            "port: hod login listens on a port from 1024 to 65535",
        ));
    }
    if !plain(&req.state) {
        return Err(ApiError::bad_request(
            "state: 1 to 256 letters, digits, '-', '_', '.' or '~'",
        ));
    }
    // base64url of a SHA-256: 43 characters.
    if req.code_challenge.len() != 43 || !plain(&req.code_challenge) {
        return Err(ApiError::bad_request(
            "code_challenge: base64url SHA-256 of the verifier (S256)",
        ));
    }
    let asked = check_asked(&app, org_id, user, &req.name, req.role, req.days).await?;
    let code =
        tokens::new(Kind::CliCode).map_err(|e| ApiError::internal(format!("random: {e}")))?;
    app.store
        .create_cli_code(
            &tokens::hash(&code),
            &CliCode {
                org: org_id,
                user,
                name: asked.name,
                role: asked.role,
                days: asked.days,
                pkce_challenge: req.code_challenge,
            },
        )
        .await
        .map_err(|e| match e {
            hod_store::Error::NotMember => {
                ApiError::bad_request("only members of the org get personal tokens there")
            }
            e => e.into(),
        })?;
    // Always the loopback address: the code never goes anywhere else.
    let redirect = format!(
        "http://127.0.0.1:{}/callback?code={code}&state={}",
        req.port, req.state
    );
    Ok((StatusCode::CREATED, Json(CliCodeRedirect { redirect })))
}

/// Trade a `hod login` code and its PKCE verifier for the token.
///
/// Needs no credentials: the code works once, within a minute, and only
/// with the verifier whose SHA-256 the CLI sent when it asked.
#[utoipa::path(
    post,
    path = "/tokens/exchange",
    tag = "tokens",
    security(()),
    request_body = ExchangeCliCode,
    responses(
        (status = CREATED, body = CreatedToken, description = "The new token, shown this once"),
        (status = BAD_REQUEST, body = Problem, content_type = "application/problem+json", description = "A code that is used, expired or unknown, or the wrong verifier"),
    )
)]
pub(super) async fn exchange_cli_code(
    State(app): State<Arc<App>>,
    ip: Option<Extension<ClientIp>>,
    ApiJson(req): ApiJson<ExchangeCliCode>,
) -> Result<(StatusCode, Json<CreatedToken>), ApiError> {
    let refused = || {
        ApiError::bad_request(
            "that code isn't valid: it works once, for a minute, with its own verifier; run hod login again",
        )
    };
    if !tokens::valid(Kind::CliCode, &req.code) {
        return Err(refused());
    }
    // The code is used up even with a wrong verifier, so it can't be
    // guessed at.
    let c = app
        .store
        .take_cli_code(&tokens::hash(&req.code))
        .await?
        .ok_or_else(refused)?;
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(req.code_verifier.as_bytes()));
    if challenge != c.pkce_challenge {
        return Err(refused());
    }
    let org_name = app.store.org_name(c.org).await?;
    let asked = Asked {
        name: c.name,
        role: c.role,
        days: c.days,
    };
    // The CLI that sends the code is where the token is used from.
    let ip = ip.map(|Extension(ClientIp(ip))| ip);
    let t = mint(&app, c.org, &org_name, c.user, &asked, "hod login", ip).await?;
    Ok((StatusCode::CREATED, Json(t)))
}
