//! OIDC tokens for steps granted `identity:` (design/secrets.md, phase
//! S6). Before such a step runs, its tokens are fetched from the run's
//! [`Identities`] (the server through the runner's supervisor, or what
//! `hod local run --identity` names), added to the job's masker, and written as
//! files. While it runs, a thread fetches each again at about 80% of its
//! lifetime and replaces the file, so a step longer than a token's lifetime
//! never reads an expired one. The files go when the step ends.

use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use hod_executor::IdentityFiles;
use hod_pipeline::ir;
use secrecy::{ExposeSecret, SecretString};

use crate::Masker;

/// A signed token, and how long it has left if that is known.
pub struct Token {
    /// The compact JWT.
    pub value: SecretString,
    /// How long it is valid from when it was fetched: relative, so a clock
    /// that disagrees with the issuer's doesn't matter. `None` when
    /// unknown, and then it is fetched again every
    /// [`UNKNOWN_EXPIRY_REFRESH`].
    pub expires_in: Option<Duration>,
}

/// Where a run's OIDC tokens come from.
pub trait Identities: Send + Sync {
    /// A token for grant `grant` of step `step` (by index in its job) of
    /// job `job`.
    fn token(&self, job: &str, step: usize, grant: &ir::StepIdentity) -> Result<Token, String>;
}

/// How often a token whose expiry is unknown is fetched again.
pub const UNKNOWN_EXPIRY_REFRESH: Duration = Duration::from_secs(4 * 60);

/// How long to wait after a failed refresh, or after getting a token that
/// had already expired, before trying again.
const RETRY: Duration = Duration::from_secs(10);

/// The shortest wait before refreshing a token that hasn't expired.
const MIN_WAIT: Duration = Duration::from_millis(500);

/// What the refresh thread and the step's end share.
struct Shared {
    /// Set when the step has ended: no token is written after it.
    stopped: Mutex<bool>,
    wake: Condvar,
    /// What went wrong while refreshing, each once, with a count.
    warnings: Mutex<Vec<(String, u32)>>,
}

/// A step's tokens, delivered and kept fresh until [`Delivery::finish`].
pub(crate) struct Delivery {
    shared: Arc<Shared>,
    files: Arc<dyn IdentityFiles>,
    names: Vec<String>,
    finished: bool,
}

/// Fetches, masks and writes each of `grants`' tokens, then keeps them
/// fresh in a thread of its own.
pub(crate) fn deliver(
    source: Arc<dyn Identities>,
    files: Arc<dyn IdentityFiles>,
    masker: Masker,
    job: &str,
    step: usize,
    grants: &[ir::StepIdentity],
) -> Result<Delivery, String> {
    let names: Vec<String> = grants.iter().map(|g| g.name.clone()).collect();
    let shared = Arc::new(Shared {
        stopped: Mutex::new(false),
        wake: Condvar::new(),
        warnings: Mutex::new(Vec::new()),
    });
    let fetcher = Fetcher {
        source,
        files: files.clone(),
        masker,
        job: job.to_string(),
        step,
        shared: shared.clone(),
    };
    let mut due = Vec::new();
    for g in grants {
        let fetched = Instant::now();
        match fetcher.fetch(g) {
            Ok(Fetched::Written(left)) => due.push(fetched + refresh_in(left)),
            Ok(Fetched::Stopped) => unreachable!("not stopped yet"),
            Err(e) => {
                files.remove(&names);
                return Err(e);
            }
        }
    }
    let grants = grants.to_vec();
    // Detached: the step's end doesn't wait for a fetch in flight, and
    // nothing is written once it has stopped.
    std::thread::spawn(move || fetcher.refresh(&grants, due));
    Ok(Delivery {
        shared,
        files,
        names,
        finished: false,
    })
}

impl Delivery {
    /// The path of the first token, as the step sees it.
    pub(crate) fn first_path(&self) -> String {
        format!(
            "{}/{}",
            self.files.dir(),
            self.names.first().map_or("token", String::as_str)
        )
    }

