//! Projects, runs and jobs (design/server-state.md). The scheduler in
//! hod-server decides what happens to jobs; this module only reads and
//! writes rows, and [`RunTx`] lets it do that in one transaction.

use hod_api::{JobResult, JobStatus, ReasonCode, RunResult, RunStatus};
use sqlx::types::time::OffsetDateTime;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::{OrgId, Result, Store, parse, parse_opt};

/// A project: one repository's pipeline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Project {
    /// Project ID.
    pub id: Uuid,
    /// Name, unique in its org. It stays when the repository is renamed.
    pub name: String,
    /// Where the server clones the repository from: for a forge project,
    /// the forge's clone URL as last seen.
    pub repo_url: String,
    /// Default branch name.
    pub default_branch: String,
    /// Anyone may read its runs, logs and files (design/auth.md).
    pub public: bool,
    /// The forge its repository is on (`github`, `forgejo`, `gitlab`), if
    /// it is a forge project: one the forge's repository ID identifies.
    pub forge: Option<String>,
    /// The forge's ID for its repository.
    pub forge_repo_id: Option<i64>,
    /// Its repository's `owner/name` on the forge, as last seen.
    pub forge_repo: Option<String>,
    /// When it became Not connected: the forge's App lost its repository
    /// (design/connect-repository.md, section 7). `None` while connected.
    pub disconnected_at: Option<OffsetDateTime>,
    /// Why it is Not connected, such as "removed from the GitHub App's
    /// repositories".
    pub disconnected_reason: Option<String>,
}

/// What a project is found by (ADR-0023).
#[derive(Debug, Clone, Copy)]
pub enum RepoIdentity<'a> {
    /// A repository on a configured forge, as the forge gave it just now.
    Forge {
        /// The forge's kind.
        forge: &'a str,
        /// The forge's ID for it.
        id: i64,
        /// Its `owner/name` now.
        name: &'a str,
        /// Its clone URL now.
        clone_url: &'a str,
        /// The project it is known to be, when it was found through one:
        /// one with no forge ID yet adopts it whatever the repository is
        /// called now.
        project: Option<Uuid>,
    },
    /// Any other repository, by its URL.
    Url(&'a str),
}

impl RepoIdentity<'_> {
    /// The URL the repository is cloned from.
    fn url(&self) -> &str {
        match self {
            RepoIdentity::Forge { clone_url, .. } => clone_url,
            RepoIdentity::Url(url) => url,
        }
    }
}

/// Which projects a caller may see in an org: all of them, or only these
/// (design/auth.md, section 4). Lists take it, so they filter in SQL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Visible {
    /// Every project.
    All,
    /// Only the projects with these IDs.
    Projects(Vec<Uuid>),
}

impl Visible {
    /// The project IDs to keep, or `None` for all.
    pub fn ids(&self) -> Option<&[Uuid]> {
        match self {
            Visible::All => None,
            Visible::Projects(ids) => Some(ids),
        }
    }

    /// Whether the project with ID `project` is visible.
    pub fn contains(&self, project: Uuid) -> bool {
        self.ids().is_none_or(|ids| ids.contains(&project))
    }
}

/// Which runs [`Store::list_runs`] returns; `None` matches any.
#[derive(Debug, Clone, Copy, Default)]
pub struct RunFilter<'a> {
    /// Only this project's runs, by name.
    pub project: Option<&'a str>,
    /// Only runs for this full git ref (`refs/heads/main`).
    pub git_ref: Option<&'a str>,
    /// Only runs of this commit.
    pub sha: Option<&'a str>,
    /// Only runs of these projects, by ID.
    pub projects: Option<&'a [Uuid]>,
    /// Only runs in one of these states.
    pub states: Option<&'a [RunState]>,
    /// Only runs this event type started (`push`, `manual`, …).
    pub trigger: Option<&'a str>,
    /// Only runs this Hod user is behind.
    pub actor_user: Option<Uuid>,
    /// Only runs that [`TextQuery`] matches.
    pub text: Option<&'a TextQuery>,
    /// Leave out runs on branches this glob matches (`renovate/*`).
    pub branch_not: Option<&'a str>,
}

/// A run's state as lists filter on it: where it is, or how it ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunState {
    /// Queued, or waiting for its concurrency group.
    Waiting,
    /// Running, or stopping after a cancel.
    Running,
    /// Ended with success.
    Passed,
    /// Ended with a failure.
    Failed,
    /// Ended cancelled.
    Cancelled,
}

impl RunState {
    /// The state a filter names: `waiting`, `running`, `passed`, `failed`
    /// or `cancelled`.
    pub fn parse(s: &str) -> Option<RunState> {
        Some(match s {
            "waiting" => RunState::Waiting,
            "running" => RunState::Running,
            "passed" => RunState::Passed,
            "failed" => RunState::Failed,
            "cancelled" => RunState::Cancelled,
            _ => return None,
        })
    }
}

/// Run statuses and results `states` matches: a run matches if its status
/// is in the first list or its result in the second.
fn state_sets(states: &[RunState]) -> (Vec<&'static str>, Vec<&'static str>) {
    let (mut status, mut result) = (Vec::new(), Vec::new());
    for s in states {
        match s {
            RunState::Waiting => status.extend([RunStatus::Queued, RunStatus::Waiting]),
            RunState::Running => status.extend([RunStatus::Running, RunStatus::Canceling]),
            RunState::Passed => result.push(RunResult::Success),
            RunState::Failed => result.push(RunResult::Failure),
            RunState::Cancelled => result.push(RunResult::Cancelled),
        }
    }
    (
        status.into_iter().map(RunStatus::as_str).collect(),
        result.into_iter().map(RunResult::as_str).collect(),
    )
}

/// What a search box's text matches in a run: `#12` its number only;
/// otherwise its number when the text is one, its commit when the text is a
/// SHA prefix (4 hex digits or more), and its ref or title when they contain
/// the text, ignoring case.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TextQuery {
    /// The run number.
    pub number: Option<i64>,
    /// A commit SHA prefix, lowercase.
    pub sha_prefix: Option<String>,
    /// A `LIKE` pattern for a substring of the ref or the title, with the
    /// text's own `%`, `_` and `\` escaped.
    pub contains: Option<String>,
}

impl TextQuery {
    /// The query for `text`, or `None` when it is blank.
    pub fn parse(text: &str) -> Option<TextQuery> {
        let text = text.trim();
        if text.is_empty() {
            return None;
        }
        if let Some(n) = text.strip_prefix('#') {
            return Some(TextQuery {
                // `#abc` names no run: match nothing rather than everything.
                number: Some(n.trim().parse().unwrap_or(-1)),
                ..TextQuery::default()
            });
        }
        let lower = text.to_ascii_lowercase();
        Some(TextQuery {
            number: text.parse().ok(),
            sha_prefix: (lower.len() >= 4
                && lower.len() <= 64
                && lower.bytes().all(|b| b.is_ascii_hexdigit()))
            .then_some(lower),
            contains: Some(format!("%{}%", like_escape(text))),
        })
    }
}

