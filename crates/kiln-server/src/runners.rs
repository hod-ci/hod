//! `RunnerService`, the server's side of the runner protocol
//! (docs/design/runner-protocol.md, `proto/kiln/v1/runner.proto`): runners
//! register, sync to renew leases and get jobs, report events and logs, and
//! complete their jobs. The decisions are the scheduler's (scheduler.rs);
//! this module checks credentials and leases and translates messages.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::http::Method;
use buffa::{EnumValue, Message, MessageField};
use connectrpc::{ConnectError, RequestContext, Response, ServiceRequest, ServiceResult};
use kiln_api::{JobResult, JobStatus, ReasonCode};
use kiln_pipeline::ir;
use kiln_proto::connect::kiln::v1::RunnerService;
use kiln_store::logs::Event;
use kiln_store::runners::{JobFile, Released};
use kiln_store::{Ending, NewRunner, OrgId, Runner};
use uuid::Uuid;

use crate::scheduler::{self, Completed, Dispatched};
use crate::{App, blobs::Blobs, cache, logs};

use ir::__buffa::oneof::{job_event, log_chunk, runner_action};

/// How long signed blob URLs in assignments and uploads are valid.
pub(crate) const BLOB_URL_TTL: Duration = Duration::from_secs(6 * 3600);
/// Pool of runners registered with the configured token.
pub const DEFAULT_POOL: &str = "default";

/// Timings of the runner protocol, chosen by the server (runner-protocol.md,
/// sections 3, 5 and 7).
#[derive(Debug, Clone)]
pub struct RunnerSettings {
    /// How long `Sync` holds a call when there is no work.
    pub long_poll: Duration,
    /// How often a runner syncs when it has no free slots.
    pub heartbeat: Duration,
    /// How long a lease lasts without being renewed.
    pub lease_ttl: Duration,
    /// How often the lease watcher looks for expired leases.
    pub lease_check: Duration,
    /// Time between SIGTERM and SIGKILL when a job is cancelled.
    pub cancel_grace: Duration,
    /// How long a runner may go unseen before it is marked `gone`.
    pub runner_gone: Duration,
    /// How long a job may wait in the queue before it ends as an error
    /// (`no_runner`).
    pub queue_timeout: Duration,
    /// How long a runner's access token is valid (ADR-0013).
    pub access_token_ttl: Duration,
    /// How long a job without a `timeout:` may run.
    pub job_timeout: Duration,
    /// How long any job may run, whatever its `timeout:`; `None` for no
    /// cap.
    pub max_job_timeout: Option<Duration>,
}

impl Default for RunnerSettings {
    fn default() -> Self {
        RunnerSettings {
            // Under the common 60 s proxy idle timeouts.
            long_poll: Duration::from_secs(30),
            heartbeat: Duration::from_secs(15),
            lease_ttl: Duration::from_secs(60),
            lease_check: Duration::from_secs(5),
            // Buildkite's default too.
            cancel_grace: Duration::from_secs(10),
            runner_gone: Duration::from_secs(10 * 60),
            queue_timeout: Duration::from_secs(24 * 3600),
            access_token_ttl: Duration::from_secs(3600),
            // GitHub's default, and kiln run's.
            job_timeout: Duration::from_secs(6 * 3600),
            max_job_timeout: None,
        }
    }
}

/// The service, over the server's state.
pub struct Runners(pub Arc<App>);

pub use crate::tokens::hash;

/// A new token of `kind`.
fn new_token(kind: crate::tokens::Kind) -> Result<String, ConnectError> {
    crate::tokens::new(kind).map_err(|e| internal(format!("random: {e}")))
}

/// Where a job clones `repo_url` from: the server's git proxy for
/// repositories on its forge (ADR-0014), or nowhere (`""`: directly).
fn proxy_url(app: &App, job: Uuid, repo_url: &str) -> String {
    match app.forges.for_url(repo_url) {
        Some((f, _)) if f.proxies_git() => crate::gitproxy::proxy_url(&app.public_url, job),
        _ => String::new(),
    }
}

/// What a runner says it is, checked.
fn runner_info(info: Option<&ir::RunnerInfo>) -> Result<kiln_store::RunnerInfo, ConnectError> {
    let info = info.ok_or_else(|| {
        ConnectError::invalid_argument(
            "no runner info; this runner is older than the server: upgrade it",
        )
    })?;
    if info.name.is_empty() || info.name.len() > 200 {
        return Err(ConnectError::invalid_argument(
            "the runner's name must be 1 to 200 characters",
        ));
    }
    Ok(kiln_store::RunnerInfo {
        name: info.name.clone(),
        labels: info.labels.clone(),
        capabilities: info.capabilities.clone(),
        os: info.os.clone(),
        arch: info.arch.clone(),
        version: info.version.clone(),
        slots: i32::try_from(info.slots.max(1)).unwrap_or(1),
    })
}

/// A credential message for `token`, expiring `ttl` from now.
fn credential(token: String, ttl: Duration) -> ir::Credential {
    let expires = time::OffsetDateTime::now_utc() + ttl;
    ir::Credential {
        token,
        expires_at_ms: i64::try_from(expires.unix_timestamp_nanos() / 1_000_000)
            .unwrap_or(i64::MAX),
        ..Default::default()
    }
}

pub(crate) fn internal(e: impl std::fmt::Display) -> ConnectError {
    tracing::error!(error = %e, "runner service");
    ConnectError::internal("internal error; see the server log")
}

fn parse_uuid(what: &str, s: &str) -> Result<Uuid, ConnectError> {
    s.parse()
        .map_err(|_| ConnectError::invalid_argument(format!("{what} {s:?} is not a UUID")))
}

