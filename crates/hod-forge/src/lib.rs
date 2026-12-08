//! Forge adapters (design/forges.md): webhooks in, commit statuses and
//! check runs out.
//!
//! A [`Forge`] verifies a webhook's signature, turns its payload into a
//! [`hod.v1.Event`](ir::Event) or a reason to ignore it, and posts commit
//! statuses. It holds no state and touches no database: the server stores
//! deliveries, fetches the pipeline with git and decides whether a run
//! starts.
//!
//! Forgejo ([`Forgejo`]), GitHub ([`GitHub`]) and GitLab ([`GitLab`]) exist
//! so far; Bitbucket comes behind the same trait.

use std::fmt;
use std::future::Future;
use std::pin::Pin;

use hod_proto::hod::v1 as ir;
pub use reqwest::header::HeaderMap;

mod forgejo;
mod github;
mod github_signin;
mod gitlab;

pub use forgejo::{Forgejo, signature as forgejo_signature};
pub use github::{
    AppOwner, GitHub, GitHubApp, check_run_body, check_run_name, signature as github_signature,
};
pub use github_signin::{GitHubSignIn, GitHubUser, SignInError};
pub use gitlab::{
    GitLab, SIGNATURE_TOLERANCE as GITLAB_SIGNATURE_TOLERANCE, signature as gitlab_signature,
};

/// A boxed future, so [`Forge`] can be used as `dyn Forge`.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// A forge Hod receives webhooks from and reports to.
pub trait Forge: Send + Sync {
    /// The forge kind, as in `event.repository.forge` and in webhook URLs:
    /// `forgejo`, `github`, `gitlab`.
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

    /// The repository as the forge knows it now: by `id` when it is known,
    /// so a renamed or moved repository is still found and a new one under
    /// an old name isn't, else by `name`. `name` also picks the credentials.
    /// `Ok(None)`: there is no such repository, or none Hod can see.
    fn repository<'a>(
        &'a self,
        name: &'a RepoRef,
        id: Option<i64>,
    ) -> BoxFuture<'a, Result<Option<ForgeRepo>, StatusError>>;

    /// Posts a job's result: a commit status, or a check run. `prev` is the
    /// ID a previous post for the same job attempt returned, so the forge can
    /// update what it made instead of making another. Returns the forge's ID
    /// for what it posted, if it has one.
    fn set_status<'a>(
        &'a self,
        repo: &'a RepoRef,
        sha: &'a str,
        status: &'a CommitStatus,
        prev: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Option<String>, StatusError>>;

    /// Checks that the forge answers and the token works, at startup.
    fn probe(&self) -> BoxFuture<'_, Result<ForgeInfo, StatusError>>;

    /// Where people give Hod access to more repositories, for forges where
    /// that is a page of the forge's own: a GitHub App's install page.
    /// `None` for forges Hod reaches with a token of its own.
    fn install_url(&self) -> BoxFuture<'_, Result<Option<String>, StatusError>> {
        Box::pin(async { Ok(None) })
    }

    /// How repositories on this forge are connected to Hod, for the UI's
    /// "Add repository" (design/connect-repository.md, section 4): through
    /// an App installed on them, or a webhook added to each.
    fn setup(&self) -> BoxFuture<'_, Result<ForgeSetup, StatusError>>;

    /// The repositories the forge's App can see, in every installation of
    /// it, sorted by name: what "Add repository" lists, with the
    /// installations that couldn't be listed. Kept for a minute; `fresh`
    /// asks the forge again. Empty for forges without an App. An error
    /// only when nothing could be listed.
    fn app_repositories(&self, fresh: bool) -> BoxFuture<'_, Result<AppRepos, StatusError>> {
        let _ = fresh;
        Box::pin(async { Ok(AppRepos::default()) })
    }

    /// Forgets what it remembers about reaching `repos`, and every
    /// repository of `account` if given, through its App: the forge said
    /// the App lost them, so the next lookup asks the forge again.
    fn forget(&self, repos: &[RepoRef], account: Option<&str>) {
        let _ = (repos, account);
    }

    /// Whether the server can authenticate git to this forge's
    /// repositories, so runners clone them through its proxy (ADR-0014).
    fn proxies_git(&self) -> bool {
        false
    }

    /// The issuer of identities on this forge, as sign-in records them:
    /// its web URL. An event's actor ID is a subject there, so a run can be
    /// linked to the Hod user who signed in with it. `None` for forges
    /// people don't sign in with.
    fn identity_issuer(&self) -> Option<&str> {
        None
    }

    /// How the server authenticates git over HTTP to `repo`, to fetch
    /// pipelines and to proxy runners' clones (ADR-0014). `None`: it can't,
    /// and only public repositories work.
    fn git_auth<'a>(
        &'a self,
        repo: &'a RepoRef,
    ) -> BoxFuture<'a, Result<Option<GitAuth>, StatusError>> {
        let _ = repo;
        Box::pin(async { Ok(None) })
    }
}

