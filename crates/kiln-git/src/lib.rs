//! Git through gitoxide (gix), for kiln-server and kiln-runner, so neither
//! needs the git binary (KIL-89).
//!
//! The server fetches pipeline files and diffs trees; the runner checks out a
//! job's commit. Both talk to repositories whose URLs come from users, so git
//! is fenced in here as the git CLI was by environment variables:
//! - repositories are opened isolated: no system, user or environment config,
//!   no hooks that run and no user templates: gix writes only its inert
//!   `*.sample` hooks ([`init`], [`init_bare`]);
//! - callers check the URL scheme before connecting; `ext::` isn't
//!   implemented by gix at all;
//! - a header with credentials goes only to the URL it is for, never to a
//!   redirect ([`Http`]);
//! - everything has a deadline ([`Interrupt`]).
//!
//! [`Local`] is the exception: the developer's own checkout, for the CLI,
//! opened with their config as git would.
//!
//! All of it blocks: async callers run it in `spawn_blocking`.

mod checkout;
mod diff;
mod local;
mod remote;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

pub use checkout::{add_origin, checkout_detached};
pub use diff::changed_files;
pub use gix;
pub use local::Local;
pub use remote::{Fetch, Http, RemoteRef, Session};

/// A git operation that failed.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// gix failed, or the remote refused. gix's types are internal to this
    /// crate and its chains are long and repeat themselves, so the message
    /// is the chain cut to its last causes ([`describe`]), with no source.
    #[error("{0}")]
    Git(String),
    /// Reading or writing a file of the repository.
    #[error("{}", path.display())]
    Io {
        /// The file.
        path: PathBuf,
        /// What went wrong.
        #[source]
        source: std::io::Error,
    },
    /// The certificates to trust can't be used.
    #[error("{0}")]
    Tls(String),
    /// The deadline ([`Interrupt`]) passed.
    #[error("timed out")]
    TimedOut,
}