fn parse_lease(lease: u64) -> Result<i64, ConnectError> {
    i64::try_from(lease)
        .map_err(|_| ConnectError::invalid_argument(format!("lease {lease} is out of range")))
}

/// The job a job RPC names: its token's, or the call is refused.
fn token_job(token: &kiln_store::JobToken, job_id: &str) -> Result<Uuid, ConnectError> {
    let job = parse_uuid("job", job_id)?;
    if job != token.job {
        return Err(ConnectError::permission_denied(
            "the job token is for another job",
        ));
    }
    Ok(job)
}

/// How a job ended, from the outcome its runner reports. The outcome's
/// reason code decides the result (runner-protocol.md, section 6).
fn reported_ending(
    outcome: EnumValue<ir::JobOutcome>,
    reason: &str,
) -> Result<Ending, ConnectError> {
    use ir::JobOutcome as O;
    let code = match outcome {
        EnumValue::Known(O::JOB_OUTCOME_SUCCESS) => return Ok(Ending::success()),
        EnumValue::Known(O::JOB_OUTCOME_SCRIPT) => ReasonCode::Script,
        EnumValue::Known(O::JOB_OUTCOME_MISSING_OUTPUT) => ReasonCode::MissingOutput,
        EnumValue::Known(O::JOB_OUTCOME_BAD_OUTPUT) => ReasonCode::BadOutput,
        EnumValue::Known(O::JOB_OUTCOME_OUTPUT_CONFLICT) => ReasonCode::OutputConflict,
        EnumValue::Known(O::JOB_OUTCOME_EXPRESSION) => ReasonCode::Expression,
        EnumValue::Known(O::JOB_OUTCOME_SETUP) => ReasonCode::Setup,
        EnumValue::Known(O::JOB_OUTCOME_STORAGE) => ReasonCode::Storage,
        EnumValue::Known(O::JOB_OUTCOME_CHECKOUT) => ReasonCode::Checkout,
        EnumValue::Known(O::JOB_OUTCOME_RUNNER_ERROR) => ReasonCode::RunnerError,
        EnumValue::Known(O::JOB_OUTCOME_TIMEOUT) => ReasonCode::Timeout,
        EnumValue::Known(O::JOB_OUTCOME_CANCELLED) => ReasonCode::Cancelled,
        EnumValue::Known(O::JOB_OUTCOME_UNSPECIFIED) | EnumValue::Unknown(_) => {
            return Err(ConnectError::invalid_argument(format!(
                "outcome {outcome:?}: want a known job outcome"
            )));
        }
    };
    Ok(Ending::new(code, reason))
}

/// The service whose log a chunk is from; `None` for the job's log.
fn log_service(c: &ir::LogChunk) -> Option<&str> {
    match &c.stream {
        Some(log_chunk::Stream::Service(s)) => Some(s),
        _ => None,
    }
}

fn step_outcome(o: &EnumValue<ir::StepOutcome>) -> &'static str {
    use ir::StepOutcome as O;
    match o {
        EnumValue::Known(O::STEP_OUTCOME_SUCCESS) => "success",
        EnumValue::Known(O::STEP_OUTCOME_SKIPPED) => "skipped",
        EnumValue::Known(O::STEP_OUTCOME_CACHED) => "cached",
        EnumValue::Known(O::STEP_OUTCOME_CANCELLED) => "cancelled",
        EnumValue::Known(O::STEP_OUTCOME_TIMED_OUT) => "timed_out",
        _ => "failure",
    }
}

/// The display names of job `name`'s steps, by index.
fn step_names(pipeline: &ir::Pipeline, name: &str) -> Vec<String> {
    pipeline
        .jobs
        .iter()
        .find(|j| j.name == name)
        .map(|j| j.steps.iter().map(step_name).collect())
        .unwrap_or_default()
}

/// A completed job's output values, as JSON for the store, once checked
/// against what its steps declare: no other names, the declared types,
/// sizes within the limits the runner also checks.
fn checked_outputs<'a>(
    def: &ir::Job,
    outputs: impl IntoIterator<Item = (&'a String, &'a ir::OutputValue)>,
) -> Result<Vec<(String, String)>, String> {
    use kiln_pipeline::outputs::{self, MAX_JOB_OUTPUT_BYTES, MAX_OUTPUT_BYTES};
    let mut checked = Vec::new();
    let mut total = 0;
    for (name, value) in outputs {
        let declared = def
            .steps
            .iter()
            .flat_map(|s| &s.outputs)
            .find(|o| &o.name == name)
            .ok_or_else(|| format!("job {} declares no output {name:?}", def.name))?;
        let ty = outputs::type_of(value);
        if ty != declared.r#type {
            return Err(format!(
                "output {name:?} is declared a {}, but the value is a {ty}",
                declared.r#type
            ));
        }
        let size = outputs::size(value);
        if size > MAX_OUTPUT_BYTES {
            return Err(format!(
                "output {name:?} takes {size} bytes, over the {MAX_OUTPUT_BYTES} allowed"
            ));
        }
        total += size;
        checked.push((name.clone(), outputs::to_json(value).to_string()));
    }
    if total > MAX_JOB_OUTPUT_BYTES {
        return Err(format!(
            "the outputs take {total} bytes, over the {MAX_JOB_OUTPUT_BYTES} allowed per job"
        ));
    }
    checked.sort();
    Ok(checked)
}

/// A needed job's output values from the store's JSON. A value that
/// doesn't read back is left out: reading it fails as for a missing one.
fn stored_outputs(values: &[(String, String)]) -> HashMap<String, ir::OutputValue> {
    values
        .iter()
        .filter_map(|(name, json)| {
            let v = serde_json::from_str(json).ok()?;
            Some((name.clone(), kiln_pipeline::outputs::from_json(&v)?))
        })
        .collect()
}

