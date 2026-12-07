//! Runs pipelines (design/execution.md).
//!
//! The engine schedules a compiled pipeline's jobs as a DAG, decides with real
//! job results whether each job runs, prepares an isolated workspace per job,
//! passes files to the jobs that need them, skips steps whose cache key is
//! already stored, and reports everything as [`RunEvent`]s. `hod local run` uses
//! [`run`] locally; the runner runs one job at a time with [`run_job`]
//! (ADR-0010). Outputs and the step cache go through [`Storage`].

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use hod_executor::{Docker, Executor, Host, ServiceSpec};
use hod_pipeline::{Pipeline, ir};

mod beneath;
mod component;
mod dep_caches;
mod files;
mod guard;
mod identity;
mod job;
mod log_file;
mod matrix;
mod order;
mod services;
mod storage;

pub use files::{Inputs, Source, copy_entry, walk};
/// How a job ended. The engine reports the same six results as the server;
/// [`JobResult::cel`] gives the four that `jobs.<name>.result` has in CEL,
/// and that `hod local run` and the runner protocol use.
pub use hod_api::JobResult;
pub use hod_api::ReasonCode;
pub use hod_executor::{MASK, MIN_VALUE, MaskStream, Masker, unmaskable};
pub use hod_pipeline::failure::Cause;
pub use identity::{Identities, Token, UNKNOWN_EXPIRY_REFRESH};
pub use storage::{
    CACHE_KEEP, CACHE_MAX_BYTES, LocalStorage, Storage, StorageError, StorageErrorKind,
    prune_caches,
};

use job::{prepare, run_work};
use matrix::FailFast;

/// How a step ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StepOutcome {
    /// Exited 0.
    Success,
    /// Its cache key was stored: it didn't run and its files were restored.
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
        /// A message from Hod itself, not a program's output.
        hod: bool,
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
        /// It failed after the kernel's OOM killer killed processes of the
        /// job: what it killed, where and why (`JobEnv::oom_kills`).
        oom: Option<String>,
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
    /// When it started, by the clock: a guard's report is matched to the
    /// steps by time.
    pub started: std::time::SystemTime,
    /// It failed after the kernel's OOM killer killed processes of the job:
    /// what it killed, where and why.
    pub oom: Option<String>,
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
    /// The values its steps wrote to their `outputs:`, by name: only when it
    /// succeeded.
    pub outputs: BTreeMap<String, ir::OutputValue>,
    /// What its gateway guard saw, if it had one (in its last attempt).
    pub guard: Option<ir::GuardReport>,
}

