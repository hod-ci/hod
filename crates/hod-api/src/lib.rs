//! The public REST API's types (design/rest-api.md): what `hod-server`
//! serves under `/api/v1` and what the `hod` CLI sends and reads. JSON is
//! snake_case, timestamps are RFC 3339, and requests reject unknown fields.
//!
//! The OpenAPI document is generated from these types (the `openapi`
//! feature) and committed as `api/openapi.json`.

mod error;
mod rows;
#[cfg(feature = "client")]
mod tls;
pub use error::Chain;
pub use rows::{
    GroupKind, LIVE_EVENT, LogBucket, LogColor, LogGroup, LogGroups, LogHit, LogLive, LogMark,
    LogOverview, LogRow, LogRows, LogRowsEvent, LogSearch, LogSpan, LogStyle, MarkLevel,
    ROWS_EVENT,
};
#[cfg(feature = "client")]
pub use tls::TlsArgs;

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

/// The path prefix of every API route.
pub const PREFIX: &str = "/api/v1";

/// Response header of the job log endpoint: the offset to read from next.
pub const LOG_NEXT_OFFSET: &str = "hod-log-next-offset";
/// Response header of the job log endpoint: `true` once the job has ended
/// and the response reaches the end of its log.
pub const LOG_COMPLETE: &str = "hod-log-complete";

/// `GET …/jobs/{job}/log/stream`: the SSE event carrying log text
/// ([`LogText`]). Its `id` is the byte offset after it: send it back as
/// `Last-Event-ID` to resume.
pub const LOG_EVENT: &str = "log";
/// `GET …/jobs/{job}/log/stream`: the SSE event that ends the stream
/// ([`LogEnd`]).
pub const LOG_END_EVENT: &str = "end";

/// `GET /orgs/{org}/events`: the first SSE event ([`Hello`]). A client
/// refetches what it shows after it, so nothing missed while it was away
/// stays missed.
pub const HELLO_EVENT: &str = "hello";
/// `GET /orgs/{org}/events`: a run changed ([`RunHint`]).
pub const RUN_EVENT: &str = "run";
/// `GET /orgs/{org}/events`: a job changed ([`JobHint`]).
pub const JOB_EVENT: &str = "job";
/// `GET /orgs/{org}/events`: a project was created ([`ProjectHint`]).
pub const PROJECT_EVENT: &str = "project";
/// `GET /orgs/{org}/events`: the client may have missed changes (it fell
/// behind, or the server lost its database's announcements): refetch what
/// is shown. Its data is `{}`.
pub const RESYNC_EVENT: &str = "resync";

/// The data of a [`HELLO_EVENT`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Hello {
    /// The server's time, so a client can count a running job's time
    /// without trusting its own clock.
    #[serde(with = "time::serde::rfc3339")]
    #[cfg_attr(feature = "openapi", schema(value_type = String, format = DateTime))]
    pub server_time: OffsetDateTime,
}

/// The data of a [`PROJECT_EVENT`]: a project created in the org, by
/// `POST /orgs/{org}/projects` or by its repository's first run. The
/// project itself is fetched from `GET /orgs/{org}/projects`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ProjectHint {
    /// Project name.
    pub name: String,
}

/// The data of a [`RUN_EVENT`]: a run's new version and the fields a run
/// list shows. Anything else is fetched from `GET …/runs/{number}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct RunHint {
    /// Run ID (a UUID).
    pub id: String,
    /// Project name.
    pub project: String,
    /// Run number within the project.
    pub number: i64,
    /// Its version now ([`Run::version`]).
    pub version: i64,
    /// Status.
    pub status: RunStatus,
    /// How it ended; `null` until it has.
    pub result: Option<RunResult>,
    /// The run's attempt.
    pub attempt: i32,
    /// When its first job was assigned.
    #[serde(with = "time::serde::rfc3339::option")]
    #[cfg_attr(feature = "openapi", schema(value_type = Option<String>, format = DateTime))]
    pub started_at: Option<OffsetDateTime>,
    /// When its last job ended.
    #[serde(with = "time::serde::rfc3339::option")]
    #[cfg_attr(feature = "openapi", schema(value_type = Option<String>, format = DateTime))]
    pub finished_at: Option<OffsetDateTime>,
}

/// The data of a [`JOB_EVENT`]: a job's new version and the fields a run's
/// job list shows. Steps, attempts and outputs are fetched from
/// `GET …/jobs/{job}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct JobHint {
    /// Job ID (a UUID).
    pub id: String,
    /// Its run's ID.
    pub run: String,
    /// Job name.
    pub name: String,
    /// Its version now ([`Job::version`]).
    pub version: i64,
    /// Status.
    pub status: JobStatus,
    /// How it ended; `null` until it has.
    pub result: Option<JobResult>,
    /// Assignments so far.
    pub attempt: i32,
    /// When it started.
    #[serde(with = "time::serde::rfc3339::option")]
    #[cfg_attr(feature = "openapi", schema(value_type = Option<String>, format = DateTime))]
    pub started_at: Option<OffsetDateTime>,
    /// When it ended.
    #[serde(with = "time::serde::rfc3339::option")]
    #[cfg_attr(feature = "openapi", schema(value_type = Option<String>, format = DateTime))]
    pub finished_at: Option<OffsetDateTime>,
}

/// The data of a [`LOG_EVENT`]: log text, which starts at `offset` in the
/// attempt's log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct LogText {
    /// Where the text starts in the log, in bytes.
    pub offset: u64,
    /// The text, ANSI codes kept. Invalid UTF-8 becomes U+FFFD; offsets
    /// still count the log's bytes.
    pub text: String,
}

/// The data of a [`LOG_END_EVENT`]: the attempt has ended and its whole
/// log has been sent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct LogEnd {
    /// The attempt.
    pub attempt: i32,
    /// How it ended; `null` if it never ran.
    pub result: Option<JobResult>,
}

/// The media type of error responses (RFC 9457).
pub const PROBLEM_JSON: &str = "application/problem+json";

/// The runner capability `docker: true` jobs need: the runner starts a Docker
/// daemon per job (`hod runner start --allow-docker`, ADR-0012).
pub const CAPABILITY_DIND: &str = "dind";

/// `GET /api/v1/server`: what the server is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ServerInfo {
    /// Hod version of the server.
    pub version: String,
    /// Where the source of this version is. The server is AGPL-3.0-only, so
    /// whoever runs a modified one offers its source here.
    pub source: String,
    /// The server's org, used when a client doesn't name one.
    pub org: String,
}

/// `POST /api/v1/sessions/codes`: a one-time code that signs a browser in
/// (`hod ui`). Experimental.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct LoginCode {
    /// The code, starting with `hod_login_`. Works once.
    pub code: String,
    /// When it stops working: a minute after it was made.
    #[serde(with = "time::serde::rfc3339")]
    #[cfg_attr(feature = "openapi", schema(value_type = String, format = DateTime))]
    pub expires_at: OffsetDateTime,
}

/// A provider people sign in with: `/login/<name>` starts it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct SignInProvider {
    /// Its name in `/login/<name>`.
    pub name: String,
    /// `github` (Hod's GitHub App) or `oidc`.
    pub kind: String,
}

/// `GET /api/v1/sessions/providers`: the providers people sign in with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct SignInProviders {
    /// GitHub first, then the OIDC providers in config order.
    pub providers: Vec<SignInProvider>,
}

/// A signed-in user's role in an org.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Membership {
    /// Org name.
    pub org: String,
    /// The user's role there.
    pub role: OrgRole,
}

/// `GET /api/v1/sessions/current`: who the caller is. Experimental.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct CurrentSession {
    /// The signed-in user; absent for the admin token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<User>,
    /// May do anything in every org.
    pub server_admin: bool,
    /// The orgs the user has a role in, by name. Empty for a user nobody
    /// has given a role yet.
    pub orgs: Vec<Membership>,
    /// The provider the session signed in through, which step-up sends the
    /// user back to. Absent for sessions from login codes or the admin
    /// token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
}

/// `POST /api/v1/sessions`: sign a browser in, with exactly one of a login
/// code or the admin token. Experimental.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct SignIn {
    /// A code from `POST /sessions/codes`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    /// The admin token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
}

/// `GET /api/v1/runner-downloads`: the hod-runner builds this server
/// hands out, for `hod runner start` to install the server's own version.
/// Needs no token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct RunnerDownloads {
    /// Hod version of the server, and so of these builds.
    pub version: String,
    /// One build per target; empty when the server has none.
    pub downloads: Vec<RunnerDownload>,
}

/// One hod-runner build: `GET /api/v1/runner-downloads/{target}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct RunnerDownload {
    /// Rust target triple, such as `x86_64-unknown-linux-musl`.
    pub target: String,
    /// SHA-256 of the binary, in hex.
    pub sha256: String,
    /// Its size in bytes.
    pub size: u64,
}

/// `POST /api/v1/orgs/{org}/runs`: start a manual run of a repository at a
/// commit. The project is created on the first trigger for a repository URL.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct TriggerRun {
    /// Repository URL to fetch, for example `https://github.com/acme/app`.
    /// The server only accepts the URL schemes it is configured for (https
    /// by default). Give this or `project`, not both.
    #[serde(default)]
    pub repo_url: String,
    /// The project whose repository to run, wherever it is now: a project
    /// on a forge follows its repository through renames (ADR-0023). Give
    /// this or `repo_url`, not both.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub project: String,
    /// Full commit SHA (40 lowercase hex characters). SHA-256 repositories
    /// aren't supported yet. It must be the commit `ref` points to now, or
    /// the run is refused: a commit can't run as a ref it isn't the tip of.
    /// Empty or absent: that commit, which the server reads from the
    /// repository.
    #[serde(default)]
    pub sha: String,
    /// Branch or tag the run is for: `main`, `refs/heads/main` or
    /// `refs/tags/v1.0`. Empty or absent means the repository's default
    /// branch.
    #[serde(rename = "ref", default)]
    pub git_ref: String,
}

