//! `RunnerService`, the server's side of the runner protocol
//! (design/runner-protocol.md, `proto/hod/runner/v1/runner.proto`): runners
//! register, sync to renew leases and get jobs, report events and logs, and
//! complete their jobs. The decisions are the scheduler's (advance.rs);
//! this module checks credentials and leases and translates messages.

mod identity;
mod lease_watcher;
mod messages;
mod secrets;

use hod_api::Chain;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use buffa::{EnumValue, MessageField};
use connectrpc::{ConnectError, RequestContext, Response, ServiceRequest, ServiceResult};
use hod_api::{JobResult, JobStatus, ReasonCode};
use hod_pipeline::ir;
use hod_runner_proto::connect::hod::runner::v1::RunnerService;
use hod_runner_proto::hod::runner::v1 as rp;
use hod_store::logs::Event;
use hod_store::runners::{JobFile, Released};
use hod_store::{Ending, NewRunner, OrgId, Runner};
use uuid::Uuid;

use crate::advance::{self, Completed, Dispatched};
use crate::{App, blobs::Blobs, cache, logs};

use messages::{
    at_ms, checked_outputs, credential, job_def, log_service, log_step, parse_lease, parse_uuid,
    reported_ending, runner_info, step_names, step_outcome, stored_event, stored_outputs,
    stored_pipeline, token_job,
};
use rp::__buffa::oneof::{job_event, runner_action};

pub use lease_watcher::watch_leases;

/// How long signed blob URLs in assignments and uploads are valid.
pub(crate) const BLOB_URL_TTL: Duration = Duration::from_secs(6 * 3600);
/// Pool of runners registered with `HOD_RUNNER_TOKEN`.
pub const DEFAULT_POOL: &str = "default";

/// The pool of runners registered with `HOD_RUNNER_TOKEN_UNPROTECTED`.
pub const UNPROTECTED_POOL: &str = "unprotected";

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
    /// How long a runner may go unseen before it is offline: it gets no
    /// jobs, but its key still works. An ephemeral runner is `gone` then.
    pub runner_offline: Duration,
    /// How long a persistent runner may be offline before it is `gone` and
    /// its key is refused.
    pub runner_forget: Duration,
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
    /// The most bytes a job's file archives (`files:`) may hold in all.
    pub job_files_limit: u64,
    /// The most bytes a job attempt's log may hold.
    pub log_limit: u64,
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
            runner_offline: Duration::from_secs(10 * 60),
            // GitHub's for persistent runners.
            runner_forget: Duration::from_secs(14 * 24 * 3600),
            queue_timeout: Duration::from_secs(24 * 3600),
            access_token_ttl: Duration::from_secs(3600),
            // GitHub's default, and hod local run's.
            job_timeout: Duration::from_secs(6 * 3600),
            max_job_timeout: None,
            // Buildkite allows 10 GiB per artifact.
            job_files_limit: 10 << 30,
            log_limit: hod_store::logs::DEFAULT_LOG_LIMIT,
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

/// Where a job clones its repository from: the server's git proxy for
/// projects on its forges (ADR-0014), or nowhere (`""`: directly). A
/// project from before ADR-0023 that no event has given its forge ID yet
/// is on the forge its URL names.
fn proxy_url(app: &App, job: Uuid, forge: Option<&str>, repo_url: &str) -> String {
    let forge = match forge {
        Some(kind) => app.forges.by_kind(kind),
        None => app.forges.for_url(repo_url).map(|(f, _)| f),
    };
    match forge {
        Some(f) if f.proxies_git() => crate::git::proxy::proxy_url(&app.public_url, job),
        _ => String::new(),
    }
}