impl JobReport {
    /// What `jobs.<name>.result` reads: an allowed failure is a success.
    pub fn cel(&self) -> &'static str {
        self.result.cel_allowed(self.allowed)
    }

    /// Why it didn't succeed, as the failure rules see it (`None` when it
    /// did, or was skipped or cancelled, or ended with a code neither
    /// `retry:` nor `allow_failure:` takes, such as a bad output: it would
    /// end the same way again, [`ReasonCode::retried`]).
    pub fn cause(&self) -> Option<Cause> {
        if self.code.is_some_and(|c| !c.retried()) {
            return None;
        }
        match self.result {
            JobResult::Failure => {
                let code = self.steps.iter().find_map(|s| match s.outcome {
                    StepOutcome::Failure(code) if !s.allowed => Some(code),
                    _ => None,
                });
                Some(if self.code == Some(ReasonCode::Oom) {
                    Cause::Oom(code)
                } else {
                    Cause::Failure(code)
                })
            }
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
    /// Run directory: `logs/<job>/<NN>.log`, `files/<job>/`.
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
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The request names a job the pipeline doesn't have.
    #[error("{0}")]
    NoJob(String),
    /// The pipeline's `vars:` don't evaluate.
    #[error("vars: {0}")]
    Vars(hod_pipeline::EvalError),
    /// A directory of the run couldn't be made.
    #[error("{}", path.display())]
    Dir {
        /// The directory.
        path: PathBuf,
        /// Why.
        #[source]
        source: io::Error,
    },
    /// The source couldn't be copied for the run's jobs to start from.
    #[error("copying the source")]
    Source(#[source] io::Error),
}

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
    /// Secret values by name. A step gets those its `secrets:` grant, as
    /// files and the variables they map to, never in its cache key; a
    /// granted name that isn't here fails the job before it starts. Every
    /// value a job is granted is masked in all of its output.
    pub secrets: BTreeMap<String, secrecy::SecretString>,
    /// The names in `secrets` sealed to published components
    /// (design/components.md, section 8): a step granted one runs with
    /// only Hod's own variables, its inputs and its grants, none of the
    /// job's `env:` or what earlier components exported, and its image's
    /// own PATH. The server checks it runs such a component in a container
    /// of its own.
    pub sealed: BTreeSet<String>,
    /// Where OIDC tokens for steps granted `identity:` come from: the
    /// server, through a runner's supervisor, or `hod local run --identity`.
    /// `None`: a step that is granted identity fails its job before it
    /// starts.
    pub identities: Option<Arc<dyn Identities>>,
    /// Variables of this process that host steps must not inherit: where
    /// `hod local run --secret NAME=env:VAR` read its values. Containers never
    /// inherit this process's environment.
    pub hide_env: Vec<String>,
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
    /// Published components' files, unpacked, by manifest digest: fetched
    /// before the run (design/components.md, section 8).
    pub published: BTreeMap<String, PathBuf>,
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
const SERVER_CA_IN_CONTAINER: &str = "/tmp/hod-server-ca";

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
            secrets: BTreeMap::new(),
            sealed: BTreeSet::new(),
            identities: None,
            hide_env: Vec::new(),
            server_ca: None,
            job_timeout: JOB_TIMEOUT,
            max_job_timeout: None,
            stop_grace: Duration::from_secs(10),
            published: BTreeMap::new(),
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
        .filter(|l| hod_pipeline::HOST_OS_LABELS.contains(l))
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
    /// Hod's own variables, then the job's `env:`.
    env: Vec<(String, String)>,
    /// Hod's own variables only: all a step granted a sealed secret gets
    /// of the job's environment.
    hod_env: Vec<(String, String)>,
    steps: Vec<StepWork>,
    caches: Vec<ir::DependencyCache>,
    /// `fresh: true`: it uses no cache, whatever [`Options::use_cache`] says.
    fresh: bool,
    /// Its attempt, from 1 ([`RunCtx::attempt`], plus the retries `hod local run`
    /// made).
    attempt: u32,
    /// Retries `hod local run` made of it so far (logs go in `attempt-N/`).
    retried: u32,
    /// How long it may run: its `timeout:`, or [`Options::job_timeout`].
    timeout: Duration,
    /// Set by its watchdog once it ran out of time.
    timed_out: Arc<AtomicBool>,
    /// Set once its posts start: they run beyond the job's timeout, so its
    /// watchdog no longer stops anything.
    posting: Arc<AtomicBool>,
    /// Its `retry:` rules, and the attempts each has added in this run.
    retry: Vec<ir::RetryRule>,
    retry_used: Vec<u32>,
    /// Its `allow_failure:`.
    allow: Option<ir::AllowFailure>,
    /// Masks the values of every secret its steps are granted.
    masker: Masker,
    /// Evaluates its steps' `if:` and env as they're reached.
    eval: hod_pipeline::StepEval,
    /// Some step's component has a `post:`: a timeout or `fail_fast` stops
    /// only the running step, so the posts can still run.
    has_posts: bool,
    /// Its gateway guard (`guards:`), if it has one.
    guard: Option<guard::GuardWork>,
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
            hod_pipeline::failure::duration_text(
                u64::try_from(self.timeout.as_millis()).unwrap_or(u64::MAX)
            )
        )
    }

    /// Whether a failure that ends the job with `cause` is final: no
    /// `retry:` rule runs it again and `allow_failure:` doesn't allow it.
    /// Only then does it trigger `fail_fast`.
    fn final_failure(&self, cause: Cause) -> bool {
        hod_pipeline::failure::retry_rule(&self.retry, cause, &self.retry_used).is_none()
            && !hod_pipeline::failure::allowed(self.allow.as_ref(), cause)
    }
}