/// A run: one execution of a project's pipeline for an event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Run {
    /// Run ID (a UUID).
    pub id: String,
    /// Change counter: every change to the run adds one. Live updates
    /// ([`RunHint`]) older than the version held can be dropped.
    #[serde(default)]
    pub version: i64,
    /// Org name.
    pub org: String,
    /// Project name.
    pub project: String,
    /// Run number, counting from 1 within the project.
    pub number: i64,
    /// Repository URL of the project.
    pub repo_url: String,
    /// Derived from the jobs (design/server-state.md, section 3).
    pub status: RunStatus,
    /// How it ended; `null` until it has.
    pub result: Option<RunResult>,
    /// The run's attempt, from 1: rerunning its failed jobs starts the next.
    pub attempt: i32,
    /// What started the run: the event type, `manual`, `push`, `tag` or
    /// `pull_request`.
    pub trigger: String,
    /// Commit the run builds.
    pub sha: String,
    /// Full git ref, for example `refs/heads/main`.
    #[serde(rename = "ref")]
    pub git_ref: String,
    /// What lists call the run: the pull request's title, else the commit's
    /// subject. Empty for runs from before it was kept.
    #[serde(default)]
    pub title: String,
    /// Who started the run: the forge login for a webhook's run, the Hod
    /// user's name (or `admin`) for a manual one; empty if unknown.
    #[serde(default)]
    pub actor: String,
    /// When the run was created.
    #[serde(with = "time::serde::rfc3339")]
    #[cfg_attr(feature = "openapi", schema(value_type = String, format = DateTime))]
    pub created_at: OffsetDateTime,
    /// When its first job was assigned.
    #[serde(with = "time::serde::rfc3339::option")]
    #[cfg_attr(feature = "openapi", schema(value_type = Option<String>, format = DateTime))]
    pub started_at: Option<OffsetDateTime>,
    /// When its last job ended.
    #[serde(with = "time::serde::rfc3339::option")]
    #[cfg_attr(feature = "openapi", schema(value_type = Option<String>, format = DateTime))]
    pub finished_at: Option<OffsetDateTime>,
    /// Its concurrency group (design/pipeline-format.md, section 12),
    /// if it is in one; absent otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub concurrency_group: Option<String>,
    /// Why a `waiting` run waits, such as "waiting for concurrency group
    /// prod (web run #12 holds it)"; empty otherwise. Only in the run
    /// endpoint.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reason: String,
    /// Its jobs, sorted by name. In run lists, without their outputs,
    /// attempts and hints about why they wait.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub jobs: Vec<Job>,
}

/// A job of a run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Job {
    /// Job ID (a UUID).
    pub id: String,
    /// Change counter: every change to the job, its steps or its services
    /// adds one. Live updates ([`JobHint`]) older than the version held can
    /// be dropped.
    #[serde(default)]
    pub version: i64,
    /// Job name, unique within the run. A matrix instance's adds its
    /// values to the job key: `test (linux, 1.22)`. In URL paths, job names
    /// are percent-encoded.
    pub name: String,
    /// For a matrix instance, its job key (`test`); absent otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matrix_of: Option<String>,
    /// Its own concurrency group, if it has one; absent otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub concurrency_group: Option<String>,
    /// Jobs it needs, each matrix as its instances.
    pub needs: Vec<String>,
    /// Where it is in its life (design/server-state.md, section 3).
    pub status: JobStatus,
    /// How it ended; `null` until it has.
    pub result: Option<JobResult>,
    /// Why it didn't succeed, for programs; `null` on success and until it
    /// has ended.
    pub reason_code: Option<ReasonCode>,
    /// It failed, and its `allow_failure:` allows that: it counts as a
    /// success for the jobs that need it and for the run.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub allowed: bool,
    /// Why it didn't succeed, for people; for a queued or waiting job, why
    /// it may be waiting (no online runner can take it, its concurrency
    /// group is held); empty otherwise.
    pub reason: String,
    /// Assignments so far, over all of the run's attempts: 0 before the
    /// first. Logs are kept per attempt.
    pub attempt: i32,
    /// The run attempt its state belongs to.
    pub run_attempt: i32,
    /// When it was queued.
    #[serde(with = "time::serde::rfc3339::option")]
    #[cfg_attr(feature = "openapi", schema(value_type = Option<String>, format = DateTime))]
    pub queued_at: Option<OffsetDateTime>,
    /// When it started running.
    #[serde(with = "time::serde::rfc3339::option")]
    #[cfg_attr(feature = "openapi", schema(value_type = Option<String>, format = DateTime))]
    pub started_at: Option<OffsetDateTime>,
    /// When it ended.
    #[serde(with = "time::serde::rfc3339::option")]
    #[cfg_attr(feature = "openapi", schema(value_type = Option<String>, format = DateTime))]
    pub finished_at: Option<OffsetDateTime>,
    /// The values its steps wrote to their `outputs:`, by name, as JSON
    /// (`"1.2.0"`, `true`, `42`, `["a"]`): only once it has succeeded, and
    /// only in the run and job endpoints, not in lists of runs.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub outputs: BTreeMap<String, serde_json::Value>,
    /// Its attempts, oldest first. Only in the job endpoint.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attempts: Vec<JobAttempt>,
}

/// One assignment of a job to a runner. Never changes once ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct JobAttempt {
    /// Attempt number, from 1.
    pub attempt: i32,
    /// The run attempt it belongs to.
    pub run_attempt: i32,
    /// The runner it was assigned to (a UUID).
    pub runner_id: Option<String>,
    /// When it was assigned.
    #[serde(with = "time::serde::rfc3339")]
    #[cfg_attr(feature = "openapi", schema(value_type = String, format = DateTime))]
    pub assigned_at: OffsetDateTime,
    /// When the runner confirmed it had the job; `null` if it never did.
    /// Attempts that never started don't count against the retry limit.
    #[serde(with = "time::serde::rfc3339::option")]
    #[cfg_attr(feature = "openapi", schema(value_type = Option<String>, format = DateTime))]
    pub started_at: Option<OffsetDateTime>,
    /// When it ended.
    #[serde(with = "time::serde::rfc3339::option")]
    #[cfg_attr(feature = "openapi", schema(value_type = Option<String>, format = DateTime))]
    pub finished_at: Option<OffsetDateTime>,
    /// How it ended; `null` while it is going.
    pub result: Option<JobResult>,
    /// Why, for programs.
    pub reason_code: Option<ReasonCode>,
    /// Why, for people.
    pub reason: String,
    /// Its steps, in order, as far as they got.
    pub steps: Vec<Step>,
    /// Its services (`services:`), in the order they started, as far as
    /// they got. Each has a log: `…/jobs/{job}/services/{service}/log`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub services: Vec<Service>,
    /// What its gateway guard (`guards:`) saw, if it had one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guard: Option<Guard>,
}

/// What a job attempt's gateway guard saw (design/components.md,
/// section 10).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Guard {
    /// The guard's component (`hod/egress-guard@v1`).
    pub origin: String,
    /// `audit` (everything allowed and recorded) or `block`.
    pub mode: String,
    /// Each host it saw, by step.
    pub hosts: Vec<GuardHost>,
}

/// One host a guard saw, during one step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct GuardHost {
    /// The step it happened during, from 1; 0 outside every step (while
    /// services start, say).
    pub step: i32,
    /// The name looked up, or sent as the TLS SNI or HTTP Host; empty for
    /// an address used without one.
    pub name: String,
    /// The address connected to; empty for a lookup alone.
    pub address: String,
    /// The port; 0 for a lookup.
    pub port: i32,
    /// `tcp`, `udp` or `dns`.
    pub protocol: String,
    /// `allowed` or `blocked`.
    pub verdict: String,
    /// How many times.
    pub count: i32,
}

/// A service of a job attempt: a container that ran beside it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Service {
    /// Its name, also its hostname in the job.
    pub name: String,
    /// Its image; empty until it was ready.
    pub image: String,
    /// Where it got to.
    pub status: ServiceStatus,
    /// Its exit code, if it stopped while the job ran.
    pub exit_code: Option<i32>,
    /// When it was ready.
    #[serde(with = "time::serde::rfc3339::option")]
    #[cfg_attr(feature = "openapi", schema(value_type = Option<String>, format = DateTime))]
    pub ready_at: Option<OffsetDateTime>,
    /// When it stopped, if it stopped while the job ran.
    #[serde(with = "time::serde::rfc3339::option")]
    #[cfg_attr(feature = "openapi", schema(value_type = Option<String>, format = DateTime))]
    pub exited_at: Option<OffsetDateTime>,
}

/// One step of a job attempt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Step {
    /// Its index in the job, from 0.
    pub index: i32,
    /// Its name.
    pub name: String,
    /// How it ended; `null` while it runs.
    pub outcome: Option<StepOutcome>,
    /// Its failure is allowed (`allow_failure:`): the job went on.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub allowed: bool,
    /// The script's exit code, when it ran.
    pub exit_code: Option<i32>,
    /// Why it was skipped or failed.
    pub reason: String,
    /// How long it took, in milliseconds.
    pub duration_ms: Option<i64>,
}

