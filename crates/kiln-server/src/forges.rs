//! Forges in the server (docs/design/forges.md): stored webhook deliveries
//! become runs in the background, and runs' job states become commit
//! statuses that a background sender posts.
//!
//! Both loops wake on `NOTIFY` and also poll, so a lost notification only
//! delays work. Deliveries are processed one at a time, oldest first, by
//! whichever server holds the delivery lock; statuses are claimed row by
//! row, so several servers can send them.

use std::sync::Arc;
use std::time::Duration;

use kiln_api::{JobResult, JobStatus, ReasonCode, RunResult, RunStatus};
use kiln_forge::{CommitStatus, Hook, RepoRef, StatusState};
use kiln_store::forges::DELIVERY_LOCKS;
use kiln_store::{ClaimedDelivery, DeliveryStatus, Job, LockedRun, NewStatus, RunTx, StoredStatus};
use time::OffsetDateTime;
use tokio::sync::Notify;
use tracing::Instrument;
use uuid::Uuid;

use crate::App;
use crate::trigger::{self, Source, Started};

/// The prefix of every status context Kiln posts. A run's own status is
/// `kiln (<trigger>)` ([`run_context`]), which is also what a delivery gets
/// when its pipeline doesn't compile; a job's is `kiln/<job> (<trigger>)`.
pub const PIPELINE_CONTEXT: &str = "kiln";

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
            status_lease: Duration::from_secs(30),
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

/// Waits until woken or `poll` has passed.
async fn wait(notify: &Notify, poll: Duration) {
    let _ = tokio::time::timeout(poll, notify.notified()).await;
}

// ---- Deliveries ---------------------------------------------------------

/// Processes pending deliveries until the server stops.
pub async fn process_deliveries(app: Arc<App>) {
    if app.forges.is_empty() {
        return;
    }
    let mut last_prune: Option<tokio::time::Instant> = None;
    loop {
        if let Err(e) = process_pending(&app).await {
            tracing::warn!(error = %e, "processing webhook deliveries failed");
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
                Err(e) => tracing::warn!(error = %e, "pruning webhook deliveries failed"),
            }
        }
        wait(&app.forge_wake.deliveries, app.forge_settings.poll).await;
    }
}

/// Orgs whose deliveries one server processes at once.
const PARALLEL_ORGS: usize = 4;