/// A step's display name: its `name:`, or the first line of its script.
fn step_name(s: &ir::Step) -> String {
    if !s.name.is_empty() {
        return s.name.clone();
    }
    let line = s.run.lines().next().unwrap_or_default().trim();
    line.chars().take(80).collect()
}

/// A time in Unix milliseconds, from a runner; now if it is out of range.
fn at_ms(ms: i64) -> time::OffsetDateTime {
    time::OffsetDateTime::from_unix_timestamp_nanos(i128::from(ms) * 1_000_000)
        .unwrap_or_else(|_| time::OffsetDateTime::now_utc())
}

/// [`scheduler::job_started`]. A failure is only logged: the job runs
/// regardless, and its status catches up at its next change.
async fn job_started(app: &App, org: OrgId, run: Uuid) {
    if let Err(e) = scheduler::job_started(&app.store, org, run).await {
        tracing::warn!(%run, error = %e, "updating the statuses of a started job");
    }
}

/// [`scheduler::release_job`], then stores the released attempt's log. A
/// failure to store the log is only logged: the job has moved on.
async fn release(
    app: &App,
    org: OrgId,
    run: Uuid,
    job: Uuid,
    lease_seq: i64,
    attempt: i32,
    why: &str,
) -> Result<Released, scheduler::Error> {
    let released = scheduler::release_job(&app.store, org, run, job, lease_seq, why).await?;
    if released != Released::Stale
        && let Err(e) = logs::store_log(app, org, job, attempt).await
    {
        // The chunks stay in the database: the archiver tries again.
        tracing::warn!(%job, attempt, error = %e, "storing the log of a released attempt");
    }
    Ok(released)
}

impl Runners {
    fn app(&self) -> &App {
        &self.0
    }

    /// The runner whose access token the request carries.
    async fn runner(&self, ctx: &RequestContext) -> Result<(OrgId, Runner), ConnectError> {
        let token = crate::auth::bearer(ctx.headers())
            .ok_or_else(|| ConnectError::unauthenticated("no runner access token"))?;
        self.app()
            .store
            .runner_by_access_token(&hash(token))
            .await
            .map_err(internal)?
            .ok_or_else(|| ConnectError::unauthenticated("unknown or expired runner access token"))
    }

    /// The job token a job's own RPCs carry (ADR-0013): the one job and
    /// lease they may act on. It keeps working when the runner's access
    /// token lapses. `CompleteJob` also takes the token of a job that has
    /// just ended, so a retry after a lost reply is answered.
    async fn job_token(
        &self,
        ctx: &RequestContext,
        completing: bool,
    ) -> Result<kiln_store::JobToken, ConnectError> {
        let token = crate::auth::bearer(ctx.headers())
            .filter(|t| t.starts_with(crate::tokens::Kind::Job.prefix()))
            .ok_or_else(|| {
                ConnectError::unauthenticated("this needs the job's token (kjob_...)")
            })?;
        let store = &self.app().store;
        let found = if completing {
            store.job_by_token_for_completion(&hash(token)).await
        } else {
            store.job_by_token(&hash(token)).await
        };
        found
            .map_err(internal)?
            .filter(|t| t.push.is_none())
            .ok_or_else(|| {
                ConnectError::unauthenticated(
                    "unknown job token, or its job ended or was given to another runner",
                )
            })
    }

    /// The job a call names, which must be its token's, and its lease
    /// state: the token's lease must still be the job's.
    async fn leased(
        &self,
        token: &kiln_store::JobToken,
        job_id: &str,
    ) -> Result<(Uuid, kiln_store::runners::JobLease), ConnectError> {
        let job = token_job(token, job_id)?;
        let state = self
            .app()
            .store
            .job_lease(token.org, job)
            .await
            .map_err(internal)?
            .ok_or_else(|| ConnectError::not_found(format!("no job {job}")))?;
        if state.lease_seq != token.lease_seq {
            return Err(ConnectError::failed_precondition(
                "the job's lease is gone: it was given to another runner",
            ));
        }
        Ok((job, state))
    }

    /// The display names of `job`'s steps, from its run's pipeline.
    async fn step_names(&self, org: OrgId, job: Uuid) -> Result<Vec<String>, crate::Error> {
        let data = self
            .app()
            .store
            .assignment_data(org, job)
            .await?
            .ok_or_else(|| format!("no job {job}"))?;
        let pipeline = ir::Pipeline::decode_from_slice(&data.pipeline_ir)
            .map_err(|e| format!("the run's pipeline is unreadable: {e}"))?;
        Ok(step_names(&pipeline, &data.job_name))
    }

