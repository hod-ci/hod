//! `hod-runner job`: runs one job in its own process, for the runner
//! supervisor (ADR-0010, design/runner-protocol.md section 10). The job
//! is read from stdin, events and storage requests go to stdout, and replies
//! come back on stdin. The process makes no network calls and holds no
//! credential of the runner's or the job's: the supervisor checks out the
//! source and moves blobs. It holds the values of the secrets the server
//! released to the job (design/secrets.md, section 5), and gives each
//! step only what it is granted.

use anyhow::Context as _;
use hod_runner_proto::hod::runner::v1 as rp;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::{self, Stdout};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use hod_engine::{
    JobRequest, Options, ReasonCode, Reporter, RunEvent, Source, StepOutcome, Storage, StorageError,
};
use hod_executor::Docker;
use hod_pipeline::{Pipeline, ir};
use hod_runner_proto::hod::runner::internal::v1 as pipe;
use pipe::__buffa::oneof::{storage_request, supervisor_message};
use rp::__buffa::oneof::log_chunk;

use super::pipe::{Pipe, Reply, read_frame};
use crate::Result;

type Out = Pipe<Stdout>;

/// The outcome a runner reports for a job that ended with `code`: `None`
/// is a success. Codes only the server decides (a skip, a lost runner)
/// never come from a job, and count as the runner's error if they did.
pub(crate) fn outcome(code: Option<ReasonCode>) -> rp::JobOutcome {
    use rp::JobOutcome as O;
    match code {
        None => O::JOB_OUTCOME_SUCCESS,
        Some(ReasonCode::Script) => O::JOB_OUTCOME_SCRIPT,
        Some(ReasonCode::MissingOutput) => O::JOB_OUTCOME_MISSING_OUTPUT,
        Some(ReasonCode::BadOutput) => O::JOB_OUTCOME_BAD_OUTPUT,
        Some(ReasonCode::BadExport) => O::JOB_OUTCOME_BAD_EXPORT,
        Some(ReasonCode::Post) => O::JOB_OUTCOME_POST,
        Some(ReasonCode::OutputConflict) => O::JOB_OUTCOME_OUTPUT_CONFLICT,
        Some(ReasonCode::Secret) => O::JOB_OUTCOME_SECRET,
        Some(ReasonCode::Expression) => O::JOB_OUTCOME_EXPRESSION,
        Some(ReasonCode::Config) => O::JOB_OUTCOME_CONFIG,
        Some(ReasonCode::Setup) => O::JOB_OUTCOME_SETUP,
        Some(ReasonCode::Storage) => O::JOB_OUTCOME_STORAGE,
        Some(ReasonCode::Checkout) => O::JOB_OUTCOME_CHECKOUT,
        Some(ReasonCode::Timeout) => O::JOB_OUTCOME_TIMEOUT,
        Some(ReasonCode::Cancelled | ReasonCode::Superseded) => O::JOB_OUTCOME_CANCELLED,
        Some(
            ReasonCode::RunnerError
            | ReasonCode::RunnerLost
            | ReasonCode::NoRunner
            | ReasonCode::Condition
            | ReasonCode::Dependency
            | ReasonCode::LogLimit,
        ) => O::JOB_OUTCOME_RUNNER_ERROR,
    }
}

