//! The server's clock (docs/design/testing.md, section 1).
//!
//! Every deadline the server keeps (leases, retries, backoff, schedules) is
//! read from one [`Clock`]: in Rust through [`Clock::now`] and
//! [`Clock::sleep`], and in Postgres through `kiln_now()`, which every query
//! uses instead of `now()`. A server's clock is the real time. A test's can
//! be moved forward with [`Clock::advance`]: Rust and Postgres both see the
//! jump (the [`Store`](crate::Store) sets `kiln.now_offset` on each
//! connection it hands out), and whoever sleeps on the clock wakes up. Real
//! time goes on passing, so processes that don't share the clock, such as a
//! `kiln runner` under test, still work.

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{Duration, SystemTime};

use time::OffsetDateTime;
use tokio::sync::Notify;

/// The server's clock: the real time, or the real time moved forward by a
/// test.
#[derive(Clone, Default)]
pub struct Clock(Option<Arc<Offset>>);

#[derive(Default)]
struct Offset {
    /// How far ahead of the real time the clock is, in milliseconds.
    ahead_ms: AtomicI64,
    /// Woken on every advance.
    advanced: Notify,
}

impl fmt::Debug for Clock {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.0 {
            None => f.write_str("Clock(system)"),
            Some(o) => write!(f, "Clock(+{} ms)", o.ahead_ms.load(Ordering::Relaxed)),
        }
    }
}

impl Clock {
    /// The real time.
    pub fn system() -> Clock {
        Clock(None)
    }

    /// A clock for tests: the real time until [`Clock::advance`] moves it
    /// forward.
    pub fn test() -> Clock {
        Clock(Some(Arc::default()))
    }

    /// Whether this clock can be moved (a test's).
    pub fn is_test(&self) -> bool {
        self.0.is_some()
    }

    /// How far ahead of the real time the clock is.
    pub fn ahead(&self) -> Duration {
        let ms = self
            .0
            .as_ref()
            .map_or(0, |o| o.ahead_ms.load(Ordering::SeqCst));
        Duration::from_millis(u64::try_from(ms).unwrap_or(0))
    }

    /// Moves a test clock forward by `by`, and wakes everything sleeping on
    /// it.
    ///
    /// # Panics
    /// On the system clock: only tests move time.
    pub fn advance(&self, by: Duration) {
        let o = self.0.as_ref().expect("only a test clock can be advanced");
        let ms = i64::try_from(by.as_millis()).unwrap_or(i64::MAX);
        o.ahead_ms.fetch_add(ms, Ordering::SeqCst);
        o.advanced.notify_waiters();
    }

    /// The time now.
    pub fn now(&self) -> OffsetDateTime {
        OffsetDateTime::now_utc() + self.ahead()
    }

    /// The time now, as a [`SystemTime`].
    pub fn now_system(&self) -> SystemTime {
        SystemTime::now() + self.ahead()
    }

    /// The `kiln.now_offset` setting for Postgres, when it is a test clock.
    pub(crate) fn pg_offset(&self) -> Option<String> {
        self.0
            .as_ref()
            .map(|o| format!("{} milliseconds", o.ahead_ms.load(Ordering::SeqCst)))
    }

    /// Sleeps until the clock has moved on by `d`: in real time, or sooner
    /// when a test advances it.
    pub async fn sleep(&self, d: Duration) {
        let Some(o) = &self.0 else {
            tokio::time::sleep(d).await;
            return;
        };
        let until = self.now() + d;
        loop {
            // Registered before reading the time, so an advance in between
            // isn't missed.
            let advanced = o.advanced.notified();
            tokio::pin!(advanced);
            advanced.as_mut().enable();
            let left = until - self.now();
            if !left.is_positive() {
                return;
            }
            let left = left.unsigned_abs();
            tokio::select! {
                () = tokio::time::sleep(left) => {}
                () = advanced => {}
            }
        }
    }

    /// Sleeps for `d` (as [`Clock::sleep`]), or until `notify` is woken,
    /// whichever comes first.
    pub async fn wait(&self, d: Duration, notify: &Notify) {
        tokio::select! {
            () = self.sleep(d) => {}
            () = notify.notified() => {}
        }
    }

    /// Wakes when a test clock is advanced; never on the system clock. For
    /// loops that poll on a fixed period and should look again after a jump.
    pub async fn advanced(&self) {
        match &self.0 {
            Some(o) => o.advanced.notified().await,
            None => std::future::pending().await,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn advancing_moves_now_and_ends_sleeps() {
        let clock = Clock::test();
        let before = clock.now();
        let sleeper = tokio::spawn({
            let clock = clock.clone();
            async move { clock.sleep(Duration::from_secs(3600)).await }
        });
        tokio::task::yield_now().await;
        clock.advance(Duration::from_secs(1800));
        tokio::task::yield_now().await;
        assert!(!sleeper.is_finished(), "woke halfway");
        clock.advance(Duration::from_secs(1800));
        tokio::time::timeout(Duration::from_secs(5), sleeper)
            .await
            .expect("an advance past the deadline ends the sleep")
            .unwrap();
        assert!(clock.now() - before >= time::Duration::hours(1));
        assert_eq!(clock.pg_offset().as_deref(), Some("3600000 milliseconds"));
    }

    #[test]
    fn the_system_clock_has_no_offset() {
        let clock = Clock::system();
        assert!(!clock.is_test());
        assert_eq!(clock.ahead(), Duration::ZERO);
        assert_eq!(clock.pg_offset(), None);
    }
}