/// `s` with `LIKE`'s special characters escaped (`\` is the escape).
pub(crate) fn like_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if matches!(c, '%' | '_' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// A `LIKE` pattern for the full refs of the branches a glob matches: `*`
/// is any run of characters, anything else is itself.
pub fn branch_glob(glob: &str) -> String {
    format!("refs/heads/{}", like_escape(glob).replace('*', "%"))
}

/// A job to create with a run.
#[derive(Debug, Clone, Default)]
pub struct NewJob {
    /// Job name.
    pub name: String,
    /// Names of the jobs it needs.
    pub needs: Vec<String>,
    /// Runner labels it needs.
    pub runs_on: Vec<String>,
    /// Runner capabilities it needs, such as `dind` for `docker: true`. Jobs
    /// match runners by capability rather than by version (runner-protocol.md,
    /// section 2).
    pub capabilities: Vec<String>,
    /// Its run is protected (the default branch or a tag), so only
    /// protected runners take it; otherwise only unprotected ones (KIL-198).
    pub protected: bool,
    /// The job key it is a matrix instance of; empty for a plain job.
    pub matrix_of: String,
    /// Its 1-based place in its matrix; 0 for a plain job.
    pub matrix_index: i32,
    /// Its matrix's `fail_fast`: a failed instance cancels the others.
    pub fail_fast: bool,
    /// Its matrix's `max_parallel`: at most this many instances queued or
    /// with a runner at once; 0 for no limit.
    pub max_parallel: i32,
    /// Its concurrency group and the group's policy (pipeline-format.md,
    /// section 12), evaluated when the run was planned.
    pub group: Option<(String, String)>,
    /// Set if the job can't run, such as a concurrency group that didn't
    /// evaluate: it is created ended, a `failure` with code `expression`.
    pub error: Option<String>,
    /// Its own `timeout:` in milliseconds; 0 for the server's default.
    pub timeout_ms: i64,
    /// How long its components' posts may take, in milliseconds: they run
    /// past its timeout.
    pub post_ms: i64,
    /// It runs alone on its runner: it has secrets and may run on the host
    /// (secrets.md, phase S5).
    pub alone: bool,
    /// It holds credentials in its run (a secret, an identity, or `push:`
    /// outside pull requests), so it uses no cache (KIL-197).
    pub credentialed: bool,
    /// `fresh: true`: it builds from scratch, with no cache.
    pub fresh: bool,
}

/// A run to create.
#[derive(Debug, Clone)]
pub struct NewRun {
    /// Its project.
    pub project_id: Uuid,
    /// What started it, for example "manual".
    pub trigger: String,
    /// Commit.
    pub sha: String,
    /// Full git ref.
    pub git_ref: String,
    /// The event, as encoded `hod.v1.Event`.
    pub event: Vec<u8>,
    /// The pipeline IR snapshot, as encoded `hod.v1.Pipeline`.
    pub pipeline_ir: Vec<u8>,
    /// Its jobs, created `pending`.
    pub jobs: Vec<NewJob>,
    /// Its concurrency group and the group's policy. The run joins the
    /// group when it is created, and waits until it is admitted.
    pub group: Option<(String, String)>,
    /// The Hod user behind it: who triggered it by hand, or who linked the
    /// forge account whose event started it.
    pub actor_user: Option<hod_auth::UserId>,
    /// What lists call it: the pull request's title, else the commit's
    /// subject; empty if neither is known.
    pub title: String,
    /// Who started it: the forge login, or the Hod user's name for a manual
    /// run; empty if the event didn't say.
    pub actor: String,
}

/// The `LISTEN` channel on which every change to a run or its jobs is
/// announced (a trigger on both tables; migration `run_changes`), with
/// `<org id> <run id>` as the payload: once per run per transaction, at
/// commit. [`parse_run_change`] reads the payload.
pub const RUNS_CHANNEL: &str = "hod_runs";

/// The `LISTEN` channel on which a new project is announced, with `<org
/// id> <project name>` as the payload, at commit (KIL-166): open event
/// streams of the org learn of it. [`parse_project_change`] reads the
/// payload.
pub const PROJECTS_CHANNEL: &str = "hod_projects";

/// The org and project name of a [`PROJECTS_CHANNEL`] payload.
pub fn parse_project_change(payload: &str) -> Option<(OrgId, String)> {
    let (org, name) = payload.split_once(' ')?;
    Some((OrgId(org.parse().ok()?), name.to_string()))
}

/// The org and run of a [`RUNS_CHANNEL`] payload. The database wrote it,
/// so the org is one the store has seen.
pub fn parse_run_change(payload: &str) -> Option<(OrgId, Uuid)> {
    let (org, run) = payload.split_once(' ')?;
    Some((OrgId(org.parse().ok()?), run.parse().ok()?))
}

/// A run as stored, without the event and IR.
#[derive(Debug, Clone)]
pub struct Run {
    /// Run ID.
    pub id: Uuid,
    /// Change counter: every update adds one (server-state.md, section 1).
    pub version: i64,
    /// Project name.
    pub project: String,
    /// Project repository URL.
    pub repo_url: String,
    /// Number within the project.
    pub number: i64,
    /// Derived status.
    pub status: RunStatus,
    /// How it ended, once it has.
    pub result: Option<RunResult>,
    /// The run's attempt, from 1: each rerun adds one.
    pub attempt: i32,
    /// What started it.
    pub trigger: String,
    /// Commit.
    pub sha: String,
    /// Full git ref.
    pub git_ref: String,
    /// When it was created.
    pub created_at: OffsetDateTime,
    /// When its first job was assigned.
    pub started_at: Option<OffsetDateTime>,
    /// When its last job ended.
    pub finished_at: Option<OffsetDateTime>,
    /// Whether it was cancelled.
    pub cancelled: bool,
    /// Its concurrency group, if it has one.
    pub group: Option<String>,
    /// What lists call it; empty if unknown.
    pub title: String,
    /// Who started it; empty if unknown.
    pub actor: String,
}

/// A run of a branch's history ([`Store::default_branch_history`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryRun {
    /// Run ID.
    pub id: Uuid,
    /// Number within the project.
    pub number: i64,
    /// Derived status.
    pub status: RunStatus,
    /// How it ended, once it has.
    pub result: Option<RunResult>,
    /// The run's attempt.
    pub attempt: i32,
    /// When its first job was assigned.
    pub started_at: Option<OffsetDateTime>,
    /// When its last job ended.
    pub finished_at: Option<OffsetDateTime>,
}

