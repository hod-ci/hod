//! Forges in the server (design/forges.md): stored webhook deliveries
//! become runs in the background, and runs' job states become commit
//! statuses that a background sender posts.
//!
//! Both loops wake on `NOTIFY` and also poll, so a lost notification only
//! delays work. Deliveries are processed one at a time, oldest first, by
//! whichever server holds the delivery lock; statuses are claimed row by
//! row, so several servers can send them.

use hod_api::Chain;
use std::sync::Arc;
use std::time::Duration;

use hod_api::{JobResult, JobStatus, ReasonCode, RunResult, RunStatus};
use hod_forge::{CommitStatus, Hook, RepoRef, StatusState};
use hod_store::forges::DELIVERY_LOCKS;
use hod_store::{ClaimedDelivery, DeliveryStatus, Job, LockedRun, NewStatus, RunTx, StoredStatus};
use tokio::sync::Notify;
use tracing::Instrument;
use uuid::Uuid;

use crate::App;
use crate::trigger::{self, Source, Started};

/// The prefix of every status context Hod posts. A run's own status is
/// `hod (<trigger>)` ([`run_context`]), which is also what a delivery gets
/// when its pipeline doesn't compile; a job's is `hod/<job> (<trigger>)`.
pub const PIPELINE_CONTEXT: &str = "hod";

/// Timings of webhook processing and status sending.
#[derive(Debug, Clone)]
pub struct ForgeSettings {
    /// How often the loops look for work without being woken.
    pub poll: Duration,
    /// Waits between attempts to fetch a delivery's repository; after the
    /// last, the delivery fails.
    pub fetch_retries: Vec<Duration>,
    /// How long a status being posted is reserved.
    pub status_lease: Duration,
    /// The longest wait between attempts to post a status.
    pub status_backoff_max: Duration,
    /// After this long without being posted, a status is given up on.
    pub status_give_up: Duration,
    /// Ended deliveries are deleted after this long.
    pub keep_deliveries: Duration,
}

impl Default for ForgeSettings {
    fn default() -> Self {
        ForgeSettings {
            poll: Duration::from_secs(5),
            fetch_retries: [1, 4, 16, 60, 300].map(Duration::from_secs).to_vec(),
            status_lease: Duration::from_secs(120),
            status_backoff_max: Duration::from_secs(300),
            status_give_up: Duration::from_secs(24 * 3600),
            keep_deliveries: Duration::from_secs(30 * 24 * 3600),
        }
    }
}

/// Wakes the forge loops when the database announces work for them
/// ([`crate::listen`]).
#[derive(Debug, Default)]
pub struct ForgeWake {
    /// A delivery is pending.
    pub deliveries: Notify,
    /// A status changed.
    pub statuses: Notify,
    /// The forges that have answered their probe: statuses for the others
    /// wait, without holding up these.
    pub probed: std::sync::Mutex<std::collections::HashSet<String>>,
}

// ---- Deliveries ---------------------------------------------------------

/// Processes pending deliveries until the server stops. Only runs with a
/// forge configured (`serve`).
pub async fn process_deliveries(app: Arc<App>) {
    let mut last_prune: Option<tokio::time::Instant> = None;
    loop {
        if let Err(e) = process_pending(&app).await {
            tracing::warn!(error = %Chain(&e), "processing webhook deliveries failed");
        }
        if last_prune.is_none_or(|t| t.elapsed() > Duration::from_secs(3600)) {
            last_prune = Some(tokio::time::Instant::now());
            match app
                .store
                .prune_deliveries(app.forge_settings.keep_deliveries)
                .await
            {
                Ok(0) => {}
                Ok(n) => tracing::info!(deleted = n, "pruned old webhook deliveries"),
                Err(e) => tracing::warn!(error = %Chain(&e), "pruning webhook deliveries failed"),
            }
        }
        // Until woken, or `poll` has passed on the server's clock.
        app.clock
            .wait(app.forge_settings.poll, &app.forge_wake.deliveries)
            .await;
    }
}

/// Orgs whose deliveries one server processes at once.
const PARALLEL_ORGS: usize = 4;

/// Processes every due delivery: each org's one at a time, in order, on
/// whichever server takes the org's lock first, and up to
/// [`PARALLEL_ORGS`] orgs at once. An org that fails doesn't stop the
/// others: its error is returned once they are done.
pub async fn process_pending(app: &App) -> Result<(), hod_store::Error> {
    use futures_util::StreamExt;
    let orgs = app.store.orgs_with_due_deliveries(100).await?;
    let results: Vec<_> = futures_util::stream::iter(orgs)
        .map(|org| process_org(app, org))
        .buffer_unordered(PARALLEL_ORGS)
        .collect()
        .await;
    results.into_iter().collect()
}

