//! `/login/<provider>` and its callback: signing people in through an OIDC
//! provider or Kiln's GitHub App (design/auth.md, section 5).
//!
//! 1. `GET /login/<provider>?next=<path>` keeps a sign-in under way in
//!    Postgres (`login_attempts`: hashes of the OAuth `state` and of a
//!    random `kiln_login` cookie, the PKCE verifier, the nonce, the return
//!    path), sets that cookie and sends the browser to the provider.
//! 2. `GET /login/<provider>/callback` needs both the state and the cookie
//!    (so a callback link sent to someone else doesn't sign them in), trades
//!    the code, checks who it is, finds or creates the user by
//!    `(issuer, subject)`, applies every org's role rule, and starts a new
//!    session.
//!
//! The session cookie is `SameSite=Strict`, which browsers don't send on a
//! redirect that a provider's page started. So the callback answers with a
//! page that moves on by itself: that navigation starts on Kiln's own page.

use std::collections::HashSet;
use std::sync::Arc;

use axum::Router;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use kiln_forge::GitHubSignIn;
use kiln_store::{LoginAttempt, SessionOwner, SignedInIdentity};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use super::admin::{cookie, login_cookie_name, session_cookie_name, set_cookie};
use super::{oidc, rule};
use crate::App;
use crate::config::{Config, GITHUB_PROVIDER};
use crate::tokens::{self, Kind};

/// The providers people sign in with, and who config makes server admins.
#[derive(Default)]
pub struct SignIn {
    oidc: Vec<oidc::Client>,
    github: Option<(GitHubSignIn, String)>,
    admins: HashSet<(String, String)>,
}

/// A provider, as the login page lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Provider {
    /// Its name in `/login/<name>`.
    pub name: String,
    /// `oidc` or `github`.
    pub kind: &'static str,
}

impl SignIn {
    /// The providers in `config`.
    pub fn new(config: &Config) -> SignIn {
        let github = config.github.as_ref().and_then(|app| {
            GitHubSignIn::new(app).map(|s| (s, app.url.trim_end_matches('/').to_string()))
        });
        SignIn {
            oidc: config
                .auth
                .providers
                .iter()
                .cloned()
                .map(oidc::Client::new)
                .collect(),
            github,
            admins: config
                .auth
                .server_admins
                .iter()
                .map(|a| (a.issuer.clone(), a.subject.clone()))
                .collect(),
        }
    }

    /// Talks to `web` and `api` for GitHub sign-in instead (tests).
    pub fn with_github_urls(mut self, web: &str, api: &str) -> SignIn {
        self.github = self
            .github
            .map(|(g, issuer)| (g.with_urls(web, api), issuer));
        self
    }

    /// The providers, GitHub first.
    pub fn providers(&self) -> Vec<Provider> {
        self.github
            .iter()
            .map(|_| Provider {
                name: GITHUB_PROVIDER.into(),
                kind: "github",
            })
            .chain(self.oidc.iter().map(|c| Provider {
                name: c.name().into(),
                kind: "oidc",
            }))
            .collect()
    }

    /// The name of the configured provider with `issuer`, for showing an
    /// identity: `github` for GitHub's, else the OIDC provider's name, else
    /// the issuer itself (a provider since taken out of config). Trailing
    /// slashes don't count.
    pub fn provider_name(&self, issuer: &str) -> String {
        let issuer = issuer.trim_end_matches('/');
        if self
            .github
            .as_ref()
            .is_some_and(|(_, i)| i.trim_end_matches('/') == issuer)
        {
            return GITHUB_PROVIDER.to_string();
        }
        self.oidc
            .iter()
            .find(|c| c.issuer().trim_end_matches('/') == issuer)
            .map_or_else(|| issuer.to_string(), |c| c.name().to_string())
    }

    /// The server admins config names, as (issuer, subject).
    pub fn config_admins(&self) -> Vec<(String, String)> {
        self.admins.iter().cloned().collect()
    }