/// A job as stored.
#[derive(Debug, Clone)]
pub struct Job {
    /// Job ID.
    pub id: Uuid,
    /// Change counter: every update adds one, and so does a change to its
    /// steps or services (server-state.md, section 1).
    pub version: i64,
    /// Job name.
    pub name: String,
    /// Names of the jobs it needs.
    pub needs: Vec<String>,
    /// Runner labels it needs.
    pub runs_on: Vec<String>,
    /// Runner capabilities it needs, such as `dind` for `docker: true`. Jobs
    /// match runners by capability rather than by version (runner-protocol.md,
    /// section 2).
    pub capabilities: Vec<String>,
    /// Its run is protected, so only protected runners take it (KIL-198).
    pub protected: bool,
    /// The job key it is a matrix instance of; empty for a plain job.
    pub matrix_of: String,
    /// Its 1-based place in its matrix; 0 for a plain job.
    pub matrix_index: i32,
    /// Its matrix's `fail_fast`: a failed instance cancels the others.
    pub fail_fast: bool,
    /// Its matrix's `max_parallel`: at most this many instances queued or
    /// with a runner at once; 0 for no limit.
    pub max_parallel: i32,
    /// Its concurrency group, if it has one.
    pub group: Option<String>,
    /// It has joined its group: it is ready, and waits to be admitted.
    pub group_joined: bool,
    /// Its group admitted it: it holds the group until it ends.
    pub group_admitted: bool,
    /// It failed, and its `allow_failure:` allows that: it reads as a
    /// success to the jobs that need it and to the run.
    pub allowed: bool,
    /// Status (server-state.md, section 3).
    pub status: JobStatus,
    /// How it ended, once `ended`.
    pub result: Option<JobResult>,
    /// Why it ended as it did, for programs; `None` on success.
    pub reason_code: Option<ReasonCode>,
    /// Why it ended as it did, for people.
    pub reason: String,
    /// Assignments so far, over all of the run's attempts.
    pub attempt: i32,
    /// The run attempt its current state belongs to.
    pub run_attempt: i32,
    /// When it was queued.
    pub queued_at: Option<OffsetDateTime>,
    /// When it started.
    pub started_at: Option<OffsetDateTime>,
    /// When it ended.
    pub finished_at: Option<OffsetDateTime>,
}

/// What the scheduler needs of a run it has locked.
#[derive(Debug, Clone)]
pub struct LockedRun {
    /// Current status.
    pub status: RunStatus,
    /// Current result.
    pub result: Option<RunResult>,
    /// The event, as encoded `hod.v1.Event`.
    pub event: Vec<u8>,
    /// The pipeline IR snapshot, as encoded `hod.v1.Pipeline`.
    pub pipeline_ir: Vec<u8>,
    /// Whether it was cancelled.
    pub cancelled: bool,
    /// Whether its current run attempt has started.
    pub started: bool,
    /// Its project's name.
    pub project: String,
    /// Its number in the project.
    pub number: i64,
    /// Its commit.
    pub sha: String,
    /// What started it: `push`, `tag`, `pull_request` or `manual`.
    pub trigger: String,
    /// The forge that gets its commit statuses: its project's, as kind and
    /// the repository's `owner/name` there now.
    pub forge: Option<(String, String)>,
    /// Its current attempt, from 1.
    pub attempt: i32,
    /// Its concurrency group, if it has one.
    pub group: Option<String>,
    /// Its group admitted it (in this run attempt).
    pub group_admitted: bool,
    /// How its jobs end once it is cancelled: `cancelled`, or `superseded`
    /// by a newer member of its group.
    pub cancel: Ending,
}

impl LockedRun {
    /// The run is in a concurrency group that hasn't admitted it yet, so
    /// its jobs wait.
    pub fn waiting(&self) -> bool {
        self.group.is_some() && !self.group_admitted && !self.cancelled
    }
}

/// The row [`RunTx::lock_run`] and [`RunTx::try_lock_run`] read: the
/// same columns, so one mapping.
pub(crate) struct LockedRunRow {
    pub(crate) status: String,
    pub(crate) result: Option<String>,
    pub(crate) event: Vec<u8>,
    pub(crate) pipeline_ir: Vec<u8>,
    pub(crate) cancelled_at: Option<OffsetDateTime>,
    pub(crate) started_at: Option<OffsetDateTime>,
    pub(crate) project: String,
    pub(crate) number: i64,
    pub(crate) sha: String,
    pub(crate) trigger: String,
    pub(crate) forge: Option<String>,
    pub(crate) forge_repo: Option<String>,
    pub(crate) attempt: i32,
    pub(crate) concurrency_group: Option<String>,
    pub(crate) group_admitted_at: Option<OffsetDateTime>,
    pub(crate) cancel_code: String,
    pub(crate) cancel_reason: String,
}

impl LockedRunRow {
    pub(crate) fn into_locked(self) -> Result<LockedRun> {
        Ok(LockedRun {
            status: parse(&self.status)?,
            result: parse_opt(self.result.as_deref())?,
            event: self.event,
            pipeline_ir: self.pipeline_ir,
            cancelled: self.cancelled_at.is_some(),
            started: self.started_at.is_some(),
            project: self.project,
            number: self.number,
            sha: self.sha,
            trigger: self.trigger,
            forge: self.forge.zip(self.forge_repo),
            attempt: self.attempt,
            group: self.concurrency_group,
            group_admitted: self.group_admitted_at.is_some(),
            cancel: Ending::new(parse(&self.cancel_code)?, self.cancel_reason),
        })
    }
}

/// How a job (or one attempt of it) ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ending {
    /// How it ended.
    pub result: JobResult,
    /// Reason code; `None` on success.
    pub code: Option<ReasonCode>,
    /// Why, for people; empty on success.
    pub reason: String,
}

impl Ending {
    /// A success.
    pub fn success() -> Ending {
        Ending {
            result: JobResult::Success,
            code: None,
            reason: String::new(),
        }
    }

    /// An ending for a reason code: the code decides the result
    /// ([`ReasonCode::result`]), so the classification lives in one place.
    pub fn new(code: ReasonCode, reason: impl Into<String>) -> Ending {
        Ending {
            result: code.result(),
            code: Some(code),
            reason: reason.into(),
        }
    }
}

