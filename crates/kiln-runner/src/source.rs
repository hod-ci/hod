//! Checks out a job's source: the commit its assignment names, from the
//! repository the server fetched the pipeline from. The supervisor does this,
//! not the job process, which has no network access (ADR-0010).
//!
//! git is fenced in as on the server (crates/kiln-server/src/git.rs): only the
//! allowed URL schemes, no system or user config, no prompts, and a deadline.
//!
//! Repositories on the server's forge come through the server's git proxy
//! (ADR-0014), with the job's token in an `http.extraHeader` set through
//! the environment and scoped to the proxy's URL: it never lands in a URL,
//! in `.git/config` or on a command line. `origin` is the repository's own
//! URL afterwards.

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use tokio::process::Command;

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
    let (url, sha) = if src.proxy_url.is_empty() {
        (src.url, src.sha)
    } else {
        (src.proxy_url, src.sha)
    };
    let proxy = src.proxy_url.trim_end_matches('/');
    let mut auth = Vec::new();
    if !proxy.is_empty() {
        auth.push((
            format!("http.{proxy}/.extraHeader"),
            format!("Authorization: Bearer {}", src.job_token),
        ));
        if let Some(ca) = src.ca_cert {
            auth.push((
                format!("http.{proxy}/.sslCAInfo"),
                ca.to_string_lossy().into_owned(),
            ));
        }
    }
    let scheme = url.split_once("://").map_or("", |(s, _)| s);
    if !protocols.iter().any(|p| p == scheme) {
        return Err(format!(
            "repository URL {url:?}: scheme {scheme:?} is not allowed here (allowed: {}; see --git-protocols)",
            protocols.join(", ")
        ));
    }
    if sha.len() != 40 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!("{sha:?} is not a full commit SHA"));
    }
    tokio::fs::create_dir_all(dir)
        .await
        .map_err(|e| format!("{}: {e}", dir.display()))?;
    let deadline = tokio::time::Instant::now() + DEADLINE;
    let git = |args: &'static [&'static str]| run(dir, protocols, deadline, &[], args);
    git(&["init", "--quiet", "--template="]).await?;
    let fetch = ["fetch", "--quiet", "--no-tags", "--depth=1", "--", url, sha];
    run(dir, protocols, deadline, &auth, &fetch)
        .await
        .map_err(|e| format!("fetching commit {sha}: {e}"))?;
    run(
        dir,
        protocols,
        deadline,
        &[],
        &["checkout", "--quiet", "--detach", sha],
    )
    .await?;
    run(
        dir,
        protocols,
        deadline,
        &[],
        &["remote", "add", "origin", src.url],
    )
    .await?;
    Ok(())
}

async fn run(
    dir: &Path,
    protocols: &[String],
    deadline: tokio::time::Instant,
    config: &[(String, String)],
    args: &[&str],
) -> Result<(), String> {
    let mut cmd = Command::new("git");
    cmd.args(args)
        .current_dir(dir)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", dir)
        .env("GIT_ALLOW_PROTOCOL", protocols.join(":"))
        .env("GIT_PROTOCOL_FROM_USER", "0")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ASKPASS", "/bin/false")
        .env("SSH_ASKPASS", "/bin/false")
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .kill_on_drop(true);
    if !config.is_empty() {
        cmd.env("GIT_CONFIG_COUNT", config.len().to_string());
        for (i, (key, value)) in config.iter().enumerate() {
            cmd.env(format!("GIT_CONFIG_KEY_{i}"), key)
                .env(format!("GIT_CONFIG_VALUE_{i}"), value);
        }
    }
    for k in [
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
        "NO_PROXY",
        "no_proxy",
        "SSL_CERT_FILE",
        "SSL_CERT_DIR",
    ] {
        if let Some(v) = std::env::var_os(k) {
            cmd.env(k, v);
        }
    }
    let out = tokio::time::timeout_at(deadline, cmd.output())
        .await
        .map_err(|_| format!("git timed out after {}s", DEADLINE.as_secs()))?
        .map_err(|e| format!("running git: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    let lines: Vec<&str> = stderr.lines().filter(|l| !l.trim().is_empty()).collect();
    Err(lines[lines.len().saturating_sub(3)..].join("; "))
}
