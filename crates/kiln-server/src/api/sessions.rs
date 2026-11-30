//! `/sessions`: signing the web UI in and out (rest-api.md, section 7).
//! Experimental. A browser gets an `HttpOnly` cookie, never a token its
//! scripts can read: `kiln ui` hands it a one-time code, or the admin token
//! is pasted on the login page.

use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use kiln_api::{LoginCode, Problem, SignIn};
use kiln_store::sessions::LOGIN_CODE_LIFETIME;

use super::{ApiError, ApiJson, Caller, cross_site};
use crate::App;
use crate::auth::{cookie, same_origin, session_cookie_name};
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
        (Some(code), None) => {
            app.store
                .use_login_code(&tokens::hash(&code), &admin)
                .await?
        }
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
        .create_session(&tokens::hash(&session), owner, app.sessions)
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

/// 204 setting the session cookie to `value` for `max_age` seconds; 0
/// clears it.
fn with_cookie(app: &App, value: &str, max_age: u64) -> Response {
    let secure = if app.public_url.starts_with("https://") {
        "; Secure"
    } else {
        ""
    };
    let name = session_cookie_name(&app.public_url);
    let cookie =
        format!("{name}={value}; Path=/; HttpOnly; SameSite=Strict; Max-Age={max_age}{secure}");
    let mut r = StatusCode::NO_CONTENT.into_response();
    // Tokens are hex behind an ASCII prefix: always a valid header value.
    if let Ok(v) = HeaderValue::from_str(&cookie) {
        r.headers_mut().insert(header::SET_COOKIE, v);
    }
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}
