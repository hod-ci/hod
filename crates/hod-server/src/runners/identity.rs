//! OIDC identity for steps (design/secrets.md, phase S6). A job whose
//! steps that will run are granted `identity:` is checked when it is
//! assigned, as secrets are: a run from a fork, or a server without an
//! issuer, fails it with `secret` before it starts. Tokens themselves are
//! signed later, per step, when the supervisor asks ([`mint`]): the
//! assignment carries none, as they would expire before a long job's later
//! steps start. Every token signed is recorded.

use std::collections::HashMap;

use hod_api::ReasonCode;
use hod_pipeline::Tri;
use hod_runner_proto::hod::runner::v1 as rp;
use hod_store::OrgId;
use hod_store::oidc::IdentityRelease;
use hod_store::runners::JobLease;
use uuid::Uuid;

use connectrpc::ConnectError;

use super::secrets::Job;
use super::{Refusal, internal};
use crate::App;
use crate::oidc::{LIFETIME, Subject};

/// The steps of `def` that are granted identity and may run: whose `if:`
/// is true for what the server knows (the event, vars, the results of the
/// jobs it needs), or unknown because it reads earlier steps; the job
/// process decides those when it gets to them.
fn granted_steps(
    pipeline: &hod_pipeline::Pipeline,
    def: &hod_pipeline::ir::Job,
    event: &hod_pipeline::ir::Event,
    results: &HashMap<String, hod_pipeline::ir::JobResult>,
) -> Result<Vec<usize>, String> {
    if def.steps.iter().all(|s| s.identities.is_empty()) {
        return Ok(Vec::new());
    }
    let vars = pipeline
        .eval_vars(event)
        .map_err(|e| format!("vars: {e}"))?;
    let ctx = pipeline.context(Some(def), event, &vars, Some(results));
    Ok(def
        .steps
        .iter()
        .enumerate()
        .filter(|(_, s)| !s.identities.is_empty() && may_run(pipeline, s, &ctx))
        .map(|(i, _)| i)
        .collect())
}

/// Whether `job` may have the identities its steps that will run are
/// granted.
pub(super) fn check(app: &App, job: &Job<'_>) -> Result<(), Refusal> {
    let steps =
        granted_steps(job.pipeline, job.def, job.event, job.results).map_err(|e| Refusal {
            code: ReasonCode::Expression,
            message: e,
        })?;
    let Some(&i) = steps.first() else {
        return Ok(());
    };
    let step = &job.def.steps[i];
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

/// Whether `step` may run, for what the server knows (the event, vars, the
/// results of the jobs it needs): its `if:` is true, or unknown because it
/// reads earlier steps, which the job process decides when it gets there.
/// What a step is granted goes only to steps that may run.
pub(super) fn may_run(
    pipeline: &hod_pipeline::Pipeline,
    step: &hod_pipeline::ir::Step,
    ctx: &hod_pipeline::Context,
) -> bool {
    matches!(
        pipeline.condition(step.condition.as_option(), ctx),
        Ok(Tri::True | Tri::Unknown)
    )
}

/// Whether the run is of a pull request from a fork, whose steps get no
/// secrets and no identity.
pub(super) fn from_fork(event: &hod_pipeline::ir::Event) -> bool {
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
    let pipeline = hod_pipeline::ir::Pipeline::decode_from_slice(&data.pipeline_ir)
        .map_err(|e| internal(format!("the run's pipeline is unreadable: {e}")))?;
    let pipeline = hod_pipeline::Pipeline::from_ir(pipeline);
    let event = hod_pipeline::ir::Event::decode_from_slice(&data.event)
        .map_err(|e| internal(format!("the run's event is unreadable: {e}")))?;
    let def = pipeline
        .ir
        .jobs
        .iter()
        .find(|j| j.name == data.job_name)
        .ok_or_else(|| internal(format!("the run's pipeline has no job {:?}", data.job_name)))?;
    let shown = usize::try_from(req.step).unwrap_or(usize::MAX);
    let number = u64::from(req.step) + 1;
    // A component's post is numbered after the job's steps and runs with
    // its own step's grants.
    let index = match shown.checked_sub(def.steps.len()) {
        Some(k) => hod_pipeline::post_steps(def)
            .get(k)
            .copied()
            .unwrap_or(usize::MAX),
        None => shown,
    };
    let step = def.steps.get(index).ok_or_else(|| {
        ConnectError::invalid_argument(format!("job {} has no step {number}", def.name))
    })?;
    let grant = step
        .identities
        .iter()
        .find(|g| g.name == req.name)
        .ok_or_else(|| {
            ConnectError::permission_denied(format!(
                "step {number} isn't granted identity {:?}",
                req.name
            ))
        })?;
    // A step whose `if:` is false for this run doesn't run: it gets no
    // token, as it gets no secrets.
    let results: HashMap<String, hod_pipeline::ir::JobResult> = data
        .needs
        .iter()
        .filter_map(|n| {
            let result = n.result?;
            Some((
                n.name.clone(),
                hod_pipeline::ir::JobResult {
                    result: result.cel_allowed(n.allowed).into(),
                    outputs: super::messages::stored_outputs(&n.outputs)
                        .into_iter()
                        .collect(),
                    ..Default::default()
                },
            ))
        })
        .collect();
    let runs = granted_steps(&pipeline, def, &event, &results).map_err(internal)?;
    if !runs.contains(&index) {
        return Err(ConnectError::permission_denied(format!(
            "step {number} doesn't run in this run, so it gets no OIDC token"
        )));
    }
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
        expires_in_ms: u64::try_from(LIFETIME.as_millis()).unwrap_or(u64::MAX),
        ..Default::default()
    })
}
