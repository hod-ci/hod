//! `kiln local run`'s scheduler: starts each job once its needs are done, as
//! `parallelism`, `max_parallel` and concurrency groups allow, and runs a
//! job again when a `retry:` rule says so.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::Ordering;
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::Duration;

use kiln_pipeline::{Pipeline, VarValues, ir};

use crate::job::{decide, prepare, run_work};
use crate::matrix::Matrices;
use crate::{JobReport, JobResult, ReasonCode, RunCtx, RunEvent};

/// A run in progress.
pub(crate) struct Schedule<'a> {
    pipeline: &'a Pipeline,
    event: &'a ir::Event,
    vars: &'a VarValues,
    ctx: Arc<RunCtx>,
    /// Jobs not started or decided yet, in IR order: by job key, a
    /// matrix's instances in order.
    pending: Vec<&'a ir::Job>,
    /// The jobs each job needs, matrix instances included.
    needs: HashMap<&'a str, Vec<String>>,
    /// Job-level concurrency groups, by job name; an error if the group's
    /// name couldn't be evaluated.
    groups: HashMap<&'a str, Result<String, String>>,
    /// Groups with a job running.
    busy: HashSet<String>,
    matrices: Matrices,
    /// Jobs `retry:` ran again: how many times, and the attempts each rule
    /// added.
    retries: HashMap<String, (u32, Vec<u32>)>,
    /// Jobs that ended, in the order they did.
    pub(crate) done: Vec<JobReport>,
    results: HashMap<String, ir::JobResult>,
    running: usize,
    tx: mpsc::Sender<JobReport>,
    rx: mpsc::Receiver<JobReport>,
}

