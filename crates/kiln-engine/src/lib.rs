//! Runs pipelines (docs/design/execution.md).
//!
//! The engine schedules a compiled pipeline's jobs as a DAG, decides with real
//! job results whether each job runs, prepares an isolated workspace per job,
//! passes outputs to the jobs that need them, skips steps whose cache key is
//! already stored, and reports everything as [`RunEvent`]s. `kiln run` uses
//! [`run`] locally; the runner runs one job at a time with [`run_job`]
//! (ADR-0010). Outputs and the step cache go through [`Storage`].

use std::collections::HashMap;
use std::collections::HashSet;
use std::fmt;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use kiln_executor::{
    Docker, Executor, Host, JobSpec, ServiceLog, ServiceSpec, StepSpec, WORKSPACE,
};
use kiln_pipeline::{Context, Decision, Pipeline, Skip, Tri, VarValues, ir};
use sha2::{Digest, Sha256};

mod deps;
mod files;
mod storage;

pub use files::{Inputs, Source, copy_entry, walk};
/// How a job ended. The engine reports the same six results as the server;
/// [`JobResult::cel`] gives the four that `jobs.<name>.result` has in CEL,
/// and that `kiln run` and the runner protocol use.
pub use kiln_api::JobResult;
pub use kiln_api::ReasonCode;
pub use kiln_pipeline::failure::Cause;
pub use storage::{LocalStorage, Storage, StorageError, StorageErrorKind};

/// How a step ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StepOutcome {
    /// Exited 0.
    Success,
    /// Its cache key was stored: it didn't run and its outputs were restored.
    Cached,
    /// Exited with this non-zero code.
    Failure(i32),
    /// Couldn't run (bad `dir`, an `if:` that failed to evaluate, ...).
    Error(String),
    /// Ran out of time (its `timeout:`) and was stopped.
    TimedOut,
    /// Didn't run, for this reason.
    Skipped(String),
    /// The run was cancelled.
    Cancelled,
}

/// Something that happened during a run, for reporters.
#[derive(Debug, Clone)]
pub enum RunEvent {
    /// The run started; its logs and state are in `dir`.
    Started {
        /// Run ID.
        id: String,
        /// Run directory.
        dir: PathBuf,
    },
    /// A job is being prepared on an executor.
    JobStarted {
        /// Job name.
        job: String,
        /// Executor name (`docker`, `host`).
        executor: String,
        /// Container image, empty on the host.
        image: String,
    },
    /// A line of output: from a step, or from preparing the job.
    Log {
        /// Job name.
        job: String,
        /// 1-based step number, or `None` for the job's setup (image pulls).
        step: Option<usize>,
        /// The line, without its newline.
        line: String,
    },
    /// A line of a service's output, while its job runs.
    ServiceLog {
        /// Job name.
        job: String,
        /// Service name.
        service: String,
        /// The line, without its newline.
        line: String,
    },
    /// A job's service started and is ready; the job's steps run next.
    ServiceReady {
        /// Job name.
        job: String,
        /// Service name.
        service: String,
        /// Its image.
        image: String,
    },
    /// A job's service stopped while the job ran.
    ServiceExited {
        /// Job name.
        job: String,
        /// Service name.
        service: String,
        /// Its exit code.
        code: i32,
    },
    /// A step is about to run.
    StepStarted {
        /// Job name.
        job: String,
        /// 1-based step number.
        index: usize,
        /// Step name.
        name: String,
    },
    /// A step ended (or was skipped or restored from the cache).
    StepFinished {
        /// Job name.
        job: String,
        /// 1-based step number.
        index: usize,
        /// Step name.
        name: String,
        /// How it ended.
        outcome: StepOutcome,
        /// Its failure is allowed (`allow_failure:`): the job goes on.
        allowed: bool,
        /// How long it ran.
        duration: Duration,
    },
    /// A job ended, or was decided without running (skipped, cancelled).
    JobFinished {
        /// Job name.
        job: String,
        /// How it ended.
        result: JobResult,
        /// Why, when it didn't simply succeed.
        reason: String,
        /// Its failure is allowed (`allow_failure:`): it doesn't fail the
        /// run, and the jobs that need it run.
        allowed: bool,
        /// How long it took.
        duration: Duration,
    },
    /// Something went wrong that doesn't stop the run.
    Warning {
        /// What, for people.
        message: String,
    },
}

/// Receives run events. Called from several threads.
pub trait Reporter: Send + Sync {
    /// Handles one event.
    fn report(&self, event: RunEvent);
}

/// What happened to one step.
#[derive(Debug, Clone)]
pub struct StepReport {
    /// Step name.
    pub name: String,
    /// How it ended.
    pub outcome: StepOutcome,
    /// Its failure is allowed (`allow_failure:`): the job went on.
    pub allowed: bool,
    /// How long it ran.
    pub duration: Duration,
}

/// What happened to one job.
#[derive(Debug, Clone)]
pub struct JobReport {
    /// Job name.
    pub name: String,
    /// How it ended.
    pub result: JobResult,
    /// Why, when it didn't simply succeed: for programs (`None` on success)
    /// and for people.
    pub code: Option<ReasonCode>,
    /// Why, for people; empty on success.
    pub reason: String,
    /// Its failure is allowed (`allow_failure:`): it counts as a success
    /// for the jobs that need it and for the run.
    pub allowed: bool,
    /// Its attempts: more than 1 when `retry:` ran it again.
    pub attempts: u32,
    /// How long it took, including preparation.
    pub duration: Duration,
    /// Its steps, if it started (in its last attempt).
    pub steps: Vec<StepReport>,
}

impl JobReport {
    /// What `jobs.<name>.result` reads: an allowed failure is a success.
    pub fn cel(&self) -> &'static str {
        if self.allowed {
            "success"
        } else {
            self.result.cel()
        }
    }

    /// Why it didn't succeed, as the failure rules see it (`None` when it
    /// did, or was skipped or cancelled).
    pub fn cause(&self) -> Option<Cause> {
        match self.result {
            JobResult::Failure => Some(Cause::Failure(self.steps.iter().find_map(
                |s| match s.outcome {
                    StepOutcome::Failure(code) if !s.allowed => Some(code),
                    _ => None,
                },
            ))),
            JobResult::TimedOut => Some(Cause::TimedOut),
            JobResult::Error => Some(Cause::Error),
            _ => None,
        }
    }
}

/// The result of a run.
#[derive(Debug, Clone)]
pub struct RunReport {
    /// Run ID.
    pub id: String,
    /// Run directory: `logs/<job>/<NN>.log`, `outputs/<job>/`.
    pub dir: PathBuf,
    /// Every job, in the order they were decided.
    pub jobs: Vec<JobReport>,
}

impl RunReport {
    /// Whether every job succeeded, was skipped, or failed in a way it was
    /// allowed to.
    pub fn success(&self) -> bool {
        self.jobs
            .iter()
            .all(|j| j.allowed || matches!(j.result, JobResult::Success | JobResult::Skipped))
    }

    /// The report for a job.
    pub fn job(&self, name: &str) -> Option<&JobReport> {
        self.jobs.iter().find(|j| j.name == name)
    }
}

/// An error that stops a run before any job starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error(pub String);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