    fn oidc(&self, name: &str) -> Option<&oidc::Client> {
        self.oidc.iter().find(|c| c.name() == name)
    }
}

/// The routes.
pub fn router() -> Router<Arc<App>> {
    Router::new()
        .route("/login/{provider}", get(start))
        .route("/login/{provider}/callback", get(callback))
}

#[derive(Deserialize)]
struct StartQuery {
    next: Option<String>,
    /// Sign in again for step-up: `1`.
    reauth: Option<String>,
}

/// How far a provider's `auth_time` may trail the start of a re-sign-in:
/// clocks differ, as for `iat`.
const AUTH_TIME_LEEWAY: i64 = 60;

/// Whether `claims` say the user signed in to the provider again after a
/// re-sign-in started at `started_at` (OIDC Core 3.1.2.1: with `max_age`,
/// `auth_time` is required).
fn signed_in_again(claims: &Map<String, Value>, started_at: time::OffsetDateTime) -> bool {
    claims
        .get("auth_time")
        .and_then(Value::as_i64)
        .is_some_and(|at| at >= started_at.unix_timestamp() - AUTH_TIME_LEEWAY)
}

/// 32 random bytes, base64url.
fn random() -> Result<String, Fail> {
    let mut b = [0u8; 32];
    getrandom::fill(&mut b).map_err(|e| {
        tracing::error!(error = %e, "no randomness for a sign-in");
        Fail("server_error")
    })?;
    Ok(URL_SAFE_NO_PAD.encode(b))
}

/// `next` if it is a path on this server, else `/`.
fn safe_next(next: Option<&str>) -> String {
    match next {
        Some(n)
            if n.starts_with('/')
                && !n.starts_with("//")
                && !n.starts_with("/\\")
                && !n.chars().any(char::is_control) =>
        {
            n.to_string()
        }
        _ => "/".into(),
    }
}

fn redirect_uri(app: &App, provider: &str) -> String {
    format!(
        "{}/login/{provider}/callback",
        app.public_url.trim_end_matches('/')
    )
}

/// A redirect to `location`, never cached.
fn see_other(location: &str) -> Response {
    let mut r = StatusCode::SEE_OTHER.into_response();
    if let Ok(v) = HeaderValue::from_str(location) {
        r.headers_mut().insert(header::LOCATION, v);
    }
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r.headers_mut().insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    r
}

