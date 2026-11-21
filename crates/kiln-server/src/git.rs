//! Fetches a pipeline file from a repository at a commit, with the `git`
//! binary (walking-skeleton.md, phase 3).
//!
//! Repository URLs come from API callers, so git is fenced in:
//! - only the configured URL schemes (`GIT_ALLOW_PROTOCOL`; never `ext::`,
//!   which runs commands);
//! - no system or user config, no hooks or templates, no terminal prompts;
//! - a fresh bare repository per fetch, deleted afterwards;
//! - a deadline, after which git is killed;
//! - URLs with credentials in them are refused, so none end up in the
//!   database.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tokio::process::Command;
use tokio::time::Instant;
use uuid::Uuid;

/// The pipeline file, relative to the repository root.
pub const PIPELINE_FILE: &str = ".kiln/pipeline.yaml";
/// The largest pipeline file accepted.
const MAX_PIPELINE_BYTES: u64 = 1 << 20;
/// How long a whole fetch may take.
const DEADLINE: Duration = Duration::from_secs(60);

/// What went wrong fetching.
#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    /// The request is wrong: a bad URL, SHA or ref.
    Invalid(String),
    /// The repository, commit or file couldn't be fetched.
    Fetch(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Invalid(m) | Error::Fetch(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for Error {}

/// A fetched pipeline file.
#[derive(Debug, Clone)]
pub struct Fetched {
    /// The file's contents.
    pub pipeline: String,
    /// The full ref the run is for: the requested one, or the default
    /// branch's.
    pub git_ref: String,
    /// The repository's default branch name, empty if the remote didn't say.
    pub default_branch: String,
}

/// Fetches repositories.
#[derive(Debug, Clone)]
pub struct Git {
    protocols: Vec<String>,
}

impl Git {
    /// Fetches only over these URL schemes.
    pub fn new(protocols: &[String]) -> Git {
        Git {
            protocols: protocols.to_vec(),
        }
    }

    /// Fetches [`PIPELINE_FILE`] at `sha` from `repo_url`. `git_ref` is a
    /// branch name or a full `refs/heads/` or `refs/tags/` ref; empty means
    /// the default branch.
    pub async fn fetch_pipeline(
        &self,
        repo_url: &str,
        sha: &str,
        git_ref: &str,
    ) -> Result<Fetched, Error> {
        self.check_url(repo_url)?;
        check_sha(sha)?;
        let deadline = Instant::now() + DEADLINE;
        let dir = TempRepo::new()?;
        let repo = dir.0.as_path();

        let requested = if git_ref.is_empty() {
            None
        } else {
            Some(full_ref(git_ref)?)
        };
        if let Some(r) = &requested {
            self.run(repo, deadline, &["check-ref-format", r])
                .await
                .map_err(|_| Error::Invalid(format!("invalid ref {git_ref:?}")))?;
        }
        self.run(
            repo,
            deadline,
            &["init", "--quiet", "--bare", "--template="],
        )
        .await?;
        self.run(repo, deadline, &["remote", "add", "origin", "--", repo_url])
            .await?;
        let heads = self
            .run(repo, deadline, &["ls-remote", "--symref", "origin", "HEAD"])
            .await?;
        let default_branch = String::from_utf8_lossy(&heads)
            .lines()
            .find_map(|l| l.strip_prefix("ref: refs/heads/")?.strip_suffix("\tHEAD"))
            .unwrap_or_default()
            .to_string();
        let git_ref = match requested {
            Some(r) => r,
            None if !default_branch.is_empty() => format!("refs/heads/{default_branch}"),
            None => {
                return Err(Error::Invalid(
                    "the repository has no default branch; pass a ref".into(),
                ));
            }
        };
        self.run(
            repo,
            deadline,
            &[
                "fetch",
                "--quiet",
                "--no-tags",
                "--no-write-fetch-head",
                "--depth=1",
                "--filter=blob:none",
                "origin",
                sha,
            ],
        )
        .await
        .map_err(|e| Error::Fetch(format!("fetching commit {sha}: {e}")))?;
        let object = format!("{sha}:{PIPELINE_FILE}");
        let size = self
            .run(repo, deadline, &["cat-file", "-s", &object])
            .await
            .map_err(|_| Error::Fetch(format!("no {PIPELINE_FILE} at commit {sha}")))?;
        let size: u64 = String::from_utf8_lossy(&size)
            .trim()
            .parse()
            .unwrap_or(u64::MAX);
        if size > MAX_PIPELINE_BYTES {
            return Err(Error::Fetch(format!(
                "{PIPELINE_FILE} is larger than {MAX_PIPELINE_BYTES} bytes"
            )));
        }
        let data = self
            .run(repo, deadline, &["cat-file", "blob", &object])
            .await?;
        let pipeline = String::from_utf8(data)
            .map_err(|_| Error::Fetch(format!("{PIPELINE_FILE} is not UTF-8")))?;
        Ok(Fetched {
            pipeline,
            git_ref,
            default_branch,
        })
    }

    fn check_url(&self, repo_url: &str) -> Result<(), Error> {
        let bad = |why: &str| {
            Err(Error::Invalid(format!(
                "repository URL {repo_url:?}: {why}"
            )))
        };
        let Ok(url) = url::Url::parse(repo_url) else {
            return bad("not a URL");
        };
        if !self.protocols.iter().any(|p| p == url.scheme()) {
            return bad(&format!(
                "scheme {:?} is not allowed (allowed: {})",
                url.scheme(),
                self.protocols.join(", ")
            ));
        }
        if !url.username().is_empty() || url.password().is_some() {
            return bad("credentials in URLs are not accepted");
        }
        if url.scheme() != "file" && url.host_str().is_none_or(str::is_empty) {
            return bad("no host");
        }
        Ok(())
    }

    /// Runs git in `dir`, returning stdout, or the end of stderr on failure.
    async fn run(&self, dir: &Path, deadline: Instant, args: &[&str]) -> Result<Vec<u8>, Error> {
        let mut cmd = Command::new("git");
        cmd.args(args)
            .current_dir(dir)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", dir)
            .env("GIT_DIR", dir)
            .env("GIT_ALLOW_PROTOCOL", self.protocols.join(":"))
            .env("GIT_PROTOCOL_FROM_USER", "0")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_ASKPASS", "/bin/false")
            .env("SSH_ASKPASS", "/bin/false")
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .kill_on_drop(true);
        // Proxies and CA bundles still apply, as for any outgoing request.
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
            .map_err(|_| Error::Fetch(format!("git timed out after {}s", DEADLINE.as_secs())))?
            .map_err(|e| Error::Fetch(format!("running git: {e}")))?;
        if out.status.success() {
            return Ok(out.stdout);
        }
        let stderr = String::from_utf8_lossy(&out.stderr);
        let lines: Vec<&str> = stderr.lines().filter(|l| !l.trim().is_empty()).collect();
        let tail = lines[lines.len().saturating_sub(3)..].join("; ");
        Err(Error::Fetch(if tail.is_empty() {
            format!("git {} failed", args[0])
        } else {
            tail
        }))
    }
}

/// A branch name or a full ref, as a full ref.
fn full_ref(r: &str) -> Result<String, Error> {
    if r.starts_with("refs/heads/") || r.starts_with("refs/tags/") {
        Ok(r.to_string())
    } else if r.starts_with("refs/") || r.starts_with('-') {
        Err(Error::Invalid(format!(
            "ref {r:?}: use a branch name, refs/heads/<branch> or refs/tags/<tag>"
        )))
    } else {
        Ok(format!("refs/heads/{r}"))
    }
}

/// A full SHA-1 commit SHA. Runners check out SHA-1 repositories only, so
/// SHA-256 ones (64 characters) are refused here rather than at checkout.
fn check_sha(sha: &str) -> Result<(), Error> {
    let hex = sha.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    if hex && sha.len() == 40 {
        Ok(())
    } else if hex && sha.len() == 64 {
        Err(Error::Invalid(format!(
            "commit {sha:?}: SHA-256 repositories aren't supported yet"
        )))
    } else {
        Err(Error::Invalid(format!(
            "commit {sha:?}: want a full SHA (40 lowercase hex characters)"
        )))
    }
}

/// A temporary directory, deleted on drop.
struct TempRepo(PathBuf);

impl TempRepo {
    fn new() -> Result<TempRepo, Error> {
        let dir = std::env::temp_dir().join(format!("kiln-git-{}", Uuid::now_v7()));
        std::fs::create_dir_all(&dir)
            .map_err(|e| Error::Fetch(format!("{}: {e}", dir.display())))?;
        Ok(TempRepo(dir))
    }
}

impl Drop for TempRepo {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refs_and_shas() {
        assert_eq!(full_ref("main").unwrap(), "refs/heads/main");
        assert_eq!(full_ref("refs/tags/v1").unwrap(), "refs/tags/v1");
        assert!(full_ref("refs/pull/1/head").is_err());
        assert!(full_ref("--upload-pack=x").is_err());
        assert!(check_sha(&"a".repeat(40)).is_ok());
        assert!(check_sha(&"0".repeat(64)).is_err());
        assert!(check_sha("abc123").is_err());
        assert!(check_sha(&"A".repeat(40)).is_err());
        assert!(check_sha(&format!("-{}", "a".repeat(39))).is_err());
    }

    #[test]
    fn urls() {
        let git = Git::new(&["https".into()]);
        assert!(git.check_url("https://github.com/acme/app").is_ok());
        for bad in [
            "ext::sh -c touch% /tmp/pwned",
            "file:///etc",
            "http://github.com/acme/app",
            "https://user:pw@github.com/acme/app",
            "git@github.com:acme/app.git",
            "-oProxyCommand=x",
        ] {
            assert!(
                matches!(git.check_url(bad), Err(Error::Invalid(_))),
                "{bad}"
            );
        }
        assert!(
            Git::new(&["file".into()])
                .check_url("file:///tmp/repo")
                .is_ok()
        );
    }
}