/// How to run.
#[derive(Clone)]
pub struct Options {
    /// The files every job's workspace starts from.
    pub source: Source,
    /// Where runs (`runs/<id>`) and the step cache (`steps/`) live.
    pub state_dir: PathBuf,
    /// Image for jobs without `image:` that don't target macOS or Windows.
    pub default_image: String,
    /// How many jobs run at once.
    pub parallelism: usize,
    /// Runs jobs with an image.
    pub docker: Arc<dyn Executor>,
    /// Runs jobs without an image that target this machine's OS.
    pub host: Arc<dyn Executor>,
    /// Use and fill the step cache.
    pub use_cache: bool,
    /// Keep job workspaces in the run directory after the run.
    pub keep_workspaces: bool,
    /// Set to cancel the run: no new steps start, and running steps are
    /// expected to be interrupted by the caller (Ctrl-C reaches them).
    pub cancel: Arc<AtomicBool>,
    /// Run only these jobs and the jobs they need, transitively. `None` runs
    /// every job.
    pub only: Option<Vec<String>>,
    /// Git config for single steps, by index: a runner's push grants
    /// (ADR-0014). It goes into that step's environment only, after the
    /// step cache key is computed, and never into a log.
    pub step_git_config: HashMap<usize, Vec<(String, String)>>,
    /// The CA a runner checks its server's certificate with, when it isn't a
    /// system one: steps with git config reach the server's git proxy, so
    /// they get it too, scoped to the proxy's URL.
    pub server_ca: Option<ServerCa>,
    /// How long a job without a `timeout:` may run.
    pub job_timeout: Duration,
    /// How long any job may run, whatever its `timeout:` (the server's
    /// cap); `None` for no cap.
    pub max_job_timeout: Option<Duration>,
    /// How long a step stopped by a timeout gets between SIGTERM and
    /// SIGKILL.
    pub stop_grace: Duration,
}

/// How long a job without a `timeout:` may run, by default: GitHub's 6 h.
pub const JOB_TIMEOUT: Duration = Duration::from_secs(6 * 3600);

/// A CA file for one URL prefix.
#[derive(Clone, Debug)]
pub struct ServerCa {
    /// The PEM file, on this machine.
    pub file: PathBuf,
    /// The URL prefix it is for: the server's git proxy.
    pub url: String,
}

/// The directory a job container gets the server's CA in.
const SERVER_CA_IN_CONTAINER: &str = "/tmp/kiln-server-ca";

impl Options {
    /// Defaults: `debian:12-slim` for jobs without an image, up to 4 jobs at
    /// once, Docker and the host as executors, the step cache on.
    pub fn new(source: Source, state_dir: PathBuf) -> Options {
        Options {
            source,
            state_dir,
            default_image: "debian:12-slim".into(),
            parallelism: thread::available_parallelism()
                .map_or(2, |n| n.get())
                .min(4),
            docker: Arc::new(Docker::new()),
            host: Arc::new(Host::new()),
            use_cache: true,
            keep_workspaces: false,
            cancel: Arc::new(AtomicBool::new(false)),
            only: None,
            step_git_config: HashMap::new(),
            server_ca: None,
            job_timeout: JOB_TIMEOUT,
            max_job_timeout: None,
            stop_grace: Duration::from_secs(10),
        }
    }
}

/// Where a job runs.
#[derive(Debug)]
enum Placement {
    Docker(String),
    Host,
}

/// Decides where a job runs locally. A job with an image runs in Docker. A
/// job without one runs on the host if `runs-on` names this machine's OS and
/// that OS is macOS or Windows; otherwise in the default image.
fn placement(runs_on: &[String], image: &str, default_image: &str) -> Result<Placement, String> {
    if !image.is_empty() {
        return Ok(Placement::Docker(image.to_string()));
    }
    let host_os = Host::os_label();
    let targets: Vec<&str> = runs_on
        .iter()
        .map(String::as_str)
        .filter(|l| matches!(*l, "macos" | "windows"))
        .collect();
    match targets.as_slice() {
        [] => Ok(Placement::Docker(default_image.to_string())),
        [os] if *os == host_os => Ok(Placement::Host),
        [os, ..] => Err(format!(
            "runs-on {os} without an image can't run on this {host_os} machine"
        )),
    }
}

/// Everything a job thread needs, evaluated up front on the scheduler thread.
struct JobWork {
    name: String,
    /// The jobs it waits for, matrices expanded into their instances.
    needs: Vec<String>,
    /// Its matrix's `fail_fast`, if it has one.
    fail_fast: Option<Arc<FailFast>>,
    executor: Arc<dyn Executor>,
    image: String,
    docker: bool,
    /// Its services, rendered.
    services: Vec<ServiceSpec>,
    env: Vec<(String, String)>,
    steps: Vec<StepWork>,
    caches: Vec<ir::DependencyCache>,
    /// Its attempt, from 1 ([`RunCtx::attempt`], plus the retries `kiln run`
    /// made).
    attempt: u32,
    /// Retries `kiln run` made of it so far (logs go in `attempt-N/`).
    retried: u32,
    /// How long it may run: its `timeout:`, or [`Options::job_timeout`].
    timeout: Duration,
    /// Set by its watchdog once it ran out of time.
    timed_out: Arc<AtomicBool>,
    /// Its `retry:` rules, and the attempts each has added in this run.
    retry: Vec<ir::RetryRule>,
    retry_used: Vec<u32>,
    /// Its `allow_failure:`.
    allow: Option<ir::AllowFailure>,
}

impl JobWork {
    /// Why the job should stop: the run was cancelled, the job ran out of
    /// time, or a sibling failed with `fail_fast`.
    fn cancelled(&self, ctx: &RunCtx) -> Option<String> {
        if ctx.opts.cancel.load(Ordering::SeqCst) {
            return Some("the run was cancelled".into());
        }
        if self.timed_out.load(Ordering::SeqCst) {
            return Some(self.timeout_reason());
        }
        // The instance that failed isn't cancelled by its own failure: its
        // remaining steps are skipped and it ends `failure`.
        self.fail_fast
            .as_ref()
            .and_then(|f| f.reason.get())
            .filter(|(failed, _)| *failed != self.name)
            .map(|(_, why)| why.clone())
    }

    fn timeout_reason(&self) -> String {
        format!(
            "the job ran out of time ({})",
            kiln_pipeline::failure::duration_text(
                u64::try_from(self.timeout.as_millis()).unwrap_or(u64::MAX)
            )
        )
    }

    /// Whether a failure that ends the job with `cause` is final: no
    /// `retry:` rule runs it again and `allow_failure:` doesn't allow it.
    /// Only then does it trigger `fail_fast`.
    fn final_failure(&self, cause: Cause) -> bool {
        kiln_pipeline::failure::retry_rule(&self.retry, cause, &self.retry_used).is_none()
            && !kiln_pipeline::failure::allowed(self.allow.as_ref(), cause)
    }
}

struct StepWork {
    name: String,
    script: String,
    dir: String,
    env: Vec<(String, String)>,
    /// `Err` if the step's `if:` is false (skip) or failed to evaluate.
    gate: Result<(), StepOutcome>,
    cache_inputs: Option<Vec<String>>,
    outputs: Vec<String>,
    /// Extra git config for this step alone ([`Options::step_git_config`]).
    git_config: Vec<(String, String)>,
    /// Its `timeout:`.
    timeout: Option<Duration>,
    /// Its `allow_failure:`.
    allow: Option<ir::AllowFailure>,
}

/// Shared by every job thread of a run.
struct RunCtx {
    id: String,
    /// The job's attempt, from 1; containers of later attempts get their own
    /// names, since an earlier attempt's may still be going away.
    attempt: u32,
    /// The run's attempt, from 1 (`KILN_RUN_ATTEMPT`).
    run_attempt: u32,
    dir: PathBuf,
    opts: Options,
    reporter: Arc<dyn Reporter>,
    storage: Arc<dyn Storage>,
}

impl RunCtx {
    /// Reports a job decided without running it (skipped, cancelled, or
    /// failed before it started) and returns its report.
    fn decided(&self, job: &str, code: ReasonCode, reason: String) -> JobReport {
        let result = code.result();
        self.reporter.report(RunEvent::JobFinished {
            job: job.to_string(),
            result,
            reason: reason.clone(),
            allowed: false,
            duration: Duration::ZERO,
        });
        JobReport {
            name: job.to_string(),
            result,
            code: Some(code),
            reason,
            allowed: false,
            attempts: 0,
            duration: Duration::ZERO,
            steps: Vec::new(),
        }
    }
}