/// The forges a server talks to: at most one of each kind.
#[derive(Clone, Default)]
pub struct Forges(Vec<std::sync::Arc<dyn Forge>>);

impl Forges {
    /// No forges.
    pub fn new() -> Forges {
        Forges::default()
    }

    /// Adds `forge`, replacing one of the same kind.
    pub fn set(&mut self, forge: std::sync::Arc<dyn Forge>) {
        self.0.retain(|f| f.kind() != forge.kind());
        self.0.push(forge);
    }

    /// The forge of this kind (`forgejo`, `github`).
    pub fn by_kind(&self, kind: &str) -> Option<&std::sync::Arc<dyn Forge>> {
        self.0.iter().find(|f| f.kind() == kind)
    }

    /// The forge a repository URL is on, and the repository.
    pub fn for_url(&self, url: &str) -> Option<(&std::sync::Arc<dyn Forge>, RepoRef)> {
        self.0
            .iter()
            .find_map(|f| f.repo_for_url(url).map(|r| (f, r)))
    }

    /// Whether there are none.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// All of them.
    pub fn iter(&self) -> impl Iterator<Item = &std::sync::Arc<dyn Forge>> {
        self.0.iter()
    }
}

impl fmt::Debug for Forges {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list()
            .entries(self.0.iter().map(|f| f.kind()))
            .finish()
    }
}

/// How repositories on a forge are connected to Hod ([`Forge::setup`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ForgeSetup {
    /// Through an App that people install on repositories (GitHub).
    App {
        /// The App's slug.
        slug: String,
        /// Where it is installed, or more repositories are added to it.
        install_url: String,
    },
    /// Through a webhook added to each repository, or to a group of them.
    Webhook {
        /// The forge's web URL.
        url: String,
        /// The events the webhook must send, as the forge names them in
        /// its settings (`push`, `pull_request`, `merge_request`, …).
        events: Vec<&'static str>,
        /// How webhooks are checked, where the forge offers several
        /// (GitLab: `signing_token`, `secret_token`). Empty where there is
        /// one way: a secret that signs them.
        auth: Vec<&'static str>,
    },
}

/// What an App can see ([`Forge::app_repositories`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AppRepos {
    /// The repositories of the installations that answered, sorted by name.
    pub repos: Vec<AppRepo>,
    /// The installations that didn't.
    pub failed: Vec<FailedInstallation>,
}

/// An installation whose repositories couldn't be listed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailedInstallation {
    /// The account it is installed on.
    pub account: String,
    /// Why, as the forge said.
    pub reason: String,
}

/// A repository an App can see ([`Forge::app_repositories`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppRepo {
    /// The forge's ID for it.
    pub id: i64,
    /// Its `owner/name`.
    pub full_name: String,
    /// Where it is cloned from: the URL that adds it as a project.
    pub clone_url: String,
    /// Whether it is private.
    pub private: bool,
    /// Whether it is archived: read-only, so it never gets new pushes.
    pub archived: bool,
}

/// A credential for git over HTTP, for one URL prefix only.
#[derive(Clone, PartialEq, Eq)]
pub struct GitAuth {
    /// The forge's URL: the header is sent only to URLs under it.
    pub url: String,
    /// The `Authorization` header's value, such as `token <token>`.
    pub authorization: String,
}