    /// Builds the assignment for a job just leased, and remembers its step
    /// names.
    async fn assignment(
        &self,
        org: OrgId,
        job: Uuid,
        lease: kiln_store::runners::Lease,
    ) -> Result<ir::JobAssignment, crate::Error> {
        let app = self.app();
        let data = app
            .store
            .assignment_data(org, job)
            .await?
            .ok_or_else(|| format!("job {job} vanished after dispatch"))?;
        let pipeline = ir::Pipeline::decode_from_slice(&data.pipeline_ir)
            .map_err(|e| format!("the run's pipeline is unreadable: {e}"))?;
        let event = ir::Event::decode_from_slice(&data.event)
            .map_err(|e| format!("the run's event is unreadable: {e}"))?;
        app.logs
            .set_steps(job, lease.attempt, step_names(&pipeline, &data.job_name));
        let (_, access) = cache::job_access(app, org, job).await?;

        let pipeline = kiln_pipeline::Pipeline::from_ir(pipeline);
        let def = pipeline
            .ir
            .jobs
            .iter()
            .find(|j| j.name == data.job_name)
            .ok_or_else(|| format!("the run's pipeline has no job {:?}", data.job_name))?;

        // The outputs the job's expressions read, by instance name: only
        // those travel, so a job that needs a large matrix gets what it
        // uses, not every instance's 64 KiB.
        let mut read: HashSet<(String, String)> = HashSet::new();
        for (key, name) in pipeline.outputs_read(def) {
            for j in pipeline.instances(&key) {
                read.insert((j.name.clone(), name.clone()));
            }
        }
        // The needed jobs' results, by job key as `jobs.*` reads them, and
        // their files, in the order the job lays them out.
        let mut results = HashMap::new();
        let mut files = HashMap::new();
        for n in data.needs {
            if let Some(result) = n.result.map(JobResult::cel) {
                let result = ir::JobResult {
                    result: result.into(),
                    outputs: stored_outputs(&n.outputs)
                        .into_iter()
                        .filter(|(o, _)| read.contains(&(n.name.clone(), o.clone())))
                        .collect(),
                    ..Default::default()
                };
                results.insert(n.name.clone(), result);
            }
            let mut archives = Vec::new();
            for o in n.files {
                let url = app
                    .blobs
                    .url(Method::GET, &o.blob_key, BLOB_URL_TTL)
                    .await
                    .map_err(|e| format!("the files of {}: {e}", n.name))?;
                archives.push(ir::Blob {
                    key: o.blob_key,
                    size: o.size,
                    sha256: o.sha256,
                    url,
                    ..Default::default()
                });
            }
            files.insert(n.name, archives);
        }
        let needs = pipeline
            .concrete_needs(def)
            .into_iter()
            .map(|name| ir::NeededJob {
                files: MessageField::some(ir::JobFiles {
                    archives: files.remove(&name).unwrap_or_default(),
                    ..Default::default()
                }),
                name,
                ..Default::default()
            })
            .collect();
        let job_token =
            crate::tokens::new(crate::tokens::Kind::Job).map_err(|e| format!("random: {e}"))?;
        app.store
            .put_job_token(org, job, lease.seq, &hash(&job_token), None)
            .await?;
        // A push token for each step granted push:, for jobs that clone
        // through the proxy, never on pull requests (ADR-0014).
        let proxy = proxy_url(app, job, &data.repo_url);
        let mut push_grants = Vec::new();
        if !proxy.is_empty() && !event.pull_request.is_set() {
            for (i, step) in def.steps.iter().enumerate() {
                if step.push.is_empty() {
                    continue;
                }
                let token = crate::tokens::new(crate::tokens::Kind::Push)
                    .map_err(|e| format!("random: {e}"))?;
                let idx = i32::try_from(i).map_err(|_| "too many steps")?;
                app.store
                    .put_job_token(org, job, lease.seq, &hash(&token), Some((idx, &step.push)))
                    .await?;
                push_grants.push(ir::PushGrant {
                    step: u32::try_from(i).unwrap_or_default(),
                    token,
                    ..Default::default()
                });
            }
        }
        Ok(ir::JobAssignment {
            job_token,
            push_grants,
            job_id: job.to_string(),
            lease: u64::try_from(lease.seq).unwrap_or_default(),
            attempt: u32::try_from(lease.attempt).unwrap_or_default(),
            job: MessageField::some(def.clone()),
            event: MessageField::some(event),
            vars: pipeline.ir.vars.clone(),
            job_results: pipeline.aggregate(&results).into_iter().collect(),
            needs,
            source: MessageField::some(ir::SourceRef {
                proxy_url: proxy,
                clone_url: data.repo_url,
                sha: data.sha,
                ..Default::default()
            }),
            cancel_grace_ms: millis(app.runner.cancel_grace),
            job_timeout_ms: millis(app.runner.job_timeout),
            max_job_timeout_ms: app.runner.max_job_timeout.map_or(0, millis),
            run_id: data.run.to_string(),
            run_attempt: u32::try_from(lease.run_attempt).unwrap_or(1),
            cache: cache::assignment(&access).into(),
            ..Default::default()
        })
    }

    /// Leases up to `slots` jobs to `runner`, as `run_job` actions. A job
    /// whose assignment can't be built ends as a setup error, and the others
    /// still go out.
    async fn dispatch(
        &self,
        org: OrgId,
        runner: &Runner,
        slots: u32,
    ) -> Result<Vec<ir::RunnerAction>, ConnectError> {
        let app = self.app();
        let mut actions = Vec::new();
        let mut n = 0;
        while n < slots {
            let Some(Dispatched { job, run, lease }) =
                scheduler::dispatch(&app.store, org, runner, app.runner.lease_ttl)
                    .await
                    .map_err(internal)?
            else {
                break;
            };
            tracing::info!(%job, runner = %runner.id, attempt = lease.attempt, "job assigned");
            // An ephemeral runner takes this one job and no other.
            if runner.ephemeral {
                app.store
                    .drain_runner(org, runner.id)
                    .await
                    .map_err(internal)?;
            }
            match self.assignment(org, job, lease).await {
                Ok(a) => {
                    actions.push(action(runner_action::Action::RunJob(Box::new(a))));
                    n += 1;
                    if runner.ephemeral {
                        break;
                    }
                }
                Err(e) => {
                    tracing::error!(%job, error = %e, "building the job's assignment");
                    let end = Ending::new(
                        ReasonCode::Setup,
                        format!("the server couldn't prepare the job: {e}"),
                    );
                    scheduler::complete_job(
                        &app.store,
                        org,
                        run,
                        job,
                        runner.id,
                        lease.seq,
                        &end,
                        &[],
                        &[],
                    )
                    .await
                    .map_err(internal)?;
                    logs::store_log(app, org, job, lease.attempt)
                        .await
                        .map_err(internal)?;
                }
            }
        }
        Ok(actions)
    }
}

