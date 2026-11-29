//! Moves runs forward (docs/design/server-state.md, section 4). There is no
//! background loop: [`advance`] runs inside every transaction that changes a
//! job (planning a run, cancelling it, dispatching a job, a job's completion
//! or loss), so no change is ever missed. The run's row lock serializes
//! them, and every transaction here locks the run before its jobs.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use buffa::Message;
use kiln_api::{JobResult, JobStatus, ReasonCode, RunResult, RunStatus};
use kiln_pipeline::{Decision, Pipeline, Skip, decide_job, ir};
use kiln_store::runners::{AfterFailure, JobFile, Lease, Released, RetryFacts};
use kiln_store::{Ending, Job, LockedRun, NewRun, OrgId, RunTx, Store};
use uuid::Uuid;

/// A scheduler error.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// No such run or job in the org.
    #[error("not found")]
    NotFound,
    /// The run is in a state that doesn't allow this, for this reason.
    #[error("{0}")]
    Conflict(String),
    /// The request asks for nothing to be done, for this reason.
    #[error("{0}")]
    Nothing(String),
    /// The database failed.
    #[error(transparent)]
    Store(#[from] kiln_store::Error),
}

/// Stores a planned run and queues the jobs that need nothing, in one
/// transaction. Returns the run's ID. For tests: triggers use
/// [`plan_run_for`].
pub async fn plan_run(store: &Store, org: OrgId, run: NewRun) -> Result<Uuid, Error> {
    plan_run_for(store, org, run, crate::trigger::Origin::Api)
        .await?
        .ok_or(Error::NotFound)
}

/// [`plan_run`] for what asked for it: a webhook delivery or a schedule's
/// fire is marked done in the same transaction. `None` (and no run) if it
/// isn't pending any more: one delivery or fire never starts two runs.
pub async fn plan_run_for(
    store: &Store,
    org: OrgId,
    run: NewRun,
    origin: crate::trigger::Origin,
) -> Result<Option<Uuid>, Error> {
    use crate::trigger::Origin;
    let mut tx = store.begin(org).await?;
    let (id, _) = tx.create_run(run).await?;
    let pending = match origin {
        Origin::Api => true,
        Origin::Delivery(d) => tx.delivery_done(d, id).await?,
        Origin::Fire(f) => tx.fire_done(f, id).await?,
    };
    if !pending {
        return Ok(None);
    }
    let locked = tx.lock_run(id).await?.ok_or(Error::NotFound)?;
    advance(&mut tx, id, &locked).await?;
    tx.commit().await?;
    Ok(Some(id))
}

/// Cancels a run: jobs that haven't been assigned end `cancelled` at once;
/// assigned and running jobs become `canceling`, and `Sync` and
/// `PushJobEvents` tell their runners to stop them. Idempotent; cancelling
/// an ended run changes nothing.
pub async fn cancel_run(store: &Store, org: OrgId, run: Uuid) -> Result<(), Error> {
    let mut tx = store.begin(org).await?;
    let mut locked = tx.lock_run(run).await?.ok_or(Error::NotFound)?;
    if locked.status == RunStatus::Ended {
        return Ok(());
    }
    let why = Ending::new(ReasonCode::Cancelled, "the run was cancelled");
    tx.mark_cancelled(run, &why).await?;
    if !locked.cancelled {
        locked.cancelled = true;
        locked.cancel = why;
    }
    advance(&mut tx, run, &locked).await?;
    tx.commit().await?;
    Ok(())
}

/// Which jobs [`rerun`] runs again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Rerun {
    /// The jobs that didn't succeed (`failure`, `error`, `cancelled`,
    /// `timed_out`) and every job that needs them, transitively.
    Failed,
    /// Every job.
    All,
    /// One job, whatever its result, and every job that needs it,
    /// transitively (GitHub's "Re-run" on one check run).
    Job(String),
}

