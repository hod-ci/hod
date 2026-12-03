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
//! ([`charge_caller`]) and by the git proxy. Credentials that fail, and
//! requests whose credentials nothing checked, count against their
//! address in a bucket of their own ([`Limit::Unchecked`]) that is looked
//! at before credentials are, so a flood of made-up tokens is refused
//! without lookups.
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
    pub(crate) fn of(principal: Principal) -> Option<Key> {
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

    pub(super) fn shard(&self, key: &Key) -> std::sync::MutexGuard<'_, HashMap<Key, u64>> {
        let i = usize::try_from(self.hasher.hash_one(key) % SHARDS as u64).unwrap_or(0);
        self.shards[i].lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The latest a key's arrival time may be: an empty bucket. One
    /// further ahead was stored before the wall clock stepped back, and is
    /// read as this, so a clock correction never locks a client out.
    fn latest(&self, now: u64) -> u64 {
        now + self.tolerance + self.interval
    }

    /// Counts a request of `key`: `Ok` if it may go on, else how long
    /// until one more is allowed.
    pub(crate) fn check(&self, key: &Key) -> Result<(), Duration> {
        if self.interval == 0 {
            return Ok(());
        }
        let now = self.now();
        let mut map = self.shard(key);
        let tat = self.tat(&map, key, now);
        let allowed_at = tat.saturating_sub(self.tolerance);
        if now < allowed_at {
            return Err(Duration::from_nanos(allowed_at - now));
        }
        map.insert(*key, tat + self.interval);
        Ok(())
    }

    /// How long until `key` may send a request, without counting one:
    /// `Ok` if it may now.
    pub(crate) fn peek(&self, key: &Key) -> Result<(), Duration> {
        if self.interval == 0 {
            return Ok(());
        }
        let now = self.now();
        let map = self.shard(key);
        let allowed_at = self.tat(&map, key, now).saturating_sub(self.tolerance);
        match allowed_at.checked_sub(now) {
            Some(wait) if wait > 0 => Err(Duration::from_nanos(wait)),
            _ => Ok(()),
        }
    }

    /// `key`'s arrival time, between now (a full bucket) and
    /// [`Gcra::latest`].
    fn tat(&self, map: &HashMap<Key, u64>, key: &Key, now: u64) -> u64 {
        map.get(key)
            .copied()
            .unwrap_or(now)
            .clamp(now, self.latest(now))
    }

    /// Forgets keys whose bucket is full again, and ones left ahead by a
    /// clock that stepped back.
    pub(crate) fn sweep(&self) {
        let now = self.now();
        for shard in &self.shards {
            let mut map = shard.lock().unwrap_or_else(|e| e.into_inner());
            map.retain(|_, tat| *tat > now && *tat <= self.latest(now));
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

/// Which limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Limit {
    SignIn,
    Anonymous,
    Caller,
    Git,
    /// Requests whose credentials failed, or that nothing checked, per
    /// address: the anonymous limit's size, in a bucket of its own. It is
    /// looked at before credentials are, so once it runs out a flood of
    /// made-up tokens costs no lookups, and signed-in neighbours behind
    /// the same address aren't stopped by anonymous traffic.
    Unchecked,
}

/// Every limit, for the sweep.
const LIMITS: [Limit; 5] = [
    Limit::SignIn,
    Limit::Anonymous,
    Limit::Caller,
    Limit::Git,
    Limit::Unchecked,
];

/// The server's limiters.
pub struct Rates {
    sign_in: Gcra,
    anonymous: Gcra,
    caller: Gcra,
    git: Gcra,
    unchecked: Gcra,
    /// Logs of refusals, one a minute per limit.
    logged: [Throttle; 5],
}

impl Rates {
    /// The limiters for `limits`, on `clock`.
    pub fn new(limits: RateLimits, clock: &hod_store::Clock) -> Self {
        Rates {
            sign_in: Gcra::new(limits.sign_in, clock.clone()),
            anonymous: Gcra::new(limits.anonymous, clock.clone()),
            caller: Gcra::new(limits.caller, clock.clone()),
            git: Gcra::new(limits.git, clock.clone()),
            unchecked: Gcra::new(limits.anonymous, clock.clone()),
            logged: Default::default(),
        }
    }

    pub(crate) fn gcra(&self, limit: Limit) -> &Gcra {
        match limit {
            Limit::SignIn => &self.sign_in,
            Limit::Anonymous => &self.anonymous,
            Limit::Caller => &self.caller,
            Limit::Git => &self.git,
            Limit::Unchecked => &self.unchecked,
        }
    }

    /// Counts a request of `key` against `limit`: `Ok`, or the wait in
    /// whole seconds (at least 1), logged at most once a minute.
    pub(crate) fn check(&self, limit: Limit, key: &Key) -> Result<(), u32> {
        self.refusal(limit, key, self.gcra(limit).check(key))
    }

    /// Whether `key` would be refused by `limit`, without counting a
    /// request: `Ok`, or the wait as [`Rates::check`] gives it.
    pub(crate) fn peek(&self, limit: Limit, key: &Key) -> Result<(), u32> {
        self.refusal(limit, key, self.gcra(limit).peek(key))
    }

    /// A limiter's answer in whole seconds, logged.
    fn refusal(&self, limit: Limit, key: &Key, answer: Result<(), Duration>) -> Result<(), u32> {
        let Err(wait) = answer else {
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

    /// [`Rates::peek`] for the address `ip`, as an API answer; an unknown
    /// address is never refused.
    pub(crate) fn peek_ip(&self, limit: Limit, ip: Option<IpAddr>) -> Result<(), ApiError> {
        match ip {
            Some(ip) => self.peek(limit, &Key::ip(ip)).map_err(refused),
            None => Ok(()),
        }
    }

    /// Forgets every key whose bucket is full again.
    pub(crate) fn sweep(&self) {
        for limit in LIMITS {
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
        || path.starts_with("/assets/")
        || path.starts_with(super::request::RUNNER_SERVICE)
        || (method == Method::POST && super::request::is_webhook(path))
    {
        return Class::Exempt;
    }
    if is_git(path) {
        return Class::Git;
    }
    if method == Method::GET && is_login_start(path) {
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

/// Whether `path` is `/login/{provider}`, where a sign-in starts. Its
/// callback is anonymous traffic: refusing it would waste the provider's
/// one-time code, and each sign-in is counted once.
fn is_login_start(path: &str) -> bool {
    path.strip_prefix("/login/")
        .is_some_and(|provider| !provider.is_empty() && !provider.contains('/'))
}

/// Whether `path` is one of the git proxy's routes, which count requests
/// themselves (git/proxy.rs).
fn is_git(path: &str) -> bool {
    let Some(rest) = path.strip_prefix("/git/") else {
        return false;
    };
    matches!(
        rest.split_once('/'),
        Some((job, "info/refs" | "git-upload-pack" | "git-receive-pack")) if !job.is_empty()
    )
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
/// user; failed ones against the address ([`Limit::Unchecked`]), so
/// made-up tokens don't escape the limit.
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
            app.rates.check_ip(Limit::Unchecked, d.ip)?;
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
            // An address whose credentials kept failing is refused before
            // they are looked up again.
            if let Err(e) = app.rates.peek_ip(Limit::Unchecked, ip) {
                return e.into_response();
            }
            let counted = Arc::new(AtomicBool::new(false));
            req.extensions_mut().insert(Deferred {
                ip,
                counted: counted.clone(),
            });
            let res = next.run(req).await;
            if !counted.load(Ordering::Relaxed) {
                // Nothing checked the credentials: count the request
                // against its address, which refuses the next ones once
                // that runs out (the answer itself stands: its work is
                // done).
                let _ = app.rates.check_ip(Limit::Unchecked, ip);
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
