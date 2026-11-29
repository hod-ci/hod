//! The lease watcher (runner-protocol.md, section 5).

use kiln_api::Chain;
use std::sync::Arc;
use std::time::Duration;

use kiln_store::runners::Released;

use super::release;
use crate::{App, advance};

/// The lease watcher (runner-protocol.md, section 5): every `lease_check`,
/// one server takes the jobs whose leases expired from their runners, marks
/// runners not seen for `runner_gone` as gone, and ends jobs queued for
/// longer than `queue_timeout`. Runs for as long as the server runs.
pub async fn watch_leases(app: Arc<App>) {
    let mut tick = tokio::time::interval(app.runner.lease_check);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        // A test moving the clock on makes leases expire at once: look
        // again then, too.
        tokio::select! {
            _ = tick.tick() => {}
            () = app.clock.advanced() => {}
        }
        if let Err(e) = sweep(&app).await {
            tracing::warn!(error = %Chain(&*e), "lease watcher");
        }
    }
}

/// One round of the lease watcher. A job that fails is logged and skipped,
/// so it doesn't hold up the others; the next round tries it again.
pub(super) async fn sweep(app: &App) -> Result<(), crate::Error> {
    let Some(lock) = app
        .store
        .try_advisory_lock(kiln_store::runners::LEASE_WATCHER_LOCK)
        .await?
    else {
        return Ok(());
    };
    let why = "its runner stopped renewing the lease";
    match app.store.expired_leases(100).await {
        Ok(expired) => {
            for e in expired {
                match release(app, e.org, e.run, e.job, e.lease_seq, e.attempt, why).await {
                    Ok(Released::Stale) => {}
                    Ok(released) => tracing::info!(job = %e.job, ?released, "lease expired"),
                    Err(err) => {
                        tracing::warn!(job = %e.job, error = %Chain(&err), "releasing a job")
                    }
                }
            }
        }
        Err(e) => tracing::warn!(error = %Chain(&e), "looking for expired leases"),
    }
    if let Err(e) = app.store.delete_expired_runner_tokens().await {
        tracing::warn!(error = %Chain(&e), "deleting expired runner tokens");
    }
    if let Err(e) = app.store.delete_dead_job_tokens().await {
        tracing::warn!(error = %Chain(&e), "deleting the tokens of ended jobs");
    }
    if let Err(e) = app.store.delete_expired_sessions(app.sessions).await {
        tracing::warn!(error = %Chain(&e), "deleting ended web UI sessions");
    }
    if let Err(e) = app.store.delete_old_kiln_pushes().await {
        tracing::warn!(error = %Chain(&e), "forgetting old pushes by Kiln");
    }
    match app.store.retire_ephemeral_runners().await {
        Ok(0) => {}
        Ok(n) => tracing::info!(runners = n, "ephemeral runners whose job ended are gone"),
        Err(e) => tracing::warn!(error = %Chain(&e), "retiring ephemeral runners"),
    }
    match app.store.mark_gone_runners(app.runner.runner_gone).await {
        Ok(0) => {}
        Ok(gone) => tracing::info!(runners = gone, "runners not seen for a while marked gone"),
        Err(e) => tracing::warn!(error = %Chain(&e), "marking runners gone"),
    }
    let timeout = app.runner.queue_timeout;
    match app.store.expired_queued(timeout, 100).await {
        Ok(stuck) => {
            for s in stuck {
                match advance::expire_queued(&app.store, s.org, s.run, s.job, timeout).await {
                    Ok(true) => tracing::info!(job = %s.job, "no runner took the job; it ended"),
                    Ok(false) => {}
                    Err(e) => {
                        tracing::warn!(job = %s.job, error = %Chain(&e), "ending a queued job")
                    }
                }
            }
        }
        Err(e) => tracing::warn!(error = %Chain(&e), "looking for jobs queued too long"),
    }
    // Runners stop jobs at their time limit; this stops the ones a runner
    // didn't, once the grace and two lease renewals have passed too.
    let r = &app.runner;
    let slack = r.cancel_grace + 2 * r.lease_ttl;
    match app
        .store
        .overdue_jobs(r.job_timeout, r.max_job_timeout, slack, 100)
        .await
    {
        Ok(overdue) => {
            for o in overdue {
                let limit = Duration::from_millis(u64::try_from(o.timeout_ms).unwrap_or(0));
                let why = format!(
                    "the job ran out of time ({})",
                    kiln_pipeline::failure::duration_text(
                        u64::try_from(limit.as_millis()).unwrap_or(u64::MAX)
                    )
                );
                match advance::time_out(&app.store, o.org, o.run, o.job, o.attempt, &why).await {
                    Ok(()) => {
                        tracing::info!(job = %o.job, "the job ran past its time limit; stopping it")
                    }
                    Err(e) => {
                        tracing::warn!(job = %o.job, error = %Chain(&e), "stopping a job past its time limit")
                    }
                }
            }
        }
        Err(e) => tracing::warn!(error = %Chain(&e), "looking for jobs past their time limit"),
    }
    lock.release().await?;
    Ok(())
}