impl Error {
    /// A gix error, described.
    fn git(e: &(dyn std::error::Error + 'static)) -> Error {
        Error::Git(describe(e))
    }

    /// A gix error while doing `what`, described.
    fn git_in(what: impl std::fmt::Display, e: &(dyn std::error::Error + 'static)) -> Error {
        Error::Git(format!("{what}: {}", describe(e)))
    }

    fn io(path: &Path, source: std::io::Error) -> Error {
        Error::Io {
            path: path.to_path_buf(),
            source,
        }
    }
}

/// A short description of `e` and its causes, for logs and run errors: the
/// last three, the way the git CLI's stderr was cut.
pub fn describe(e: &(dyn std::error::Error + 'static)) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut next = Some(e);
    while let Some(e) = next {
        let s = e.to_string();
        if !s.is_empty() && parts.last() != Some(&s) {
            parts.push(s);
        }
        next = e.source();
    }
    let start = parts.len().saturating_sub(3);
    parts[start..].join(": ")
}

/// A rustls client config with the system's roots, plus the certificates in
/// `extra_ca` if given. ring, as everywhere else in Kiln.
pub fn tls_config(extra_ca: Option<&Path>) -> Result<Arc<rustls::ClientConfig>, Error> {
    let mut roots = rustls::RootCertStore::empty();
    for c in rustls_native_certs::load_native_certs().certs {
        let _ = roots.add(c);
    }
    if let Some(ca) = extra_ca {
        use rustls_pki_types::pem::PemObject;
        let certs: Vec<_> = rustls_pki_types::CertificateDer::pem_file_iter(ca)
            .map_err(|e| Error::Tls(format!("{}: {e}", ca.display())))?
            .collect::<Result<_, _>>()
            .map_err(|e| Error::Tls(format!("{}: {e}", ca.display())))?;
        if certs.is_empty() {
            return Err(Error::Tls(format!(
                "{}: no PEM certificates in it",
                ca.display()
            )));
        }
        for c in certs {
            roots
                .add(c)
                .map_err(|e| Error::Tls(format!("{}: {e}", ca.display())))?;
        }
    }
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| Error::Tls(format!("TLS: {e}")))?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(Arc::new(config))
}

/// Options for repositories Kiln makes itself: no system, user or
/// environment config, so nothing on the machine changes what git does.
fn isolated() -> gix::open::Options {
    gix::open::Options::isolated()
}

/// A new bare repository at `dir`, which must be empty or missing.
pub fn init_bare(dir: &Path) -> Result<gix::Repository, Error> {
    init_kind(dir, gix::create::Kind::Bare)
}

/// A new repository with a work tree at `dir`, which must be empty or
/// missing.
pub fn init(dir: &Path) -> Result<gix::Repository, Error> {
    init_kind(dir, gix::create::Kind::WithWorktree)
}

fn init_kind(dir: &Path, kind: gix::create::Kind) -> Result<gix::Repository, Error> {
    let repo = gix::ThreadSafeRepository::init_opts(
        dir,
        kind,
        gix::create::Options {
            destination_must_be_empty: Some(true),
            ..Default::default()
        },
        isolated(),
    )
    .map_err(|e| {
        Error::git_in(
            format_args!("creating a repository in {}", dir.display()),
            &e,
        )
    })?;
    Ok(repo.to_thread_local())
}

/// An interrupt flag that turns on at a deadline, for gix's long operations.
/// A thread waits for the deadline; dropping the `Interrupt` ends it.
pub struct Interrupt {
    flag: Arc<AtomicBool>,
    deadline: Instant,
    done: Arc<(Mutex<bool>, Condvar)>,
}

impl Interrupt {
    /// Turns on at `deadline`.
    pub fn at(deadline: Instant) -> Interrupt {
        let flag = Arc::new(AtomicBool::new(false));
        let done = Arc::new((Mutex::new(false), Condvar::new()));
        let (f, d) = (flag.clone(), done.clone());
        std::thread::spawn(move || {
            let (lock, cvar) = &*d;
            let Ok(mut finished) = lock.lock() else {
                return;
            };
            while !*finished {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    f.store(true, Ordering::Relaxed);
                    return;
                }
                match cvar.wait_timeout(finished, left) {
                    Ok((g, _)) => finished = g,
                    Err(_) => return,
                }
            }
        });
        Interrupt {
            flag,
            deadline,
            done,
        }
    }

    /// The flag to hand to gix.
    pub fn flag(&self) -> &AtomicBool {
        &self.flag
    }

    /// Whether the deadline has passed.
    pub fn timed_out(&self) -> bool {
        self.flag.load(Ordering::Relaxed) || Instant::now() >= self.deadline
    }

    /// The time left.
    pub fn left(&self) -> Duration {
        self.deadline.saturating_duration_since(Instant::now())
    }
}

impl Drop for Interrupt {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.done;
        if let Ok(mut finished) = lock.lock() {
            *finished = true;
        }
        cvar.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interrupt_turns_on_at_the_deadline() {
        let i = Interrupt::at(Instant::now() + Duration::from_millis(20));
        assert!(!i.timed_out());
        std::thread::sleep(Duration::from_millis(60));
        assert!(i.flag().load(Ordering::Relaxed));
        assert!(i.timed_out());
    }

    #[test]
    fn describe_keeps_the_last_causes() {
        #[derive(Debug)]
        struct E(&'static str, Option<Box<E>>);
        impl std::fmt::Display for E {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(self.0)
            }
        }
        impl std::error::Error for E {
            fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
                self.1.as_deref().map(|e| e as _)
            }
        }
        let e = E(
            "a",
            Some(Box::new(E(
                "b",
                Some(Box::new(E("c", Some(Box::new(E("d", None)))))),
            ))),
        );
        assert_eq!(describe(&e), "b: c: d");
    }
}