struct StepWork {
    /// Its `id:`, or empty.
    id: String,
    name: String,
    script: String,
    dir: String,
    /// Its `if:`, evaluated when the step is reached.
    condition: Option<ir::Expr>,
    /// Its env templates, sorted by name, rendered when the step is reached.
    env: Vec<(String, ir::Template)>,
    /// The component it runs (`uses:`), if any, and its inputs' templates
    /// (`with:`) with their types, sorted by name.
    component: Option<ir::Component>,
    with: Vec<(String, String, ir::Template)>,
    cache_inputs: Option<Vec<String>>,
    files: Vec<String>,
    /// Its `outputs:`, as (name, type).
    outputs: Vec<(String, String)>,
    /// Extra git config for this step alone ([`Options::step_git_config`]).
    git_config: Vec<(String, String)>,
    /// The secrets it is granted, with their values ([`Options::secrets`]),
    /// each under the name the step sees it by: a grant's `as:`, or a
    /// template's name for it.
    secrets: Vec<hod_executor::SecretFile>,
    /// The server's names for `secrets`, in the same order: what seals and
    /// exported files are keyed on.
    secret_names: Vec<String>,
    /// The OIDC identities it is granted ([`Options::identities`]).
    identities: Vec<ir::StepIdentity>,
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
    /// The run's attempt, from 1 (`HOD_RUN_ATTEMPT`).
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
            outputs: BTreeMap::new(),
            guard: None,
        }
    }
}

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
    /// the order their files are laid into the workspace
    /// ([`Pipeline::concrete_needs`]).
    pub needs: &'a [String],
    /// The run's ID (`HOD_RUN_ID`).
    pub run_id: &'a str,
    /// The attempt, from 1. A runner retries a job whose runner was lost,
    /// maybe on the same machine as the earlier attempt.
    pub attempt: u32,
    /// The run's attempt, from 1: a rerun of a run's failed jobs is its next
    /// attempt (`HOD_RUN_ATTEMPT`).
    pub run_attempt: u32,
    /// A directory for the job's workspace and logs.
    pub run_dir: &'a Path,
    /// How to run. `state_dir`, `parallelism` and `only` are not used.
    pub opts: &'a Options,
}

/// Runs one job to the end, getting the files of the jobs it needs from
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
        .ok_or_else(|| Error::NoJob(format!("no job {:?}", req.job)))?;
    let vars = req.pipeline.eval_vars(req.event).map_err(Error::Vars)?;
    fs::create_dir_all(req.run_dir).map_err(|source| Error::Dir {
        path: req.run_dir.to_path_buf(),
        source,
    })?;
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
    let vars = pipeline.eval_vars(event).map_err(Error::Vars)?;
    let id = run_id();
    let dir = opts.state_dir.join("runs").join(&id);
    fs::create_dir_all(&dir).map_err(|source| Error::Dir {
        path: dir.clone(),
        source,
    })?;
    // Jobs start from a copy of the source taken now, not from the live
    // working tree (design/execution.md, workspaces).
    let (source, warning) = opts.source.snapshot(&dir).map_err(Error::Source)?;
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

    let mut schedule = order::Schedule::new(pipeline, event, &vars, &selected, ctx);
    schedule.run();
    if !opts.keep_workspaces {
        let _ = fs::remove_dir_all(dir.join("source"));
        let _ = fs::remove_dir_all(dir.join("git"));
    }
    Ok(RunReport {
        id,
        dir,
        jobs: schedule.done,
    })
}

/// The names of the secrets that the jobs a run selects
/// ([`Options::only`]) are granted, for `event`: what
/// [`Options::secrets`] needs. A job or step whose `if:` is already false
/// for the event doesn't need its secrets; one whose `if:` depends on
/// other jobs' results might, so it counts.
pub fn granted_secrets(
    pipeline: &Pipeline,
    event: &ir::Event,
    only: Option<&[String]>,
) -> Result<std::collections::BTreeSet<String>, Error> {
    granted(pipeline, event, only, |step| {
        step.secrets.iter().map(|g| g.name.clone()).collect()
    })
}

/// The names of the OIDC identity grants those jobs' steps have, decided
/// the same way: what `hod local run --identity` must name.
pub fn granted_identities(
    pipeline: &Pipeline,
    event: &ir::Event,
    only: Option<&[String]>,
) -> Result<std::collections::BTreeSet<String>, Error> {
    granted(pipeline, event, only, |step| {
        step.identities.iter().map(|g| g.name.clone()).collect()
    })
}

