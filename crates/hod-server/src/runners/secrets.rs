//! Releasing stored secrets to a job when it is assigned
//! (design/secrets.md, section 5). Every step the job will run that is
//! granted a secret needs it: the run mustn't be a fork's, the secret must be
//! set for the project or org-wide, and its rule must hold for the run's
//! event. Otherwise the job fails with `secret` before it starts. What is
//! released is recorded, per secret, step and attempt.

use std::collections::{BTreeMap, HashMap};

use hod_api::ReasonCode;
use hod_pipeline::{Context, Pipeline, Tri, VarValues, ir};
use hod_runner_proto::hod::runner::v1 as rp;
use hod_store::OrgId;
use hod_store::secrets::{Release, SealedRow};
use secrecy::ExposeSecret;
use uuid::Uuid;

use super::Refusal;
use crate::App;
use crate::secrets::SecretContext;

/// What the job is: which job and attempt, of which project.
pub(super) struct Job<'a> {
    pub org: OrgId,
    pub id: Uuid,
    pub attempt: i32,
    pub project_id: Uuid,
    pub project: &'a str,
    pub pipeline: &'a Pipeline,
    pub def: &'a ir::Job,
    pub event: &'a ir::Event,
    pub results: &'a HashMap<String, ir::JobResult>,
}

/// The secrets `job`'s steps are granted, each once, with the releases to
/// record once the assignment is built ([`record`]), or why the job can't
/// have them.
pub(super) async fn release(
    app: &App,
    job: &Job<'_>,
) -> Result<(Vec<rp::SecretValue>, Vec<Release>), Refusal> {
    if job.def.steps.iter().all(|s| s.secrets.is_empty()) {
        return Ok(Default::default());
    }
    // The job process fails on vars that don't evaluate too, the same way.
    let vars = job.pipeline.eval_vars(job.event).map_err(|e| Refusal {
        code: ReasonCode::Expression,
        message: format!("vars: {e}"),
    })?;
    let ctx = job
        .pipeline
        .context(Some(job.def), job.event, &vars, Some(job.results));
    let grants = granted(job, &ctx);
    let Some((first, _)) = grants.iter().next() else {
        return Ok(Default::default());
    };
    if job
        .event
        .pull_request
        .as_option()
        .is_some_and(|pr| pr.from_fork)
    {
        return Err(denied(format!(
            "runs from forks get no secrets, and {}",
            granted_to(first, &grants[first], job.def)
        )));
    }
    // The server's configuration, not the pipeline's fault: an error.
    let Some(keyring) = app.secrets.as_ref() else {
        return Err(Refusal::setup(format!(
            "it has no secrets key (secrets.key_file), so it can't release secrets; {}",
            granted_to(first, &grants[first], job.def)
        )));
    };
    let mut values = Vec::new();
    let mut releases = Vec::new();
    for (name, steps) in &grants {
        let row = app
            .store
            .find_secret(job.org, job.project_id, name)
            .await
            .map_err(Refusal::setup)?
            .ok_or_else(|| {
                denied(format!(
                    "secret {name} isn't set for project {} or org-wide; {}",
                    job.project,
                    granted_to(name, steps, job.def)
                ))
            })?;
        if !rule_holds(job, &row)? {
            return Err(denied(format!(
                "secret {name}'s rule `{}` doesn't release it to this run ({}); {}",
                row.rule,
                job.event.r#ref,
                granted_to(name, steps, job.def)
            )));
        }
        if !row.components.is_empty() {
            sealed(app, job, &ctx, &row, steps).await?;
        }
        // The context is what this lookup asked for: a row copied into
        // another secret fails to open.
        let ctx = SecretContext {
            org: job.org,
            project: row.project_id,
            name,
            version: row.version,
        };
        let plain = keyring
            .open(ctx, &row.sealed)
            .await
            .map_err(|e| Refusal::setup(format!("opening secret {name}: {e}")))?;
        let value = std::str::from_utf8(plain.expose_secret())
            .map_err(|_| denied(format!("secret {name} isn't UTF-8 text")))?
            .to_string();
        values.push(rp::SecretValue {
            name: name.clone(),
            value,
            sealed: !row.components.is_empty(),
            ..Default::default()
        });
        for &step in steps {
            releases.push(Release {
                job_id: job.id,
                attempt: job.attempt,
                step: i32::try_from(step).map_err(|_| Refusal::setup("too many steps"))?,
                project_id: row.project_id,
                secret_name: name.clone(),
                version: row.version,
            });
        }
    }
    Ok((values, releases))
}