/// Runs the job the supervisor sends, then exits. The job's result travels
/// in `JobDone`; the exit code is non-zero only when the pipe itself failed.
pub(crate) fn run() -> Result<ExitCode> {
    // It holds secret values: no core dumps, and no other process of the
    // runner's user may read its memory.
    crate::no_dumps().context("disabling core dumps")?;
    let mut stdin = io::stdin();
    let mut start = match read_frame::<pipe::SupervisorMessage>(&mut stdin)? {
        Some(pipe::SupervisorMessage {
            message: Some(supervisor_message::Message::Start(start)),
            ..
        }) => *start,
        _ => return Err(anyhow::anyhow!("expected a JobStart message on stdin")),
    };
    let out = Arc::new(Pipe::new(io::stdout()));
    if !start.cleanup_scope.is_empty() {
        hod_executor::set_cleanup_scope(&start.cleanup_scope);
    }

    let cancel = Arc::new(AtomicBool::new(false));
    let docker = Docker::new()
        .with_network(Some(start.network.clone()))
        .with_dind_allowed(start.allow_docker)
        .with_dind_image(Some(start.dind_image.clone()));
    // Host steps run in process groups of their own, which the
    // supervisor's SIGKILL of this process's group doesn't reach: this
    // process kills them itself, a tenth of the cancel grace before that.
    let grace = start
        .assignment
        .as_option()
        .map_or(0, |a| a.cancel_grace_ms)
        .max(1000);
    let kill_after = Duration::from_millis(grace) * 9 / 10;
    hod_executor::signals::on_interrupt(cancel.clone(), docker.clone(), false, Some(kill_after))?;
    {
        // Replies arrive on stdin. When the supervisor goes away, the job
        // stops: nobody would receive its results.
        let (out, cancel, docker) = (out.clone(), cancel.clone(), docker.clone());
        std::thread::spawn(move || {
            out.serve_replies(stdin);
            if !cancel.swap(true, Ordering::SeqCst) {
                hod_executor::signals::stop_host_steps(kill_after);
                docker.remove_own_containers();
            }
        });
    }

    let (secrets, sealed) = take_secrets(&mut start);
    let reporter = Arc::new(Events::new(out.clone()));
    let (ended, reason, outputs, guard) = match run_job(
        &start,
        secrets,
        sealed,
        cancel.clone(),
        docker.clone(),
        out.clone(),
        reporter.clone(),
    ) {
        Ok(report) => (
            outcome(report.code),
            report.reason,
            report.outputs.into_iter().collect(),
            report.guard,
        ),
        // The job couldn't be set up: a bad assignment, a broken checkout.
        Err(e) => (
            outcome(Some(ReasonCode::Setup)),
            hod_api::Chain(&*e).to_string(),
            Default::default(),
            None,
        ),
    };
    // A cancelled job's containers are being removed by another thread
    // (signals.rs). Report the end only once they are gone, so the supervisor
    // never deletes a workspace a container still uses.
    if cancel.load(Ordering::SeqCst) {
        docker.remove_own_containers_and_wait(Duration::from_secs(10));
    }
    out.send(
        pipe::JobDone {
            outcome: ended.into(),
            reason,
            last_seq: reporter.last_seq(),
            outputs,
            guard: guard.into(),
            ..Default::default()
        }
        .into(),
    )?;
    Ok(ExitCode::SUCCESS)
}

/// The assignment's secret values, out of the message, which is wiped,
/// and the names of those sealed to published components.
fn take_secrets(
    start: &mut pipe::JobStart,
) -> (BTreeMap<String, secrecy::SecretString>, BTreeSet<String>) {
    use zeroize::Zeroize;
    let Some(a) = start.assignment.as_option_mut() else {
        return Default::default();
    };
    let mut out = BTreeMap::new();
    let mut sealed = BTreeSet::new();
    for mut s in std::mem::take(&mut a.secrets) {
        if s.sealed {
            sealed.insert(s.name.clone());
        }
        out.insert(
            std::mem::take(&mut s.name),
            secrecy::SecretString::from(s.value.as_str()),
        );
        s.value.zeroize();
    }
    (out, sealed)
}

