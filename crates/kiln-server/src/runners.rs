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
use kiln_store::runners::{Output, Released};
use kiln_store::{Ending, NewRunner, OrgId, Runner};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::scheduler::{self, Completed, Dispatched};
use crate::{App, blobs::Blobs, cache, logs};

use ir::__buffa::oneof::{job_event, runner_action};

/// How long a runner credential is valid. Credentials aren't renewed before
/// phase 7, so it is long; a runner whose credential lapses registers again.
const CREDENTIAL_TTL: Duration = Duration::from_secs(30 * 24 * 3600);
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
        }
    }
}

/// The service, over the server's state.
pub struct Runners(pub Arc<App>);

/// SHA-256 of a secret: tokens and credentials are stored only hashed.
pub fn hash(secret: &str) -> Vec<u8> {
    Sha256::digest(secret.as_bytes()).to_vec()
}

/// A random secret: 32 bytes, hex.
fn new_secret() -> Result<String, ConnectError> {
    let mut b = [0u8; 32];
    getrandom::fill(&mut b).map_err(|e| internal(format!("random: {e}")))?;
    Ok(hex::encode(b))
}

pub(crate) fn internal(e: impl std::fmt::Display) -> ConnectError {
    tracing::error!(error = %e, "runner service");
    ConnectError::internal("internal error; see the server log")
}

fn parse_uuid(what: &str, s: &str) -> Result<Uuid, ConnectError> {
    s.parse()
        .map_err(|_| ConnectError::invalid_argument(format!("{what} {s:?} is not a UUID")))
}

fn parse_lease(s: &str) -> Result<i64, ConnectError> {
    s.parse()
        .map_err(|_| ConnectError::invalid_argument(format!("lease {s:?} is not a lease ID")))
}

/// How a job ended, from what its runner reports: `success`, `failure` or
/// `cancelled`, and a reason code. The code decides between `failure` and
/// `error` (runner-protocol.md, section 6); a failure without one is a
/// `script` failure.
fn reported_ending(result: &str, code: &str, reason: &str) -> Result<Ending, ConnectError> {
    let bad = |why: String| Err(ConnectError::invalid_argument(why));
    let code = match code {
        "" => None,
        c => match c.parse::<ReasonCode>() {
            Ok(c) => Some(c),
            Err(e) => return bad(e),
        },
    };
    match (result, code) {
        ("success", _) => Ok(Ending::success()),
        ("failure", None) => Ok(Ending::new(ReasonCode::Script, reason)),
        ("failure", Some(c)) if matches!(c.result(), JobResult::Failure | JobResult::Error) => {
            Ok(Ending::new(c, reason))
        }
        ("cancelled", _) => Ok(Ending::new(ReasonCode::Cancelled, reason)),
        ("failure", Some(c)) => bad(format!("reason code {c} isn't a failure")),
        (other, _) => bad(format!(
            "result {other:?}: want success, failure or cancelled"
        )),
    }
}

fn step_outcome(o: &EnumValue<ir::StepOutcome>) -> &'static str {
    use ir::StepOutcome as O;
    match o {
        EnumValue::Known(O::STEP_OUTCOME_SUCCESS) => "success",
        EnumValue::Known(O::STEP_OUTCOME_SKIPPED) => "skipped",
        EnumValue::Known(O::STEP_OUTCOME_CACHED) => "cached",
        EnumValue::Known(O::STEP_OUTCOME_CANCELLED) => "cancelled",
        _ => "failure",
    }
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

