//! `/sessions`: signing the web UI in and out (rest-api.md, section 7).
//! Experimental. A browser gets an `HttpOnly` cookie, never a token its
//! scripts can read: `kiln ui` hands it a one-time code, or the admin token
//! is pasted on the login page.

use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use kiln_api::{
    CurrentSession, LoginCode, Membership, Problem, SignIn, SignInProvider, SignInProviders,
};
use kiln_store::sessions::LOGIN_CODE_LIFETIME;

use super::{ApiError, ApiJson, Caller, cross_site};
use crate::App;
use crate::auth::{cookie, same_origin, session_cookie_name, set_cookie};
use crate::tokens::{self, Kind};

/// A one-time code that signs a browser in: `kiln ui` opens
/// `/login?code=…` with it. It works once, for a minute. Experimental.
#[utoipa::path(
    post,
    path = "/sessions/codes",
    tag = "sessions",
    extensions(("x-kiln-stability" = json!("experimental"))),
    responses(
        (status = CREATED, body = LoginCode),
    )
)]
pub(super) async fn create_login_code(
    State(app): State<Arc<App>>,
    caller: Caller,
) -> Result<(StatusCode, Json<LoginCode>), ApiError> {
    caller.server(&app, kiln_auth::Action::LoginCodes).await?;
    let code =
        tokens::new(Kind::LoginCode).map_err(|e| ApiError::internal(format!("random: {e}")))?;
    app.store
        .create_login_code(
            &tokens::hash(&code),
            &app.admin.fingerprint(),
            caller.user(),
        )
        .await?;
    let expires_at = app.clock.now() + LOGIN_CODE_LIFETIME;
    Ok((StatusCode::CREATED, Json(LoginCode { code, expires_at })))
}

/// Sign a browser in with a login code or the admin token: sets the
/// session cookie. Needs no token, but must come from Kiln's own pages.
/// Experimental.
#[utoipa::path(
    post,
    path = "/sessions",
    tag = "sessions",
    security(()),
    extensions(("x-kiln-stability" = json!("experimental"))),
    request_body = SignIn,
    responses(
        (status = NO_CONTENT, description = "Signed in: `Set-Cookie` holds the session"),
        (status = BAD_REQUEST, body = Problem, content_type = "application/problem+json", description = "Not exactly one of `code` and `token`"),
        (status = FORBIDDEN, body = Problem, content_type = "application/problem+json", description = "A code or token that isn't valid, or a request from another site"),
    )
)]
pub(super) async fn sign_in(
    State(app): State<Arc<App>>,
    method: Method,
    headers: HeaderMap,
    ApiJson(req): ApiJson<SignIn>,
) -> Result<Response, ApiError> {
    if !same_origin(&method, &headers, &app.public_url) {
        return Err(cross_site());
    }
    let admin = app.admin.fingerprint();
    // Who the session is for: the admin token, or the user who made the
    // code, so that session ends with the user's own access.
    let owner = match (req.code, req.token) {
        (Some(code), None) if tokens::valid(Kind::LoginCode, &code) => {
            app.store
                .use_login_code(&tokens::hash(&code), &admin)
                .await?
        }
        (Some(_), None) => None,
        (None, Some(token)) => app.admin.accepts(&token).then_some(None),
        _ => return Err(ApiError::bad_request("give exactly one of code and token")),
    };
    let Some(user) = owner else {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "that code or token isn't valid: a code works once, for a minute",
        ));
    };
    let session =
        tokens::new(Kind::Session).map_err(|e| ApiError::internal(format!("random: {e}")))?;
    let owner = match user {
        Some(u) => kiln_store::SessionOwner::User(u),
        None => kiln_store::SessionOwner::Admin(&admin),
    };
    app.store
        .create_session(&tokens::hash(&session), owner, None, None, app.sessions)
        .await?;
    let max_age = app.sessions.max.as_secs();
    Ok(with_cookie(&app, &session, max_age))
}