fn run_job(
    start: &pipe::JobStart,
    secrets: BTreeMap<String, secrecy::SecretString>,
    sealed: BTreeSet<String>,
    cancel: Arc<AtomicBool>,
    docker: Docker,
    out: Arc<Out>,
    reporter: Arc<Events>,
) -> Result<hod_engine::JobReport> {
    let a = start
        .assignment
        .as_option()
        .ok_or_else(|| anyhow::anyhow!("JobStart has no assignment"))?;
    let job = a
        .job
        .as_option()
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("the assignment has no job"))?;
    let name = job.name.clone();
    // The pipeline as far as the job sees it: the vars and itself. The
    // server sent the results of what it needs combined by job key.
    let pipeline = Pipeline::from_ir(ir::Pipeline {
        vars: a.vars.clone(),
        jobs: vec![job],
        ..Default::default()
    });
    let event = a.event.as_option().cloned().unwrap_or_default();
    let results: HashMap<String, ir::JobResult> = a
        .job_results
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let needs: Vec<String> = a.needs.iter().map(|n| n.name.clone()).collect();
    let work_dir = PathBuf::from(&start.work_dir);
    let source = Source::from_git(Path::new(&start.source_dir))?;

    let mut opts = Options::new(source, work_dir.join("state"));
    if !start.components_dir.is_empty() {
        let root = PathBuf::from(&start.components_dir);
        opts.published = a
            .components
            .iter()
            .map(|c| {
                (
                    c.digest.clone(),
                    root.join(c.digest.trim_start_matches("sha256:")),
                )
            })
            .collect();
    }
    // The server sent every secret a step that runs is granted; the engine
    // gives each step its own.
    opts.secrets = secrets;
    opts.sealed = sealed;
    // Tokens come from the server through the supervisor, step by step.
    opts.identities = Some(Arc::new(PipeIdentities(out.clone())));
    if !a.default_image.is_empty() {
        opts.default_image = a.default_image.clone();
    }
    opts.docker = Arc::new(docker);
    opts.cancel = cancel;
    // The server's timeouts: its default for jobs without `timeout:`, its
    // cap, and the grace a stopped step gets.
    if a.job_timeout_ms > 0 {
        opts.job_timeout = std::time::Duration::from_millis(a.job_timeout_ms);
    }
    opts.max_job_timeout =
        (a.max_job_timeout_ms > 0).then(|| std::time::Duration::from_millis(a.max_job_timeout_ms));
    if a.cancel_grace_ms > 0 {
        opts.stop_grace = std::time::Duration::from_millis(a.cancel_grace_ms);
    }
    // The server says which cache scopes the job may use; none (a tag run)
    // means every step runs and nothing is stored.
    opts.use_cache = a.cache.is_set();
    // Each granted step pushes `origin` through the server's git proxy with
    // its push token; no other step gets it (ADR-0014).
    if let Some(src) = a.source.as_option().filter(|s| !s.proxy_url.is_empty()) {
        if !start.ca_cert.is_empty() {
            opts.server_ca = Some(hod_engine::ServerCa {
                file: PathBuf::from(&start.ca_cert),
                url: src.proxy_url.clone(),
            });
        }
        for g in &a.push_grants {
            opts.step_git_config.insert(
                g.step as usize,
                push_config(&src.proxy_url, &src.clone_url, &g.token),
            );
        }
    }
    Ok(hod_engine::run_job(
        JobRequest {
            pipeline: &pipeline,
            event: &event,
            job: &name,
            results: &results,
            needs: &needs,
            run_id: &a.run_id,
            attempt: a.attempt,
            run_attempt: a.run_attempt,
            run_dir: &work_dir.join("run"),
            opts: &opts,
        },
        Arc::new(PipeStorage(out)),
        reporter,
    )?)
}

/// The git config that sends `git push origin` (whose URL is `clone_url`)
/// through the proxy at `proxy` with `token`.
fn push_config(proxy: &str, clone_url: &str, token: &str) -> Vec<(String, String)> {
    let proxy = proxy.trim_end_matches('/');
    vec![
        (format!("url.{proxy}.pushInsteadOf"), clone_url.to_string()),
        (
            format!("http.{proxy}/.extraHeader"),
            format!("Authorization: Bearer {token}"),
        ),
    ]
}

/// OIDC tokens the supervisor gets from the server.
struct PipeIdentities(Arc<Out>);

