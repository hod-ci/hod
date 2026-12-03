//! When long-lived streams end (event, log and rows streams). A stream's
//! caller is checked once, when it opens, so the stream ends when that
//! check could come out differently: when who may see what in its org
//! changes (a membership, the default project role, a project's
//! visibility), when its session ends (signed out, or past its end), or
//! when the server stops. The client reconnects and is checked again
//! (design/auth.md; ui.md, section 5).
//!
//! Changes are announced on `hod_access` (`hod_store::users`), which
//! every server's `listen()` hands to [`StreamGate::access_changed`] and
//! [`StreamGate::session_ended`]. Ending all of an org's streams on any
//! change is deliberately coarse: changes are rare, and reconnecting is
//! cheap.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use hod_store::OrgId;
use time::OffsetDateTime;
use tokio_util::sync::CancellationToken;

use crate::limits::streams::StreamPermit;

/// A session's token hash.
pub type SessionHash = [u8; 32];

/// The session a stream's caller signed in with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamSession {
    /// Its token's hash.
    pub hash: SessionHash,
    /// When it ends if nothing else uses it: its end, or the idle limit
    /// from now, whichever is sooner. The client's reconnect finds out
    /// whether other requests kept it alive.
    pub ends_at: OffsetDateTime,
}

/// Ends one stream: cancelled when the stream must end, and cancelled
/// when dropped, so the stream's watcher ends with it (also when the
/// stream never started, or its client went away). It holds the stream's
/// place under the stream caps (limits/streams.rs) until then.
#[derive(Debug)]
pub struct StreamEnd {
    token: CancellationToken,
    _place: StreamPermit,
}

impl std::ops::Deref for StreamEnd {
    type Target = CancellationToken;

    fn deref(&self) -> &CancellationToken {
        &self.token
    }
}

impl Drop for StreamEnd {
    fn drop(&mut self) {
        self.token.cancel();
    }
}

/// Per session: the token its streams watch, and how many do.
type Sessions = Mutex<HashMap<SessionHash, (CancellationToken, usize)>>;

/// The tokens that end open streams.
#[derive(Default)]
pub struct StreamGate {
    /// Per org, children of the server's `stopping`. One per org that ever
    /// had a stream here; cancelled ones are replaced.
    orgs: Mutex<HashMap<OrgId, CancellationToken>>,
    sessions: Arc<Sessions>,
}

impl StreamGate {
    /// The token that ends a stream of `org` opened at `now` by
    /// `session`: cancelled when access in the org changes, the session
    /// ends, or `stopping` is. Open it before checking the caller, so a
    /// change made during the check still ends the stream. It holds
    /// `permit` until it ends.
    pub(crate) fn open(
        &self,
        stopping: &CancellationToken,
        org: OrgId,
        session: Option<StreamSession>,
        now: OffsetDateTime,
        permit: StreamPermit,
    ) -> StreamEnd {
        let stream = lock(&self.orgs)
            .entry(org)
            .or_insert_with(|| stopping.child_token())
            .child_token();
        let Some(session) = session else {
            return StreamEnd {
                token: stream,
                _place: permit,
            };
        };
        let ended = {
            let mut sessions = lock(&self.sessions);
            let (token, n) = sessions
                .entry(session.hash)
                .or_insert_with(|| (CancellationToken::new(), 0));
            *n += 1;
            token.clone()
        };
        let left = std::time::Duration::try_from(session.ends_at - now).unwrap_or_default();
        let watch = stream.clone();
        let sessions = self.sessions.clone();
        tokio::spawn(async move {
            tokio::select! {
                () = ended.cancelled() => watch.cancel(),
                () = tokio::time::sleep(left) => watch.cancel(),
                () = watch.cancelled() => {}
            }
            let mut sessions = lock(&sessions);
            if let Some((_, n)) = sessions.get_mut(&session.hash) {
                *n -= 1;
                if *n == 0 {
                    sessions.remove(&session.hash);
                }
            }
        });
        StreamEnd {
            token: stream,
            _place: permit,
        }
    }

    /// Ends the streams of `org` (of every org with `None`, as when
    /// announcements may have been lost).
    pub fn access_changed(&self, org: Option<OrgId>) {
        let mut orgs = lock(&self.orgs);
        match org {
            Some(org) => {
                if let Some(t) = orgs.remove(&org) {
                    t.cancel();
                }
            }
            None => orgs.drain().for_each(|(_, t)| t.cancel()),
        }
    }