/// [`Store::ensure_project`]'s work, in one transaction that locks the rows
/// it decides on.
async fn ensure_project_in(
    tx: &mut sqlx::PgConnection,
    org: OrgId,
    repo: RepoIdentity<'_>,
    key: &str,
    new: &NewProject<'_>,
) -> Result<(Project, bool)> {
    let default_branch = new.default_branch;
    let RepoIdentity::Forge {
        forge,
        id,
        name: forge_repo,
        clone_url,
        project,
    } = repo
    else {
        let found = sqlx::query_as!(
            Project,
            "UPDATE projects SET default_branch = $3
             WHERE org_id = $1 AND repo_key = $2
             RETURNING id, name, repo_url, default_branch, public, forge, forge_repo_id, forge_repo,
                   disconnected_at, disconnected_reason",
            org.0,
            key,
            default_branch
        )
        .fetch_optional(&mut *tx)
        .await?;
        return match found {
            // The key ignores the port and scheme a configured forge is
            // told apart by: a URL that isn't on the forge (another port of
            // its host, say) mustn't run as the forge project, with its
            // secrets and push grants. The caller's transaction rolls back
            // the update.
            Some(p) if p.forge.is_some() => Err(crate::Error::RepoConflict(format!(
                "project {:?} is for {key} on {}, and {:?} isn't on that forge: \
                 run the project, or use its forge's URL",
                p.name,
                p.forge.as_deref().unwrap_or_default(),
                repo.url()
            ))),
            Some(p) => Ok((p, false)),
            None => insert_project(tx, org, repo, key, new)
                .await
                .map(|p| (p, true)),
        };
    };
    // The project with this ID, else one from before its forge knew it.
    let mut target = sqlx::query_scalar!(
        "SELECT id FROM projects WHERE org_id = $1 AND forge = $2 AND forge_repo_id = $3
         FOR UPDATE",
        org.0,
        forge,
        id
    )
    .fetch_optional(&mut *tx)
    .await?;
    if target.is_none()
        && let Some(project) = project
    {
        target = sqlx::query_scalar!(
            "SELECT id FROM projects WHERE org_id = $1 AND id = $2 AND forge IS NULL
             FOR UPDATE",
            org.0,
            project
        )
        .fetch_optional(&mut *tx)
        .await?;
    }
    if target.is_none() {
        target = sqlx::query_scalar!(
            "SELECT id FROM projects WHERE org_id = $1 AND repo_key = $2 AND forge IS NULL
             FOR UPDATE",
            org.0,
            key
        )
        .fetch_optional(&mut *tx)
        .await?;
    }
    // Another project with this name's key: a forge project whose
    // repository had the name before, which gives it up; or one not on the
    // forge, which nothing ties to this repository.
    let holder = sqlx::query!(
        "SELECT id, name, forge FROM projects
         WHERE org_id = $1 AND repo_key = $2 AND id IS DISTINCT FROM $3
         FOR UPDATE",
        org.0,
        key,
        target
    )
    .fetch_optional(&mut *tx)
    .await?;
    if let Some(h) = holder {
        if h.forge.is_none() {
            return Err(crate::Error::RepoConflict(format!(
                "project {:?} is for {key}, which is now {forge} repository {forge_repo} \
                 (ID {id}) of another project: delete one of them",
                h.name
            )));
        }
        sqlx::query!(
            "UPDATE projects SET repo_key = NULL WHERE org_id = $1 AND id = $2",
            org.0,
            h.id
        )
        .execute(&mut *tx)
        .await?;
    }
    let Some(target) = target else {
        return insert_project(tx, org, repo, key, new)
            .await
            .map(|p| (p, true));
    };
    let p = sqlx::query_as!(
        Project,
        "UPDATE projects
         SET forge = $3, forge_repo_id = $4, forge_repo = $5, repo_url = $6, repo_key = $7,
             default_branch = $8
         WHERE org_id = $1 AND id = $2
         RETURNING id, name, repo_url, default_branch, public, forge, forge_repo_id, forge_repo,
                   disconnected_at, disconnected_reason",
        org.0,
        target,
        forge,
        id,
        forge_repo,
        clone_url,
        key,
        default_branch
    )
    .fetch_one(&mut *tx)
    .await?;
    Ok((p, false))
}

/// What a new project is made with.
struct NewProject<'a> {
    /// Its name, unless another repository has it.
    name: &'a str,
    default_branch: &'a str,
    public: bool,
}

/// A new project for `repo`, named `new.name`, or `name-<n>` if another
/// repository already has that name.
async fn insert_project(
    tx: &mut sqlx::PgConnection,
    org: OrgId,
    repo: RepoIdentity<'_>,
    key: &str,
    new: &NewProject<'_>,
) -> Result<Project> {
    let name = new.name;
    let mut n = 1;
    let candidate = loop {
        let candidate = if n == 1 {
            name.to_string()
        } else {
            format!("{name}-{n}")
        };
        let taken = sqlx::query_scalar!(
            r#"SELECT EXISTS (SELECT 1 FROM projects WHERE org_id = $1 AND name = $2) AS "e!""#,
            org.0,
            candidate
        )
        .fetch_one(&mut *tx)
        .await?;
        if !taken {
            break candidate;
        }
        n += 1;
    };
    let (forge, id, forge_repo) = match repo {
        RepoIdentity::Forge {
            forge, id, name, ..
        } => (Some(forge), Some(id), Some(name)),
        RepoIdentity::Url(_) => (None, None, None),
    };
    let project = sqlx::query_as!(
        Project,
        "INSERT INTO projects (org_id, id, name, repo_url, repo_key, default_branch, forge,
                               forge_repo_id, forge_repo, public)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
         RETURNING id, name, repo_url, default_branch, public, forge, forge_repo_id, forge_repo,
                   disconnected_at, disconnected_reason",
        org.0,
        Uuid::now_v7(),
        candidate,
        repo.url(),
        key,
        new.default_branch,
        forge,
        id,
        forge_repo,
        new.public
    )
    .fetch_one(&mut *tx)
    .await?;
    // Every project is made here, so none is missed.
    let payload = format!("{} {}", org.0, project.name);
    sqlx::query!("SELECT pg_notify($1, $2)", PROJECTS_CHANNEL, payload)
        .execute(&mut *tx)
        .await?;
    Ok(project)
}

impl Store {
    /// The project of `repo`, created if it doesn't exist yet (ADR-0023),
    /// and whether this call created it, so a first trigger can tell it
    /// didn't make the project.
    ///
    /// A forge repository is found by its forge ID, and its project takes
    /// the name, clone URL and default branch the forge gave just now. Else
    /// a project from before the forge knew it (no forge ID, the same URL
    /// key) adopts the ID, once. Else a new project is made; one that had
    /// the repository's URL key loses it, since its repository was renamed
    /// away from that name. A repository not on a forge is found by its URL
    /// key: every URL of it (with or without `.git`, another case, ssh or
    /// https) finds the project, which keeps the URL it was made with. A
    /// URL whose key is a forge project's is refused
    /// ([`crate::Error::RepoConflict`]): it isn't on that forge.
    ///
    /// A new project is named `name`, or `name-<n>` if another repository
    /// already has that name. The name never changes after.
    pub async fn ensure_project(
        &self,
        org: OrgId,
        repo: RepoIdentity<'_>,
        name: &str,
        default_branch: &str,
    ) -> Result<(Project, bool)> {
        self.ensure_project_as(org, repo, name, default_branch, false)
            .await
    }

    /// [`Store::ensure_project`], making a new project `public` if it
    /// creates one, in the same transaction. An existing project keeps its
    /// own setting.
    pub async fn ensure_project_as(
        &self,
        org: OrgId,
        repo: RepoIdentity<'_>,
        name: &str,
        default_branch: &str,
        public: bool,
    ) -> Result<(Project, bool)> {
        let key = crate::repo_key(repo.url())?;
        let new = NewProject {
            name,
            default_branch,
            public,
        };
        let mut tries = 0;
        loop {
            let mut tx = self.pool.begin().await?;
            match ensure_project_in(&mut tx, org, repo, &key, &new).await {
                Ok(found) => {
                    tx.commit().await?;
                    return Ok(found);
                }
                // Two first triggers of one repository at once: the later
                // insert fails on what the earlier one took, and the next
                // try finds that project.
                Err(crate::Error::Db(sqlx::Error::Database(e)))
                    if e.is_unique_violation() && tries < 2 =>
                {
                    tries += 1;
                }
                Err(e) => return Err(e),
            }
        }
    }