/// Sign out: ends the session and clears its cookie. Must come from Kiln's
/// own pages. Experimental.
#[utoipa::path(
    delete,
    path = "/sessions/current",
    tag = "sessions",
    security(()),
    extensions(("x-kiln-stability" = json!("experimental"))),
    responses(
        (status = NO_CONTENT, description = "Signed out; the cookie is cleared"),
        (status = FORBIDDEN, body = Problem, content_type = "application/problem+json", description = "A request from another site"),
    )
)]
pub(super) async fn sign_out(
    State(app): State<Arc<App>>,
    method: Method,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    if !same_origin(&method, &headers, &app.public_url) {
        return Err(cross_site());
    }
    // Ending a session needs its token, so this needs no other proof.
    if let Some(session) = cookie(&headers, &session_cookie_name(&app.public_url)) {
        app.store.delete_session(&tokens::hash(session)).await?;
    }
    Ok(with_cookie(&app, "", 0))
}

/// The providers people sign in with: the login page lists them, and
/// `/login/<name>` starts a sign-in. Needs no token. Experimental.
#[utoipa::path(
    get,
    path = "/sessions/providers",
    tag = "sessions",
    security(()),
    extensions(("x-kiln-stability" = json!("experimental"))),
    responses(
        (status = OK, body = SignInProviders),
    )
)]
pub(super) async fn providers(State(app): State<Arc<App>>) -> Json<SignInProviders> {
    Json(SignInProviders {
        providers: app
            .sign_in
            .providers()
            .into_iter()
            .map(|p| SignInProvider {
                name: p.name,
                kind: p.kind.into(),
            })
            .collect(),
    })
}

/// Who the caller is, and their orgs. Experimental.
#[utoipa::path(
    get,
    path = "/sessions/current",
    tag = "sessions",
    extensions(("x-kiln-stability" = json!("experimental"))),
    responses(
        (status = OK, body = CurrentSession),
        (status = UNAUTHORIZED, body = Problem, content_type = "application/problem+json", description = "Not signed in"),
    )
)]
pub(super) async fn current(
    State(app): State<Arc<App>>,
    caller: Caller,
) -> Result<Json<CurrentSession>, ApiError> {
    caller.server(&app, kiln_auth::Action::Whoami).await?;
    let Some(id) = caller.user() else {
        return Ok(Json(CurrentSession {
            user: None,
            server_admin: true,
            orgs: Vec::new(),
            provider: caller.provider().map(str::to_string),
        }));
    };
    let user = app.store.user(id).await?.ok_or_else(|| {
        ApiError::new(StatusCode::UNAUTHORIZED, "the user is gone: sign in again")
    })?;
    // A personal token works in one org: the others don't exist for it.
    let only = match caller.token() {
        Some((org, _)) => Some(app.store.org_name(org).await?),
        None => None,
    };
    let orgs = app
        .store
        .user_orgs(id)
        .await?
        .into_iter()
        .filter(|(org, _)| only.as_ref().is_none_or(|o| o == org))
        .map(|(org, role)| Membership {
            org,
            role: super::members::org_role_to_api(role),
        })
        .collect();
    let identities = app
        .store
        .identities(&[user.id.as_uuid()])
        .await?
        .remove(&user.id.as_uuid())
        .unwrap_or_default();
    Ok(Json(CurrentSession {
        server_admin: user.is_server_admin(),
        user: Some(super::members::user_to_api(&app, user, identities)),
        orgs,
        provider: caller.provider().map(str::to_string),
    }))
}

/// 204 setting the session cookie to `value` for `max_age` seconds; 0
/// clears it.
fn with_cookie(app: &App, value: &str, max_age: u64) -> Response {
    let name = session_cookie_name(&app.public_url);
    let mut r = StatusCode::NO_CONTENT.into_response();
    r.headers_mut().insert(
        header::SET_COOKIE,
        set_cookie(&app.public_url, &name, value, max_age, "Strict"),
    );
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}