    /// Stops refreshing and removes the tokens. Returns what went wrong
    /// while refreshing, for the step's log.
    pub(crate) fn finish(mut self) -> Vec<String> {
        self.stop();
        let warnings = std::mem::take(
            &mut *self
                .shared
                .warnings
                .lock()
                .unwrap_or_else(|e| e.into_inner()),
        );
        warnings
            .into_iter()
            .map(|(w, n)| match n {
                1 => format!("refreshing {w}; tried again"),
                n => format!("refreshing {w}; tried again ({n} times)"),
            })
            .collect()
    }

    fn stop(&mut self) {
        if self.finished {
            return;
        }
        self.finished = true;
        // Taking the lock waits for a write in progress; none follows.
        *self
            .shared
            .stopped
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = true;
        self.shared.wake.notify_all();
        self.files.remove(&self.names);
    }
}

impl Drop for Delivery {
    fn drop(&mut self) {
        self.stop();
    }
}

/// What [`fetch`] did.
enum Fetched {
    /// Wrote a token with this much left, if known.
    Written(Option<Duration>),
    /// The step had ended: nothing was written.
    Stopped,
}

/// What fetching a step's tokens needs: kept by the thread that keeps
/// them fresh.
struct Fetcher {
    source: Arc<dyn Identities>,
    files: Arc<dyn IdentityFiles>,
    masker: Masker,
    job: String,
    step: usize,
    shared: Arc<Shared>,
}

impl Fetcher {
    /// Fetches grant `g`'s token, then, unless the step has ended, masks
    /// it and writes it: masked before any process can read it.
    fn fetch(&self, g: &ir::StepIdentity) -> Result<Fetched, String> {
        let token = self
            .source
            .token(&self.job, self.step, g)
            .map_err(|e| format!("OIDC token {}: {e}", g.name))?;
        let stopped = self
            .shared
            .stopped
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if *stopped {
            return Ok(Fetched::Stopped);
        }
        self.masker.add(token.value.expose_secret());
        self.files
            .write(&g.name, token.value.expose_secret())
            .map_err(|e| e.to_string())?;
        Ok(Fetched::Written(token.expires_in))
    }

    /// Fetches each of `grants`' tokens again when it is `due`, until the
    /// step ends.
    fn refresh(&self, grants: &[ir::StepIdentity], mut due: Vec<Instant>) {
        let shared = &self.shared;
        loop {
            let next = due.iter().min().copied().unwrap_or_else(Instant::now);
            let wait = next.saturating_duration_since(Instant::now());
            {
                let stopped = shared.stopped.lock().unwrap_or_else(|e| e.into_inner());
                let (stopped, _) = shared
                    .wake
                    .wait_timeout_while(stopped, wait, |s| !*s)
                    .unwrap_or_else(|e| e.into_inner());
                if *stopped {
                    return;
                }
            }
            for (i, g) in grants.iter().enumerate() {
                let now = Instant::now();
                if due[i] > now {
                    continue;
                }
                match self.fetch(g) {
                    Ok(Fetched::Written(left)) => due[i] = now + refresh_in(left),
                    Ok(Fetched::Stopped) => return,
                    Err(e) => {
                        let mut warnings =
                            shared.warnings.lock().unwrap_or_else(|e| e.into_inner());
                        match warnings.iter_mut().find(|(w, _)| *w == e) {
                            Some((_, n)) => *n += 1,
                            None => warnings.push((e, 1)),
                        }
                        due[i] = now + RETRY;
                    }
                }
            }
        }
    }
}

/// When to fetch a token that has `left` again: at about 80% of it.
fn refresh_in(left: Option<Duration>) -> Duration {
    match left {
        None => UNKNOWN_EXPIRY_REFRESH,
        Some(left) if left.is_zero() => RETRY,
        Some(left) => left.mul_f64(0.8).max(MIN_WAIT),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_token_is_fetched_again_at_four_fifths_of_its_life() {
        assert_eq!(
            refresh_in(Some(Duration::from_secs(300))),
            Duration::from_secs(240)
        );
        assert_eq!(refresh_in(None), UNKNOWN_EXPIRY_REFRESH);
        assert_eq!(
            refresh_in(Some(Duration::ZERO)),
            RETRY,
            "an expired token isn't fetched again at once"
        );
        assert_eq!(refresh_in(Some(Duration::from_millis(100))), MIN_WAIT);
    }
}
