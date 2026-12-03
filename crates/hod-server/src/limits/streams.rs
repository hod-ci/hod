//! Stream caps (design/public-exposure.md, section 5): how many event,
//! log and rows streams may be open at once on this server, per user (a
//! user's sessions and tokens together; the admin token is one key), per
//! address for anonymous callers, and in all. A cap of 0 is off.
//!
//! [`StreamCaps::take`] hands out a [`StreamPermit`] that the stream's
//! [`StreamEnd`](crate::stream_gate::StreamEnd) holds, so a stream gives
//! its place back however it ends. Past a cap the stream is refused with
//! a 429; open streams are never closed to make room.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};

use axum::http::StatusCode;
use hod_auth::Principal;

use super::Throttle;
use super::rate::Key;
use crate::api::ApiError;

/// How long a refused client is told to wait, in seconds.
pub(crate) const RETRY_AFTER: u32 = 5;

/// Which cap refused a stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Cap {
    User,
    Address,
    Total,
}

/// Open streams, and the caps on them.
pub(crate) struct StreamCaps {
    per_user: usize,
    per_address: usize,
    total: usize,
    /// Streams open in all, and per key with any open.
    open: Mutex<(usize, HashMap<Key, usize>)>,
    /// Logs of refusals, one a minute per cap.
    logged: [Throttle; 3],
}

impl StreamCaps {
    /// Caps of `per_user`, `per_address` and `total` streams; 0 is off.
    pub(crate) fn new(per_user: usize, per_address: usize, total: usize) -> Arc<Self> {
        Arc::new(StreamCaps {
            per_user,
            per_address,
            total,
            open: Mutex::default(),
            logged: Default::default(),
        })
    }

    /// The caps `limits` sets.
    pub(crate) fn of(limits: &super::Limits) -> Arc<Self> {
        Self::new(
            limits.max_streams_per_user,
            limits.max_streams_per_address,
            limits.max_streams,
        )
    }

    /// No caps.
    #[cfg(test)]
    pub(crate) fn off() -> Arc<Self> {
        Self::new(0, 0, 0)
    }

    /// A place for one more stream of `key` (`None`: an anonymous caller
    /// with no known address, counted in the total only), or the 429 if a
    /// cap is full.
    pub(crate) fn take(self: &Arc<Self>, key: Option<Key>) -> Result<StreamPermit, ApiError> {
        let full = {
            let mut open = self.open.lock().unwrap_or_else(|e| e.into_inner());
            let (total, keys) = &mut *open;
            let mine = key
                .as_ref()
                .map_or(0, |k| keys.get(k).copied().unwrap_or(0));
            let (cap, which) = match key {
                Some(Key::Ip(_)) => (self.per_address, Cap::Address),
                _ => (self.per_user, Cap::User),
            };
            if key.is_some() && cap > 0 && mine >= cap {
                Some(which)
            } else if self.total > 0 && *total >= self.total {
                Some(Cap::Total)
            } else {
                *total += 1;
                if let Some(k) = key {
                    *keys.entry(k).or_default() += 1;
                }
                None
            }
        };
        match full {
            None => Ok(StreamPermit {
                caps: self.clone(),
                key,
            }),
            Some(cap) => {
                if self.logged[cap as usize].ready() {
                    tracing::warn!(?cap, ?key, "too many open streams: answering 429");
                }
                Err(too_many_streams(cap))
            }
        }
    }

    /// Streams open in all, and keys with any open.
    #[cfg(test)]
    pub(crate) fn open(&self) -> (usize, usize) {
        let open = self.open.lock().unwrap_or_else(|e| e.into_inner());
        (open.0, open.1.len())
    }
}

/// One open stream's place; given back when dropped.
pub(crate) struct StreamPermit {
    caps: Arc<StreamCaps>,
    key: Option<Key>,
}

impl std::fmt::Debug for StreamPermit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StreamPermit")
            .field("key", &self.key)
            .finish()
    }
}

impl Drop for StreamPermit {
    fn drop(&mut self) {
        let mut open = self.caps.open.lock().unwrap_or_else(|e| e.into_inner());
        let (total, keys) = &mut *open;
        *total = total.saturating_sub(1);
        if let Some(k) = &self.key
            && let Some(n) = keys.get_mut(k)
        {
            *n -= 1;
            if *n == 0 {
                keys.remove(k);
            }
        }
    }
}

/// The key a stream of `principal` from `ip` counts against: the user
/// (or the admin token), or for an anonymous caller its address.
pub(crate) fn key(principal: Principal, ip: Option<IpAddr>) -> Option<Key> {
    Key::of(principal).or_else(|| ip.map(Key::ip))
}