impl GitAuth {
    /// The header line to send with requests to `url`, if `url` is under
    /// [`GitAuth::url`]: the same scheme, host and port, and its path
    /// segments first, as git matches `http.<url>.extraHeader`. So
    /// `https://github.com/acme` covers `https://github.com/acme/app.git`
    /// but not `https://github.com/acme-evil/app.git`.
    pub fn header_for(&self, url: &str) -> Option<String> {
        let (Ok(base), Ok(url)) = (url::Url::parse(&self.url), url::Url::parse(url)) else {
            return None;
        };
        let same_origin = base.scheme() == url.scheme()
            && base.host_str() == url.host_str()
            && base.port_or_known_default() == url.port_or_known_default();
        let segments = |u: &url::Url| -> Vec<String> {
            u.path_segments()
                .map(|s| s.filter(|s| !s.is_empty()).map(String::from).collect())
                .unwrap_or_default()
        };
        let (base, url) = (segments(&base), segments(&url));
        (same_origin && url.starts_with(&base))
            .then(|| format!("Authorization: {}", self.authorization))
    }
}

impl std::fmt::Debug for GitAuth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never the credential.
        f.debug_struct("GitAuth")
            .field("url", &self.url)
            .finish_non_exhaustive()
    }
}

/// What a webhook asks for.
#[derive(Debug, Clone, PartialEq)]
pub enum Hook {
    /// Maybe a run: the server fetches the pipeline and checks `on:`.
    Run(Box<HookRun>),
    /// Run jobs again, as asked on the forge (GitHub's "Re-run").
    Rerun(Rerun),
    /// Repositories the forge's App was given or lost: projects to create,
    /// or to mark Not connected or connected again
    /// (design/connect-repository.md, section 7).
    Repositories(Repositories),
    /// Nothing to do, and why.
    Ignore(String),
    /// Nothing to do, and not worth keeping a record of: the forge telling
    /// Hod about what Hod itself just did, such as each check run it
    /// creates on GitHub. The server answers without storing a delivery.
    Discard(String),
}

/// What a GitHub `installation` or `installation_repositories` event
/// says: which repositories the App was given or lost, and how.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Repositories {
    /// What happened.
    pub action: RepositoriesAction,
    /// The account the App's installation is on (`owner` of its
    /// repositories).
    pub account: String,
    /// The repositories it was given.
    pub added: Vec<RepoId>,
    /// The repositories it lost.
    pub removed: Vec<RepoId>,
    /// Whether the installation is on all the account's repositories or a
    /// selection of them.
    pub selection: Selection,
}

/// What happened to an App's installation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepositoriesAction {
    /// Installed (`installation` `created`).
    Installed,
    /// Repositories added to it, or removed from it
    /// (`installation_repositories`).
    Changed,
    /// Uninstalled (`installation` `deleted`).
    Uninstalled,
    /// Suspended (`installation` `suspend`).
    Suspended,
    /// No longer suspended (`installation` `unsuspend`).
    Unsuspended,
}

/// Which of an account's repositories an App's installation is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Selection {
    /// All of them, those made later included.
    All,
    /// Those picked one by one.
    Selected,
}

/// A repository as a webhook names it: its ID and name, without the clone
/// URL or default branch a lookup gives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoId {
    /// The forge's ID for it.
    pub id: i64,
    /// Its name.
    pub name: RepoRef,
}

/// A request from the forge to run jobs again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rerun {
    /// The repository it came from.
    pub repo: ForgeRepo,
    /// Which jobs.
    pub target: RerunTarget,
}

/// Which jobs a [`Rerun`] is for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RerunTarget {
    /// One job of one run, and the jobs that need it: the run's ID and the
    /// job's name, as Hod gave them to the forge
    /// ([`CommitStatus::external_id`]).
    Job {
        /// The run, as Hod's ID.
        run: String,
        /// The job's name.
        job: String,
    },
    /// The failed jobs of every ended run of a commit.
    Commit {
        /// The commit.
        sha: String,
    },
}

/// A webhook that may start a run.
#[derive(Debug, Clone, PartialEq)]
pub struct HookRun {
    /// The event, without `changed_files`: the server computes them with git
    /// (forges cap or omit file lists in payloads).
    pub event: ir::Event,
    /// The repository, and where to fetch the commit from.
    pub repo: ForgeRepo,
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
    /// The tip of a branch, such as a merge request's target when the
    /// forge sends no base commit (GitLab).
    Branch(String),
    /// Nothing to compare with (tags, manual runs): no changed files.
    None,
}

/// A repository as its forge knows it at one moment. Its ID never changes;
/// its name and clone URL follow renames and transfers, and a new
/// repository may take a name another had.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForgeRepo {
    /// The forge's ID for it: GitHub's and Forgejo's repository ID,
    /// GitLab's project ID.
    pub id: i64,
    /// Its name now.
    pub name: RepoRef,
    /// Where to clone it from now.
    pub clone_url: String,
    /// Its default branch.
    pub default_branch: String,
}