/// Writes an ended attempt's log from memory to blob storage, where readers
/// look for it once the attempt has ended, then forgets it. If the write
/// fails, the log stays in memory, so `CompleteJob`'s retry writes it.
/// Nothing to do if this server doesn't have it.
async fn store_log(app: &App, org: OrgId, job: Uuid, attempt: i32) -> Result<(), crate::Error> {
    if let Some(log) = app.logs.read(job, attempt, 0) {
        app.blobs
            .put(&logs::blob_key(org, job, attempt)?, log)
            .await?;
        app.logs.remove(job, attempt);
    }
    Ok(())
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
        && let Err(e) = store_log(app, org, job, attempt).await
    {
        // Nothing retries a release: drop the log rather than keep it
        // in memory for good.
        tracing::warn!(%job, attempt, error = %e, "storing the log of a released attempt");
        app.logs.remove(job, attempt);
    }
    Ok(released)
}

impl Runners {
    fn app(&self) -> &App {
        &self.0
    }

    /// The runner whose credential the request carries.
    async fn runner(&self, ctx: &RequestContext) -> Result<(OrgId, Runner), ConnectError> {
        let token = crate::auth::bearer(ctx.headers())
            .ok_or_else(|| ConnectError::unauthenticated("no runner credential"))?;
        self.app()
            .store
            .runner_by_credential(&hash(token))
            .await
            .map_err(internal)?
            .ok_or_else(|| ConnectError::unauthenticated("unknown or expired runner credential"))
    }

    /// The job and lease a call names, checked against the database: the
    /// lease must be current and held by `runner`.
    async fn leased(
        &self,
        org: OrgId,
        runner: &Runner,
        job_id: &str,
        lease_id: &str,
    ) -> Result<(Uuid, i64, kiln_store::runners::JobLease), ConnectError> {
        let job = parse_uuid("job", job_id)?;
        let lease = parse_lease(lease_id)?;
        let state = self
            .app()
            .store
            .job_lease(org, job)
            .await
            .map_err(internal)?
            .ok_or_else(|| ConnectError::not_found(format!("no job {job}")))?;
        if state.runner != Some(runner.id) || state.lease_seq != lease {
            return Err(ConnectError::failed_precondition(
                "the job's lease is gone: it was given to another runner",
            ));
        }
        Ok((job, lease, state))
    }

    /// Builds the assignment for a job just leased, and starts its log.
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
        let steps = pipeline
            .jobs
            .iter()
            .find(|j| j.name == data.job_name)
            .map(|j| j.steps.iter().map(step_name).collect())
            .unwrap_or_default();
        app.logs.start(job, lease.attempt, steps);
        let (_, access) = cache::job_access(app, org, job).await?;