fn action(a: runner_action::Action) -> ir::RunnerAction {
    ir::RunnerAction {
        action: Some(a),
        ..Default::default()
    }
}

fn cancel(job: Uuid, reason: &str) -> ir::RunnerAction {
    action(runner_action::Action::CancelJob(Box::new(ir::CancelJob {
        job_id: job.to_string(),
        reason: reason.into(),
        ..Default::default()
    })))
}

fn millis(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

// The handlers return their concrete message types, where the trait only
// promises something encodable.
#[allow(refining_impl_trait)]
impl RunnerService for Runners {
    async fn register_runner(
        &self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, ir::RegisterRunnerRequest>,
    ) -> ServiceResult<ir::RegisterRunnerResponse> {
        let req = request.to_owned_message();
        if req.registration_token.is_empty() {
            return Err(ConnectError::unauthenticated("no registration token"));
        }
        let key: [u8; 32] = req.public_key.as_slice().try_into().map_err(|_| {
            ConnectError::invalid_argument(
                "public_key must be an Ed25519 public key (32 bytes); upgrade the runner",
            )
        })?;
        kiln_proto::identity::VerifyingKey::from_bytes(&key)
            .map_err(|_| ConnectError::invalid_argument("public_key isn't a valid Ed25519 key"))?;
        let info = runner_info(req.info.as_option())?;
        let token = new_token(crate::tokens::Kind::Access)?;
        let ttl = self.app().runner.access_token_ttl;
        let name = info.name.clone();
        let registered = self
            .app()
            .store
            .register_runner(
                &hash(&req.registration_token),
                NewRunner {
                    info,
                    public_key: key.to_vec(),
                    ephemeral: req.ephemeral,
                    access_token_hash: hash(&token),
                    access_token_ttl: ttl,
                },
            )
            .await
            .map_err(internal)?;
        let Some((org, id)) = registered else {
            return Err(ConnectError::unauthenticated(
                "unknown or expired registration token",
            ));
        };
        tracing::info!(%org, runner = %id, %name, ephemeral = req.ephemeral, "runner registered");
        Response::ok(ir::RegisterRunnerResponse {
            runner_id: id.to_string(),
            credential: MessageField::some(credential(token, ttl)),
            audience: self.app().public_url.clone(),
            ..Default::default()
        })
    }

    async fn get_access_token(
        &self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, ir::GetAccessTokenRequest>,
    ) -> ServiceResult<ir::GetAccessTokenResponse> {
        use kiln_proto::identity;
        let req = request.to_owned_message();
        // The same answer for every refusal, so a caller learns nothing
        // about which runners exist; the server log says why.
        let refuse = |why: String| {
            tracing::info!(%why, "access token refused");
            ConnectError::unauthenticated(
                "assertion refused: unknown, deregistered or gone runner, or a bad, expired or reused assertion; register again",
            )
        };
        let sub = identity::subject(&req.assertion).map_err(|e| refuse(e.to_string()))?;
        let id: Uuid = sub
            .parse()
            .map_err(|_| refuse(format!("sub {sub:?} isn't a runner ID")))?;
        let key = self
            .app()
            .store
            .runner_key(id)
            .await
            .map_err(internal)?
            .ok_or_else(|| refuse(format!("runner {id} isn't registered or is gone")))?;
        let public: [u8; 32] = key
            .public_key
            .as_slice()
            .try_into()
            .map_err(|_| internal(format!("runner {id}: stored key isn't 32 bytes")))?;
        let public = identity::VerifyingKey::from_bytes(&public)
            .map_err(|_| internal(format!("runner {id}: stored key is invalid")))?;
        let now = time::OffsetDateTime::now_utc();
        let claims = identity::verify(
            &req.assertion,
            &public,
            &self.app().public_url,
            now.unix_timestamp(),
        )
        .map_err(|e| refuse(format!("runner {id}: {e}")))?;
        let jti_expires = time::OffsetDateTime::from_unix_timestamp(claims.expires_at)
            .map_err(|_| refuse("exp out of range".into()))?;
        let info = runner_info(req.info.as_option())?;
        let token = new_token(crate::tokens::Kind::Access)?;
        let ttl = self.app().runner.access_token_ttl;
        let issued = self
            .app()
            .store
            .issue_access_token(
                key.org,
                id,
                &kiln_store::AssertionId {
                    jti: &claims.id,
                    expires_at: jti_expires,
                },
                &info,
                &hash(&token),
                ttl,
            )
            .await
            .map_err(internal)?;
        if !issued {
            return Err(refuse(format!(
                "runner {id}: assertion {:?} used before, or the runner is gone",
                claims.id
            )));
        }
        Response::ok(ir::GetAccessTokenResponse {
            credential: MessageField::some(credential(token, ttl)),
            ..Default::default()
        })
    }

    async fn sync(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, ir::SyncRequest>,
    ) -> ServiceResult<ir::SyncResponse> {
        let (org, runner) = self.runner(&ctx).await?;
        let req = request.to_owned_message();
        if req.runner_id != runner.id.to_string() {
            return Err(ConnectError::invalid_argument(
                "runner_id isn't the credential's runner",
            ));
        }
        let app = self.app();
        let settings = &app.runner;
        let mut actions = Vec::new();

        // Renew the leases of the jobs the runner reports; tell it to stop
        // the ones it no longer holds, or that are being cancelled.
        let mut listed = HashSet::new();
        for r in &req.running {
            let job = parse_uuid("job", &r.job_id)?;
            let lease = parse_lease(r.lease)?;
            listed.insert(job);
            match app
                .store
                .renew_lease(org, Some(runner.id), job, lease, settings.lease_ttl)
                .await
                .map_err(internal)?
            {
                Some(renewed) => {
                    if renewed.started {
                        job_started(app, org, renewed.run).await;
                    }
                    if renewed.cancelled {
                        actions.push(cancel(job, "the job was cancelled"));
                    }
                }
                None => actions.push(cancel(job, "the job's lease is gone")),
            }
        }

        // Jobs leased to this runner that it doesn't report: a reply that
        // never reached it, or a job it lost (runner-protocol.md, section 3).
        for lj in app
            .store
            .leased_jobs(org, runner.id)
            .await
            .map_err(internal)?
        {
            if listed.contains(&lj.job) {
                continue;
            }
            let why = if lj.status == JobStatus::Assigned {
                "the assignment never reached the runner"
            } else {
                "the runner stopped reporting the job"
            };
            let released = release(app, org, lj.run, lj.job, lj.lease_seq, lj.attempt, why)
                .await
                .map_err(internal)?;
            tracing::info!(job = %lj.job, runner = %runner.id, ?released, "{why}");
        }

        // A draining runner finishes its jobs but gets no new ones.
        let free = if runner.draining { 0 } else { req.free_slots };
        actions.extend(self.dispatch(org, &runner, free).await?);

        // Long poll: nothing to do and a free slot, so wait for a job to be
        // queued. Each round listens before it looks, so a job queued in
        // between isn't missed.
        // A runner with jobs is held for a heartbeat at most: it fences its
        // jobs well before their leases run out (runner-protocol.md, section
        // 5), so it must hear back that they were renewed in time.
        if actions.is_empty() && free > 0 {
            let hold = if req.running.is_empty() {
                settings.long_poll
            } else {
                settings.long_poll.min(settings.heartbeat)
            };
            let deadline = tokio::time::Instant::from_std(Instant::now() + hold);
            let notify = app.wake.org(org);
            loop {
                let woken = notify.notified();
                tokio::pin!(woken);
                woken.as_mut().enable();
                let assigned = self.dispatch(org, &runner, free).await?;
                if !assigned.is_empty() {
                    actions.extend(assigned);
                    break;
                }
                if tokio::time::timeout_at(deadline, woken).await.is_err() {
                    break;
                }
            }
        }

        Response::ok(ir::SyncResponse {
            actions,
            next_sync_ms: millis(settings.heartbeat),
            lease_ttl_ms: millis(settings.lease_ttl),
            ..Default::default()
        })
    }

    async fn push_job_events(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, ir::PushJobEventsRequest>,
    ) -> ServiceResult<ir::PushJobEventsResponse> {
        let token = self.job_token(&ctx, false).await?;
        let req = request.to_owned_message();
        let (org, lease) = (token.org, token.lease_seq);
        let job = token_job(&token, &req.job_id)?;
        let app = self.app();
        // The one check: the token's lease is the job's, and it hasn't
        // ended. The job is running now, and its lease is renewed, lazily:
        // events come twice a second, and the runner times its lease by
        // Sync, which renews it every time.
        let renewed = app
            .store
            .renew_lease_lazily(org, None, job, lease, app.runner.lease_ttl)
            .await
            .map_err(internal)?
            .ok_or_else(|| {
                ConnectError::failed_precondition(
                    "the job's lease is gone: it ended, or was given to another runner",
                )
            })?;

        if renewed.started {
            job_started(app, org, renewed.run).await;
        }
        let attempt = renewed.attempt;
        let steps = match app.logs.steps(job, attempt) {
            Some(steps) => steps,
            // The server restarted, or another server dispatched the job.
            None => {
                let names = self.step_names(org, job).await.map_err(internal)?;
                app.logs.set_steps(job, attempt, names)
            }
        };
        let name = |idx: u32| steps.get(idx as usize).map_or("", String::as_str);
        let mut events = Vec::with_capacity(req.events.len());
        for e in &req.events {
            // A service's name becomes part of its log's blob key: one that
            // can't be would stop the attempt's logs from being archived.
            let service = match &e.event {
                Some(job_event::Event::Log(c)) => log_service(c),
                Some(job_event::Event::ServiceReady(r)) => Some(r.service.as_str()),
                Some(job_event::Event::ServiceExited(x)) => Some(x.service.as_str()),
                _ => None,
            };
            // Dropped, not refused: a refused batch would be sent again
            // forever, and the job's log would stop with it.
            if let Some(s) = service
                && !kiln_pipeline::is_service_name(s)
            {
                tracing::warn!(%job, service = s, "dropped an event of a service with an invalid name");
                continue;
            }
            let event = match &e.event {
                Some(job_event::Event::Log(c)) if let Some(service) = log_service(c) => {
                    Event::ServiceLog {
                        service,
                        offset: c.offset,
                        data: &c.data,
                    }
                }
                Some(job_event::Event::Log(c)) => Event::Log {
                    offset: c.offset,
                    data: &c.data,
                },
                Some(job_event::Event::ServiceReady(r)) => Event::ServiceReady {
                    service: &r.service,
                    image: &r.image,
                    at: at_ms(e.time_ms),
                },
                Some(job_event::Event::ServiceExited(x)) => Event::ServiceExited {
                    service: &x.service,
                    code: x.exit_code,
                    at: at_ms(e.time_ms),
                },
                Some(job_event::Event::StepStarted(s)) => Event::StepStarted {
                    idx: i32::try_from(s.step).unwrap_or(i32::MAX),
                    name: name(s.step),
                    at: at_ms(e.time_ms),
                },
                Some(job_event::Event::StepFinished(f)) => Event::StepFinished {
                    idx: i32::try_from(f.step).unwrap_or(i32::MAX),
                    name: name(f.step),
                    outcome: step_outcome(&f.outcome),
                    allowed: f.allowed,
                    exit_code: f.exit_code,
                    reason: &f.reason,
                    duration_ms: i64::try_from(f.duration_ms).unwrap_or(i64::MAX),
                },
                None => continue,
            };
            events.push((e.seq, event));
        }
        // One transaction: what the reply says is stored, is, so after a
        // server restart the runner sends again only what wasn't.
        let stored = app
            .store
            .store_events(org, job, attempt, &events)
            .await
            .map_err(internal)?
            .ok_or_else(|| ConnectError::failed_precondition("the job's attempt has ended"))?;
        if let Some(chunk) = stored.appended {
            app.logs.publish(job, attempt, None, chunk);
        }
        for (service, chunk) in stored.services_appended {
            app.logs.publish(job, attempt, Some(&service), chunk);
        }
        Response::ok(ir::PushJobEventsResponse {
            stored_seq: stored.events_seq,
            cancel: renewed.cancelled,
            ..Default::default()
        })
    }

    async fn complete_job(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, ir::CompleteJobRequest>,
    ) -> ServiceResult<ir::CompleteJobResponse> {
        let token = self.job_token(&ctx, true).await?;
        let req = request.to_owned_message();
        let mut end = reported_ending(req.outcome, &req.reason)?;
        let (org, lease) = (token.org, token.lease_seq);
        let (job, state) = self.leased(&token, &req.job_id).await?;
        let app = self.app();
        // Files must be this job's uploads (PrepareUpload), so a runner
        // can't point another job at someone else's blobs.
        let prefix = format!("{org}/files/{job}/");
        let mut files = Vec::new();
        for b in req
            .files
            .as_option()
            .map(|o| o.archives.clone())
            .unwrap_or_default()
        {
            if !b.key.starts_with(&prefix) {
                return Err(ConnectError::invalid_argument(format!(
                    "file archive {:?} wasn't uploaded for this job",
                    b.key
                )));
            }
            files.push(JobFile {
                blob_key: b.key,
                size: b.size,
                sha256: b.sha256,
            });
        }
        // The runner says which events it sent; a log missing some of
        // them was cut short (or this server restarted while it ran).
        let stored = app
            .store
            .log_state(org, job, state.attempt)
            .await
            .map_err(internal)?
            .map_or(0, |l| l.events_seq);
        if req.last_seq > stored {
            tracing::warn!(%job, sent = req.last_seq, stored,
                "the job completed before all its events were stored; its log may be incomplete");
        }
        // Only a succeeded job has outputs; the runner sends none otherwise.
        // Outputs the job doesn't declare, or of another type or size than
        // it allows, end it as `bad_output` (a runner that disagrees with
        // this server, such as another version), rather than refusing the
        // call and leaving the job to time out as `runner_lost`.
        let outputs = if end.result == JobResult::Success && !req.outputs.is_empty() {
            let data = app
                .store
                .assignment_data(org, job)
                .await
                .map_err(internal)?
                .ok_or_else(|| ConnectError::not_found(format!("no job {job}")))?;
            let pipeline = ir::Pipeline::decode_from_slice(&data.pipeline_ir)
                .map_err(|e| internal(format!("the run's pipeline is unreadable: {e}")))?;
            let def = pipeline
                .jobs
                .iter()
                .find(|j| j.name == data.job_name)
                .ok_or_else(|| {
                    internal(format!("the run's pipeline has no job {:?}", data.job_name))
                })?;
            match checked_outputs(def, &req.outputs) {
                Ok(checked) => checked,
                Err(why) => {
                    tracing::warn!(%job, %why, "the runner's outputs were refused");
                    end = Ending::new(
                        ReasonCode::BadOutput,
                        format!("the server refused the job's outputs: {why}"),
                    );
                    files.clear();
                    Vec::new()
                }
            }
        } else {
            Vec::new()
        };
        // The token's lease was checked: the job completes as the runner it
        // was leased to.
        let holder = state.runner.ok_or_else(|| {
            ConnectError::failed_precondition("the job's lease is gone: it has no runner")
        })?;
        let done = scheduler::complete_job(
            &app.store, org, state.run, job, holder, lease, &end, &files, &outputs,
        )
        .await
        .map_err(internal)?;
        if done != Completed::Stale
            && let Err(e) = logs::store_log(app, org, job, state.attempt).await
        {
            // Readers find it in the database until the archiver stores it.
            tracing::warn!(%job, attempt = state.attempt, error = %e, "storing a completed job's log");
        }
        match done {
            Completed::Done => {
                tracing::info!(%job, runner = %holder, result = %end.result,
                    code = ?end.code, "job completed");
                // An ephemeral runner is done with its one job: gone now,
                // not at the next sweep.
                if let Err(e) = app.store.retire_ephemeral_runners().await {
                    tracing::warn!(error = %e, "retiring ephemeral runners");
                }
                Response::ok(ir::CompleteJobResponse::default())
            }
            Completed::Again => Response::ok(ir::CompleteJobResponse::default()),
            Completed::Stale => Err(ConnectError::failed_precondition(
                "the job's lease is gone, or it already ended differently",
            )),
        }
    }

    async fn lookup_cache(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, ir::LookupCacheRequest>,
    ) -> ServiceResult<ir::LookupCacheResponse> {
        let token = self.job_token(&ctx, false).await?;
        let req = request.to_owned_message();
        let (job, _) = self.leased(&token, &req.job_id).await?;
        Response::ok(cache::lookup(self.app(), token.org, job, &req).await?)
    }

    async fn commit_cache(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, ir::CommitCacheRequest>,
    ) -> ServiceResult<ir::CommitCacheResponse> {
        let token = self.job_token(&ctx, false).await?;
        let req = request.to_owned_message();
        let (job, _) = self.leased(&token, &req.job_id).await?;
        Response::ok(cache::commit(self.app(), token.org, job, &req).await?)
    }

    async fn prepare_upload(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, ir::PrepareUploadRequest>,
    ) -> ServiceResult<ir::PrepareUploadResponse> {
        let token = self.job_token(&ctx, false).await?;
        let req = request.to_owned_message();
        let dir = match req.kind {
            EnumValue::Known(ir::BlobKind::BLOB_KIND_FILES) => "files",
            EnumValue::Known(ir::BlobKind::BLOB_KIND_CACHE) => "cache",
            _ => return Err(ConnectError::invalid_argument("unknown blob kind")),
        };
        let org = token.org;
        let (job, state) = self.leased(&token, &req.job_id).await?;
        if !state.status.is_leased() {
            return Err(ConnectError::failed_precondition("the job has ended"));
        }
        if dir == "cache" {
            let (_, access) = cache::job_access(self.app(), org, job)
                .await
                .map_err(internal)?;
            if let cache::Access::Off(why) = access {
                return Err(ConnectError::failed_precondition(format!(
                    "the job has no cache: {why}"
                )));
            }
            if req.size > self.app().cache.scope_limit {
                return Err(ConnectError::failed_precondition(format!(
                    "a cache entry of {} bytes is larger than a scope may hold",
                    req.size
                )));
            }
        }
        let key =
            Blobs::key(org, &format!("{dir}/{job}/{}.tar.gz", Uuid::now_v7())).map_err(internal)?;
        let url = self
            .app()
            .blobs
            .url(Method::PUT, &key, BLOB_URL_TTL)
            .await
            .map_err(internal)?;
        Response::ok(ir::PrepareUploadResponse {
            key,
            url,
            ..Default::default()
        })
    }
}

/// Runners waiting in a long poll, by org, and the task that wakes them
/// when Postgres announces a queued job (`LISTEN`, server-state.md).
#[derive(Default)]
pub struct Wake {
    orgs: std::sync::Mutex<HashMap<Uuid, Arc<tokio::sync::Notify>>>,
}

impl Wake {
    /// The org's wake-up signal.
    pub fn org(&self, org: OrgId) -> Arc<tokio::sync::Notify> {
        self.orgs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(org.as_uuid())
            .or_default()
            .clone()
    }

    /// Wakes the org's waiting runners, or everyone's when `org` is `None`.
    pub fn wake(&self, org: Option<Uuid>) {
        let orgs = self.orgs.lock().unwrap_or_else(|e| e.into_inner());
        match org {
            Some(o) => {
                if let Some(n) = orgs.get(&o) {
                    n.notify_waiters();
                }
            }
            None => orgs.values().for_each(|n| n.notify_waiters()),
        }
    }
}

/// The lease watcher (runner-protocol.md, section 5): every `lease_check`,
/// one server takes the jobs whose leases expired from their runners, marks
/// runners not seen for `runner_gone` as gone, and ends jobs queued for
/// longer than `queue_timeout`. Runs for as long as the server runs.
pub async fn watch_leases(app: Arc<App>) {
    let mut tick = tokio::time::interval(app.runner.lease_check);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        if let Err(e) = sweep(&app).await {
            tracing::warn!(error = %e, "lease watcher");
        }
    }
}

