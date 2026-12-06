//! The git proxy (ADR-0014): runners clone a job's repository from the
//! server, authenticated by the job's token, and the server forwards to the
//! forge with its own credential, so no forge credential ever reaches a
//! runner.
//!
//! It speaks git's smart HTTP protocol at `/git/{job}/…`, for that job's
//! repository only:
//! - `GET /git/{job}/info/refs?service=git-upload-pack` and
//!   `POST /git/{job}/git-upload-pack` fetch;
//! - `git-receive-pack`, for pushes, needs a push token (step grants,
//!   ADR-0014).
//!
//! Requests and responses are streamed both ways. `Git-Protocol` is passed
//! through, so protocol v2 works. Nothing else is: no cookies, no other
//! paths, no dumb HTTP.

use hod_api::Chain;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::{Path, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Router};
use base64::Engine;
use futures_util::TryStreamExt;
use serde::Deserialize;
use uuid::Uuid;

use crate::App;
use crate::client_ip::ClientIp;
use crate::limits::rate::{Key, Limit};
use crate::runners::hash;
use crate::tokens::Kind;

/// The routes, under `/git`.
pub(crate) fn router() -> Router<Arc<App>> {
    Router::new()
        .route("/git/{job}/info/refs", get(info_refs))
        .route("/git/{job}/git-upload-pack", post(upload_pack))
        .route("/git/{job}/git-receive-pack", post(receive_pack))
}

/// The URL runners clone `job` from: the server's public URL.
pub fn proxy_url(public_url: &str, job: Uuid) -> String {
    format!("{public_url}/git/{job}")
}

/// A git service.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Service {
    /// Fetches and clones.
    UploadPack,
    /// Pushes.
    ReceivePack,
}

impl Service {
    fn name(self) -> &'static str {
        match self {
            Service::UploadPack => "git-upload-pack",
            Service::ReceivePack => "git-receive-pack",
        }
    }

    fn parse(s: &str) -> Option<Service> {
        match s {
            "git-upload-pack" => Some(Service::UploadPack),
            "git-receive-pack" => Some(Service::ReceivePack),
            _ => None,
        }
    }
}

/// Why a request is refused. git shows the status; the body is for people.
fn refuse(status: StatusCode, why: &str) -> Response {
    let mut r = (status, format!("hod: {why}\n")).into_response();
    if status == StatusCode::UNAUTHORIZED {
        r.headers_mut().insert(
            header::WWW_AUTHENTICATE,
            HeaderValue::from_static("Basic realm=\"Hod\""),
        );
    }
    r
}

/// The token in `Authorization`: `Bearer <token>`, or Basic auth with the
/// token as the password (git's own credential form).
fn token(headers: &HeaderMap) -> Option<String> {
    if let Some(t) = crate::auth::bearer(headers) {
        return Some(t.to_string());
    }
    let v = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, b64) = v.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("basic") {
        return None;
    }
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(b64.trim())
        .ok()?;
    let (_, password) = std::str::from_utf8(&decoded).ok()?.split_once(':')?;
    (!password.is_empty()).then(|| password.to_string())
}

/// What a valid token lets the caller reach: the job's repository on the
/// forge, and how to authenticate there.
struct Upstream {
    org: hod_store::OrgId,
    job: Uuid,
    /// The job's project, whose pushes webhooks are matched to.
    project: Uuid,
    repo_url: String,
    /// `None`: the forge has no credential for the repository, which is
    /// read anonymously (and must be public).
    authorization: Option<String>,
    /// For push tokens: the step's ref patterns.
    push_refs: Option<Vec<String>>,
}