    /// The project of `repo`, if there is one, without changing anything:
    /// as [`Store::ensure_project`] would find it, a project it would adopt
    /// included.
    pub async fn project_for(&self, org: OrgId, repo: RepoIdentity<'_>) -> Result<Option<Project>> {
        let key = crate::repo_key(repo.url())?;
        if let RepoIdentity::Forge {
            forge, id, project, ..
        } = repo
        {
            let found = sqlx::query_as!(
                Project,
                "SELECT id, name, repo_url, default_branch, public, forge, forge_repo_id, forge_repo,
                    disconnected_at, disconnected_reason
                 FROM projects WHERE org_id = $1 AND forge = $2 AND forge_repo_id = $3",
                org.0,
                forge,
                id
            )
            .fetch_optional(&self.pool)
            .await?;
            if found.is_some() {
                return Ok(found);
            }
            if let Some(project) = project {
                let named = sqlx::query_as!(
                    Project,
                    "SELECT id, name, repo_url, default_branch, public, forge, forge_repo_id,
                            forge_repo, disconnected_at, disconnected_reason
                     FROM projects WHERE org_id = $1 AND id = $2 AND forge IS NULL",
                    org.0,
                    project
                )
                .fetch_optional(&self.pool)
                .await?;
                if named.is_some() {
                    return Ok(named);
                }
            }
        }
        Ok(sqlx::query_as!(
            Project,
            "SELECT id, name, repo_url, default_branch, public, forge, forge_repo_id, forge_repo,
                    disconnected_at, disconnected_reason
             FROM projects
             WHERE org_id = $1 AND repo_key = $2 AND ($3 OR forge IS NULL)",
            org.0,
            key,
            matches!(repo, RepoIdentity::Url(_))
        )
        .fetch_optional(&self.pool)
        .await?)
    }

    /// Marks Not connected, with `reason`, the projects of the
    /// repositories with forge IDs `ids` on `forge`, and with `account`,
    /// every project of a repository of that account there (its `owner`):
    /// the forge's App lost them (design/connect-repository.md, section 7).
    /// A project Not connected already keeps its time and reason. Returns
    /// the names of those it marked.
    pub async fn disconnect_projects(
        &self,
        org: OrgId,
        forge: &str,
        ids: &[i64],
        account: Option<&str>,
        reason: &str,
    ) -> Result<Vec<String>> {
        Ok(sqlx::query_scalar!(
            r#"UPDATE projects
               SET disconnected_at = hod_now(), disconnected_reason = $5
               WHERE org_id = $1 AND forge = $2 AND disconnected_at IS NULL
                 AND (forge_repo_id = ANY($3)
                      OR lower(split_part(forge_repo, '/', 1)) = lower($4::text))
               RETURNING name"#,
            org.0,
            forge,
            ids,
            account,
            reason
        )
        .fetch_all(&self.pool)
        .await?)
    }

    /// Connects again the Not connected projects of the repositories with
    /// forge IDs `ids` on `forge`, and with `account`, those of that
    /// account's repositories that are Not connected for `reason`: the
    /// forge's App can see them again. Returns the names of those it
    /// connected.
    pub async fn reconnect_projects(
        &self,
        org: OrgId,
        forge: &str,
        ids: &[i64],
        account: Option<(&str, &str)>,
    ) -> Result<Vec<String>> {
        let (account, reason) = account.unzip();
        Ok(sqlx::query_scalar!(
            r#"UPDATE projects
               SET disconnected_at = NULL, disconnected_reason = NULL
               WHERE org_id = $1 AND forge = $2 AND disconnected_at IS NOT NULL
                 AND (forge_repo_id = ANY($3)
                      OR (lower(split_part(forge_repo, '/', 1)) = lower($4::text)
                          AND disconnected_reason = $5::text))
               RETURNING name"#,
            org.0,
            forge,
            ids,
            account,
            reason
        )
        .fetch_all(&self.pool)
        .await?)
    }

    /// Starts a transaction for changing runs and jobs in `org`.
    pub async fn begin(&self, org: OrgId) -> Result<RunTx> {
        Ok(RunTx {
            tx: self.pool.begin().await?,
            org,
        })
    }

    /// A run and its jobs (sorted by name), if it exists in `org`.
    pub async fn get_run(&self, org: OrgId, id: Uuid) -> Result<Option<(Run, Vec<Job>)>> {
        let Some(run) = self
            .list(org, &RunFilter::default(), Some(id), None, 1)
            .await?
            .pop()
        else {
            return Ok(None);
        };
        let mut conn = self.pool.acquire().await?;
        let jobs = jobs(&mut conn, org, id).await?;
        Ok(Some((run, jobs)))
    }

    /// A run and its jobs, by project name and run number.
    pub async fn get_run_by_number(
        &self,
        org: OrgId,
        project: &str,
        number: i64,
    ) -> Result<Option<(Run, Vec<Job>)>> {
        let id = sqlx::query_scalar!(
            r#"SELECT r.id FROM runs r
               JOIN projects p ON p.org_id = r.org_id AND p.id = r.project_id
               WHERE r.org_id = $1 AND p.name = $2 AND r.number = $3"#,
            org.0,
            project,
            number
        )
        .fetch_optional(&self.pool)
        .await?;
        match id {
            Some(id) => self.get_run(org, id).await,
            None => Ok(None),
        }
    }

    /// The runs of commit `sha` in project `project`, oldest first.
    pub async fn runs_of_commit(&self, org: OrgId, project: Uuid, sha: &str) -> Result<Vec<Uuid>> {
        Ok(sqlx::query_scalar!(
            r#"SELECT id FROM runs
               WHERE org_id = $1 AND project_id = $2 AND sha = $3
               ORDER BY number"#,
            org.0,
            project,
            sha
        )
        .fetch_all(&self.pool)
        .await?)
    }

