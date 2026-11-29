//! A run's matrices: how many instances of each run at once
//! (`max_parallel`), and the instances a failed one cancels (`fail_fast`).

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};

use kiln_executor::Executor;
use kiln_pipeline::{Pipeline, ir};

use crate::{JobReport, JobResult, JobWork, Reporter, RunCtx, RunEvent, container_name};

/// The state of a run's matrices: how many instances of each run
/// (`max_parallel`), and which were cancelled by a failed instance
/// (`fail_fast`), so pending instances end `cancelled` and running ones are
/// interrupted.
pub(crate) struct Matrices {
    /// By job key, for matrices with `fail_fast` or `max_parallel`.
    groups: HashMap<String, Group>,
}

struct Group {
    max_parallel: usize,
    /// Running instances.
    running: HashSet<String>,
    /// `None` without `fail_fast`.
    fail_fast: Option<Arc<FailFast>>,
}

/// A matrix's `fail_fast`, shared with its instances' threads: the first
/// step to fail stops the other instances at once, not only after its own
/// job has torn down.
pub(crate) struct FailFast {
    /// The matrix's job key.
    key: String,
    /// Set once an instance failed: its name, and the reason the others
    /// are cancelled.
    pub(crate) reason: OnceLock<(String, String)>,
    /// Running instances: their executor and container name.
    running: Mutex<HashMap<String, Running>>,
}

/// A running job's executor and container name, to interrupt it.
/// Whether it has posts, which a stop leaves to run.
pub(crate) type Running = (Arc<dyn Executor>, String, bool);

impl FailFast {
    /// `job` failed: cancel the matrix's other instances, interrupting the
    /// running ones. Only the first failure counts.
    pub(crate) fn fail(&self, job: &str, reporter: &dyn Reporter) {
        if self
            .reason
            .set((job.to_string(), format!("fail_fast: {job} failed")))
            .is_err()
        {
            return;
        }
        // Not under the lock: interrupting can be slow (`docker rm`), and the
        // scheduler thread takes the lock as jobs start and end.
        let running: Vec<(String, Running)> = self
            .running
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|(n, _)| *n != job)
            .map(|(n, r)| (n.clone(), r.clone()))
            .collect();
        for (name, (executor, container, posts)) in &running {
            reporter.report(RunEvent::Log {
                job: name.clone(),
                step: None,
                line: format!("{job} failed and {} has fail_fast: stopping", self.key),
                kiln: true,
            });
            if *posts {
                executor.stop_step(container);
            } else {
                executor.interrupt(container);
            }
        }
    }
}

impl Matrices {
    pub(crate) fn new(pipeline: &Pipeline) -> Matrices {
        let mut groups = HashMap::new();
        for m in pipeline.ir.jobs.iter().filter_map(|j| j.matrix.as_option()) {
            if (m.fail_fast || m.max_parallel > 0) && !groups.contains_key(&m.job) {
                groups.insert(
                    m.job.clone(),
                    Group {
                        max_parallel: m.max_parallel as usize,
                        running: HashSet::new(),
                        fail_fast: m.fail_fast.then(|| {
                            Arc::new(FailFast {
                                key: m.job.clone(),
                                reason: OnceLock::new(),
                                running: Mutex::new(HashMap::new()),
                            })
                        }),
                    },
                );
            }
        }
        Matrices { groups }
    }

    fn group(&mut self, job: &ir::Job) -> Option<&mut Group> {
        self.groups.get_mut(kiln_pipeline::job_key(job))
    }

    /// Whether `job`'s matrix already runs `max_parallel` instances.
    pub(crate) fn full(&mut self, job: &ir::Job) -> bool {
        self.group(job)
            .is_some_and(|g| g.max_parallel > 0 && g.running.len() >= g.max_parallel)
    }

    /// Why `job` won't run: a sibling failed with `fail_fast`.
    pub(crate) fn cancelled(&mut self, job: &ir::Job) -> Option<String> {
        let (_, why) = self.group(job)?.fail_fast.as_ref()?.reason.get()?;
        Some(why.clone())
    }

    pub(crate) fn fail_fast(&mut self, job: &ir::Job) -> Option<Arc<FailFast>> {
        self.group(job)?.fail_fast.clone()
    }

    pub(crate) fn started(&mut self, job: &ir::Job, work: &JobWork, ctx: &RunCtx) {
        if let Some(g) = self.group(job) {
            g.running.insert(job.name.clone());
            if let Some(f) = &g.fail_fast {
                f.running.lock().unwrap_or_else(|e| e.into_inner()).insert(
                    job.name.clone(),
                    (
                        work.executor.clone(),
                        container_name(ctx, &job.name, work.attempt),
                        work.has_posts,
                    ),
                );
            }
        }
    }

    /// The matrix group of instance `name`, if it has one.
    fn instance_group(&mut self, name: &str) -> Option<&mut Group> {
        self.groups
            .iter_mut()
            .find(|(k, _)| {
                name.strip_prefix(k.as_str())
                    .is_some_and(|r| r.starts_with(" ("))
            })
            .map(|(_, g)| g)
    }

    /// Notes that an instance stopped running and goes back to pending to
    /// be retried: it no longer holds a `max_parallel` slot.
    pub(crate) fn retrying(&mut self, name: &str) {
        let Some(g) = self.instance_group(name) else {
            return;
        };
        g.running.remove(name);
        if let Some(f) = &g.fail_fast {
            f.running
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(name);
        }
    }

    /// Notes that a job ended; a failed instance with `fail_fast` cancels
    /// its siblings and interrupts the running ones.
    pub(crate) fn finished(&mut self, report: &JobReport, ctx: &RunCtx) {
        let Some(g) = self.instance_group(&report.name) else {
            return;
        };
        g.running.remove(&report.name);
        let Some(f) = &g.fail_fast else { return };
        f.running
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&report.name);
        // A job that failed before a step did (its setup, an output
        // conflict) counts too.
        if !report.allowed
            && matches!(
                report.result,
                JobResult::Failure | JobResult::Error | JobResult::TimedOut
            )
        {
            f.fail(&report.name, ctx.reporter.as_ref());
        }
    }
}