/// Starts the next attempt of an ended run, in one transaction: the chosen
/// jobs go back to `pending` and are decided again. Jobs that aren't rerun
/// keep their results and files, so the jobs that need them get them as
/// before. Returns the new attempt.
pub async fn rerun(store: &Store, org: OrgId, run: Uuid, which: Rerun) -> Result<i32, Error> {
    let mut tx = store.begin(org).await?;
    let mut locked = tx.lock_run(run).await?.ok_or(Error::NotFound)?;
    if locked.status != RunStatus::Ended {
        return Err(Error::Conflict(format!(
            "the run is {}: only an ended run can be rerun",
            locked.status
        )));
    }
    let jobs = tx.jobs(run).await?;
    if let Rerun::Job(name) = &which
        && !jobs.iter().any(|j| &j.name == name || &j.matrix_of == name)
    {
        return Err(Error::NotFound);
    }
    let picked = rerun_set(&jobs, &which);
    if picked.is_empty() {
        return Err(Error::Nothing("no job failed: nothing to rerun".into()));
    }
    let attempt = tx.next_run_attempt(run).await?;
    for j in jobs.iter().filter(|j| picked.contains(&j.id)) {
        tx.reset_job(j.id, attempt).await?;
    }
    // The new attempt isn't cancelled and hasn't started, and joins its
    // concurrency group again: the last started wins.
    locked.cancelled = false;
    locked.cancel = Ending::new(ReasonCode::Cancelled, "the run was cancelled");
    locked.started = false;
    locked.attempt = attempt;
    locked.group_admitted = false;
    advance(&mut tx, run, &locked).await?;
    tx.commit().await?;
    Ok(attempt)
}

/// The jobs a rerun resets.
fn rerun_set(jobs: &[Job], which: &Rerun) -> HashSet<Uuid> {
    if *which == Rerun::All {
        return jobs.iter().map(|j| j.id).collect();
    }
    let mut names: HashSet<&str> = jobs
        .iter()
        .filter(|j| match which {
            // A matrix's job key reruns every instance.
            Rerun::Job(name) => &j.name == name || &j.matrix_of == name,
            _ => matches!(
                j.result,
                Some(
                    JobResult::Failure
                        | JobResult::Error
                        | JobResult::Cancelled
                        | JobResult::TimedOut
                )
            ),
        })
        .map(|j| j.name.as_str())
        .collect();
    loop {
        let before = names.len();
        for j in jobs {
            if j.needs.iter().any(|n| names.contains(n.as_str())) {
                names.insert(j.name.as_str());
            }
        }
        if names.len() == before {
            break;
        }
    }
    jobs.iter()
        .filter(|j| names.contains(j.name.as_str()))
        .map(|j| j.id)
        .collect()
}

/// Decides every pending job whose needs have ended (or cancels the run's
/// jobs), then recomputes the run's status and result. `locked` is what
/// locking the run returned, brought up to date with any change the caller
/// made to the run's row since.
pub async fn advance(tx: &mut RunTx, run: Uuid, locked: &LockedRun) -> Result<(), Error> {
    let mut jobs = tx.jobs(run).await?;
    // The outputs of ended jobs, for the pending jobs that read them.
    let mut outputs: Outputs = HashMap::new();
    if jobs.iter().any(|j| j.status == JobStatus::Pending) {
        for (job, name, json) in tx.output_values(run).await? {
            if let Some(v) = serde_json::from_str(&json)
                .ok()
                .and_then(|v| kiln_pipeline::outputs::from_json(&v))
            {
                outputs.entry(job).or_default().insert(name, v);
            }
        }
    }
    let changes = plan_changes(locked, &jobs, &outputs);
    for (id, to) in &changes {
        match to {
            To::Queued => tx.queue_job(*id).await?,
            To::Waiting => tx.wait_job(*id, false).await?,
            To::Join => tx.wait_job(*id, true).await?,
            To::Canceling(why) => tx.set_canceling(*id, why).await?,
            To::Ended(end) => tx.end_job(*id, end).await?,
        }
    }
    apply(&mut jobs, &changes);
    if changes.iter().any(|(_, to)| matches!(to, To::Queued)) {
        tx.notify_queued().await?;
    }
    let (mut status, result, started) = derive_status(&jobs, locked.cancelled, locked.started);
    if locked.waiting() && status == RunStatus::Queued {
        status = RunStatus::Waiting;
    }
    let changed = !changes.is_empty() || status != locked.status || result != locked.result;
    if changed {
        tx.set_run_status(run, status, result, started).await?;
    }
    // A member joined a group, or one that may hold one moved on:
    // admission looks again (crate::concurrency). A grouped job that ended
    // in this transaction freed its group even when nothing else changed
    // (no dependents, the run goes on).
    let grouped = jobs.iter().any(|j| j.group.is_some());
    let wake = if changed {
        locked.group.is_some() || grouped
    } else {
        grouped && ended_grouped_job(tx, &jobs).await?
    };
    if wake {
        tx.notify_groups().await?;
    }
    crate::forges::update_statuses(tx, run, locked, &jobs).await?;
    Ok(())
}