    /// Ends the streams of the session whose token hashes to `hash`.
    pub fn session_ended(&self, hash: &[u8]) {
        let Ok(hash) = SessionHash::try_from(hash) else {
            return;
        };
        // Its watchers remove it as they end.
        if let Some((t, _)) = lock(&self.sessions).get(&hash) {
            t.cancel();
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::limits::streams::StreamCaps;

    fn permit() -> StreamPermit {
        StreamCaps::off().take(None).unwrap()
    }

    const SOON: Duration = Duration::from_secs(5);

    fn org() -> OrgId {
        OrgId::for_tests(uuid::Uuid::now_v7())
    }

    fn session(hash: u8, ends_in: Duration) -> StreamSession {
        StreamSession {
            hash: [hash; 32],
            ends_at: OffsetDateTime::now_utc() + ends_in,
        }
    }

    async fn ends(t: &CancellationToken) -> bool {
        tokio::time::timeout(SOON, t.cancelled()).await.is_ok()
    }

    #[tokio::test]
    async fn an_access_change_ends_only_its_orgs_streams() {
        let (gate, stopping) = (StreamGate::default(), CancellationToken::new());
        let (a, b) = (org(), org());
        let now = OffsetDateTime::now_utc();
        let (a1, a2, b1) = (
            gate.open(&stopping, a, None, now, permit()),
            gate.open(&stopping, a, None, now, permit()),
            gate.open(&stopping, b, None, now, permit()),
        );
        gate.access_changed(Some(a));
        assert!(a1.is_cancelled() && a2.is_cancelled());
        assert!(!b1.is_cancelled());
        // A stream opened after the change is fine.
        let a3 = gate.open(&stopping, a, None, now, permit());
        assert!(!a3.is_cancelled());
        // Every org's, when announcements were lost.
        gate.access_changed(None);
        assert!(a3.is_cancelled() && b1.is_cancelled());
    }

    #[tokio::test]
    async fn stopping_ends_every_stream() {
        let (gate, stopping) = (StreamGate::default(), CancellationToken::new());
        let s = gate.open(
            &stopping,
            org(),
            Some(session(1, SOON * 10)),
            OffsetDateTime::now_utc(),
            permit(),
        );
        stopping.cancel();
        assert!(s.is_cancelled());
    }

    #[tokio::test]
    async fn a_sessions_end_ends_its_streams_only() {
        let (gate, stopping) = (StreamGate::default(), CancellationToken::new());
        let now = OffsetDateTime::now_utc();
        let o = org();
        let mine = gate.open(&stopping, o, Some(session(1, SOON * 10)), now, permit());
        let theirs = gate.open(&stopping, o, Some(session(2, SOON * 10)), now, permit());
        let anonymous = gate.open(&stopping, o, None, now, permit());
        gate.session_ended(&[1; 32]);
        assert!(ends(&mine).await);
        assert!(!theirs.is_cancelled() && !anonymous.is_cancelled());
        // Its watcher is gone, so the map doesn't grow.
        tokio::time::timeout(SOON, async {
            while lock(&gate.sessions).contains_key(&[1; 32]) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        // A hash that isn't one is ignored.
        gate.session_ended(b"short");
    }

    #[tokio::test]
    async fn a_dropped_stream_lets_go_of_its_session() {
        let (gate, stopping) = (StreamGate::default(), CancellationToken::new());
        let s = gate.open(
            &stopping,
            org(),
            Some(session(1, SOON * 10)),
            OffsetDateTime::now_utc(),
            permit(),
        );
        drop(s);
        tokio::time::timeout(SOON, async {
            while lock(&gate.sessions).contains_key(&[1; 32]) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn a_stream_ends_when_its_session_would() {
        let (gate, stopping) = (StreamGate::default(), CancellationToken::new());
        let s = gate.open(
            &stopping,
            org(),
            Some(session(1, Duration::from_millis(20))),
            OffsetDateTime::now_utc(),
            permit(),
        );
        assert!(ends(&s).await);
        // Already past its end: at once.
        let past = StreamSession {
            hash: [2; 32],
            ends_at: OffsetDateTime::now_utc() - Duration::from_secs(1),
        };
        let s = gate.open(
            &stopping,
            org(),
            Some(past),
            OffsetDateTime::now_utc(),
            permit(),
        );
        assert!(ends(&s).await);
    }
}
