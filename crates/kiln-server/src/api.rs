//! `kiln.v1.RunService`: the public API for runs. Every call needs the admin
//! token for now.

use std::sync::Arc;

use connectrpc::{ConnectError, RequestContext, Response, ServiceRequest, ServiceResult};
use kiln_proto::connect::kiln::v1::RunService;
use kiln_proto::kiln::v1::{
    CancelRunRequest, CancelRunResponse, GetLogsRequest, GetLogsResponse, GetRunRequest,
    GetRunResponse, ListRunsRequest, ListRunsResponse, Run, RunJob, TriggerRunRequest,
    TriggerRunResponse,
};
use kiln_store::runs::is_terminal;
use uuid::Uuid;

use crate::{App, scheduler, trigger};

/// Runs per ListRuns page when the caller doesn't say.
const DEFAULT_PAGE: i64 = 50;
/// The most runs per ListRuns page.
const MAX_PAGE: i64 = 500;

pub(crate) struct Runs(pub(crate) Arc<App>);

impl Runs {
    /// The run with its jobs, as the API shows it.
    async fn run(&self, id: Uuid) -> Result<Run, ConnectError> {
        let (run, jobs) = self
            .0
            .store
            .get_run(self.0.org, id)
            .await
            .map_err(internal)?
            .ok_or_else(|| ConnectError::not_found(format!("no run {id}")))?;
        let mut r = to_api(run);
        r.jobs = jobs
            .into_iter()
            .map(|j| RunJob {
                id: j.id.to_string(),
                name: j.name,
                needs: j.needs,
                status: j.status,
                reason: j.reason,
                attempt: j.attempt,
                queued_at_ms: ms(j.queued_at),
                started_at_ms: ms(j.started_at),
                finished_at_ms: ms(j.finished_at),
                ..Default::default()
            })
            .collect();
        Ok(r)
    }
}

impl RunService for Runs {
    // Returning concrete types, as connect-rust's own examples do.
    #[allow(refining_impl_trait)]
    async fn trigger_run(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, TriggerRunRequest>,
    ) -> ServiceResult<TriggerRunResponse> {
        self.0.admin.check(ctx.headers())?;
        let (repo_url, sha, git_ref) = (
            request.repo_url.trim().to_string(),
            request.sha.trim().to_string(),
            request.r#ref.trim().to_string(),
        );
        let id = trigger::trigger(&self.0, &repo_url, &sha, &git_ref)
            .await
            .map_err(|e| match e {
                trigger::Error::Invalid(m) => ConnectError::invalid_argument(m),
                trigger::Error::Fetch(m) => ConnectError::failed_precondition(m),
                trigger::Error::Pipeline(m) => ConnectError::invalid_argument(m),
                trigger::Error::Internal(m) => internal(m),
            })?;
        tracing::info!(run = %id, repo = %repo_url, sha = %sha, "run triggered");
        Response::ok(TriggerRunResponse {
            run: self.run(id).await?.into(),
            ..Default::default()
        })
    }

    #[allow(refining_impl_trait)]
    async fn get_run(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, GetRunRequest>,
    ) -> ServiceResult<GetRunResponse> {
        self.0.admin.check(ctx.headers())?;
        let id = run_id(request.run_id)?;
        Response::ok(GetRunResponse {
            run: self.run(id).await?.into(),
            ..Default::default()
        })
    }

    #[allow(refining_impl_trait)]
    async fn list_runs(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, ListRunsRequest>,
    ) -> ServiceResult<ListRunsResponse> {
        self.0.admin.check(ctx.headers())?;
        let limit = match i64::from(request.page_size) {
            n if n < 0 => return Err(ConnectError::invalid_argument("page_size is negative")),
            0 => DEFAULT_PAGE,
            n => n.min(MAX_PAGE),
        };
        let before = match request.page_token {
            "" => None,
            t => Some(
                Uuid::parse_str(t)
                    .map_err(|_| ConnectError::invalid_argument("invalid page_token"))?,
            ),
        };
        let project = Some(request.project).filter(|p| !p.is_empty());
        let runs = self
            .0
            .store
            .list_runs(self.0.org, project, before, limit + 1)
            .await
            .map_err(internal)?;
        let more = runs.len() as i64 > limit;
        let runs: Vec<Run> = runs.into_iter().take(limit as usize).map(to_api).collect();
        let next_page_token = match runs.last() {
            Some(last) if more => last.id.clone(),
            _ => String::new(),
        };
        Response::ok(ListRunsResponse {
            runs,
            next_page_token,
            ..Default::default()
        })
    }

    #[allow(refining_impl_trait)]
    async fn cancel_run(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, CancelRunRequest>,
    ) -> ServiceResult<CancelRunResponse> {
        self.0.admin.check(ctx.headers())?;
        let id = run_id(request.run_id)?;
        scheduler::cancel_run(&self.0.store, self.0.org, id)
            .await
            .map_err(|e| match e {
                scheduler::Error::NotFound => ConnectError::not_found(format!("no run {id}")),
                e => internal(e),
            })?;
        tracing::info!(run = %id, "run cancelled");
        Response::ok(CancelRunResponse {
            run: self.run(id).await?.into(),
            ..Default::default()
        })
    }

    #[allow(refining_impl_trait)]
    async fn get_logs(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, GetLogsRequest>,
    ) -> ServiceResult<GetLogsResponse> {
        self.0.admin.check(ctx.headers())?;
        let id = run_id(request.run_id)?;
        if request.offset < 0 {
            return Err(ConnectError::invalid_argument("offset is negative"));
        }
        let run = self.run(id).await?;
        let job = run
            .jobs
            .iter()
            .find(|j| j.name == request.job)
            .ok_or_else(|| {
                ConnectError::not_found(format!("run {id} has no job {:?}", request.job))
            })?;
        // No job runs before phase 4, so no log has any bytes yet.
        Response::ok(GetLogsResponse {
            data: Vec::new(),
            next_offset: request.offset,
            complete: is_terminal(&job.status),
            ..Default::default()
        })
    }
}

fn run_id(s: &str) -> Result<Uuid, ConnectError> {
    Uuid::parse_str(s.trim())
        .map_err(|_| ConnectError::invalid_argument(format!("invalid run ID {s:?}")))
}

fn to_api(r: kiln_store::Run) -> Run {
    Run {
        id: r.id.to_string(),
        project: r.project,
        number: r.number,
        status: r.status,
        trigger: r.trigger,
        sha: r.sha,
        r#ref: r.git_ref,
        created_at_ms: ms(Some(r.created_at)),
        started_at_ms: ms(r.started_at),
        finished_at_ms: ms(r.finished_at),
        repo_url: r.repo_url,
        ..Default::default()
    }
}

/// Logs a server-side failure and returns a generic error, so database
/// details don't reach callers.
fn internal(e: impl std::fmt::Display) -> ConnectError {
    tracing::error!(error = %e, "request failed");
    ConnectError::internal("internal error; see the server log")
}

fn ms(t: Option<time::OffsetDateTime>) -> i64 {
    t.map_or(0, |t| (t.unix_timestamp_nanos() / 1_000_000) as i64)
}