/// Whether a job with a concurrency group ended in this transaction: its
/// `finished_at` is the transaction's time.
async fn ended_grouped_job(tx: &mut RunTx, jobs: &[Job]) -> Result<bool, Error> {
    // Most advances (a dispatch, a requeue) end nothing: skip the query.
    if !jobs
        .iter()
        .any(|j| j.group.is_some() && j.finished_at.is_some())
    {
        return Ok(false);
    }
    let now = tx.now().await?;
    Ok(jobs
        .iter()
        .any(|j| j.group.is_some() && j.finished_at == Some(now)))
}

/// Brings a run's commit statuses up to date after one of its jobs moved
/// from `assigned` to `running`. That happens when the job's lease is
/// renewed, outside any run transaction, so [`advance`] doesn't see it.
pub async fn job_started(store: &Store, org: OrgId, run: Uuid) -> Result<(), Error> {
    let mut tx = store.begin(org).await?;
    let Some(locked) = tx.lock_run(run).await? else {
        return Ok(());
    };
    if locked.forge.is_none() {
        return Ok(());
    }
    let jobs = tx.jobs(run).await?;
    crate::forges::update_statuses(&mut tx, run, &locked, &jobs).await?;
    tx.commit().await?;
    Ok(())
}

/// A job leased by [`dispatch`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Dispatched {
    /// The job.
    pub job: Uuid,
    /// Its run.
    pub run: Uuid,
    /// The lease.
    pub lease: Lease,
    /// It runs alone on its runner: nothing else is dispatched beside it.
    pub alone: bool,
}

/// Leases the oldest queued job that `runner` can run (its `runs-on` labels
/// and capabilities are covered) for `ttl`. Skips jobs whose run another
/// transaction is changing, rather than waiting for it. A job that must run
/// alone (secrets.md, phase S5) goes only to a runner that holds no job,
/// and a runner that holds one gets nothing else. A busy runner whose oldest
/// candidate must run alone gets nothing newer either: it drains, so the
/// job isn't passed over for as long as work keeps coming.
pub async fn dispatch(
    store: &Store,
    org: OrgId,
    runner: &kiln_store::Runner,
    ttl: Duration,
) -> Result<Option<Dispatched>, Error> {
    let candidates = store
        .queued_candidates(org, &runner.labels, &runner.capabilities, 20)
        .await?;
    for kiln_store::runners::Candidate { job: c, alone } in candidates {
        let mut tx = store.begin(org).await?;
        let Some(locked) = tx.try_lock_run(c.run).await? else {
            continue;
        };
        let load = tx.runner_load(runner.id).await?;
        // `runner` was read when its Sync came in: a long poll outlasts a
        // drain or a deregistration, which this reads afresh.
        if load.alone || !load.online {
            return Ok(None);
        }
        if alone && load.jobs > 0 {
            return Ok(None);
        }
        if let Some(lease) = tx.assign_job(c.job, runner.id, ttl).await? {
            // The run is running from its first assignment.
            advance(&mut tx, c.run, &locked).await?;
            tx.commit().await?;
            return Ok(Some(Dispatched {
                job: c.job,
                run: c.run,
                lease,
                alone,
            }));
        }
    }
    Ok(None)
}

/// How a `CompleteJob` went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Completed {
    /// The job ended now.
    Done,
    /// It had already ended this way with this lease: a retry.
    Again,
    /// The lease is stale, or the job ended differently.
    Stale,
}

