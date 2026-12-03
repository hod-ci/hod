//! Connection limits (design/public-exposure.md, section 2).
//!
//! [`Guard`] wraps the server's acceptor (TLS or none). It takes a permit
//! from the connection cap before anything else, then hands hyper a
//! [`Guarded`] stream and a [`Tracked`] service, which share the
//! connection's [`ConnState`]:
//!
//! - hyper-util's protocol sniff has no timer (hyperium/hyper#3962), so
//!   [`Guarded`] gives the connection [`Limits::first_bytes`] to send
//!   enough to tell HTTP/1 from HTTP/2;
//! - hyper has no idle timeout for HTTP/2, so [`Guarded`] closes a
//!   connection that has had nothing in flight for [`Limits::idle`]. What
//!   is in flight is [`Tracked`]'s count: a request from its call until
//!   its response body ends, so an event stream keeps its connection;
//! - a write that makes no progress for [`Limits::write_stall`] fails, as
//!   nginx's `send_timeout`.

use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, ready};
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, Response};
use axum_server::accept::Accept;
use futures_util::task::AtomicWaker;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::{Instant, Sleep};

use super::Limits;

/// The HTTP/2 connection preface (RFC 9113, section 3.4), which
/// hyper-util's protocol sniff reads before it knows the protocol.
const H2_PREFACE: &[u8] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";

/// How often a full connection cap is logged.
const CAP_WARNING_EVERY: Duration = Duration::from_secs(60);

/// Sets hyper's HTTP/1 and HTTP/2 limits on the server's connection
/// builder. Without a timer hyper silently drops its default header
/// timeout, so one is set first.
pub(crate) fn configure(
    builder: &mut hyper_util::server::conn::auto::Builder<hyper_util::rt::TokioExecutor>,
    limits: &Limits,
) {
    builder
        .http1()
        .timer(hyper_util::rt::TokioTimer::new())
        .header_read_timeout(limits.header_read);
    builder
        .http2()
        .timer(hyper_util::rt::TokioTimer::new())
        .max_concurrent_streams(limits.h2_max_streams)
        .max_header_list_size(super::H2_MAX_HEADER_LIST)
        .max_pending_accept_reset_streams(super::H2_MAX_PENDING_RESETS)
        .max_local_error_reset_streams(super::H2_MAX_LOCAL_RESETS)
        .keep_alive_interval(limits.h2_ping_interval)
        .keep_alive_timeout(limits.h2_ping_timeout);
}

/// The acceptor that guards every connection: wraps `A`, the TLS acceptor
/// or none.
#[derive(Clone)]
pub(crate) struct Guard<A> {
    inner: A,
    shared: Arc<Shared>,
}

/// What every connection's guard shares.
struct Shared {
    permits: Arc<Semaphore>,
    first_bytes: Duration,
    idle: Duration,
    write_stall: Duration,
    /// When a full cap was last logged.
    warned: Mutex<Option<Instant>>,
}

impl<A> Guard<A> {
    /// Guards `inner` with `limits`, allowing `max_connections` at once.
    pub(crate) fn new(inner: A, limits: &Limits, max_connections: usize) -> Self {
        Guard {
            inner,
            shared: Arc::new(Shared {
                permits: Arc::new(Semaphore::new(max_connections)),
                first_bytes: limits.first_bytes,
                idle: limits.idle,
                write_stall: limits.write_stall,
                warned: Mutex::new(None),
            }),
        }
    }
}

impl Shared {
    /// Logs a full cap, at most once a [`CAP_WARNING_EVERY`].
    fn warn_full(&self) {
        let now = Instant::now();
        let mut warned = self.warned.lock().unwrap_or_else(|e| e.into_inner());
        if warned.is_none_or(|at| now.duration_since(at) >= CAP_WARNING_EVERY) {
            *warned = Some(now);
            tracing::warn!("HOD_MAX_CONNECTIONS reached: closing new connections until some end");
        }
    }
}

