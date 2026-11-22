//! Forge adapters (docs/design/forges.md): webhooks in, commit statuses out.
//!
//! A [`Forge`] verifies a webhook's signature, turns its payload into a
//! [`kiln.v1.Event`](ir::Event) or a reason to ignore it, and posts commit
//! statuses. It holds no state and touches no database: the server stores
//! deliveries, fetches the pipeline with git and decides whether a run
//! starts.
//!
//! Only Forgejo exists so far ([`Forgejo`]); GitHub, GitLab and Bitbucket come
//! behind the same trait.

use std::fmt;
use std::future::Future;
use std::pin::Pin;

use kiln_proto::kiln::v1 as ir;
pub use reqwest::header::HeaderMap;

mod forgejo;

pub use forgejo::{Forgejo, signature as forgejo_signature};

/// A boxed future, so [`Forge`] can be used as `dyn Forge`.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// A forge Kiln receives webhooks from and reports to.
pub trait Forge: Send + Sync {
    /// The forge kind, as in `event.repository.forge` and in webhook URLs:
    /// `forgejo`.
    fn kind(&self) -> &'static str;

    /// Checks a webhook's signature against the raw body.
    fn verify(&self, headers: &HeaderMap, body: &[u8]) -> Result<(), WebhookError>;

    /// The delivery's ID, unique per delivery. Forgejo's "Redeliver" sends a
    /// new one, so the server deduplicates only repeats of the same request.
    fn delivery_id(&self, headers: &HeaderMap) -> Result<String, WebhookError>;

    /// The event name: `push`, `pull_request`, …. With the body, it is all
    /// [`Forge::parse`] needs, so a stored delivery can be parsed again.
    fn event_name(&self, headers: &HeaderMap) -> Result<String, WebhookError>;

    /// Turns a verified webhook's event and body into a run candidate, or a
    /// reason to ignore it.
    fn parse(&self, event: &str, body: &[u8]) -> Result<Hook, WebhookError>;

    /// The repository a clone URL names, if it is on this forge.
    fn repo_for_url(&self, url: &str) -> Option<RepoRef>;

    /// Posts a commit status.
    fn set_status<'a>(
        &'a self,
        repo: &'a RepoRef,
        sha: &'a str,
        status: &'a CommitStatus,
    ) -> BoxFuture<'a, Result<(), StatusError>>;

    /// Checks that the forge answers and the token works, at startup.
    fn probe(&self) -> BoxFuture<'_, Result<ForgeInfo, StatusError>>;
}

/// What a webhook asks for.
#[derive(Debug, Clone, PartialEq)]
pub enum Hook {
    /// Maybe a run: the server fetches the pipeline and checks `on:`.
    Run(Box<HookRun>),
    /// Nothing to do, and why.
    Ignore(String),
}

/// A webhook that may start a run.
#[derive(Debug, Clone, PartialEq)]
pub struct HookRun {
    /// The event, without `changed_files`: the server computes them with git
    /// (forges cap or omit file lists in payloads).
    pub event: ir::Event,
    /// Where to fetch the commit from.
    pub clone_url: String,
    /// What to compare the commit with for `changed_files`.
    pub diff: DiffBase,
    /// `event.sha` may be an annotated tag object: the server peels it to
    /// the commit.
    pub peel_tag: bool,
}

/// What a run's commit is compared with to find its changed files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiffBase {
    /// The commit before a push.
    Before(String),
    /// A new branch: there is no commit before; compare with the default
    /// branch.
    NewBranch,
    /// The merge base of a pull request.
    MergeBase(String),
    /// Nothing to compare with (tags, manual runs): no changed files.
    None,
}

/// A repository on a forge.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RepoRef {
    /// Owner (user or organization).
    pub owner: String,
    /// Repository name.
    pub name: String,
}

impl RepoRef {
    /// Parses `owner/name`.
    pub fn parse(full_name: &str) -> Option<RepoRef> {
        let (owner, name) = full_name.split_once('/')?;
        let ok = |s: &str| {
            !s.is_empty()
                && s.chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
                && s != "."
                && s != ".."
        };
        (ok(owner) && ok(name)).then(|| RepoRef {
            owner: owner.into(),
            name: name.into(),
        })
    }
}

impl fmt::Display for RepoRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.owner, self.name)
    }
}

/// A commit status to post.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitStatus {
    /// What it is about, such as `kiln/test`. A new status for the same
    /// context replaces the old one.
    pub context: String,
    /// The state.
    pub state: StatusState,
    /// A short explanation.
    pub description: String,
    /// Where to see more, if anywhere.
    pub target_url: String,
}

/// Commit status states, as forges show them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StatusState {
    /// Waiting or running.
    Pending,
    /// Succeeded.
    Success,
    /// Failed.
    Failure,
    /// Couldn't run: an infrastructure or setup problem.
    Error,
    /// Didn't run because it wasn't needed.
    Skipped,
}

impl StatusState {
    /// The name, as stored and as Forgejo spells it.
    pub fn as_str(self) -> &'static str {
        match self {
            StatusState::Pending => "pending",
            StatusState::Success => "success",
            StatusState::Failure => "failure",
            StatusState::Error => "error",
            StatusState::Skipped => "skipped",
        }
    }

    /// Parses [`StatusState::as_str`].
    pub fn parse(s: &str) -> Option<StatusState> {
        Some(match s {
            "pending" => StatusState::Pending,
            "success" => StatusState::Success,
            "failure" => StatusState::Failure,
            "error" => StatusState::Error,
            "skipped" => StatusState::Skipped,
            _ => return None,
        })
    }
}

/// What [`Forge::probe`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForgeInfo {
    /// The forge's version.
    pub version: String,
    /// The user the token belongs to.
    pub user: String,
}

/// Why a webhook was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WebhookError {
    /// Missing or wrong signature: the sender doesn't know the secret.
    Signature(String),
    /// The request isn't a webhook this forge sends.
    Invalid(String),
}

impl fmt::Display for WebhookError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            WebhookError::Signature(m) | WebhookError::Invalid(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for WebhookError {}

/// Why a status couldn't be posted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusError {
    /// Whether trying again later may work (network trouble, the forge
    /// overloaded or the token refused, which an admin can fix), as opposed to
    /// a request the forge will never accept.
    pub retryable: bool,
    /// What went wrong.
    pub message: String,
}

impl fmt::Display for StatusError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for StatusError {}

/// A git object ID of all zeros: the "before" of a new branch, the "after" of
/// a deleted one.
pub(crate) fn is_zero_sha(sha: &str) -> bool {
    !sha.is_empty() && sha.bytes().all(|b| b == b'0')
}