/// Checks the token for `job` and `service`, and finds the repository.
/// Counts the request against the job's rate limit once the token checks
/// out, and one refused for its credentials against the address of `ip`
/// (limits/rate.rs), so a stranger can't spend a job's budget.
async fn upstream(
    app: &App,
    job: &str,
    headers: &HeaderMap,
    service: Service,
    ip: Option<IpAddr>,
) -> Result<Upstream, Refused> {
    let ip = ip.map(Key::ip);
    // An address whose tokens kept failing is refused before a lookup.
    if let Some(ip) = &ip {
        app.rates
            .peek(Limit::Unchecked, ip)
            .map_err(Refused::rate_limited)?;
    }
    let checked = check_upstream(app, job, headers, service).await;
    if let Err(r) = &checked
        && r.stranger
        && let Some(ip) = &ip
    {
        app.rates
            .check(Limit::Unchecked, ip)
            .map_err(Refused::rate_limited)?;
    }
    checked
}

/// [`upstream`], before counting refusals.
async fn check_upstream(
    app: &App,
    job: &str,
    headers: &HeaderMap,
    service: Service,
) -> Result<Upstream, Refused> {
    let job: Uuid = job
        .parse()
        .map_err(|_| Refused::stranger(StatusCode::NOT_FOUND, "no such job"))?;
    let token = token(headers).ok_or_else(|| {
        Refused::stranger(
            StatusCode::UNAUTHORIZED,
            "this needs the job's token (Authorization: Bearer hod_job_...)",
        )
    })?;
    // Job and push tokens share one table: either may clone, only a push
    // token may push.
    if !crate::tokens::valid(Kind::Job, &token) && !crate::tokens::valid(Kind::Push, &token) {
        return Err(Refused::stranger(
            StatusCode::UNAUTHORIZED,
            "unknown token, or its job ended or was given to another runner",
        ));
    }
    let t = app
        .store
        .job_by_token(&hash(&token))
        .await
        .map_err(Refused::internal)?
        .ok_or_else(|| {
            Refused::stranger(
                StatusCode::UNAUTHORIZED,
                "unknown token, or its job ended or was given to another runner",
            )
        })?;
    if t.job != job {
        return Err(Refused::stranger(
            StatusCode::FORBIDDEN,
            "this token is for another job",
        ));
    }
    app.rates
        .check(Limit::Git, &Key::Job(job))
        .map_err(Refused::rate_limited)?;
    if service == Service::ReceivePack && t.push.is_none() {
        return Err(Refused::new(
            StatusCode::FORBIDDEN,
            "pushing needs a step with a push: grant (ADR-0014)",
        ));
    }
    let project = app
        .store
        .job_project(t.org, job)
        .await
        .map_err(Refused::internal)?
        .ok_or_else(|| Refused::new(StatusCode::NOT_FOUND, "no such job"))?;
    // The project's forge repository, by its name now: the run's trigger
    // looked it up on the forge (ADR-0023). A project from before that no
    // event has given its forge ID yet is on the forge its URL names.
    let on_forge = match (project.forge.as_deref(), project.forge_repo.as_deref()) {
        (Some(kind), Some(name)) => app
            .forges
            .by_kind(kind)
            .zip(hod_forge::RepoRef::parse_nested(name)),
        (None, _) => app.forges.for_url(&project.repo_url),
        (Some(_), None) => None,
    };
    let (forge, repo) = on_forge.ok_or_else(|| {
        Refused::new(
            StatusCode::NOT_FOUND,
            "the job's repository isn't on any of the server's forges: clone it directly",
        )
    })?;
    let repo_url = project.repo_url;
    let auth = forge.git_auth(&repo).await.map_err(|e| {
        tracing::warn!(repo = %repo, error = %Chain(&e), "no git credential for a proxied clone");
        Refused::new(
            StatusCode::BAD_GATEWAY,
            "the server couldn't get a git credential for the repository",
        )
    })?;
    let authorization = match auth {
        // At a `/`: `…/acme` mustn't cover `…/acme-evil/…`.
        Some(a) if !repo_url.starts_with(&format!("{}/", a.url.trim_end_matches('/'))) => {
            return Err(Refused::new(
                StatusCode::NOT_FOUND,
                "the job's repository isn't on the server's forge: clone it directly",
            ));
        }
        Some(a) => Some(a.authorization),
        // Such as a public repository the GitHub App isn't installed on:
        // read it as anyone can; pushing needs the credential.
        None if service == Service::UploadPack => None,
        None => {
            return Err(Refused::new(
                StatusCode::NOT_FOUND,
                "the server has no git credential for the repository",
            ));
        }
    };
    Ok(Upstream {
        org: t.org,
        job,
        project: project.id,
        repo_url: repo_url.trim_end_matches('/').to_string(),
        authorization,
        push_refs: t.push.map(|(_, refs)| refs),
    })
}