impl<A, S> Accept<TcpStream, S> for Guard<A>
where
    A: Accept<TcpStream, S> + Clone + Send + Sync + 'static,
    A::Future: Send + 'static,
    S: Send + 'static,
{
    type Stream = Guarded<A::Stream>;
    type Service = Tracked<A::Service>;
    type Future =
        futures_util::future::BoxFuture<'static, io::Result<(Self::Stream, Self::Service)>>;

    fn accept(&self, stream: TcpStream, service: S) -> Self::Future {
        let shared = self.shared.clone();
        let inner = self.inner.clone();
        Box::pin(async move {
            let Ok(permit) = shared.permits.clone().try_acquire_owned() else {
                shared.warn_full();
                return Err(io::Error::other("too many connections"));
            };
            let (io, service) = inner.accept(stream, service).await?;
            let state = Arc::new(ConnState::new());
            Ok((
                Guarded::new(io, permit, state.clone(), &shared),
                Tracked {
                    inner: service,
                    state,
                },
            ))
        })
    }
}

/// What a connection's stream and service share.
pub(crate) struct ConnState {
    /// Requests in flight: from the service's call until the response
    /// body ends or is dropped.
    in_flight: AtomicUsize,
    /// When the last request in flight ended (or the connection began).
    idle_since: Mutex<Instant>,
    /// The stream's pending read, woken when the connection turns idle so
    /// the idle deadline starts.
    reader: AtomicWaker,
}

impl ConnState {
    fn new() -> Self {
        ConnState {
            in_flight: AtomicUsize::new(0),
            idle_since: Mutex::new(Instant::now()),
            reader: AtomicWaker::new(),
        }
    }

    fn begin(self: &Arc<Self>) -> InFlight {
        self.in_flight.fetch_add(1, Ordering::SeqCst);
        InFlight(self.clone())
    }

    fn idle_since(&self) -> Instant {
        *self.idle_since.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// One request in flight; ends when dropped.
struct InFlight(Arc<ConnState>);

impl Drop for InFlight {
    fn drop(&mut self) {
        let state = &self.0;
        // Set before the count drops, so a reader that sees 0 sees the
        // new time.
        *state.idle_since.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
        if state.in_flight.fetch_sub(1, Ordering::SeqCst) == 1 {
            state.reader.wake();
        }
    }
}

/// Where the protocol sniff stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Sniff {
    /// This many bytes match the HTTP/2 preface so far.
    Matching(usize),
    /// The protocol is known.
    Done,
}

impl Sniff {
    /// The sniff after `bytes` more were read.
    pub(crate) fn feed(self, bytes: &[u8]) -> Sniff {
        let Sniff::Matching(mut n) = self else {
            return Sniff::Done;
        };
        for &b in bytes {
            if H2_PREFACE.get(n) != Some(&b) {
                return Sniff::Done;
            }
            n += 1;
            if n == H2_PREFACE.len() {
                return Sniff::Done;
            }
        }
        Sniff::Matching(n)
    }
}

pin_project_lite::pin_project! {
    /// A guarded connection's stream: holds its slot under the cap, and
    /// fails reads and writes past its deadlines.
    pub(crate) struct Guarded<IO> {
        #[pin]
        io: IO,
        state: Arc<ConnState>,
        sniff: Sniff,
        first_bytes: Option<Pin<Box<Sleep>>>,
        idle: Duration,
        idle_timer: Option<Pin<Box<Sleep>>>,
        write_stall: Duration,
        write_timer: Option<Pin<Box<Sleep>>>,
        permit: OwnedSemaphorePermit,
    }
}

impl<IO> Guarded<IO> {
    fn new(io: IO, permit: OwnedSemaphorePermit, state: Arc<ConnState>, shared: &Shared) -> Self {
        Guarded {
            io,
            state,
            sniff: Sniff::Matching(0),
            first_bytes: Some(Box::pin(tokio::time::sleep(shared.first_bytes))),
            idle: shared.idle,
            idle_timer: None,
            write_stall: shared.write_stall,
            write_timer: None,
            permit,
        }
    }
}

fn timed_out(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, what.to_string())
}

