//! OIDC identity for steps (docs/design/secrets.md, phase S6). A job whose
//! steps that will run are granted `identity:` is checked when it is
//! assigned, as secrets are: a run from a fork, or a server without an
//! issuer, fails it with `secret` before it starts. Tokens themselves are
//! signed later, per step, when the supervisor asks ([`mint`]): the
//! assignment carries none, as they would expire before a long job's later
//! steps start. Every token signed is recorded.

use kiln_api::ReasonCode;
use kiln_pipeline::Tri;
use kiln_runner_proto::kiln::runner::v1 as rp;
use kiln_store::OrgId;
use kiln_store::oidc::IdentityRelease;
use kiln_store::runners::JobLease;
use uuid::Uuid;

use connectrpc::ConnectError;

use super::secrets::Job;
use super::{Refusal, internal};
use crate::App;
use crate::oidc::{LIFETIME, Subject};

/// Whether `job` may have the identities its steps that will run are
/// granted.
pub(super) fn check(app: &App, job: &Job<'_>) -> Result<(), Refusal> {
    if job.def.steps.iter().all(|s| s.identities.is_empty()) {
        return Ok(());
    }
    let vars = job.pipeline.eval_vars(job.event).map_err(|e| Refusal {
        code: ReasonCode::Expression,
        message: format!("vars: {e}"),
    })?;
    let ctx = job
        .pipeline
        .context(Some(job.def), job.event, &vars, Some(job.results));
    let Some((i, step)) = job.def.steps.iter().enumerate().find(|(_, s)| {
        !s.identities.is_empty()
            && matches!(
                job.pipeline.condition(s.condition.as_option(), &ctx),
                Ok(Tri::True)
            )
    }) else {
        return Ok(());
    };
    let granted = format!("step {} ({}) is granted identity", i + 1, step.name);
    if from_fork(job.event) {
        return Err(Refusal {
            code: ReasonCode::Secret,
            message: format!("runs from forks get no OIDC identity, and {granted}"),
        });
    }
    if app.oidc.is_none() {
        return Err(Refusal::setup(format!(
            "it has no secrets key (secrets.key_file), so it can't sign OIDC tokens; {granted}"
        )));
    }
    Ok(())
}

fn from_fork(event: &kiln_pipeline::ir::Event) -> bool {
    event
        .pull_request
        .as_option()
        .is_some_and(|pr| pr.from_fork)
}

/// Signs the token step `req.step` of `job` is granted as `req.name`, and
/// records it.
pub(super) async fn mint(
    app: &App,
    org: OrgId,
    job: Uuid,
    lease: &JobLease,
    req: &rp::MintIdentityRequest,
) -> Result<rp::MintIdentityResponse, ConnectError> {
    let data = app
        .store
        .assignment_data(org, job)
        .await
        .map_err(internal)?
        .ok_or_else(|| ConnectError::not_found(format!("no job {job}")))?;
    use buffa::Message as _;
    let pipeline = kiln_pipeline::ir::Pipeline::decode_from_slice(&data.pipeline_ir)
        .map_err(|e| internal(format!("the run's pipeline is unreadable: {e}")))?;
    let event = kiln_pipeline::ir::Event::decode_from_slice(&data.event)
        .map_err(|e| internal(format!("the run's event is unreadable: {e}")))?;
    let def = pipeline
        .jobs
        .iter()
        .find(|j| j.name == data.job_name)
        .ok_or_else(|| internal(format!("the run's pipeline has no job {:?}", data.job_name)))?;
    let index = usize::try_from(req.step).unwrap_or(usize::MAX);
    let step = def.steps.get(index).ok_or_else(|| {
        ConnectError::invalid_argument(format!("job {} has no step {}", def.name, req.step + 1))
    })?;
    let grant = step
        .identities
        .iter()
        .find(|g| g.name == req.name)
        .ok_or_else(|| {
            ConnectError::permission_denied(format!(
                "step {} isn't granted identity {:?}",
                req.step + 1,
                req.name
            ))
        })?;
    if from_fork(&event) {
        return Err(ConnectError::permission_denied(
            "runs from forks get no OIDC identity",
        ));
    }
    let issuer = app.oidc.as_ref().ok_or_else(|| {
        ConnectError::failed_precondition(
            "the server has no secrets key (secrets.key_file), so it can't sign OIDC tokens",
        )
    })?;
    let subject = Subject {
        org,
        org_name: &app.org_name,
        project_id: data.project_id,
        project: &data.project,
        event: &event,
        run_id: data.run,
        run_number: data.run_number,
        run_attempt: data.run_attempt,
        job: &data.job_name,
        job_attempt: lease.attempt,
        step: index,
    };
    let now = app.clock.now();
    let jti = Uuid::now_v7();
    let claims = subject.claims(&issuer.url(org), &grant.audience, now, jti);
    let signed = issuer.sign(&claims).await.map_err(internal)?;
    let expires_at = now + LIFETIME;
    app.store
        .record_identity_release(
            org,
            &IdentityRelease {
                job_id: job,
                attempt: lease.attempt,
                step: i32::try_from(index).unwrap_or(i32::MAX),
                name: grant.name.clone(),
                audience: grant.audience.clone(),
                jti,
                kid: signed.kid,
                issued_at: now,
                expires_at,
            },
        )
        .await
        .map_err(internal)?;
    Ok(rp::MintIdentityResponse {
        token: signed.token,
        expires_at_ms: i64::try_from(expires_at.unix_timestamp_nanos() / 1_000_000)
            .unwrap_or(i64::MAX),
        ..Default::default()
    })
}
