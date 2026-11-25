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
use kiln_store::runners::{JobFile, Lease, Released, RetryFacts};
use kiln_store::{Ending, Job, LockedRun, NewRun, OrgId, RunTx, Store};
use uuid::Uuid;

/// A scheduler error.
#[derive(Debug)]
pub enum Error {
    /// No such run or job in the org.
    NotFound,
    /// The run is in a state that doesn't allow this, for this reason.
    Conflict(String),
    /// The request asks for nothing to be done, for this reason.
    Nothing(String),
    /// The database failed.
    Store(kiln_store::Error),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::NotFound => f.write_str("not found"),
            Error::Conflict(why) | Error::Nothing(why) => f.write_str(why),
            Error::Store(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for Error {}

impl From<kiln_store::Error> for Error {
    fn from(e: kiln_store::Error) -> Self {
        Error::Store(e)
    }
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
    // admission looks again (crate::groups).
    if changed && (locked.group.is_some() || jobs.iter().any(|j| j.group.is_some())) {
        tx.notify_groups().await?;
    }
    crate::forges::update_statuses(tx, run, locked, &jobs).await?;
    Ok(())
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
}

/// Leases the oldest queued job that `runner` can run (its `runs-on` labels
/// and capabilities are covered) for `ttl`. Skips jobs whose run another
/// transaction is changing, rather than waiting for it.
pub async fn dispatch(
    store: &Store,
    org: OrgId,
    runner: &kiln_store::Runner,
    ttl: Duration,
) -> Result<Option<Dispatched>, Error> {
    let candidates = store
        .queued_candidates(org, &runner.labels, &runner.capabilities, 20)
        .await?;
    for c in candidates {
        let mut tx = store.begin(org).await?;
        let Some(locked) = tx.try_lock_run(c.run).await? else {
            continue;
        };
        if let Some(lease) = tx.assign_job(c.job, runner.id, ttl).await? {
            // The run is running from its first assignment.
            advance(&mut tx, c.run, &locked).await?;
            tx.commit().await?;
            return Ok(Some(Dispatched {
                job: c.job,
                run: c.run,
                lease,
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
    // lets it go (pipeline-format.md, section 13).
    let (retry, allowed) = match tx.retry_facts(job).await? {
        Some(f) if !locked.cancelled && f.status != JobStatus::Canceling => {
            after_failure(&locked.pipeline_ir, &f, end)
        }
        _ => (None, false),
    };
    if let Some(rule) = retry {
        if tx
            .retry_leased_job(job, runner, lease_seq, end, rule)
            .await?
        {
            tx.notify_queued().await?;
            advance(&mut tx, run, &locked).await?;
            tx.commit().await?;
            return Ok(Completed::Done);
        }
    } else if tx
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
    // A runner's `cancelled` ends a job the lease watcher timed out as
    // `timed_out` (finish_leased_job).
    let same = |r: Option<JobResult>| {
        r == Some(end.result)
            || (end.result == JobResult::Cancelled && r == Some(JobResult::TimedOut))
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
/// rule that runs it again, if one matches with attempts left, else
/// whether its `allow_failure:` allows the failure.
fn after_failure(pipeline_ir: &[u8], facts: &RetryFacts, end: &Ending) -> (Option<usize>, bool) {
    use kiln_pipeline::failure::{self, Cause};
    // A bad output would be written the same again, as in the engine
    // (`JobReport::cause`).
    if end.code == Some(ReasonCode::BadOutput) {
        return (None, false);
    }
    let cause = match end.result {
        JobResult::Failure => Cause::Failure(facts.exit_code),
        JobResult::TimedOut => Cause::TimedOut,
        JobResult::Error => Cause::Error,
        _ => return (None, false),
    };
    let Ok(ir) = ir::Pipeline::decode_from_slice(pipeline_ir) else {
        return (None, false);
    };
    let Some(def) = ir.jobs.iter().find(|j| j.name == facts.name) else {
        return (None, false);
    };
    match failure::retry_rule(&def.retry, cause, &facts.used) {
        Some(rule) => (Some(rule), false),
        None => (None, failure::allowed(def.allow_failure.as_option(), cause)),
    }
}

/// Stops a running job its runner let run past its time limit (the lease
/// watcher's backstop): it becomes `canceling`, and ends `timed_out` once
/// its runner has stopped it or lost it.
pub async fn time_out(
    store: &Store,
    org: OrgId,
    run: Uuid,
    job: Uuid,
    why: &str,
) -> Result<(), Error> {
    let mut tx = store.begin(org).await?;
    let locked = tx.lock_run(run).await?.ok_or(Error::NotFound)?;
    let running = tx
        .jobs(run)
        .await?
        .iter()
        .any(|j| j.id == job && j.status == JobStatus::Running);
    if running {
        tx.set_canceling(job, &Ending::new(ReasonCode::Timeout, why))
            .await?;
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
    let released = tx.release_job(job, lease_seq, why).await?;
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
    let expired = tx.expire_queued_job(job, timeout).await?;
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
    let limits = limit_parallel(&sim);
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
/// holds with several servers dispatching.
fn limit_parallel(jobs: &[Job]) -> Vec<Change> {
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
                if free > 0 {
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
        .map(|j| {
            let r = job_result(j.status, j.result);
            (
                j.name.as_str(),
                r.map(|r| if j.allowed { "success" } else { r }),
            )
        })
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
/// `timed_out` read as `failure`); `None` while the job hasn't ended.
pub fn job_result(status: JobStatus, result: Option<JobResult>) -> Option<&'static str> {
    if status != JobStatus::Ended {
        return None;
    }
    result.map(JobResult::cel)
}

/// A run's status and result from its jobs (server-state.md, section 3),
/// and whether it has started in this run attempt (`already_started`: it
/// had, before this change):
/// - `queued` while no job of this run attempt has been assigned;
/// - `running` once any job has been assigned;
/// - `canceling` once cancelled, until its jobs have ended;
/// - `ended` when every job has, with the result `success` if all succeeded
///   or were skipped, `cancelled` if the run was cancelled, otherwise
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
    let result = if jobs
        .iter()
        .all(|j| j.allowed || matches!(j.result, Some(JobResult::Success | JobResult::Skipped)))
    {
        RunResult::Success
    } else if cancelled {
        RunResult::Cancelled
    } else {
        RunResult::Failure
    };
    (RunStatus::Ended, Some(result), started)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A job; `state` is a status, or `ended:<result>`.
    fn job(name: &str, state: &str, attempt: i32) -> Job {
        let (status, result) = match state.split_once(':') {
            Some((s, r)) => (s, Some(r.parse().unwrap())),
            None => (state, None),
        };
        Job {
            id: Uuid::now_v7(),
            name: name.into(),
            needs: vec![],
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
            status: status.parse().unwrap(),
            result,
            reason_code: None,
            reason: String::new(),
            attempt,
            run_attempt: 1,
            queued_at: None,
            started_at: None,
            finished_at: None,
        }
    }

    /// A run's status and result as text.
    fn strs(
        (status, result, started): (RunStatus, Option<RunResult>, bool),
    ) -> (&'static str, Option<&'static str>, bool) {
        (status.as_str(), result.map(RunResult::as_str), started)
    }

    fn needs(mut j: Job, n: &[&str]) -> Job {
        j.needs = n.iter().map(|s| s.to_string()).collect();
        j
    }

    /// Instance `index` of matrix `group`, in `state`.
    fn instance(group: &str, index: i32, state: &str) -> Job {
        let mut j = job(&format!("{group} ({index})"), state, 1);
        j.matrix_of = group.into();
        j.matrix_index = index;
        j
    }

    fn by_name<'a>(jobs: &'a [Job], changes: &[Change]) -> Vec<(&'a str, String)> {
        changes
            .iter()
            .map(|(id, to)| {
                let name = jobs.iter().find(|j| j.id == *id).unwrap().name.as_str();
                let to = match to {
                    To::Queued => "queued".to_string(),
                    To::Waiting => "waiting".into(),
                    To::Join => "joins".into(),
                    To::Canceling(e) => format!("canceling: {}", e.reason),
                    To::Ended(e) => format!("{}: {}", e.result, e.reason),
                };
                (name, to)
            })
            .collect()
    }

    #[test]
    fn fail_fast_cancels_the_rest_of_the_matrix() {
        let mut jobs = vec![
            instance("t", 1, "ended:failure"),
            instance("t", 2, "running"),
            instance("t", 3, "queued"),
            instance("t", 4, "pending"),
            instance("t", 5, "ended:success"),
            instance("u", 1, "queued"),
        ];
        for j in &mut jobs[..5] {
            j.fail_fast = true;
        }
        assert_eq!(
            by_name(&jobs, &fail_fast_changes(&jobs, 1)),
            [
                ("t (2)", "canceling: fail_fast: t (1) failed".into()),
                ("t (3)", "cancelled: fail_fast: t (1) failed".into()),
                ("t (4)", "cancelled: fail_fast: t (1) failed".into()),
            ]
        );
        // A failure of an earlier run attempt doesn't count.
        assert!(fail_fast_changes(&jobs, 2).is_empty());
        // Nor does cancelled.
        jobs[0].result = Some(JobResult::Cancelled);
        assert!(fail_fast_changes(&jobs, 1).is_empty());
    }

    #[test]
    fn max_parallel_holds_instances_back_in_order() {
        let mut jobs = vec![
            instance("t", 1, "running"),
            instance("t", 2, "waiting"),
            instance("t", 3, "queued"),
            instance("t", 4, "queued"),
            instance("t", 5, "canceling"),
        ];
        for j in &mut jobs {
            j.max_parallel = 3;
        }
        // Running and canceling hold two slots; the queued ones go first.
        assert_eq!(
            by_name(&jobs, &limit_parallel(&jobs)),
            [
                ("t (3)", "queued".into()),
                ("t (4)", "waiting".into()),
                ("t (2)", "waiting".into()),
            ]
        );
        jobs[0].status = JobStatus::Ended;
        jobs[4].status = JobStatus::Ended;
        assert_eq!(
            by_name(&jobs, &limit_parallel(&jobs)),
            [
                ("t (3)", "queued".into()),
                ("t (4)", "queued".into()),
                ("t (2)", "queued".into()),
            ]
        );
    }

    #[test]
    fn rerunning_a_matrix_by_its_key_reruns_every_instance() {
        let jobs = vec![
            instance("t", 1, "ended:success"),
            instance("t", 2, "ended:failure"),
            needs(job("u", "ended:skipped", 0), &["t (1)", "t (2)"]),
            job("v", "ended:success", 1),
        ];
        let names = |which| {
            let picked = rerun_set(&jobs, &which);
            let mut n: Vec<&str> = jobs
                .iter()
                .filter(|j| picked.contains(&j.id))
                .map(|j| j.name.as_str())
                .collect();
            n.sort();
            n
        };
        assert_eq!(names(Rerun::Job("t".into())), ["t (1)", "t (2)", "u"]);
        assert_eq!(names(Rerun::Failed), ["t (2)", "u"]);
    }

    #[test]
    fn run_status_follows_jobs() {
        // Here a job that has had an attempt stands for a run that had
        // started before this change.
        let s = |jobs: &[Job], c| strs(derive_status(jobs, c, jobs.iter().any(|j| j.attempt > 0)));
        assert_eq!(
            s(&[job("a", "pending", 0), job("b", "queued", 0)], false),
            ("queued", None, false)
        );
        assert_eq!(
            s(&[job("a", "assigned", 1), job("b", "pending", 0)], false),
            ("running", None, true)
        );
        assert_eq!(
            s(
                &[job("a", "ended:success", 1), job("b", "ended:skipped", 0)],
                false
            ),
            ("ended", Some("success"), true)
        );
        assert_eq!(
            s(
                &[job("a", "ended:success", 1), job("b", "ended:failure", 1)],
                false
            ),
            ("ended", Some("failure"), true)
        );
        assert_eq!(
            s(&[job("a", "ended:error", 3)], false),
            ("ended", Some("failure"), true)
        );
        assert_eq!(
            s(&[job("a", "ended:cancelled", 0)], true),
            ("ended", Some("cancelled"), false)
        );
        // Cancelled, with a job still winding down on its runner.
        assert_eq!(
            s(
                &[job("a", "canceling", 1), job("b", "ended:cancelled", 0)],
                true
            ),
            ("canceling", None, true)
        );
        assert_eq!(
            s(
                &[job("a", "ended:failure", 1), job("b", "ended:cancelled", 0)],
                true
            ),
            ("ended", Some("cancelled"), true)
        );
        // A run that was cancelled but whose jobs all succeeded succeeded.
        assert_eq!(
            s(&[job("a", "ended:success", 1)], true),
            ("ended", Some("success"), true)
        );
        // A job that failed without running (its if: errored) doesn't start the run.
        assert_eq!(
            s(&[job("a", "ended:failure", 0)], false),
            ("ended", Some("failure"), false)
        );
        // A rerun: jobs keep their attempts, but the new run attempt hasn't
        // started until one of its jobs is assigned.
        let rerun = [job("a", "ended:success", 1), job("b", "queued", 2)];
        assert_eq!(
            strs(derive_status(&rerun, false, false)),
            ("queued", None, false)
        );
        let rerun = [job("a", "ended:success", 1), job("b", "assigned", 3)];
        assert_eq!(
            strs(derive_status(&rerun, false, false)),
            ("running", None, true)
        );
    }

    #[test]
    fn job_results_for_cel() {
        let ended = |r| job_result(JobStatus::Ended, Some(r));
        assert_eq!(ended(JobResult::Success), Some("success"));
        assert_eq!(ended(JobResult::Error), Some("failure"));
        assert_eq!(ended(JobResult::TimedOut), Some("failure"));
        assert_eq!(job_result(JobStatus::Running, None), None);
    }

    #[test]
    fn cancelling_ends_unassigned_jobs_and_winds_down_the_rest() {
        let jobs = [
            job("p", "pending", 0),
            job("q", "queued", 0),
            job("a", "assigned", 1),
            job("r", "running", 1),
            job("e", "ended:success", 1),
        ];
        let why = Ending::new(ReasonCode::Cancelled, "the run was cancelled");
        let changes = cancel_unstarted(&jobs, &why);
        let to = |name: &str| {
            let id = jobs.iter().find(|j| j.name == name).unwrap().id;
            changes
                .iter()
                .find(|(j, _)| *j == id)
                .map(|(_, t)| t.clone())
        };
        assert_eq!(to("p"), Some(To::Ended(why.clone())));
        assert_eq!(to("q"), Some(To::Ended(why.clone())));
        assert_eq!(to("a"), Some(To::Canceling(why.clone())));
        assert_eq!(to("r"), Some(To::Canceling(why)));
        assert_eq!(to("e"), None);
    }

    #[test]
    fn rerun_picks_failures_and_their_dependents() {
        let jobs = [
            job("build", "ended:success", 1),
            needs(job("flaky", "ended:error", 2), &["build"]),
            needs(job("test", "ended:skipped", 0), &["flaky"]),
            needs(job("deploy", "ended:skipped", 0), &["test"]),
            needs(job("lint", "ended:success", 1), &["build"]),
            job("cancelled", "ended:cancelled", 1),
        ];
        let names = |set: HashSet<Uuid>| {
            let mut n: Vec<&str> = jobs
                .iter()
                .filter(|j| set.contains(&j.id))
                .map(|j| j.name.as_str())
                .collect();
            n.sort();
            n
        };
        assert_eq!(
            names(rerun_set(&jobs, &Rerun::Failed)),
            ["cancelled", "deploy", "flaky", "test"]
        );
        assert_eq!(names(rerun_set(&jobs, &Rerun::All)).len(), jobs.len());
        // One job, even one that succeeded, and what needs it.
        assert_eq!(
            names(rerun_set(&jobs, &Rerun::Job("build".into()))),
            ["build", "deploy", "flaky", "lint", "test"]
        );
        let ok = [job("a", "ended:success", 1), job("b", "ended:skipped", 0)];
        assert!(rerun_set(&ok, &Rerun::Failed).is_empty());
    }
}
