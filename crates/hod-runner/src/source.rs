//! Checks out a job's source: the commit its assignment names, from the
//! repository the server fetched the pipeline from. The supervisor does this,
//! not the job process, which has no network access (ADR-0010).
//!
//! Through gitoxide (hod-git), so the runner needs no git binary (KIL-89).
//! It is fenced in as on the server (crates/hod-server/src/git/fetch.rs):
//! only the allowed URL schemes, no system or user config, no prompts, and a
//! deadline.
//!
//! Repositories on the server's forge come through the server's git proxy
//! (ADR-0014), with the job's token in an `Authorization` header sent to the
//! proxy only: it never lands in a URL, in `.git/config` or on a command
//! line. `origin` is the repository's own URL afterwards, so the job's own
//! git sees an ordinary shallow clone of it.

use std::num::NonZeroU32;
use std::path::Path;
use std::time::{Duration, Instant};

use hod_api::Chain;
use hod_git::gix::ObjectId;
use hod_git::{Fetch, Http, Interrupt, Session};

/// How long a checkout may take.
const DEADLINE: Duration = Duration::from_secs(600);

/// Where to get a job's source.
pub(crate) struct Source<'a> {
    /// The repository's own URL: `origin`.
    pub(crate) url: &'a str,
    /// The server's git proxy to fetch from instead, if not empty.
    pub(crate) proxy_url: &'a str,
    /// The job's token, for the proxy.
    pub(crate) job_token: &'a str,
    /// The commit.
    pub(crate) sha: &'a str,
    /// A CA to check the proxy's certificate with, besides the system's.
    pub(crate) ca_cert: Option<&'a Path>,
}

/// Checks out the commit of `src` into `dir`, a new directory, with no
/// history beyond that commit.
pub(crate) async fn checkout(
    src: &Source<'_>,
    dir: &Path,
    protocols: &[String],
) -> Result<(), String> {
    let via_proxy = !src.proxy_url.is_empty();
    let url = if via_proxy { src.proxy_url } else { src.url };
    let scheme = url.split_once("://").map_or("", |(s, _)| s);
    if !protocols.iter().any(|p| p == scheme) {
        return Err(format!(
            "repository URL {url:?}: scheme {scheme:?} is not allowed here (allowed: {}; see --git-protocols)",
            protocols.join(", ")
        ));
    }
    let sha = src.sha;
    let id = (sha.len() == 40)
        .then(|| ObjectId::from_hex(sha.to_ascii_lowercase().as_bytes()).ok())
        .flatten()
        .ok_or_else(|| format!("{sha:?} is not a full commit SHA"))?;
    let http = Http {
        header: via_proxy.then(|| format!("Authorization: Bearer {}", src.job_token)),
        tls: hod_git::tls_config(if via_proxy { src.ca_cert } else { None })
            .map_err(|e| Chain(&e).to_string())?,
        // The runner's clones run on the runner's network, which its jobs
        // reach anyway (design/public-exposure.md, section 7).
        guard: None,
    };
    let (url, origin, dir) = (url.to_string(), src.url.to_string(), dir.to_path_buf());
    tokio::task::spawn_blocking(move || {
        let interrupt = Interrupt::at(Instant::now() + DEADLINE);
        let timed_out = |e: hod_git::Error| {
            if interrupt.timed_out() {
                format!("timed out after {}s", DEADLINE.as_secs())
            } else {
                Chain(&e).to_string()
            }
        };
        // gix makes repositories in empty directories only: clear what a
        // runner that stopped mid-checkout left.
        match std::fs::remove_dir_all(&dir) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(format!("{}: {e}", dir.display()));
            }
            _ => {}
        }
        let repo = hod_git::init(&dir).map_err(|e| Chain(&e).to_string())?;
        Session::connect(&url, &http, &interrupt)
            .and_then(|s| {
                s.fetch(
                    &repo,
                    &[id],
                    Fetch {
                        depth: NonZeroU32::new(1),
                        no_blobs: false,
                    },
                    &interrupt,
                )
            })
            .map_err(|e| format!("fetching commit {id}: {}", timed_out(e)))?;
        hod_git::checkout_detached(&repo, id, &interrupt).map_err(timed_out)?;
        hod_git::add_origin(&repo, &origin).map_err(|e| Chain(&e).to_string())
    })
    .await
    .map_err(|e| format!("checking out: {e}"))?
}