    /// Whether run `run` is in project `project`.
    pub async fn run_is_in_project(&self, org: OrgId, run: Uuid, project: Uuid) -> Result<bool> {
        Ok(sqlx::query_scalar!(
            r#"SELECT EXISTS (SELECT 1 FROM runs
                              WHERE org_id = $1 AND id = $2 AND project_id = $3) AS "e!""#,
            org.0,
            run,
            project
        )
        .fetch_one(&self.pool)
        .await?)
    }

    /// The project named `name` in `org`, if it exists.
    pub async fn project(&self, org: OrgId, name: &str) -> Result<Option<Project>> {
        Ok(sqlx::query_as!(
            Project,
            "SELECT id, name, repo_url, default_branch, public, forge, forge_repo_id, forge_repo,
                    disconnected_at, disconnected_reason
             FROM projects
             WHERE org_id = $1 AND name = $2",
            org.0,
            name
        )
        .fetch_optional(&self.pool)
        .await?)
    }

    /// An org's projects that `visible` keeps, sorted by name; with `repo`,
    /// only the project of the repository that URL names.
    pub async fn list_projects(
        &self,
        org: OrgId,
        visible: &Visible,
        repo: Option<&str>,
    ) -> Result<Vec<Project>> {
        let key = repo.map(crate::repo_key).transpose()?;
        Ok(sqlx::query_as!(
            Project,
            "SELECT id, name, repo_url, default_branch, public, forge, forge_repo_id, forge_repo,
                    disconnected_at, disconnected_reason
             FROM projects
             WHERE org_id = $1 AND ($2::uuid[] IS NULL OR id = ANY($2))
               AND ($3::text IS NULL OR repo_key = $3)
             ORDER BY name",
            org.0,
            visible.ids(),
            key
        )
        .fetch_all(&self.pool)
        .await?)
    }

    /// Up to `limit` runs that match `filter`, newest first, older than
    /// `before` when it is given.
    pub async fn list_runs(
        &self,
        org: OrgId,
        filter: &RunFilter<'_>,
        before: Option<Uuid>,
        limit: i64,
    ) -> Result<Vec<Run>> {
        self.list(org, filter, None, before, limit).await
    }

    async fn list(
        &self,
        org: OrgId,
        filter: &RunFilter<'_>,
        id: Option<Uuid>,
        before: Option<Uuid>,
        limit: i64,
    ) -> Result<Vec<Run>> {
        let (status_in, result_in) = filter.states.map(state_sets).unzip();
        let text = filter.text;
        let branch_not = filter.branch_not.map(branch_glob);
        let rows = sqlx::query!(
            r#"SELECT r.id, r.version, p.name AS project, p.repo_url, r.number, r.status, r.result,
                      r.attempt, r.trigger,
                      r.sha, r.ref, r.created_at, r.started_at, r.finished_at, r.cancelled_at,
                      r.concurrency_group, r.title, r.actor
               FROM runs r JOIN projects p ON p.org_id = r.org_id AND p.id = r.project_id
               WHERE r.org_id = $1
                 AND ($2::text IS NULL OR p.name = $2)
                 AND ($3::uuid IS NULL OR r.id = $3)
                 AND ($4::uuid IS NULL OR r.id < $4)
                 AND ($6::text IS NULL OR r.ref = $6)
                 AND ($7::text IS NULL OR r.sha = $7)
                 AND ($8::uuid[] IS NULL OR r.project_id = ANY($8))
                 AND ($9::text[] IS NULL OR r.status = ANY($9) OR r.result = ANY($10::text[]))
                 AND ($11::text IS NULL OR r.trigger = $11)
                 AND ($12::uuid IS NULL OR r.actor_user_id = $12)
                 AND (NOT $13::bool
                      OR r.number = $14::bigint
                      OR r.sha LIKE $15::text || '%'
                      OR r.ref ILIKE $16::text
                      OR r.title ILIKE $16::text)
                 AND ($17::text IS NULL OR r.ref NOT LIKE $17)
               ORDER BY r.id DESC
               LIMIT $5"#,
            org.0,
            filter.project,
            id,
            before,
            limit,
            filter.git_ref,
            filter.sha,
            filter.projects,
            status_in as Option<Vec<&str>>,
            result_in as Option<Vec<&str>>,
            filter.trigger,
            filter.actor_user,
            text.is_some(),
            text.and_then(|t| t.number),
            text.and_then(|t| t.sha_prefix.as_deref()),
            text.and_then(|t| t.contains.as_deref()),
            branch_not
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|r| {
                Ok(Run {
                    id: r.id,
                    version: r.version,
                    project: r.project,
                    repo_url: r.repo_url,
                    number: r.number,
                    status: parse(&r.status)?,
                    result: parse_opt(r.result.as_deref())?,
                    attempt: r.attempt,
                    trigger: r.trigger,
                    sha: r.sha,
                    git_ref: r.r#ref,
                    created_at: r.created_at,
                    started_at: r.started_at,
                    finished_at: r.finished_at,
                    cancelled: r.cancelled_at.is_some(),
                    group: r.concurrency_group,
                    title: r.title,
                    actor: r.actor,
                })
            })
            .collect()
    }

    /// The last `n` runs on each of `projects`' default branches, newest
    /// first, by project ID.
    pub async fn default_branch_history(
        &self,
        org: OrgId,
        projects: &[Uuid],
        n: i64,
    ) -> Result<std::collections::HashMap<Uuid, Vec<HistoryRun>>> {
        let rows = sqlx::query!(
            r#"SELECT p.id AS project_id, h.id AS "id!", h.number AS "number!",
                      h.status AS "status!", h.result, h.attempt AS "attempt!", h.started_at,
                      h.finished_at
               FROM projects p
               CROSS JOIN LATERAL (
                 SELECT r.id, r.number, r.status, r.result, r.attempt, r.started_at, r.finished_at
                 FROM runs r
                 WHERE r.org_id = p.org_id AND r.project_id = p.id
                   AND r.ref = 'refs/heads/' || p.default_branch
                 ORDER BY r.id DESC
                 LIMIT $3
               ) h
               WHERE p.org_id = $1 AND p.id = ANY($2)
               ORDER BY p.id, h.id DESC"#,
            org.0,
            projects,
            n
        )
        .fetch_all(&self.pool)
        .await?;
        let mut out: std::collections::HashMap<Uuid, Vec<HistoryRun>> = Default::default();
        for r in rows {
            out.entry(r.project_id).or_default().push(HistoryRun {
                id: r.id,
                number: r.number,
                status: parse(&r.status)?,
                result: parse_opt(r.result.as_deref())?,
                attempt: r.attempt,
                started_at: r.started_at,
                finished_at: r.finished_at,
            });
        }
        Ok(out)
    }

    /// The jobs of each of `runs`, by run, each run's sorted as
    /// [`Store::get_run`] sorts them: one query for a whole page of a list.
    pub async fn jobs_of_runs(
        &self,
        org: OrgId,
        runs: &[Uuid],
    ) -> Result<std::collections::HashMap<Uuid, Vec<Job>>> {
        let mut conn = self.pool.acquire().await?;
        let mut out: std::collections::HashMap<Uuid, Vec<Job>> = Default::default();
        for (run, job) in jobs_where(&mut conn, org, runs).await? {
            out.entry(run).or_default().push(job);
        }
        Ok(out)
    }
}

async fn jobs(conn: &mut sqlx::PgConnection, org: OrgId, run: Uuid) -> Result<Vec<Job>> {
    Ok(jobs_where(conn, org, &[run])
        .await?
        .into_iter()
        .map(|(_, j)| j)
        .collect())
}

/// The jobs of `runs`, with their run, each run's sorted by name with
/// matrix instances in order.
async fn jobs_where(
    conn: &mut sqlx::PgConnection,
    org: OrgId,
    runs: &[Uuid],
) -> Result<Vec<(Uuid, Job)>> {
    let rows = sqlx::query!(
        r#"SELECT run_id, id, version, name, needs, runs_on, capabilities, protected, matrix_of,
                  matrix_index,
                  fail_fast, max_parallel, concurrency_group,
                  group_joined_at IS NOT NULL AS "joined!",
                  group_admitted_at IS NOT NULL AS "admitted!", allowed_failure, status, result,
                  reason_code, reason, attempt, run_attempt, queued_at, started_at, finished_at
           FROM jobs WHERE org_id = $1 AND run_id = ANY($2)
           ORDER BY run_id, CASE matrix_of WHEN '' THEN name ELSE matrix_of END, matrix_index,
                    name"#,
        org.0,
        runs
    )
    .fetch_all(conn)
    .await?;
    rows.into_iter()
        .map(|r| {
            Ok((
                r.run_id,
                Job {
                    id: r.id,
                    version: r.version,
                    name: r.name,
                    needs: r.needs,
                    runs_on: r.runs_on,
                    capabilities: r.capabilities,
                    protected: r.protected,
                    matrix_of: r.matrix_of,
                    matrix_index: r.matrix_index,
                    fail_fast: r.fail_fast,
                    max_parallel: r.max_parallel,
                    group: r.concurrency_group,
                    group_joined: r.joined,
                    group_admitted: r.admitted,
                    allowed: r.allowed_failure,
                    status: parse(&r.status)?,
                    result: parse_opt(r.result.as_deref())?,
                    reason_code: parse_opt(r.reason_code.as_deref())?,
                    reason: r.reason,
                    attempt: r.attempt,
                    run_attempt: r.run_attempt,
                    queued_at: r.queued_at,
                    started_at: r.started_at,
                    finished_at: r.finished_at,
                },
            ))
        })
        .collect()
}