/// `POST …/runs/{number}/rerun`: run some of an ended run's jobs again, as
/// the run's next attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct RerunRequest {
    /// Which jobs: `failed` (the default) reruns the jobs that ended with
    /// `failure`, `error`, `cancelled` or `timed_out` and every job that
    /// needs them; `all` reruns every job.
    #[serde(default)]
    pub jobs: RerunJobs,
}

/// Which jobs a rerun runs again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum RerunJobs {
    /// The jobs that didn't succeed, and their dependents.
    #[default]
    Failed,
    /// Every job.
    All,
}

/// A page of runs, newest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct RunPage {
    /// Runs, with their jobs' summaries.
    pub runs: Vec<Run>,
    /// Pass as `cursor` to get the next page; `null` on the last page.
    pub next_cursor: Option<String>,
}

/// A project: one repository's pipeline. It is created by
/// `POST /orgs/{org}/projects`, or by the first run of its repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Project {
    /// Project name, unique in its org. It stays when the repository is
    /// renamed.
    pub name: String,
    /// Repository URL the project builds: for a forge's repository, the
    /// forge's clone URL as last seen.
    pub repo_url: String,
    /// The repository's default branch.
    pub default_branch: String,
    /// Anyone, signed in or not, may read its runs, logs and files.
    #[serde(default)]
    pub public: bool,
    /// The forge its repository is on, if any: the project is that
    /// repository, whatever it is called (ADR-0023).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forge: Option<ProjectForge>,
    /// Whether its forge's App can see its repository, as far as Hod
    /// knows. A project that isn't, Not connected, keeps its runs, secrets
    /// and schedules, and is connected again by any event or lookup
    /// through the App.
    #[serde(default = "connected")]
    pub connected: bool,
    /// Why it is Not connected, such as "removed from the GitHub App's
    /// repositories".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disconnected_reason: Option<String>,
    /// When it became Not connected.
    #[serde(
        default,
        with = "time::serde::rfc3339::option",
        skip_serializing_if = "Option::is_none"
    )]
    #[cfg_attr(feature = "openapi", schema(value_type = Option<String>, format = DateTime))]
    pub disconnected_at: Option<OffsetDateTime>,
    /// With `history=N`: its last N runs on the default branch, newest
    /// first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history: Option<Vec<HistoryRun>>,
    /// With `history=N`: the job that took longest on average over those
    /// runs, if any of them ran a job to its end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slowest_job: Option<SlowJob>,
    /// The caller's role on it (`read` for anyone on a public project),
    /// so a UI shows only what the caller may do.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub my_role: Option<ProjectRole>,
}

/// A project from before Hod told: connected.
fn connected() -> bool {
    true
}

/// A project's repository on its forge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ProjectForge {
    /// The forge: `github`, `forgejo` or `gitlab`.
    pub kind: String,
    /// The repository's `owner/name` there, as last seen.
    pub repo: String,
    /// The forge's ID for the repository, which never changes.
    pub repo_id: String,
}

/// One run of a project's history: enough for a bar in the UI's history
/// strip.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct HistoryRun {
    /// Run number.
    pub number: i64,
    /// Where it is.
    pub status: RunStatus,
    /// How it ended; `null` until it has.
    pub result: Option<RunResult>,
    /// Its attempt: above 1, it was rerun.
    pub attempt: i32,
    /// When its first job was assigned.
    #[serde(with = "time::serde::rfc3339::option")]
    #[cfg_attr(feature = "openapi", schema(value_type = Option<String>, format = DateTime))]
    pub started_at: Option<OffsetDateTime>,
    /// When its last job ended.
    #[serde(with = "time::serde::rfc3339::option")]
    #[cfg_attr(feature = "openapi", schema(value_type = Option<String>, format = DateTime))]
    pub finished_at: Option<OffsetDateTime>,
}

/// `GET /api/v1/orgs/{org}/search`: what matched, for the UI's ⌘K.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct SearchResults {
    /// Projects whose name or repository URL contains the text.
    pub projects: Vec<Project>,
    /// Runs the text matches, newest first, with their jobs' summaries.
    pub runs: Vec<Run>,
    /// Failed jobs of those runs, newest run first.
    pub jobs: Vec<SearchJob>,
}

/// A failed job found by a search.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct SearchJob {
    /// Its run's project.
    pub project: String,
    /// Its run's number.
    pub number: i64,
    /// Its run's title.
    pub run_title: String,
    /// Job name.
    pub name: String,
    /// How it ended.
    pub result: Option<JobResult>,
    /// Why, for programs.
    pub reason_code: Option<ReasonCode>,
    /// Why, for people.
    pub reason: String,
    /// When it ended.
    #[serde(with = "time::serde::rfc3339::option")]
    #[cfg_attr(feature = "openapi", schema(value_type = Option<String>, format = DateTime))]
    pub finished_at: Option<OffsetDateTime>,
}

/// The job that takes longest, on average, over a project's history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct SlowJob {
    /// Job name.
    pub name: String,
    /// Its mean duration, in whole seconds.
    pub seconds: i64,
}

/// `POST /api/v1/orgs/{org}/projects`: a project for a repository, before
/// its first run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct CreateProject {
    /// The repository's URL, for example `https://github.com/acme/app`. A
    /// repository on a configured forge is looked up there, as for a run.
    pub repo_url: String,
    /// Anyone, signed in or not, may read its runs, logs and files. Only
    /// for a new project: an existing one keeps its setting.
    #[serde(default)]
    pub public: bool,
}

/// The answer to `POST /api/v1/orgs/{org}/projects`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct CreatedProject {
    /// The repository's project.
    pub project: Project,
    /// Whether this request created it: `false` when the repository had a
    /// project already, which is returned as it is.
    pub created: bool,
    /// For a public GitHub repository the server's GitHub App isn't
    /// installed on: the App's install page. Hod can read the repository,
    /// but its pushes and pull requests start no runs until the App is
    /// installed there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install_url: Option<String>,
    /// For a repository on Forgejo or GitLab: the URL of the webhook to add
    /// there, at the server's public URL. Its events and secret are in the
    /// server's docs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webhook_url: Option<String>,
}

/// `GET /api/v1/orgs/{org}/forges`: the forges the server is connected
/// to, and how a repository on each is connected to Hod. A forge the
/// server has no settings for is left out.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct OrgForges {
    /// The GitHub App, if one is configured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github: Option<GitHubForge>,
    /// The GitLab, if one is configured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gitlab: Option<GitLabForge>,
    /// The Forgejo, if one is configured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forgejo: Option<ForgejoForge>,
}

/// A GitHub App: repositories are connected by installing it on them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct GitHubForge {
    /// The App's slug, as in `https://github.com/apps/<slug>`. Missing
    /// when GitHub didn't say it (`note` says why).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_slug: Option<String>,
    /// Where the App is installed, or repositories are added to an
    /// installation of it. Missing when GitHub didn't say the App's slug.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install_url: Option<String>,
    /// The App's webhook URL, at the server's public URL.
    pub webhook_url: String,
    /// What went wrong asking GitHub about the App, if anything did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// A GitLab: each repository, or a group of them, gets a webhook.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct GitLabForge {
    /// The GitLab's web URL.
    pub url: String,
    /// The webhook's URL, at the server's public URL.
    pub webhook_url: String,
    /// The events the webhook sends: `push`, `tag_push`, `merge_request`.
    pub events: Vec<String>,
    /// How the server checks webhooks: `signing_token`
    /// (`HOD_GITLAB_SIGNING_TOKEN`), `secret_token`
    /// (`HOD_GITLAB_WEBHOOK_SECRET`), or both.
    pub auth: Vec<String>,
}

/// A Forgejo: each repository, or an org of them, gets a webhook, signed
/// with `HOD_FORGEJO_WEBHOOK_SECRET`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ForgejoForge {
    /// The Forgejo's web URL.
    pub url: String,
    /// The webhook's URL, at the server's public URL.
    pub webhook_url: String,
    /// The events the webhook sends: `push`, `pull_request`.
    pub events: Vec<String>,
}

/// `GET /api/v1/orgs/{org}/forges/github/repositories`: the repositories
/// the GitHub App can see, sorted by name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct GitHubRepositories {
    /// The repositories, sorted by name.
    pub repositories: Vec<GitHubRepository>,
    /// The installations of the App whose repositories couldn't be listed:
    /// the list is without them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failed: Vec<FailedInstallation>,
}

/// An installation of the GitHub App whose repositories couldn't be listed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct FailedInstallation {
    /// The GitHub account it is installed on.
    pub account: String,
    /// What GitHub answered.
    pub reason: String,
}

/// A repository the GitHub App can see.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct GitHubRepository {
    /// GitHub's ID for it, which never changes.
    pub id: String,
    /// Its `owner/name`.
    pub full_name: String,
    /// Its clone URL: the `repo_url` that adds it as a project.
    pub url: String,
    /// Whether it is private.
    pub private: bool,
    /// Whether it is archived.
    pub archived: bool,
    /// The project it is in this org, if it is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
}

/// `GET /api/v1/orgs/{org}/projects`: an org's projects, sorted by name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ProjectList {
    /// Projects, sorted by name.
    pub projects: Vec<Project>,
}