/// A repository on a forge, by name.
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
        (segment_ok(owner) && segment_ok(name)).then(|| RepoRef {
            owner: owner.into(),
            name: name.into(),
        })
    }

    /// Parses `namespace/name`, where the namespace may have several parts
    /// (GitLab's `group/sub/project`), as [`RepoRef::to_string`] writes it.
    pub fn parse_nested(full_name: &str) -> Option<RepoRef> {
        let (owner, name) = full_name.rsplit_once('/')?;
        (owner.split('/').all(segment_ok) && segment_ok(name)).then(|| RepoRef {
            owner: owner.into(),
            name: name.into(),
        })
    }
}

/// Whether `s` can be one part of a repository's path: letters, digits,
/// `-`, `_` and `.`, but not `.` or `..`.
fn segment_ok(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        && s != "."
        && s != ".."
}

/// The repository path in `url`, a repository's URL on the forge at `base`:
/// what follows the forge's own path, without `.git` and outer slashes, in
/// `url`'s case. Any URL of the forge's host matches: an ssh remote
/// (`git@forge.test:acme/app.git`), another case, a trailing slash. A web URL
/// must also reach the forge's port, so two forges on one host stay apart;
/// an ssh URL's port says nothing about that.
pub(crate) fn repo_path<'a>(base: &str, url: &'a str) -> Option<&'a str> {
    let base = hod_api::RepoUrl::parse(base)?;
    let u = hod_api::RepoUrl::parse(url)?;
    if !u.host.eq_ignore_ascii_case(base.host) || u.folds_case() != base.folds_case() {
        return None;
    }
    if let (Some(a), Some(b)) = (u.web_port(), base.web_port())
        && a != b
    {
        return None;
    }
    let mut rest = u.path;
    for want in base.path.split('/').filter(|s| !s.is_empty()) {
        let (seg, tail) = rest.split_once('/')?;
        let same = if u.folds_case() {
            seg.eq_ignore_ascii_case(want)
        } else {
            seg == want
        };
        if !same {
            return None;
        }
        rest = tail;
    }
    Some(rest).filter(|r| !r.is_empty())
}

impl fmt::Display for RepoRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.owner, self.name)
    }
}

/// A commit status to post.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitStatus {
    /// What it is about, such as `hod/test`. A new status for the same
    /// context replaces the old one.
    pub context: String,
    /// The state.
    pub state: StatusState,
    /// A short explanation.
    pub description: String,
    /// Where to see more, if anywhere.
    pub target_url: String,
    /// Hod's own ID for what it is about, `<run>/<job>`, for forges that
    /// send it back (GitHub's `external_id`); empty if none.
    pub external_id: String,
    /// When the job started, if it has.
    pub started_at: Option<time::OffsetDateTime>,
    /// When the job ended, if it has.
    pub completed_at: Option<time::OffsetDateTime>,
}

/// Commit status states, as forges show them.
pub use hod_api::StatusState;

/// What [`Forge::probe`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForgeInfo {
    /// The forge's version.
    pub version: String,
    /// The user the token belongs to.
    pub user: String,
}

/// Why a webhook was refused. The message goes back to the sender.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum WebhookError {
    /// Missing or wrong signature: the sender doesn't know the secret.
    #[error("{0}")]
    Signature(String),
    /// The request isn't a webhook this forge sends.
    #[error("{0}")]
    Invalid(String),
}

/// Why a status couldn't be posted. The message is stored with the status
/// and shown, so it holds the whole cause (`hod_api::Chain`).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct StatusError {
    /// Whether trying again later may work (network trouble, the forge
    /// overloaded or the token refused, which an admin can fix), as opposed to
    /// a request the forge will never accept.
    pub retryable: bool,
    /// What went wrong.
    pub message: String,
}

/// The value of header `name`, trimmed; `None` if it is missing, empty or
/// not text.
pub(crate) fn header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|v| !v.is_empty())
}

/// A delivery's ID from header `name`, as the server stores it to spot
/// repeats: at most 100 printable ASCII characters.
pub(crate) fn checked_delivery_id(id: &str, name: &str) -> Result<String, WebhookError> {
    if id.len() > 100 || !id.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(WebhookError::Invalid(format!("malformed {name}")));
    }
    Ok(id.to_string())
}

