//! Request limits (design/public-exposure.md, section 3): requests in
//! flight in three pools, each pool's deadline, and how long a request
//! body may go quiet.
//!
//! The deadline runs until the response's headers, and so does the slot
//! in the pool: an event stream or a download answers at once and then
//! holds neither. Blob uploads and the git proxy answer only after the
//! whole body, so they are exempt, bounded by the body timeout instead.
//!
//! A deadline drops the handler where it is, as a client that disconnects
//! does: writes run in transactions, but one that committed may still
//! answer 503. The runner protocol has no deadline, so a lease is never
//! made and then lost: its long poll ends by itself, and the runner times
//! out its own calls.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use tokio::sync::Semaphore;
use tokio::time::Sleep;

use super::Limits;
use crate::api::ApiError;

/// Which pool a request is counted in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Class {
    /// The API, the web UI, sign-in and OIDC.
    General,
    /// The runner protocol.
    Runner,
    /// Forge webhooks.
    Webhook,
    /// Blob transfers, the git proxy and health checks: no pool, no
    /// deadline.
    Exempt,
}

/// The runner protocol's path prefix (lib.rs, `router`).
pub(super) const RUNNER_SERVICE: &str = "/hod.runner.v1.RunnerService/";

/// The forges whose webhooks have a route of their own (api.rs).
const WEBHOOK_FORGES: &[&str] = &["forgejo", "github", "gitlab"];

/// The class of a request for `path`.
pub(crate) fn classify(method: &Method, path: &str) -> Class {
    if path.starts_with(RUNNER_SERVICE) {
        return Class::Runner;
    }
    if path.starts_with("/blobs/")
        || path.starts_with("/git/")
        || path == "/healthz"
        || path == "/readyz"
    {
        return Class::Exempt;
    }
    if method == Method::POST && is_webhook(path) {
        return Class::Webhook;
    }
    Class::General
}

/// Whether `path` is `/api/v1/orgs/{org}/webhooks/{forge}`.
pub(super) fn is_webhook(path: &str) -> bool {
    let Some(rest) = path.strip_prefix(hod_api::PREFIX) else {
        return false;
    };
    let mut parts = rest.split('/');
    matches!(
        (parts.next(), parts.next(), parts.next(), parts.next(), parts.next(), parts.next()),
        (Some(""), Some("orgs"), Some(org), Some("webhooks"), Some(forge), None)
            if !org.is_empty() && WEBHOOK_FORGES.contains(&forge)
    )
}

/// One pool: its slots and its deadline.
struct Pool {
    slots: Arc<Semaphore>,
    deadline: Option<Duration>,
    /// Logs of a full pool.
    full: super::Throttle,
    /// Logs of a deadline passed.
    late: super::Throttle,
}

impl Pool {
    fn new(size: usize, deadline: Option<Duration>) -> Self {
        Pool {
            slots: Arc::new(Semaphore::new(size)),
            deadline,
            full: super::Throttle::default(),
            late: super::Throttle::default(),
        }
    }
}

/// The three pools, and the body timeout.
pub(crate) struct Pools {
    general: Pool,
    runner: Pool,
    webhook: Pool,
    body_idle: Duration,
}

impl Pools {
    /// The pools for `limits`.
    pub(crate) fn new(limits: &Limits) -> Self {
        Pools {
            general: Pool::new(limits.max_requests, Some(limits.request_timeout)),
            runner: Pool::new(limits.max_runner_requests, None),
            webhook: Pool::new(limits.max_webhook_requests, Some(limits.request_timeout)),
            body_idle: limits.body_idle,
        }
    }

    fn pool(&self, class: Class) -> Option<&Pool> {
        match class {
            Class::General => Some(&self.general),
            Class::Runner => Some(&self.runner),
            Class::Webhook => Some(&self.webhook),
            Class::Exempt => None,
        }
    }
}

/// The middleware: times out quiet request bodies, then counts the
/// request in its pool and holds it to the pool's deadline.
pub(crate) async fn layer(State(pools): State<Arc<Pools>>, req: Request, next: Next) -> Response {
    let class = classify(req.method(), req.uri().path());
    let idle = pools.body_idle;
    let req = req.map(|body| Body::new(QuietBody::new(body, idle)));
    let Some(pool) = pools.pool(class) else {
        return next.run(req).await;
    };
    let Ok(_slot) = pool.slots.clone().try_acquire_owned() else {
        if pool.full.ready() {
            tracing::warn!(?class, "too many requests in flight: answering 503");
        }
        return ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "the server is busy; try again shortly",
        )
        .with_code("overloaded")
        .with_retry_after(1)
        .into_response();
    };
    let Some(deadline) = pool.deadline else {
        return next.run(req).await;
    };
    match tokio::time::timeout(deadline, next.run(req)).await {
        Ok(res) => res,
        Err(_) => {
            if pool.late.ready() {
                tracing::warn!(?class, ?deadline, "request timed out: answering 503");
            }
            ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                format!("the request took longer than {} s", deadline.as_secs_f64()),
            )
            .with_code("timeout")
            .into_response()
        }
    }
}

/// A request body that fails once it goes `idle` without a frame while
/// it is read. tower-http's `TimeoutBody` does the same but hides the
/// body's size and end, which this passes on.
pub(crate) struct QuietBody {
    body: Body,
    idle: Duration,
    /// Runs while a read waits; reset by every frame.
    timer: Option<Pin<Box<Sleep>>>,
}

impl QuietBody {
    pub(crate) fn new(body: Body, idle: Duration) -> Self {
        QuietBody {
            body,
            idle,
            timer: None,
        }
    }
}

impl http_body::Body for QuietBody {
    type Data = bytes::Bytes;
    type Error = axum::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<http_body::Frame<Self::Data>, Self::Error>>> {
        let this = &mut *self;
        if let Poll::Ready(frame) = Pin::new(&mut this.body).poll_frame(cx) {
            this.timer = None;
            return Poll::Ready(frame);
        }
        let idle = this.idle;
        let timer = this
            .timer
            .get_or_insert_with(|| Box::pin(tokio::time::sleep(idle)));
        match timer.as_mut().poll(cx) {
            Poll::Ready(()) => Poll::Ready(Some(Err(axum::Error::new(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "the request body went quiet",
            ))))),
            Poll::Pending => Poll::Pending,
        }
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }

    fn size_hint(&self) -> http_body::SizeHint {
        self.body.size_hint()
    }
}