/// Processes every due delivery: each org's one at a time, in order, on
/// whichever server takes the org's lock first, and up to
/// [`PARALLEL_ORGS`] orgs at once. An org that fails doesn't stop the
/// others: its error is returned once they are done.
pub async fn process_pending(app: &App) -> Result<(), kiln_store::Error> {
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
async fn process_org(app: &App, org: kiln_store::OrgId) -> Result<(), kiln_store::Error> {
    let name = org.as_uuid().to_string();
    let Some(lock) = app.store.try_named_lock(DELIVERY_LOCKS, &name).await? else {
        return Ok(());
    };
    while let Some(d) = app.store.next_delivery(org).await? {
        process(app, d).await?;
    }
    lock.release().await
}

async fn process(app: &App, d: ClaimedDelivery) -> Result<(), kiln_store::Error> {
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
        Ok(Hook::Rerun(r)) => {
            let (reran, why) = rerun(app, d.org, forge.kind(), &r).await?;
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
        Ok(Hook::Ignore(why)) => {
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
    // Kiln's own pushes, through the git proxy, start no runs (ADR-0014).
    if hook.event.r#type != "pull_request"
        && let Some(job) = store
            .kiln_push(d.org, &hook.clone_url, &hook.event.r#ref, &hook.event.sha)
            .await?
    {
        let why = format!("pushed by Kiln job {job}: Kiln's own pushes don't start runs");
        store
            .end_delivery(d.org, d.id, DeliveryStatus::Ignored, &why)
            .await?;
        return Ok(());
    }
    let repo = forge.repo_for_url(&hook.clone_url);
    let sha = hook.event.sha.clone();
    let trigger_type = hook.event.r#type.clone();
    let src = Source {
        repo_url: hook.clone_url.clone(),
        event: hook.event,
        diff: hook.diff,
        peel_tag: hook.peel_tag,
        origin: trigger::Origin::Delivery(d.id),
        unless_sha: None,
        default_group: None,
    };
    let span = tracing::info_span!("delivery", id = %d.id, event = %d.event, sha = %sha);
    match trigger::start(app, d.org, src).instrument(span).await {
        Ok(Started::Run(run)) => {
            tracing::info!(run = %run, delivery = %d.id, "webhook started a run");
        }
        Ok(Started::NotTriggered(why) | Started::Unchanged(why)) => {
            store
                .end_delivery(d.org, d.id, DeliveryStatus::Ignored, &why)
                .await?;
        }
        Err(trigger::Error::NoPipeline(why)) => {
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
            if let Some(repo) = repo {
                let first = why.lines().next().unwrap_or_default();
                store
                    .set_delivery_status(
                        d.org,
                        d.id,
                        &NewStatus {
                            context: run_context(&trigger_type),
                            forge: forge.kind().into(),
                            forge_repo: repo.to_string(),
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
        }
        Err(trigger::Error::Invalid(why)) => {
            store
                .end_delivery(d.org, d.id, DeliveryStatus::Failed, &why)
                .await?;
        }
        Err(e @ (trigger::Error::Fetch(_) | trigger::Error::Internal(_))) => {
            let why = e.to_string();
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
        }
    }
    Ok(())
}

/// Reruns what the forge asked to ("Re-run" on GitHub): one job of a run
/// and the jobs that need it, or the failed jobs of every ended run of a
/// commit. Returns the first run it reran, if any, and what it did. A run
/// that hasn't ended, or that isn't the repository's, is left alone.
async fn rerun(
    app: &App,
    org: kiln_store::OrgId,
    forge: &str,
    r: &kiln_forge::Rerun,
) -> Result<(Option<Uuid>, String), kiln_store::Error> {
    use crate::scheduler::{self, Error as SchedError, Rerun};
    use kiln_forge::RerunTarget;
    let repo = r.repo.to_string();
    let (runs, which) = match &r.target {
        RerunTarget::Job { run, job } => {
            let Ok(id) = run.parse::<Uuid>() else {
                return Ok((None, format!("{run:?} isn't a Kiln run")));
            };
            if !app.store.run_is_on_forge(org, id, forge, &repo).await? {
                return Ok((None, format!("run {id} isn't one of {repo}'s")));
            }
            (vec![id], Rerun::Job(job.clone()))
        }
        RerunTarget::Commit { sha } => {
            let runs = app
                .store
                .forge_runs_of_commit(org, forge, &repo, sha)
                .await?;
            if runs.is_empty() {
                return Ok((None, format!("no runs of {repo}@{sha} to rerun")));
            }
            (runs, Rerun::Failed)
        }
    };
    let mut reran = None;
    let mut notes = Vec::new();
    for run in runs {
        match scheduler::rerun(&app.store, org, run, which.clone()).await {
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
/// `kiln/test (push)`. The trigger keeps runs on the same commit apart: a
/// push to a branch with a pull request starts a push run and a pull request
/// run, and a release starts a branch run and a tag run.
pub fn context(job: &str, trigger: &str) -> String {
    format!("{PIPELINE_CONTEXT}/{job} ({trigger})")
}

/// The status context of a whole run started by `trigger`, such as
/// `kiln (push)`: one check that branch protection can require, however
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
    let (mut status, result, _) = crate::scheduler::derive_status(jobs, cancelled, started);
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
        (RunStatus::Ended, Some(RunResult::Cancelled)) => "cancelled".into(),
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
            // No failure in sight: the jobs a fail_fast cancelled, when only
            // the failed instance was rerun and succeeded.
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
/// [`crate::scheduler::advance`] brought them up to date. Called inside
/// the transaction that changed them, so statuses follow every change.
pub async fn update_statuses(
    tx: &mut RunTx,
    run: Uuid,
    locked: &LockedRun,
    jobs: &[Job],
) -> Result<(), kiln_store::Error> {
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
                    kiln_api::path_segment(&j.name)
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

/// Posts changed statuses until the server stops.
pub async fn send_statuses(app: Arc<App>) {
    if app.forges.is_empty() {
        return;
    }
    // Each forge's statuses wait for its own probe only: a Forgejo that is
    // down doesn't hold up GitHub's check runs.
    for forge in app.forges.iter() {
        let (app, forge) = (app.clone(), forge.clone());
        tokio::spawn(async move {
            probe(&app, forge.as_ref()).await;
            app.forge_wake
                .probed
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(forge.kind().to_string());
            app.forge_wake.statuses.notify_one();
        });
    }
    loop {
        match send_due(&app).await {
            // A full batch: there may be more.
            Ok(true) => continue,
            Ok(false) => {}
            Err(e) => tracing::warn!(error = %e, "sending commit statuses failed"),
        }
        wait(&app.forge_wake.statuses, app.forge_settings.poll).await;
    }
}

/// Probes the forge, which tells the adapter what it supports (such as
/// Forgejo's `skipped` state), retrying with backoff while the forge can't
/// be reached. Its statuses wait for it: they couldn't be posted meanwhile,
/// and one posted on a wrong guess might be refused for good.
async fn probe(app: &App, forge: &dyn kiln_forge::Forge) {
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
                tracing::warn!(forge = forge.kind(), error = %e, retry_in = ?backoff, "forge probe failed");
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(app.forge_settings.status_backoff_max);
            }
            Err(e) => {
                tracing::warn!(forge = forge.kind(), error = %e, "forge probe failed; sending statuses regardless");
                return;
            }
        }
    }
}

/// How many statuses are claimed at once.
const STATUS_BATCH: i64 = 20;

/// Posts every due status once. Returns whether a full batch was claimed.
pub async fn send_due(app: &App) -> Result<bool, kiln_store::Error> {
    let s = &app.forge_settings;
    // Only forges that have answered their probe: the others' statuses
    // wait, untouched, without holding up these.
    let probed: Vec<String> = app
        .forge_wake
        .probed
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .cloned()
        .collect();
    if probed.is_empty() {
        return Ok(false);
    }
    let batch = app
        .store
        .next_statuses(STATUS_BATCH, s.status_lease, &probed)
        .await?;
    let full = i64::try_from(batch.len()) == Ok(STATUS_BATCH);
    for row in batch {
        let StoredStatus {
            org, id, version, ..
        } = row;
        let repo = RepoRef::parse(&row.status.forge_repo);
        let state = row.status.state;
        let (Some(repo), Some(forge)) = (repo, app.forges.by_kind(&row.status.forge)) else {
            let why = "not a status this server can post";
            tracing::warn!(status = %id, "{why}");
            app.store.status_sent(org, id, version, why, None).await?;
            continue;
        };
        let target_url = if row.status.target_url.is_empty() || org != app.org {
            String::new()
        } else {
            format!(
                "{}{}/orgs/{}/{}",
                app.public_url,
                kiln_api::PREFIX,
                app.org_name,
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
        match forge
            .set_status(&repo, &row.status.sha, &status, prev)
            .await
        {
            Ok(posted) => {
                let posted = posted.as_deref().map(|p| (p, attempt));
                app.store.status_sent(org, id, version, "", posted).await?
            }
            Err(e) => {
                let age = OffsetDateTime::now_utc() - row.updated_at;
                if !e.retryable || age > s.status_give_up {
                    tracing::warn!(
                        context = %status.context, sha = %row.status.sha, error = %e,
                        "giving up on a commit status"
                    );
                    app.store
                        .status_sent(org, id, version, &e.message, None)
                        .await?;
                } else {
                    let after = backoff(row.attempts, s.status_backoff_max);
                    tracing::info!(
                        context = %status.context, error = %e, retry_in = ?after,
                        "posting a commit status failed"
                    );
                    app.store.status_failed(org, id, after, &e.message).await?;
                }
            }
        }
    }
    Ok(full)
}

/// 1 s, 2 s, 4 s, … up to `max`.
fn backoff(attempts: i32, max: Duration) -> Duration {
    Duration::from_secs(1u64 << attempts.clamp(0, 20)).min(max)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(name: &str, status: JobStatus, result: Option<JobResult>, needs: &[&str]) -> Job {
        Job {
            id: Uuid::now_v7(),
            name: name.into(),
            needs: needs.iter().map(|n| n.to_string()).collect(),
            runs_on: vec![],
            capabilities: vec![],
            matrix_of: String::new(),
            matrix_index: 0,
            fail_fast: false,
            max_parallel: 0,
            group: None,
            group_joined: false,
            group_admitted: false,
            allowed: false,
            status,
            result,
            reason_code: None,
            reason: String::new(),
            attempt: 1,
            run_attempt: 1,
            queued_at: None,
            started_at: None,
            finished_at: None,
        }
    }

    #[test]
    fn run_statuses() {
        let t = |m: i64| OffsetDateTime::UNIX_EPOCH + time::Duration::minutes(m);
        let mut a = job("a", JobStatus::Ended, Some(JobResult::Success), &[]);
        a.started_at = Some(t(0));
        a.finished_at = Some(t(1));
        let b = job("b", JobStatus::Running, None, &[]);
        assert_eq!(
            run_status(&[a.clone(), b.clone()], false, true, 1, None),
            (StatusState::Pending, "1 of 2 jobs ended".into())
        );
        let mut b = job("b", JobStatus::Ended, Some(JobResult::Skipped), &[]);
        b.finished_at = Some(t(4));
        assert_eq!(
            run_status(&[a.clone(), b.clone()], false, true, 1, None),
            (StatusState::Success, "succeeded in 4m0s".into())
        );
        let c = job("t (x)", JobStatus::Ended, Some(JobResult::Error), &[]);
        let d = job("lint", JobStatus::Ended, Some(JobResult::Failure), &[]);
        assert_eq!(
            run_status(&[a.clone(), c, d], false, true, 1, None),
            (StatusState::Failure, "failed: t (x), lint".into())
        );
        let q = job("q", JobStatus::Queued, None, &[]);
        assert_eq!(run_status(&[q], false, false, 1, None).1, "queued");
        // After a rerun, only this attempt's jobs time it.
        let mut r = job("r", JobStatus::Ended, Some(JobResult::Success), &[]);
        r.run_attempt = 2;
        r.started_at = Some(t(60));
        r.finished_at = Some(t(62));
        assert_eq!(
            run_status(&[a.clone(), r], false, true, 2, None).1,
            "succeeded in 2m0s"
        );
        // A rerun fail_fast instance that succeeded leaves its siblings
        // cancelled.
        let x = job("t (b)", JobStatus::Ended, Some(JobResult::Cancelled), &[]);
        assert_eq!(
            run_status(&[a, x], false, true, 1, None),
            (StatusState::Failure, "cancelled: t (b)".into())
        );
    }

    #[test]
    fn matrix_job_statuses() {
        let mut a = job("t (a)", JobStatus::Running, None, &[]);
        a.matrix_of = "t".into();
        let mut b = job("t (b)", JobStatus::Waiting, None, &[]);
        b.matrix_of = "t".into();
        b.max_parallel = 1;
        let mut c = job("t (c)", JobStatus::Ended, Some(JobResult::Cancelled), &[]);
        c.reason = "fail_fast: t (a) failed".into();
        let u = job("u", JobStatus::Pending, None, &["t (a)", "t (b)"]);
        let jobs = [a, b.clone(), c.clone(), u.clone()];
        assert_eq!(
            job_status(&u, &jobs),
            (StatusState::Pending, "waiting for t".into())
        );
        assert_eq!(
            job_status(&b, &jobs).1,
            "waiting for a free slot (max_parallel 1)"
        );
        assert_eq!(job_status(&c, &jobs).1, "fail_fast: t (a) failed");
    }

    #[test]
    fn job_statuses() {
        let build = job("build", JobStatus::Running, None, &[]);
        let lint = job("lint", JobStatus::Ended, Some(JobResult::Success), &[]);
        let test = job("test", JobStatus::Pending, None, &["build", "lint"]);
        let jobs = [build.clone(), lint.clone(), test.clone()];
        assert_eq!(
            job_status(&test, &jobs),
            (StatusState::Pending, "waiting for build".into())
        );
        assert_eq!(
            job_status(&build, &jobs),
            (StatusState::Pending, "running".into())
        );
        let mut retried = build.clone();
        retried.attempt = 2;
        assert_eq!(job_status(&retried, &jobs).1, "running (attempt 2)");
        assert_eq!(job_status(&lint, &jobs).0, StatusState::Success);

        let mut failed = job("x", JobStatus::Ended, Some(JobResult::Failure), &[]);
        failed.reason = "step 1 (make) failed with exit code 2".into();
        assert_eq!(
            job_status(&failed, &[]),
            (
                StatusState::Failure,
                "step 1 (make) failed with exit code 2".into()
            )
        );
        let error = job("x", JobStatus::Ended, Some(JobResult::Error), &[]);
        assert_eq!(job_status(&error, &[]).0, StatusState::Error);
        let cancelled = job("x", JobStatus::Ended, Some(JobResult::Cancelled), &[]);
        assert_eq!(
            job_status(&cancelled, &[]),
            (StatusState::Cancelled, "cancelled".into())
        );
        let skipped = job("x", JobStatus::Ended, Some(JobResult::Skipped), &[]);
        assert_eq!(job_status(&skipped, &[]).0, StatusState::Skipped);

        let mut allowed = failed.clone();
        allowed.allowed = true;
        assert_eq!(
            job_status(&allowed, &[]),
            (
                StatusState::Success,
                "failed, allowed: step 1 (make) failed with exit code 2".into()
            )
        );
        let mut timed_out = job("x", JobStatus::Ended, Some(JobResult::TimedOut), &[]);
        timed_out.reason = "the job ran out of time (30m)".into();
        assert_eq!(
            job_status(&timed_out, &[]),
            (
                StatusState::TimedOut,
                "the job ran out of time (30m)".into()
            )
        );
        let mut grouped = job("deploy", JobStatus::Waiting, None, &[]);
        grouped.group = Some("prod".into());
        grouped.group_joined = true;
        assert_eq!(
            job_status(&grouped, &[]).1,
            "waiting for concurrency group prod"
        );
        // An allowed failure doesn't fail the run's status.
        let mut ok = job("a", JobStatus::Ended, Some(JobResult::Success), &[]);
        ok.started_at = Some(time::OffsetDateTime::UNIX_EPOCH);
        ok.finished_at = Some(time::OffsetDateTime::UNIX_EPOCH);
        assert_eq!(
            run_status(&[ok, allowed], false, true, 1, None).0,
            StatusState::Success
        );
    }

    #[test]
    fn durations_and_backoff() {
        assert_eq!(duration(time::Duration::seconds(45)), "45s");
        assert_eq!(duration(time::Duration::seconds(192)), "3m12s");
        assert_eq!(duration(time::Duration::seconds(3720)), "1h2m");
        let max = Duration::from_secs(300);
        assert_eq!(backoff(0, max), Duration::from_secs(1));
        assert_eq!(backoff(3, max), Duration::from_secs(8));
        assert_eq!(backoff(30, max), max);
    }
}