/// Ends a job leased to `runner` with lease `lease_seq` as `end` says,
/// records its files and output values, and advances its run, in one
/// transaction.
/// Idempotent for the same lease and result.
#[allow(clippy::too_many_arguments)]
pub async fn complete_job(
    store: &Store,
    org: OrgId,
    run: Uuid,
    job: Uuid,
    runner: Uuid,
    lease_seq: i64,
    end: &Ending,
    files: &[JobFile],
    outputs: &[(String, String)],
) -> Result<Completed, Error> {
    let mut tx = store.begin(org).await?;
    let locked = tx.lock_run(run).await?.ok_or(Error::NotFound)?;
    // `retry:` runs a job that didn't succeed again, before `allow_failure:`
    // lets it go (pipeline-format.md, section 13). A job being cancelled
    // isn't, unless the server stopped it for running out of time (the
    // lease watcher) or past its log limit: then it ended so.
    let facts = tx.retry_facts(job).await?;
    let timed_out;
    let (end, after) = match &facts {
        Some(_) if locked.cancelled => (end, AfterFailure::FAIL),
        Some(f) if f.status != JobStatus::Canceling => {
            (end, after_failure(&locked.pipeline_ir, f, end, true))
        }
        Some(f)
            if matches!(
                f.cancel_code,
                Some(ReasonCode::Timeout | ReasonCode::LogLimit)
            ) =>
        {
            timed_out = server_stop(f, end);
            (
                &timed_out,
                after_failure(&locked.pipeline_ir, f, &timed_out, true),
            )
        }
        _ => (end, AfterFailure::FAIL),
    };
    if let AfterFailure::Retry(rule) = after {
        if tx
            .retry_leased_job(job, runner, lease_seq, end, rule)
            .await?
        {
            tx.notify_queued().await?;
            advance(&mut tx, run, &locked).await?;
            tx.commit().await?;
            return Ok(Completed::Done);
        }
    } else if let AfterFailure::End { allowed } = after
        && tx
            .finish_leased_job(job, runner, lease_seq, end, allowed)
            .await?
    {
        tx.put_files(job, files).await?;
        tx.put_output_values(job, outputs).await?;
        advance(&mut tx, run, &locked).await?;
        tx.commit().await?;
        return Ok(Completed::Done);
    }
    drop(tx);
    let now = store.job_lease(org, job).await?.ok_or(Error::NotFound)?;
    // A runner's `cancelled` ends a job the server stopped as the server
    // said: `timed_out`, or a failure past the log limit (server_stop).
    let same = |r: Option<JobResult>| {
        r == Some(end.result)
            || (end.result == JobResult::Cancelled
                && matches!(r, Some(JobResult::TimedOut | JobResult::Failure)))
    };
    let again = if now.status == JobStatus::Ended
        && now.lease_seq == lease_seq
        && now.runner == Some(runner)
    {
        same(now.result)
    } else {
        // Retried (and maybe ended since, in a later attempt): the attempt
        // with this lease ended so.
        same(store.attempt_result(org, job, lease_seq).await?)
    };
    Ok(if again {
        Completed::Again
    } else {
        Completed::Stale
    })
}

/// What happens to a job whose attempt ended as `end` says: the `retry:`
/// rule that runs it again, if one matches with attempts left and the job
/// `may_retry`, else whether its `allow_failure:` allows the failure. Every
/// way a job ends asks this: its runner completing it, losing its runner,
/// the lease watcher's timeout and no runner taking it.
fn after_failure(
    pipeline_ir: &[u8],
    facts: &RetryFacts,
    end: &Ending,
    may_retry: bool,
) -> AfterFailure {
    use kiln_pipeline::failure::{self, Cause};
    // A bad output or export would be written the same again, a config
    // error would come back, as in the engine (`JobReport::cause`).
    if end.code.is_some_and(|c| !c.retried()) {
        return AfterFailure::FAIL;
    }
    let cause = match end.result {
        JobResult::Failure => Cause::Failure(facts.exit_code),
        JobResult::TimedOut => Cause::TimedOut,
        JobResult::Error => Cause::Error,
        _ => return AfterFailure::FAIL,
    };
    let Ok(ir) = ir::Pipeline::decode_from_slice(pipeline_ir) else {
        return AfterFailure::FAIL;
    };
    let Some(def) = ir.jobs.iter().find(|j| j.name == facts.name) else {
        return AfterFailure::FAIL;
    };
    match failure::retry_rule(&def.retry, cause, &facts.used) {
        Some(rule) if may_retry => AfterFailure::Retry(rule),
        _ => AfterFailure::End {
            allowed: failure::allowed(def.allow_failure.as_option(), cause),
        },
    }
}

/// How a job the server stopped (the lease watcher's timeout, the log
/// limit) ended, once its runner reports it stopped (`cancelled`) as `end`
/// says: as the server's stop, with its reason. `finish_leased_job` stores
/// it so.
fn server_stop(facts: &RetryFacts, end: &Ending) -> Ending {
    match facts.cancel_code {
        Some(code) if end.result == JobResult::Cancelled => {
            Ending::new(code, facts.cancel_reason.clone())
        }
        _ => end.clone(),
    }
}