/// A webhook delivery: what a forge sent, and what Hod did with it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Delivery {
    /// Hod's ID for it (a UUID).
    pub id: String,
    /// The forge kind: `forgejo`.
    pub forge: String,
    /// The forge's ID for the delivery.
    pub delivery_id: String,
    /// The forge's event name, such as `push` or `pull_request`.
    pub event: String,
    /// The ref it is about; empty if it wasn't a run candidate.
    #[serde(rename = "ref")]
    pub git_ref: String,
    /// The commit it is about; empty if it wasn't a run candidate.
    pub sha: String,
    /// Where it is.
    pub status: DeliveryStatus,
    /// Why it was ignored or failed, or why its last attempt failed.
    pub reason: String,
    /// The run it started, as `project#number`; `null` if none.
    pub run: Option<String>,
    /// Processing attempts so far.
    pub attempts: i32,
    /// When it arrived.
    #[serde(with = "time::serde::rfc3339")]
    #[cfg_attr(feature = "openapi", schema(value_type = String, format = DateTime))]
    pub received_at: OffsetDateTime,
    /// When it ended: done, ignored or failed. `null` while pending.
    #[serde(with = "time::serde::rfc3339::option")]
    #[cfg_attr(feature = "openapi", schema(value_type = Option<String>, format = DateTime))]
    pub finished_at: Option<OffsetDateTime>,
}

/// Webhook deliveries, newest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct DeliveryList {
    /// The deliveries.
    pub deliveries: Vec<Delivery>,
}

/// A schedule: a project's pipeline run on a cron (design/scheduling.md).
/// Schedules live on the server, not in the pipeline (ADR-0017).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Schedule {
    /// The project it runs.
    pub project: String,
    /// Its name, unique in the project: `event.name` and `HOD_SCHEDULE` in
    /// its runs.
    pub name: String,
    /// Five-field cron (`minute hour day-of-month month day-of-week`), or
    /// `@hourly`, `@daily`, `@weekly`, `@monthly`, `@yearly`. `H` in a
    /// field is a value hashed from the schedule, the same every time.
    pub cron: String,
    /// The IANA time zone the cron is read in.
    pub timezone: String,
    /// The branch it runs; empty for the repository's default branch.
    pub branch: String,
    /// What a run does while the schedule's previous run is still going.
    pub overlap: Overlap,
    /// Seconds a slot may still fire late, after the server was down.
    pub catch_up: u64,
    /// Skip a slot when the branch hasn't moved since the schedule's last
    /// run.
    pub only_if_changed: bool,
    /// When it was paused; `null` while active.
    #[serde(with = "time::serde::rfc3339::option")]
    #[cfg_attr(feature = "openapi", schema(value_type = Option<String>, format = DateTime))]
    pub paused_at: Option<OffsetDateTime>,
    /// Its next fire times, up to three; empty while paused.
    #[serde(with = "rfc3339_list")]
    #[cfg_attr(feature = "openapi", schema(value_type = Vec<String>))]
    pub next: Vec<OffsetDateTime>,
    /// Its latest fire; `null` before the first.
    pub last_fire: Option<Fire>,
    /// Who created it.
    pub created_by: String,
    /// When it was created.
    #[serde(with = "time::serde::rfc3339")]
    #[cfg_attr(feature = "openapi", schema(value_type = String, format = DateTime))]
    pub created_at: OffsetDateTime,
    /// What may stop its runs, found when it was saved: the pipeline at the
    /// branch's head doesn't compile, or the repository couldn't be read.
    /// Only in the answer to a create or change.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

/// `GET /api/v1/orgs/{org}/schedules`: schedules by project and name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ScheduleList {
    /// The schedules.
    pub schedules: Vec<Schedule>,
}

/// `POST /api/v1/orgs/{org}/projects/{project}/schedules`: create a
/// schedule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct CreateSchedule {
    /// Its name: letters, digits, `.`, `_` and `-`.
    pub name: String,
    /// When it fires, as in [`Schedule::cron`].
    pub cron: String,
    /// An IANA time zone. `UTC` if absent.
    #[serde(default = "default_timezone")]
    pub timezone: String,
    /// The branch. The repository's default branch if absent.
    #[serde(default)]
    pub branch: String,
    /// `skip` if absent.
    #[serde(default = "default_overlap")]
    pub overlap: Overlap,
    /// Seconds a slot may fire late: at least 60, at most a week. An hour
    /// if absent.
    #[serde(default = "default_catch_up")]
    pub catch_up: u64,
    /// Skip a slot when the branch hasn't moved.
    #[serde(default)]
    pub only_if_changed: bool,
}

fn default_timezone() -> String {
    "UTC".into()
}

fn default_overlap() -> Overlap {
    Overlap::Skip
}

fn default_catch_up() -> u64 {
    3600
}

/// `PATCH /api/v1/orgs/{org}/projects/{project}/schedules/{name}`: change
/// a schedule. Absent fields stay as they are.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct UpdateSchedule {
    /// When it fires.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cron: Option<String>,
    /// An IANA time zone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timezone: Option<String>,
    /// The branch; empty for the default branch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// What a run does while the previous one is still going.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overlap: Option<Overlap>,
    /// Seconds a slot may fire late.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catch_up: Option<u64>,
    /// Skip a slot when the branch hasn't moved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub only_if_changed: Option<bool>,
}

/// One slot of a schedule, and what became of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Fire {
    /// Its ID (a UUID).
    pub id: String,
    /// The slot; for a run-now fire, when it was asked for.
    #[serde(with = "time::serde::rfc3339")]
    #[cfg_attr(feature = "openapi", schema(value_type = String, format = DateTime))]
    pub scheduled_for: OffsetDateTime,
    /// Started by hand (`run`), not by the clock.
    pub manual: bool,
    /// Where it is.
    pub status: FireStatus,
    /// Why it was skipped or failed, or why its last attempt failed.
    pub reason: String,
    /// The run it started, as `project#number`; `null` if none.
    pub run: Option<String>,
    /// Attempts to start its run.
    pub attempts: i32,
    /// When it ended; `null` while pending.
    #[serde(with = "time::serde::rfc3339::option")]
    #[cfg_attr(feature = "openapi", schema(value_type = Option<String>, format = DateTime))]
    pub finished_at: Option<OffsetDateTime>,
}

/// `GET …/schedules/{name}/fires`: a schedule's fires, newest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct FireList {
    /// The fires.
    pub fires: Vec<Fire>,
}

/// Serde for a list of RFC 3339 timestamps.
mod rfc3339_list {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use time::OffsetDateTime;
    use time::format_description::well_known::Rfc3339;

    pub fn serialize<S: Serializer>(v: &[OffsetDateTime], s: S) -> Result<S::Ok, S::Error> {
        let strings: Result<Vec<String>, _> = v.iter().map(|t| t.format(&Rfc3339)).collect();
        strings.map_err(serde::ser::Error::custom)?.serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<OffsetDateTime>, D::Error> {
        Vec::<String>::deserialize(d)?
            .iter()
            .map(|t| OffsetDateTime::parse(t, &Rfc3339).map_err(serde::de::Error::custom))
            .collect()
    }
}

/// Create a registration token, which runners register with
/// (runner-protocol.md, section 2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct CreateRunnerToken {
    /// The pool runners join with it. `default` if absent.
    #[serde(default = "default_pool")]
    pub pool: String,
    /// Which runs its runners take: `protected` (the default branch and
    /// tags) or `unprotected` (everything else). Required.
    pub trust: RunnerTrust,
    /// It registers one runner only, for example one an autoscaler starts.
    #[serde(default)]
    pub one_time: bool,
    /// Seconds until it stops working. Absent means it never expires.
    #[serde(default)]
    pub expires_in: Option<u64>,
}

fn default_pool() -> String {
    "default".into()
}

/// A registration token. Its secret is shown only once, when it is created.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct RunnerToken {
    /// Token ID (a UUID).
    pub id: String,
    /// The pool runners join with it.
    pub pool: String,
    /// Which runs its runners take.
    pub trust: RunnerTrust,
    /// It registers one runner only.
    pub one_time: bool,
    /// It is one of the server's configured tokens (`HOD_RUNNER_TOKEN`,
    /// `HOD_RUNNER_TOKEN_UNPROTECTED`), which the API can't delete.
    pub configured: bool,
    /// When it stops working; `null` if never.
    #[serde(with = "time::serde::rfc3339::option")]
    #[cfg_attr(feature = "openapi", schema(value_type = Option<String>, format = DateTime))]
    pub expires_at: Option<OffsetDateTime>,
    /// When a runner last registered with it; `null` if never.
    #[serde(with = "time::serde::rfc3339::option")]
    #[cfg_attr(feature = "openapi", schema(value_type = Option<String>, format = DateTime))]
    pub used_at: Option<OffsetDateTime>,
    /// When it was created.
    #[serde(with = "time::serde::rfc3339")]
    #[cfg_attr(feature = "openapi", schema(value_type = String, format = DateTime))]
    pub created_at: OffsetDateTime,
    /// The secret, starting with `hod_reg_`. Only in the response that
    /// creates the token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
}

/// An org's registration tokens, newest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct RunnerTokenList {
    /// The tokens.
    pub tokens: Vec<RunnerToken>,
}