/// Records releases in the audit trail: the job's assignment holds the
/// values and is about to be sent.
pub(super) async fn record(app: &App, org: OrgId, releases: &[Release]) -> Result<(), Refusal> {
    for r in releases {
        app.store
            .record_secret_release(org, r)
            .await
            .map_err(Refusal::setup)?;
    }
    Ok(())
}

/// The secrets the job's steps that may run are granted, by name, with the
/// steps' indexes. A step whose `if:` is false for what the server knows
/// (the event, vars, the results of the jobs it needs) doesn't run and needs
/// nothing; the job process decides the same way. One whose `if:` reads
/// earlier steps (`steps.<id>`) is unknown here and may run, so it gets its
/// secrets and the job process decides. A step's `if:` that doesn't
/// evaluate fails the job there, as `expression`.
fn granted(job: &Job<'_>, ctx: &Context) -> BTreeMap<String, Vec<usize>> {
    let mut out: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (i, step) in job.def.steps.iter().enumerate() {
        if step.secrets.is_empty()
            || !matches!(
                job.pipeline.condition(step.condition.as_option(), ctx),
                Ok(Tri::True | Tri::Unknown)
            )
        {
            continue;
        }
        for g in &step.secrets {
            out.entry(g.name.clone()).or_default().push(i);
        }
    }
    out
}

/// Whether a secret's rule holds for the job's event; an empty rule always
/// does. The rule sees `event` only, as `hod secret set --rule` checked.
fn rule_holds(job: &Job<'_>, row: &SealedRow) -> Result<bool, Refusal> {
    if row.rule.is_empty() {
        return Ok(true);
    }
    let ctx = job.pipeline.context(
        None,
        job.event,
        &VarValues::default(),
        Some(&HashMap::new()),
    );
    let rule = ir::Expr {
        source: row.rule.clone(),
        ..Default::default()
    };
    match job.pipeline.condition(Some(&rule), &ctx) {
        Ok(Tri::True) => Ok(true),
        Ok(_) => Ok(false),
        Err(e) => Err(denied(format!(
            "secret {}'s rule `{}` couldn't be evaluated: {e}",
            row.name, row.rule
        ))),
    }
}

/// "step 2 (publish) is granted NAME", naming the first step.
fn granted_to(name: &str, steps: &[usize], def: &ir::Job) -> String {
    let first = steps.first().copied().unwrap_or_default();
    let step = def.steps.get(first).map_or("", |s| s.name.as_str());
    let more = match steps.len() {
        0 | 1 => String::new(),
        2 => " (and 1 more step)".into(),
        n => format!(" (and {} more steps)", n - 1),
    };
    format!("step {} ({step}) is granted {name}{more}", first + 1)
}

