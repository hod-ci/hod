//! Moves runs forward (docs/design/server-state.md, section 4). There is no
//! background loop: [`advance`] runs inside every transaction that changes a
//! job (planning a run, cancelling it, dispatching a job, a job's completion
//! or loss), so no change is ever missed. The run's row lock serializes
//! them, and every transaction here locks the run before its jobs.

use std::collections::HashMap;
use std::time::Duration;

use buffa::Message;
use kiln_pipeline::{Decision, Pipeline, decide_job, ir};
use kiln_store::runners::{Lease, Output, Released};
use kiln_store::runs::is_terminal;
use kiln_store::{Job, NewRun, OrgId, RunTx, Store};
use uuid::Uuid;

/// A scheduler error.
#[derive(Debug)]
pub enum Error {
    /// No such run or job in the org.
    NotFound,
    /// The database failed.
    Store(kiln_store::Error),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::NotFound => f.write_str("not found"),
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
/// transaction. Returns the run's ID.
pub async fn plan_run(store: &Store, org: OrgId, run: NewRun) -> Result<Uuid, Error> {
    let mut tx = store.begin(org).await?;
    let (id, _) = tx.create_run(run).await?;
    advance(&mut tx, id).await?;
    tx.commit().await?;
    Ok(id)
}

/// Ends a job with a final `status` and `reason`, then advances its run.
/// Phase 4's `CompleteJob` adds lease fencing in front of this.
pub async fn finish_job(
    store: &Store,
    org: OrgId,
    job: Uuid,
    status: &str,
    reason: &str,
) -> Result<(), Error> {
    debug_assert!(is_terminal(status), "{status} is not final");
    let run = store.run_of_job(org, job).await?.ok_or(Error::NotFound)?;
    let mut tx = store.begin(org).await?;
    tx.lock_run(run).await?.ok_or(Error::NotFound)?;
    tx.set_job_status(job, status, reason).await?;
    advance(&mut tx, run).await?;
    tx.commit().await?;
    Ok(())
}

/// Cancels a run: jobs that haven't started are cancelled at once. Assigned
/// and running jobs are left to their runners, which `Sync` and
/// `PushJobEvents` tell to stop. Idempotent.
pub async fn cancel_run(store: &Store, org: OrgId, run: Uuid) -> Result<(), Error> {
    let mut tx = store.begin(org).await?;
    tx.lock_run(run).await?.ok_or(Error::NotFound)?;
    tx.mark_cancelled(run).await?;
    advance(&mut tx, run).await?;
    tx.commit().await?;
    Ok(())
}

/// Decides every pending job whose needs have ended, then recomputes the
/// run's status.
pub async fn advance(tx: &mut RunTx, run: Uuid) -> Result<(), Error> {
    let locked = tx.lock_run(run).await?.ok_or(Error::NotFound)?;
    let mut jobs = tx.jobs(run).await?;
    let changes = if locked.cancelled {
        cancel_unstarted(&jobs)
    } else {
        decide_pending(&locked.pipeline_ir, &locked.event, &jobs)
    };
    for (id, status, reason) in &changes {
        tx.set_job_status(*id, status, reason).await?;
        if let Some(j) = jobs.iter_mut().find(|j| j.id == *id) {
            j.status = status.to_string();
        }
    }
    if changes.iter().any(|(_, status, _)| *status == "queued") {
        tx.notify_queued().await?;
    }
    let (status, started, finished) = derive_status(&jobs, locked.cancelled);
    if !changes.is_empty() || status != locked.status {
        tx.set_run_status(run, status, started, finished).await?;
    }
    Ok(())
}

/// Leases the oldest queued job that `runner` can run (its `runs-on` labels
/// and capabilities are covered) for `ttl`. Skips jobs whose run another
/// transaction is changing, rather than waiting for it.
pub async fn dispatch(
    store: &Store,
    org: OrgId,
    runner: &kiln_store::Runner,
    ttl: Duration,
) -> Result<Option<(Uuid, Lease)>, Error> {
    let candidates = store
        .queued_candidates(org, &runner.labels, &runner.capabilities, 20)
        .await?;
    for c in candidates {
        let mut tx = store.begin(org).await?;
        if !tx.try_lock_run(c.run).await? {
            continue;
        }
        if let Some(lease) = tx.assign_job(c.job, runner.id, ttl).await? {
            // The run is running from its first assignment.
            advance(&mut tx, c.run).await?;
            tx.commit().await?;
            return Ok(Some((c.job, lease)));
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

/// Ends a job leased to `runner` with lease `lease_seq` as `status`,
/// records its outputs, and advances its run, in one transaction.
/// Idempotent for the same lease and status.
#[allow(clippy::too_many_arguments)]
pub async fn complete_job(
    store: &Store,
    org: OrgId,
    run: Uuid,
    job: Uuid,
    runner: Uuid,
    lease_seq: i64,
    status: &str,
    reason: &str,
    outputs: &[Output],
) -> Result<Completed, Error> {
    debug_assert!(is_terminal(status), "{status} is not final");
    let mut tx = store.begin(org).await?;
    tx.lock_run(run).await?.ok_or(Error::NotFound)?;
    if tx
        .finish_leased_job(job, runner, lease_seq, status, reason)
        .await?
    {
        tx.put_outputs(job, outputs).await?;
        advance(&mut tx, run).await?;
        tx.commit().await?;
        return Ok(Completed::Done);
    }
    drop(tx);
    let now = store.job_lease(org, job).await?.ok_or(Error::NotFound)?;
    if now.status == status && now.lease_seq == lease_seq && now.runner == Some(runner) {
        Ok(Completed::Again)
    } else {
        Ok(Completed::Stale)
    }
}

/// Takes a job from its runner if lease `lease_seq` is still current: it is
/// queued again or ends as `lost` (runner-protocol.md, section 5). `why` is
/// the reason a lost job shows.
pub async fn release_job(
    store: &Store,
    org: OrgId,
    run: Uuid,
    job: Uuid,
    lease_seq: i64,
    why: &str,
) -> Result<Released, Error> {
    let mut tx = store.begin(org).await?;
    tx.lock_run(run).await?.ok_or(Error::NotFound)?;
    let released = tx.release_job(job, lease_seq, why).await?;
    if released == Released::Requeued {
        tx.notify_queued().await?;
    }
    if released != Released::Stale {
        advance(&mut tx, run).await?;
    }
    tx.commit().await?;
    Ok(released)
}

/// A job status change: job, new status, reason.
type Change = (Uuid, &'static str, String);

fn cancel_unstarted(jobs: &[Job]) -> Vec<Change> {
    jobs.iter()
        .filter(|j| matches!(j.status.as_str(), "pending" | "queued"))
        .map(|j| (j.id, "cancelled", "the run was cancelled".to_string()))
        .collect()
}

/// Decides pending jobs until nothing changes: a skipped job can make the
/// jobs that need it decidable too.
fn decide_pending(pipeline_ir: &[u8], event: &[u8], jobs: &[Job]) -> Vec<Change> {
    let pending: Vec<&Job> = jobs.iter().filter(|j| j.status == "pending").collect();
    if pending.is_empty() {
        return Vec::new();
    }
    let fail_all = |reason: String| -> Vec<Change> {
        pending
            .iter()
            .map(|j| (j.id, "failed", reason.clone()))
            .collect()
    };
    let (ir, event) = match (
        ir::Pipeline::decode_from_slice(pipeline_ir),
        ir::Event::decode_from_slice(event),
    ) {
        (Ok(ir), Ok(ev)) => (ir, ev),
        (Err(e), _) | (_, Err(e)) => {
            return fail_all(format!("the run's snapshot is unreadable: {e}"));
        }
    };
    let pipeline = Pipeline::from_ir(ir);
    let vars = match pipeline.eval_vars(&event) {
        Ok(v) => v,
        Err(e) => return fail_all(format!("vars: {e}")),
    };
    let mut status: HashMap<&str, &'static str> = HashMap::new();
    for j in jobs {
        if let Some(s) = static_status(&j.status) {
            status.insert(j.name.as_str(), s);
        }
    }
    let mut changes = Vec::new();
    loop {
        let mut progressed = false;
        for job in &pending {
            if status[job.name.as_str()] != "pending" {
                continue;
            }
            let mut results = HashMap::new();
            let mut ready = true;
            for n in &job.needs {
                match status.get(n.as_str()).copied().and_then(job_result) {
                    Some(r) => {
                        results.insert(
                            n.clone(),
                            ir::JobResult {
                                result: r.to_string(),
                                ..Default::default()
                            },
                        );
                    }
                    None => ready = false,
                }
            }
            if !ready {
                continue;
            }
            let (new, reason) = match pipeline.ir.jobs.iter().find(|d| d.name == job.name) {
                None => ("failed", "not in the run's pipeline".to_string()),
                Some(def) => match decide_job(&pipeline, def, &event, &vars, &results) {
                    Decision::Run => ("queued", String::new()),
                    Decision::Skip(_, r) => ("skipped", r),
                    Decision::Fail(r) => ("failed", r),
                },
            };
            status.insert(job.name.as_str(), new);
            changes.push((job.id, new, reason));
            progressed = true;
        }
        if !progressed {
            return changes;
        }
    }
}

fn static_status(s: &str) -> Option<&'static str> {
    [
        "pending",
        "queued",
        "assigned",
        "running",
        "succeeded",
        "failed",
        "cancelled",
        "skipped",
        "lost",
    ]
    .into_iter()
    .find(|k| *k == s)
}

/// A final job status as `jobs.<name>.result` in CEL; `None` while the job
/// hasn't ended.
pub fn job_result(status: &str) -> Option<&'static str> {
    match status {
        "succeeded" => Some("success"),
        "failed" | "lost" => Some("failure"),
        "cancelled" => Some("cancelled"),
        "skipped" => Some("skipped"),
        _ => None,
    }
}

/// A run's status from its jobs (server-state.md, section 3), and whether it
/// has started and finished:
/// - `queued` while no job has started;
/// - `running` once any job has been assigned;
/// - when every job has ended: `succeeded` if all succeeded or were skipped,
///   `cancelled` if the run was cancelled, otherwise `failed`.
pub fn derive_status(jobs: &[Job], cancelled: bool) -> (&'static str, bool, bool) {
    let started = jobs.iter().any(|j| {
        j.attempt > 0 || matches!(j.status.as_str(), "assigned" | "running" | "succeeded")
    });
    if !jobs.iter().all(|j| is_terminal(&j.status)) {
        return (if started { "running" } else { "queued" }, started, false);
    }
    let status = if jobs
        .iter()
        .all(|j| matches!(j.status.as_str(), "succeeded" | "skipped"))
    {
        "succeeded"
    } else if cancelled {
        "cancelled"
    } else {
        "failed"
    };
    (status, started, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(name: &str, status: &str, attempt: i32) -> Job {
        Job {
            id: Uuid::now_v7(),
            name: name.into(),
            needs: vec![],
            status: status.into(),
            reason: String::new(),
            attempt,
            queued_at: None,
            started_at: None,
            finished_at: None,
        }
    }

    #[test]
    fn run_status_follows_jobs() {
        let s = |jobs: &[Job], c| derive_status(jobs, c);
        assert_eq!(
            s(&[job("a", "pending", 0), job("b", "queued", 0)], false),
            ("queued", false, false)
        );
        assert_eq!(
            s(&[job("a", "assigned", 1), job("b", "pending", 0)], false),
            ("running", true, false)
        );
        assert_eq!(
            s(&[job("a", "succeeded", 1), job("b", "skipped", 0)], false),
            ("succeeded", true, true)
        );
        assert_eq!(
            s(&[job("a", "succeeded", 1), job("b", "failed", 1)], false),
            ("failed", true, true)
        );
        assert_eq!(s(&[job("a", "lost", 3)], false), ("failed", true, true));
        assert_eq!(
            s(&[job("a", "cancelled", 0)], true),
            ("cancelled", false, true)
        );
        assert_eq!(
            s(&[job("a", "failed", 1), job("b", "cancelled", 0)], true),
            ("cancelled", true, true)
        );
        // A run that was cancelled but whose jobs all succeeded succeeded.
        assert_eq!(
            s(&[job("a", "succeeded", 1)], true),
            ("succeeded", true, true)
        );
        // A job that failed without running (its if: errored) doesn't start the run.
        assert_eq!(s(&[job("a", "failed", 0)], false), ("failed", false, true));
    }

    #[test]
    fn job_results_for_cel() {
        assert_eq!(job_result("succeeded"), Some("success"));
        assert_eq!(job_result("lost"), Some("failure"));
        assert_eq!(job_result("running"), None);
    }
}