/// A runner registered with the server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct RunnerSummary {
    /// Runner ID (a UUID).
    pub id: String,
    /// Display name.
    pub name: String,
    /// Its pool.
    pub pool: String,
    /// Which runs it takes, from its registration token.
    pub trust: RunnerTrust,
    /// `online`, `draining`, `offline` or `gone`. An offline runner hasn't
    /// been seen for 10 minutes: it gets no jobs, but comes back online
    /// when it connects again. A gone runner was deregistered, or offline
    /// for longer than the server's `HOD_RUNNER_FORGET` (14 days by
    /// default); its key is refused.
    pub status: String,
    /// Labels it offers.
    pub labels: Vec<String>,
    /// Features it supports, such as `docker` and `dind`.
    pub capabilities: Vec<String>,
    /// Hod version.
    pub version: String,
    /// Jobs it runs at once.
    pub slots: i32,
    /// It takes one job and is deregistered after it.
    pub ephemeral: bool,
    /// When it registered.
    #[serde(with = "time::serde::rfc3339")]
    #[cfg_attr(feature = "openapi", schema(value_type = String, format = DateTime))]
    pub created_at: OffsetDateTime,
    /// When it last called the server.
    #[serde(with = "time::serde::rfc3339")]
    #[cfg_attr(feature = "openapi", schema(value_type = String, format = DateTime))]
    pub last_seen_at: OffsetDateTime,
    /// How many jobs it holds a lease on now.
    #[serde(default)]
    pub busy: i64,
}

/// An org's runners: those not gone, then those gone in the last day.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct RunnerList {
    /// The runners.
    pub runners: Vec<RunnerSummary>,
}

/// An error response (RFC 9457 problem details), served as
/// `application/problem+json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Problem {
    /// Problem type URI; `about:blank` means the HTTP status says it all.
    #[serde(rename = "type")]
    pub kind: String,
    /// Short summary: the HTTP status's reason phrase.
    pub title: String,
    /// HTTP status code.
    pub status: u16,
    /// What went wrong, for people.
    pub detail: String,
    /// What went wrong, for programs, when they can do something about it.
    /// `reauth`: a 401 for a session whose sign-in is too old for this
    /// change (step-up, design/auth.md section 6); sign in again through
    /// the session's provider and retry. `not_installed`: a GitHub
    /// repository the server's GitHub App can't see; `install_url` is where
    /// to add it to the App.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    /// With `code` `not_installed`: the GitHub App's install page, where the
    /// repository is added to the App.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install_url: Option<String>,
}

macro_rules! status_enum {
    ($(#[$doc:meta])* $name:ident { $($(#[$vdoc:meta])* $variant:ident = $s:literal,)* }) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
        #[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
        #[serde(rename_all = "snake_case")]
        pub enum $name {
            $($(#[$vdoc])* $variant,)*
        }

        impl $name {
            /// Every value, in declaration order.
            pub const ALL: &[$name] = &[$($name::$variant,)*];

            /// The status as it appears in JSON and in the database.
            pub fn as_str(self) -> &'static str {
                match self {
                    $($name::$variant => $s,)*
                }
            }
        }

        impl FromStr for $name {
            type Err = String;
            fn from_str(s: &str) -> Result<Self, String> {
                match s {
                    $($s => Ok($name::$variant),)*
                    _ => Err(format!("unknown {} {s:?}", stringify!($name))),
                }
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.as_str())
            }
        }
    };
}

status_enum! {
    /// Which runs a runner takes (KIL-198, ADR-0003). Jobs of protected
    /// runs, on the default branch or a tag, go only to protected runners;
    /// every other job, such as a pull request's, only to unprotected ones.
    /// Set by the registration token, never by the runner.
    RunnerTrust {
        /// Only jobs of default-branch and tag runs: reviewed code, which
        /// gets the release secrets.
        Protected = "protected",
        /// Only jobs of other runs: pull requests, other branches. Keep
        /// these runners on machines of their own.
        Unprotected = "unprotected",
    }
}

status_enum! {
    /// Where a webhook delivery is (design/forges.md).
    DeliveryStatus {
        /// Waiting to be processed, or to be retried after a failed fetch.
        Pending = "pending",
        /// It started a run.
        Done = "done",
        /// Nothing to do: an event that doesn't start runs, a branch the
        /// pipeline's `on:` doesn't match, or no pipeline file.
        Ignored = "ignored",
        /// It couldn't start a run: the pipeline doesn't compile, or the
        /// repository couldn't be fetched.
        Failed = "failed",
    }
}

status_enum! {
    /// Where one slot of a schedule is (design/scheduling.md).
    FireStatus {
        /// Due: waiting to start its run, or to be retried after a failed
        /// fetch.
        Pending = "pending",
        /// It started a run.
        Done = "done",
        /// No run on purpose: slots missed while no server ran, or the
        /// branch hadn't changed (`only_if_changed`).
        Skipped = "skipped",
        /// It couldn't start a run: the pipeline doesn't compile, or the
        /// repository couldn't be fetched before the catch-up window closed.
        Failed = "failed",
    }
}

status_enum! {
    /// What a schedule's run does while the schedule's previous run is still
    /// going: the concurrency policies (pipeline-format.md, section 12),
    /// plus `allow`.
    Overlap {
        /// Don't start it.
        Skip = "skip",
        /// Start it after the current one; a newer one replaces it while it
        /// waits.
        BufferOne = "buffer_one",
        /// Start each one after the one before.
        BufferAll = "buffer_all",
        /// Cancel the current one, then start.
        CancelOther = "cancel_other",
        /// Run them side by side.
        Allow = "allow",
    }
}

status_enum! {
    /// Commit status states, as forges show them (design/forges.md,
    /// section 6).
    StatusState {
        /// Waiting or running.
        Pending = "pending",
        /// Succeeded.
        Success = "success",
        /// Failed.
        Failure = "failure",
        /// Couldn't run: an infrastructure or setup problem.
        Error = "error",
        /// Didn't run because it wasn't needed.
        Skipped = "skipped",
        /// Cancelled. Forges without the state show `failure`.
        Cancelled = "cancelled",
        /// Ran out of time. Forges without the state show `failure`.
        TimedOut = "timed_out",
    }
}

status_enum! {
    /// Where a job's service got to.
    ServiceStatus {
        /// It wrote output but wasn't ready (yet). If its job ended, it
        /// never was: the job's reason says why.
        Starting = "starting",
        /// It was ready, and the job's steps ran with it.
        Ready = "ready",
        /// It stopped while the job ran.
        Exited = "exited",
    }
}

status_enum! {
    /// How a step ended.
    StepOutcome {
        /// Its script exited 0.
        Success = "success",
        /// Its script failed.
        Failure = "failure",
        /// It didn't run: its `if:` was false, or an earlier step failed.
        Skipped = "skipped",
        /// It didn't run: the step cache had its outputs.
        Cached = "cached",
        /// The job was cancelled while it ran.
        Cancelled = "cancelled",
        /// It ran out of time (its `timeout:`) and was stopped.
        TimedOut = "timed_out",
    }
}

status_enum! {
    /// Where a run is (design/server-state.md, section 3).
    RunStatus {
        /// No job has started.
        Queued = "queued",
        /// In a concurrency group that hasn't admitted it yet: its jobs
        /// wait.
        Waiting = "waiting",
        /// A job has been assigned.
        Running = "running",
        /// Cancelled; its jobs' runners are stopping them.
        Canceling = "canceling",
        /// Every job has ended: see the result.
        Ended = "ended",
    }
}

status_enum! {
    /// How a run ended.
    RunResult {
        /// Every job succeeded or was skipped.
        Success = "success",
        /// A job ended with a failure or an error.
        Failure = "failure",
        /// The run was cancelled.
        Cancelled = "cancelled",
    }
}

status_enum! {
    /// Where a job is in its life (design/server-state.md, section 3).
    JobStatus {
        /// Waiting for the jobs it needs.
        Pending = "pending",
        /// Waiting for something other than its needs: its matrix's
        /// `max_parallel`, or its concurrency group (later, approvals).
        Waiting = "waiting",
        /// Ready to run, waiting for a runner.
        Queued = "queued",
        /// Claimed by a runner, not confirmed yet.
        Assigned = "assigned",
        /// Running.
        Running = "running",
        /// Cancelled; its runner is stopping it.
        Canceling = "canceling",
        /// Ended: see the result.
        Ended = "ended",
    }
}

status_enum! {
    /// How a job ended (design/server-state.md, section 3).
    JobResult {
        /// Every step succeeded or was skipped.
        Success = "success",
        /// The pipeline's fault: a step failed, a declared output is missing,
        /// an expression couldn't be evaluated.
        Failure = "failure",
        /// Hod's or the infrastructure's fault: the image couldn't be pulled,
        /// the checkout failed, the runner was lost, no runner took the job.
        Error = "error",
        /// Cancelled.
        Cancelled = "cancelled",
        /// Didn't run: its `if:` was false or a job it needs didn't succeed.
        Skipped = "skipped",
        /// Ran out of time: the job's `timeout:`, or a step's.
        TimedOut = "timed_out",
    }
}

impl JobStatus {
    /// Whether a runner has the job: `assigned`, `running` or `canceling`.
    pub fn is_leased(self) -> bool {
        matches!(
            self,
            JobStatus::Assigned | JobStatus::Running | JobStatus::Canceling
        )
    }
}

impl JobResult {
    /// The value of `jobs.<name>.result` in CEL, which has four: `error` and
    /// `timed_out` count as `failure`.
    pub fn cel(self) -> &'static str {
        match self {
            JobResult::Success => "success",
            JobResult::Failure | JobResult::Error | JobResult::TimedOut => "failure",
            JobResult::Cancelled => "cancelled",
            JobResult::Skipped => "skipped",
        }
    }

    /// `jobs.<name>.result` for a job that ended so: a failure its
    /// `allow_failure:` allows (`allowed`) reads as `success`
    /// (pipeline-format.md, section 13). The scheduler, the runner's
    /// assignment, secret release and OIDC all read it so.
    pub fn cel_allowed(self, allowed: bool) -> &'static str {
        if allowed { "success" } else { self.cel() }
    }
}