/// Why a sign-in failed, as the login page's `error` code.
struct Fail(&'static str);

/// Back to the login page, saying why (`/login?error=<code>`), with the
/// sign-in cookie cleared.
fn failed(app: &App, code: &str) -> Response {
    let mut r = see_other(&format!("/login?error={code}"));
    let name = login_cookie_name(&app.public_url);
    r.headers_mut().append(
        header::SET_COOKIE,
        set_cookie(&app.public_url, &name, "", 0, "Lax"),
    );
    r
}

async fn start(
    State(app): State<Arc<App>>,
    Path(provider): Path<String>,
    Query(q): Query<StartQuery>,
) -> Response {
    let reauth = matches!(q.reauth.as_deref(), Some("1" | "true"));
    start_inner(&app, &provider, q.next.as_deref(), reauth)
        .await
        .unwrap_or_else(|Fail(code)| failed(&app, code))
}

async fn start_inner(
    app: &App,
    provider: &str,
    next: Option<&str>,
    reauth: bool,
) -> Result<Response, Fail> {
    let state = random()?;
    let browser = random()?;
    let verifier = random()?;
    let nonce = random()?;
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let redirect = redirect_uri(app, provider);
    let url = if provider == GITHUB_PROVIDER
        && let Some((g, _)) = &app.sign_in.github
    {
        g.authorize_url(&state, &challenge, &redirect, reauth)
    } else if let Some(c) = app.sign_in.oidc(provider) {
        c.authorize_url(&state, &challenge, &nonce, &redirect, reauth)
            .await
            .map_err(|e| {
                tracing::warn!(provider, error = %e, "sign-in provider unavailable");
                Fail("provider_unavailable")
            })?
    } else {
        return Err(Fail("unknown_provider"));
    };
    let attempt = LoginAttempt {
        provider: provider.to_string(),
        pkce_verifier: verifier,
        nonce,
        return_to: safe_next(next),
        reauth,
    };
    app.store
        .create_login_attempt(&tokens::hash(&state), &tokens::hash(&browser), &attempt)
        .await
        .map_err(|e| {
            tracing::error!(error = %e, "storing a sign-in");
            Fail("server_error")
        })?;
    let mut r = see_other(&url);
    let max_age = kiln_store::signin::LOGIN_ATTEMPT_LIFETIME.as_secs();
    let name = login_cookie_name(&app.public_url);
    r.headers_mut().append(
        header::SET_COOKIE,
        set_cookie(&app.public_url, &name, &browser, max_age, "Lax"),
    );
    Ok(r)
}

#[derive(Deserialize)]
struct CallbackQuery {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
}

/// Who signed in, from either kind of provider.
struct Who {
    issuer: String,
    subject: String,
    login: String,
    name: String,
    email: Option<String>,
    claims: Value,
}

async fn callback(
    State(app): State<Arc<App>>,
    Path(provider): Path<String>,
    Query(q): Query<CallbackQuery>,
    headers: HeaderMap,
) -> Response {
    callback_inner(&app, &provider, q, &headers)
        .await
        .unwrap_or_else(|Fail(code)| failed(&app, code))
}

async fn callback_inner(
    app: &App,
    provider: &str,
    q: CallbackQuery,
    headers: &HeaderMap,
) -> Result<Response, Fail> {
    if let Some(e) = q.error {
        tracing::info!(provider, error = %e, "the provider refused a sign-in");
        return Err(Fail("refused"));
    }
    let (Some(code), Some(state)) = (q.code, q.state) else {
        return Err(Fail("expired"));
    };
    let Some(browser) = cookie(headers, &login_cookie_name(&app.public_url)) else {
        // Another browser, or one that took longer than the cookie lasts.
        return Err(Fail("expired"));
    };
    let attempt = app
        .store
        .take_login_attempt(&tokens::hash(&state), &tokens::hash(browser))
        .await
        .map_err(|e| {
            tracing::error!(error = %e, "reading a sign-in");
            Fail("server_error")
        })?
        .filter(|(a, _)| a.provider == provider)
        .ok_or(Fail("expired"))?;
    let (attempt, started_at) = attempt;
    let redirect = redirect_uri(app, provider);
    let rules = app.store.orgs_with_rules().await.map_err(|e| {
        tracing::error!(error = %e, "reading role rules");
        Fail("server_error")
    })?;
    // When the provider says the user last signed in to it: OIDC only.
    let mut auth_time = None;
    let who = if provider == GITHUB_PROVIDER
        && let Some((g, issuer)) = &app.sign_in.github
    {
        let teams = rules.iter().any(|r| rule::reads_teams(&r.rule));
        let u = g
            .finish(&code, &attempt.pkce_verifier, &redirect, teams)
            .await
            .map_err(|e| {
                tracing::warn!(provider, error = %e, "GitHub sign-in failed");
                Fail("failed")
            })?;
        let mut claims = json!({
            "id": u.id,
            "login": u.login,
            "name": u.name,
            "email": u.email,
            "orgs": u.orgs,
            "org_roles": u.org_roles,
        });
        if let Some(t) = u.teams {
            claims["teams"] = json!(t);
        }
        Who {
            issuer: issuer.clone(),
            subject: u.id.to_string(),
            name: u.name.unwrap_or_else(|| u.login.clone()),
            login: u.login,
            email: u.email,
            claims,
        }
    } else if let Some(c) = app.sign_in.oidc(provider) {
        let id = c
            .finish(&code, &attempt.pkce_verifier, &attempt.nonce, &redirect)
            .await
            .map_err(|e| {
                tracing::warn!(provider, error = %e, "OIDC sign-in failed");
                Fail("failed")
            })?;
        if attempt.reauth && !signed_in_again(&id.claims, started_at) {
            tracing::warn!(
                provider,
                "the provider didn't sign the user in again for step-up"
            );
            return Err(Fail("reauth_failed"));
        }
        // A sign-in the provider waved through on an older session of its
        // own counts from then, so it doesn't pass for a recent one.
        auth_time = id
            .claims
            .get("auth_time")
            .and_then(Value::as_i64)
            .and_then(|t| time::OffsetDateTime::from_unix_timestamp(t).ok());
        oidc_who(c.issuer(), id.subject, id.claims)
    } else {
        return Err(Fail("unknown_provider"));
    };
    let user = app
        .store
        .sign_in_user(&SignedInIdentity {
            issuer: &who.issuer,
            subject: &who.subject,
            login: &who.login,
            name: &who.name,
            email: who.email.as_deref(),
            config_admin: app
                .sign_in
                .admins
                .contains(&(who.issuer.clone(), who.subject.clone())),
        })
        .await
        .map_err(|e| {
            tracing::error!(error = %e, "finding the user at sign-in");
            Fail("server_error")
        })?;
    if user.disabled {
        tracing::info!(user = %user.id, "a disabled user tried to sign in");
        return Err(Fail("disabled"));
    }
    for r in &rules {
        // Up to the evaluator's deadline of CPU: off the async workers.
        let (source, claims) = (r.rule.clone(), who.claims.clone());
        let evaluated = tokio::task::spawn_blocking(move || rule::eval(&source, &claims))
            .await
            .map_err(|e| {
                tracing::error!(error = %e, "evaluating a role rule");
                Fail("server_error")
            })?;
        let role = match evaluated {
            Ok(role) => role,
            Err(e) => {
                // The user's roles in that org stay as they were.
                tracing::warn!(org = %r.name, user = %user.id, error = %e, "the org's role rule failed");
                continue;
            }
        };
        match app.store.set_rule_role(r.org, user.id, role).await {
            Ok(true) => {
                tracing::info!(org = %r.name, user = %user.id, role = ?role, "role rule applied");
            }
            Ok(false) => {}
            Err(kiln_store::Error::LastOwner) => {
                tracing::warn!(org = %r.name, user = %user.id, "the role rule would remove the org's last owner: kept");
            }
            Err(e) => {
                tracing::error!(error = %e, "applying a role rule");
                return Err(Fail("server_error"));
            }
        }
    }
    // A new session, never one the browser had (session fixation).
    let session_name = session_cookie_name(&app.public_url);
    if let Some(old) = cookie(headers, &session_name) {
        let _ = app.store.delete_session(&tokens::hash(old)).await;
    }
    let session = tokens::new(Kind::Session).map_err(|e| {
        tracing::error!(error = %e, "no randomness for a session");
        Fail("server_error")
    })?;
    app.store
        .create_session(
            &tokens::hash(&session),
            SessionOwner::User(user.id),
            Some(provider),
            auth_time,
            app.sessions,
        )
        .await
        .map_err(|e| {
            tracing::error!(error = %e, "starting a session");
            Fail("server_error")
        })?;
    // Kept so the user can try a role rule on them (phase A4); they go with
    // the session.
    if let Err(e) = app
        .store
        .set_session_claims(&tokens::hash(&session), &who.claims)
        .await
    {
        tracing::error!(error = %e, "keeping the sign-in's claims");
        // The browser never gets the session: don't leave it behind.
        let _ = app.store.delete_session(&tokens::hash(&session)).await;
        return Err(Fail("server_error"));
    }
    tracing::info!(user = %user.id, provider, "signed in");
    Ok(onward(app, &session_name, &session, &attempt.return_to))
}

/// The identity in an ID token's (and userinfo's) claims.
fn oidc_who(issuer: &str, subject: String, mut claims: Map<String, Value>) -> Who {
    // An address the provider says it didn't verify is anyone's to type:
    // a role rule never sees it.
    if claims.get("email_verified") == Some(&Value::Bool(false)) {
        claims.remove("email");
    }
    let text = |k: &str| {
        claims
            .get(k)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(String::from)
    };
    // An address the provider says it didn't verify isn't shown as theirs.
    let email = text("email").filter(|_| claims.get("email_verified") != Some(&Value::Bool(false)));
    let login = text("preferred_username")
        .or_else(|| email.clone())
        .unwrap_or_else(|| subject.clone());
    let name = text("name").unwrap_or_else(|| login.clone());
    Who {
        issuer: issuer.to_string(),
        subject,
        login,
        name,
        email,
        claims: Value::Object(claims),
    }
}

/// 200 with the session cookie and a page that moves on to `to` by itself.
fn onward(app: &App, session_name: &str, session: &str, to: &str) -> Response {
    let to = html_attr(to);
    let body = format!(
        "<!doctype html><meta charset=utf-8><meta http-equiv=refresh content=\"0;url={to}\">\
         <title>Signed in</title><p>Signed in. <a href=\"{to}\">Continue</a>"
    );
    let mut r = (StatusCode::OK, body).into_response();
    let h = r.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("default-src 'none'; frame-ancestors 'none'"),
    );
    let max_age = app.sessions.max.as_secs();
    h.append(
        header::SET_COOKIE,
        set_cookie(&app.public_url, session_name, session, max_age, "Strict"),
    );
    let login = login_cookie_name(&app.public_url);
    h.append(
        header::SET_COOKIE,
        set_cookie(&app.public_url, &login, "", 0, "Lax"),
    );
    r
}

