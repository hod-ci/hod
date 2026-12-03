//! Rate limits (design/public-exposure.md, section 4): how many requests
//! a client may send a minute, kept in memory on each server.
//!
//! Each limit is N a minute, and all N may come at once: a bucket of N
//! that fills again at N a minute, kept as GCRA's "theoretical arrival
//! time" per key. A limit of 0 is off.
//!
//! - **sign-in**, per address: starting and finishing a sign-in, signing
//!   a browser in, trading a `hod login` code.
//! - **anonymous**, per address: the web UI, OIDC discovery, and API
//!   requests without credentials or with credentials that fail.
//! - **caller**, per user: API requests with good credentials. A user's
//!   tokens and sessions share one bucket; the admin token has its own.
//! - **git**, per job: git proxy requests with a good job credential.
//!
//! Health checks, blobs (signed URLs), the runner protocol and forge
//! webhooks aren't limited.
//!
//! [`layer`] counts what it can by address. A request with credentials
//! is counted where they are checked: by the [`Caller`] extractor
//! ([`charge_caller`]) and by the git proxy. A request with credentials
//! whose handler never checks them is counted against its address once
//! it is answered, and refused with 429 once that runs out, so a made-up
//! header doesn't escape the limit.
//!
//! [`Caller`]: crate::api::Caller

use std::collections::HashMap;
use std::hash::{BuildHasher, RandomState};
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{Request, State};
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use hod_auth::{Principal, UserId};

use super::Throttle;
use crate::App;
use crate::api::ApiError;
use crate::client_ip::ClientIp;

/// The four limits, in requests a minute; 0 turns one off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RateLimits {
    /// Sign-in requests per address (`HOD_RATE_LIMIT_SIGN_IN`).
    pub sign_in: u32,
    /// Anonymous requests per address (`HOD_RATE_LIMIT_ANONYMOUS`).
    pub anonymous: u32,
    /// Signed-in requests per user (`HOD_RATE_LIMIT_CALLER`).
    pub caller: u32,
    /// Git proxy requests per job (`HOD_RATE_LIMIT_GIT`).
    pub git: u32,
}

impl RateLimits {
    /// Every limit off.
    pub const OFF: RateLimits = RateLimits {
        sign_in: 0,
        anonymous: 0,
        caller: 0,
        git: 0,
    };
}

impl Default for RateLimits {
    fn default() -> Self {
        RateLimits {
            sign_in: 10,
            anonymous: 300,
            caller: 1200,
            git: 120,
        }
    }
}

/// Whose requests a bucket counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Key {
    /// A client's address: IPv4 whole, IPv6 by its /64 (see [`Key::ip`]).
    Ip(IpAddr),
    /// A user, through any of their sessions and tokens.
    User(UserId),
    /// The admin token, and sessions it signed in.
    Admin,
    /// A job, through its job token.
    Job(uuid::Uuid),
}

impl Key {
    /// The key of address `ip`. An IPv6 host usually holds a whole /64, so
    /// a /64 counts as one client; an IPv4-mapped address counts as its
    /// IPv4 address.
    pub(crate) fn ip(ip: IpAddr) -> Key {
        match ip {
            IpAddr::V4(_) => Key::Ip(ip),
            IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
                Some(v4) => Key::Ip(IpAddr::V4(v4)),
                None => {
                    let net = u128::from(v6) & !((1u128 << 64) - 1);
                    Key::Ip(IpAddr::V6(net.into()))
                }
            },
        }
    }

    /// The key of a caller with good credentials, or `None` for an
    /// anonymous one, who is counted by address.
    fn of(principal: Principal) -> Option<Key> {
        match principal {
            Principal::Anonymous => None,
            Principal::ServerAdmin => Some(Key::Admin),
            Principal::User(u) | Principal::Token { user: u, .. } => Some(Key::User(u)),
        }
    }
}

/// Shards of a limiter's map, so requests rarely wait on one lock.
const SHARDS: usize = 16;

/// One limit: N a minute per key (GCRA).
pub(crate) struct Gcra {
    /// Nanoseconds between two requests at the steady rate (60 s / N);
    /// 0 when the limit is off.
    interval: u64,
    /// How far ahead of now a key's arrival time may run: N - 1
    /// intervals, so N requests may come at once.
    tolerance: u64,
    /// For each key, when its bucket is full again (GCRA's "theoretical
    /// arrival time"), in nanoseconds since the epoch. A key whose time
    /// has passed is the same as one that isn't there.
    shards: [Mutex<HashMap<Key, u64>>; SHARDS],
    hasher: RandomState,
    clock: hod_store::Clock,
}