/// A transaction over one org's runs and jobs. Dropped without
/// [`RunTx::commit`], it rolls back.
pub struct RunTx {
    pub(crate) tx: Transaction<'static, Postgres>,
    pub(crate) org: OrgId,
}

impl RunTx {
    /// Creates a run and its `pending` jobs. Returns the run's ID and number.
    pub async fn create_run(&mut self, run: NewRun) -> Result<(Uuid, i64)> {
        let org = self.org.0;
        let number = sqlx::query_scalar!(
            r#"UPDATE projects SET next_run_number = next_run_number + 1
               WHERE org_id = $1 AND id = $2
               RETURNING next_run_number - 1 AS "number!""#,
            org,
            run.project_id
        )
        .fetch_one(&mut *self.tx)
        .await?;
        let id = Uuid::now_v7();
        sqlx::query!(
            r#"INSERT INTO runs (org_id, id, project_id, number, status, trigger, sha, ref,
                                 event, pipeline_ir, concurrency_group, concurrency_policy,
                                 group_joined_at, actor_user_id, title, actor)
               VALUES ($1, $2, $3, $4, 'queued', $5, $6, $7, $8, $9, $10, $11,
                       CASE WHEN $10::text IS NULL THEN NULL ELSE hod_now() END, $12, $13, $14)"#,
            org,
            id,
            run.project_id,
            number,
            run.trigger,
            run.sha,
            run.git_ref,
            run.event,
            run.pipeline_ir,
            run.group.as_ref().map(|g| g.0.as_str()),
            run.group.as_ref().map(|g| g.1.as_str()),
            run.actor_user.map(hod_auth::UserId::as_uuid),
            run.title,
            run.actor
        )
        .execute(&mut *self.tx)
        .await?;
        for job in run.jobs {
            // A job in a concurrency group isn't requeued once started: its
            // runner may still be at it (ARCHITECTURE.md, runners).
            let error = job.error.map(|e| Ending::new(ReasonCode::Expression, e));
            sqlx::query!(
                r#"INSERT INTO jobs (org_id, id, run_id, name, needs, runs_on, capabilities,
                                     matrix_of, matrix_index, fail_fast, max_parallel,
                                     concurrency_group, concurrency_policy, retry_running,
                                     timeout_ms, alone, status, result, reason_code, reason,
                                     finished_at, post_ms, credentialed, fresh, protected)
                   VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $12::text IS NULL,
                           $17, $18, CASE WHEN $14::text IS NULL THEN 'pending' ELSE 'ended' END,
                           $14, $15, coalesce($16, ''),
                           CASE WHEN $14::text IS NULL THEN NULL ELSE hod_now() END, $19, $20, $21, $22)"#,
                org,
                Uuid::now_v7(),
                id,
                job.name,
                &job.needs,
                &job.runs_on,
                &job.capabilities,
                job.matrix_of,
                job.matrix_index,
                job.fail_fast,
                job.max_parallel,
                job.group.as_ref().map(|g| g.0.as_str()),
                job.group.as_ref().map(|g| g.1.as_str()),
                error.as_ref().map(|e| e.result.as_str()),
                error.as_ref().and_then(|e| e.code.map(ReasonCode::as_str)),
                error.as_ref().map(|e| e.reason.as_str()),
                job.timeout_ms,
                job.alone,
                job.post_ms,
                job.credentialed,
                job.fresh,
                job.protected
            )
            .execute(&mut *self.tx)
            .await?;
        }
        Ok((id, number))
    }

    /// Locks a run until the transaction ends, so changes to its jobs are
    /// decided one at a time. `None` if it doesn't exist in this org.
    pub async fn lock_run(&mut self, run: Uuid) -> Result<Option<LockedRun>> {
        let row = sqlx::query_as!(
            LockedRunRow,
            r#"SELECT r.status, r.result, r.event, r.pipeline_ir, r.cancelled_at, r.started_at,
                      p.name AS project, r.number, r.sha, r.trigger, p.forge, p.forge_repo,
                      r.attempt, r.concurrency_group, r.group_admitted_at, r.cancel_code,
                      r.cancel_reason
               FROM runs r JOIN projects p ON p.org_id = r.org_id AND p.id = r.project_id
               WHERE r.org_id = $1 AND r.id = $2 FOR UPDATE OF r"#,
            self.org.0,
            run
        )
        .fetch_optional(&mut *self.tx)
        .await?;
        row.map(LockedRunRow::into_locked).transpose()
    }

    /// The server's time as this transaction sees it: `hod_now()`, which
    /// is the same for every statement in the transaction, so it equals the
    /// `finished_at` of a job ended in it.
    pub async fn now(&mut self) -> Result<OffsetDateTime> {
        Ok(sqlx::query_scalar!(r#"SELECT hod_now() AS "now!""#)
            .fetch_one(&mut *self.tx)
            .await?)
    }

    /// The run's jobs, sorted by job key, a matrix's instances in order.
    pub async fn jobs(&mut self, run: Uuid) -> Result<Vec<Job>> {
        jobs(&mut self.tx, self.org, run).await
    }

    /// Queues a pending job, stamping `queued_at`.
    pub async fn queue_job(&mut self, job: Uuid) -> Result<()> {
        sqlx::query!(
            r#"UPDATE jobs SET status = 'queued', queued_at = hod_now(), version = version + 1
               WHERE org_id = $1 AND id = $2 AND status <> 'ended'"#,
            self.org.0,
            job
        )
        .execute(&mut *self.tx)
        .await?;
        Ok(())
    }

    /// Holds a pending or queued job back as `waiting`: its matrix already
    /// has `max_parallel` instances queued or with a runner, or, with
    /// `join`, it is ready and joins its concurrency group, to wait until
    /// the group admits it.
    pub async fn wait_job(&mut self, job: Uuid, join: bool) -> Result<()> {
        sqlx::query!(
            r#"UPDATE jobs SET status = 'waiting', queued_at = NULL,
                   group_joined_at = CASE WHEN $3 THEN coalesce(group_joined_at, hod_now())
                                          ELSE group_joined_at END,
                   version = version + 1
               WHERE org_id = $1 AND id = $2 AND status IN ('pending', 'queued', 'waiting')"#,
            self.org.0,
            job,
            join
        )
        .execute(&mut *self.tx)
        .await?;
        Ok(())
    }

    /// Marks a job that is with a runner `canceling`, until the runner has
    /// stopped it; it then ends as `why` says (a `cancelled` result), not
    /// as the runner reports it.
    pub async fn set_canceling(&mut self, job: Uuid, why: &Ending) -> Result<()> {
        sqlx::query!(
            r#"UPDATE jobs SET status = 'canceling', cancel_code = $3, cancel_reason = $4,
                   version = version + 1
               WHERE org_id = $1 AND id = $2 AND status <> 'ended'"#,
            self.org.0,
            job,
            why.code.map(ReasonCode::as_str),
            why.reason
        )
        .execute(&mut *self.tx)
        .await?;
        Ok(())
    }

    /// Ends a job that isn't leased (decided without running, or cancelled
    /// before it was assigned).
    pub async fn end_job(&mut self, job: Uuid, end: &Ending) -> Result<()> {
        sqlx::query!(
            r#"UPDATE jobs SET status = 'ended', result = $3, reason_code = $4, reason = $5,
                   finished_at = hod_now(), version = version + 1
               WHERE org_id = $1 AND id = $2 AND status <> 'ended'"#,
            self.org.0,
            job,
            end.result.as_str(),
            end.code.map(ReasonCode::as_str),
            end.reason
        )
        .execute(&mut *self.tx)
        .await?;
        Ok(())
    }

    /// Sets a run's status and result. `started_at` is stamped the first
    /// time `started` is true, and `finished_at` when the run has ended.
    pub async fn set_run_status(
        &mut self,
        run: Uuid,
        status: RunStatus,
        result: Option<RunResult>,
        started: bool,
    ) -> Result<()> {
        sqlx::query!(
            r#"UPDATE runs SET status = $3, result = $4,
                   started_at = CASE WHEN $5 THEN coalesce(started_at, hod_now()) ELSE started_at END,
                   finished_at = CASE WHEN $3 = 'ended' THEN coalesce(finished_at, hod_now())
                                      ELSE NULL END,
                   version = version + 1
               WHERE org_id = $1 AND id = $2"#,
            self.org.0,
            run,
            status.as_str(),
            result.map(RunResult::as_str),
            started
        )
        .execute(&mut *self.tx)
        .await?;
        Ok(())
    }

    /// Starts the run's next attempt, for a rerun: the attempt goes up by
    /// one, the run is no longer cancelled, and it starts and finishes
    /// again. Returns the new attempt.
    pub async fn next_run_attempt(&mut self, run: Uuid) -> Result<i32> {
        Ok(sqlx::query_scalar!(
            r#"UPDATE runs SET attempt = attempt + 1, cancelled_at = NULL, started_at = NULL,
                   finished_at = NULL, cancel_code = DEFAULT, cancel_reason = DEFAULT,
                   group_joined_at = CASE WHEN concurrency_group IS NULL THEN NULL
                                          ELSE hod_now() END,
                   group_admitted_at = NULL, version = version + 1
               WHERE org_id = $1 AND id = $2
               RETURNING attempt"#,
            self.org.0,
            run
        )
        .fetch_one(&mut *self.tx)
        .await?)
    }

    /// Puts an ended job back to `pending` for run attempt `run_attempt`:
    /// its result, reason, timestamps, files and output values are cleared. Its attempt
    /// count, attempt rows, steps and logs stay.
    pub async fn reset_job(&mut self, job: Uuid, run_attempt: i32) -> Result<()> {
        sqlx::query!(
            "DELETE FROM job_files WHERE org_id = $1 AND job_id = $2",
            self.org.0,
            job
        )
        .execute(&mut *self.tx)
        .await?;
        sqlx::query!(
            "DELETE FROM job_output_values WHERE org_id = $1 AND job_id = $2",
            self.org.0,
            job
        )
        .execute(&mut *self.tx)
        .await?;
        sqlx::query!(
            r#"UPDATE jobs SET status = 'pending', result = NULL, reason_code = NULL, reason = '',
                   run_attempt = $3,
                   queued_at = NULL, started_at = NULL, finished_at = NULL,
                   group_joined_at = NULL, group_admitted_at = NULL, cancel_code = NULL,
                   cancel_reason = '', allowed_failure = false, version = version + 1
               WHERE org_id = $1 AND id = $2 AND status = 'ended'"#,
            self.org.0,
            job,
            run_attempt
        )
        .execute(&mut *self.tx)
        .await?;
        Ok(())
    }

    /// Marks a run that hasn't ended cancelled: its jobs end as `why` says
    /// (`cancelled` or `superseded`). Idempotent: the first cancel's reason
    /// stays.
    pub async fn mark_cancelled(&mut self, run: Uuid, why: &Ending) -> Result<()> {
        sqlx::query!(
            r#"UPDATE runs SET cancelled_at = hod_now(), cancel_code = $3, cancel_reason = $4,
                   version = version + 1
               WHERE org_id = $1 AND id = $2 AND status <> 'ended' AND cancelled_at IS NULL"#,
            self.org.0,
            run,
            why.code.map_or("cancelled", ReasonCode::as_str),
            why.reason
        )
        .execute(&mut *self.tx)
        .await?;
        Ok(())
    }

    /// Commits.
    pub async fn commit(self) -> Result<()> {
        self.tx.commit().await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{RunState, TextQuery, branch_glob, state_sets};

    #[test]
    fn text_queries() {
        assert_eq!(TextQuery::parse("  "), None);
        assert_eq!(
            TextQuery::parse("#12"),
            Some(TextQuery {
                number: Some(12),
                ..TextQuery::default()
            })
        );
        // `#` and something that isn't a number names no run.
        assert_eq!(TextQuery::parse("#x").unwrap().number, Some(-1));
        let q = TextQuery::parse("1234").unwrap();
        assert_eq!(
            (q.number, q.sha_prefix.as_deref(), q.contains.as_deref()),
            (Some(1234), Some("1234"), Some("%1234%"))
        );
        let q = TextQuery::parse("3F2A9c1").unwrap();
        assert_eq!((q.number, q.sha_prefix.as_deref()), (None, Some("3f2a9c1")));
        assert_eq!(
            TextQuery::parse("abc").unwrap().sha_prefix,
            None,
            "too short"
        );
        assert_eq!(
            TextQuery::parse("50%_off\\").unwrap().contains.as_deref(),
            Some("%50\\%\\_off\\\\%")
        );
    }

    #[test]
    fn branch_globs() {
        assert_eq!(branch_glob("renovate/*"), "refs/heads/renovate/%");
        assert_eq!(branch_glob("a_b"), "refs/heads/a\\_b");
    }

    #[test]
    fn states() {
        let (status, result) = state_sets(&[RunState::Waiting, RunState::Failed]);
        assert_eq!(
            (status, result),
            (vec!["queued", "waiting"], vec!["failure"])
        );
        assert_eq!(RunState::parse("passed"), Some(RunState::Passed));
        assert_eq!(RunState::parse("success"), None);
    }
}