/// The [`RunTx::release_job`] and [`RunTx::expire_queued_job`] decision for
/// a job with `facts`: none while its run is cancelled.
fn decide<'a>(
    locked: &'a LockedRun,
    facts: Option<&'a RetryFacts>,
) -> impl FnOnce(&Ending, bool) -> AfterFailure + 'a {
    move |end, may_retry| match facts {
        Some(f) if !locked.cancelled => after_failure(&locked.pipeline_ir, f, end, may_retry),
        _ => AfterFailure::FAIL,
    }
}

/// Stops a running job its runner let run past its time limit (the lease
/// watcher's backstop): it becomes `canceling`, and ends `timed_out` once
/// its runner has stopped it or lost it, unless a `retry:` rule for
/// timeouts runs it again. Only while `attempt`, the one that overran, is
/// still running: the overdue scan locks nothing, so the job may have been
/// retried and started again since.
pub async fn time_out(
    store: &Store,
    org: OrgId,
    run: Uuid,
    job: Uuid,
    attempt: i32,
    why: &str,
) -> Result<(), Error> {
    stop(
        store,
        org,
        run,
        job,
        attempt,
        &Ending::new(ReasonCode::Timeout, why),
    )
    .await
}

/// Stops a running job, as [`time_out`] does, to end as `end` says: a job
/// whose log passed the server's limit (`log_limit`), say. Only while
/// `attempt` is still running.
pub async fn stop(
    store: &Store,
    org: OrgId,
    run: Uuid,
    job: Uuid,
    attempt: i32,
    end: &Ending,
) -> Result<(), Error> {
    let mut tx = store.begin(org).await?;
    let locked = tx.lock_run(run).await?.ok_or(Error::NotFound)?;
    let running = tx
        .jobs(run)
        .await?
        .iter()
        .any(|j| j.id == job && j.attempt == attempt && j.status == JobStatus::Running);
    if running {
        tx.set_canceling(job, end).await?;
        advance(&mut tx, run, &locked).await?;
    }
    tx.commit().await?;
    Ok(())
}

/// Takes a job from its runner if lease `lease_seq` is still current: it is
/// queued again or ends (runner-protocol.md, section 5;
/// [`RunTx::release_job`] has the rules). `why` says what happened.
pub async fn release_job(
    store: &Store,
    org: OrgId,
    run: Uuid,
    job: Uuid,
    lease_seq: i64,
    why: &str,
) -> Result<Released, Error> {
    let mut tx = store.begin(org).await?;
    let locked = tx.lock_run(run).await?.ok_or(Error::NotFound)?;
    let facts = tx.retry_facts(job).await?;
    let released = tx
        .release_job(job, lease_seq, why, decide(&locked, facts.as_ref()))
        .await?;
    if released == Released::Requeued {
        tx.notify_queued().await?;
    }
    if released != Released::Stale {
        advance(&mut tx, run, &locked).await?;
    }
    tx.commit().await?;
    Ok(released)
}

/// Ends a job that no runner took within `timeout` as an error
/// (`no_runner`), if it is still queued, and advances its run.
pub async fn expire_queued(
    store: &Store,
    org: OrgId,
    run: Uuid,
    job: Uuid,
    timeout: Duration,
) -> Result<bool, Error> {
    let mut tx = store.begin(org).await?;
    let locked = tx.lock_run(run).await?.ok_or(Error::NotFound)?;
    let facts = tx.retry_facts(job).await?;
    let decide = decide(&locked, facts.as_ref());
    let expired = tx
        .expire_queued_job(job, timeout, |end| {
            matches!(decide(end, false), AfterFailure::End { allowed: true })
        })
        .await?;
    if expired {
        advance(&mut tx, run, &locked).await?;
    }
    tx.commit().await?;
    Ok(expired)
}

/// What a job becomes.
#[derive(Debug, Clone, PartialEq, Eq)]
enum To {
    Queued,
    /// Held back by its matrix's `max_parallel`.
    Waiting,
    /// Ready, but waits for its concurrency group to admit it: it joins
    /// the group.
    Join,
    /// With a runner, which is told to stop it; it ends as the ending says.
    Canceling(Ending),
    Ended(Ending),
}

type Change = (Uuid, To);

/// Ended jobs' output values, by job ID and output name.
type Outputs = HashMap<Uuid, HashMap<String, ir::OutputValue>>;