        let mut needs = Vec::new();
        let mut inputs = Vec::new();
        for n in data.needs {
            if let Some(result) = n.result.map(JobResult::cel) {
                needs.push((
                    n.name.clone(),
                    ir::JobResult {
                        result: result.into(),
                        ..Default::default()
                    },
                ));
            }
            let mut archives = Vec::new();
            for o in n.outputs {
                let url = app
                    .blobs
                    .url(Method::GET, &o.blob_key, BLOB_URL_TTL)
                    .await
                    .map_err(|e| format!("the outputs of {}: {e}", n.name))?;
                archives.push(ir::Blob {
                    key: o.blob_key,
                    size: o.size,
                    sha256: o.sha256,
                    url,
                    ..Default::default()
                });
            }
            if !archives.is_empty() {
                inputs.push((
                    n.name,
                    ir::JobOutputs {
                        archives,
                        ..Default::default()
                    },
                ));
            }
        }
        Ok(ir::JobAssignment {
            job_id: job.to_string(),
            lease_id: lease.seq.to_string(),
            attempt: u32::try_from(lease.attempt).unwrap_or_default(),
            pipeline: MessageField::some(pipeline),
            event: MessageField::some(event),
            job_name: data.job_name,
            needs: needs.into_iter().collect(),
            source: MessageField::some(ir::SourceRef {
                clone_url: data.repo_url,
                sha: data.sha,
                ..Default::default()
            }),
            inputs: inputs.into_iter().collect(),
            cancel_grace_ms: millis(app.runner.cancel_grace),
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
            match self.assignment(org, job, lease).await {
                Ok(a) => {
                    actions.push(action(runner_action::Action::RunJob(Box::new(a))));
                    n += 1;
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
                    )
                    .await
                    .map_err(internal)?;
                    store_log(app, org, job, lease.attempt)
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

fn millis(d: Duration) -> u32 {
    u32::try_from(d.as_millis()).unwrap_or(u32::MAX)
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
        let credential = new_secret()?;
        let registered = self
            .app()
            .store
            .register_runner(
                &hash(&req.registration_token),
                NewRunner {
                    name: req.name.clone(),
                    labels: req.labels,
                    capabilities: req.capabilities,
                    os: req.os,
                    arch: req.arch,
                    version: req.version,
                    slots: i32::try_from(req.slots.max(1)).unwrap_or(1),
                    credential_hash: hash(&credential),
                    credential_ttl: CREDENTIAL_TTL,
                },
            )
            .await
            .map_err(internal)?;
        let Some((org, id)) = registered else {
            return Err(ConnectError::unauthenticated(
                "unknown or expired registration token",
            ));
        };
        tracing::info!(%org, runner = %id, name = %req.name, "runner registered");
        let expires = time::OffsetDateTime::now_utc() + CREDENTIAL_TTL;
        Response::ok(ir::RegisterRunnerResponse {
            runner_id: id.to_string(),
            credential: MessageField::some(ir::Credential {
                token: credential,
                expires_at_ms: i64::try_from(expires.unix_timestamp_nanos() / 1_000_000)
                    .unwrap_or(i64::MAX),
                ..Default::default()
            }),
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
            let lease = parse_lease(&r.lease_id)?;
            listed.insert(job);
            match app
                .store
                .renew_lease(org, runner.id, job, lease, settings.lease_ttl)
                .await
                .map_err(internal)?
            {
                Some(renewed) => {
                    if renewed.started {
                        job_started(app, org, renewed.run).await;
                    }
                    if renewed.cancelled {
                        actions.push(cancel(job, "the run was cancelled"));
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
        let (org, runner) = self.runner(&ctx).await?;
        let req = request.to_owned_message();
        let job = parse_uuid("job", &req.job_id)?;
        let lease = parse_lease(&req.lease_id)?;
        let app = self.app();
        // The one check: the runner holds the lease of a job that hasn't
        // ended. The job is running now, and its lease is renewed.
        let renewed = app
            .store
            .renew_lease(org, runner.id, job, lease, app.runner.lease_ttl)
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
        for e in req.events {
            if !app.logs.is_new(job, renewed.attempt, e.seq) {
                continue;
            }
            // Marked stored only once it is: if a write fails, the runner's
            // retry brings the event again.
            let seq = e.seq;
            match e.event {
                Some(job_event::Event::Log(c)) => {
                    app.logs.append(job, c.offset, &c.data);
                }
                Some(job_event::Event::StepStarted(s)) => {
                    let offset = app.logs.len(job);
                    app.store
                        .step_started(
                            org,
                            job,
                            renewed.attempt,
                            i32::try_from(s.step).unwrap_or(i32::MAX),
                            &app.logs.step_name(job, s.step),
                            at_ms(e.time_ms),
                            i64::try_from(offset).unwrap_or(i64::MAX),
                        )
                        .await
                        .map_err(internal)?;
                }
                Some(job_event::Event::StepFinished(f)) => {
                    app.store
                        .step_finished(
                            org,
                            job,
                            renewed.attempt,
                            i32::try_from(f.step).unwrap_or(i32::MAX),
                            &app.logs.step_name(job, f.step),
                            step_outcome(&f.outcome),
                            // A step that couldn't run has no exit code.
                            (f.exit_code != 0).then_some(f.exit_code),
                            &f.reason,
                            i64::try_from(f.duration_ms).unwrap_or(i64::MAX),
                        )
                        .await
                        .map_err(internal)?;
                }
                None => {}
            }
            app.logs.mark(job, seq);
        }
        Response::ok(ir::PushJobEventsResponse {
            stored_seq: app.logs.last_seq(job),
            cancel: renewed.cancelled,
            ..Default::default()
        })
    }

    async fn complete_job(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, ir::CompleteJobRequest>,
    ) -> ServiceResult<ir::CompleteJobResponse> {
        let (org, runner) = self.runner(&ctx).await?;
        let req = request.to_owned_message();
        let end = reported_ending(&req.result, &req.reason_code, &req.reason)?;
        let (job, lease, state) = self
            .leased(org, &runner, &req.job_id, &req.lease_id)
            .await?;
        let app = self.app();
        // Outputs must be this job's uploads (PrepareUpload), so a runner
        // can't point another job at someone else's blobs.
        let prefix = format!("{org}/outputs/{job}/");
        let mut outputs = Vec::new();
        for b in req
            .outputs
            .as_option()
            .map(|o| o.archives.clone())
            .unwrap_or_default()
        {
            if !b.key.starts_with(&prefix) {
                return Err(ConnectError::invalid_argument(format!(
                    "output {:?} wasn't uploaded for this job",
                    b.key
                )));
            }
            outputs.push(Output {
                blob_key: b.key,
                size: b.size,
                sha256: b.sha256,
            });
        }
        // The runner says which events it sent; a log missing some of
        // them was cut short (or this server restarted while it ran).
        let stored = app.logs.last_seq(job);
        if req.last_seq > stored {
            tracing::warn!(%job, sent = req.last_seq, stored,
                "the job completed before all its events were stored; its log may be incomplete");
        }
        // The log first: once the job has ended, readers look for it in
        // blob storage.
        store_log(app, org, job, state.attempt)
            .await
            .map_err(internal)?;
        let done = scheduler::complete_job(
            &app.store, org, state.run, job, runner.id, lease, &end, &outputs,
        )
        .await
        .map_err(internal)?;
        match done {
            Completed::Done => {
                tracing::info!(%job, runner = %runner.id, result = %end.result,
                    code = ?end.code, "job completed");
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
        let (org, runner) = self.runner(&ctx).await?;
        let req = request.to_owned_message();
        let (job, _, _) = self
            .leased(org, &runner, &req.job_id, &req.lease_id)
            .await?;
        Response::ok(cache::lookup(self.app(), org, job, &req).await?)
    }

    async fn commit_cache(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, ir::CommitCacheRequest>,
    ) -> ServiceResult<ir::CommitCacheResponse> {
        let (org, runner) = self.runner(&ctx).await?;
        let req = request.to_owned_message();
        let (job, _, _) = self
            .leased(org, &runner, &req.job_id, &req.lease_id)
            .await?;
        Response::ok(cache::commit(self.app(), org, job, &req).await?)
    }

    async fn prepare_upload(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, ir::PrepareUploadRequest>,
    ) -> ServiceResult<ir::PrepareUploadResponse> {
        let (org, runner) = self.runner(&ctx).await?;
        let req = request.to_owned_message();
        let job = parse_uuid("job", &req.job_id)?;
        let dir = match req.kind {
            EnumValue::Known(ir::BlobKind::BLOB_KIND_OUTPUTS) => "outputs",
            EnumValue::Known(ir::BlobKind::BLOB_KIND_CACHE) => "cache",
            _ => return Err(ConnectError::invalid_argument("unknown blob kind")),
        };
        let state = self
            .app()
            .store
            .job_lease(org, job)
            .await
            .map_err(internal)?
            .ok_or_else(|| ConnectError::not_found(format!("no job {job}")))?;
        if state.runner != Some(runner.id) || !state.status.is_leased() {
            return Err(ConnectError::failed_precondition(
                "the job isn't leased to this runner",
            ));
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
    lock.release().await?;
    Ok(())
}
