//! Checks out a job's source: the commit its assignment names, from the
//! repository the server fetched the pipeline from. The supervisor does this,
//! not the job process, which has no network access (ADR-0010).
//!
//! git is fenced in as on the server (crates/kiln-server/src/git.rs): only the
//! allowed URL schemes, no system or user config, no prompts, and a deadline.

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use tokio::process::Command;

/// How long a checkout may take.
const DEADLINE: Duration = Duration::from_secs(600);

/// Checks out `sha` of `url` into `dir`, a new directory, with no history
/// beyond that commit.
pub(crate) async fn checkout(
    url: &str,
    sha: &str,
    dir: &Path,
    protocols: &[String],
) -> Result<(), String> {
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
    run(
        dir,
        protocols,
        deadline,
        &["init", "--quiet", "--template="],
    )
    .await?;
    let fetch = ["fetch", "--quiet", "--no-tags", "--depth=1", "--", url, sha];
    run(dir, protocols, deadline, &fetch)
        .await
        .map_err(|e| format!("fetching commit {sha}: {e}"))?;
    run(
        dir,
        protocols,
        deadline,
        &["checkout", "--quiet", "--detach", sha],
    )
    .await?;
    Ok(())
}

async fn run(
    dir: &Path,
    protocols: &[String],
    deadline: tokio::time::Instant,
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