/// The 429 for a stream refused by `cap`.
fn too_many_streams(cap: Cap) -> ApiError {
    let whose = match cap {
        Cap::User => "for this user",
        Cap::Address => "from this address",
        Cap::Total => "on this server",
    };
    ApiError::new(
        StatusCode::TOO_MANY_REQUESTS,
        format!("too many open streams {whose}; close one or try again in {RETRY_AFTER} s"),
    )
    .with_code("too_many_streams")
    .with_retry_after(RETRY_AFTER)
}

#[cfg(test)]
mod tests {
    use axum::response::IntoResponse;
    use hod_auth::UserId;

    use super::*;

    fn user(n: u128) -> Key {
        Key::User(UserId::from_uuid(uuid::Uuid::from_u128(n)))
    }

    fn ip(s: &str) -> Key {
        Key::ip(s.parse().unwrap())
    }

    #[test]
    fn a_users_cap_counts_all_their_streams() {
        let caps = StreamCaps::new(2, 0, 0);
        let (a, b) = (
            caps.take(Some(user(1))).unwrap(),
            caps.take(Some(user(1))).unwrap(),
        );
        let e = caps.take(Some(user(1))).unwrap_err();
        assert!(format!("{e:?}").contains("for this user"), "{e:?}");
        // Another user, the admin token and an address aren't affected.
        let _other = caps.take(Some(user(2))).unwrap();
        let _admin = caps.take(Some(Key::Admin)).unwrap();
        let _anon = caps.take(Some(ip("192.0.2.1"))).unwrap();
        drop(a);
        let _c = caps.take(Some(user(1))).unwrap();
        drop(b);
    }

    #[test]
    fn an_address_cap_counts_by_address_and_ipv6_by_its_64() {
        let caps = StreamCaps::new(0, 1, 0);
        let _a = caps.take(Some(ip("2001:db8::1"))).unwrap();
        let e = caps.take(Some(ip("2001:db8::2"))).unwrap_err();
        assert!(format!("{e:?}").contains("from this address"), "{e:?}");
        let _b = caps.take(Some(ip("2001:db8:0:1::1"))).unwrap();
        // Users aren't held to the address cap.
        let _u = caps.take(Some(user(1))).unwrap();
        let _v = caps.take(Some(user(1))).unwrap();
    }

    #[test]
    fn the_total_cap_counts_everyone() {
        let caps = StreamCaps::new(0, 0, 2);
        let _a = caps.take(Some(user(1))).unwrap();
        let b = caps.take(None).unwrap();
        let e = caps.take(Some(user(2))).unwrap_err();
        assert!(format!("{e:?}").contains("on this server"), "{e:?}");
        drop(b);
        let _c = caps.take(Some(user(2))).unwrap();
    }

    #[test]
    fn zero_is_no_cap() {
        let caps = StreamCaps::off();
        let permits: Vec<_> = (0..1000)
            .map(|_| caps.take(Some(user(1))).unwrap())
            .collect();
        assert_eq!(caps.open(), (1000, 1));
        drop(permits);
        assert_eq!(caps.open(), (0, 0));
    }

    #[test]
    fn a_dropped_permit_forgets_an_empty_key() {
        let caps = StreamCaps::new(4, 4, 4);
        let a = caps.take(Some(user(1))).unwrap();
        let b = caps.take(Some(ip("192.0.2.1"))).unwrap();
        assert_eq!(caps.open(), (2, 2));
        drop((a, b));
        assert_eq!(caps.open(), (0, 0));
    }

    #[test]
    fn keys_of_callers() {
        let u = UserId::from_uuid(uuid::Uuid::from_u128(7));
        let addr: IpAddr = "192.0.2.1".parse().unwrap();
        assert_eq!(key(Principal::User(u), Some(addr)), Some(Key::User(u)));
        assert_eq!(key(Principal::ServerAdmin, Some(addr)), Some(Key::Admin));
        assert_eq!(key(Principal::Anonymous, Some(addr)), Some(Key::Ip(addr)));
        assert_eq!(key(Principal::Anonymous, None), None);
    }

    #[test]
    fn a_refusal_is_a_429_with_retry_after() {
        let caps = StreamCaps::new(0, 0, 1);
        let _a = caps.take(None).unwrap();
        let r = caps.take(None).unwrap_err().into_response();
        assert_eq!(r.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(r.headers()["retry-after"], "5");
    }
}
