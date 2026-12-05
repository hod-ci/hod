//! Connection and request limits (design/public-exposure.md, sections 2
//! and 3): the server protects itself without a proxy in front.
//!
//! - conn.rs: a connection cap, deadlines for a connection's first bytes,
//!   for idleness and for stalled writes, and hyper's HTTP/1 and HTTP/2
//!   settings.
//! - request.rs: requests in flight, in three pools, each request's
//!   deadline, and how long a body may go quiet.
//! - rate.rs: how many requests a client may send a minute (section 4).
//! - streams.rs: how many event, log and rows streams may be open
//!   (section 5).

pub(crate) mod conn;
pub mod rate;
pub(crate) mod request;
pub(crate) mod streams;

#[cfg(test)]
mod tests;

use std::time::Duration;

/// The server's limits. The ones operators can set come from the config;
/// the rest are documented constants, fields here so tests can shrink
/// them.
#[derive(Debug, Clone)]
pub struct Limits {
    /// Open connections, TLS handshakes included (`HOD_MAX_CONNECTIONS`).
    pub max_connections: usize,
    /// How long a TLS handshake may take.
    pub tls_handshake: Duration,
    /// From accept (after TLS) until the protocol is known: the bytes
    /// stop matching the HTTP/2 preface, or all of it came.
    pub first_bytes: Duration,
    /// How long an HTTP/1 request head may take to arrive, also from the
    /// end of the last response: so it is HTTP/1's idle timeout too.
    pub header_read: Duration,
    /// How long a connection with nothing in flight stays open (HTTP/2 in
    /// practice: HTTP/1 hits `header_read` first).
    pub idle: Duration,
    /// How often an HTTP/2 connection is pinged.
    pub h2_ping_interval: Duration,
    /// How long a ping may go unanswered before the connection closes.
    pub h2_ping_timeout: Duration,
    /// Concurrent streams per HTTP/2 connection.
    pub h2_max_streams: u32,
    /// How long a write may make no progress before the connection
    /// closes.
    pub write_stall: Duration,
    /// How long an ordinary request may take to answer
    /// (`HOD_REQUEST_TIMEOUT`).
    pub request_timeout: Duration,
    /// Requests in flight for the API, UI, auth and OIDC
    /// (`HOD_MAX_REQUESTS`).
    pub max_requests: usize,
    /// Requests in flight for the runner protocol
    /// (`HOD_MAX_RUNNER_REQUESTS`).
    pub max_runner_requests: usize,
    /// Requests in flight for forge webhooks (`HOD_MAX_WEBHOOK_REQUESTS`).
    pub max_webhook_requests: usize,
    /// How long a request body may go without a frame.
    pub body_idle: Duration,
    /// Requests a minute per client (`HOD_RATE_LIMIT_*`).
    pub rate: rate::RateLimits,
    /// Open event, log and rows streams on this server
    /// (`HOD_MAX_STREAMS`); 0 for no cap.
    pub max_streams: usize,
    /// The same for one user, or the admin token
    /// (`HOD_MAX_STREAMS_PER_USER`); 0 for no cap.
    pub max_streams_per_user: usize,
    /// The same for anonymous callers from one address
    /// (`HOD_MAX_STREAMS_PER_ADDRESS`); 0 for no cap.
    pub max_streams_per_address: usize,
}

/// `HOD_MAX_CONNECTIONS`'s default.
pub const DEFAULT_MAX_CONNECTIONS: usize = 4096;
/// `HOD_REQUEST_TIMEOUT`'s default.
pub const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// `HOD_MAX_REQUESTS`'s default.
pub const DEFAULT_MAX_REQUESTS: usize = 256;
/// `HOD_MAX_RUNNER_REQUESTS`'s default.
pub const DEFAULT_MAX_RUNNER_REQUESTS: usize = 512;
/// `HOD_MAX_WEBHOOK_REQUESTS`'s default.
pub const DEFAULT_MAX_WEBHOOK_REQUESTS: usize = 64;
/// `HOD_MAX_STREAMS`'s default.
pub const DEFAULT_MAX_STREAMS: usize = 1024;
/// `HOD_MAX_STREAMS_PER_USER`'s default.
pub const DEFAULT_MAX_STREAMS_PER_USER: usize = 64;
/// `HOD_MAX_STREAMS_PER_ADDRESS`'s default.
pub const DEFAULT_MAX_STREAMS_PER_ADDRESS: usize = 32;