/// Processes `org`'s due deliveries, if no other server is.
async fn process_org(app: &App, org: hod_store::OrgId) -> Result<(), hod_store::Error> {
    let name = org.as_uuid().to_string();
    let Some(lock) = app.store.try_named_lock(DELIVERY_LOCKS, &name).await? else {
        return Ok(());
    };
    while let Some(d) = app.store.next_delivery(org).await? {
        process(app, d).await?;
    }
    lock.release().await
}

async fn process(app: &App, d: ClaimedDelivery) -> Result<(), hod_store::Error> {
    let store = &app.store;
    let Some(forge) = app.forges.by_kind(&d.forge) else {
        let why = format!("no {} forge is configured", d.forge);
        store
            .end_delivery(d.org, d.id, DeliveryStatus::Failed, &why)
            .await?;
        return Ok(());
    };
    let hook = match forge.parse(&d.event, &d.body) {
        Ok(Hook::Run(r)) => *r,
        Ok(Hook::Repositories(r)) => {
            match repositories(app, d.org, forge, &r).await? {
                Changed::Done(why) => {
                    store
                        .end_delivery(d.org, d.id, DeliveryStatus::Done, &why)
                        .await?;
                }
                Changed::Nothing(why) => {
                    store
                        .end_delivery(d.org, d.id, DeliveryStatus::Ignored, &why)
                        .await?;
                }
                Changed::Retry(why) => retry(app, &d, why).await?,
            }
            return Ok(());
        }
        Ok(Hook::Rerun(r)) => {
            // Sent only for a repository the App is installed on.
            reconnect(app, d.org, forge, r.repo.id).await?;
            let (reran, why) = rerun(app, d.org, forge, &r).await?;
            match reran {
                Some(run) => store.delivery_reran(d.org, d.id, run, &why).await?,
                None => {
                    store
                        .end_delivery(d.org, d.id, DeliveryStatus::Ignored, &why)
                        .await?
                }
            };
            return Ok(());
        }
        // A discarded hook is never stored; one stored before Hod
        // discarded its kind is ignored.
        Ok(Hook::Ignore(why) | Hook::Discard(why)) => {
            store
                .end_delivery(d.org, d.id, DeliveryStatus::Ignored, &why)
                .await?;
            return Ok(());
        }
        Err(e) => {
            store
                .end_delivery(d.org, d.id, DeliveryStatus::Failed, &e.to_string())
                .await?;
            return Ok(());
        }
    };
    // An event for the repository: its forge's App can see it.
    reconnect(app, d.org, forge, hook.repo.id).await?;
    let repo = trigger::Resolved {
        repo_url: hook.repo.clone_url.clone(),
        name: hook.repo.name.to_string(),
        forge: Some((forge.clone(), hook.repo.clone())),
        project: None,
    };
    // Hod's own pushes, through the git proxy, start no runs (ADR-0014).
    if hook.event.r#type != "pull_request"
        && let Some(project) = store.project_for(d.org, repo.identity()).await?
        && let Some(job) = store
            .hod_push(d.org, project.id, &hook.event.r#ref, &hook.event.sha)
            .await?
    {
        let why = format!("pushed by Hod job {job}: Hod's own pushes don't start runs");
        store
            .end_delivery(d.org, d.id, DeliveryStatus::Ignored, &why)
            .await?;
        return Ok(());
    }
    let sha = hook.event.sha.clone();
    let trigger_type = hook.event.r#type.clone();
    let src = Source {
        repo,
        event: hook.event,
        diff: hook.diff,
        peel_tag: hook.peel_tag,
        origin: trigger::Origin::Delivery(d.id),
        unless_sha: None,
        default_group: None,
        new_project_only: false,
        actor_user: None,
    };
    let span = tracing::info_span!("delivery", id = %d.id, event = %d.event, sha = %sha);
    match trigger::start(app, d.org, src).instrument(span).await {
        Ok(Started::Run(run)) => {
            tracing::info!(run = %run, delivery = %d.id, "webhook started a run");
        }
        Ok(Started::NotTriggered(why) | Started::Unchanged(why))
        | Err(trigger::Error::NoPipeline(why)) => {
            store
                .end_delivery(d.org, d.id, DeliveryStatus::Ignored, &why)
                .await?;
        }
        Err(trigger::Error::AlreadyDone) => {}
        Err(trigger::Error::Pipeline(why)) => {
            tracing::info!(error = %why, "the pipeline doesn't compile");
            store
                .end_delivery(d.org, d.id, DeliveryStatus::Failed, &why)
                .await?;
            let first = why.lines().next().unwrap_or_default();
            store
                .set_delivery_status(
                    d.org,
                    d.id,
                    &NewStatus {
                        context: run_context(&trigger_type),
                        forge: forge.kind().into(),
                        forge_repo: hook.repo.name.to_string(),
                        sha,
                        state: StatusState::Failure,
                        description: first.to_string(),
                        target_url: String::new(),
                        job: String::new(),
                        attempt: 1,
                        started_at: None,
                        completed_at: None,
                    },
                )
                .await?;
        }
        Err(trigger::Error::Invalid(why) | trigger::Error::NotVisible(why)) => {
            store
                .end_delivery(d.org, d.id, DeliveryStatus::Failed, &why)
                .await?;
        }
        // ProjectExists: never, without new_project_only.
        Err(
            e @ (trigger::Error::Fetch(_)
            | trigger::Error::Internal(_)
            | trigger::Error::ProjectExists),
        ) => retry(app, &d, e.to_string()).await?,
    }
    Ok(())
}

/// Tries `d` again later, after a failure to reach the forge, or fails it
/// after its last attempt.
async fn retry(app: &App, d: &ClaimedDelivery, why: String) -> Result<(), hod_store::Error> {
    let store = &app.store;
    let retries = &app.forge_settings.fetch_retries;
    match usize::try_from(d.attempts - 1)
        .ok()
        .and_then(|i| retries.get(i))
    {
        Some(after) => {
            tracing::info!(error = %why, retry_in = ?after, "fetching failed; will retry");
            store.retry_delivery(d.org, d.id, *after, &why).await?;
        }
        None => {
            tracing::warn!(error = %why, "fetching failed; giving up");
            let why = format!("{why} (after {} attempts)", d.attempts);
            store
                .end_delivery(d.org, d.id, DeliveryStatus::Failed, &why)
                .await?;
        }
    }
    Ok(())
}

/// Connects the project of repository `id` on `forge` again, if it was Not
/// connected: the forge sent an event for it through its App.
async fn reconnect(
    app: &App,
    org: hod_store::OrgId,
    forge: &Arc<dyn hod_forge::Forge>,
    id: i64,
) -> Result<(), hod_store::Error> {
    for name in app
        .store
        .reconnect_projects(org, forge.kind(), &[id], None)
        .await?
    {
        tracing::info!(project = %name, "connected again by an event from its repository");
    }
    Ok(())
}

/// What a [`Hook::Repositories`] did.
enum Changed {
    /// Projects were created, or marked Not connected or connected again:
    /// the delivery is done, with what changed.
    Done(String),
    /// Nothing: the delivery is ignored, with why.
    Nothing(String),
    /// A repository couldn't be looked up or added: try again later.
    Retry(String),
}

/// Why a project is Not connected, when its repository was removed from
/// the App's repositories.
const REMOVED: &str = "removed from the GitHub App's repositories";

/// Why a project is Not connected, when the App's installation on
/// `account` is suspended: what `unsuspend` connects again.
fn suspended(account: &str) -> String {
    format!("the GitHub App's installation on {account} is suspended")
}

/// Handles a GitHub App's installation event
/// (design/connect-repository.md, section 7): repositories picked one by
/// one become projects, and those the App lost become Not connected.
async fn repositories(
    app: &App,
    org: hod_store::OrgId,
    forge: &Arc<dyn hod_forge::Forge>,
    r: &hod_forge::Repositories,
) -> Result<Changed, hod_store::Error> {
    use hod_forge::{RepositoriesAction as A, Selection};
    let store = &app.store;
    let kind = forge.kind();
    let ids = |v: &[hod_forge::RepoId]| v.iter().map(|r| r.id).collect::<Vec<_>>();
    let names = |v: &[hod_forge::RepoId]| v.iter().map(|r| r.name.clone()).collect::<Vec<_>>();
    let mut notes = Vec::new();
    let list = |v: &[String]| v.join(", ");
    let creates =
        matches!(r.action, A::Installed | A::Changed) && r.selection == Selection::Selected;

    // The repositories to make projects of, looked up before anything
    // changes: a lookup that fails is retried, and a retry that finds
    // projects changed already would say nothing changed.
    let mut found = Vec::new();
    let mut missing = Vec::new();
    if creates {
        for added in &r.added {
            // The payload names the repository only: its clone URL and
            // default branch come from the forge.
            match forge.repository(&added.name, Some(added.id)).await {
                Ok(Some(repo)) => found.push((added, repo)),
                Ok(None) => missing.push(added.name.to_string()),
                Err(e) => {
                    return Ok(Changed::Retry(format!(
                        "looking up {} on {kind}: {e}",
                        added.name
                    )));
                }
            }
        }
    }

    // What the App lost.
    let (account, reason) = match r.action {
        A::Uninstalled => (
            Some(r.account.as_str()),
            format!("the GitHub App was uninstalled from {}", r.account),
        ),
        A::Suspended => (Some(r.account.as_str()), suspended(&r.account)),
        _ => (None, REMOVED.to_string()),
    };
    if account.is_some() || !r.removed.is_empty() {
        forge.forget(&names(&r.removed), account);
        let lost = store
            .disconnect_projects(org, kind, &ids(&r.removed), account, &reason)
            .await?;
        if !lost.is_empty() {
            notes.push(format!("not connected ({reason}): {}", list(&lost)));
        }
    }

    // What it can see again, or newly.
    let back = match r.action {
        A::Unsuspended => {
            let s = suspended(&r.account);
            store
                .reconnect_projects(org, kind, &ids(&r.added), Some((&r.account, &s)))
                .await?
        }
        _ => {
            store
                .reconnect_projects(org, kind, &ids(&r.added), None)
                .await?
        }
    };
    if !back.is_empty() {
        notes.push(format!("connected again: {}", list(&back)));
    }
    if creates {
        let mut created = Vec::new();
        for (added, found) in found {
            let repo = trigger::Resolved {
                repo_url: found.clone_url.clone(),
                name: found.name.to_string(),
                forge: Some((forge.clone(), found)),
                project: None,
            };
            match trigger::add_project(app, org, &repo, false).await {
                Ok((project, true)) => {
                    tracing::info!(project = %project.name, repo = %repo.name, "project added by the GitHub App's installation");
                    created.push(project.name);
                }
                Ok((_, false)) => {}
                Err(trigger::Error::Fetch(why) | trigger::Error::Internal(why)) => {
                    return Ok(Changed::Retry(why));
                }
                Err(e) => notes.push(format!("{}: {e}", added.name)),
            }
        }
        if !created.is_empty() {
            notes.push(format!("created: {}", list(&created)));
        }
        if !missing.is_empty() {
            notes.push(format!("not found on {kind}: {}", list(&missing)));
        }
    }
    if notes.is_empty() {
        let why = match (r.action, r.selection) {
            (A::Installed, Selection::All) => {
                "installed on all repositories: add them as projects in Add repository".to_string()
            }
            (A::Changed, _) if r.added.is_empty() && r.removed.is_empty() => {
                "no repositories named, as when all repositories become a selection: \
                 projects change when GitHub names their repositories"
                    .to_string()
            }
            (A::Changed, Selection::All) => {
                "added to all repositories: add them as projects in Add repository".to_string()
            }
            _ => "no project changed".to_string(),
        };
        return Ok(Changed::Nothing(why));
    }
    Ok(Changed::Done(notes.join("; ")))
}

/// Reruns what the forge asked to ("Re-run" on GitHub): one job of a run
/// and the jobs that need it, or the failed jobs of every ended run of a
/// commit. Returns the first run it reran, if any, and what it did. A run
/// that hasn't ended, or that isn't the repository's, is left alone.
async fn rerun(
    app: &App,
    org: hod_store::OrgId,
    forge: &Arc<dyn hod_forge::Forge>,
    r: &hod_forge::Rerun,
) -> Result<(Option<Uuid>, String), hod_store::Error> {
    use crate::advance::{self, Error as SchedError, Rerun};
    use hod_forge::RerunTarget;
    let repo = r.repo.name.to_string();
    // The repository's project by its ID, or the one it would adopt.
    let identity = hod_store::RepoIdentity::Forge {
        forge: forge.kind(),
        id: r.repo.id,
        name: &repo,
        clone_url: &r.repo.clone_url,
        project: None,
    };
    let Some(project) = app.store.project_for(org, identity).await? else {
        return Ok((None, format!("{repo} has no project")));
    };
    let (runs, which) = match &r.target {
        RerunTarget::Job { run, job } => {
            let Ok(id) = run.parse::<Uuid>() else {
                return Ok((None, format!("{run:?} isn't a Hod run")));
            };
            if !app.store.run_is_in_project(org, id, project.id).await? {
                return Ok((None, format!("run {id} isn't one of {repo}'s")));
            }
            (vec![id], Rerun::Job(job.clone()))
        }
        RerunTarget::Commit { sha } => {
            let runs = app.store.runs_of_commit(org, project.id, sha).await?;
            if runs.is_empty() {
                return Ok((None, format!("no runs of {repo}@{sha} to rerun")));
            }
            (runs, Rerun::Failed)
        }
    };
    let mut reran = None;
    let mut notes = Vec::new();
    for run in runs {
        match advance::rerun(&app.store, org, run, which.clone()).await {
            Ok(attempt) => {
                tracing::info!(run = %run, attempt, ?which, "rerun from the forge");
                reran = reran.or(Some(run));
                notes.push(format!("run {run}: attempt {attempt}"));
            }
            Err(SchedError::Store(e)) => return Err(e),
            Err(SchedError::NotFound) => notes.push(format!("run {run}: no such job")),
            Err(e) => notes.push(format!("run {run}: {e}")),
        }
    }
    // A rerun that found nothing to do (a run still going, nothing failed)
    // is no failure of the delivery's: it is ignored, with the reason.
    Ok((reran, notes.join("; ")))
}

// ---- Desired statuses ---------------------------------------------------

/// The status context of a job in a run started by `trigger`, such as
/// `hod/test (push)`. The trigger keeps runs on the same commit apart: a
/// push to a branch with a pull request starts a push run and a pull request
/// run, and a release starts a branch run and a tag run.
pub fn context(job: &str, trigger: &str) -> String {
    format!("{PIPELINE_CONTEXT}/{job} ({trigger})")
}

/// The status context of a whole run started by `trigger`, such as
/// `hod (push)`: one check that branch protection can require, however
/// many jobs (and matrix instances) the pipeline has.
pub fn run_context(trigger: &str) -> String {
    format!("{PIPELINE_CONTEXT} ({trigger})")
}

/// What a run's own commit status says, from its jobs, in run attempt
/// `attempt`. `waiting` is the concurrency group the run waits for, if it
/// does.
pub fn run_status(
    jobs: &[Job],
    cancelled: bool,
    started: bool,
    attempt: i32,
    waiting: Option<&str>,
) -> (StatusState, String) {
    let (mut status, result, _) = crate::advance::derive_status(jobs, cancelled, started);
    if waiting.is_some() && status == RunStatus::Queued {
        status = RunStatus::Waiting;
    }
    let ended = jobs.iter().filter(|j| j.status == JobStatus::Ended).count();
    let description = match (status, result) {
        (RunStatus::Queued, _) => "queued".to_string(),
        (RunStatus::Waiting, _) => format!(
            "waiting for concurrency group {}",
            waiting.unwrap_or_default()
        ),
        (RunStatus::Canceling, _) => "cancelling".into(),
        (RunStatus::Running, _) => format!("{ended} of {} jobs ended", jobs.len()),
        (RunStatus::Ended, Some(RunResult::Success)) => {
            // This attempt's jobs: those a rerun left alone ran earlier.
            let first = this_attempt(jobs, attempt)
                .filter_map(|j| j.started_at)
                .min();
            let last = this_attempt(jobs, attempt)
                .filter_map(|j| j.finished_at)
                .max();
            match (first, last) {
                (Some(s), Some(f)) => format!("succeeded in {}", duration(f - s)),
                _ => "succeeded".into(),
            }
        }
        (RunStatus::Ended, Some(RunResult::Cancelled)) if cancelled => "cancelled".into(),
        (RunStatus::Ended, _) => {
            let failed: Vec<&str> = jobs
                .iter()
                .filter(|j| {
                    !j.allowed
                        && matches!(
                            j.result,
                            Some(JobResult::Failure | JobResult::Error | JobResult::TimedOut)
                        )
                })
                .map(|j| j.name.as_str())
                .collect();
            // No failure in sight (the run ended `cancelled`): the jobs
            // their concurrency group superseded or skipped, or those a
            // fail_fast cancelled when only the failed instance was rerun
            // and succeeded.
            let mut d = if failed.is_empty() {
                let cancelled: Vec<&str> = jobs
                    .iter()
                    .filter(|j| j.result == Some(JobResult::Cancelled))
                    .map(|j| j.name.as_str())
                    .collect();
                format!("cancelled: {}", cancelled.join(", "))
            } else {
                format!("failed: {}", failed.join(", "))
            };
            if d.chars().count() > 140 {
                d = d.chars().take(139).collect::<String>() + "…";
            }
            d
        }
    };
    let state = match (status, result) {
        (RunStatus::Ended, Some(RunResult::Success)) => StatusState::Success,
        (RunStatus::Ended, Some(RunResult::Cancelled)) => StatusState::Cancelled,
        (RunStatus::Ended, _) => StatusState::Failure,
        _ => StatusState::Pending,
    };
    (state, description)
}

/// The jobs that ran in run attempt `attempt`, or all of them if none did.
fn this_attempt(jobs: &[Job], attempt: i32) -> impl Iterator<Item = &Job> {
    let any = jobs.iter().any(|j| j.run_attempt == attempt);
    jobs.iter()
        .filter(move |j| !any || j.run_attempt == attempt)
}

/// Records the commit status each of a forge run's jobs should show, after
/// [`crate::advance::advance`] brought them up to date. Called inside
/// the transaction that changed them, so statuses follow every change.
pub async fn update_statuses(
    tx: &mut RunTx,
    run: Uuid,
    locked: &LockedRun,
    jobs: &[Job],
) -> Result<(), hod_store::Error> {
    let Some((forge, repo)) = &locked.forge else {
        return Ok(());
    };
    let (state, description) = run_status(
        jobs,
        locked.cancelled,
        locked.started,
        locked.attempt,
        locked.group.as_deref().filter(|_| locked.waiting()),
    );
    let run_status = NewStatus {
        context: run_context(&locked.trigger),
        forge: forge.clone(),
        forge_repo: repo.clone(),
        sha: locked.sha.clone(),
        state,
        description,
        target_url: format!("projects/{}/runs/{}", locked.project, locked.number),
        job: String::new(),
        attempt: locked.attempt,
        started_at: this_attempt(jobs, locked.attempt)
            .filter_map(|j| j.started_at)
            .min(),
        completed_at: if jobs.iter().all(|j| j.status == JobStatus::Ended) {
            this_attempt(jobs, locked.attempt)
                .filter_map(|j| j.finished_at)
                .max()
        } else {
            None
        },
    };
    let statuses: Vec<NewStatus> = std::iter::once(run_status)
        .chain(jobs.iter().map(|j| {
            let (state, description) = job_status(j, jobs);
            NewStatus {
                context: context(&j.name, &locked.trigger),
                forge: forge.clone(),
                forge_repo: repo.clone(),
                sha: locked.sha.clone(),
                state,
                description,
                // Relative to the org's API URL; the sender completes it.
                target_url: format!(
                    "projects/{}/runs/{}/jobs/{}",
                    locked.project,
                    locked.number,
                    hod_api::path_segment(&j.name)
                ),
                job: j.name.clone(),
                attempt: j.run_attempt,
                started_at: j.started_at,
                completed_at: j.finished_at.filter(|_| j.status == JobStatus::Ended),
            }
        }))
        .collect();
    let changed = tx.set_statuses(run, &statuses).await?;
    if changed {
        tx.notify_statuses().await?;
    }
    Ok(())
}

/// What a job's commit status says: its state and a short description.
pub fn job_status(j: &Job, jobs: &[Job]) -> (StatusState, String) {
    let attempt = if j.attempt > 1 {
        format!(" (attempt {})", j.attempt)
    } else {
        String::new()
    };
    let reason = |default: &str| {
        if j.reason.is_empty() {
            default.to_string()
        } else {
            j.reason.clone()
        }
    };
    match j.status {
        JobStatus::Waiting if j.group_joined && !j.group_admitted => (
            StatusState::Pending,
            format!(
                "waiting for concurrency group {}",
                j.group.as_deref().unwrap_or_default()
            ),
        ),
        JobStatus::Ended if j.allowed => (
            StatusState::Success,
            format!("failed, allowed: {}", reason("failed")),
        ),
        JobStatus::Waiting if j.max_parallel > 0 => (
            StatusState::Pending,
            format!("waiting for a free slot (max_parallel {})", j.max_parallel),
        ),
        JobStatus::Pending | JobStatus::Waiting => {
            // A matrix's instances are named once, by their job key.
            let mut waiting: Vec<&str> = Vec::new();
            for o in jobs {
                if j.needs.contains(&o.name) && o.status != JobStatus::Ended {
                    let name = if o.matrix_of.is_empty() {
                        &o.name
                    } else {
                        &o.matrix_of
                    };
                    if !waiting.contains(&name.as_str()) {
                        waiting.push(name);
                    }
                }
            }
            let d = if waiting.is_empty() {
                "waiting".to_string()
            } else {
                format!("waiting for {}", waiting.join(", "))
            };
            (StatusState::Pending, d)
        }
        JobStatus::Queued => (StatusState::Pending, format!("queued{attempt}")),
        JobStatus::Assigned => (StatusState::Pending, format!("starting{attempt}")),
        JobStatus::Running => (StatusState::Pending, format!("running{attempt}")),
        JobStatus::Canceling => (StatusState::Pending, "cancelling".into()),
        JobStatus::Ended => match j.result {
            Some(JobResult::Success) => {
                let d = match (j.started_at, j.finished_at) {
                    (Some(s), Some(f)) => format!("succeeded in {}", duration(f - s)),
                    _ => "succeeded".into(),
                };
                (StatusState::Success, d)
            }
            Some(JobResult::Skipped) => {
                let d = if j.reason_code == Some(ReasonCode::Dependency) {
                    reason("skipped: a job it needs didn't succeed")
                } else {
                    reason("skipped")
                };
                (StatusState::Skipped, d)
            }
            Some(JobResult::Cancelled) if j.reason.starts_with("fail_fast:") => {
                (StatusState::Cancelled, j.reason.clone())
            }
            Some(JobResult::Cancelled) => (StatusState::Cancelled, "cancelled".into()),
            Some(JobResult::Error) => (StatusState::Error, reason("error")),
            Some(JobResult::TimedOut) => (StatusState::TimedOut, reason("timed out")),
            Some(JobResult::Failure) | None => (StatusState::Failure, reason("failed")),
        },
    }
}

/// `3m12s`, `45s`, `1h2m`.
fn duration(d: time::Duration) -> String {
    let s = d.whole_seconds().max(0);
    match s {
        0..60 => format!("{s}s"),
        60..3600 => format!("{}m{}s", s / 60, s % 60),
        _ => format!("{}h{}m", s / 3600, s % 3600 / 60),
    }
}

// ---- Sending ------------------------------------------------------------

/// Posts changed statuses until the server stops. Only runs with a forge
/// configured (`serve`).
pub async fn send_statuses(app: Arc<App>) {
    // Each forge's statuses wait for its own probe only: a Forgejo that is
    // down doesn't hold up GitHub's check runs.
    for forge in app.forges.iter() {
        let (app, forge) = (app.clone(), forge.clone());
        tokio::spawn(async move {
            probe(&app, forge.as_ref()).await;
            crate::lock(&app.forge_wake.probed).insert(forge.kind().to_string());
            app.forge_wake.statuses.notify_one();
        });
    }
    loop {
        match send_due(&app).await {
            // One was due: there may be more.
            Ok(true) => continue,
            Ok(false) => {}
            Err(e) => tracing::warn!(error = %Chain(&e), "sending commit statuses failed"),
        }
        app.clock
            .wait(app.forge_settings.poll, &app.forge_wake.statuses)
            .await;
    }
}

/// Probes the forge, which tells the adapter what it supports (such as
/// Forgejo's `skipped` state), retrying with backoff while the forge can't
/// be reached. Its statuses wait for it: they couldn't be posted meanwhile,
/// and one posted on a wrong guess might be refused for good.
async fn probe(app: &App, forge: &dyn hod_forge::Forge) {
    let mut backoff = Duration::from_secs(1);
    loop {
        match forge.probe().await {
            Ok(info) => {
                tracing::info!(
                    forge = forge.kind(),
                    version = %info.version,
                    user = %info.user,
                    "forge reachable"
                );
                return;
            }
            Err(e) if e.retryable => {
                tracing::warn!(forge = forge.kind(), error = %Chain(&e), retry_in = ?backoff, "forge probe failed");
                app.clock.sleep(backoff).await;
                backoff = (backoff * 2).min(app.forge_settings.status_backoff_max);
            }
            Err(e) => {
                tracing::warn!(forge = forge.kind(), error = %Chain(&e), "forge probe failed; sending statuses regardless");
                return;
            }
        }
    }
}

/// Posts the status that has waited longest, if one is due. Returns
/// whether one was.
///
/// Each status is claimed on its own, just before it is posted, and the
/// post must end before the claim does: a claim that ran out lets another
/// server post the same row (two GitHub check runs, or an older version
/// posted after a newer one). The result is saved only under the claim it
/// was posted with.
pub async fn send_due(app: &App) -> Result<bool, hod_store::Error> {
    let s = &app.forge_settings;
    // Only forges that have answered their probe: the others' statuses
    // wait, untouched, without holding up these.
    let probed: Vec<String> = crate::lock(&app.forge_wake.probed)
        .iter()
        .cloned()
        .collect();
    if probed.is_empty() {
        return Ok(false);
    }
    let Some(row) = app
        .store
        .next_statuses(1, s.status_lease, &probed)
        .await?
        .into_iter()
        .next()
    else {
        return Ok(false);
    };
    let StoredStatus {
        org,
        id,
        version,
        claimed_until: claimed,
        ..
    } = row;
    let lost = |done: bool| {
        if !done {
            tracing::warn!(status = %id, "a commit status's claim ran out while it was posted");
        }
    };
    // GitLab's projects may be in nested groups: `group/sub/app`.
    let repo = RepoRef::parse_nested(&row.status.forge_repo);
    let state = row.status.state;
    let (Some(repo), Some(forge)) = (repo, app.forges.by_kind(&row.status.forge)) else {
        let why = "not a status this server can post";
        tracing::warn!(status = %id, "{why}");
        lost(
            app.store
                .status_sent(org, id, claimed, version, why, None)
                .await?,
        );
        return Ok(true);
    };
    let target_url = if row.status.target_url.is_empty() {
        String::new()
    } else {
        format!(
            "{}{}/orgs/{}/{}",
            app.public_url,
            hod_api::PREFIX,
            row.org_name,
            row.status.target_url
        )
    };
    let status = CommitStatus {
        context: row.status.context.clone(),
        state,
        description: row.status.description.clone(),
        target_url,
        external_id: match row.run {
            Some(run) if !row.status.job.is_empty() => format!("{run}/{}", row.status.job),
            _ => String::new(),
        },
        started_at: row.status.started_at,
        completed_at: row.status.completed_at,
    };
    // What an earlier post for this attempt made, to update it; a new
    // attempt gets a report of its own.
    let attempt = row.status.attempt;
    let prev = (!row.external_id.is_empty() && row.external_attempt == attempt)
        .then_some(row.external_id.as_str());
    // Real time, as the forge's requests take: the claim is in the
    // database's, which a test may move on.
    let posted = tokio::time::timeout(
        post_deadline(s.status_lease),
        forge.set_status(&repo, &row.status.sha, &status, prev),
    )
    .await
    .unwrap_or_else(|_| {
        Err(hod_forge::StatusError {
            retryable: true,
            message: "the forge took too long to answer".into(),
        })
    });
    match posted {
        Ok(posted) => {
            let posted = posted.as_deref().map(|p| (p, attempt));
            lost(
                app.store
                    .status_sent(org, id, claimed, version, "", posted)
                    .await?,
            );
        }
        Err(e) => {
            let age = app.clock.now() - row.updated_at;
            if !e.retryable || age > s.status_give_up {
                tracing::warn!(
                    context = %status.context, sha = %row.status.sha, error = %Chain(&e),
                    "giving up on a commit status"
                );
                lost(
                    app.store
                        .status_sent(org, id, claimed, version, &e.message, None)
                        .await?,
                );
            } else {
                let after = backoff(row.attempts, s.status_backoff_max);
                tracing::info!(
                    context = %status.context, error = %Chain(&e), retry_in = ?after,
                    "posting a commit status failed"
                );
                lost(
                    app.store
                        .status_failed(org, id, claimed, after, &e.message)
                        .await?,
                );
            }
        }
    }
    Ok(true)
}

/// How long a post may take under a claim of `lease`: a quarter of it is
/// left for saving the result.
fn post_deadline(lease: Duration) -> Duration {
    lease - lease / 4
}

/// 1 s, 2 s, 4 s, … up to `max`.
fn backoff(attempts: i32, max: Duration) -> Duration {
    Duration::from_secs(1u64 << attempts.clamp(0, 20)).min(max)
}

#[cfg(test)]
mod tests;
