//! Runner messages in and out: checking what a runner reports, and
//! translating between the protocol's messages and the store's rows.

use std::collections::HashMap;
use std::time::Duration;

use buffa::EnumValue;
use connectrpc::ConnectError;
use hod_api::ReasonCode;
use hod_pipeline::ir;
use hod_runner_proto::hod::runner::v1 as rp;
use hod_store::Ending;
use rp::__buffa::oneof::log_chunk;
use uuid::Uuid;

/// What a runner says it is, checked.
pub(super) fn runner_info(
    info: Option<&rp::RunnerInfo>,
) -> Result<hod_store::RunnerInfo, ConnectError> {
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
    Ok(hod_store::RunnerInfo {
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
pub(super) fn credential(token: String, ttl: Duration) -> rp::Credential {
    let expires = time::OffsetDateTime::now_utc() + ttl;
    rp::Credential {
        token,
        expires_at_ms: i64::try_from(expires.unix_timestamp_nanos() / 1_000_000)
            .unwrap_or(i64::MAX),
        ..Default::default()
    }
}

pub(super) fn parse_uuid(what: &str, s: &str) -> Result<Uuid, ConnectError> {
    s.parse()
        .map_err(|_| ConnectError::invalid_argument(format!("{what} {s:?} is not a UUID")))
}

pub(super) fn parse_lease(lease: u64) -> Result<i64, ConnectError> {
    i64::try_from(lease)
        .map_err(|_| ConnectError::invalid_argument(format!("lease {lease} is out of range")))
}

/// The job a job RPC names: its token's, or the call is refused.
pub(super) fn token_job(token: &hod_store::JobToken, job_id: &str) -> Result<Uuid, ConnectError> {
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
pub(super) fn reported_ending(
    outcome: EnumValue<rp::JobOutcome>,
    reason: &str,
) -> Result<Ending, ConnectError> {
    use rp::JobOutcome as O;
    let code = match outcome {
        EnumValue::Known(O::JOB_OUTCOME_SUCCESS) => return Ok(Ending::success()),
        EnumValue::Known(O::JOB_OUTCOME_SCRIPT) => ReasonCode::Script,
        EnumValue::Known(O::JOB_OUTCOME_OOM) => ReasonCode::Oom,
        EnumValue::Known(O::JOB_OUTCOME_MISSING_OUTPUT) => ReasonCode::MissingOutput,
        EnumValue::Known(O::JOB_OUTCOME_BAD_OUTPUT) => ReasonCode::BadOutput,
        EnumValue::Known(O::JOB_OUTCOME_BAD_EXPORT) => ReasonCode::BadExport,
        EnumValue::Known(O::JOB_OUTCOME_POST) => ReasonCode::Post,
        EnumValue::Known(O::JOB_OUTCOME_OUTPUT_CONFLICT) => ReasonCode::OutputConflict,
        EnumValue::Known(O::JOB_OUTCOME_SECRET) => ReasonCode::Secret,
        EnumValue::Known(O::JOB_OUTCOME_EXPRESSION) => ReasonCode::Expression,
        EnumValue::Known(O::JOB_OUTCOME_CONFIG) => ReasonCode::Config,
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
pub(super) fn log_service(c: &rp::LogChunk) -> Option<&str> {
    match &c.stream {
        Some(log_chunk::Stream::Service(s)) => Some(s),
        _ => None,
    }
}

/// The step whose output a chunk of the job's log is; `None` for the setup.
pub(super) fn log_step(c: &rp::LogChunk) -> Option<u32> {
    match &c.stream {
        Some(log_chunk::Stream::Step(i)) => Some(*i),
        _ => None,
    }
}

pub(super) fn step_outcome(o: &EnumValue<ir::StepOutcome>) -> &'static str {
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

/// A run's pipeline, from its stored bytes.
pub(super) fn stored_pipeline(data: &[u8]) -> Result<ir::Pipeline, String> {
    use buffa::Message as _;
    ir::Pipeline::decode_from_slice(data)
        .map_err(|e| format!("the run's pipeline is unreadable: {e}"))
}

/// A run's event, from its stored bytes.
pub(super) fn stored_event(data: &[u8]) -> Result<ir::Event, String> {
    use buffa::Message as _;
    ir::Event::decode_from_slice(data).map_err(|e| format!("the run's event is unreadable: {e}"))
}

/// Job `name` of a run's pipeline.
pub(super) fn job_def<'a>(jobs: &'a [ir::Job], name: &str) -> Result<&'a ir::Job, String> {
    jobs.iter()
        .find(|j| j.name == name)
        .ok_or_else(|| format!("the run's pipeline has no job {name:?}"))
}

/// The display names of job `name`'s steps, by index.
pub(super) fn step_names(pipeline: &ir::Pipeline, name: &str) -> Vec<String> {
    pipeline
        .jobs
        .iter()
        .find(|j| j.name == name)
        .map(hod_pipeline::step_names)
        .unwrap_or_default()
}

/// A completed job's output values, as JSON for the store, once checked
/// against what its steps declare: no other names, the declared types,
/// sizes within the limits the runner also checks.
pub(super) fn checked_outputs<'a>(
    def: &ir::Job,
    outputs: impl IntoIterator<Item = (&'a String, &'a ir::OutputValue)>,
) -> Result<Vec<(String, String)>, String> {
    use hod_pipeline::outputs::{self, MAX_JOB_OUTPUT_BYTES, MAX_OUTPUT_BYTES};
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
pub(super) fn stored_outputs(values: &[(String, String)]) -> HashMap<String, ir::OutputValue> {
    values
        .iter()
        .filter_map(|(name, json)| {
            let v = serde_json::from_str(json).ok()?;
            Some((name.clone(), hod_pipeline::outputs::from_json(&v)?))
        })
        .collect()
}

/// A time in Unix milliseconds, from a runner; now if it is out of range.
pub(super) fn at_ms(ms: i64) -> time::OffsetDateTime {
    time::OffsetDateTime::from_unix_timestamp_nanos(i128::from(ms) * 1_000_000)
        .unwrap_or_else(|_| time::OffsetDateTime::now_utc())
}