status_enum! {
    /// Why a job didn't succeed, for programs; `reason` says it for people.
    /// The code decides the job's result ([`ReasonCode::result`]).
    ReasonCode {
        /// A step failed.
        Script = "script",
        /// A step failed, and the kernel's OOM killer had killed a process
        /// of the job (in its container, a service, its Docker daemon or a
        /// component's container) since the last check: the machine, or a
        /// memory limit, ran out of memory.
        Oom = "oom",
        /// A step's declared file or output doesn't exist.
        MissingOutput = "missing_output",
        /// A step wrote an output that isn't of its declared type, or is too
        /// large.
        BadOutput = "bad_output",
        /// A step's component exported a variable its `component.yaml`
        /// doesn't declare, or a value that holds a secret.
        BadExport = "bad_export",
        /// A component's `post:` failed in a job that had otherwise
        /// succeeded.
        Post = "post",
        /// Two jobs it needs have different files at the same path, or
        /// instances of a matrix it needs wrote different values for an
        /// output it reads.
        OutputConflict = "output_conflict",
        /// A step is granted a secret it can't have: it isn't set, or its
        /// rule doesn't release it to the run, or the run is a fork's.
        Secret = "secret",
        /// An expression (`if:`, `image`, `env`) couldn't be evaluated.
        Expression = "expression",
        /// The job asks for something that can't work, on any runner: an
        /// image tag its registry doesn't have, an image reference that
        /// isn't one, `docker: true` or services on a job that runs on the
        /// host.
        Config = "config",
        /// Preparing the job failed on the runner: the image pull (a
        /// registry that didn't answer), the container, the workspace.
        Setup = "setup",
        /// Fetching the files of a job it needs, or storing its own,
        /// failed.
        Storage = "storage",
        /// The runner couldn't check out the source.
        Checkout = "checkout",
        /// The job's process on the runner died without a result, or the job
        /// was assigned too many times without starting.
        RunnerError = "runner_error",
        /// The runner stopped renewing the job's lease while it ran.
        RunnerLost = "runner_lost",
        /// No runner took the job before the queue timeout.
        NoRunner = "no_runner",
        /// Its `if:` was false.
        Condition = "condition",
        /// A job it needs didn't succeed.
        Dependency = "dependency",
        /// The run was cancelled.
        Cancelled = "cancelled",
        /// A newer member of its concurrency group (or its run's) cancelled
        /// it.
        Superseded = "superseded",
        /// The job, or one of its steps, ran out of time (`timeout:`).
        Timeout = "timeout",
        /// The job printed more than the server's log limit (100 MiB by
        /// default): it was stopped, and what it printed before is kept.
        LogLimit = "log_limit",
    }
}

impl ReasonCode {
    /// The result a job ends with for this code.
    pub fn result(self) -> JobResult {
        use ReasonCode::*;
        match self {
            Script | Oom | MissingOutput | BadOutput | BadExport | OutputConflict | Secret
            | Expression | Post | Config | LogLimit => JobResult::Failure,
            Setup | Storage | Checkout | RunnerError | RunnerLost | NoRunner => JobResult::Error,
            Condition | Dependency => JobResult::Skipped,
            Cancelled | Superseded => JobResult::Cancelled,
            Timeout => JobResult::TimedOut,
        }
    }

    /// Whether `retry:` and `allow_failure:` apply to a job that ended with
    /// this code. Not to a bad output or export, a config error or a log
    /// past the limit: the job would end the same way again.
    pub fn retried(self) -> bool {
        !matches!(
            self,
            ReasonCode::BadOutput
                | ReasonCode::BadExport
                | ReasonCode::Config
                | ReasonCode::LogLimit
        )
    }
}

/// `s` as one URL path segment: every byte but letters, digits and `-._~`
/// percent-encoded. Job names need it: a matrix instance's, such as
/// `test (linux, 1.22)`, has spaces and may have `/` or `#`.
pub fn path_segment(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// A stored secret (design/secrets.md, section 4): org-wide, or one
/// project's. Never its value: values are write-only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Secret {
    /// Its name, as pipelines grant it (`secrets: [NAME]`).
    pub name: String,
    /// Its project; absent for an org-wide secret, which every project of
    /// the org sees unless the project has one of the same name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// A CEL rule over the run's `event` that must hold for the secret to
    /// be released, such as `event.is_default_branch`; empty for none.
    pub rule: String,
    /// The published components whose steps alone get it, by name without
    /// a version (`hod/deploy`): the seal (design/components.md,
    /// section 8). Empty for any step granted it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub components: Vec<String>,
    /// The values those steps may give their components' inputs, by input
    /// name; a destination input with no pin takes only its default.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub pins: BTreeMap<String, Vec<String>>,
    /// Counts up with every new value.
    pub version: i32,
    /// Who created it.
    pub created_by: String,
    /// Who set its value or rule last.
    pub updated_by: String,
    /// When it was created.
    #[serde(with = "time::serde::rfc3339")]
    #[cfg_attr(feature = "openapi", schema(value_type = String, format = DateTime))]
    pub created_at: OffsetDateTime,
    /// When its value or rule last changed.
    #[serde(with = "time::serde::rfc3339")]
    #[cfg_attr(feature = "openapi", schema(value_type = String, format = DateTime))]
    pub updated_at: OffsetDateTime,
}

/// `GET /api/v1/orgs/{org}/secrets`: secrets, org-wide first, then by
/// project and name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct SecretList {
    /// The secrets.
    pub secrets: Vec<Secret>,
}

/// `PUT /api/v1/orgs/{org}/secrets/{name}` or
/// `PUT /api/v1/orgs/{org}/projects/{project}/secrets/{name}`: create a
/// secret or replace its value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct SetSecret {
    /// The value: at least 8 bytes, whitespace around it not counted, and at
    /// most 48 KiB. A multi-line value needs a line of 4 bytes or more.
    #[cfg_attr(feature = "openapi", schema(value_type = String))]
    pub value: SecretValue,
    /// A new rule, as in [`Secret::rule`]; empty for none. Absent: the
    /// current rule stays (none, for a new secret).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule: Option<String>,
    /// The published components whose steps alone get it, by name without
    /// a version (`hod/deploy`): the seal (design/components.md,
    /// section 8). Empty for none. Absent: the current ones stay (none, for
    /// a new secret).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub components: Option<Vec<String>>,
    /// The values steps running those components may give their inputs,
    /// by input name (`{"registry": ["https://npm.acme.internal/"]}`); each
    /// value exactly, several allowed. A component's destination inputs
    /// with no pin take only their default. Empty for none; others need
    /// non-empty `components` in the same request. Absent: the current ones stay
    /// (none, for a new secret), unless `components` names other
    /// components than now, which clears them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pins: Option<BTreeMap<String, Vec<String>>>,
}

/// `PATCH /api/v1/orgs/{org}/secrets/{name}` or
/// `PATCH /api/v1/orgs/{org}/projects/{project}/secrets/{name}`: change a
/// secret's rule, keeping its value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct UpdateSecret {
    /// The rule, as in [`Secret::rule`]; empty for none.
    pub rule: String,
}

/// A secret's value on its way to the server: printed as `[REDACTED]`,
/// wiped from memory when dropped.
#[derive(Clone, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct SecretValue(String);

impl<'de> Deserialize<'de> for SecretValue {
    /// A string. Anything else is refused without quoting it, as serde's
    /// own error would (`invalid type: integer `12345678``).
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<SecretValue, D::Error> {
        String::deserialize(d)
            .map(SecretValue)
            .map_err(|_| serde::de::Error::custom("a secret's value must be a string"))
    }
}

impl SecretValue {
    /// A value.
    pub fn new(value: String) -> SecretValue {
        SecretValue(value)
    }

    /// The value itself.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SecretValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

impl Drop for SecretValue {
    fn drop(&mut self) {
        zeroize::Zeroize::zeroize(&mut self.0);
    }
}

/// Whether `s` can be a secret's name: as in pipelines, a letter or `_`,
/// then letters, digits and `_`, such as `NPM_TOKEN`. At most 100 bytes.
pub fn is_valid_secret_name(s: &str) -> bool {
    let mut b = s.bytes();
    s.len() <= 100
        && matches!(b.next(), Some(c) if c.is_ascii_alphabetic() || c == b'_')
        && b.all(|c| c.is_ascii_alphanumeric() || c == b'_')
}

/// The path of a run, relative to the server's URL.
pub fn run_path(org: &str, project: &str, number: i64) -> String {
    format!("{PREFIX}/orgs/{org}/projects/{project}/runs/{number}")
}

/// Whether `s` can be an org or project name: it is used in URL paths
/// unescaped, so only `[A-Za-z0-9._-]`, not starting with `.` or `-`.
pub fn is_valid_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 100
        && !s.starts_with(['.', '-'])
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// A repository URL taken apart: `https://user@Forge.test:3000/Acme/App.git/`
/// is scheme `https`, host `Forge.test`, port `3000` and path `Acme/App`.
/// Parts keep the URL's case.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RepoUrl<'a> {
    /// The scheme; empty for an scp-like `[user@]host:path`.
    pub scheme: &'a str,
    /// The host, without user or port; empty in `file:///path`.
    pub host: &'a str,
    /// The port, if the URL has one.
    pub port: Option<&'a str>,
    /// The path, without outer slashes and `.git`; may be empty.
    pub path: &'a str,
}