impl Gcra {
    /// A limiter of `per_minute` requests a minute per key, on `clock`.
    pub(crate) fn new(per_minute: u32, clock: hod_store::Clock) -> Self {
        let interval = match per_minute {
            0 => 0,
            n => 60_000_000_000 / u64::from(n),
        };
        Gcra {
            interval,
            tolerance: interval * u64::from(per_minute.saturating_sub(1)),
            shards: std::array::from_fn(|_| Mutex::default()),
            hasher: RandomState::new(),
            clock,
        }
    }

    /// The time now, in nanoseconds since the epoch.
    fn now(&self) -> u64 {
        let ns = self.clock.now().unix_timestamp_nanos();
        u64::try_from(ns).unwrap_or(0)
    }

    fn shard(&self, key: &Key) -> std::sync::MutexGuard<'_, HashMap<Key, u64>> {
        let i = usize::try_from(self.hasher.hash_one(key) % SHARDS as u64).unwrap_or(0);
        self.shards[i].lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Counts a request of `key`: `Ok` if it may go on, else how long
    /// until one more is allowed.
    pub(crate) fn check(&self, key: &Key) -> Result<(), Duration> {
        if self.interval == 0 {
            return Ok(());
        }
        let now = self.now();
        let mut map = self.shard(key);
        let tat = map.get(key).copied().unwrap_or(now).max(now);
        let allowed_at = tat.saturating_sub(self.tolerance);
        if now < allowed_at {
            return Err(Duration::from_nanos(allowed_at - now));
        }
        map.insert(*key, tat + self.interval);
        Ok(())
    }

    /// Forgets keys whose bucket is full again.
    pub(crate) fn sweep(&self) {
        let now = self.now();
        for shard in &self.shards {
            let mut map = shard.lock().unwrap_or_else(|e| e.into_inner());
            map.retain(|_, tat| *tat > now);
            if map.capacity() > 2 * map.len().max(64) {
                map.shrink_to_fit();
            }
        }
    }

    /// How many keys are held.
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.shards
            .iter()
            .map(|s| s.lock().unwrap_or_else(|e| e.into_inner()).len())
            .sum()
    }
}

/// Which of the four limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Limit {
    SignIn,
    Anonymous,
    Caller,
    Git,
}

/// The server's four limiters.
pub struct Rates {
    sign_in: Gcra,
    anonymous: Gcra,
    caller: Gcra,
    git: Gcra,
    /// Logs of refusals, one a minute per limit.
    logged: [Throttle; 4],
}

impl Rates {
    /// The limiters for `limits`, on `clock`.
    pub fn new(limits: RateLimits, clock: &hod_store::Clock) -> Self {
        Rates {
            sign_in: Gcra::new(limits.sign_in, clock.clone()),
            anonymous: Gcra::new(limits.anonymous, clock.clone()),
            caller: Gcra::new(limits.caller, clock.clone()),
            git: Gcra::new(limits.git, clock.clone()),
            logged: Default::default(),
        }
    }

    pub(crate) fn gcra(&self, limit: Limit) -> &Gcra {
        match limit {
            Limit::SignIn => &self.sign_in,
            Limit::Anonymous => &self.anonymous,
            Limit::Caller => &self.caller,
            Limit::Git => &self.git,
        }
    }

    /// Counts a request of `key` against `limit`: `Ok`, or the wait in
    /// whole seconds (at least 1), logged at most once a minute.
    pub(crate) fn check(&self, limit: Limit, key: &Key) -> Result<(), u32> {
        let wait = self.gcra(limit).check(key).err();
        let Some(wait) = wait else {
            return Ok(());
        };
        let seconds = u32::try_from(wait.as_secs() + u64::from(wait.subsec_nanos() > 0))
            .unwrap_or(u32::MAX)
            .max(1);
        if self.logged[limit as usize].ready() {
            tracing::warn!(
                ?limit,
                ?key,
                retry_after = seconds,
                "rate limited: answering 429"
            );
        }
        Err(seconds)
    }

    /// [`Rates::check`] as an API answer: a 429 when refused.
    pub(crate) fn check_api(&self, limit: Limit, key: &Key) -> Result<(), ApiError> {
        self.check(limit, key).map_err(refused)
    }

    /// Counts a request from `ip` against `limit`; an unknown address (a
    /// request that didn't come through a listener) isn't counted.
    pub(crate) fn check_ip(&self, limit: Limit, ip: Option<IpAddr>) -> Result<(), ApiError> {
        match ip {
            Some(ip) => self.check_api(limit, &Key::ip(ip)),
            None => Ok(()),
        }
    }

    /// Forgets every key whose bucket is full again.
    pub(crate) fn sweep(&self) {
        for limit in [Limit::SignIn, Limit::Anonymous, Limit::Caller, Limit::Git] {
            self.gcra(limit).sweep();
        }
    }
}

/// The 429 for a request refused for `seconds`.
pub(crate) fn refused(seconds: u32) -> ApiError {
    ApiError::new(
        StatusCode::TOO_MANY_REQUESTS,
        format!("too many requests; try again in {seconds} s"),
    )
    .with_code("rate_limited")
    .with_retry_after(seconds)
}