/// Every change [`advance`] makes, each job's final one only: decide
/// pending jobs, then cancel the siblings of failed `fail_fast` instances,
/// then hold back what `max_parallel` doesn't allow yet. Each pass sees the
/// states the ones before it chose.
fn plan_changes(locked: &LockedRun, jobs: &[Job], outputs: &Outputs) -> Vec<Change> {
    if locked.cancelled {
        return cancel_unstarted(jobs, &locked.cancel);
    }
    // A run waiting for its concurrency group decides nothing yet.
    if locked.waiting() {
        return Vec::new();
    }
    let mut sim = jobs.to_vec();
    let mut all = decide_pending(&locked.pipeline_ir, &locked.event, &sim, outputs);
    apply(&mut sim, &all);
    let fail_fast = fail_fast_changes(&sim, locked.attempt);
    apply(&mut sim, &fail_fast);
    all.extend(fail_fast);
    let limits = limit_parallel(&sim, locked.group.as_deref());
    apply(&mut sim, &limits);
    all.extend(limits);
    all.extend(hold_for_groups(&sim, locked.group.as_deref()));
    // Keep each job's last change, and drop those that change nothing.
    let mut last: HashMap<Uuid, To> = HashMap::new();
    let mut order = Vec::new();
    for (id, to) in all {
        if last.insert(id, to).is_none() {
            order.push(id);
        }
    }
    order
        .into_iter()
        .filter_map(|id| {
            let to = last.remove(&id)?;
            let now = jobs.iter().find(|j| j.id == id)?.status;
            let joined = jobs.iter().any(|j| j.id == id && j.group_joined);
            let same = match (&to, now) {
                (To::Join, JobStatus::Waiting) => joined,
                (To::Queued, JobStatus::Queued)
                | (To::Waiting, JobStatus::Waiting)
                | (To::Canceling(_), JobStatus::Canceling) => true,
                _ => false,
            };
            (!same).then_some((id, to))
        })
        .collect()
}

/// Applies changes to jobs in memory, as the database now has them.
fn apply(jobs: &mut [Job], changes: &[Change]) {
    for (id, to) in changes {
        if let Some(j) = jobs.iter_mut().find(|j| j.id == *id) {
            match to {
                To::Queued => j.status = JobStatus::Queued,
                To::Waiting => j.status = JobStatus::Waiting,
                To::Join => {
                    j.status = JobStatus::Waiting;
                    j.group_joined = true;
                }
                To::Canceling(_) => j.status = JobStatus::Canceling,
                To::Ended(end) => {
                    j.status = JobStatus::Ended;
                    j.result = Some(end.result);
                    j.reason_code = end.code;
                    j.reason = end.reason.clone();
                }
            }
        }
    }
}

/// With `fail_fast`, an instance that failed in the run's current attempt
/// cancels its matrix's other instances: those not yet with a runner end
/// `cancelled`, those with one become `canceling`. Failures of earlier
/// attempts don't count, so rerunning one failed instance leaves the rest
/// alone.
fn fail_fast_changes(jobs: &[Job], attempt: i32) -> Vec<Change> {
    let mut changes = Vec::new();
    let mut groups: Vec<&str> = jobs
        .iter()
        .filter(|j| j.fail_fast && !j.matrix_of.is_empty())
        .map(|j| j.matrix_of.as_str())
        .collect();
    groups.sort();
    groups.dedup();
    for group in groups {
        let instances: Vec<&Job> = jobs.iter().filter(|j| j.matrix_of == group).collect();
        let Some(failed) = instances.iter().find(|j| {
            j.run_attempt == attempt
                && !j.allowed
                && j.status == JobStatus::Ended
                && matches!(
                    j.result,
                    Some(JobResult::Failure | JobResult::Error | JobResult::TimedOut)
                )
        }) else {
            continue;
        };
        let why = Ending::new(
            ReasonCode::Cancelled,
            format!("fail_fast: {} failed", failed.name),
        );
        for j in instances {
            match j.status {
                JobStatus::Pending | JobStatus::Waiting | JobStatus::Queued => {
                    changes.push((j.id, To::Ended(why.clone())));
                }
                JobStatus::Assigned | JobStatus::Running => {
                    changes.push((j.id, To::Canceling(why.clone())))
                }
                _ => {}
            }
        }
    }
    changes
}