pub(crate) fn internal(e: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> ConnectError {
    let e = e.into();
    tracing::error!(error = %Chain(&*e), "runner service");
    ConnectError::internal("internal error; see the server log")
}

/// [`advance::job_started`]. A failure is only logged: the job runs
/// regardless, and its status catches up at its next change.
async fn job_started(app: &App, org: OrgId, run: Uuid) {
    if let Err(e) = advance::job_started(&app.store, org, run).await {
        tracing::warn!(%run, error = %Chain(&e), "updating the statuses of a started job");
    }
}

/// [`advance::release_job`], then stores the released attempt's log. A
/// failure to store the log is only logged: the job has moved on.
async fn release(
    app: &App,
    org: OrgId,
    run: Uuid,
    job: Uuid,
    lease_seq: i64,
    attempt: i32,
    why: &str,
) -> Result<Released, advance::Error> {
    let released = advance::release_job(&app.store, org, run, job, lease_seq, why).await?;
    if released != Released::Stale
        && let Err(e) = logs::store_log(app, org, job, attempt).await
    {
        // The chunks stay in the database: the archiver tries again.
        tracing::warn!(%job, attempt, error = %Chain(&*e), "storing the log of a released attempt");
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
        if !crate::tokens::valid(crate::tokens::Kind::Runner, token) {
            return Err(ConnectError::unauthenticated(
                "unknown or expired runner access token",
            ));
        }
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
    ) -> Result<hod_store::JobToken, ConnectError> {
        let token = crate::auth::bearer(ctx.headers())
            .filter(|t| crate::tokens::valid(crate::tokens::Kind::Job, t))
            .ok_or_else(|| {
                ConnectError::unauthenticated("this needs the job's token (hod_job_...)")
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
        token: &hod_store::JobToken,
        job_id: &str,
    ) -> Result<(Uuid, hod_store::runners::JobLease), ConnectError> {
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
        let pipeline = stored_pipeline(&data.pipeline_ir)?;
        Ok(step_names(&pipeline, &data.job_name))
    }

    /// Builds the assignment for a job just leased, and remembers its step
    /// names. A job that can't be assigned ends with the refusal's code.
    async fn assignment(
        &self,
        org: OrgId,
        job: Uuid,
        lease: hod_store::runners::Lease,
    ) -> Result<rp::JobAssignment, Refusal> {
        let app = self.app();
        let data = app
            .store
            .assignment_data(org, job)
            .await?
            .ok_or_else(|| format!("job {job} vanished after dispatch"))?;
        let pipeline = stored_pipeline(&data.pipeline_ir)?;
        let event = stored_event(&data.event)?;
        app.logs
            .set_steps(job, lease.attempt, step_names(&pipeline, &data.job_name));
        let (_, access) = cache::job_access(app, org, job).await?;

        let pipeline = hod_pipeline::Pipeline::from_ir(pipeline);
        let def = job_def(&pipeline.ir.jobs, &data.job_name)?;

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
            if let Some(result) = n.result.map(|r| r.cel_allowed(n.allowed)) {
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
                    .get_url(&o.blob_key, BLOB_URL_TTL)
                    .await
                    .map_err(|e| format!("the files of {}: {e}", n.name))?;
                archives.push(rp::Blob {
                    key: o.blob_key,
                    size: o.size,
                    sha256: o.sha256,
                    url,
                    ..Default::default()
                });
            }
            files.insert(n.name, archives);
        }
        let released = secrets::Job {
            org,
            id: job,
            attempt: lease.attempt,
            project_id: data.project_id,
            project: &data.project,
            pipeline: &pipeline,
            def,
            event: &event,
            results: &results,
        };
        let (secrets, releases) = secrets::release(app, &released).await?;
        identity::check(app, &released)?;
        let needs = pipeline
            .concrete_needs(def)
            .into_iter()
            .map(|name| rp::NeededJob {
                files: MessageField::some(rp::JobFiles {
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
        let proxy = proxy_url(app, job, data.forge.as_deref(), &data.repo_url);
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
                push_grants.push(rp::PushGrant {
                    step: u32::try_from(i).unwrap_or_default(),
                    token,
                    ..Default::default()
                });
            }
        }
        secrets::record(app, org, &releases).await?;
        let components = component_files(app, org, def).await?;
        Ok(rp::JobAssignment {
            components,
            job_token,
            push_grants,
            secrets,
            job_id: job.to_string(),
            lease: u64::try_from(lease.seq).unwrap_or_default(),
            attempt: u32::try_from(lease.attempt).unwrap_or_default(),
            job: MessageField::some(def.clone()),
            event: MessageField::some(event),
            vars: pipeline.ir.vars.clone(),
            job_results: pipeline.aggregate(&results).into_iter().collect(),
            needs,
            source: MessageField::some(rp::SourceRef {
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
    ) -> Result<Vec<rp::RunnerAction>, ConnectError> {
        let app = self.app();
        let mut actions = Vec::new();
        let mut n = 0;
        while n < slots {
            let Some(Dispatched {
                job,
                run,
                lease,
                alone,
            }) = advance::dispatch(&app.store, org, runner, app.runner.lease_ttl)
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
                    // Nothing goes beside a job that runs alone.
                    if runner.ephemeral || alone {
                        break;
                    }
                }
                Err(refusal) => {
                    let end = refusal.ending();
                    if refusal.code != ReasonCode::Setup {
                        tracing::info!(%job, reason = %end.reason, "job refused at assignment");
                    } else {
                        tracing::error!(%job, error = %refusal.message, "building the job's assignment");
                    }
                    advance::complete_job(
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

/// Why a job leased to a runner wasn't assigned: it ends with `code`.
#[derive(Debug)]
struct Refusal {
    code: ReasonCode,
    message: String,
}

impl Refusal {
    /// The server failed to prepare the job: an error, not the pipeline's
    /// fault.
    fn setup(e: impl Into<crate::Error>) -> Refusal {
        Refusal {
            code: ReasonCode::Setup,
            message: Chain(&*e.into()).to_string(),
        }
    }

    fn ending(&self) -> Ending {
        match self.code {
            ReasonCode::Setup => Ending::new(
                self.code,
                format!("the server couldn't prepare the job: {}", self.message),
            ),
            _ => Ending::new(self.code, self.message.clone()),
        }
    }
}

impl From<crate::Error> for Refusal {
    fn from(e: crate::Error) -> Refusal {
        Refusal::setup(e)
    }
}

impl From<String> for Refusal {
    fn from(e: String) -> Refusal {
        Refusal::setup(e)
    }
}

impl From<&str> for Refusal {
    fn from(e: &str) -> Refusal {
        Refusal::setup(e)
    }
}

impl From<hod_store::Error> for Refusal {
    fn from(e: hod_store::Error) -> Refusal {
        Refusal::setup(e)
    }
}

fn action(a: runner_action::Action) -> rp::RunnerAction {
    rp::RunnerAction {
        action: Some(a),
        ..Default::default()
    }
}

fn cancel(job: Uuid, reason: &str) -> rp::RunnerAction {
    action(runner_action::Action::CancelJob(Box::new(rp::CancelJob {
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
        request: ServiceRequest<'_, rp::RegisterRunnerRequest>,
    ) -> ServiceResult<rp::RegisterRunnerResponse> {
        let req = request.to_owned_message();
        if req.registration_token.is_empty() {
            return Err(ConnectError::unauthenticated("no registration token"));
        }
        // The configured bootstrap token (HOD_RUNNER_TOKEN) is any string
        // of 32+ characters the operator chose, so only a token in Hod's
        // format is checked before the lookup.
        if hod_auth::token::kind_of(&req.registration_token).is_some()
            && !crate::tokens::valid(crate::tokens::Kind::Registration, &req.registration_token)
        {
            return Err(ConnectError::unauthenticated(
                "unknown or expired registration token",
            ));
        }
        let key: [u8; 32] = req.public_key.as_slice().try_into().map_err(|_| {
            ConnectError::invalid_argument(
                "public_key must be an Ed25519 public key (32 bytes); upgrade the runner",
            )
        })?;
        hod_runner_proto::identity::VerifyingKey::from_bytes(&key)
            .map_err(|_| ConnectError::invalid_argument("public_key isn't a valid Ed25519 key"))?;
        let info = runner_info(req.info.as_option())?;
        let token = new_token(crate::tokens::Kind::Runner)?;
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
        Response::ok(rp::RegisterRunnerResponse {
            runner_id: id.to_string(),
            credential: MessageField::some(credential(token, ttl)),
            audience: self.app().public_url.clone(),
            ..Default::default()
        })
    }

    async fn get_access_token(
        &self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, rp::GetAccessTokenRequest>,
    ) -> ServiceResult<rp::GetAccessTokenResponse> {
        use hod_runner_proto::identity;
        let req = request.to_owned_message();
        // The same answer for every refusal, so a caller learns nothing
        // about which runners exist; the server log says why.
        let forget = self.app().runner.runner_forget;
        let refuse = |why: String| {
            tracing::info!(%why, "access token refused");
            ConnectError::unauthenticated(format!(
                "assertion refused: unknown or deregistered runner, an ephemeral runner that ended, a runner offline for more than {}, or a bad, expired or reused assertion; register again",
                hod_pipeline::failure::duration_text(forget.as_secs() * 1000)
            ))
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
        // Signed with the runner's key, but not usable now: its times (a
        // clock that is off) or a reused ID. The caller holds the key, so
        // saying so tells it nothing about other runners, and the runner
        // keeps its key and tries again. A wrong audience (the server's URL
        // changed) never gets better: refused, so the runner registers again.
        let not_now = |why: String| {
            tracing::info!(runner = %id, %why, "access token refused for now");
            let at = now
                .format(&time::format_description::well_known::Rfc3339)
                .unwrap_or_default();
            ConnectError::failed_precondition(format!(
                "{why} (the server's time is {at}); the runner's key is fine: check this machine's clock"
            ))
        };
        let claims = identity::verify(
            &req.assertion,
            &public,
            &self.app().public_url,
            now.unix_timestamp(),
        )
        .map_err(|e| match e {
            identity::Error::Time(_) => not_now(e.to_string()),
            e => refuse(format!("runner {id}: {e}")),
        })?;
        let jti_expires = time::OffsetDateTime::from_unix_timestamp(claims.expires_at)
            .map_err(|_| refuse("exp out of range".into()))?;
        let info = runner_info(req.info.as_option())?;
        let token = new_token(crate::tokens::Kind::Runner)?;
        let ttl = self.app().runner.access_token_ttl;
        let issued = self
            .app()
            .store
            .issue_access_token(
                key.org,
                id,
                &hod_store::AssertionId {
                    jti: &claims.id,
                    expires_at: jti_expires,
                },
                &info,
                &hash(&token),
                ttl,
            )
            .await
            .map_err(internal)?;
        // The runner was there just now (runner_key), so most likely the
        // assertion was used before; if it was deregistered meanwhile, the
        // next try is refused outright.
        if !issued {
            return Err(not_now(format!(
                "assertion {:?} was used before, or the runner was deregistered just now",
                claims.id
            )));
        }
        Response::ok(rp::GetAccessTokenResponse {
            credential: MessageField::some(credential(token, ttl)),
            ..Default::default()
        })
    }

    async fn sync(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, rp::SyncRequest>,
    ) -> ServiceResult<rp::SyncResponse> {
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
            // On the server's clock, so a test moving it on ends the hold.
            let until = app.clock.now() + hold;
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
                let left = until - app.clock.now();
                if !left.is_positive() {
                    break;
                }
                // A stopping server answers at once: the runner syncs
                // again, with another server or with this one once it is
                // back.
                tokio::select! {
                    () = woken => {}
                    () = app.clock.sleep(left.unsigned_abs()) => break,
                    () = app.stopping.cancelled() => break,
                }
            }
        }

        Response::ok(rp::SyncResponse {
            actions,
            next_sync_ms: millis(settings.heartbeat),
            lease_ttl_ms: millis(settings.lease_ttl),
            ..Default::default()
        })
    }

    async fn push_job_events(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, rp::PushJobEventsRequest>,
    ) -> ServiceResult<rp::PushJobEventsResponse> {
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
                && !hod_pipeline::is_service_name(s)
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
                        at: at_ms(e.time_ms),
                    }
                }
                Some(job_event::Event::Log(c)) => Event::Log {
                    offset: c.offset,
                    data: &c.data,
                    at: at_ms(e.time_ms),
                    step: log_step(c),
                    hod: c.hod,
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
            .store_events(
                org,
                job,
                attempt,
                &events,
                app.runner.log_limit,
                &app.logs.models,
            )
            .await
            .map_err(internal)?
            .ok_or_else(|| ConnectError::failed_precondition("the job's attempt has ended"))?;
        // Past the log limit, the job stops: the runner hears it in this
        // reply or the next.
        let mut cancel = renewed.cancelled;
        if stored.over_limit {
            let why = format!(
                "the job's log passed the limit of {} MiB",
                app.runner.log_limit >> 20
            );
            crate::advance::stop(
                &app.store,
                org,
                renewed.run,
                job,
                attempt,
                &Ending::new(ReasonCode::LogLimit, why),
            )
            .await
            .map_err(internal)?;
            cancel = true;
        }
        if let Some(chunk) = stored.appended {
            app.logs.publish(job, attempt, None, chunk);
        }
        for (service, chunk) in stored.services_appended {
            app.logs.publish(job, attempt, Some(&service), chunk);
        }
        Response::ok(rp::PushJobEventsResponse {
            stored_seq: stored.events_seq,
            cancel,
            ..Default::default()
        })
    }

    async fn complete_job(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, rp::CompleteJobRequest>,
    ) -> ServiceResult<rp::CompleteJobResponse> {
        let token = self.job_token(&ctx, true).await?;
        let req = request.to_owned_message();
        let mut end = reported_ending(req.outcome, &req.reason)?;
        let (org, lease) = (token.org, token.lease_seq);
        let (job, state) = self.leased(&token, &req.job_id).await?;
        let app = self.app();
        // Files must be this attempt's uploads (PrepareUpload), so a runner
        // can't point another job at someone else's blobs, or this attempt
        // at archives the limit counted for another. The key is the
        // content's, so it must name the archive's SHA-256.
        let prefix = format!("{org}/files/{job}/{}/", state.attempt);
        let mut files = Vec::new();
        for b in req
            .files
            .as_option()
            .map(|o| o.archives.clone())
            .unwrap_or_default()
        {
            if b.key != format!("{prefix}{}.tar.gz", b.sha256) {
                return Err(ConnectError::invalid_argument(format!(
                    "file archive {:?} wasn't uploaded for this job",
                    b.key
                )));
            }
            // The upload URL held the runner to the size it declared; the
            // blob must be there, with that size.
            match app.blobs.size(&b.key).await.map_err(internal)? {
                Some(size) if i64::try_from(size).ok() == Some(b.size) => {}
                Some(size) => {
                    return Err(ConnectError::invalid_argument(format!(
                        "file archive {:?} has {size} bytes, not {}",
                        b.key, b.size
                    )));
                }
                None => {
                    return Err(ConnectError::failed_precondition(format!(
                        "file archive {:?} wasn't uploaded",
                        b.key
                    )));
                }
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
            let pipeline = stored_pipeline(&data.pipeline_ir).map_err(internal)?;
            let def = job_def(&pipeline.jobs, &data.job_name).map_err(internal)?;
            match checked_outputs(def, &req.outputs) {
                Ok(checked) => checked,
                Err(why) => {
                    tracing::warn!(%job, %why, "the runner's outputs were refused");
                    end = Ending::new(
                        ReasonCode::BadOutput,
                        format!("the server refused the job's outputs: {why}"),
                    );
                    // Its files are kept, as any failed job's are.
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
        let done = advance::complete_job(
            &app.store, org, state.run, job, holder, lease, &end, &files, &outputs,
        )
        .await
        .map_err(internal)?;
        if done != Completed::Stale
            && let Some(g) = req.guard.as_option()
        {
            store_guard(app, org, job, state.attempt, g).await;
        }
        if done != Completed::Stale
            && let Err(e) = logs::store_log(app, org, job, state.attempt).await
        {
            // Readers find it in the database until the archiver stores it.
            tracing::warn!(%job, attempt = state.attempt, error = %Chain(&*e), "storing a completed job's log");
        }
        match done {
            Completed::Done => {
                tracing::info!(%job, runner = %holder, result = %end.result,
                    code = ?end.code, "job completed");
                // An ephemeral runner is done with its one job: gone now,
                // not at the next sweep.
                if let Err(e) = app.store.retire_ephemeral_runners().await {
                    tracing::warn!(error = %Chain(&e), "retiring ephemeral runners");
                }
                Response::ok(rp::CompleteJobResponse::default())
            }
            Completed::Again => Response::ok(rp::CompleteJobResponse::default()),
            Completed::Stale => Err(ConnectError::failed_precondition(
                "the job's lease is gone, or it already ended differently",
            )),
        }
    }

    async fn mint_identity(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, rp::MintIdentityRequest>,
    ) -> ServiceResult<rp::MintIdentityResponse> {
        let token = self.job_token(&ctx, false).await?;
        let req = request.to_owned_message();
        let (job, lease) = self.leased(&token, &req.job_id).await?;
        Response::ok(identity::mint(self.app(), token.org, job, &lease, &req).await?)
    }

    async fn lookup_cache(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, rp::LookupCacheRequest>,
    ) -> ServiceResult<rp::LookupCacheResponse> {
        let token = self.job_token(&ctx, false).await?;
        let req = request.to_owned_message();
        let (job, _) = self.leased(&token, &req.job_id).await?;
        Response::ok(cache::lookup(self.app(), token.org, job, &req).await?)
    }

    async fn commit_cache(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, rp::CommitCacheRequest>,
    ) -> ServiceResult<rp::CommitCacheResponse> {
        let token = self.job_token(&ctx, false).await?;
        let req = request.to_owned_message();
        let (job, _) = self.leased(&token, &req.job_id).await?;
        Response::ok(cache::commit(self.app(), token.org, job, &req).await?)
    }

    async fn prepare_upload(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, rp::PrepareUploadRequest>,
    ) -> ServiceResult<rp::PrepareUploadResponse> {
        let token = self.job_token(&ctx, false).await?;
        let req = request.to_owned_message();
        let dir = match req.kind {
            EnumValue::Known(rp::BlobKind::BLOB_KIND_FILES) => "files",
            EnumValue::Known(rp::BlobKind::BLOB_KIND_CACHE) => "cache",
            _ => return Err(ConnectError::invalid_argument("unknown blob kind")),
        };
        // The upload URL accepts exactly this content.
        let size = u64::try_from(req.size)
            .map_err(|_| ConnectError::invalid_argument("the blob's size is negative"))?;
        if !crate::cache::hex64(&req.sha256) {
            return Err(ConnectError::invalid_argument(
                "the blob needs its SHA-256, in lowercase hex",
            ));
        }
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
            if i64::try_from(size).unwrap_or(i64::MAX) > self.app().cache.scope_limit {
                return Err(ConnectError::failed_precondition(format!(
                    "a cache entry of {} bytes is larger than a scope may hold",
                    req.size
                )));
            }
        }
        let name = if dir == "files" {
            // A job's files go under its attempt, so the limit counts only
            // this attempt's: earlier attempts' and runs' archives stay in
            // storage. The limit is reserved here, when the URL is signed,
            // so URLs not yet used count too. The key is the content's, so
            // preparing the same upload again (a retry) reserves nothing
            // more and overwrites the same blob.
            let limit = i64::try_from(self.app().runner.job_files_limit).unwrap_or(i64::MAX);
            let reserved = self
                .app()
                .store
                .reserve_job_file(org, job, state.attempt, &req.sha256, req.size, limit)
                .await
                .map_err(internal)?;
            if let hod_store::runners::Reservation::OverLimit(total) = reserved {
                return Err(ConnectError::failed_precondition(format!(
                    "the job's files would be {total} bytes, over the limit of {limit} \
                     (HOD_JOB_FILES_LIMIT)"
                )));
            }
            format!("files/{job}/{}/{}.tar.gz", state.attempt, req.sha256)
        } else {
            format!("{dir}/{job}/{}.tar.gz", Uuid::now_v7())
        };
        let key = Blobs::key(org, &name).map_err(internal)?;
        let put = self
            .app()
            .blobs
            .put_url(&key, BLOB_URL_TTL, size, &req.sha256)
            .await
            .map_err(internal)?;
        Response::ok(rp::PrepareUploadResponse {
            key,
            url: put.url,
            headers: put.headers.into_iter().collect(),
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
        crate::lock(&self.orgs)
            .entry(org.as_uuid())
            .or_default()
            .clone()
    }

    /// Wakes the org's waiting runners, or everyone's when `org` is `None`.
    pub fn wake(&self, org: Option<Uuid>) {
        let orgs = crate::lock(&self.orgs);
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

/// The files of the published components `job`'s steps use, from the
/// server's cache: the trigger fetched and verified each one.
async fn component_files(
    app: &App,
    org: OrgId,
    job: &ir::Job,
) -> Result<Vec<rp::ComponentFiles>, Refusal> {
    let mut out: Vec<rp::ComponentFiles> = Vec::new();
    for step in &job.steps {
        let Some(pc) = step
            .component
            .as_option()
            .and_then(|c| c.published.as_option())
        else {
            continue;
        };
        if out.iter().any(|c| c.digest == pc.digest) {
            continue;
        }
        let row = app
            .store
            .component_artifact(org, &pc.digest)
            .await
            .map_err(Refusal::setup)?
            .ok_or_else(|| {
                Refusal::setup(format!(
                    "component {} ({}) isn't in the server's cache",
                    pc.repository, pc.digest
                ))
            })?;
        let key = crate::blobs::Blobs::key(
            org,
            &format!("components/{}", hod_pipeline::Published::dir(&pc.digest)),
        )
        .map_err(|e| Refusal::setup(e.to_string()))?;
        let url = app
            .blobs
            .get_url(&key, BLOB_URL_TTL)
            .await
            .map_err(|e| Refusal::setup(format!("component {}: {e}", pc.repository)))?;
        out.push(rp::ComponentFiles {
            digest: pc.digest.clone(),
            files: MessageField::some(rp::Blob {
                key,
                size: row.files_size,
                sha256: row.files_digest.trim_start_matches("sha256:").to_owned(),
                url,
                ..Default::default()
            }),
            ..Default::default()
        });
    }
    Ok(out)
}

/// Stores what the attempt's gateway guard saw. Best effort: the job is
/// complete either way. Rows with a verdict this server doesn't know are
/// dropped, and long strings cut, so a runner can't fill the table.
async fn store_guard(app: &App, org: OrgId, job: Uuid, attempt: i32, g: &ir::GuardReport) {
    let cut = |s: &str| s.chars().take(253).collect::<String>();
    let hosts: Vec<hod_store::guards::GuardHost> = g
        .hosts
        .iter()
        .filter(|h| matches!(h.verdict.as_str(), "allowed" | "blocked"))
        .map(|h| hod_store::guards::GuardHost {
            origin: cut(&g.origin),
            mode: cut(&g.mode),
            step: i32::try_from(h.step).unwrap_or(i32::MAX),
            name: cut(&h.name),
            address: cut(&h.address),
            port: i32::try_from(h.port).unwrap_or(0),
            protocol: cut(&h.protocol),
            verdict: h.verdict.clone(),
            count: i32::try_from(h.count).unwrap_or(i32::MAX),
        })
        .collect();
    if let Err(e) = app.store.set_guard_hosts(org, job, attempt, &hosts).await {
        tracing::warn!(%job, attempt, error = %Chain(&e), "storing the job's guard report");
    }
}