/// How often [`sweep`] forgets idle keys.
const SWEEP_EVERY: Duration = Duration::from_secs(60);

/// Forgets idle keys every minute, for as long as the server runs: memory
/// holds only the clients of about the last minute.
pub(crate) async fn sweep(app: Arc<App>) {
    loop {
        app.clock.sleep(SWEEP_EVERY).await;
        app.rates.sweep();
    }
}

/// How a request is counted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Class {
    /// Against its address's sign-in limit.
    SignIn,
    /// Against its address's anonymous limit.
    Ip,
    /// The API: by user once its credentials are checked, or by address
    /// when it has none.
    Caller,
    /// The git proxy, which counts by job itself.
    Git,
    /// Not counted.
    Exempt,
}

/// The class of a request for `path`.
pub(crate) fn classify(method: &Method, path: &str) -> Class {
    if path == "/healthz"
        || path == "/readyz"
        || path.starts_with("/blobs/")
        || path.starts_with(super::request::RUNNER_SERVICE)
        || (method == Method::POST && super::request::is_webhook(path))
    {
        return Class::Exempt;
    }
    if path.starts_with("/git/") {
        return Class::Git;
    }
    if method == Method::GET && is_login(path) {
        return Class::SignIn;
    }
    if let Some(rest) = path.strip_prefix(hod_api::PREFIX) {
        if method == Method::POST && matches!(rest, "/sessions" | "/tokens/exchange") {
            return Class::SignIn;
        }
        if rest.starts_with('/') && rest != "/openapi.json" {
            return Class::Caller;
        }
    }
    Class::Ip
}

/// Whether `path` is `/login/{provider}` or `/login/{provider}/callback`.
fn is_login(path: &str) -> bool {
    let Some(rest) = path.strip_prefix("/login/") else {
        return false;
    };
    match rest.split_once('/') {
        None => !rest.is_empty(),
        Some((provider, "callback")) => !provider.is_empty(),
        Some(_) => false,
    }
}

/// Whether a request carries credentials: a bearer token or the session
/// cookie.
fn has_credentials(app: &App, headers: &HeaderMap) -> bool {
    headers.contains_key(header::AUTHORIZATION)
        || crate::auth::cookie(headers, &crate::auth::session_cookie_name(&app.public_url))
            .is_some()
}

/// A request with credentials, to be counted where they are checked.
#[derive(Clone)]
pub(crate) struct Deferred {
    ip: Option<IpAddr>,
    counted: Arc<AtomicBool>,
}

/// Counts an API request against its caller, once, when [`layer`] left
/// it to the [`Caller`](crate::api::Caller) extractor: `checked` is what
/// checking its credentials gave. Good credentials count against the
/// user; failed ones against the address, so made-up tokens don't escape
/// the limit.
pub(crate) fn charge_caller<T>(
    app: &App,
    deferred: Option<&Deferred>,
    checked: Result<T, ApiError>,
    principal: impl FnOnce(&T) -> Principal,
) -> Result<T, ApiError> {
    let Some(d) = deferred else {
        return checked;
    };
    if d.counted.swap(true, Ordering::Relaxed) {
        return checked;
    }
    match checked {
        Ok(caller) => {
            match Key::of(principal(&caller)) {
                Some(key) => app.rates.check_api(Limit::Caller, &key)?,
                None => app.rates.check_ip(Limit::Anonymous, d.ip)?,
            }
            Ok(caller)
        }
        Err(e) => {
            app.rates.check_ip(Limit::Anonymous, d.ip)?;
            Err(e)
        }
    }
}

/// The middleware: counts sign-ins and anonymous requests by address, and
/// leaves requests with credentials to whoever checks them.
pub(crate) async fn layer(State(app): State<Arc<App>>, mut req: Request, next: Next) -> Response {
    let ip = req.extensions().get::<ClientIp>().map(|c| c.0);
    let limit = match classify(req.method(), req.uri().path()) {
        Class::SignIn => Limit::SignIn,
        Class::Ip => Limit::Anonymous,
        Class::Caller if !has_credentials(&app, req.headers()) => Limit::Anonymous,
        Class::Caller => {
            let counted = Arc::new(AtomicBool::new(false));
            req.extensions_mut().insert(Deferred {
                ip,
                counted: counted.clone(),
            });
            let res = next.run(req).await;
            if !counted.load(Ordering::Relaxed) {
                // Nothing checked the credentials: count the request
                // against its address now, and once that runs out, answer
                // 429 instead.
                if let Err(e) = app.rates.check_ip(Limit::Anonymous, ip) {
                    return e.into_response();
                }
            }
            return res;
        }
        Class::Git | Class::Exempt => return next.run(req).await,
    };
    if let Err(e) = app.rates.check_ip(limit, ip) {
        return e.into_response();
    }
    next.run(req).await
}