/// The engine's result for a reason code: what `jobs.<name>.result` reads.
/// One job to run on its own, as the runner does (ADR-0010). Whether it runs
/// at all (its `if:`, the results of its needs) was decided by the caller.
pub struct JobRequest<'a> {
    /// The compiled pipeline.
    pub pipeline: &'a Pipeline,
    /// The event the run is for.
    pub event: &'a ir::Event,
    /// The job's name.
    pub job: &'a str,
    /// The results of the jobs it needs, for `jobs.*` in CEL: by job name,
    /// or already by job key, a matrix's instances combined.
    pub results: &'a HashMap<String, ir::JobResult>,
    /// The names of the jobs it needs, a matrix's instances one by one, in
    /// the order their outputs are laid into the workspace
    /// ([`Pipeline::concrete_needs`]).
    pub needs: &'a [String],
    /// The run's ID (`KILN_RUN_ID`).
    pub run_id: &'a str,
    /// The attempt, from 1. A runner retries a job whose runner was lost,
    /// maybe on the same machine as the earlier attempt.
    pub attempt: u32,
    /// The run's attempt, from 1: a rerun of a run's failed jobs is its next
    /// attempt (`KILN_RUN_ATTEMPT`).
    pub run_attempt: u32,
    /// A directory for the job's workspace and logs.
    pub run_dir: &'a Path,
    /// How to run. `state_dir`, `parallelism` and `only` are not used.
    pub opts: &'a Options,
}

/// Runs one job to the end, getting the outputs of the jobs it needs from
/// `storage` and putting its own there.
pub fn run_job(
    req: JobRequest<'_>,
    storage: Arc<dyn Storage>,
    reporter: Arc<dyn Reporter>,
) -> Result<JobReport, Error> {
    let job = req
        .pipeline
        .ir
        .jobs
        .iter()
        .find(|j| j.name == req.job)
        .ok_or_else(|| Error(format!("no job {:?}", req.job)))?;
    let vars = req
        .pipeline
        .eval_vars(req.event)
        .map_err(|e| Error(format!("vars: {e}")))?;
    fs::create_dir_all(req.run_dir)
        .map_err(|e| Error(format!("{}: {e}", req.run_dir.display())))?;
    let ctx = RunCtx {
        id: req.run_id.to_string(),
        attempt: req.attempt.max(1),
        run_attempt: req.run_attempt.max(1),
        dir: req.run_dir.to_path_buf(),
        opts: req.opts.clone(),
        reporter,
        storage,
    };
    if ctx.opts.cancel.load(Ordering::SeqCst) {
        return Ok(ctx.decided(
            &job.name,
            ReasonCode::Cancelled,
            "the run was cancelled".into(),
        ));
    }
    Ok(
        match prepare(
            req.pipeline,
            job,
            req.event,
            &vars,
            req.results,
            req.needs.to_vec(),
            &ctx,
            None,
        ) {
            Ok(work) => run_work(work, &ctx),
            Err((code, reason)) => ctx.decided(&job.name, code, reason),
        },
    )
}

/// Runs `pipeline` for `event`. Returns when every job has finished or been
/// skipped or cancelled.
pub fn run(
    pipeline: &Pipeline,
    event: &ir::Event,
    opts: &Options,
    reporter: Arc<dyn Reporter>,
) -> Result<RunReport, Error> {
    let selected = select(&pipeline.ir.jobs, opts.only.as_deref())?;
    let vars = pipeline
        .eval_vars(event)
        .map_err(|e| Error(format!("vars: {e}")))?;
    let id = run_id();
    let dir = opts.state_dir.join("runs").join(&id);
    fs::create_dir_all(&dir).map_err(|e| Error(format!("{}: {e}", dir.display())))?;
    // Jobs start from a copy of the source taken now, not from the live
    // working tree (docs/design/execution.md, workspaces).
    let (source, warning) = opts
        .source
        .snapshot(&dir)
        .map_err(|e| Error(format!("copying the source: {e}")))?;
    reporter.report(RunEvent::Started {
        id: id.clone(),
        dir: dir.clone(),
    });
    if let Some(message) = warning {
        reporter.report(RunEvent::Warning { message });
    }
    let mut run_opts = opts.clone();
    run_opts.source = source;
    let ctx = Arc::new(RunCtx {
        id: id.clone(),
        attempt: 1,
        run_attempt: 1,
        dir: dir.clone(),
        opts: run_opts,
        reporter: reporter.clone(),
        storage: Arc::new(LocalStorage::new(&opts.state_dir, &dir)),
    });

    // In IR order: by job key, a matrix's instances in order.
    let mut pending: Vec<&ir::Job> = pipeline
        .ir
        .jobs
        .iter()
        .filter(|j| selected.contains(&j.name))
        .collect();
    let needs: HashMap<&str, Vec<String>> = pending
        .iter()
        .map(|j| (j.name.as_str(), pipeline.concrete_needs(j)))
        .collect();
    let mut done: Vec<JobReport> = Vec::new();
    let mut results: HashMap<String, ir::JobResult> = HashMap::new();
    let (tx, rx) = mpsc::channel::<JobReport>();
    let mut running = 0usize;
    let mut matrices = Matrices::new(pipeline);
    // Job-level concurrency groups: their jobs run one at a time, in IR
    // order. The pipeline's own group and the policies only matter between
    // runs, which kiln run doesn't see; the server queues one run's members
    // of a group the same way (docs/design/pipeline-format.md, section 12).
    let mut groups: HashMap<&str, Result<String, String>> = HashMap::new();
    for job in &pending {
        match pipeline.job_group(job, event, &vars) {
            Ok(Some(g)) => {
                groups.insert(&job.name, Ok(g.name));
            }
            Ok(None) => {}
            Err(e) => {
                groups.insert(&job.name, Err(format!("concurrency: group: {e}")));
            }
        }
    }
    let mut busy: HashSet<String> = HashSet::new();
    // Jobs `retry:` ran again: how many times, and the attempts each rule
    // added.
    let mut retries: HashMap<String, (u32, Vec<u32>)> = HashMap::new();

    let finish = |report: JobReport,
                  done: &mut Vec<JobReport>,
                  results: &mut HashMap<String, ir::JobResult>,
                  matrices: &mut Matrices,
                  busy: &mut HashSet<String>| {
        matrices.finished(&report, &ctx);
        if let Some(Ok(g)) = groups.get(report.name.as_str()) {
            busy.remove(g);
        }
        results.insert(
            report.name.clone(),
            ir::JobResult {
                result: report.cel().to_string(),
                ..Default::default()
            },
        );
        done.push(report);
    };

    loop {
        let mut progressed = false;
        let mut i = 0;
        while i < pending.len() {
            let job = pending[i];
            let needs_done = needs[job.name.as_str()]
                .iter()
                .all(|n| results.contains_key(n));
            if !needs_done {
                i += 1;
                continue;
            }
            // Decide without running?
            let group = groups.get(job.name.as_str());
            let decided = match (matrices.cancelled(job), group) {
                (Some(reason), _) => Some((ReasonCode::Cancelled, reason)),
                (None, Some(Err(e))) => Some((ReasonCode::Expression, e.clone())),
                (None, _) => decide(pipeline, job, event, &vars, &results, &ctx),
            };
            if let Some((code, reason)) = decided {
                pending.remove(i);
                progressed = true;
                finish(
                    ctx.decided(&job.name, code, reason),
                    &mut done,
                    &mut results,
                    &mut matrices,
                    &mut busy,
                );
                continue;
            }
            let group = group.and_then(|g| g.as_ref().ok());
            if running >= ctx.opts.parallelism
                || matrices.full(job)
                || group.is_some_and(|g| busy.contains(g))
            {
                i += 1;
                continue;
            }
            pending.remove(i);
            progressed = true;
            if let Some(g) = group {
                busy.insert(g.clone());
            }
            match prepare(
                pipeline,
                job,
                event,
                &vars,
                &results,
                pipeline.concrete_needs(job),
                &ctx,
                matrices.fail_fast(job),
            ) {
                Ok(mut work) => {
                    if let Some((n, used)) = retries.get(&job.name) {
                        work.retried = *n;
                        work.attempt = ctx.attempt + n;
                        work.retry_used = used.clone();
                    }
                    running += 1;
                    matrices.started(job, &work, &ctx);
                    let (tx, ctx) = (tx.clone(), ctx.clone());
                    thread::spawn(move || {
                        let _ = tx.send(run_work(work, &ctx));
                    });
                }
                Err((code, reason)) => {
                    finish(
                        ctx.decided(&job.name, code, reason),
                        &mut done,
                        &mut results,
                        &mut matrices,
                        &mut busy,
                    );
                }
            }
        }
        if pending.is_empty() && running == 0 {
            break;
        }
        if progressed {
            continue;
        }
        if running == 0 {
            // Unreachable for compiled pipelines (needs cycles are compile errors).
            for job in pending.drain(..) {
                let reason = "its needs can't be satisfied".to_string();
                finish(
                    JobReport {
                        name: job.name.clone(),
                        result: JobResult::Skipped,
                        code: Some(ReasonCode::Dependency),
                        reason,
                        allowed: false,
                        attempts: 0,
                        duration: Duration::ZERO,
                        steps: Vec::new(),
                    },
                    &mut done,
                    &mut results,
                    &mut matrices,
                    &mut busy,
                );
            }
            break;
        }
        let report = rx.recv().expect("job threads report before exiting");
        running -= 1;
        // `retry:` runs a job that didn't succeed again, before
        // `allow_failure:` lets it go (pipeline-format.md, section 13).
        let def = pipeline.ir.jobs.iter().find(|j| j.name == report.name);
        if let (Some(def), Some(cause)) = (def, report.cause())
            && !ctx.opts.cancel.load(Ordering::SeqCst)
            && matrices.cancelled(def).is_none()
        {
            let (n, used) = retries.entry(report.name.clone()).or_default();
            if let Some(rule) = kiln_pipeline::failure::retry_rule(&def.retry, cause, used) {
                used.resize(used.len().max(rule + 1), 0);
                used[rule] += 1;
                *n += 1;
                ctx.reporter.report(RunEvent::Log {
                    job: report.name.clone(),
                    step: None,
                    line: format!(
                        "kiln: {}; retry rule {} runs it again (attempt {})",
                        report.reason,
                        rule + 1,
                        *n + 1
                    ),
                });
                if let Some(Ok(g)) = groups.get(report.name.as_str()) {
                    busy.remove(g);
                }
                // Free its `max_parallel` slot: it takes one again when it
                // starts.
                matrices.retrying(&report.name);
                pending.insert(0, def);
                continue;
            }
        }
        finish(report, &mut done, &mut results, &mut matrices, &mut busy);
    }
    if !opts.keep_workspaces {
        let _ = fs::remove_dir_all(dir.join("source"));
        let _ = fs::remove_dir_all(dir.join("git"));
    }
    Ok(RunReport {
        id,
        dir,
        jobs: done,
    })
}