impl<'a> RepoUrl<'a> {
    /// `url` taken apart, or `None` if it isn't a URL or an scp-like
    /// `host:path`.
    pub fn parse(url: &'a str) -> Option<RepoUrl<'a>> {
        let url = url.trim();
        let (scheme, authority, path) = match url.split_once("://") {
            Some((scheme, rest)) => {
                if scheme.is_empty()
                    || !scheme
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'+')
                {
                    return None;
                }
                let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
                (scheme, authority, path)
            }
            None => {
                // scp-like: [user@]host:path, with no slash before the colon.
                let (authority, path) = url.split_once(':')?;
                if authority.is_empty() || authority.contains('/') {
                    return None;
                }
                ("", authority, path)
            }
        };
        let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
        let (host, port) = match host.rsplit_once(':') {
            // In `[::1]:8080` the port follows the bracket; in `[::1]` the
            // last colon is inside it.
            Some((h, port))
                if (!h.starts_with('[') || h.ends_with(']'))
                    && port.bytes().all(|b| b.is_ascii_digit()) =>
            {
                (h, Some(port).filter(|p| !p.is_empty()))
            }
            _ => (host, None),
        };
        let path = path.trim_matches('/');
        let path = path
            .strip_suffix(".git")
            .unwrap_or(path)
            .trim_end_matches('/');
        Some(RepoUrl {
            scheme,
            host,
            port,
            path,
        })
    }

    /// Whether paths compare without case, as GitHub, GitLab and Forgejo
    /// do: all but `file://` paths.
    pub fn folds_case(&self) -> bool {
        !self.scheme.eq_ignore_ascii_case("file")
    }

    /// The port a web URL reaches: its own, or the scheme's default. `None`
    /// for other schemes, such as ssh, whose port says nothing about the
    /// forge's web address.
    pub fn web_port(&self) -> Option<&'a str> {
        let default = match self.scheme.to_ascii_lowercase().as_str() {
            "http" => "80",
            "https" => "443",
            _ => return None,
        };
        Some(self.port.unwrap_or(default))
    }
}

/// What identifies a repository whatever URL names it: the host, lowercased
/// and without user or port, and the path without `.git` and outer slashes,
/// so `git@github.com:Acme/App.git`, `ssh://git@github.com:22/acme/app` and
/// `https://github.com/acme/app/` match. Paths are compared without case,
/// as GitHub, GitLab and Forgejo do, except in `file://` URLs. `None` for
/// what isn't a URL or an scp-like `host:path`.
pub fn repo_key(url: &str) -> Option<String> {
    let u = RepoUrl::parse(url)?;
    if u.path.is_empty() {
        return None;
    }
    let path = if u.folds_case() {
        u.path.to_ascii_lowercase()
    } else {
        u.path.to_string()
    };
    Some(format!("{}/{path}", u.host.to_ascii_lowercase()))
}

#[cfg(test)]
mod tests;

/// A locked component, as `hod.lock` holds it (design/components.md,
/// section 8).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct LockedComponent {
    /// The exact version.
    pub version: String,
    /// Registry host and path.
    pub repository: String,
    /// The manifest digest.
    pub digest: String,
    /// Who signed it: `key:<name>`, `keyless:<issuer>:<identity>` or
    /// `unsigned`.
    pub signer: String,
    /// When it was signed (RFC 3339), if the signature proved a time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signed_at: Option<String>,
    /// Why the cooldown was skipped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// `POST /api/v1/orgs/{org}/components/resolve`: resolve published
/// components under the org's policy, for `hod component update`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct ResolveComponents {
    /// The references, as `uses:` writes them.
    pub refs: Vec<String>,
    /// What `hod.lock` holds now, by reference: for the tag-move alarm and
    /// the change report.
    #[serde(default)]
    pub lock: std::collections::BTreeMap<String, LockedComponent>,
    /// Skip the cooldown (`--now`).
    #[serde(default)]
    pub now: bool,
}

/// What resolving found for each reference.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ResolvedComponents {
    /// In the order asked.
    pub components: Vec<ResolvedComponent>,
}

/// One reference, resolved or not.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ResolvedComponent {
    /// As asked.
    pub reference: String,
    /// What to lock, unless `error` says why not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry: Option<LockedComponent>,
    /// Why it can't be locked: policy, signatures, a moved tag, the
    /// cooldown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Newer versions the cooldown holds back, with their age in hours.
    #[serde(default)]
    pub held: Vec<(String, i64)>,
    /// The resolved version's `component.yaml`, and the locked one's, for
    /// the change report.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest: Option<String>,
    /// The locked version's `component.yaml`, if it changes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_manifest: Option<String>,
}

// ---- Users, roles and the audit log (design/auth.md) --------------

/// A role in an org, lowest first: `viewer` reads every project, `member`
/// gets the org's default project role, `owner` manages the org.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum OrgRole {
    /// Reads every project in the org.
    Viewer,
    /// Gets the org's default project role on every project.
    Member,
    /// Manages every project, the org's members, runners and secrets.
    Owner,
}

/// A role on a project, lowest first: `read` sees runs, logs and files,
/// `run` also triggers, cancels and reruns, `manage` also changes settings,
/// secrets, schedules and members.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum ProjectRole {
    /// Sees runs, jobs, logs and files.
    Read,
    /// Also triggers, cancels and reruns runs.
    Run,
    /// Also changes settings, secrets, schedules and members.
    Manage,
}

/// The most a personal token may do, lowest first; it also never does
/// more than its user may. `read` reads; `run` also triggers, cancels and
/// reruns runs and creates projects; `manage` also changes project
/// settings, secrets and schedules; `owner` also the org's secrets,
/// runners, members and settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum TokenRole {
    /// Reads, as a viewer.
    Read,
    /// Also triggers, cancels and reruns runs.
    Run,
    /// Also changes project settings, secrets and schedules.
    Manage,
    /// Also the org's secrets, runners, members and settings.
    Owner,
}

impl TokenRole {
    /// The cap's name.
    pub fn as_str(self) -> &'static str {
        match self {
            TokenRole::Read => "read",
            TokenRole::Run => "run",
            TokenRole::Manage => "manage",
            TokenRole::Owner => "owner",
        }
    }
}

/// Every personal token starts with this.
pub const PERSONAL_TOKEN_PREFIX: &str = "hod_pat_";

/// A personal token, without its secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct PersonalToken {
    /// Token ID (a UUID).
    pub id: String,
    /// The org it works in.
    pub org: String,
    /// What it is for.
    pub name: String,
    /// The most it may do.
    pub role: TokenRole,
    /// Whose it is: the user's ID.
    pub user: String,
    /// The user's name.
    pub user_name: String,
    /// When it was made.
    #[serde(with = "time::serde::rfc3339")]
    #[cfg_attr(feature = "openapi", schema(value_type = String, format = DateTime))]
    pub created_at: OffsetDateTime,
    /// When it stops working.
    #[serde(with = "time::serde::rfc3339")]
    #[cfg_attr(feature = "openapi", schema(value_type = String, format = DateTime))]
    pub expires_at: OffsetDateTime,
    /// When it was last used, to the minute.
    #[serde(
        default,
        with = "time::serde::rfc3339::option",
        skip_serializing_if = "Option::is_none"
    )]
    #[cfg_attr(feature = "openapi", schema(value_type = Option<String>, format = DateTime))]
    pub last_used_at: Option<OffsetDateTime>,
}

/// `GET /api/v1/orgs/{org}/tokens`: personal tokens, newest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct PersonalTokenList {
    /// The tokens.
    pub tokens: Vec<PersonalToken>,
}

/// `POST /api/v1/orgs/{org}/tokens`: mint a personal token for yourself.
/// Needs a browser session signed in under 10 minutes ago.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct CreateToken {
    /// What it is for.
    pub name: String,
    /// The most it may do [default: the most your org role allows].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<TokenRole>,
    /// How many days it lasts [default: 30, at most the org's
    /// `token_max_days`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub days: Option<u32>,
}

/// A new personal token, shown this once.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct CreatedToken {
    /// The token, starting with `hod_pat_`. Send it as `Authorization: Bearer`.
    pub token: String,
    /// What it is.
    pub info: PersonalToken,
}

/// `POST /api/v1/orgs/{org}/tokens/cli-codes`: approve a token `hod login`
/// asked for. Needs a browser session signed in under 10 minutes ago.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct CreateCliCode {
    /// The port `hod login` listens on, on 127.0.0.1 (1024 to 65535).
    pub port: u16,
    /// The CLI's state, handed back to it unchanged.
    pub state: String,
    /// The CLI's PKCE challenge: base64url SHA-256 of its verifier (S256).
    pub code_challenge: String,
    /// What the token is for, such as `hod on laptop`.
    pub name: String,
    /// The most it may do [default: the most your org role allows].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<TokenRole>,
    /// How many days it lasts [default: 30].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub days: Option<u32>,
}

/// Where the browser goes next: `hod login`'s loopback address, with a
/// one-time code.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct CliCodeRedirect {
    /// `http://127.0.0.1:<port>/callback?code=…&state=…`.
    pub redirect: String,
}

/// `POST /api/v1/tokens/exchange`: trade a `hod login` code and its PKCE
/// verifier for the token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct ExchangeCliCode {
    /// The code from the loopback redirect.
    pub code: String,
    /// The verifier whose SHA-256 was the challenge.
    pub code_verifier: String,
}

