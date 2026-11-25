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
//!
//! For forge events it also lists the files the commit changes
//! (`event.changed_files`, docs/design/forges.md): forges cap or omit file
//! lists in their payloads, so the server diffs trees itself.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use kiln_forge::DiffBase;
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
    /// The repository or commit couldn't be fetched.
    Fetch(String),
    /// The commit has no pipeline file.
    NoPipeline(String),
    /// The pipeline file can't be used: too large, or not UTF-8.
    Pipeline(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Invalid(m) | Error::Fetch(m) | Error::NoPipeline(m) | Error::Pipeline(m) => {
                f.write_str(m)
            }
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
    /// The commit: the requested SHA, or the commit an annotated tag points
    /// to.
    pub sha: String,
    /// Files the commit changes compared with the diff base, sorted.
    pub changed_files: Vec<String>,
    /// Why `changed_files` lists every file instead of a diff, if it does.
    pub changed_note: Option<String>,
}

/// What to fetch.
#[derive(Debug, Clone)]
pub struct Request<'a> {
    /// The repository.
    pub repo_url: &'a str,
    /// The commit, or an annotated tag object when `peel_tag` is set.
    /// Empty: the commit `git_ref` points to now (scheduled runs).
    pub sha: &'a str,
    /// A branch name, a full ref, or empty for the default branch.
    pub git_ref: &'a str,
    /// What `changed_files` compares the commit with.
    pub diff: &'a DiffBase,
    /// `sha` may be a tag object: use the commit it points to.
    pub peel_tag: bool,
    /// The default branch as the forge said it, if it did: new branches are
    /// compared with it. Otherwise the remote's `HEAD` says.
    pub default_branch: &'a str,
    /// `git_ref` may be a pull request's `refs/pull/<n>/head`.
    pub pull_request: bool,
}

/// Fetches repositories.
#[derive(Debug, Clone)]
pub struct Git {
    protocols: Vec<String>,
    auth: Option<kiln_forge::GitAuth>,
}

impl Git {
    /// Fetches only over these URL schemes.
    pub fn new(protocols: &[String]) -> Git {
        Git {
            protocols: protocols.to_vec(),
            auth: None,
        }
    }

    /// Authenticates to the forge with `auth`, so private repositories on it
    /// can be read. The header goes only to URLs under the forge's.
    pub fn with_auth(mut self, auth: Option<kiln_forge::GitAuth>) -> Git {
        self.auth = auth;
        self
    }

    /// Fetches [`PIPELINE_FILE`] at `sha` from `repo_url`. `git_ref` is a
    /// branch name or a full `refs/heads/` or `refs/tags/` ref; empty means
    /// the default branch. For tests: the server fetches with the whole
    /// request a trigger makes.
    pub async fn fetch_pipeline(
        &self,
        repo_url: &str,
        sha: &str,
        git_ref: &str,
    ) -> Result<Fetched, Error> {
        self.fetch(&Request {
            repo_url,
            sha,
            git_ref,
            diff: &DiffBase::None,
            peel_tag: false,
            default_branch: "",
            pull_request: false,
        })
        .await
    }