/// The jobs to run: `only` and everything it needs, or every job. `only`
/// names jobs by key, which selects every instance of a matrix, or by name,
/// which selects one instance (with all of what it needs).
fn select(jobs: &[ir::Job], only: Option<&[String]>) -> Result<Vec<String>, Error> {
    let Some(only) = only else {
        return Ok(jobs.iter().map(|j| j.name.clone()).collect());
    };
    let mut selected: Vec<String> = Vec::new();
    let mut todo: Vec<String> = only.to_vec();
    while let Some(name) = todo.pop() {
        let matching: Vec<&ir::Job> = match jobs.iter().find(|j| j.name == name) {
            Some(job) => vec![job],
            None => jobs
                .iter()
                .filter(|j| kiln_pipeline::job_key(j) == name)
                .collect(),
        };
        if matching.is_empty() {
            let mut keys: Vec<&str> = jobs.iter().map(kiln_pipeline::job_key).collect();
            keys.dedup();
            return Err(Error(format!(
                "no job {name:?} (jobs: {})",
                keys.join(", ")
            )));
        }
        for job in matching {
            if selected.contains(&job.name) {
                continue;
            }
            todo.extend(job.needs.iter().cloned());
            selected.push(job.name.clone());
        }
    }
    Ok(selected)
}