/// A refusal, small enough to return in a `Result`.
struct Refused {
    status: StatusCode,
    why: String,
    /// Seconds to wait (`Retry-After`), for a rate-limited request.
    retry_after: Option<u32>,
    /// Refused for its credentials: counted against the address.
    stranger: bool,
}

impl Refused {
    fn new(status: StatusCode, why: &str) -> Refused {
        Refused {
            status,
            why: why.to_string(),
            retry_after: None,
            stranger: false,
        }
    }

    /// Refused for its credentials (or a job that doesn't exist).
    fn stranger(status: StatusCode, why: &str) -> Refused {
        Refused {
            stranger: true,
            ..Refused::new(status, why)
        }
    }

    /// A 429: too many requests, try again in `seconds`.
    fn rate_limited(seconds: u32) -> Refused {
        Refused {
            retry_after: Some(seconds),
            ..Refused::new(
                StatusCode::TOO_MANY_REQUESTS,
                &format!("too many requests; try again in {seconds} s"),
            )
        }
    }

    fn internal(e: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> Refused {
        let e = e.into();
        tracing::error!(error = %Chain(&*e), "git proxy");
        Refused::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal error; see the server log",
        )
    }
}

impl IntoResponse for Refused {
    fn into_response(self) -> Response {
        let mut r = refuse(self.status, &self.why);
        if let Some(seconds) = self.retry_after {
            r.headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from(seconds));
        }
        r
    }
}

/// The client for the forge. No overall timeout: big clones take a while.
fn http() -> &'static reqwest::Client {
    static HTTP: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    HTTP.get_or_init(|| {
        hod_tls::http(None)
            .expect("TLS with the system's roots")
            .connect_timeout(Duration::from_secs(10))
            .read_timeout(Duration::from_secs(300))
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(concat!(
                "hod-server/",
                env!("CARGO_PKG_VERSION"),
                " git-proxy"
            ))
            .build()
            .expect("building the HTTP client")
    })
}

/// Request headers passed to the forge.
const REQUEST_HEADERS: [&str; 4] = ["content-type", "content-encoding", "accept", "git-protocol"];
/// Response headers passed back.
const RESPONSE_HEADERS: [&str; 4] = [
    "content-type",
    "content-encoding",
    "cache-control",
    "expires",
];

/// Forwards to the forge and streams the answer back, refusing anything
/// that isn't the service's own content type (an HTML login page, say).
async fn forward(req: reqwest::RequestBuilder, headers: &HeaderMap, want_type: &str) -> Response {
    let mut req = req;
    for h in REQUEST_HEADERS {
        if let Some(v) = headers.get(h) {
            req = req.header(h, v);
        }
    }
    let resp = match req.send().await {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!(error = %Chain(&e), "git proxy: the forge didn't answer");
            return refuse(StatusCode::BAD_GATEWAY, "the forge didn't answer");
        }
    };
    let status = resp.status();
    if !status.is_success() {
        tracing::warn!(%status, "git proxy: the forge refused");
        return refuse(
            if status == reqwest::StatusCode::NOT_FOUND {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::BAD_GATEWAY
            },
            &format!(
                "the forge answered {status}: check the server's forge token can read the repository"
            ),
        );
    }
    let ctype = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if ctype != want_type {
        tracing::warn!(
            content_type = ctype,
            "git proxy: unexpected answer from the forge"
        );
        return refuse(StatusCode::BAD_GATEWAY, "the forge's answer isn't git's");
    }
    let mut out = Response::builder().status(StatusCode::OK);
    for h in RESPONSE_HEADERS {
        if let Some(v) = resp.headers().get(h) {
            out = out.header(h, v.as_bytes());
        }
    }
    out.body(Body::from_stream(resp.bytes_stream()))
        .unwrap_or_else(|e| Refused::internal(e).into_response())
}