impl<IO: AsyncRead> AsyncRead for Guarded<IO> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.project();
        let before = buf.filled().len();
        if let Poll::Ready(r) = this.io.poll_read(cx, buf) {
            if *this.sniff != Sniff::Done {
                *this.sniff = this.sniff.feed(&buf.filled()[before..]);
                if *this.sniff == Sniff::Done {
                    *this.first_bytes = None;
                }
            }
            return Poll::Ready(r);
        }
        if let Some(first) = this.first_bytes
            && first.as_mut().poll(cx).is_ready()
        {
            return Poll::Ready(Err(timed_out("no request in time")));
        }
        this.state.reader.register(cx.waker());
        if this.state.in_flight.load(Ordering::SeqCst) > 0 {
            return Poll::Pending;
        }
        let deadline = this.state.idle_since() + *this.idle;
        let timer = this
            .idle_timer
            .get_or_insert_with(|| Box::pin(tokio::time::sleep_until(deadline)));
        if timer.deadline() != deadline {
            timer.as_mut().reset(deadline);
        }
        if timer.as_mut().poll(cx).is_ready() {
            return Poll::Ready(Err(timed_out("idle connection")));
        }
        Poll::Pending
    }
}

impl<IO: AsyncWrite> Guarded<IO> {
    /// `poll` (a write, flush or shutdown), failing once it has been
    /// pending for the write stall.
    fn stall<T>(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        poll: impl FnOnce(Pin<&mut IO>, &mut Context<'_>) -> Poll<io::Result<T>>,
    ) -> Poll<io::Result<T>> {
        let this = self.project();
        match poll(this.io, cx) {
            Poll::Ready(r) => {
                *this.write_timer = None;
                Poll::Ready(r)
            }
            Poll::Pending => {
                let stall = *this.write_stall;
                let timer = this
                    .write_timer
                    .get_or_insert_with(|| Box::pin(tokio::time::sleep(stall)));
                ready!(timer.as_mut().poll(cx));
                Poll::Ready(Err(timed_out("the client stopped reading")))
            }
        }
    }
}

impl<IO: AsyncWrite> AsyncWrite for Guarded<IO> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.stall(cx, |io, cx| io.poll_write(cx, buf))
    }

    fn poll_write_vectored(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        self.stall(cx, |io, cx| io.poll_write_vectored(cx, bufs))
    }

    fn is_write_vectored(&self) -> bool {
        self.io.is_write_vectored()
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.stall(cx, |io, cx| io.poll_flush(cx))
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.stall(cx, |io, cx| io.poll_shutdown(cx))
    }
}

/// A connection's service, counting its requests in flight
/// ([`ConnState::in_flight`]).
#[derive(Clone)]
pub(crate) struct Tracked<S> {
    inner: S,
    state: Arc<ConnState>,
}

impl<S, B> tower_service::Service<Request<B>> for Tracked<S>
where
    S: tower_service::Service<Request<B>, Response = Response<Body>>,
    S::Future: Send + 'static,
{
    type Response = Response<Body>;
    type Error = S::Error;
    type Future = Pin<Box<dyn Future<Output = Result<Response<Body>, S::Error>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), S::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, req: Request<B>) -> Self::Future {
        // Held by the future, then by the response body: a request that is
        // cancelled before it answers ends too.
        let in_flight = self.state.begin();
        let answer = self.inner.call(req);
        Box::pin(async move {
            let res = answer.await?;
            Ok(res.map(|body| {
                Body::new(TrackedBody {
                    body,
                    _in_flight: in_flight,
                })
            }))
        })
    }
}

/// A response body that keeps its request in flight until it ends or is
/// dropped.
struct TrackedBody {
    body: Body,
    _in_flight: InFlight,
}

impl http_body::Body for TrackedBody {
    type Data = bytes::Bytes;
    type Error = axum::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<http_body::Frame<Self::Data>, Self::Error>>> {
        Pin::new(&mut self.body).poll_frame(cx)
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }

    fn size_hint(&self) -> http_body::SizeHint {
        self.body.size_hint()
    }
}
