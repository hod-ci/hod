//! OIDC tokens for steps granted `identity:` (docs/design/secrets.md, phase
//! S6). Before such a step runs, its tokens are fetched from the run's
//! [`Identities`] (the server through the runner's supervisor, or what
//! `kiln run --identity` names), added to the job's masker, and written as
//! files. While it runs, a thread fetches each again at about 80% of its
//! lifetime and replaces the file, so a step longer than a token's lifetime
//! never reads an expired one. The files go when the step ends.

use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime};

use kiln_executor::IdentityFiles;
use kiln_pipeline::ir;
use secrecy::{ExposeSecret, SecretString};

use crate::Masker;

/// A signed token, and when it expires if that is known.
pub struct Token {
    /// The compact JWT.
    pub value: SecretString,
    /// When it expires; `None` when unknown, and then it is fetched again
    /// every [`UNKNOWN_EXPIRY_REFRESH`].
    pub expires_at: Option<SystemTime>,
}

/// Where a run's OIDC tokens come from.
pub trait Identities: Send + Sync {
    /// A token for grant `grant` of step `step` (by index in its job) of
    /// job `job`.
    fn token(&self, job: &str, step: usize, grant: &ir::StepIdentity) -> Result<Token, String>;
}

/// How often a token whose expiry is unknown is fetched again.
pub const UNKNOWN_EXPIRY_REFRESH: Duration = Duration::from_secs(4 * 60);

/// How long to wait after a failed refresh before trying again.
const RETRY: Duration = Duration::from_secs(10);

/// The shortest wait between refreshes.
const MIN_WAIT: Duration = Duration::from_millis(500);

/// A step's tokens, delivered and kept fresh until [`Delivery::finish`].
pub(crate) struct Delivery {
    stop: Arc<(Mutex<bool>, Condvar)>,
    thread: Option<JoinHandle<Vec<String>>>,
    files: Arc<dyn IdentityFiles>,
    names: Vec<String>,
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
    let mut expiries = Vec::new();
    for g in grants {
        match fetch(source.as_ref(), files.as_ref(), &masker, job, step, g) {
            Ok(at) => expiries.push(at),
            Err(e) => {
                files.remove(&names);
                return Err(e);
            }
        }
    }
    let stop = Arc::new((Mutex::new(false), Condvar::new()));
    let thread = {
        let (stop, files, grants, job) = (
            stop.clone(),
            files.clone(),
            grants.to_vec(),
            job.to_string(),
        );
        std::thread::spawn(move || {
            refresh(
                source.as_ref(),
                files.as_ref(),
                &masker,
                &job,
                step,
                &grants,
                expiries,
                &stop,
            )
        })
    };
    Ok(Delivery {
        stop,
        thread: Some(thread),
        files,
        names,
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
        self.stop_thread()
    }

    fn stop_thread(&mut self) -> Vec<String> {
        {
            let (lock, cvar) = &*self.stop;
            *lock.lock().unwrap_or_else(|e| e.into_inner()) = true;
            cvar.notify_all();
        }
        let warnings = self
            .thread
            .take()
            .and_then(|t| t.join().ok())
            .unwrap_or_default();
        self.files.remove(&self.names);
        warnings
    }
}

impl Drop for Delivery {
    fn drop(&mut self) {
        if self.thread.is_some() {
            self.stop_thread();
        }
    }
}

/// Fetches grant `g`'s token, masks it, then writes it: masked before any
/// process can read it. Returns when it expires.
fn fetch(
    source: &dyn Identities,
    files: &dyn IdentityFiles,
    masker: &Masker,
    job: &str,
    step: usize,
    g: &ir::StepIdentity,
) -> Result<Option<SystemTime>, String> {
    let token = source
        .token(job, step, g)
        .map_err(|e| format!("OIDC token {}: {e}", g.name))?;
    masker.add(token.value.expose_secret());
    files
        .write(&g.name, token.value.expose_secret())
        .map_err(|e| e.to_string())?;
    Ok(token.expires_at)
}

/// When to fetch a token that expires at `at` again: at about 80% of what
/// is left of its life.
fn refresh_in(at: Option<SystemTime>, now: SystemTime) -> Duration {
    match at {
        None => UNKNOWN_EXPIRY_REFRESH,
        Some(at) => at
            .duration_since(now)
            .unwrap_or_default()
            .mul_f64(0.8)
            .max(MIN_WAIT),
    }
}

#[allow(clippy::too_many_arguments)]
fn refresh(
    source: &dyn Identities,
    files: &dyn IdentityFiles,
    masker: &Masker,
    job: &str,
    step: usize,
    grants: &[ir::StepIdentity],
    mut expiries: Vec<Option<SystemTime>>,
    stop: &(Mutex<bool>, Condvar),
) -> Vec<String> {
    let mut warnings = Vec::new();
    let mut due: Vec<SystemTime> = {
        let now = SystemTime::now();
        expiries
            .iter()
            .map(|&at| now + refresh_in(at, now))
            .collect()
    };
    loop {
        let next = due.iter().min().copied().unwrap_or_else(SystemTime::now);
        let wait = next.duration_since(SystemTime::now()).unwrap_or_default();
        {
            let (lock, cvar) = stop;
            let stopped = lock.lock().unwrap_or_else(|e| e.into_inner());
            let (stopped, _) = cvar
                .wait_timeout_while(stopped, wait, |s| !*s)
                .unwrap_or_else(|e| e.into_inner());
            if *stopped {
                return warnings;
            }
        }
        let now = SystemTime::now();
        for (i, g) in grants.iter().enumerate() {
            if due[i] > now {
                continue;
            }
            match fetch(source, files, masker, job, step, g) {
                Ok(at) => {
                    expiries[i] = at;
                    due[i] = now + refresh_in(at, now);
                }
                Err(e) => {
                    warnings.push(format!("refreshing {e}; trying again"));
                    due[i] = now + RETRY;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_token_is_fetched_again_at_four_fifths_of_its_life() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1000);
        assert_eq!(
            refresh_in(Some(now + Duration::from_secs(300)), now),
            Duration::from_secs(240)
        );
        assert_eq!(refresh_in(None, now), UNKNOWN_EXPIRY_REFRESH);
        assert_eq!(refresh_in(Some(now), now), MIN_WAIT, "already expired");
    }
}