/// The seal (design/components.md, section 8): a secret sealed to
/// published components goes only to steps that run one of them in a
/// container of its own, and those steps may not set env: or dir:, so
/// `LD_PRELOAD` or `NODE_OPTIONS` can't turn it into code of the pipeline's
/// choosing holding the secret. The engine gives them none of the job's
/// env: or earlier exports either (the assignment marks the secret
/// sealed). A runs: job step shares the job's processes, which can read
/// what it holds, so the seal can't hold there. The trigger verified each
/// component's signature under the org's policy.
async fn sealed(
    app: &App,
    job: &Job<'_>,
    ctx: &Context,
    row: &SealedRow,
    steps: &[usize],
) -> Result<(), Refusal> {
    let (name, to) = (row.name.as_str(), row.components.as_slice());
    let policy = crate::components::policy(app, job.org)
        .await
        .map_err(|e| Refusal::setup(e.0))?;
    let prefixes = policy.prefixes().map_err(Refusal::setup)?;
    let repositories: Vec<String> = to.iter().filter_map(|c| prefixes.repository(c)).collect();
    for &i in steps {
        let Some(step) = job.def.steps.get(i) else {
            continue;
        };
        let runs = step
            .component
            .as_option()
            .and_then(|c| c.published.as_option())
            .is_some_and(|pc| repositories.contains(&pc.repository));
        if !runs {
            return Err(denied(format!(
                "secret {name} is released only to steps running {}, and step {} ({}) doesn't run one",
                to.join(" or "),
                i + 1,
                step.name
            )));
        }
        let own_container = step
            .component
            .as_option()
            .is_some_and(|c| c.runs == ir::ComponentRuns::COMPONENT_RUNS_CONTAINER);
        if !own_container {
            return Err(Refusal {
                code: ReasonCode::Config,
                message: format!(
                    "secret {name} is released only to {}, and step {} ({}) runs it with runs: job, inside the job, where earlier steps' processes could read it; the seal holds only for runs: container components",
                    to.join(" or "),
                    i + 1,
                    step.name
                ),
            });
        }
        if !step.env.is_empty() || !step.dir.is_empty() {
            return Err(Refusal {
                code: ReasonCode::Config,
                message: format!(
                    "step {} ({}) gets secret {name}, which is released only to {}: such a step can't set env: or dir:, which could change what the component runs",
                    i + 1,
                    step.name,
                    to.join(" or ")
                ),
            });
        }
        if let Some(c) = step.component.as_option() {
            pinned(job, ctx, row, i, step, c)?;
        }
    }
    Ok(())
}

/// A sealed step's inputs that say where its component sends things: each
/// of the component's destinations, and every input the secret pins, must
/// hold a value the secret pins, or else, for a destination with no pin,
/// its default. Values must be known now, before the job runs: one that
/// reads earlier steps is refused.
fn pinned(
    job: &Job<'_>,
    ctx: &Context,
    row: &SealedRow,
    i: usize,
    step: &ir::Step,
    c: &ir::Component,
) -> Result<(), Refusal> {
    let name = &row.name;
    let step_label = format!("step {} ({})", i + 1, step.name);
    let mut inputs: Vec<(&str, Option<&str>)> = c
        .destinations
        .iter()
        .map(|d| (d.name.as_str(), d.default.as_deref()))
        .collect();
    for input in row.pins.keys() {
        if !inputs.iter().any(|(n, _)| n == input) && c.inputs.iter().any(|x| &x.name == input) {
            inputs.push((input.as_str(), None));
        }
    }
    for (input, default) in inputs {
        let allowed: Vec<&str> = match (row.pins.get(input), default) {
            (Some(pins), _) => pins.iter().map(String::as_str).collect(),
            (None, Some(d)) => vec![d],
            (None, None) => {
                return Err(Refusal {
                    code: ReasonCode::Config,
                    message: format!(
                        "{step_label} gets secret {name}, which is sealed to {}, and input {input} says where {} sends it, but the secret pins no value for it and the component has no default; pin it: hod secret set {name} --component {} --with {input}=<value>",
                        c.origin,
                        c.origin,
                        row.components.join(" --component ")
                    ),
                });
            }
        };
        let value = match step.with.get(input) {
            Some(t) => match job.pipeline.template(Some(t), ctx) {
                Ok((v, true)) => v,
                Ok((_, false)) => {
                    return Err(Refusal {
                        code: ReasonCode::Config,
                        message: format!(
                            "{step_label} gets secret {name}, sealed to {}: its with: {input} reads earlier steps, so it can't be checked against the secret's pins before the job runs; give it a value known when the job starts",
                            c.origin
                        ),
                    });
                }
                Err(e) => {
                    return Err(Refusal {
                        code: ReasonCode::Expression,
                        message: format!("{step_label}: with: {input}: {e}"),
                    });
                }
            },
            None => String::new(),
        };
        if !allowed.contains(&value.as_str()) {
            let what = if row.pins.contains_key(input) {
                "pins it to"
            } else {
                "takes only the component's default"
            };
            return Err(denied(format!(
                "secret {name} is released to {} only with {input} one of the values the secret allows ({what} {}), and {step_label} sets {value:?}",
                c.origin,
                allowed
                    .iter()
                    .map(|v| format!("{v:?}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            )));
        }
    }
    Ok(())
}

fn denied(message: String) -> Refusal {
    Refusal {
        code: ReasonCode::Secret,
        message,
    }
}