fn granted(
    pipeline: &Pipeline,
    event: &ir::Event,
    only: Option<&[String]>,
    names: impl Fn(&ir::Step) -> Vec<String>,
) -> Result<std::collections::BTreeSet<String>, Error> {
    let selected = select(&pipeline.ir.jobs, only)?;
    let vars = pipeline.eval_vars(event).ok();
    let skipped = |job: &ir::Job, x: Option<&ir::Expr>| {
        vars.as_ref().is_some_and(|vars| {
            let ctx = pipeline.context(Some(job), event, vars, None);
            matches!(pipeline.condition(x, &ctx), Ok(hod_pipeline::Tri::False))
        })
    };
    let mut out = std::collections::BTreeSet::new();
    for job in pipeline
        .ir
        .jobs
        .iter()
        .filter(|j| selected.contains(&j.name))
    {
        if skipped(job, job.condition.as_option()) {
            continue;
        }
        for step in &job.steps {
            let granted = names(step);
            if !granted.is_empty() && !skipped(job, step.condition.as_option()) {
                out.extend(granted);
            }
        }
    }
    Ok(out)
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
                .filter(|j| hod_pipeline::job_key(j) == name)
                .collect(),
        };
        if matching.is_empty() {
            let mut keys: Vec<&str> = jobs.iter().map(hod_pipeline::job_key).collect();
            keys.dedup();
            return Err(Error::NoJob(format!(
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

/// The name of a job's container (and its sidecar, network and volumes).
fn container_name(ctx: &RunCtx, job: &str, attempt: u32) -> String {
    let job = hod_pipeline::path_name(job);
    if attempt > 1 {
        format!("hod-{}-{job}-{attempt}", ctx.id)
    } else {
        format!("hod-{}-{job}", ctx.id)
    }
}

/// Deletes all but the newest `keep` run directories in `state_dir/runs`.
/// Of those kept, the host secrets and OIDC tokens of runs whose process is
/// gone go too: a `hod local run` killed during a step that had them leaves
/// their files behind.
pub fn prune_runs(state_dir: &Path, keep: usize) {
    let Ok(entries) = fs::read_dir(state_dir.join("runs")) else {
        return;
    };
    // By run ID: `<unix seconds>-<pid>-<counter>` ([`run_id`]).
    let mut runs: Vec<(u64, i32, PathBuf)> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name();
            let mut parts = name.to_str()?.split('-');
            let secs = parts.next()?.parse().ok()?;
            let pid = parts.next()?.parse().ok()?;
            Some((secs, pid, e.path()))
        })
        .collect();
    runs.sort();
    let excess = runs.len().saturating_sub(keep);
    let own = i32::try_from(std::process::id()).unwrap_or(0);
    for (i, (_, pid, dir)) in runs.into_iter().enumerate() {
        if i < excess {
            let _ = fs::remove_dir_all(dir);
        } else if pid != own && !hod_executor::process_alive(pid) {
            let _ = fs::remove_dir_all(dir.join("secrets"));
            let _ = fs::remove_dir_all(dir.join("identity"));
        }
    }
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

    #[cfg(unix)]
    #[test]
    fn pruning_removes_secrets_only_of_runs_whose_process_is_gone() {
        let state = std::env::temp_dir().join(format!("hod-prune-{}", std::process::id()));
        let _ = fs::remove_dir_all(&state);
        // A pid above any system's pid_max (Linux's is at most 2^22), so no
        // process has it: a freed pid could be reused by a parallel test.
        let dead = i32::MAX;
        let own = std::process::id();
        let alive = 1; // init
        let runs = [
            format!("100-{dead}-0"),
            format!("101-{own}-0"),
            format!("102-{alive}-0"),
        ];
        for run in &runs {
            fs::create_dir_all(state.join("runs").join(run).join("secrets/job")).unwrap();
            fs::create_dir_all(state.join("runs").join(run).join("identity/job")).unwrap();
        }
        prune_runs(&state, 10);
        let has_secrets = |run: &str| state.join("runs").join(run).join("secrets").exists();
        assert!(!has_secrets(&runs[0]), "a dead run's secrets go");
        assert!(
            !state.join("runs").join(&runs[0]).join("identity").exists(),
            "and its tokens"
        );
        assert!(
            state.join("runs").join(&runs[0]).exists(),
            "the run itself stays"
        );
        assert!(has_secrets(&runs[1]), "this process's own run");
        assert!(has_secrets(&runs[2]), "a live process's run");
        // Past `keep`, the oldest runs go entirely.
        prune_runs(&state, 1);
        assert!(!state.join("runs").join(&runs[0]).exists());
        assert!(!state.join("runs").join(&runs[1]).exists());
        assert!(has_secrets(&runs[2]));
        let _ = fs::remove_dir_all(&state);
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