/// `s`, cut to `max` characters with an ellipsis if it is longer.
pub(crate) fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let Some(keep) = max.checked_sub(1) else {
        return String::new();
    };
    let mut t: String = s.chars().take(keep).collect();
    t.push('…');
    t
}

/// A client builder for calls to a forge, with the system's roots and the
/// timeouts every forge call gets.
pub(crate) fn http_builder() -> reqwest::ClientBuilder {
    hod_tls::http(None)
        .expect("TLS with the system's roots")
        .connect_timeout(std::time::Duration::from_secs(10))
        .timeout(std::time::Duration::from_secs(30))
}

/// A client for calls to a forge: [`http_builder`], built.
pub(crate) fn http_client() -> reqwest::Client {
    http_builder().build().expect("building the HTTP client")
}

/// HMAC-SHA256 keyed by `key` over `parts` in order: how every forge signs
/// its webhooks. Check a signature with `verify_slice`, which compares in
/// constant time, never by comparing bytes.
pub(crate) fn hmac_sha256(key: &[u8], parts: &[&[u8]]) -> hmac::Hmac<sha2::Sha256> {
    use hmac::{KeyInit as _, Mac as _};
    let mut mac = hmac::Hmac::<sha2::Sha256>::new_from_slice(key).expect("HMAC takes any key");
    for part in parts {
        mac.update(part);
    }
    mac
}

/// Whether a forge's refusal may go away if Hod posts again later: 5xx and
/// 429 (overloaded or rate limited; GitHub rate-limits with 403 too), 408,
/// and 401/403, a token or App an admin can fix. 404 (repository or commit
/// gone) and 422 never get better.
pub(crate) fn retryable(code: reqwest::StatusCode) -> bool {
    code.is_server_error() || matches!(code.as_u16(), 401 | 403 | 408 | 429)
}

/// The first 12 characters of a commit ID, for messages.
pub(crate) fn short_sha(sha: &str) -> &str {
    sha.get(..12).unwrap_or(sha)
}

/// A git object ID of all zeros: the "before" of a new branch, the "after" of
/// a deleted one.
pub(crate) fn is_zero_sha(sha: &str) -> bool {
    !sha.is_empty() && sha.bytes().all(|b| b == b'0')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repo_paths() {
        let gh = "https://github.com";
        for url in [
            "https://github.com/acme/app",
            "https://github.com/acme/app.git",
            "https://GitHub.com/acme/app/",
            "https://github.com:443/acme/app",
            "git@github.com:acme/app.git",
            "ssh://git@github.com:22/acme/app",
        ] {
            assert_eq!(repo_path(gh, url), Some("acme/app"), "{url}");
        }
        for url in [
            "http://github.com/acme/app",
            "https://github.com:8443/acme/app",
            "https://gitlab.com/acme/app",
            "https://github.com",
            "app",
        ] {
            assert_eq!(repo_path(gh, url), None, "{url}");
        }
        // A forge under a path: its segments come first, in any case.
        let sub = "https://forge.test/git/";
        assert_eq!(
            repo_path(sub, "https://forge.test/Git/acme/app"),
            Some("acme/app")
        );
        assert_eq!(repo_path(sub, "https://forge.test/acme/app"), None);
        assert_eq!(repo_path(sub, "https://forge.test/git"), None);
        // file:// paths keep their case, and only match file:// forges.
        let local = "file:///tmp/Forge";
        assert_eq!(repo_path(local, "file:///tmp/Forge/a/b.git"), Some("a/b"));
        assert_eq!(repo_path(local, "file:///tmp/forge/a/b"), None);
        assert_eq!(repo_path(gh, "file:///github.com/a/b"), None);
    }

    #[test]
    fn short_shas() {
        assert_eq!(short_sha("0123456789abcdef"), "0123456789ab");
        assert_eq!(short_sha("abc"), "abc");
        // Byte 12 inside a character: the old slice panicked here.
        assert_eq!(short_sha("aéééééé"), "aéééééé");
    }

    #[test]
    fn truncates_on_characters() {
        assert_eq!(truncate("abc", 5), "abc");
        assert_eq!(truncate("ééééé", 3), "éé…");
        assert_eq!(truncate("abc", 1), "…");
        assert_eq!(truncate("abc", 0), "");
    }
}