#[derive(Deserialize)]
struct RefsQuery {
    service: Option<String>,
}

async fn info_refs(
    State(app): State<Arc<App>>,
    Path(job): Path<String>,
    Query(q): Query<RefsQuery>,
    ip: Option<Extension<ClientIp>>,
    headers: HeaderMap,
) -> Response {
    let Some(service) = q.service.as_deref().and_then(Service::parse) else {
        return refuse(
            StatusCode::FORBIDDEN,
            "only git's smart HTTP protocol is served",
        );
    };
    let ip = ip.map(|Extension(ClientIp(ip))| ip);
    let up = match upstream(&app, &job, &headers, service, ip).await {
        Ok(u) => u,
        Err(r) => return r.into_response(),
    };
    let url = format!("{}/info/refs?service={}", up.repo_url, service.name());
    let mut req = http().get(url);
    if let Some(a) = &up.authorization {
        req = req.header(header::AUTHORIZATION, a);
    }
    forward(
        req,
        &headers,
        &format!("application/x-{}-advertisement", service.name()),
    )
    .await
}

async fn upload_pack(
    State(app): State<Arc<App>>,
    Path(job): Path<String>,
    request: Request,
) -> Response {
    service_post(&app, &job, request, Service::UploadPack).await
}

async fn receive_pack(
    State(app): State<Arc<App>>,
    Path(job): Path<String>,
    request: Request,
) -> Response {
    service_post(&app, &job, request, Service::ReceivePack).await
}

async fn service_post(app: &App, job: &str, request: Request, service: Service) -> Response {
    let (parts, body) = request.into_parts();
    let ip = parts.extensions.get::<ClientIp>().map(|c| c.0);
    let up = match upstream(app, job, &parts.headers, service, ip).await {
        Ok(u) => u,
        Err(r) => return r.into_response(),
    };
    let want = format!("application/x-{}-request", service.name());
    if parts
        .headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        != Some(want.as_str())
    {
        return refuse(
            StatusCode::BAD_REQUEST,
            &format!("want Content-Type {want}"),
        );
    }
    let body = body.into_data_stream().map_err(std::io::Error::other);
    let body = match (service, up.push_refs) {
        (Service::ReceivePack, Some(patterns)) => {
            let (body, pushed) =
                match super::push::check_commands(body, &parts.headers, &patterns).await {
                    Ok(b) => b,
                    Err(r) => return *r,
                };
            // Before the push reaches the forge, so its webhook can't
            // arrive first: Hod's own pushes start no runs.
            for (git_ref, sha) in &pushed {
                if let Err(e) = app
                    .store
                    .record_hod_push(up.org, up.project, git_ref, sha, up.job)
                    .await
                {
                    return Refused::internal(e).into_response();
                }
            }
            body
        }
        _ => reqwest::Body::wrap_stream(body),
    };
    let url = format!("{}/{}", up.repo_url, service.name());
    let mut req = http().post(url).body(body);
    if let Some(a) = &up.authorization {
        req = req.header(header::AUTHORIZATION, a);
    }
    forward(
        req,
        &parts.headers,
        &format!("application/x-{}-result", service.name()),
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_come_as_bearer_or_basic_passwords() {
        let h = |v: &str| {
            let mut m = HeaderMap::new();
            m.insert(header::AUTHORIZATION, v.parse().unwrap());
            m
        };
        assert_eq!(token(&h("Bearer hod_job_x")).as_deref(), Some("hod_job_x"));
        let basic = base64::engine::general_purpose::STANDARD.encode("x-token:hod_job_y");
        assert_eq!(
            token(&h(&format!("Basic {basic}"))).as_deref(),
            Some("hod_job_y")
        );
        let empty = base64::engine::general_purpose::STANDARD.encode("user:");
        assert_eq!(token(&h(&format!("Basic {empty}"))), None);
        assert_eq!(token(&HeaderMap::new()), None);
    }
}