fn html_attr(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_re_sign_in_needs_a_recent_auth_time() {
        let started = time::OffsetDateTime::from_unix_timestamp(1_000_000).unwrap();
        let claims = |v: Value| json!({ "auth_time": v }).as_object().unwrap().clone();
        assert!(signed_in_again(&claims(json!(1_000_000)), started));
        assert!(signed_in_again(&claims(json!(1_000_000 - 60)), started));
        assert!(!signed_in_again(&claims(json!(1_000_000 - 61)), started));
        assert!(!signed_in_again(&claims(json!("1000000")), started));
        assert!(!signed_in_again(&Map::new(), started));
    }

    #[test]
    fn next_stays_on_the_server() {
        assert_eq!(safe_next(Some("/acme/app?x=1#y")), "/acme/app?x=1#y");
        for bad in [
            "//evil.test",
            "/\\evil.test",
            "https://evil.test",
            "acme",
            "/a\nb",
        ] {
            assert_eq!(safe_next(Some(bad)), "/", "{bad}");
        }
        assert_eq!(safe_next(None), "/");
    }

    #[test]
    fn oidc_claims_give_the_identity() {
        let claims = |v: Value| v.as_object().unwrap().clone();
        let w = oidc_who(
            "https://idp",
            "u1".into(),
            claims(
                json!({"preferred_username": "al", "name": "Al", "email": "a@x", "email_verified": true}),
            ),
        );
        assert_eq!(
            (w.login.as_str(), w.name.as_str(), w.email.as_deref()),
            ("al", "Al", Some("a@x"))
        );
        let w = oidc_who(
            "https://idp",
            "u1".into(),
            claims(json!({"email": "a@x", "email_verified": false})),
        );
        assert_eq!(
            (w.login.as_str(), w.name.as_str(), w.email),
            ("u1", "u1", None)
        );
        assert_eq!(w.claims.get("email"), None, "a role rule can't read it");
    }
}