/// With `max_parallel`, at most that many of a matrix's instances are
/// queued or with a runner (a `canceling` one still holds its slot). The
/// rest wait, and are queued in matrix order as slots free up. Every change
/// that frees a slot runs [`advance`] under the run's lock, so the limit
/// holds with several servers dispatching. An instance that still needs
/// its concurrency group's admission (a group of its own that hasn't
/// admitted it) takes no slot: it joins the group, and competes for a slot
/// once admitted, so an instance whose group is busy elsewhere doesn't hold
/// back one whose group is free.
fn limit_parallel(jobs: &[Job], run_group: Option<&str>) -> Vec<Change> {
    let mut changes = Vec::new();
    let mut groups: Vec<(&str, i32)> = jobs
        .iter()
        .filter(|j| j.max_parallel > 0 && !j.matrix_of.is_empty())
        .map(|j| (j.matrix_of.as_str(), j.max_parallel))
        .collect();
    groups.sort();
    groups.dedup();
    for (group, max) in groups {
        let mut instances: Vec<&Job> = jobs.iter().filter(|j| j.matrix_of == group).collect();
        instances.sort_by_key(|j| j.matrix_index);
        let busy = instances.iter().filter(|j| j.status.is_leased()).count();
        let mut free = usize::try_from(max).unwrap_or(0).saturating_sub(busy);
        // Queued instances keep their place in the queue first; then
        // waiting ones are promoted, in matrix order.
        for status in [JobStatus::Queued, JobStatus::Waiting] {
            for j in instances.iter().filter(|j| j.status == status) {
                if needs_admission(j, run_group) {
                    changes.push((j.id, To::Join));
                } else if free > 0 {
                    free -= 1;
                    changes.push((j.id, To::Queued));
                } else {
                    changes.push((j.id, To::Waiting));
                }
            }
        }
    }
    changes
}

/// Whether a job has a concurrency group of its own (not its run's) that
/// hasn't admitted it.
fn needs_admission(j: &Job, run_group: Option<&str>) -> bool {
    j.group.is_some() && j.group.as_deref() != run_group && !j.group_admitted
}

/// Holds back jobs that are ready but not admitted by their concurrency
/// group: they join it and wait. A job whose group is its run's own rides
/// on the run's admission. Admitted jobs that wait only for their group
/// are queued (`max_parallel` queues its own, in [`limit_parallel`]).
fn hold_for_groups(jobs: &[Job], run_group: Option<&str>) -> Vec<Change> {
    jobs.iter()
        .filter(|j| j.group.is_some() && j.group.as_deref() != run_group)
        .filter_map(|j| match j.status {
            JobStatus::Queued if !j.group_admitted => Some((j.id, To::Join)),
            JobStatus::Waiting if j.group_admitted && j.max_parallel == 0 => {
                Some((j.id, To::Queued))
            }
            _ => None,
        })
        .collect()
}

/// A cancelled run's jobs: those not yet with a runner end as `why` says
/// (`cancelled`, or `superseded`), those with one become `canceling` until
/// the runner stops them.
fn cancel_unstarted(jobs: &[Job], why: &Ending) -> Vec<Change> {
    jobs.iter()
        .filter_map(|j| match j.status {
            JobStatus::Pending | JobStatus::Waiting | JobStatus::Queued => {
                Some((j.id, To::Ended(why.clone())))
            }
            JobStatus::Assigned | JobStatus::Running => Some((j.id, To::Canceling(why.clone()))),
            _ => None,
        })
        .collect()
}