/// An HTTP/2 connection's header list: hyper's default, set explicitly.
pub(crate) const H2_MAX_HEADER_LIST: u32 = 16 << 10;
/// Streams a client may reset before the server accepts them: h2's
/// default (CVE-2023-44487, Rapid Reset).
pub(crate) const H2_MAX_PENDING_RESETS: usize = 20;
/// Streams the server may reset for a client's errors: hyper's default.
pub(crate) const H2_MAX_LOCAL_RESETS: usize = 1024;
/// The runner protocol's largest message and body: connectrpc's default,
/// set explicitly.
pub(crate) const RUNNER_MAX_MESSAGE: usize = 4 << 20;
/// File descriptors kept for everything but connections: the database
/// pool, blob files, the forge clients.
const RESERVED_FDS: usize = 256;
/// How often each kind of rejection (a full cap or pool, a deadline) is
/// logged: a flood must not become a flood of log lines.
const WARNING_EVERY: Duration = Duration::from_secs(60);

/// Lets a warning through at most once a [`WARNING_EVERY`].
#[derive(Default)]
pub(crate) struct Throttle(std::sync::Mutex<Option<tokio::time::Instant>>);

impl Throttle {
    /// Whether to log now; if so, the next one waits.
    pub(crate) fn ready(&self) -> bool {
        let now = tokio::time::Instant::now();
        let mut last = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if last.is_none_or(|at| now.duration_since(at) >= WARNING_EVERY) {
            *last = Some(now);
            return true;
        }
        false
    }
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            max_connections: DEFAULT_MAX_CONNECTIONS,
            tls_handshake: Duration::from_secs(10),
            first_bytes: Duration::from_secs(30),
            header_read: Duration::from_secs(30),
            idle: Duration::from_secs(60),
            h2_ping_interval: Duration::from_secs(30),
            h2_ping_timeout: Duration::from_secs(20),
            h2_max_streams: 100,
            write_stall: Duration::from_secs(60),
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
            max_requests: DEFAULT_MAX_REQUESTS,
            max_runner_requests: DEFAULT_MAX_RUNNER_REQUESTS,
            max_webhook_requests: DEFAULT_MAX_WEBHOOK_REQUESTS,
            body_idle: Duration::from_secs(30),
            rate: rate::RateLimits::default(),
            max_streams: DEFAULT_MAX_STREAMS,
            max_streams_per_user: DEFAULT_MAX_STREAMS_PER_USER,
            max_streams_per_address: DEFAULT_MAX_STREAMS_PER_ADDRESS,
        }
    }
}

/// Raises the soft limit on open files to the hard one, as Go does, and
/// returns how many connections fit under it: `want`, or fewer (with a
/// warning) when the hard limit is too low.
pub(crate) fn raise_nofile(want: usize) -> usize {
    use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};
    // `None` is unlimited.
    let mut lim = getrlimit(Resource::Nofile);
    let below_hard = match (lim.current, lim.maximum) {
        (Some(soft), Some(hard)) => soft < hard,
        (Some(_), None) => true,
        (None, _) => false,
    };
    if below_hard {
        let raised = Rlimit {
            current: lim.maximum,
            maximum: lim.maximum,
        };
        // An unlimited hard limit (macOS; Linux caps it at nr_open) is
        // refused as the soft one, and the old soft limit stays.
        match setrlimit(Resource::Nofile, raised) {
            Ok(()) => lim.current = lim.maximum,
            Err(e) => tracing::debug!(error = %e, "raising the open-file limit"),
        }
    }
    let open = lim
        .current
        .map_or(usize::MAX, |c| usize::try_from(c).unwrap_or(usize::MAX));
    let fit = open.saturating_sub(RESERVED_FDS).max(1);
    if want > fit {
        tracing::warn!(
            max_connections = want,
            open_files = open,
            serving = fit,
            "the open-file limit is too low for HOD_MAX_CONNECTIONS: serving fewer connections \
             (raise the limit, such as with `ulimit -n` or the container's nofile)"
        );
        return fit;
    }
    want
}