/// One round of the lease watcher. A job that fails is logged and skipped,
/// so it doesn't hold up the others; the next round tries it again.
async fn sweep(app: &App) -> Result<(), crate::Error> {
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
                    Err(err) => tracing::warn!(job = %e.job, error = %err, "releasing a job"),
                }
            }
        }
        Err(e) => tracing::warn!(error = %e, "looking for expired leases"),
    }
    if let Err(e) = app.store.delete_expired_runner_tokens().await {
        tracing::warn!(error = %e, "deleting expired runner tokens");
    }
    if let Err(e) = app.store.delete_dead_job_tokens().await {
        tracing::warn!(error = %e, "deleting the tokens of ended jobs");
    }
    if let Err(e) = app.store.delete_old_kiln_pushes().await {
        tracing::warn!(error = %e, "forgetting old pushes by Kiln");
    }
    match app.store.retire_ephemeral_runners().await {
        Ok(0) => {}
        Ok(n) => tracing::info!(runners = n, "ephemeral runners whose job ended are gone"),
        Err(e) => tracing::warn!(error = %e, "retiring ephemeral runners"),
    }
    match app.store.mark_gone_runners(app.runner.runner_gone).await {
        Ok(0) => {}
        Ok(gone) => tracing::info!(runners = gone, "runners not seen for a while marked gone"),
        Err(e) => tracing::warn!(error = %e, "marking runners gone"),
    }
    let timeout = app.runner.queue_timeout;
    match app.store.expired_queued(timeout, 100).await {
        Ok(stuck) => {
            for s in stuck {
                match scheduler::expire_queued(&app.store, s.org, s.run, s.job, timeout).await {
                    Ok(true) => tracing::info!(job = %s.job, "no runner took the job; it ended"),
                    Ok(false) => {}
                    Err(e) => tracing::warn!(job = %s.job, error = %e, "ending a queued job"),
                }
            }
        }
        Err(e) => tracing::warn!(error = %e, "looking for jobs queued too long"),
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
                match scheduler::time_out(&app.store, o.org, o.run, o.job, &why).await {
                    Ok(()) => {
                        tracing::info!(job = %o.job, "the job ran past its time limit; stopping it")
                    }
                    Err(e) => {
                        tracing::warn!(job = %o.job, error = %e, "stopping a job past its time limit")
                    }
                }
            }
        }
        Err(e) => tracing::warn!(error = %e, "looking for jobs past their time limit"),
    }
    lock.release().await?;
    Ok(())
}