impl hod_engine::Identities for PipeIdentities {
    fn token(
        &self,
        _job: &str,
        step: usize,
        grant: &hod_pipeline::ir::StepIdentity,
    ) -> std::result::Result<hod_engine::Token, String> {
        let reply = self
            .0
            .request(storage_request::Request::from(pipe::IdentityRequest {
                step: u32::try_from(step).map_err(|_| "too many steps")?,
                name: grant.name.clone(),
                ..Default::default()
            }))
            .map_err(|e| e.to_string())?;
        match reply {
            Reply::Identity(token, expires_in_ms) => Ok(hod_engine::Token {
                value: token.0.into(),
                expires_in: Some(std::time::Duration::from_millis(expires_in_ms)),
            }),
            other => Err(format!("the runner answered with {other:?}")),
        }
    }
}

/// Storage carried out by the supervisor.
struct PipeStorage(Arc<Out>);

impl Storage for PipeStorage {
    fn files(&self, job: &str) -> std::result::Result<Option<PathBuf>, StorageError> {
        self.0
            .request(storage_request::Request::from(pipe::GetFiles {
                job: job.into(),
                ..Default::default()
            }))
            .and_then(Reply::found)
            .map(|r| r.map(|(dir, _)| dir))
    }

    fn put_files(&self, job: &str, staged: &Path) -> std::result::Result<(), StorageError> {
        self.0
            .request(storage_request::Request::from(pipe::PutFiles {
                job: job.into(),
                dir: staged.to_string_lossy().into_owned(),
                ..Default::default()
            }))
            .and_then(Reply::stored)
    }

    fn cache_get(&self, key: &str) -> std::result::Result<Option<PathBuf>, StorageError> {
        self.0
            .request(storage_request::Request::from(pipe::CacheGet {
                key: key.into(),
                ..Default::default()
            }))
            .and_then(Reply::found)
            .map(|r| r.map(|(dir, _)| dir))
    }

    fn deps_get(
        &self,
        family: &str,
        key: &str,
    ) -> std::result::Result<Option<(PathBuf, bool)>, StorageError> {
        self.0
            .request(storage_request::Request::from(pipe::DepsGet {
                family: family.into(),
                key: key.into(),
                ..Default::default()
            }))
            .and_then(Reply::found)
    }

    fn deps_put(
        &self,
        family: &str,
        key: &str,
        staged: &Path,
    ) -> std::result::Result<(), StorageError> {
        self.0
            .request(storage_request::Request::from(pipe::DepsPut {
                family: family.into(),
                key: key.into(),
                dir: staged.to_string_lossy().into_owned(),
                ..Default::default()
            }))
            .and_then(Reply::stored)
    }

    fn cache_put(&self, key: &str, staged: &Path) -> std::result::Result<(), StorageError> {
        self.0
            .request(storage_request::Request::from(pipe::CachePut {
                key: key.into(),
                dir: staged.to_string_lossy().into_owned(),
                ..Default::default()
            }))
            .and_then(Reply::stored)
    }
}

/// Turns engine events into `hod.runner.v1.JobEvent`s with sequence numbers, and
/// log lines into chunks with their byte offsets in the job's log.
struct Events {
    out: Arc<Out>,
    state: Mutex<EventState>,
}

#[derive(Default)]
struct EventState {
    seq: u64,
    /// Bytes of the job's log sent so far.
    offset: u64,
    /// Bytes of each service's log sent so far.
    service_offsets: std::collections::HashMap<String, u64>,
}

impl Events {
    fn new(out: Arc<Out>) -> Self {
        Events {
            out,
            state: Mutex::new(EventState::default()),
        }
    }