/// A user. Users are server-wide; orgs give them roles.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct User {
    /// User ID (a UUID).
    pub id: String,
    /// Display name.
    pub name: String,
    /// Email, for display only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    /// May do anything in every org: granted through the API.
    pub server_admin: bool,
    /// May do anything in every org because the server's config names one
    /// of their identities (`[auth] server_admins`).
    #[serde(default)]
    pub config_admin: bool,
    /// Treated as signed out everywhere.
    pub disabled: bool,
    /// When the user was created.
    #[serde(with = "time::serde::rfc3339")]
    #[cfg_attr(feature = "openapi", schema(value_type = String, format = DateTime))]
    pub created_at: OffsetDateTime,
    /// When the user last signed in through a provider.
    #[serde(
        default,
        with = "time::serde::rfc3339::option",
        skip_serializing_if = "Option::is_none"
    )]
    #[cfg_attr(feature = "openapi", schema(value_type = Option<String>, format = DateTime))]
    pub last_sign_in_at: Option<OffsetDateTime>,
    /// The user's identities at the server's providers.
    #[serde(default)]
    pub identities: Vec<Identity>,
}

/// One of a user's identities at a sign-in provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Identity {
    /// The provider's name in the server's config (`github` for GitHub),
    /// or its issuer URL when no configured provider has it.
    pub provider: String,
    /// The user's login there; empty if the provider gives none.
    pub login: String,
}

/// `PATCH /api/v1/users/{user}`: disable or enable a user, or make them a
/// server admin. Absent fields stay.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct UpdateUser {
    /// Treat the user as signed out everywhere, and refuse their sign-ins.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disabled: Option<bool>,
    /// May do anything in every org.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_admin: Option<bool>,
}

/// `GET /api/v1/users`: every user, oldest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct UserList {
    /// The users.
    pub users: Vec<User>,
}

/// `POST /api/v1/users`: create a user. People who sign in through a
/// provider get one at their first sign-in (auth.md, section 5); a server
/// admin can also create them this way.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct CreateUser {
    /// Display name.
    pub name: String,
    /// Email, for display only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    /// Make the user a server admin.
    #[serde(default)]
    pub server_admin: bool,
}

/// A user's membership of an org.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct OrgMember {
    /// The user's ID.
    pub user: String,
    /// The user's name.
    pub name: String,
    /// The user's role in the org.
    pub role: OrgRole,
    /// `manual`, granted by a person, or `rule`, by the org's role rule.
    pub source: String,
    /// The role the rule gives a member who also has a manual grant; they
    /// get the higher of the two.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule_role: Option<OrgRole>,
    /// When the membership was created.
    #[serde(with = "time::serde::rfc3339")]
    #[cfg_attr(feature = "openapi", schema(value_type = String, format = DateTime))]
    pub created_at: OffsetDateTime,
    /// The user's email, for display.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    /// When the user last signed in through a provider.
    #[serde(
        default,
        with = "time::serde::rfc3339::option",
        skip_serializing_if = "Option::is_none"
    )]
    #[cfg_attr(feature = "openapi", schema(value_type = Option<String>, format = DateTime))]
    pub last_sign_in_at: Option<OffsetDateTime>,
    /// The user's identities at the server's providers.
    #[serde(default)]
    pub identities: Vec<Identity>,
}

/// `GET /api/v1/orgs/{org}/members`: an org's members, by name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct OrgMemberList {
    /// The members.
    pub members: Vec<OrgMember>,
}

/// `PUT /api/v1/orgs/{org}/members/{user}`: give a user a role in the org.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct SetOrgMember {
    /// The role.
    pub role: OrgRole,
}

/// A member's own role on a project, raising what the org gives them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ProjectMember {
    /// The user's ID.
    pub user: String,
    /// The user's name.
    pub name: String,
    /// The role on the project.
    pub role: ProjectRole,
    /// The user's identities at the server's providers.
    #[serde(default)]
    pub identities: Vec<Identity>,
}

/// `GET /api/v1/orgs/{org}/projects/{project}/members`: the roles granted
/// on a project, by name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ProjectMemberList {
    /// The members with a role of their own on the project.
    pub members: Vec<ProjectMember>,
}

/// `PUT /api/v1/orgs/{org}/projects/{project}/members/{user}`: give an org
/// member a role on the project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct SetProjectMember {
    /// The role.
    pub role: ProjectRole,
}

/// An org's settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Org {
    /// Org name.
    pub name: String,
    /// The project role every member gets.
    pub default_project_role: ProjectRole,
    /// The role rule: CEL over a sign-in's `claims`, giving `"owner"`,
    /// `"member"`, `"viewer"` or `""` (design/auth.md, section 5).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role_rule: Option<String>,
    /// The longest a personal token may last, in days.
    pub token_max_days: u32,
    /// The caller's role in the org: `owner` for server admins, absent for
    /// someone who isn't a member (reading its public projects).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub my_role: Option<OrgRole>,
}

/// `PATCH /api/v1/orgs/{org}`: change an org's settings. Absent fields stay.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct UpdateOrg {
    /// The project role every member gets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_project_role: Option<ProjectRole>,
    /// The role rule, checked when saved; `""` removes it. Removing it
    /// leaves the roles it gave.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role_rule: Option<String>,
    /// The longest a personal token may last, in days (1 to 3650). Tokens
    /// made before keep their expiry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_max_days: Option<u32>,
}

/// `PATCH /api/v1/orgs/{org}/projects/{project}`: change a project's
/// settings. Absent fields stay.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct UpdateProject {
    /// Let anyone, signed in or not, read its runs, logs and files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public: Option<bool>,
}

/// `POST /api/v1/orgs/{org}/role-rule/try`: a role rule to try on the
/// claims of the caller's own sign-in, without saving it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct TryRoleRule {
    /// The rule: CEL over `claims`.
    pub rule: String,
}

/// What a role rule gives the caller.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct RoleRuleTrial {
    /// The role the rule gives; absent for none (`""`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<OrgRole>,
    /// The claims it was tried on: those of the sign-in that made the
    /// caller's session.
    #[cfg_attr(feature = "openapi", schema(value_type = Object))]
    pub claims: serde_json::Value,
}

/// Where an invite link stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum InviteState {
    /// Works.
    Live,
    /// As many people joined as it allows.
    UsedUp,
    /// Past its expiry.
    Expired,
    /// Revoked.
    Revoked,
}

/// An invite link, without its secret (design/auth.md, phase A4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Invite {
    /// Invite ID (a UUID).
    pub id: String,
    /// The role it gives.
    pub role: OrgRole,
    /// How many people may join with it.
    pub max_uses: u32,
    /// How many have.
    pub uses: u32,
    /// Where it stands.
    pub state: InviteState,
    /// When it stops working.
    #[serde(with = "time::serde::rfc3339")]
    #[cfg_attr(feature = "openapi", schema(value_type = String, format = DateTime))]
    pub expires_at: OffsetDateTime,
    /// Who made it: a user's ID, or `admin` for the admin token.
    pub created_by: String,
    /// Their name, if a user made it and still exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_by_name: Option<String>,
    /// When it was made.
    #[serde(with = "time::serde::rfc3339")]
    #[cfg_attr(feature = "openapi", schema(value_type = String, format = DateTime))]
    pub created_at: OffsetDateTime,
}

/// `GET /api/v1/orgs/{org}/invites`: an org's invite links, newest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct InviteList {
    /// The invites.
    pub invites: Vec<Invite>,
}

/// `POST /api/v1/orgs/{org}/invites`: make an invite link.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct CreateInvite {
    /// The role it gives.
    pub role: OrgRole,
    /// How many people may join with it [default: 1, at most 1000].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_uses: Option<u32>,
    /// How many days it works [default: 7, at most 30].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub days: Option<u32>,
}

/// A new invite link, with its secret: shown this once.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct CreatedInvite {
    /// What it is.
    pub info: Invite,
    /// The link to send: the server's `/invite#` and the secret.
    pub url: String,
}

/// `POST /api/v1/invites/accept`: join an org through an invite link.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct AcceptInvite {
    /// The secret after `/invite#`, starting with `hod_inv_`.
    pub token: String,
}

/// Where joining through an invite link left the caller.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct AcceptedInvite {
    /// The org joined.
    pub org: String,
    /// The caller's role there now: the invite's, or a higher one they had.
    pub role: OrgRole,
}

/// An entry in an org's audit log: who changed what.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct AuditEvent {
    /// Event ID (a UUID); later events have greater IDs.
    pub id: String,
    /// When it happened.
    #[serde(with = "time::serde::rfc3339")]
    #[cfg_attr(feature = "openapi", schema(value_type = String, format = DateTime))]
    pub at: OffsetDateTime,
    /// Who did it: a user's ID, `admin` for the admin token, or `server` for Hod
    /// itself (such as setting the default role rule).
    pub actor: String,
    /// The user's name, if a user did it and still exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor_name: Option<String>,
    /// What they did, such as `RunTrigger` or `OrgMembers`.
    pub action: String,
    /// What they did it to, such as `app/runs/12`.
    pub target: String,
    /// More about it.
    #[cfg_attr(feature = "openapi", schema(value_type = Object))]
    pub details: serde_json::Value,
    /// The client's IP address: the peer's, or the one a trusted proxy
    /// reported. Absent when unknown, as on events from before it was
    /// recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "openapi", schema(value_type = Option<String>, example = "198.51.100.7"))]
    pub ip: Option<std::net::IpAddr>,
}

/// `GET /api/v1/orgs/{org}/audit`: audit events, newest first.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct AuditPage {
    /// The events.
    pub events: Vec<AuditEvent>,
    /// Pass as `cursor` for the next page; absent on the last.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}
