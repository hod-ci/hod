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
use kiln_store::runners::{Lease, Output, Released};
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
    plan_run_for(store, org, run, None)
        .await?
        .ok_or(Error::NotFound)
}

/// [`plan_run`] for a webhook delivery, which is marked done in the same
/// transaction. `None` (and no run) if the delivery isn't pending any more:
/// one delivery never starts two runs.
pub async fn plan_run_for(
    store: &Store,
    org: OrgId,
    run: NewRun,
    delivery: Option<Uuid>,
) -> Result<Option<Uuid>, Error> {
    let mut tx = store.begin(org).await?;
    let (id, _) = tx.create_run(run).await?;
    if let Some(d) = delivery
        && !tx.delivery_done(d, id).await?
    {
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
    tx.mark_cancelled(run).await?;
    locked.cancelled = true;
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
/// keep their results and outputs, so the jobs that need them get them as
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
        && !jobs.iter().any(|j| &j.name == name)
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
    // The new attempt isn't cancelled and hasn't started.
    locked.cancelled = false;
    locked.started = false;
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
            Rerun::Job(name) => &j.name == name,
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
    let changes = if locked.cancelled {
        cancel_unstarted(&jobs)
    } else {
        decide_pending(&locked.pipeline_ir, &locked.event, &jobs)
    };
    for (id, to) in &changes {
        match to {
            To::Queued => tx.queue_job(*id).await?,
            To::Canceling => tx.set_canceling(*id).await?,
            To::Ended(end) => tx.end_job(*id, end).await?,
        }
        if let Some(j) = jobs.iter_mut().find(|j| j.id == *id) {
            match to {
                To::Queued => j.status = JobStatus::Queued,
                To::Canceling => j.status = JobStatus::Canceling,
                To::Ended(end) => {
                    j.status = JobStatus::Ended;
                    j.result = Some(end.result);
                    j.reason_code = end.code;
                    j.reason = end.reason.clone();
                }
            }
        }
    }
    if changes.iter().any(|(_, to)| matches!(to, To::Queued)) {
        tx.notify_queued().await?;
    }
    let (status, result, started) = derive_status(&jobs, locked.cancelled, locked.started);
    if !changes.is_empty() || status != locked.status || result != locked.result {
        tx.set_run_status(run, status, result, started).await?;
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
/// records its outputs, and advances its run, in one transaction.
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
    outputs: &[Output],
) -> Result<Completed, Error> {
    let mut tx = store.begin(org).await?;
    let locked = tx.lock_run(run).await?.ok_or(Error::NotFound)?;
    if tx.finish_leased_job(job, runner, lease_seq, end).await? {
        tx.put_outputs(job, outputs).await?;
        advance(&mut tx, run, &locked).await?;
        tx.commit().await?;
        return Ok(Completed::Done);
    }
    drop(tx);
    let now = store.job_lease(org, job).await?.ok_or(Error::NotFound)?;
    if now.status == JobStatus::Ended
        && now.result == Some(end.result)
        && now.lease_seq == lease_seq
        && now.runner == Some(runner)
    {
        Ok(Completed::Again)
    } else {
        Ok(Completed::Stale)
    }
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
    Canceling,
    Ended(Ending),
}

type Change = (Uuid, To);

/// A cancelled run's jobs: those not yet with a runner end `cancelled`,
/// those with one become `canceling` until the runner stops them.
fn cancel_unstarted(jobs: &[Job]) -> Vec<Change> {
    jobs.iter()
        .filter_map(|j| match j.status {
            JobStatus::Pending | JobStatus::Waiting | JobStatus::Queued => Some((
                j.id,
                To::Ended(Ending::new(ReasonCode::Cancelled, "the run was cancelled")),
            )),
            JobStatus::Assigned | JobStatus::Running => Some((j.id, To::Canceling)),
            _ => None,
        })
        .collect()
}

/// Decides pending jobs until nothing changes: a skipped job can make the
/// jobs that need it decidable too.
fn decide_pending(pipeline_ir: &[u8], event: &[u8], jobs: &[Job]) -> Vec<Change> {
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
        .map(|j| (j.name.as_str(), job_result(j.status, j.result)))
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
        .all(|j| matches!(j.result, Some(JobResult::Success | JobResult::Skipped)))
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
        let changes = cancel_unstarted(&jobs);
        let to = |name: &str| {
            let id = jobs.iter().find(|j| j.name == name).unwrap().id;
            changes
                .iter()
                .find(|(j, _)| *j == id)
                .map(|(_, t)| t.clone())
        };
        let cancelled = To::Ended(Ending::new(ReasonCode::Cancelled, "the run was cancelled"));
        assert_eq!(to("p"), Some(cancelled.clone()));
        assert_eq!(to("q"), Some(cancelled));
        assert_eq!(to("a"), Some(To::Canceling));
        assert_eq!(to("r"), Some(To::Canceling));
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