    fn last_seq(&self) -> u64 {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).seq
    }

    /// Writes a line to the job's log. `hod`: Hod itself says it.
    fn log(&self, step: Option<usize>, line: &str, hod: bool) {
        let step = step.map(step_index);
        let data = format!("{line}\n").into_bytes();
        self.emit(|state| {
            let chunk = rp::LogChunk {
                stream: Some(match step {
                    Some(step) => log_chunk::Stream::Step(step),
                    None => log_chunk::Stream::Setup(true),
                }),
                offset: state.offset,
                data: data.clone(),
                hod,
                ..Default::default()
            };
            state.offset += data.len() as u64;
            chunk.into()
        });
    }

    fn service_log(&self, service: &str, line: &str) {
        let data = format!("{line}\n").into_bytes();
        self.emit(|state| {
            let offset = state
                .service_offsets
                .entry(service.to_string())
                .or_default();
            let chunk = rp::LogChunk {
                stream: Some(log_chunk::Stream::Service(service.to_string())),
                offset: *offset,
                data: data.clone(),
                ..Default::default()
            };
            *offset += data.len() as u64;
            chunk.into()
        });
    }

    /// Sends one event; `make` builds it under the lock, so sequence numbers
    /// and offsets go out in order.
    fn emit(&self, make: impl FnOnce(&mut EventState) -> rp::__buffa::oneof::job_event::Event) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.seq += 1;
        let event = rp::JobEvent {
            seq: state.seq,
            time_ms: now_ms(),
            event: Some(make(&mut state)),
            ..Default::default()
        };
        // A broken pipe means the supervisor is gone; the reader thread
        // notices and cancels the job.
        let _ = self.out.send(event.into());
    }
}

impl Reporter for Events {
    fn report(&self, event: RunEvent) {
        match event {
            RunEvent::JobStarted {
                executor, image, ..
            } => {
                let on = if image.is_empty() {
                    executor
                } else {
                    format!("{executor} ({image})")
                };
                self.log(None, &format!("hod: running on {on}"), true);
            }
            RunEvent::Log {
                step, line, hod, ..
            } => self.log(step, &line, hod),
            RunEvent::ServiceLog { service, line, .. } => self.service_log(&service, &line),
            RunEvent::ServiceReady { service, image, .. } => self.emit(|_| {
                ir::ServiceReady {
                    service,
                    image,
                    ..Default::default()
                }
                .into()
            }),
            RunEvent::ServiceExited { service, code, .. } => self.emit(|_| {
                ir::ServiceExited {
                    service,
                    exit_code: code,
                    ..Default::default()
                }
                .into()
            }),
            RunEvent::StepStarted { index, .. } => self.emit(|_| {
                ir::StepStarted {
                    step: step_index(index),
                    ..Default::default()
                }
                .into()
            }),
            RunEvent::StepFinished {
                index,
                outcome,
                allowed,
                duration,
                ..
            } => {
                use ir::StepOutcome as O;
                let (outcome, exit_code, reason) = match outcome {
                    StepOutcome::Success => (O::STEP_OUTCOME_SUCCESS, Some(0), String::new()),
                    StepOutcome::Cached => (O::STEP_OUTCOME_CACHED, None, String::new()),
                    StepOutcome::Failure(code) => {
                        (O::STEP_OUTCOME_FAILURE, Some(code), String::new())
                    }
                    StepOutcome::Error(e) => (O::STEP_OUTCOME_FAILURE, None, e),
                    StepOutcome::Skipped(r) => (O::STEP_OUTCOME_SKIPPED, None, r),
                    StepOutcome::Cancelled => (O::STEP_OUTCOME_CANCELLED, None, String::new()),
                    StepOutcome::TimedOut => (O::STEP_OUTCOME_TIMED_OUT, None, String::new()),
                };
                self.emit(|_| {
                    ir::StepFinished {
                        step: step_index(index),
                        outcome: outcome.into(),
                        exit_code,
                        duration_ms: u64::try_from(duration.as_millis()).unwrap_or(u64::MAX),
                        reason,
                        allowed,
                        ..Default::default()
                    }
                    .into()
                });
            }
            RunEvent::Warning { message } => {
                self.log(None, &format!("hod: warning: {message}"), true);
            }
            // The job's end travels in JobDone; runs are the server's.
            RunEvent::Started { .. } | RunEvent::JobFinished { .. } => {}
        }
    }
}

/// The engine numbers steps from 1; the protocol indexes them from 0.
fn step_index(n: usize) -> u32 {
    u32::try_from(n.saturating_sub(1)).unwrap_or(u32::MAX)
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}