    /// Fetches [`PIPELINE_FILE`] at a commit, and the files it changes.
    pub async fn fetch(&self, req: &Request<'_>) -> Result<Fetched, Error> {
        let Request {
            repo_url,
            sha,
            git_ref,
            ..
        } = *req;
        self.check_url(repo_url)?;
        if !sha.is_empty() {
            check_sha(sha)?;
        }
        let deadline = Instant::now() + DEADLINE;
        let dir = TempRepo::new()?;
        let repo = dir.0.as_path();

        let requested = if git_ref.is_empty() {
            None
        } else if req.pull_request && is_pull_ref(git_ref) {
            Some(git_ref.to_string())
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
        let head;
        let sha = if sha.is_empty() {
            let out = self
                .run(repo, deadline, &["ls-remote", "origin", &git_ref])
                .await?;
            head = String::from_utf8_lossy(&out)
                .lines()
                .find_map(|l| l.strip_suffix(&format!("\t{git_ref}")))
                .unwrap_or_default()
                .to_string();
            if head.is_empty() {
                return Err(Error::Invalid(format!("{git_ref} doesn't exist")));
            }
            check_sha(&head)?;
            head.as_str()
        } else {
            sha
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
        let sha = if req.peel_tag {
            let peeled = self
                .run(
                    repo,
                    deadline,
                    &[
                        "rev-parse",
                        "--verify",
                        "--end-of-options",
                        &format!("{sha}^{{commit}}"),
                    ],
                )
                .await
                .map_err(|_| Error::Invalid(format!("{sha} is not a commit or a tag of one")))?;
            String::from_utf8_lossy(&peeled).trim().to_string()
        } else {
            sha.to_string()
        };
        let sha = sha.as_str();
        // Whether the file exists comes from the commit's tree, which the
        // fetch brought. Its blob is fetched on demand by `cat-file`, so a
        // failure there is a fetch failure, retried, not a missing file.
        let entry = self
            .run(repo, deadline, &["ls-tree", sha, "--", PIPELINE_FILE])
            .await?;
        // `<mode> <type> <object>\t<path>`
        if String::from_utf8_lossy(&entry).split_whitespace().nth(1) != Some("blob") {
            return Err(Error::NoPipeline(format!(
                "no {PIPELINE_FILE} at commit {sha}"
            )));
        }
        let object = format!("{sha}:{PIPELINE_FILE}");
        let size = self
            .run(repo, deadline, &["cat-file", "-s", &object])
            .await?;
        let size: u64 = String::from_utf8_lossy(&size)
            .trim()
            .parse()
            .unwrap_or(u64::MAX);
        if size > MAX_PIPELINE_BYTES {
            return Err(Error::Pipeline(format!(
                "{PIPELINE_FILE} is larger than {MAX_PIPELINE_BYTES} bytes"
            )));
        }
        let data = self
            .run(repo, deadline, &["cat-file", "blob", &object])
            .await?;
        let pipeline = String::from_utf8(data)
            .map_err(|_| Error::Pipeline(format!("{PIPELINE_FILE} is not UTF-8")))?;
        let base_branch = if req.default_branch.is_empty() {
            default_branch.as_str()
        } else {
            req.default_branch
        };
        let (changed_files, changed_note) = self
            .changed_files(repo, deadline, sha, &git_ref, base_branch, req.diff)
            .await;
        Ok(Fetched {
            pipeline,
            git_ref,
            default_branch,
            sha: sha.to_string(),
            changed_files,
            changed_note,
        })
    }

    /// The files `sha` changes compared with `diff`'s base. Only trees are
    /// compared, so no file contents are fetched. When there is nothing to
    /// compare with (the base can't be fetched, as after a force push, or a
    /// new branch is the default branch), every file counts as changed: for
    /// "run if these files changed", running too much is the safe mistake.
    async fn changed_files(
        &self,
        repo: &Path,
        deadline: Instant,
        sha: &str,
        git_ref: &str,
        default_branch: &str,
        diff: &DiffBase,
    ) -> (Vec<String>, Option<String>) {
        let base = match diff {
            DiffBase::None => return (Vec::new(), None),
            DiffBase::Before(b) | DiffBase::MergeBase(b) => {
                if check_sha(b).is_err() {
                    return self
                        .all_files(repo, deadline, sha, format!("{b:?} is not a commit SHA"))
                        .await;
                }
                b.clone()
            }
            DiffBase::Branch(branch) => format!("refs/heads/{branch}"),
            DiffBase::NewBranch => {
                let default = format!("refs/heads/{default_branch}");
                if default_branch.is_empty() || git_ref == default {
                    return self
                        .all_files(repo, deadline, sha, "a new default branch".into())
                        .await;
                }
                default
            }
        };
        // Into a local ref, so a branch name resolves like a SHA.
        let refspec = format!("+{base}:refs/kiln/base");
        if let Err(e) = self
            .run(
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
                    &refspec,
                ],
            )
            .await
        {
            return self
                .all_files(repo, deadline, sha, format!("can't fetch {base}: {e}"))
                .await;
        }
        let base_sha = "refs/kiln/base";
        match self
            .run(
                repo,
                deadline,
                &[
                    "diff-tree",
                    "-r",
                    "-z",
                    "--name-only",
                    "--no-renames",
                    "--no-commit-id",
                    base_sha,
                    sha,
                ],
            )
            .await
        {
            Ok(out) => (split_z(&out), None),
            Err(e) => {
                self.all_files(repo, deadline, sha, format!("can't diff with {base}: {e}"))
                    .await
            }
        }
    }

    /// Every file at `sha`, because of `why`.
    async fn all_files(
        &self,
        repo: &Path,
        deadline: Instant,
        sha: &str,
        why: String,
    ) -> (Vec<String>, Option<String>) {
        match self
            .run(repo, deadline, &["ls-tree", "-r", "-z", "--name-only", sha])
            .await
        {
            Ok(out) => (
                split_z(&out),
                Some(format!("every file counts as changed: {why}")),
            ),
            Err(e) => (
                Vec::new(),
                Some(format!("no changed files: {why}; listing files: {e}")),
            ),
        }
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
        // In the environment, not on the command line, where `ps` shows it;
        // scoped to the forge's URLs, so it never goes anywhere else.
        if let Some(a) = &self.auth {
            cmd.env("GIT_CONFIG_COUNT", "1")
                .env("GIT_CONFIG_KEY_0", a.git_config_key())
                .env("GIT_CONFIG_VALUE_0", a.git_config_value());
        }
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

/// NUL-separated paths, sorted.
fn split_z(out: &[u8]) -> Vec<String> {
    let mut files: Vec<String> = out
        .split(|b| *b == 0)
        .filter(|p| !p.is_empty())
        .map(|p| String::from_utf8_lossy(p).into_owned())
        .collect();
    files.sort();
    files.dedup();
    files
}

/// A pull request's head ref: `refs/pull/<number>/head` (Forgejo, GitHub)
/// or `refs/merge-requests/<iid>/head` (GitLab).
fn is_pull_ref(r: &str) -> bool {
    r.strip_prefix("refs/pull/")
        .or_else(|| r.strip_prefix("refs/merge-requests/"))
        .and_then(|r| r.strip_suffix("/head"))
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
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
        assert!(is_pull_ref("refs/pull/12/head"));
        assert!(!is_pull_ref("refs/pull/x/head"));
        assert!(!is_pull_ref("refs/pull/1/merge"));
        assert!(is_pull_ref("refs/merge-requests/3/head"));
        assert!(!is_pull_ref("refs/merge-requests/3/merge"));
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