impl<'a> Schedule<'a> {
    /// A run of the `selected` jobs.
    pub(crate) fn new(
        pipeline: &'a Pipeline,
        event: &'a ir::Event,
        vars: &'a VarValues,
        selected: &[String],
        ctx: Arc<RunCtx>,
    ) -> Schedule<'a> {
        let pending: Vec<&ir::Job> = pipeline
            .ir
            .jobs
            .iter()
            .filter(|j| selected.contains(&j.name))
            .collect();
        let needs = pending
            .iter()
            .map(|j| (j.name.as_str(), pipeline.concrete_needs(j)))
            .collect();
        // Job-level concurrency groups: their jobs run one at a time, in IR
        // order. The pipeline's own group and the policies only matter
        // between runs, which kiln local run doesn't see; the server queues one
        // run's members of a group the same way
        // (docs/design/pipeline-format.md, section 12).
        let mut groups = HashMap::new();
        for job in &pending {
            match pipeline.job_group(job, event, vars) {
                Ok(Some(g)) => {
                    groups.insert(job.name.as_str(), Ok(g.name));
                }
                Ok(None) => {}
                Err(e) => {
                    groups.insert(job.name.as_str(), Err(format!("concurrency: group: {e}")));
                }
            }
        }
        let (tx, rx) = mpsc::channel();
        Schedule {
            pipeline,
            event,
            vars,
            ctx,
            pending,
            needs,
            groups,
            busy: HashSet::new(),
            matrices: Matrices::new(pipeline),
            retries: HashMap::new(),
            done: Vec::new(),
            results: HashMap::new(),
            running: 0,
            tx,
            rx,
        }
    }

    /// Runs every job to its end.
    pub(crate) fn run(&mut self) {
        loop {
            let progressed = self.start_ready();
            if self.pending.is_empty() && self.running == 0 {
                return;
            }
            if progressed {
                continue;
            }
            if self.running == 0 {
                self.give_up();
                return;
            }
            let report = self.rx.recv().expect("job threads report before exiting");
            self.running -= 1;
            if !self.retried(&report) {
                self.finish(report);
            }
        }
    }

    /// Decides or starts every pending job whose needs are done, as far as
    /// the limits allow. Returns whether any was.
    fn start_ready(&mut self) -> bool {
        let mut progressed = false;
        let mut i = 0;
        while i < self.pending.len() {
            let job = self.pending[i];
            let needs_done = self.needs[job.name.as_str()]
                .iter()
                .all(|n| self.results.contains_key(n));
            if !needs_done {
                i += 1;
                continue;
            }
            // Decide without running?
            let group = self.groups.get(job.name.as_str()).cloned();
            let decided = match (self.matrices.cancelled(job), &group) {
                (Some(reason), _) => Some((ReasonCode::Cancelled, reason)),
                (None, Some(Err(e))) => Some((ReasonCode::Expression, e.clone())),
                (None, _) => decide(
                    self.pipeline,
                    job,
                    self.event,
                    self.vars,
                    &self.results,
                    &self.ctx,
                ),
            };
            if let Some((code, reason)) = decided {
                self.pending.remove(i);
                progressed = true;
                self.finish(self.ctx.decided(&job.name, code, reason));
                continue;
            }
            let group = group.and_then(Result::ok);
            if self.running >= self.ctx.opts.parallelism
                || self.matrices.full(job)
                || group.as_ref().is_some_and(|g| self.busy.contains(g))
            {
                i += 1;
                continue;
            }
            self.pending.remove(i);
            progressed = true;
            if let Some(g) = group {
                self.busy.insert(g);
            }
            self.start(job);
        }
        progressed
    }

    /// Starts `job` on a thread of its own, or ends it if it can't be
    /// prepared.
    fn start(&mut self, job: &ir::Job) {
        let prepared = prepare(
            self.pipeline,
            job,
            self.event,
            self.vars,
            &self.results,
            self.pipeline.concrete_needs(job),
            &self.ctx,
            self.matrices.fail_fast(job),
        );
        match prepared {
            Ok(mut work) => {
                if let Some((n, used)) = self.retries.get(&job.name) {
                    work.retried = *n;
                    work.attempt = self.ctx.attempt + n;
                    work.retry_used.clone_from(used);
                }
                self.running += 1;
                self.matrices.started(job, &work, &self.ctx);
                let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
                thread::spawn(move || {
                    let _ = tx.send(run_work(work, &ctx));
                });
            }
            Err((code, reason)) => self.finish(self.ctx.decided(&job.name, code, reason)),
        }
    }

    /// Queues the job of `report` again if a `retry:` rule says so, before
    /// `allow_failure:` lets it go (pipeline-format.md, section 13).
    /// Returns whether it did.
    fn retried(&mut self, report: &JobReport) -> bool {
        let def = self.pipeline.ir.jobs.iter().find(|j| j.name == report.name);
        let (Some(def), Some(cause)) = (def, report.cause()) else {
            return false;
        };
        if self.ctx.opts.cancel.load(Ordering::SeqCst) || self.matrices.cancelled(def).is_some() {
            return false;
        }
        let (n, used) = self.retries.entry(report.name.clone()).or_default();
        let Some(rule) = kiln_pipeline::failure::retry_rule(&def.retry, cause, used) else {
            return false;
        };
        used.resize(used.len().max(rule + 1), 0);
        used[rule] += 1;
        *n += 1;
        self.ctx.reporter.report(RunEvent::Log {
            job: report.name.clone(),
            step: None,
            line: format!(
                "kiln: {}; retry rule {} runs it again (attempt {})",
                report.reason,
                rule + 1,
                *n + 1
            ),
            kiln: true,
        });
        if let Some(Ok(g)) = self.groups.get(report.name.as_str()) {
            self.busy.remove(g);
        }
        // Free its `max_parallel` slot: it takes one again when it starts.
        self.matrices.retrying(&report.name);
        self.pending.insert(0, def);
        true
    }

    /// Records that a job ended.
    fn finish(&mut self, report: JobReport) {
        self.matrices.finished(&report, &self.ctx);
        if let Some(Ok(g)) = self.groups.get(report.name.as_str()) {
            self.busy.remove(g);
        }
        self.results.insert(
            report.name.clone(),
            ir::JobResult {
                result: report.cel().to_string(),
                outputs: report
                    .outputs
                    .iter()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect(),
                ..Default::default()
            },
        );
        self.done.push(report);
    }

    /// Skips the jobs left when nothing runs and none can start.
    /// Unreachable for compiled pipelines: needs cycles are compile errors.
    fn give_up(&mut self) {
        for job in std::mem::take(&mut self.pending) {
            self.finish(JobReport {
                name: job.name.clone(),
                result: JobResult::Skipped,
                code: Some(ReasonCode::Dependency),
                reason: "its needs can't be satisfied".into(),
                allowed: false,
                attempts: 0,
                duration: Duration::ZERO,
                steps: Vec::new(),
                outputs: Default::default(),
                guard: None,
            });
        }
    }
}