/// The state of a run's matrices: how many instances of each run
/// (`max_parallel`), and which were cancelled by a failed instance
/// (`fail_fast`), so pending instances end `cancelled` and running ones are
/// interrupted.
struct Matrices {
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
struct FailFast {
    /// The matrix's job key.
    key: String,
    /// Set once an instance failed: its name, and the reason the others
    /// are cancelled.
    reason: OnceLock<(String, String)>,
    /// Running instances: their executor and container name.
    running: Mutex<HashMap<String, Running>>,
}

/// A running job's executor and container name, to interrupt it.
type Running = (Arc<dyn Executor>, String);

impl FailFast {
    /// `job` failed: cancel the matrix's other instances, interrupting the
    /// running ones. Only the first failure counts.
    fn fail(&self, job: &str, reporter: &dyn Reporter) {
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
        for (name, (executor, container)) in &running {
            reporter.report(RunEvent::Log {
                job: name.clone(),
                step: None,
                line: format!("{job} failed and {} has fail_fast: stopping", self.key),
            });
            executor.interrupt(container);
        }
    }
}

impl Matrices {
    fn new(pipeline: &Pipeline) -> Matrices {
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
    fn full(&mut self, job: &ir::Job) -> bool {
        self.group(job)
            .is_some_and(|g| g.max_parallel > 0 && g.running.len() >= g.max_parallel)
    }

    /// Why `job` won't run: a sibling failed with `fail_fast`.
    fn cancelled(&mut self, job: &ir::Job) -> Option<String> {
        let (_, why) = self.group(job)?.fail_fast.as_ref()?.reason.get()?;
        Some(why.clone())
    }

    fn fail_fast(&mut self, job: &ir::Job) -> Option<Arc<FailFast>> {
        self.group(job)?.fail_fast.clone()
    }

    fn started(&mut self, job: &ir::Job, work: &JobWork, ctx: &RunCtx) {
        if let Some(g) = self.group(job) {
            g.running.insert(job.name.clone());
            if let Some(f) = &g.fail_fast {
                f.running.lock().unwrap_or_else(|e| e.into_inner()).insert(
                    job.name.clone(),
                    (
                        work.executor.clone(),
                        container_name(ctx, &job.name, work.attempt),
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
    fn retrying(&mut self, name: &str) {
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
    fn finished(&mut self, report: &JobReport, ctx: &RunCtx) {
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

/// The name of a job's container (and its sidecar, network and volumes).
fn container_name(ctx: &RunCtx, job: &str, attempt: u32) -> String {
    let job = kiln_pipeline::path_name(job);
    if attempt > 1 {
        format!("kiln-{}-{job}-{attempt}", ctx.id)
    } else {
        format!("kiln-{}-{job}", ctx.id)
    }
}

/// Deletes all but the newest `keep` run directories in `state_dir/runs`.
pub fn prune_runs(state_dir: &Path, keep: usize) {
    let Ok(entries) = fs::read_dir(state_dir.join("runs")) else {
        return;
    };
    let mut runs: Vec<(u64, PathBuf)> = entries
        .flatten()
        .filter_map(|e| {
            let secs = e.file_name().to_str()?.split('-').next()?.parse().ok()?;
            Some((secs, e.path()))
        })
        .collect();
    runs.sort();
    let excess = runs.len().saturating_sub(keep);
    for (_, dir) in runs.into_iter().take(excess) {
        let _ = fs::remove_dir_all(dir);
    }
}

/// Decides a job whose needs are done without running it, if it won't run:
/// the run is cancelled, or [`kiln_pipeline::decide_job`] skips or fails it.
fn decide(
    pipeline: &Pipeline,
    job: &ir::Job,
    event: &ir::Event,
    vars: &VarValues,
    results: &HashMap<String, ir::JobResult>,
    ctx: &RunCtx,
) -> Option<(ReasonCode, String)> {
    if ctx.opts.cancel.load(Ordering::SeqCst) {
        return Some((ReasonCode::Cancelled, "the run was cancelled".into()));
    }
    match kiln_pipeline::decide_job(pipeline, job, event, vars, results) {
        Decision::Run => None,
        Decision::Skip(Skip::Condition, reason) => Some((ReasonCode::Condition, reason)),
        Decision::Skip(Skip::Dependency, reason) => Some((ReasonCode::Dependency, reason)),
        Decision::Fail(reason) => Some((ReasonCode::Expression, reason)),
    }
}

/// Evaluates everything a job needs and picks its executor. `needs` are
/// the names of the jobs whose outputs it gets, in order.
#[allow(clippy::too_many_arguments)]
fn prepare(
    pipeline: &Pipeline,
    job: &ir::Job,
    event: &ir::Event,
    vars: &VarValues,
    results: &HashMap<String, ir::JobResult>,
    needs: Vec<String>,
    ctx: &RunCtx,
    fail_fast: Option<Arc<FailFast>>,
) -> Result<JobWork, (ReasonCode, String)> {
    let context: Context = pipeline.context(Some(job), event, vars, Some(results));
    let image = pipeline
        .template(job.image.as_option(), &context)
        .map_err(|e| (ReasonCode::Expression, format!("image: {e}")))?
        .0;
    let placement = placement(&job.runs_on, &image, &ctx.opts.default_image)
        .map_err(|e| (ReasonCode::Setup, e))?;
    let (executor, image) = match placement {
        Placement::Docker(image) => (ctx.opts.docker.clone(), image),
        Placement::Host if job.docker => {
            return Err((
                ReasonCode::Setup,
                "docker: true needs a container job, and this one runs on the host".into(),
            ));
        }
        Placement::Host if !job.services.is_empty() => {
            return Err((
                ReasonCode::Setup,
                "services need a container job, and this one runs on the host".into(),
            ));
        }
        Placement::Host => (ctx.opts.host.clone(), String::new()),
    };
    let services = render_services(pipeline, &job.services, &context)
        .map_err(|e| (ReasonCode::Expression, e))?;
    let workspace_var = if executor.name() == "docker" {
        WORKSPACE.to_string()
    } else {
        ctx.dir
            .join("work")
            .join(kiln_pipeline::path_name(&job.name))
            .to_string_lossy()
            .into_owned()
    };
    let mut env: Vec<(String, String)> = vec![
        ("CI".into(), "true".into()),
        ("KILN".into(), "true".into()),
        ("KILN_RUN_ID".into(), ctx.id.clone()),
        ("KILN_RUN_ATTEMPT".into(), ctx.run_attempt.to_string()),
        ("KILN_JOB".into(), job.name.clone()),
        ("KILN_EVENT".into(), event.r#type.clone()),
        ("KILN_REF".into(), event.r#ref.clone()),
        ("KILN_SHA".into(), event.sha.clone()),
        ("KILN_BRANCH".into(), event.branch.clone()),
        ("KILN_TAG".into(), event.tag.clone()),
        (
            "KILN_BASE_BRANCH".into(),
            event
                .pull_request
                .as_option()
                .map(|pr| pr.base_branch.clone())
                .unwrap_or_default(),
        ),
        ("KILN_WORKSPACE".into(), workspace_var),
    ];
    if executor.name() == "docker" {
        // The mounted .git belongs to another user with rootful Docker.
        env.extend([
            ("GIT_CONFIG_COUNT".into(), "1".into()),
            ("GIT_CONFIG_KEY_0".into(), "safe.directory".into()),
            ("GIT_CONFIG_VALUE_0".into(), "*".into()),
        ]);
        if job.docker {
            env.push(("DOCKER_HOST".into(), kiln_executor::DOCKER_HOST.into()));
        }
    }
    env.extend(
        render_env(pipeline, &job.env, &context)
            .map_err(|e| (ReasonCode::Expression, format!("env.{e}")))?,
    );

    let mut steps = Vec::new();
    for (index, step) in job.steps.iter().enumerate() {
        let mut gate = match pipeline.condition(step.condition.as_option(), &context) {
            Ok(Tri::True) => Ok(()),
            Ok(_) => Err(StepOutcome::Skipped(format!(
                "if: {} is false",
                step.condition.as_option().map_or("", |c| c.source.as_str())
            ))),
            Err(e) => Err(StepOutcome::Error(format!("if: {e}"))),
        };
        // A skipped step's env is never evaluated: it may read fields its
        // `if:` guards, such as `event.pull_request` behind `has(...)`.
        let mut env = Vec::new();
        if gate.is_ok() {
            match render_env(pipeline, &step.env, &context) {
                Ok(e) => env = e,
                Err(e) => gate = Err(StepOutcome::Error(format!("env.{e}"))),
            }
        }
        steps.push(StepWork {
            name: step.name.clone(),
            script: step.run.clone(),
            dir: step.dir.clone(),
            env,
            gate,
            cache_inputs: step.cache.as_option().map(|c| c.inputs.clone()),
            outputs: step.outputs.clone(),
            git_config: ctx
                .opts
                .step_git_config
                .get(&index)
                .cloned()
                .unwrap_or_default(),
            timeout: (step.timeout_ms > 0).then(|| Duration::from_millis(step.timeout_ms)),
            allow: step.allow_failure.as_option().cloned(),
        });
    }
    let mut timeout = if job.timeout_ms > 0 {
        Duration::from_millis(job.timeout_ms)
    } else {
        ctx.opts.job_timeout
    };
    if let Some(max) = ctx.opts.max_job_timeout {
        timeout = timeout.min(max);
    }
    Ok(JobWork {
        name: job.name.clone(),
        needs,
        fail_fast,
        executor,
        image,
        docker: job.docker,
        services,
        env,
        steps,
        caches: job.dependency_caches.clone(),
        attempt: ctx.attempt,
        retried: 0,
        timeout,
        timed_out: Arc::new(AtomicBool::new(false)),
        retry: job.retry.clone(),
        retry_used: Vec::new(),
        allow: job.allow_failure.as_option().cloned(),
    })
}

/// Adds `config` to the `GIT_CONFIG_COUNT`/`KEY_n`/`VALUE_n` entries in
/// `env`, after the ones already there.
fn add_git_config(env: &mut Vec<(String, String)>, config: &[(String, String)]) {
    if config.is_empty() {
        return;
    }
    let count = |env: &[(String, String)]| {
        env.iter()
            .rev()
            .find(|(k, _)| k == "GIT_CONFIG_COUNT")
            .and_then(|(_, v)| v.parse::<usize>().ok())
            .unwrap_or(0)
    };
    let mut n = count(env);
    env.retain(|(k, _)| k != "GIT_CONFIG_COUNT");
    for (k, v) in config {
        env.push((format!("GIT_CONFIG_KEY_{n}"), k.clone()));
        env.push((format!("GIT_CONFIG_VALUE_{n}"), v.clone()));
        n += 1;
    }
    env.push(("GIT_CONFIG_COUNT".into(), n.to_string()));
}

/// Renders env templates, sorted by name.
/// How long a service may take to be ready without `ready: {timeout}`.
const SERVICE_READY: Duration = Duration::from_secs(60);

/// A job's services with their templates rendered.
fn render_services(
    pipeline: &Pipeline,
    services: &[ir::Service],
    ctx: &Context,
) -> Result<Vec<ServiceSpec>, String> {
    let mut out = Vec::new();
    for s in services {
        let render = |what: &str, t: &ir::Template| {
            pipeline
                .template(Some(t), ctx)
                .map(|v| v.0)
                .map_err(|e| format!("services.{}.{what}: {e}", s.name))
        };
        let list = |what: &str, ts: &[ir::Template]| -> Result<Vec<String>, String> {
            ts.iter().map(|t| render(what, t)).collect()
        };
        let image = match s.image.as_option() {
            Some(t) => render("image", t)?,
            None => String::new(),
        };
        out.push(ServiceSpec {
            name: s.name.clone(),
            image,
            env: render_env(pipeline, &s.env, ctx)
                .map_err(|e| format!("services.{}.env.{e}", s.name))?,
            command: list("command", &s.command)?,
            entrypoint: list("entrypoint", &s.entrypoint)?,
            ports: s
                .ports
                .iter()
                .filter_map(|p| u16::try_from(*p).ok())
                .collect(),
            ready: s.ready.as_option().map(|r| r.run.clone()),
            ready_timeout: if s.ready_timeout_ms > 0 {
                Duration::from_millis(s.ready_timeout_ms)
            } else {
                SERVICE_READY
            },
        });
    }
    Ok(out)
}

fn render_env(
    pipeline: &Pipeline,
    env: &buffa::__private::HashMap<String, ir::Template>,
    ctx: &Context,
) -> Result<Vec<(String, String)>, String> {
    let mut out = Vec::new();
    for (k, t) in env {
        let (v, _) = pipeline
            .template(Some(t), ctx)
            .map_err(|e| format!("{k}: {e}"))?;
        out.push((k.clone(), v));
    }
    out.sort();
    Ok(out)
}

/// Where a job's services' output goes: `service-<name>.log` in its logs
/// directory, and [`RunEvent::ServiceLog`].
fn service_log(ctx: &RunCtx, job: &str, logs: &Path) -> ServiceLog {
    let files: Mutex<HashMap<String, Option<fs::File>>> = Mutex::default();
    let (reporter, job, logs) = (ctx.reporter.clone(), job.to_string(), logs.to_path_buf());
    ServiceLog(Arc::new(move |service, line| {
        {
            let mut files = files.lock().unwrap_or_else(|e| e.into_inner());
            let file = files.entry(service.to_string()).or_insert_with(|| {
                fs::File::create(logs.join(format!("service-{service}.log"))).ok()
            });
            if let Some(f) = file {
                let _ = writeln!(f, "{line}");
            }
        }
        reporter.report(RunEvent::ServiceLog {
            job: job.clone(),
            service: service.to_string(),
            line: line.to_string(),
        });
    }))
}

/// Runs one job to the end. Never panics on step or executor failures; they
/// become the job's result.
fn run_work(work: JobWork, ctx: &RunCtx) -> JobReport {
    let start = Instant::now();
    let job = work.name.clone();
    let reporter = ctx.reporter.clone();
    let log = |step: Option<usize>, line: &str| {
        reporter.report(RunEvent::Log {
            job: job.clone(),
            step,
            line: line.to_string(),
        })
    };
    reporter.report(RunEvent::JobStarted {
        job: job.clone(),
        executor: work.executor.name().to_string(),
        image: work.image.clone(),
    });
    // The job's watchdog: once it has run for its timeout, it stops the
    // job's running step, and no later step starts.
    let (done, watch) = mpsc::channel::<()>();
    {
        let (flag, executor) = (work.timed_out.clone(), work.executor.clone());
        let (container, timeout) = (container_name(ctx, &job, work.attempt), work.timeout);
        let (reporter, name, why) = (ctx.reporter.clone(), job.clone(), work.timeout_reason());
        thread::spawn(move || {
            if watch.recv_timeout(timeout) == Err(mpsc::RecvTimeoutError::Timeout) {
                flag.store(true, Ordering::SeqCst);
                reporter.report(RunEvent::Log {
                    job: name,
                    step: None,
                    line: format!("kiln: {why}: stopping it"),
                });
                executor.interrupt(&container);
            }
        });
    }
    let (mut code, mut reason, steps) = match execute(&work, ctx, &log) {
        Ok((code, reason, steps)) => (code, reason, steps),
        // Cancelling removes the job's container, which can make starting
        // it fail: that is the cancel, not a setup error.
        Err(reason) if let Some(why) = work.cancelled(ctx) => (
            Some(ReasonCode::Cancelled),
            format!("{why} ({reason})"),
            Vec::new(),
        ),
        Err(reason) => (Some(ReasonCode::Setup), reason, Vec::new()),
    };
    drop(done);
    // Stopped by its watchdog (and not cancelled first): it timed out.
    if code == Some(ReasonCode::Cancelled)
        && work.timed_out.load(Ordering::SeqCst)
        && !ctx.opts.cancel.load(Ordering::SeqCst)
    {
        code = Some(ReasonCode::Timeout);
        reason = work.timeout_reason();
    }
    let result = code.map_or(JobResult::Success, ReasonCode::result);
    let mut report = JobReport {
        name: job.clone(),
        result,
        code,
        reason: reason.clone(),
        allowed: false,
        attempts: work.retried + 1,
        duration: Duration::ZERO,
        steps,
    };
    report.allowed = report
        .cause()
        .is_some_and(|c| kiln_pipeline::failure::allowed(work.allow.as_ref(), c));
    let workspace = ctx.dir.join("work").join(kiln_pipeline::path_name(&job));
    if !ctx.opts.keep_workspaces {
        let _ = fs::remove_dir_all(&workspace);
    }
    report.duration = start.elapsed();
    reporter.report(RunEvent::JobFinished {
        job,
        result,
        reason,
        allowed: report.allowed,
        duration: report.duration,
    });
    report
}

/// How a job ended (`None`: it succeeded), why, and its steps.
type Executed = (Option<ReasonCode>, String, Vec<StepReport>);

/// Sends a line of a job's output: for a step (1-based) or the setup.
type Log<'a> = &'a dyn Fn(Option<usize>, &str);

fn execute(work: &JobWork, ctx: &RunCtx, log: Log<'_>) -> Result<Executed, String> {
    let job = &work.name;
    let path = kiln_pipeline::path_name(job);
    let workspace = ctx.dir.join("work").join(&path);
    let _ = fs::remove_dir_all(&workspace);
    fs::create_dir_all(&workspace).map_err(|e| format!("workspace: {e}"))?;
    ctx.opts
        .source
        .copy_to(&workspace)
        .map_err(|e| format!("copying the source into the workspace: {e}"))?;

    // Outputs of needed jobs, and their hash for step cache keys.
    let mut upstream = Sha256::new();
    let mut received = Vec::new();
    for need in &work.needs {
        let outputs = match ctx.storage.outputs(need) {
            Ok(outputs) => outputs,
            Err(e) => {
                let reason = format!("fetching the outputs of {need}: {e}");
                return Ok((Some(ReasonCode::Storage), reason, Vec::new()));
            }
        };
        if let Some(dir) = outputs.filter(|d| d.is_dir()) {
            received.push((need.as_str(), dir));
        }
    }
    if let Some(conflict) = output_conflict(&received)? {
        return Ok((Some(ReasonCode::OutputConflict), conflict, Vec::new()));
    }
    for (need, dir) in &received {
        files::copy_entry(dir, &workspace).map_err(|e| format!("outputs of {need}: {e}"))?;
        upstream.update(format!("needs {need}\n"));
        files::hash_tree(dir, &mut upstream).map_err(|e| format!("outputs of {need}: {e}"))?;
    }
    let upstream = upstream.finalize();

    let mut logs = ctx.dir.join("logs").join(&path);
    if work.retried > 0 {
        logs = logs.join(format!("attempt-{}", work.retried + 1));
    }
    fs::create_dir_all(&logs).map_err(|e| format!("logs: {e}"))?;
    let spec = JobSpec {
        name: container_name(ctx, job, work.attempt),
        image: work.image.clone(),
        workspace: workspace.clone(),
        git_dir: ctx.opts.source.git_dir.clone(),
        docker: work.docker,
        services: work.services.clone(),
        service_log: service_log(ctx, job, &logs),
    };
    let mut setup_log = fs::File::create(logs.join("00-setup.log")).ok();
    let mut setup = |line: &str| {
        if let Some(f) = setup_log.as_mut() {
            let _ = writeln!(f, "{line}");
        }
        log(None, line);
    };
    let mut env = work
        .executor
        .start(&spec, &mut setup)
        .map_err(|e| e.to_string())?;
    for s in &work.services {
        ctx.reporter.report(RunEvent::ServiceReady {
            job: job.clone(),
            service: s.name.clone(),
            image: s.image.clone(),
        });
    }
    let mut deps = if ctx.opts.use_cache {
        let identity = env.identity().to_string();
        deps::DepCaches::prepare(
            &work.caches,
            job,
            &identity,
            &work.env,
            env.as_mut(),
            &workspace,
            &mut setup,
        )
    } else {
        deps::DepCaches::default()
    };

    let mut reports = Vec::new();
    let mut failed: Option<(String, ReasonCode)> = None;
    for (i, step) in work.steps.iter().enumerate() {
        let index = i + 1;
        let start = Instant::now();
        let outcome = if work.cancelled(ctx).is_some() {
            StepOutcome::Cancelled
        } else if let Some((f, _)) = &failed {
            StepOutcome::Skipped(format!("{f} failed"))
        } else if let Err(outcome) = &step.gate {
            outcome.clone()
        } else {
            ctx.reporter.report(RunEvent::StepStarted {
                job: job.clone(),
                index,
                name: step.name.clone(),
            });
            run_step(
                work,
                step,
                index,
                env.as_mut(),
                &workspace,
                &logs,
                &upstream,
                &mut deps,
                ctx,
                log,
            )
        };
        let duration = start.elapsed();
        if !work.services.is_empty() {
            for exit in env.service_exits() {
                log(
                    Some(index),
                    &format!("kiln: service {} exited with code {}", exit.name, exit.code),
                );
                ctx.reporter.report(RunEvent::ServiceExited {
                    job: job.clone(),
                    service: exit.name,
                    code: exit.code,
                });
            }
        }
        let cause = match &outcome {
            StepOutcome::Failure(code) => Some(Cause::Failure(Some(*code))),
            StepOutcome::Error(_) => Some(Cause::Failure(None)),
            StepOutcome::TimedOut => Some(Cause::TimedOut),
            _ => None,
        };
        let allowed =
            cause.is_some_and(|c| kiln_pipeline::failure::allowed(step.allow.as_ref(), c));
        if let Some(cause) = cause.filter(|_| !allowed && failed.is_none()) {
            // A step whose `if:` or env couldn't be evaluated never ran.
            let code = if step.gate.is_err() {
                ReasonCode::Expression
            } else if cause == Cause::TimedOut {
                ReasonCode::Timeout
            } else {
                ReasonCode::Script
            };
            failed = Some((format!("step {index} ({})", step.name), code));
            // Only a failure that ends the job: not one a retry or
            // allow_failure takes care of.
            if let Some(f) = &work.fail_fast
                && work.final_failure(cause)
            {
                f.fail(job, ctx.reporter.as_ref());
            }
        }
        if allowed {
            log(
                Some(index),
                "kiln: the step failed, which allow_failure allows: going on",
            );
        }
        ctx.reporter.report(RunEvent::StepFinished {
            job: job.clone(),
            index,
            name: step.name.clone(),
            outcome: outcome.clone(),
            allowed,
            duration,
        });
        reports.push(StepReport {
            name: step.name.clone(),
            outcome,
            allowed,
            duration,
        });
    }
    let cancelled = reports.iter().any(|s| s.outcome == StepOutcome::Cancelled);
    if failed.is_none() && !cancelled {
        deps.save(
            ctx.storage.as_ref(),
            env.as_mut(),
            &workspace,
            &ctx.dir.join("stage"),
            &mut setup,
        );
    }
    env.finish();

    if cancelled {
        let why = work
            .cancelled(ctx)
            .unwrap_or_else(|| "the run was cancelled".into());
        return Ok((Some(ReasonCode::Cancelled), why, reports));
    }
    if let Some((f, code)) = failed {
        let detail = reports
            .iter()
            .filter(|s| !s.allowed)
            .find_map(|s| match &s.outcome {
                StepOutcome::Failure(code) => Some(format!(" failed with exit code {code}")),
                StepOutcome::Error(e) => Some(format!(" failed: {e}")),
                StepOutcome::TimedOut => Some(" ran out of time".into()),
                _ => None,
            })
            .unwrap_or_else(|| " failed".into());
        return Ok((Some(code), format!("{f}{detail}"), reports));
    }

    // Collect outputs for the jobs that need this one.
    let ran: Vec<(usize, &StepWork)> = work
        .steps
        .iter()
        .enumerate()
        .filter(|(_, s)| s.gate.is_ok() && !s.outputs.is_empty())
        .collect();
    if ran.is_empty() {
        return Ok((None, String::new(), reports));
    }
    let staged = ctx.dir.join("stage").join(format!("{path}-outputs"));
    let _ = fs::remove_dir_all(&staged);
    fs::create_dir_all(&staged).map_err(|e| format!("outputs: {e}"))?;
    for (i, step) in ran {
        if let Err(missing) = stage_outputs(&step.outputs, &workspace, &staged)? {
            let msg = format!(
                "step {} ({}) declares output {missing:?}, but it doesn't exist",
                i + 1,
                step.name
            );
            let _ = fs::remove_dir_all(&staged);
            return Ok((Some(ReasonCode::MissingOutput), msg, reports));
        }
    }
    let stored = ctx.storage.put_outputs(job, &staged);
    let _ = fs::remove_dir_all(&staged);
    match stored {
        Ok(()) => Ok((None, String::new(), reports)),
        Err(e) => {
            let reason = format!("storing outputs: {e}");
            Ok((Some(ReasonCode::Storage), reason, reports))
        }
    }
}

/// The first path two needed jobs both put in the workspace with different
/// contents, described for people, or a file one puts where another has a
/// directory. The same file from both is fine.
fn output_conflict(received: &[(&str, PathBuf)]) -> Result<Option<String>, String> {
    // One job's outputs can't conflict with themselves.
    if received.len() < 2 {
        return Ok(None);
    }
    let mut seen: HashMap<PathBuf, (&str, Vec<u8>)> = HashMap::new();
    for (need, dir) in received {
        let paths = files::walk(dir).map_err(|e| format!("outputs of {need}: {e}"))?;
        for rel in paths {
            // Streamed: outputs can be far larger than memory.
            let mut h = Sha256::new();
            files::hash_file(&dir.join(&rel), &mut h)
                .map_err(|e| format!("outputs of {need}: {e}"))?;
            let content = h.finalize().to_vec();
            if let Some((other, theirs)) = seen.get(&rel) {
                if *theirs != content && other != need {
                    return Ok(Some(format!(
                        "{other} and {need} both output {}, with different contents",
                        rel.display()
                    )));
                }
                continue;
            }
            seen.insert(rel, (need, content));
        }
    }
    // A file of one where another has a directory.
    for (rel, (need, _)) in &seen {
        for ancestor in rel.ancestors().skip(1) {
            if let Some((other, _)) = seen.get(ancestor).filter(|(o, _)| o != need) {
                return Ok(Some(format!(
                    "{other} outputs the file {} and {need} the directory",
                    ancestor.display()
                )));
            }
        }
    }
    Ok(None)
}

/// Copies declared outputs from the workspace into `staged`, at the same
/// relative paths. `Ok(Err(path))` names a declared output that doesn't
/// exist.
fn stage_outputs(
    outputs: &[String],
    workspace: &Path,
    staged: &Path,
) -> Result<Result<(), String>, String> {
    for o in outputs {
        let rel = files::relative(o)?;
        let src = workspace.join(&rel);
        if src.symlink_metadata().is_err() {
            return Ok(Err(o.clone()));
        }
        files::copy_entry(&src, &staged.join(&rel)).map_err(|e| format!("output {o}: {e}"))?;
    }
    Ok(Ok(()))
}

#[allow(clippy::too_many_arguments)]
fn run_step(
    work: &JobWork,
    step: &StepWork,
    index: usize,
    env: &mut dyn kiln_executor::JobEnv,
    workspace: &Path,
    logs: &Path,
    upstream: &[u8],
    deps: &mut deps::DepCaches,
    ctx: &RunCtx,
    log: Log<'_>,
) -> StepOutcome {
    let mut user_env: Vec<(String, String)> = work.env.clone();
    for (k, v) in &step.env {
        user_env.retain(|(ek, _)| ek != k);
        user_env.push((k.clone(), v.clone()));
    }

    let key = match (&step.cache_inputs, ctx.opts.use_cache) {
        (Some(inputs), true) => {
            // Services are part of what the step ran against.
            let identity = match env.services_identity() {
                "" => env.identity().to_string(),
                services => format!("{}\n{services}", env.identity()),
            };
            match cache_key(&identity, step, &user_env, inputs, upstream, workspace) {
                Ok(k) => Some(k),
                Err(e) => return StepOutcome::Error(format!("step cache: {e}")),
            }
        }
        _ => None,
    };
    if let Some(k) = &key {
        match ctx.storage.cache_get(k) {
            Ok(Some(outputs)) => {
                if outputs.is_dir() && files::copy_entry(&outputs, workspace).is_err() {
                    return StepOutcome::Error("restoring cached outputs failed".into());
                }
                log(
                    Some(index),
                    &format!("cache hit {}: skipped, outputs restored", &k[..12]),
                );
                return StepOutcome::Cached;
            }
            Ok(None) => {}
            // A cache that can't be read only costs time: run the step.
            Err(e) => log(Some(index), &format!("step cache unavailable: {e}")),
        }
    }

    // Dependency caches only matter to a step that runs.
    deps.restore(ctx.storage.as_ref(), env, workspace, &mut |line| {
        log(Some(index), line)
    });
    let mut file = fs::File::create(logs.join(format!("{index:02}.log"))).ok();
    // A grant's git config, with the git config already there, goes out of
    // band: it carries a token.
    let mut secret_env = Vec::new();
    let mut git_config = step.git_config.clone();
    if let (false, Some(ca)) = (git_config.is_empty(), &ctx.opts.server_ca) {
        let path = if env.can_copy() {
            // copy_in puts the file into that directory, under its name.
            if let Err(e) = env.copy_in(&ca.file, SERVER_CA_IN_CONTAINER) {
                return StepOutcome::Error(format!("the server's CA: {e}"));
            }
            let name = ca
                .file
                .file_name()
                .map_or_else(|| "ca.pem".into(), |n| n.to_string_lossy().into_owned());
            format!("{SERVER_CA_IN_CONTAINER}/{name}")
        } else {
            ca.file.to_string_lossy().into_owned()
        };
        git_config.push((
            format!("http.{}/.sslCAInfo", ca.url.trim_end_matches('/')),
            path,
        ));
    }
    if !git_config.is_empty() {
        let (git, rest): (Vec<_>, Vec<_>) = user_env
            .into_iter()
            .partition(|(k, _)| k.starts_with("GIT_CONFIG_"));
        user_env = rest;
        secret_env = git;
        add_git_config(&mut secret_env, &git_config);
    }
    let spec = StepSpec {
        script: step.script.clone(),
        dir: step.dir.clone(),
        env: user_env,
        secret_env,
        timeout: step.timeout,
        grace: ctx.opts.stop_grace,
    };
    let exit = match env.run(&spec, &mut |line| {
        if let Some(f) = file.as_mut() {
            let _ = writeln!(f, "{line}");
        }
        log(Some(index), line);
    }) {
        Ok(exit) => exit,
        Err(e) => return StepOutcome::Error(e.to_string()),
    };
    if exit.timed_out {
        return StepOutcome::TimedOut;
    }
    let code = exit.code;
    if code != 0 {
        return if work.cancelled(ctx).is_some() {
            StepOutcome::Cancelled
        } else {
            StepOutcome::Failure(code)
        };
    }
    if let Some(k) = key {
        store_cache(ctx, &k, step, workspace);
    }
    StepOutcome::Success
}

/// The step cache key: what runs it (image ID or host), the script, `dir`,
/// the user's env (not Kiln's per-run variables), declared outputs, the
/// contents of the declared inputs, and the outputs received from needed jobs.
fn cache_key(
    identity: &str,
    step: &StepWork,
    env: &[(String, String)],
    inputs: &[String],
    upstream: &[u8],
    workspace: &Path,
) -> Result<String, String> {
    let mut h = Sha256::new();
    h.update(format!(
        "kiln step cache v1\n{identity}\n{}\n{}\n",
        step.dir, step.script
    ));
    let mut env: Vec<&(String, String)> = env
        .iter()
        .filter(|(k, _)| {
            k != "CI"
                && !kiln_pipeline::BUILTIN_ENV.contains(&k.as_str())
                && !k.starts_with("GIT_CONFIG")
        })
        .collect();
    env.sort();
    for (k, v) in env {
        h.update(format!("env {k}={v}\n"));
    }
    for o in &step.outputs {
        h.update(format!("output {o}\n"));
    }
    Inputs::new(inputs)?
        .hash(workspace, &mut h)
        .map_err(|e| e.to_string())?;
    h.update(upstream);
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// Stores a successful step's outputs under its key. Best effort: a failure
/// only means the next run runs the step again.
fn store_cache(ctx: &RunCtx, key: &str, step: &StepWork, workspace: &Path) {
    let staged = ctx
        .dir
        .join("stage")
        .join(format!("{key}-{:?}", thread::current().id()));
    let _ = fs::remove_dir_all(&staged);
    if fs::create_dir_all(&staged).is_ok()
        && matches!(stage_outputs(&step.outputs, workspace, &staged), Ok(Ok(())))
    {
        let _ = ctx.storage.cache_put(key, &staged);
    }
    let _ = fs::remove_dir_all(&staged);
}

/// A sortable, unique run ID: `<unix seconds>-<pid>-<counter>`.
fn run_id() -> String {
    use std::sync::atomic::AtomicUsize;
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    format!(
        "{secs}-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::SeqCst)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn git_config_is_added_after_whats_there() {
        let mut env = vec![
            ("GIT_CONFIG_COUNT".to_string(), "1".to_string()),
            ("GIT_CONFIG_KEY_0".into(), "safe.directory".into()),
            ("GIT_CONFIG_VALUE_0".into(), "*".into()),
        ];
        add_git_config(&mut env, &[("a.b".into(), "c".into())]);
        assert_eq!(
            env,
            [
                ("GIT_CONFIG_KEY_0".to_string(), "safe.directory".to_string()),
                ("GIT_CONFIG_VALUE_0".into(), "*".into()),
                ("GIT_CONFIG_KEY_1".into(), "a.b".into()),
                ("GIT_CONFIG_VALUE_1".into(), "c".into()),
                ("GIT_CONFIG_COUNT".into(), "2".into()),
            ]
        );
        let mut none = vec![];
        add_git_config(&mut none, &[("x".into(), "y".into())]);
        assert_eq!(
            none.last().unwrap(),
            &("GIT_CONFIG_COUNT".into(), "1".into())
        );
    }

    #[test]
    fn placement_rules() {
        let labels = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(
            matches!(placement(&labels(&[]), "alpine", "d"), Ok(Placement::Docker(i)) if i == "alpine")
        );
        assert!(
            matches!(placement(&labels(&["linux"]), "", "d"), Ok(Placement::Docker(i)) if i == "d")
        );
        let host = Host::os_label();
        if host == "linux" {
            assert!(
                placement(&labels(&["macos"]), "", "d")
                    .unwrap_err()
                    .contains("can't run on this linux machine")
            );
        } else {
            assert!(matches!(
                placement(&labels(&[host]), "", "d"),
                Ok(Placement::Host)
            ));
        }
    }
}