/// Decides pending jobs until nothing changes: a skipped job can make the
/// jobs that need it decidable too.
fn decide_pending(
    pipeline_ir: &[u8],
    event: &[u8],
    jobs: &[Job],
    outputs: &Outputs,
) -> Vec<Change> {
    let pending: Vec<&Job> = jobs
        .iter()
        .filter(|j| j.status == JobStatus::Pending)
        .collect();
    if pending.is_empty() {
        return Vec::new();
    }
    let end_all = |end: Ending| -> Vec<Change> {
        pending
            .iter()
            .map(|j| (j.id, To::Ended(end.clone())))
            .collect()
    };
    let (ir, event) = match (
        ir::Pipeline::decode_from_slice(pipeline_ir),
        ir::Event::decode_from_slice(event),
    ) {
        (Ok(ir), Ok(ev)) => (ir, ev),
        (Err(e), _) | (_, Err(e)) => {
            return end_all(Ending::new(
                ReasonCode::Setup,
                format!("the run's snapshot is unreadable: {e}"),
            ));
        }
    };
    let pipeline = Pipeline::from_ir(ir);
    let vars = match pipeline.eval_vars(&event) {
        Ok(v) => v,
        Err(e) => return end_all(Ending::new(ReasonCode::Expression, format!("vars: {e}"))),
    };
    // Each job's CEL result once it has ended; pending jobs are absent
    // until decided.
    let mut results: HashMap<&str, Option<&'static str>> = jobs
        .iter()
        .filter(|j| j.status != JobStatus::Pending)
        .map(|j| (j.name.as_str(), job_result(j.status, j.result, j.allowed)))
        .collect();
    let outputs: HashMap<&str, &HashMap<String, ir::OutputValue>> = jobs
        .iter()
        .filter_map(|j| Some((j.name.as_str(), outputs.get(&j.id)?)))
        .collect();
    let mut changes = Vec::new();
    loop {
        let mut progressed = false;
        for job in &pending {
            if results.contains_key(job.name.as_str()) {
                continue;
            }
            let mut needs = HashMap::new();
            let ready = job.needs.iter().all(|n| {
                let r = results.get(n.as_str()).copied().flatten();
                if let Some(r) = r {
                    needs.insert(
                        n.clone(),
                        ir::JobResult {
                            result: r.to_string(),
                            outputs: outputs
                                .get(n.as_str())
                                .map(|o| o.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
                                .unwrap_or_default(),
                            ..Default::default()
                        },
                    );
                }
                r.is_some()
            });
            if !ready {
                continue;
            }
            let to = match pipeline.ir.jobs.iter().find(|d| d.name == job.name) {
                None => To::Ended(Ending::new(ReasonCode::Setup, "not in the run's pipeline")),
                Some(def) => match decide_job(&pipeline, def, &event, &vars, &needs) {
                    Decision::Run => To::Queued,
                    Decision::Skip(Skip::Condition, r) => {
                        To::Ended(Ending::new(ReasonCode::Condition, r))
                    }
                    Decision::Skip(Skip::Dependency, r) => {
                        To::Ended(Ending::new(ReasonCode::Dependency, r))
                    }
                    Decision::Fail(r) => To::Ended(Ending::new(ReasonCode::Expression, r)),
                    Decision::Conflict(r) => To::Ended(Ending::new(ReasonCode::OutputConflict, r)),
                },
            };
            let result = match &to {
                To::Ended(end) => Some(end.result.cel()),
                _ => None,
            };
            results.insert(job.name.as_str(), result);
            changes.push((job.id, to));
            progressed = true;
        }
        if !progressed {
            return changes;
        }
    }
}

/// A job's result as `jobs.<name>.result` in CEL (four values: `error` and
/// `timed_out` read as `failure`, an `allowed` failure as `success`); `None`
/// while the job hasn't ended.
pub fn job_result(
    status: JobStatus,
    result: Option<JobResult>,
    allowed: bool,
) -> Option<&'static str> {
    if status != JobStatus::Ended {
        return None;
    }
    result.map(|r| r.cel_allowed(allowed))
}

/// A run's status and result from its jobs (server-state.md, section 3),
/// and whether it has started in this run attempt (`already_started`: it
/// had, before this change):
/// - `queued` while no job of this run attempt has been assigned;
/// - `running` once any job has been assigned;
/// - `canceling` once cancelled, until its jobs have ended;
/// - `ended` when every job has, with the result `success` if all succeeded,
///   were skipped or failed allowed; `cancelled` if the run was cancelled,
///   or if the others were cancelled (a job its concurrency group
///   superseded or skipped: nothing failed, as on GitHub); otherwise
///   `failure`.
pub fn derive_status(
    jobs: &[Job],
    cancelled: bool,
    already_started: bool,
) -> (RunStatus, Option<RunResult>, bool) {
    let started = already_started || jobs.iter().any(|j| j.status.is_leased());
    if !jobs.iter().all(|j| j.status == JobStatus::Ended) {
        let status = if cancelled {
            RunStatus::Canceling
        } else if started {
            RunStatus::Running
        } else {
            RunStatus::Queued
        };
        return (status, None, started);
    }
    let ok =
        |j: &Job| j.allowed || matches!(j.result, Some(JobResult::Success | JobResult::Skipped));
    let result = if jobs.iter().all(ok) {
        RunResult::Success
    } else if cancelled
        || jobs
            .iter()
            .all(|j| ok(j) || j.result == Some(JobResult::Cancelled))
    {
        RunResult::Cancelled
    } else {
        RunResult::Failure
    };
    (RunStatus::Ended, Some(result), started)
}

#[cfg(test)]
mod tests;
