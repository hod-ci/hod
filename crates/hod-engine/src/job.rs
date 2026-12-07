//! One job: deciding whether it runs, preparing it, and running its steps
//! in a workspace of its own.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use hod_api::Chain;
use hod_executor::{JobSpec, OUTPUTS, SECRETS, StepSpec, WORKSPACE};
use hod_pipeline::outputs::{MAX_JOB_OUTPUT_BYTES, MAX_OUTPUT_BYTES};
use hod_pipeline::{Context, Decision, Pipeline, Skip, Tri, VarValues, ir};
use secrecy::ExposeSecret;
use sha2::{Digest, Sha256};

use crate::Masker;
use crate::beneath::{self, Beneath};
use crate::files::Inputs;
use crate::log_file::LogFile;
use crate::matrix::FailFast;
use crate::services::{render_services, service_log};
use crate::{
    Cause, JobReport, JobResult, JobWork, Placement, ReasonCode, RunCtx, RunEvent,
    SERVER_CA_IN_CONTAINER, StepOutcome, StepReport, StepWork, container_name, dep_caches, files,
    placement,
};

/// Decides a job whose needs are done without running it, if it won't run:
/// the run is cancelled, or [`hod_pipeline::decide_job`] skips or fails it.
pub(crate) fn decide(
    pipeline: &Pipeline,
    job: &ir::Job,
    event: &ir::Event,
    vars: &VarValues,
    results: &HashMap<String, ir::JobResult>,
    ctx: &RunCtx,
) -> Option<(ReasonCode, String)> {
    if ctx.opts.cancel.load(Ordering::SeqCst) {
        return Some((ReasonCode::Cancelled, "the run was cancelled".into()));
    }
    match hod_pipeline::decide_job(pipeline, job, event, vars, results) {
        Decision::Run => None,
        Decision::Skip(Skip::Condition, reason) => Some((ReasonCode::Condition, reason)),
        Decision::Skip(Skip::Dependency, reason) => Some((ReasonCode::Dependency, reason)),
        Decision::Fail(reason) => Some((ReasonCode::Expression, reason)),
        Decision::Conflict(reason) => Some((ReasonCode::OutputConflict, reason)),
    }
}

/// Evaluates everything a job needs and picks its executor. `needs` are
/// the names of the jobs whose files it gets, in order.
#[allow(clippy::too_many_arguments)]
pub(crate) fn prepare(
    pipeline: &Pipeline,
    job: &ir::Job,
    event: &ir::Event,
    vars: &VarValues,
    results: &HashMap<String, ir::JobResult>,
    needs: Vec<String>,
    ctx: &RunCtx,
    fail_fast: Option<Arc<FailFast>>,
) -> Result<JobWork, (ReasonCode, String)> {
    let context: Context = pipeline.context(Some(job), event, vars, Some(results));
    let image = pipeline
        .template(job.image.as_option(), &context)
        .map_err(|e| (ReasonCode::Expression, format!("image: {e}")))?
        .0;
    let placement = placement(&job.runs_on, &image, &ctx.opts.default_image)
        .map_err(|e| (ReasonCode::Setup, e))?;
    let (executor, image) = match placement {
        Placement::Docker(image) => (ctx.opts.docker.clone(), image),
        Placement::Host if job.docker => {
            return Err((
                ReasonCode::Config,
                "docker: true needs a container job, and this one runs on the host".into(),
            ));
        }
        Placement::Host if !job.services.is_empty() => {
            return Err((
                ReasonCode::Config,
                "services need a container job, and this one runs on the host".into(),
            ));
        }
        Placement::Host if !job.guards.is_empty() => {
            return Err((
                ReasonCode::Config,
                "guards need a container job, and this one runs on the host: there is no network of the job's own to guard".into(),
            ));
        }
        Placement::Host
            if let Some(step) = job
                .steps
                .iter()
                .find(|s| runs_in_container(s.component.as_option())) =>
        {
            return Err((
                ReasonCode::Config,
                format!(
                    "step {} uses a runs: container component, which needs a container job, and this one runs on the host",
                    step.name
                ),
            ));
        }
        Placement::Host => (ctx.opts.host.clone(), String::new()),
    };
    let services = render_services(pipeline, &job.services, &context)
        .map_err(|e| (ReasonCode::Expression, e))?;
    let hod_env = job_env(job, event, ctx, executor.name() == "docker");
    let mut env = hod_env.clone();
    env.extend(
        render_env(pipeline, &job.env, &context)
            .map_err(|e| (ReasonCode::Expression, format!("env.{e}")))?,
    );

    let eval = pipeline.step_eval(context);
    let guard = guard_work(job, &eval)?;
    let mut steps = Vec::new();
    for (index, step) in job.steps.iter().enumerate() {
        // A step's `if:` and env are evaluated when it's reached, since they
        // may read the steps before it. Here it only decides whether the
        // step may run, and so needs its secrets: unknown means it may.
        let may_run = matches!(
            eval.condition_now(step.condition.as_option()),
            Ok(Tri::True | Tri::Unknown)
        );
        let mut env: Vec<(String, ir::Template)> = step
            .env
            .iter()
            .map(|(k, t)| (k.clone(), t.clone()))
            .collect();
        env.sort_by(|a, b| a.0.cmp(&b.0));
        let (mut secrets, mut secret_names) = (Vec::new(), Vec::new());
        for g in &step.secrets {
            let Some(value) = ctx.opts.secrets.get(&g.name) else {
                // A step that won't run doesn't need its secrets.
                if !may_run {
                    continue;
                }
                return Err((
                    ReasonCode::Secret,
                    format!(
                        "secret {} isn't set; step {} ({}) is granted it",
                        g.name,
                        index + 1,
                        step.name,
                    ),
                ));
            };
            secrets.push(hod_executor::SecretFile {
                // The grant's `as:`, or a template's name for its secret.
                name: hod_pipeline::secret_file(g).to_string(),
                value: value.clone(),
                env: g.env.clone(),
            });
            secret_names.push(g.name.clone());
        }
        if !step.identities.is_empty() && may_run && ctx.opts.identities.is_none() {
            return Err((
                ReasonCode::Secret,
                format!(
                    "nothing here signs OIDC tokens; step {} ({}) is granted identity",
                    index + 1,
                    step.name,
                ),
            ));
        }
        steps.push(StepWork {
            id: step.id.clone(),
            name: step.name.clone(),
            script: step.run.clone(),
            dir: step.dir.clone(),
            condition: step.condition.as_option().cloned(),
            env,
            component: step.component.as_option().cloned(),
            with: component_inputs(step),
            // A component's cache is its component.yaml's to declare.
            cache_inputs: match step.component.as_option() {
                Some(c) => c.cache.as_option().map(|c| c.inputs.clone()),
                None => step.cache.as_option().map(|c| c.inputs.clone()),
            },
            files: step.files.clone(),
            outputs: step
                .outputs
                .iter()
                .map(|o| (o.name.clone(), o.r#type.clone()))
                .collect(),
            git_config: ctx
                .opts
                .step_git_config
                .get(&index)
                .cloned()
                .unwrap_or_default(),
            secrets,
            secret_names,
            identities: step.identities.clone(),
            timeout: (step.timeout_ms > 0).then(|| Duration::from_millis(step.timeout_ms)),
            allow: step.allow_failure.as_option().cloned(),
        });
    }
    let masker = Masker::new(
        steps
            .iter()
            .flat_map(|s| &s.secrets)
            .map(|s| s.value.expose_secret()),
    );
    let mut timeout = if job.timeout_ms > 0 {
        Duration::from_millis(job.timeout_ms)
    } else {
        ctx.opts.job_timeout
    };
    if let Some(max) = ctx.opts.max_job_timeout {
        timeout = timeout.min(max);
    }
    Ok(JobWork {
        name: job.name.clone(),
        needs,
        fail_fast,
        executor,
        image,
        docker: job.docker,
        services,
        env,
        hod_env,
        steps,
        caches: job.dependency_caches.clone(),
        fresh: job.fresh,
        attempt: ctx.attempt,
        retried: 0,
        timeout,
        timed_out: Arc::new(AtomicBool::new(false)),
        posting: Arc::new(AtomicBool::new(false)),
        retry: job.retry.clone(),
        retry_used: Vec::new(),
        allow: job.allow_failure.as_option().cloned(),
        masker,
        eval,
        has_posts: !hod_pipeline::post_steps(job).is_empty(),
        guard,
    })
}

/// The job's gateway guard: its inputs evaluated in the job's context, and
/// the hosts its components name.
fn guard_work(
    job: &ir::Job,
    eval: &hod_pipeline::StepEval,
) -> Result<Option<crate::guard::GuardWork>, (ReasonCode, String)> {
    let Some((g, c)) = job.guards.iter().find_map(|g| {
        let c = g.component.as_option()?;
        c.gateway.then_some((g, c))
    }) else {
        return Ok(None);
    };
    let mut inputs = Vec::new();
    for i in &c.inputs {
        let Some(t) = g.with.get(&i.name) else {
            continue;
        };
        let value = eval.input(t, &i.r#type, &BTreeMap::new()).map_err(|e| {
            (
                ReasonCode::Expression,
                format!("guards: {}: with: {}: {e}", c.origin, i.name),
            )
        })?;
        inputs.push((i.name.clone(), i.r#type.clone(), value));
    }
    let mut hosts = Vec::new();
    for (i, s) in job.steps.iter().enumerate() {
        let Some(sc) = s.component.as_option() else {
            continue;
        };
        for h in &sc.network {
            hosts.push((h.clone(), sc.origin.clone()));
        }
        // Known when the job starts: the pipeline compiler refused a with:
        // for these that reads earlier steps.
        for name in &sc.network_inputs {
            let Some(t) = s.with.get(name) else {
                continue;
            };
            let what = || format!("step {} ({}): with: {name}", i + 1, s.name);
            let value = eval
                .input(t, "string", &BTreeMap::new())
                .map_err(|e| (ReasonCode::Expression, format!("{}: {e}", what())))?;
            // An optional input left empty names no host: the component
            // talks to its own default, from its literal network: list.
            if value.trim().is_empty() {
                continue;
            }
            let host = hod_pipeline::input_host(&value).ok_or_else(|| {
                (
                    ReasonCode::Expression,
                    format!(
                        "{}: {} talks to this input's host, but {value:?} has no host name in it, such as https://registry.example.com/ or registry.example.com",
                        what(),
                        sc.origin
                    ),
                )
            })?;
            hosts.push((host, sc.origin.clone()));
        }
    }
    Ok(Some(crate::guard::GuardWork {
        origin: c.origin.clone(),
        image: c.image.clone(),
        entrypoint: c.entrypoint.clone(),
        inputs,
        hosts,
    }))
}

/// The variables Hod sets for every step of `job`.
fn job_env(
    job: &ir::Job,
    event: &ir::Event,
    ctx: &RunCtx,
    in_docker: bool,
) -> Vec<(String, String)> {
    let path = hod_pipeline::path_name(&job.name);
    let (workspace_var, outputs_var, secrets_var) = if in_docker {
        (
            WORKSPACE.to_string(),
            OUTPUTS.to_string(),
            SECRETS.to_string(),
        )
    } else {
        let host = |dir: &str| ctx.dir.join(dir).join(&path).to_string_lossy().into_owned();
        (host("work"), host("outputs"), host("secrets"))
    };
    let mut env: Vec<(String, String)> = vec![
        ("CI".into(), "true".into()),
        ("HOD".into(), "true".into()),
        ("HOD_RUN_ID".into(), ctx.id.clone()),
        ("HOD_RUN_ATTEMPT".into(), ctx.run_attempt.to_string()),
        ("HOD_JOB".into(), job.name.clone()),
        ("HOD_EVENT".into(), event.r#type.clone()),
        ("HOD_REF".into(), event.r#ref.clone()),
        ("HOD_SHA".into(), event.sha.clone()),
        ("HOD_BRANCH".into(), event.branch.clone()),
        ("HOD_TAG".into(), event.tag.clone()),
        ("HOD_SCHEDULE".into(), event.name.clone()),
        (
            "HOD_BASE_BRANCH".into(),
            event
                .pull_request
                .as_option()
                .map(|pr| pr.base_branch.clone())
                .unwrap_or_default(),
        ),
        ("HOD_WORKSPACE".into(), workspace_var),
        ("HOD_OUTPUTS".into(), outputs_var),
        ("HOD_SECRETS".into(), secrets_var),
    ];
    if in_docker {
        // The mounted .git belongs to another user with rootful Docker.
        env.extend([
            ("GIT_CONFIG_COUNT".into(), "1".into()),
            ("GIT_CONFIG_KEY_0".into(), "safe.directory".into()),
            ("GIT_CONFIG_VALUE_0".into(), "*".into()),
        ]);
        if job.docker {
            env.push(("DOCKER_HOST".into(), hod_executor::DOCKER_HOST.into()));
        }
    }
    env
}

/// Adds `config` to the `GIT_CONFIG_COUNT`/`KEY_n`/`VALUE_n` entries in
/// `env`, after the ones already there.
fn add_git_config(env: &mut Vec<(String, String)>, config: &[(String, String)]) {
    if config.is_empty() {
        return;
    }
    let count = |env: &[(String, String)]| {
        env.iter()
            .rev()
            .find(|(k, _)| k == "GIT_CONFIG_COUNT")
            .and_then(|(_, v)| v.parse::<usize>().ok())
            .unwrap_or(0)
    };
    let mut n = count(env);
    env.retain(|(k, _)| k != "GIT_CONFIG_COUNT");
    for (k, v) in config {
        env.push((format!("GIT_CONFIG_KEY_{n}"), k.clone()));
        env.push((format!("GIT_CONFIG_VALUE_{n}"), v.clone()));
        n += 1;
    }
    env.push(("GIT_CONFIG_COUNT".into(), n.to_string()));
}

/// Renders env templates, sorted by name.
pub(crate) fn render_env(
    pipeline: &Pipeline,
    env: &buffa::__private::HashMap<String, ir::Template>,
    ctx: &Context,
) -> Result<Vec<(String, String)>, String> {
    let mut out = Vec::new();
    for (k, t) in env {
        let (v, _) = pipeline
            .template(Some(t), ctx)
            .map_err(|e| format!("{k}: {e}"))?;
        out.push((k.clone(), v));
    }
    out.sort();
    Ok(out)
}

/// Runs one job to the end. Never panics on step or executor failures; they
/// become the job's result.
pub(crate) fn run_work(work: JobWork, ctx: &RunCtx) -> JobReport {
    let start = Instant::now();
    let job = work.name.clone();
    let reporter = ctx.reporter.clone();
    let masker = work.masker.clone();
    let log = |step: Option<usize>, line: &str, hod: bool| {
        reporter.report(RunEvent::Log {
            job: job.clone(),
            step,
            line: masker.mask(line).into_owned(),
            hod,
        })
    };
    reporter.report(RunEvent::JobStarted {
        job: job.clone(),
        executor: work.executor.name().to_string(),
        image: work.image.clone(),
    });
    // The job's watchdog: once it has run for its timeout, it stops the
    // job's running step, and no later step starts.
    let (done, watch) = mpsc::channel::<()>();
    {
        let (flag, executor, posts, posting) = (
            work.timed_out.clone(),
            work.executor.clone(),
            work.has_posts,
            work.posting.clone(),
        );
        let (container, timeout) = (container_name(ctx, &job, work.attempt), work.timeout);
        let (reporter, name, why) = (ctx.reporter.clone(), job.clone(), work.timeout_reason());
        thread::spawn(move || {
            if watch.recv_timeout(timeout) == Err(mpsc::RecvTimeoutError::Timeout)
                && !posting.load(Ordering::SeqCst)
            {
                flag.store(true, Ordering::SeqCst);
                reporter.report(RunEvent::Log {
                    job: name,
                    step: None,
                    line: format!("hod: {why}: stopping it"),
                    hod: true,
                });
                // Posts run after a timeout, in the job's environment.
                if posts {
                    executor.stop_step(&container);
                } else {
                    executor.interrupt(&container);
                }
            }
        });
    }
    let mut outputs = BTreeMap::new();
    let mut guard = None;
    let (mut code, mut reason, steps) = match execute(&work, ctx, &log, &mut outputs, &mut guard) {
        Ok((code, reason, steps)) => (code, reason, steps),
        // Cancelling removes the job's container, which can make starting
        // it fail: that is the cancel, not a setup error.
        Err(failed) if let Some(why) = work.cancelled(ctx) => (
            Some(ReasonCode::Cancelled),
            format!("{why} ({})", failed.message),
            Vec::new(),
        ),
        Err(failed) => (Some(failed.code), failed.message, Vec::new()),
    };
    drop(done);
    // Stopped by its watchdog (and not cancelled first): it timed out.
    if code == Some(ReasonCode::Cancelled)
        && work.timed_out.load(Ordering::SeqCst)
        && !ctx.opts.cancel.load(Ordering::SeqCst)
    {
        code = Some(ReasonCode::Timeout);
        reason = work.timeout_reason();
    }
    let result = code.map_or(JobResult::Success, ReasonCode::result);
    let mut report = JobReport {
        name: job.clone(),
        result,
        code,
        reason: reason.clone(),
        allowed: false,
        attempts: work.retried + 1,
        duration: Duration::ZERO,
        steps,
        outputs: if code.is_none() {
            outputs
        } else {
            BTreeMap::new()
        },
        guard,
    };
    report.allowed = report
        .cause()
        .is_some_and(|c| hod_pipeline::failure::allowed(work.allow.as_ref(), c));
    let path = hod_pipeline::path_name(&job);
    if !ctx.opts.keep_workspaces {
        let _ = fs::remove_dir_all(ctx.dir.join("work").join(&path));
        let _ = fs::remove_dir_all(ctx.dir.join("outputs").join(&path));
    }
    // Kept workspaces or not, secrets and tokens never outlive their job.
    let _ = fs::remove_dir_all(ctx.dir.join("secrets").join(&path));
    let _ = fs::remove_dir_all(ctx.dir.join("identity").join(&path));
    let _ = fs::remove_dir_all(ctx.dir.join("guards").join(&path));
    report.duration = start.elapsed();
    reporter.report(RunEvent::JobFinished {
        job,
        result,
        reason,
        allowed: report.allowed,
        duration: report.duration,
    });
    report
}

/// How a job ended (`None`: it succeeded), why, and its steps.
type Executed = (Option<ReasonCode>, String, Vec<StepReport>);

/// Writes a line to the job's log: a step's (or the setup's, `None`), and
/// whether Hod itself says it rather than a program.
type Log<'a> = &'a dyn Fn(Option<usize>, &str, bool);

/// Why a job's environment couldn't be prepared: `setup` (the machine's
/// fault, unless said otherwise) or `config` (the job's).
struct SetupFailed {
    code: ReasonCode,
    message: String,
}

impl From<String> for SetupFailed {
    fn from(message: String) -> SetupFailed {
        SetupFailed {
            code: ReasonCode::Setup,
            message,
        }
    }
}

/// Runs a prepared job's steps in a fresh workspace, collecting the values
/// they write to their `outputs:` into `outputs`. An `Err` is a setup or
/// config error; every other way a job ends is in the `Executed`.
fn execute(
    work: &JobWork,
    ctx: &RunCtx,
    log: Log<'_>,
    outputs: &mut BTreeMap<String, ir::OutputValue>,
    guard: &mut Option<ir::GuardReport>,
) -> Result<Executed, SetupFailed> {
    let job = &work.name;
    let path = hod_pipeline::path_name(job);
    let workspace = ctx.dir.join("work").join(&path);
    let _ = fs::remove_dir_all(&workspace);
    fs::create_dir_all(&workspace).map_err(|e| format!("workspace: {e}"))?;
    // `$HOD_OUTPUTS`: outside the workspace, so outputs never show up in
    // `git status`, `files:` or `cache.inputs`.
    let outputs_dir = ctx.dir.join("outputs").join(&path);
    let _ = fs::remove_dir_all(&outputs_dir);
    fs::create_dir_all(&outputs_dir).map_err(|e| format!("outputs directory: {e}"))?;
    ctx.opts
        .source
        .copy_to(&workspace)
        .map_err(|e| format!("copying the source into the workspace: {e}"))?;
    let upstream = match receive_needs(work, ctx, &workspace)? {
        Ok(upstream) => upstream,
        Err(ended) => return Ok(ended),
    };

    let guard_dir = ctx.dir.join("guards").join(&path);
    let mut logs = ctx.dir.join("logs").join(&path);
    if work.retried > 0 {
        logs = logs.join(format!("attempt-{}", work.retried + 1));
    }
    fs::create_dir_all(&logs).map_err(|e| format!("logs: {e}"))?;
    let secrets = if work.steps.iter().any(|s| !s.secrets.is_empty()) {
        let dir = ctx.dir.join("secrets").join(&path);
        private_dir(&dir).map_err(|e| format!("secrets directory: {e}"))?;
        Some(dir)
    } else {
        None
    };
    let identity = if work.steps.iter().any(|s| !s.identities.is_empty()) {
        let dir = ctx.dir.join("identity").join(&path);
        private_dir(&dir).map_err(|e| format!("OIDC token directory: {e}"))?;
        Some(dir)
    } else {
        None
    };
    let in_docker = work.executor.name() == "docker";
    let used: Vec<Option<&ir::Component>> =
        work.steps.iter().map(|s| s.component.as_ref()).collect();
    let (slots, components, steps_dir) = crate::component::prepare(
        &used,
        &ctx.opts.source,
        &ctx.opts.published,
        &ctx.dir.join("components").join(&path),
        &ctx.dir.join("steps").join(&path),
        in_docker,
    )?;
    let spec = JobSpec {
        name: container_name(ctx, job, work.attempt),
        image: work.image.clone(),
        workspace: workspace.clone(),
        git_dir: ctx.opts.source.git_dir.clone(),
        outputs: Some(outputs_dir.clone()),
        secrets,
        identity,
        hide_env: ctx.opts.hide_env.clone(),
        docker: work.docker,
        services: work.services.clone(),
        service_log: service_log(ctx, job, &logs, work.masker.clone()),
        masker: work.masker.clone(),
        components,
        steps_dir,
        images: container_images(work),
        guard: match &work.guard {
            Some(g) => Some(crate::guard::prepare(g, &guard_dir).map_err(guard_dir_failed)?),
            None => None,
        },
    };
    let mut setup_log = LogFile::create(logs.join("00-setup.log"));
    // `hod`: Hod itself says it (dependency caches), not a program
    // (image pulls).
    let mut setup = |line: &str, hod: bool| {
        if let Some(warning) = setup_log.write(&work.masker.mask(line)) {
            log(None, &warning, true);
        }
        log(None, line, hod);
    };
    let mut env = work
        .executor
        .start(&spec, &mut |line| setup(line, false))
        .map_err(|e| SetupFailed {
            // The same on every runner: the image isn't there, say.
            code: match e.kind() {
                hod_executor::ErrorKind::Config => ReasonCode::Config,
                _ => ReasonCode::Setup,
            },
            message: Chain(&e).to_string(),
        })?;
    for s in &work.services {
        ctx.reporter.report(RunEvent::ServiceReady {
            job: job.clone(),
            service: s.name.clone(),
            image: s.image.clone(),
        });
    }
    let mut deps = if ctx.opts.use_cache && !work.fresh {
        let identity = env.identity().to_string();
        dep_caches::DepCaches::prepare(
            &work.caches,
            job,
            &identity,
            &work.env,
            env.as_mut(),
            &workspace,
            &mut |line| setup(line, true),
        )
    } else {
        dep_caches::DepCaches::default()
    };

    let mut run = JobRun {
        work,
        ctx,
        workspace,
        outputs_dir,
        logs,
        upstream,
        log,
        slots,
        exports: crate::component::Exports::default(),
        files: Vec::new(),
        gated: vec![None; work.steps.len()],
    };
    let (mut reports, mut failed) = run.steps(env.as_mut(), &mut deps, outputs);
    let cancelled = reports.iter().any(|s| s.outcome == StepOutcome::Cancelled);
    // Components' posts, whatever happened to the steps (but a run cancel,
    // which removes the job's containers).
    let status = match (&failed, cancelled) {
        (_, true) => "cancelled",
        (Some(_), _) => "failure",
        (None, false) => "success",
    };
    // Posts run beyond the job's timeout: its watchdog lets them be.
    if work.has_posts {
        work.posting.store(true, Ordering::SeqCst);
    }
    let (posts, post_failed) = run.posts(env.as_mut(), &mut deps, status);
    reports.extend(posts);
    if let (None, false, Some(which)) = (&failed, cancelled, post_failed) {
        failed = Some((which, ReasonCode::Post));
    }
    if failed.is_none() && !cancelled {
        deps.save(
            ctx.storage.as_ref(),
            env.as_mut(),
            &run.workspace,
            &ctx.dir.join("stage"),
            &mut |line| setup(line, true),
        );
    }
    // A guard that stopped took the job's only way out with it.
    let guard_gone = env.guard_exited();
    env.finish();
    if let Some(g) = &work.guard {
        *guard = crate::guard::report(&guard_dir, &g.origin, &reports);
    }

    if cancelled {
        let why = work
            .cancelled(ctx)
            .unwrap_or_else(|| "the run was cancelled".into());
        run.keep_files();
        return Ok((Some(ReasonCode::Cancelled), why, reports));
    }
    if let Some(why) = guard_gone {
        run.keep_files();
        return Ok((Some(ReasonCode::Setup), why, reports));
    }
    if let Some((f, code)) = failed {
        let detail = reports
            .iter()
            .filter(|s| !s.allowed)
            .find_map(|s| match &s.outcome {
                StepOutcome::Failure(code) => Some(match &s.oom {
                    Some(oom) => format!(" failed with exit code {code}: {oom}"),
                    None => format!(" failed with exit code {code}"),
                }),
                StepOutcome::Error(e) => Some(format!(" failed: {e}")),
                StepOutcome::TimedOut => Some(" ran out of time".into()),
                _ => None,
            })
            .unwrap_or_else(|| " failed".into());
        run.keep_files();
        return Ok((Some(code), format!("{f}{detail}"), reports));
    }
    match run.store_files(true)? {
        Some((code, why)) => Ok((Some(code), why, reports)),
        None => Ok((None, String::new(), reports)),
    }
}

/// The guard's directory couldn't be written: the machine's fault.
fn guard_dir_failed(e: std::io::Error) -> SetupFailed {
    SetupFailed {
        code: ReasonCode::Setup,
        message: format!("the guard's directory: {e}"),
    }
}

/// Copies the files of the jobs `work` needs into its workspace. Returns
/// their hash, for step cache keys, or how the job ended if they couldn't
/// be fetched or conflict.
fn receive_needs(
    work: &JobWork,
    ctx: &RunCtx,
    workspace: &Path,
) -> Result<Result<Vec<u8>, Executed>, String> {
    let mut received = Vec::new();
    for need in &work.needs {
        let found = match ctx.storage.files(need) {
            Ok(found) => found,
            Err(e) => {
                let reason = format!("fetching the files of {need}: {e}");
                return Ok(Err((Some(ReasonCode::Storage), reason, Vec::new())));
            }
        };
        if let Some(dir) = found.filter(|d| d.is_dir()) {
            received.push((need.as_str(), dir));
        }
    }
    if let Some(conflict) = file_conflict(&received)? {
        return Ok(Err((
            Some(ReasonCode::OutputConflict),
            conflict,
            Vec::new(),
        )));
    }
    let mut upstream = Sha256::new();
    for (need, dir) in &received {
        match beneath::copy_in(dir, workspace, workspace) {
            Ok(()) => {}
            // A link in the workspace (committed, say) where the files go.
            Err(e) if beneath::is_escape(&e) => {
                return Ok(Err((
                    Some(ReasonCode::OutputConflict),
                    format!("the files of {need}: {e}"),
                    Vec::new(),
                )));
            }
            Err(e) => return Err(format!("files of {need}: {e}")),
        }
        upstream.update(format!("needs {need}\n"));
        files::hash_tree(dir, &mut upstream).map_err(|e| format!("files of {need}: {e}"))?;
    }
    Ok(Ok(upstream.finalize().to_vec()))
}

/// A job whose environment has started: what its steps share.
struct JobRun<'a> {
    work: &'a JobWork,
    ctx: &'a RunCtx,
    workspace: PathBuf,
    /// `$HOD_OUTPUTS` on this machine.
    outputs_dir: PathBuf,
    logs: PathBuf,
    /// The hash of the needed jobs' files, for step cache keys.
    upstream: Vec<u8>,
    log: Log<'a>,
    /// Each step's component files, for the steps that run one.
    slots: Vec<Option<crate::component::Slot>>,
    /// What components exported so far.
    exports: crate::component::Exports,
    /// The files components exported, each with what's in it: placed for
    /// the steps granted its secret.
    files: Vec<(ir::ExportFile, secrecy::SecretString)>,
    /// What each step that passed its `if:` and started got: its env and
    /// component inputs, for its post.
    gated: Vec<Option<Gated>>,
}

impl JobRun<'_> {
    /// Runs the steps in order. Returns their reports, and the first step
    /// that failed the job (once one has, the others are skipped) with its
    /// reason code.
    fn steps(
        &mut self,
        env: &mut dyn hod_executor::JobEnv,
        deps: &mut dep_caches::DepCaches,
        outputs: &mut BTreeMap<String, ir::OutputValue>,
    ) -> (Vec<StepReport>, Option<(String, ReasonCode)>) {
        let (work, ctx, job) = (self.work, self.ctx, &self.work.name);
        let mut reports = Vec::new();
        let mut failed: Option<(String, ReasonCode)> = None;
        // What the steps that have an id left for the steps after them.
        let mut states = BTreeMap::new();
        for (i, step) in work.steps.iter().enumerate() {
            let index = i + 1;
            let start = Instant::now();
            let wall = std::time::SystemTime::now();
            let mut gate_failed = false;
            // The files the step's component exported, if it has any.
            let mut collected: Result<Vec<_>, String> = Ok(Vec::new());
            let mut outcome = if work.cancelled(ctx).is_some() {
                StepOutcome::Cancelled
            } else if let Some((f, _)) = &failed {
                StepOutcome::Skipped(format!("{f} failed"))
            } else {
                match gate(work, step, &states) {
                    Err(outcome) => {
                        gate_failed = matches!(outcome, StepOutcome::Error(_));
                        outcome
                    }
                    Ok((step_env, inputs)) => {
                        self.gated[i] = Some((step_env.clone(), inputs.clone()));
                        ctx.reporter.report(RunEvent::StepStarted {
                            job: job.clone(),
                            index,
                            name: step.name.clone(),
                        });
                        self.run_step(
                            i,
                            index,
                            &step_env,
                            &inputs,
                            false,
                            &mut collected,
                            env,
                            deps,
                        )
                    }
                }
            };
            // Checked once the step is over: a stop that lands just after a
            // real error also takes it, which only loses that error's
            // `retry: when: error` to a job being stopped anyway.
            let stopping = !gate_failed && work.cancelled(ctx).is_some();
            let (stopped, why) = while_stopping(outcome, stopping);
            outcome = stopped;
            if let Some(why) = why {
                (self.log)(Some(index), &why, true);
            }
            let duration = start.elapsed();
            self.service_exits(env, index);
            let oom = self.oom_kills(env, index, &outcome);
            // A step that succeeded (or was cached) must have written its
            // outputs; a problem with them fails the job, and neither
            // `retry:` nor `allow_failure:` applies: running it again
            // writes the same.
            let mut bad_output = None;
            let mut own = BTreeMap::new();
            if let Err(why) = &collected
                && matches!(outcome, StepOutcome::Success)
            {
                (self.log)(Some(index), &format!("hod: {why}"), true);
                outcome = StepOutcome::Error(why.clone());
                bad_output = Some(ReasonCode::BadExport);
            }
            if matches!(outcome, StepOutcome::Success | StepOutcome::Cached)
                && let Err((code, why)) = self.read_outputs(i, step, outputs, &mut own)
            {
                (self.log)(Some(index), &format!("hod: {why}"), true);
                outcome = StepOutcome::Error(why);
                bad_output = Some(code);
            }
            let cause = match &outcome {
                _ if bad_output.is_some() => None,
                StepOutcome::Failure(code) if oom.is_some() => Some(Cause::Oom(Some(*code))),
                StepOutcome::Failure(code) => Some(Cause::Failure(Some(*code))),
                StepOutcome::Error(_) => Some(Cause::Failure(None)),
                StepOutcome::TimedOut => Some(Cause::TimedOut),
                _ => None,
            };
            if let (Some(code), None) = (bad_output, &failed) {
                failed = Some((format!("step {index} ({})", step.name), code));
            }
            let allowed =
                cause.is_some_and(|c| hod_pipeline::failure::allowed(step.allow.as_ref(), c));
            if let Some(cause) = cause.filter(|_| !allowed && failed.is_none()) {
                failed = Some((
                    format!("step {index} ({})", step.name),
                    self.failed(gate_failed, cause),
                ));
            }
            if allowed {
                (self.log)(
                    Some(index),
                    "hod: the step failed, which allow_failure allows: going on",
                    true,
                );
            }
            if let (StepOutcome::Success, Ok(new)) = (&outcome, collected) {
                for (f, contents) in new {
                    self.work.masker.add(contents.expose_secret());
                    self.files.retain(|(g, _)| g.path != f.path);
                    self.files.push((f, contents));
                }
            }
            if !step.id.is_empty() {
                states.insert(step.id.clone(), step_state(&outcome, own));
            }
            ctx.reporter.report(RunEvent::StepFinished {
                job: job.clone(),
                index,
                name: step.name.clone(),
                outcome: outcome.clone(),
                allowed,
                duration,
                oom: oom.clone(),
            });
            reports.push(StepReport {
                name: step.name.clone(),
                outcome,
                allowed,
                duration,
                started: wall,
                oom,
            });
        }
        (reports, failed)
    }

    /// Runs the posts of the steps that started, the last step's first,
    /// numbered on from the steps (as [`hod_pipeline::step_names`] names
    /// them). `status` is the job's so far, for `HOD_JOB_STATUS`. Returns
    /// their reports, and the first that failed.
    fn posts(
        &self,
        env: &mut dyn hod_executor::JobEnv,
        deps: &mut dep_caches::DepCaches,
        status: &str,
    ) -> (Vec<StepReport>, Option<String>) {
        let (work, ctx, job) = (self.work, self.ctx, &self.work.name);
        let mut reports = Vec::new();
        let mut failed = None;
        let order = (0..work.steps.len()).rev().filter(|&i| {
            work.steps[i]
                .component
                .as_ref()
                .is_some_and(|c| c.post.is_set())
        });
        for (k, i) in order.enumerate() {
            let step = &work.steps[i];
            let index = work.steps.len() + k + 1;
            let name = format!("post: {}", step.name);
            let start = Instant::now();
            let wall = std::time::SystemTime::now();
            // A run cancel removed the job's containers already (signals.rs):
            // posts run after failures, timeouts and fail_fast, not then.
            let run_cancelled = ctx.opts.cancel.load(Ordering::SeqCst);
            let outcome = match &self.gated[i] {
                _ if run_cancelled => StepOutcome::Skipped("the run was cancelled".into()),
                Some((step_env, inputs)) => {
                    ctx.reporter.report(RunEvent::StepStarted {
                        job: job.clone(),
                        index,
                        name: name.clone(),
                    });
                    let mut step_env = step_env.clone();
                    step_env.push(("HOD_JOB_STATUS".into(), status.into()));
                    self.run_step(
                        i,
                        index,
                        &step_env,
                        inputs,
                        true,
                        &mut Ok(Vec::new()),
                        env,
                        deps,
                    )
                }
                None => StepOutcome::Skipped(format!("step {} didn't run", i + 1)),
            };
            if !matches!(outcome, StepOutcome::Success | StepOutcome::Skipped(_))
                && failed.is_none()
            {
                failed = Some(format!("step {index} ({name})"));
            }
            let duration = start.elapsed();
            let oom = self.oom_kills(env, index, &outcome);
            ctx.reporter.report(RunEvent::StepFinished {
                job: job.clone(),
                index,
                name: name.clone(),
                outcome: outcome.clone(),
                allowed: false,
                duration,
                oom: oom.clone(),
            });
            reports.push(StepReport {
                name,
                outcome,
                allowed: false,
                duration,
                started: wall,
                oom,
            });
        }
        (reports, failed)
    }

    /// Runs step `i` (numbered `index` in reports and logs), or its
    /// component's post, with `step_env` and the component's `inputs`.
    /// The files its component exports go to `collected`.
    #[allow(
        clippy::too_many_arguments,
        reason = "what differs between a step and its post"
    )]
    fn run_step(
        &self,
        i: usize,
        index: usize,
        step_env: &[(String, String)],
        inputs: &[StepInput],
        post: bool,
        collected: &mut Result<Vec<(ir::ExportFile, secrecy::SecretString)>, String>,
        env: &mut dyn hod_executor::JobEnv,
        deps: &mut dep_caches::DepCaches,
    ) -> StepOutcome {
        let (work, ctx, log) = (self.work, self.ctx, self.log);
        let step = &work.steps[i];
        let component = self.slots[i].as_ref().map(|s| (s, inputs));
        let (exports, files) = (&self.exports, self.files.as_slice());
        let (workspace, outputs_dir, logs) = (&self.workspace, &self.outputs_dir, &self.logs);
        let upstream = self.upstream.as_slice();
        // A step granted a secret sealed to its component gets none of what
        // the pipeline could steer it with (design/components.md, section 8):
        // only Hod's own variables, its inputs and its grants. Seals are on
        // the server's names, not the ones the step sees.
        let sealed = step
            .secret_names
            .iter()
            .any(|name| ctx.opts.sealed.contains(name));
        // The job's env, then what components exported, then the step's own
        // (the compiler keeps their names apart).
        let mut user_env: Vec<(String, String)> = if sealed {
            work.hod_env.clone()
        } else {
            work.env.clone()
        };
        let mut script = step.script.clone();
        let mut extra: Vec<(String, String)> = if sealed {
            Vec::new()
        } else {
            exports
                .env
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect()
        };
        let mut timeout = step.timeout;
        if let (Some((slot, inputs)), Some(c), true) = (component, &step.component, post) {
            // A post sees its step's directory as the step left it.
            extra.extend(crate::component::env(slot, inputs));
            let p = c.post.as_option().cloned().unwrap_or_default();
            script = crate::component::script(c, &p.entrypoint);
            timeout = Some(Duration::from_millis(p.timeout_ms));
        } else if let (Some((slot, inputs)), Some(c)) = (component, &step.component) {
            if let Err(e) = crate::component::write_inputs(slot, inputs) {
                return StepOutcome::Error(e);
            }
            extra.extend(crate::component::env(slot, inputs));
            script = crate::component::script(c, &c.entrypoint);
            if c.exports.as_option().is_some_and(|x| !x.files.is_empty()) {
                match env.export_files_dir() {
                    Ok(dir) => extra.push(("HOD_EXPORT_FILES".into(), dir)),
                    Err(e) => return StepOutcome::Error(format!("exported files: {}", Chain(&e))),
                }
            }
        }
        if sealed {
            // Only what Hod adds to it: a post's HOD_JOB_STATUS.
            extra.extend(
                step_env
                    .iter()
                    .filter(|(k, _)| k == "HOD_JOB_STATUS")
                    .cloned(),
            );
        } else {
            extra.extend(step_env.iter().cloned());
        }
        // PATH additions are directories in the job's container: a component
        // in a container of its own keeps its image's PATH.
        if !exports.path.is_empty() && !sealed && !runs_in_container(step.component.as_ref()) {
            match env.base_path() {
                Ok(base) => {
                    extra.push(("PATH".into(), format!("{}:{base}", exports.path.join(":"))))
                }
                Err(e) => return StepOutcome::Error(format!("reading the PATH: {}", Chain(&e))),
            }
        }
        for (k, v) in extra {
            user_env.retain(|(ek, _)| *ek != k);
            user_env.push((k, v));
        }

        let (own_outputs, own_declared, own_exports) =
            step_outputs(component.map(|(slot, _)| slot), step, outputs_dir);
        // A step with secrets or identity is never cached: what it did may
        // depend on them.
        let key = match (&step.cache_inputs, ctx.opts.use_cache && !work.fresh) {
            // Nor is a post: it cleans up after what its step did.
            _ if post || !step.secrets.is_empty() || !step.identities.is_empty() => None,
            (Some(inputs), true) => {
                // Services are part of what the step ran against.
                let identity = match env.services_identity() {
                    "" => env.identity().to_string(),
                    services => format!("{}\n{services}", env.identity()),
                };
                // A component's files, how it runs, and the image it runs in.
                let what = match (component, &step.component) {
                    (Some((slot, _)), Some(c)) => format!(
                        "component {} {} {:?} {} {}",
                        c.origin,
                        slot.hash,
                        c.runs,
                        if post { "post" } else { c.entrypoint.as_str() },
                        env.image_identity(&c.image).unwrap_or_default()
                    ),
                    _ => String::new(),
                };
                match cache_key(
                    &identity, step, &what, &user_env, inputs, upstream, workspace,
                ) {
                    Ok(k) => Some(k),
                    Err(e) => return StepOutcome::Error(format!("step cache: {e}")),
                }
            }
            _ => None,
        };
        if let Some(k) = &key {
            match ctx.storage.cache_get(k) {
                Ok(Some(entry)) => {
                    match restore_entry(&entry, workspace, &own_outputs, own_exports.as_ref()) {
                        Ok(()) => {
                            log(
                                Some(index),
                                &format!(
                                    "cache hit {}: skipped, files and outputs restored",
                                    &k[..12]
                                ),
                                true,
                            );
                            return StepOutcome::Cached;
                        }
                        // A link in the workspace (committed, say) where the
                        // entry's files go. The cache is only a shortcut: the
                        // step runs, and meets the link as its own code would.
                        // What was restored before it the step writes again.
                        Err(Restore::Escaped(e)) => log(
                            Some(index),
                            &format!(
                                "cache hit {}: not restored, {e}; running the step",
                                &k[..12]
                            ),
                            true,
                        ),
                        Err(Restore::Failed(e)) => {
                            return StepOutcome::Error(format!("restoring the cached step: {e}"));
                        }
                    }
                }
                Ok(None) => {}
                // A cache that can't be read only costs time: run the step.
                Err(e) => log(Some(index), &format!("step cache unavailable: {e}"), true),
            }
        }

        // Dependency caches only matter to a step that runs.
        deps.restore(ctx.storage.as_ref(), env, workspace, &mut |line| {
            log(Some(index), line, true)
        });
        let mut file = LogFile::create(logs.join(format!("{index:02}.log")));
        // A grant's git config, with the git config already there, goes out of
        // band: it carries a token.
        let mut secret_env = Vec::new();
        let mut git_config = step.git_config.clone();
        if let (false, Some(ca)) = (git_config.is_empty(), &ctx.opts.server_ca) {
            let path = if env.can_copy() {
                // copy_in puts the file into that directory, under its name.
                if let Err(e) = env.copy_in(&ca.file, SERVER_CA_IN_CONTAINER) {
                    return StepOutcome::Error(format!("the server's CA: {}", Chain(&e)));
                }
                let name = ca
                    .file
                    .file_name()
                    .map_or_else(|| "ca.pem".into(), |n| n.to_string_lossy().into_owned());
                format!("{SERVER_CA_IN_CONTAINER}/{name}")
            } else {
                ca.file.to_string_lossy().into_owned()
            };
            git_config.push((
                format!("http.{}/.sslCAInfo", ca.url.trim_end_matches('/')),
                path,
            ));
        }
        if !git_config.is_empty() {
            let (git, rest): (Vec<_>, Vec<_>) = user_env
                .into_iter()
                .partition(|(k, _)| k.starts_with("GIT_CONFIG_"));
            user_env = rest;
            secret_env = git;
            add_git_config(&mut secret_env, &git_config);
        }
        if !step.secrets.is_empty() || !step.identities.is_empty() {
            warn_of_leftovers(work, step, env, &mut |line| {
                if let Some(warning) = file.write(&work.masker.mask(line)) {
                    log(Some(index), &warning, true);
                }
                log(Some(index), line, true);
            });
        }
        if !step.identities.is_empty() && runs_in_container(step.component.as_ref()) {
            return StepOutcome::Error(
                "a runs: container component can't be granted identity yet; use a runs: job component, or a run: step".into(),
            );
        }
        let delivery = match (&ctx.opts.identities, step.identities.is_empty()) {
            (_, true) => None,
            (None, false) => {
                return StepOutcome::Error("nothing here signs OIDC tokens".into());
            }
            (Some(source), false) => {
                let delivered = env
                    .identity_files()
                    .map_err(|e| Chain(&e).to_string())
                    .and_then(|files| {
                        // `index` counts from 1; the IR, and the server, from 0.
                        crate::identity::deliver(
                            source.clone(),
                            files,
                            work.masker.clone(),
                            &work.name,
                            index.saturating_sub(1),
                            &step.identities,
                        )
                    });
                match delivered {
                    Ok(d) => Some(d),
                    Err(e) => return StepOutcome::Error(e),
                }
            }
        };
        if let Some(d) = &delivery {
            user_env.retain(|(k, _)| k != "HOD_IDENTITY_TOKEN_FILE");
            user_env.push(("HOD_IDENTITY_TOKEN_FILE".into(), d.first_path()));
        }
        let spec = StepSpec {
            index,
            script,
            dir: step.dir.clone(),
            env: user_env,
            secret_env,
            secrets: step.secrets.clone(),
            timeout,
            grace: ctx.opts.stop_grace,
        };
        let mut out = |line: &str| {
            if let Some(warning) = file.write(&work.masker.mask(line)) {
                log(Some(index), &warning, true);
            }
            log(Some(index), line, false);
        };
        // Files components exported for a secret this step is granted are
        // there while it runs, and only then: in the container a `runs:
        // container` component runs in, else in the job's environment.
        let granted: Vec<(&str, &secrecy::SecretString)> = files
            .iter()
            // Matched on the server's name for the secret, whatever name
            // each step sees it by (see for_the_server_secret).
            .filter(|(f, _)| step.secret_names.contains(&f.secret))
            .map(|(f, contents)| (f.path.as_str(), contents))
            .collect();
        let own_container = runs_in_container(step.component.as_ref());
        let mut placed: Vec<String> = Vec::new();
        for (path, contents) in granted.iter().filter(|_| !own_container) {
            if let Err(e) = env.place_file(path, contents) {
                for p in &placed {
                    env.unplace_file(p);
                }
                return StepOutcome::Error(format!("placing {path}: {}", Chain(&e)));
            }
            placed.push((*path).to_string());
        }
        let ran = match &step.component {
            Some(c) if own_container => {
                env.run_component(&c.image, c.user == "root", &granted, &spec, &mut out)
            }
            _ => env.run(&spec, &mut out),
        };
        for p in &placed {
            env.unplace_file(p);
        }
        if let Some(x) = step.component.as_ref().and_then(|c| c.exports.as_option())
            && !x.files.is_empty()
            && !post
        {
            if matches!(&ran, Ok(e) if e.code == 0 && !e.timed_out) {
                *collected = x
                    .files
                    .iter()
                    .map(|f| match env.take_export_file(&f.name) {
                        Ok(Some(v)) => Ok((for_the_server_secret(f, step), v)),
                        Ok(None) => Err(format!(
                            "the component declares the file {} in exports: files, but didn't write $HOD_EXPORT_FILES/{}",
                            f.name, f.name
                        )),
                        Err(e) => Err(format!("exported file {}: {}", f.name, Chain(&e))),
                    })
                    .collect();
            }
            env.clear_export_files();
        }
        for warning in delivery
            .map(crate::identity::Delivery::finish)
            .unwrap_or_default()
        {
            let line = work.masker.mask(&warning).into_owned();
            if let Some(warning) = file.write(&line) {
                log(Some(index), &warning, true);
            }
            log(Some(index), &line, false);
        }
        let exit = match ran {
            Ok(exit) => exit,
            Err(e) => return StepOutcome::Error(Chain(&e).to_string()),
        };
        if exit.timed_out {
            return StepOutcome::TimedOut;
        }
        let code = exit.code;
        if code != 0 {
            return if work.cancelled(ctx).is_some() {
                StepOutcome::Cancelled
            } else {
                StepOutcome::Failure(code)
            };
        }
        if let Some(k) = key {
            store_cache(
                ctx,
                &k,
                step,
                workspace,
                &own_outputs,
                &own_declared,
                own_exports.as_ref(),
            );
        }
        StepOutcome::Success
    }

    /// Reads the outputs `step` declares from `$HOD_OUTPUTS` into
    /// `outputs`, checking their types and sizes.
    fn read_outputs(
        &mut self,
        i: usize,
        step: &StepWork,
        outputs: &mut BTreeMap<String, ir::OutputValue>,
        own: &mut BTreeMap<String, ir::OutputValue>,
    ) -> Result<(), (ReasonCode, String)> {
        // The step's `outputs:` re-declare some of a component's for the
        // job.
        let slot = self.slots[i].as_ref();
        let (dir, declared, _) = step_outputs(slot, step, &self.outputs_dir);
        for (name, ty) in &declared {
            let raw = read_raw(&dir, name)?;
            if !self.work.masker.is_empty()
                && std::str::from_utf8(&raw).is_ok_and(|v| self.work.masker.contains(v))
            {
                return Err((
                    ReasonCode::BadOutput,
                    format!(
                        "output {name} contains a secret; outputs are shown and passed on in the clear"
                    ),
                ));
            }
            let value = parse_output(name, ty, &raw)?;
            own.insert(name.clone(), value);
        }
        for (name, _) in &step.outputs {
            if let Some(v) = own.get(name) {
                outputs.insert(name.clone(), v.clone());
            }
        }
        if let (Some(slot), Some(c)) = (slot, &step.component) {
            self.exports
                .read(slot, c, &self.work.masker)
                .map_err(|e| (ReasonCode::BadExport, e))?;
        }
        let total: usize = outputs.values().map(hod_pipeline::outputs::size).sum();
        if total > MAX_JOB_OUTPUT_BYTES {
            return Err((
                ReasonCode::BadOutput,
                format!(
                    "the job's outputs take {} together, over the limit of {} per job; write large values to files and list them in `files:` instead",
                    kib(total),
                    kib(MAX_JOB_OUTPUT_BYTES)
                ),
            ));
        }
        Ok(())
    }

    /// Reports the services that exited during step `index`.
    fn service_exits(&self, env: &mut dyn hod_executor::JobEnv, index: usize) {
        if self.work.services.is_empty() {
            return;
        }
        for exit in env.service_exits() {
            (self.log)(
                Some(index),
                &format!("hod: service {} exited with code {}", exit.name, exit.code),
                true,
            );
            self.ctx.reporter.report(RunEvent::ServiceExited {
                job: self.work.name.clone(),
                service: exit.name,
                code: exit.code,
            });
        }
    }

    /// After step `index` failed (`outcome`): what the kernel's OOM killer
    /// killed of the job since the last check, logged on the step and
    /// returned for its report. `None` if nothing was, or it can't be told.
    fn oom_kills(
        &self,
        env: &mut dyn hod_executor::JobEnv,
        index: usize,
        outcome: &StepOutcome,
    ) -> Option<String> {
        if !matches!(outcome, StepOutcome::Failure(_)) {
            return None;
        }
        let kills = env.oom_kills();
        for kill in &kills {
            (self.log)(Some(index), &format!("hod: out of memory: {kill}"), true);
        }
        oom_text(&kills)
    }

    /// The reason code of `step`'s failure, which fails the job. A failure
    /// that ends the job (not one a retry or allow_failure takes care of)
    /// cancels its matrix's other instances with `fail_fast`.
    fn failed(&self, gate_failed: bool, cause: Cause) -> ReasonCode {
        if let Some(f) = &self.work.fail_fast
            && self.work.final_failure(cause)
        {
            f.fail(&self.work.name, self.ctx.reporter.as_ref());
        }
        // A step whose `if:` or env couldn't be evaluated never ran.
        if gate_failed {
            ReasonCode::Expression
        } else if cause == Cause::TimedOut {
            ReasonCode::Timeout
        } else if matches!(cause, Cause::Oom(_)) {
            ReasonCode::Oom
        } else {
            ReasonCode::Script
        }
    }

    /// Stores the declared files of the steps that ran, for the jobs that
    /// need this one. `strict` (the job succeeded): a declared file that
    /// doesn't exist fails the job (`missing_output`), as does a storage
    /// error; returns how. Otherwise it stores what exists.
    fn store_files(&self, strict: bool) -> Result<Option<(ReasonCode, String)>, String> {
        let (work, ctx) = (self.work, self.ctx);
        let ran: Vec<(usize, &StepWork)> = work
            .steps
            .iter()
            .enumerate()
            .filter(|(i, s)| self.gated[*i].is_some() && !s.files.is_empty())
            .collect();
        if ran.is_empty() {
            return Ok(None);
        }
        let path = hod_pipeline::path_name(&work.name);
        let staged = ctx.dir.join("stage").join(format!("{path}-files"));
        let _ = fs::remove_dir_all(&staged);
        fs::create_dir_all(&staged).map_err(|e| format!("files: {e}"))?;
        for (i, step) in ran {
            for (code, why) in stage_files(&step.files, &self.workspace, &staged, strict)? {
                let msg = format!("step {} ({}) {why}", i + 1, step.name);
                if strict {
                    let _ = fs::remove_dir_all(&staged);
                    return Ok(Some((code, msg)));
                }
                (self.log)(None, &format!("hod: {msg}: not kept"), true);
            }
        }
        let stored = ctx.storage.put_files(&work.name, &staged);
        let _ = fs::remove_dir_all(&staged);
        Ok(stored
            .err()
            .map(|e| (ReasonCode::Storage, format!("storing files: {e}"))))
    }

    /// Keeps the declared files that exist of a job that didn't succeed,
    /// for people to look at (Buildkite's `artifact_paths`): a fuzzer's
    /// crash, a test report. Nothing here changes how the job ended.
    fn keep_files(&self) {
        let kept = self
            .store_files(false)
            .map(|failed| failed.map(|(_, why)| why));
        if let Ok(Some(why)) | Err(why) = kept {
            (self.log)(None, &format!("hod: keeping the job's files: {why}"), true);
        }
    }
}

/// The first path two needed jobs both put in the workspace with different
/// contents, described for people, or a file one puts where another has a
/// directory. The same file from both is fine.
fn file_conflict(received: &[(&str, PathBuf)]) -> Result<Option<String>, String> {
    // One job's files can't conflict with themselves.
    if received.len() < 2 {
        return Ok(None);
    }
    let mut seen: HashMap<PathBuf, (&str, Vec<u8>)> = HashMap::new();
    for (need, dir) in received {
        let paths = files::walk(dir).map_err(|e| format!("files of {need}: {e}"))?;
        for rel in paths {
            // Streamed: files can be far larger than memory.
            let mut h = Sha256::new();
            files::hash_file(&dir.join(&rel), &mut h)
                .map_err(|e| format!("files of {need}: {e}"))?;
            let content = h.finalize().to_vec();
            if let Some((other, theirs)) = seen.get(&rel) {
                if *theirs != content && other != need {
                    return Ok(Some(format!(
                        "{other} and {need} both have the file {}, with different contents",
                        rel.display()
                    )));
                }
                continue;
            }
            seen.insert(rel, (need, content));
        }
    }
    // A file of one where another has a directory.
    for (rel, (need, _)) in &seen {
        for ancestor in rel.ancestors().skip(1) {
            if let Some((other, _)) = seen.get(ancestor).filter(|(o, _)| o != need) {
                return Ok(Some(format!(
                    "{other} has the file {} where {need} has a directory",
                    ancestor.display()
                )));
            }
        }
    }
    Ok(None)
}

/// Reads output `name`'s bytes from the outputs directory `dir`, beneath
/// its root, refusing one over the size limit.
fn read_raw(dir: &Beneath, name: &str) -> Result<Vec<u8>, (ReasonCode, String)> {
    let path = dir.join(name);
    let (raw, len) = match beneath::read_limited(&path.root, &path.path, MAX_OUTPUT_BYTES) {
        Ok(read) => read,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err((
                ReasonCode::MissingOutput,
                format!(
                    "the step declares the output {name:?}, but didn't write $HOD_OUTPUTS/{name}"
                ),
            ));
        }
        Err(e) => {
            return Err((
                ReasonCode::BadOutput,
                format!("reading output {name:?}: {e}"),
            ));
        }
    };
    let len = usize::try_from(len).unwrap_or(usize::MAX);
    if len > MAX_OUTPUT_BYTES {
        return Err((
            ReasonCode::BadOutput,
            format!(
                "output {name:?} is {}, over the limit of {} per output; write it to a file and list it in `files:` instead",
                kib(len),
                kib(MAX_OUTPUT_BYTES)
            ),
        ));
    }
    Ok(raw)
}

/// Parses output `name` of type `ty`.
fn parse_output(name: &str, ty: &str, raw: &[u8]) -> Result<ir::OutputValue, (ReasonCode, String)> {
    hod_pipeline::outputs::parse(ty, raw).map_err(|e| {
        (
            ReasonCode::BadOutput,
            format!("output {name:?} ({ty}): {e}"),
        )
    })
}

/// A size in KiB, for messages: `41.3 KiB`. Rounded up, so a size just
/// over a limit never reads as the limit itself.
fn kib(bytes: usize) -> String {
    let tenths = bytes.saturating_mul(10).div_ceil(1024);
    if tenths.is_multiple_of(10) {
        format!("{} KiB", tenths / 10)
    } else {
        format!("{}.{} KiB", tenths / 10, tenths % 10)
    }
}

/// Copies declared files from the workspace into `staged`, at the same
/// relative paths. Returns the declared files it couldn't keep, with why
/// (completing "step N (name) ..."): one that doesn't exist, or one a link
/// leads out of the workspace to. Only the first, if `stop_at_missing`. An
/// `Err` is the machine's fault.
fn stage_files(
    files: &[String],
    workspace: &Path,
    staged: &Path,
    stop_at_missing: bool,
) -> Result<Vec<(ReasonCode, String)>, String> {
    let mut problems = Vec::new();
    for o in files {
        let rel = crate::files::relative(o)?;
        let src = workspace.join(&rel);
        let copied = beneath::symlink_metadata(workspace, &src)
            .and_then(|_| beneath::copy_out(workspace, &src, &staged.join(&rel)));
        let problem = match copied {
            Ok(()) => continue,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (
                ReasonCode::MissingOutput,
                format!("declares the file {o:?}, but it doesn't exist"),
            ),
            // The declared path itself, and links inside a copied
            // directory, are copied as links, so an escape is always a link
            // in the declared path's parents (`x/etc` with `x -> /`).
            Err(e) if beneath::is_escape(&e) => (
                ReasonCode::BadOutput,
                format!("declares the file {o:?}, but {}", beneath::ESCAPES),
            ),
            Err(e) => return Err(format!("file {o}: {e}")),
        };
        problems.push(problem);
        if stop_at_missing {
            break;
        }
    }
    Ok(problems)
}

/// What `step` leaves for the steps after it (`steps.<id>`): its result
/// before `allow_failure:` applies, and its outputs if it succeeded.
fn step_state(
    outcome: &StepOutcome,
    outputs: BTreeMap<String, ir::OutputValue>,
) -> hod_pipeline::StepState {
    let result = match outcome {
        StepOutcome::Success | StepOutcome::Cached => "success",
        StepOutcome::Failure(_) | StepOutcome::Error(_) | StepOutcome::TimedOut => "failure",
        StepOutcome::Skipped(_) => "skipped",
        StepOutcome::Cancelled => "cancelled",
    };
    let outputs = if result == "success" {
        outputs
    } else {
        BTreeMap::new()
    };
    hod_pipeline::StepState {
        result: result.into(),
        outputs,
    }
}

/// A component step's input: name, type and value.
type StepInput = (String, String, String);

/// What a step that runs gets once its `if:` passed: its env, and its
/// component's inputs.
type Gated = (Vec<(String, String)>, Vec<StepInput>);

/// Decides whether `step` runs, now that the steps before it have ended,
/// and renders its env: `Err` with its outcome if its `if:` is false
/// (skipped) or its `if:` or env couldn't be evaluated.
fn gate(
    work: &JobWork,
    step: &StepWork,
    states: &BTreeMap<String, hod_pipeline::StepState>,
) -> Result<Gated, StepOutcome> {
    match work.eval.condition(step.condition.as_ref(), states) {
        Ok(Tri::True) => {}
        Ok(_) => {
            return Err(StepOutcome::Skipped(format!(
                "if: {} is false",
                step.condition.as_ref().map_or("", |c| c.source.as_str())
            )));
        }
        Err(e) => return Err(StepOutcome::Error(format!("if: {e}"))),
    }
    // A skipped step's env is never evaluated: it may read fields its `if:`
    // guards, such as `event.pull_request` behind `has(...)`.
    let mut out = Vec::with_capacity(step.env.len());
    for (k, t) in &step.env {
        let (v, _) = work
            .eval
            .template(Some(t), states)
            .map_err(|e| StepOutcome::Error(format!("env.{k}: {e}")))?;
        out.push((k.clone(), v));
    }
    let mut inputs = Vec::with_capacity(step.with.len());
    for (name, ty, t) in &step.with {
        let v = work
            .eval
            .input(t, ty, states)
            .map_err(|e| StepOutcome::Error(format!("with.{name}: {e}")))?;
        if let Err(e) = hod_pipeline::outputs::parse(ty, v.as_bytes()) {
            return Err(StepOutcome::Error(format!(
                "with.{name}: {v:?} isn't a {ty}: {e}"
            )));
        }
        inputs.push((name.clone(), ty.clone(), v));
    }
    Ok((out, inputs))
}

/// Where a step's outputs are, the ones it declares, and where its
/// exports go: a component writes them to a directory of the step's own,
/// anything else to the job's outputs directory. The cache stores what
/// [`JobRun::read_outputs`] reads back from here.
fn step_outputs(
    slot: Option<&crate::component::Slot>,
    step: &StepWork,
    outputs_dir: &Path,
) -> (Beneath, Vec<(String, String)>, Option<Beneath>) {
    match (slot, &step.component) {
        (Some(slot), Some(c)) => (
            slot.step().join("outputs"),
            c.outputs
                .iter()
                .map(|o| (o.name.clone(), o.r#type.clone()))
                .collect(),
            Some(slot.step().join("exports")),
        ),
        _ => (Beneath::root(outputs_dir), step.outputs.clone(), None),
    }
}

/// A file a component exported for one of its secrets, tied to the server's
/// name for that secret instead of the component's: the step that ran it may
/// have been granted it as `{name: GHCR_TOKEN, as: OCI_PASSWORD}` (or a
/// template's caller mapped it), and later steps grant GHCR_TOKEN under
/// names of their own. The compiler checks the step is granted it under the
/// component's name.
fn for_the_server_secret(f: &ir::ExportFile, step: &StepWork) -> ir::ExportFile {
    let mut f = f.clone();
    if let Some(i) = step.secrets.iter().position(|s| s.name == f.secret) {
        f.secret.clone_from(&step.secret_names[i]);
    }
    f
}

/// Whether `c` runs in a container of its own.
fn runs_in_container(c: Option<&ir::Component>) -> bool {
    c.is_some_and(|c| c.runs == ir::ComponentRuns::COMPONENT_RUNS_CONTAINER)
}

/// The images the job's `runs: container` components run in, once each.
fn container_images(work: &JobWork) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for c in work.steps.iter().filter_map(|s| s.component.as_ref()) {
        if runs_in_container(Some(c)) && !out.contains(&c.image) {
            out.push(c.image.clone());
        }
    }
    if let Some(g) = &work.guard
        && !out.contains(&g.image)
    {
        out.push(g.image.clone());
    }
    out
}

/// A component step's inputs with their types, sorted by name.
fn component_inputs(step: &ir::Step) -> Vec<(String, String, ir::Template)> {
    let Some(c) = step.component.as_option() else {
        return Vec::new();
    };
    let mut out: Vec<_> = c
        .inputs
        .iter()
        .filter_map(|i| {
            Some((
                i.name.clone(),
                i.r#type.clone(),
                step.with.get(&i.name)?.clone(),
            ))
        })
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// Creates `dir` and its parent, readable by this user only: a job's
/// secrets directory on the host.
fn private_dir(dir: &Path) -> std::io::Result<()> {
    let mut b = fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
    b.create(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // An existing directory keeps its mode: make sure.
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
        if let Some(parent) = dir.parent() {
            fs::set_permissions(parent, fs::Permissions::from_mode(0o700))?;
        }
    }
    Ok(())
}

/// Why a step cache entry wasn't restored.
enum Restore {
    /// A link where its files go leads out of the job's directories.
    Escaped(String),
    /// The machine's fault.
    Failed(String),
}

/// Puts a step cache entry's `files/` into the workspace and its
/// `outputs/` into the outputs directory.
fn restore_entry(
    entry: &Path,
    workspace: &Path,
    outputs_dir: &Beneath,
    exports: Option<&Beneath>,
) -> Result<(), Restore> {
    let fail = |part: &str, e: std::io::Error| {
        let msg = format!("{part}: {e}");
        if beneath::is_escape(&e) {
            Restore::Escaped(msg)
        } else {
            Restore::Failed(msg)
        }
    };
    let workspace = Beneath::root(workspace);
    for (part, into) in [("files", &workspace), ("outputs", outputs_dir)] {
        let from = entry.join(part);
        if from.is_dir() {
            beneath::copy_in(&from, &into.root, &into.path).map_err(|e| fail(part, e))?;
        }
    }
    // A component's exports, read back after the step as if it had run.
    if let Some(to) = exports
        && entry
            .join("exports")
            .symlink_metadata()
            .is_ok_and(|m| m.is_file())
    {
        beneath::copy_in(&entry.join("exports"), &to.root, &to.path)
            .map_err(|e| fail("exports", e))?;
    }
    Ok(())
}

/// A step's outcome when the job is `stopping` (cancelled, timed out, or
/// cancelled by `fail_fast`): an executor error then is the stop's doing,
/// such as the container removed under the step, so the step was
/// cancelled, as a non-zero exit is ([`run_step`]). Returns the line that
/// logs the error.
fn while_stopping(outcome: StepOutcome, stopping: bool) -> (StepOutcome, Option<String>) {
    match outcome {
        StepOutcome::Error(e) if stopping => (
            StepOutcome::Cancelled,
            Some(format!("hod: {e} (while the job was being stopped)")),
        ),
        other => (other, None),
    }
}

/// The step cache key: what runs it (image ID or host), the script, `dir`,
/// the user's env (not Hod's per-run variables), declared files, the
/// contents of the declared inputs, and the files received from needed jobs.
fn cache_key(
    identity: &str,
    step: &StepWork,
    component: &str,
    env: &[(String, String)],
    inputs: &[String],
    upstream: &[u8],
    workspace: &Path,
) -> Result<String, String> {
    let mut h = Sha256::new();
    h.update(format!(
        "hod step cache v4\n{identity}\n{}\n{}\n{component}\n",
        step.dir, step.script
    ));
    // Hod's own variables are paths and per-run values; every other one
    // is the user's, `HOD_*` names and a component's inputs included.
    let mut env: Vec<&(String, String)> = env
        .iter()
        .filter(|(k, _)| k != "CI" && !hod_pipeline::hod_sets(k) && !k.starts_with("GIT_CONFIG"))
        .collect();
    env.sort();
    for (k, v) in env {
        h.update(format!("env {k}={v}\n"));
    }
    for o in &step.files {
        h.update(format!("output {o}\n"));
    }
    for (name, ty) in &step.outputs {
        h.update(format!("value {name}: {ty}\n"));
    }
    Inputs::new(inputs)?
        .hash(workspace, &mut h)
        .map_err(|e| e.to_string())?;
    h.update(upstream);
    Ok(hex::encode(h.finalize()))
}

/// Stores a successful step's files and outputs under its key, as an
/// entry with `files/` (laid out like the workspace) and `outputs/<name>`.
/// Only outputs that read back correctly are stored. Best effort: a failure
/// only means the next run runs the step again.
fn store_cache(
    ctx: &RunCtx,
    key: &str,
    step: &StepWork,
    workspace: &Path,
    outputs_dir: &Beneath,
    declared: &[(String, String)],
    exports: Option<&Beneath>,
) {
    let staged = ctx
        .dir
        .join("stage")
        .join(format!("{key}-{:?}", thread::current().id()));
    let _ = fs::remove_dir_all(&staged);
    let outputs = staged.join("outputs");
    let ok = fs::create_dir_all(&outputs).is_ok()
        && fs::create_dir_all(staged.join("files")).is_ok()
        && stage_files(&step.files, workspace, &staged.join("files"), true)
            .is_ok_and(|missing| missing.is_empty())
        && declared.iter().all(|(name, ty)| {
            read_raw(outputs_dir, name).is_ok_and(|raw| {
                parse_output(name, ty, &raw).is_ok() && fs::write(outputs.join(name), raw).is_ok()
            })
        })
        // The exports' contents, as the step's read them: a link (beneath
        // the steps directory) would be dangling in the entry.
        && exports.is_none_or(|e| {
            beneath::open(&e.root, &e.path).is_ok_and(|mut from| {
                fs::File::create(staged.join("exports"))
                    .and_then(|mut to| std::io::copy(&mut from, &mut to))
                    .is_ok()
            })
        });
    if ok {
        let _ = ctx.storage.cache_put(key, &staged);
    }
    let _ = fs::remove_dir_all(&staged);
}

/// Before `step`, which has secrets: warns of processes that earlier
/// steps left running, which can read them (design/secrets.md, section
/// 3). Steps share the job's environment: the job is the boundary.
fn warn_of_leftovers(
    work: &JobWork,
    step: &StepWork,
    env: &mut dyn hod_executor::JobEnv,
    log: &mut dyn FnMut(&str),
) {
    let left = env.leftovers();
    if left.is_empty() {
        return;
    }
    let mut by_step: BTreeMap<Option<usize>, Vec<String>> = BTreeMap::new();
    for l in left {
        by_step.entry(l.step).or_default().push(l.command);
    }
    let from: Vec<String> = by_step
        .into_iter()
        .map(|(step, commands)| {
            // Steps are numbered from 1.
            let earlier = step.and_then(|n| work.steps.get(n.checked_sub(1)?));
            let whose = match earlier {
                Some(s) => format!("step {:?}", s.name),
                None => "an earlier step".to_string(),
            };
            format!("{whose}: {}", commands.join(", "))
        })
        .collect();
    // The server's names, as the pipeline grants them, not the `as:` ones.
    let names: Vec<&str> = step.secret_names.iter().map(String::as_str).collect();
    log(&format!(
        "hod: warning: processes earlier steps left running can read this step's secrets ({}): {}. \
         To keep a secret from them, give the step that needs it a job of its own",
        names.join(", "),
        from.join("; ")
    ));
}

/// `kills` for a step's report and the job's reason: what was killed,
/// where and why, and what to do about it. `None` without kills.
fn oom_text(kills: &[hod_executor::OomKill]) -> Option<String> {
    if kills.is_empty() {
        return None;
    }
    let what: Vec<String> = kills.iter().map(ToString::to_string).collect();
    let hint = if kills.iter().all(|k| k.limit) {
        "use less memory, or raise the limit"
    } else {
        "run fewer jobs at once on this machine, or give it more memory or swap"
    };
    Some(format!("{}; {hint}", what.join("; ")))
}

#[cfg(test)]
mod tests {
    #[test]
    fn an_executor_error_while_stopping_is_a_cancel() {
        use super::{StepOutcome, while_stopping};
        let error = || StepOutcome::Error("no such container".into());
        let (outcome, why) = while_stopping(error(), true);
        assert_eq!(outcome, StepOutcome::Cancelled);
        assert_eq!(
            why.as_deref(),
            Some("hod: no such container (while the job was being stopped)")
        );
        assert_eq!(while_stopping(error(), false), (error(), None));
        let failed = StepOutcome::Failure(1);
        assert_eq!(while_stopping(failed.clone(), true), (failed, None));
    }

    use super::*;

    #[test]
    fn oom_text_says_what_was_killed_where_and_what_to_do() {
        use hod_executor::{OomKill, OomPlace};
        assert_eq!(oom_text(&[]), None);
        let kill = |place, processes, limit| OomKill {
            place,
            processes,
            at_least: false,
            limit,
        };
        assert_eq!(
            oom_text(&[kill(OomPlace::Job, 1, false)]).unwrap(),
            "the kernel killed 1 process in the job's container because the machine ran out of memory; run fewer jobs at once on this machine, or give it more memory or swap"
        );
        assert_eq!(
            oom_text(&[
                kill(OomPlace::Service("db".into()), 2, true),
                OomKill {
                    at_least: true,
                    ..kill(OomPlace::Docker, 1, false)
                },
            ])
            .unwrap(),
            "the kernel killed 2 processes in service db because it reached a memory limit; the kernel killed at least 1 process in the job's Docker daemon or its containers because the machine ran out of memory; run fewer jobs at once on this machine, or give it more memory or swap"
        );
        assert!(
            oom_text(&[kill(OomPlace::Component("b:1".into()), 1, true)])
                .unwrap()
                .ends_with("in the component container from b:1 because it reached a memory limit; use less memory, or raise the limit")
        );
    }

    #[test]
    fn git_config_is_added_after_whats_there() {
        let mut env = vec![
            ("GIT_CONFIG_COUNT".to_string(), "1".to_string()),
            ("GIT_CONFIG_KEY_0".into(), "safe.directory".into()),
            ("GIT_CONFIG_VALUE_0".into(), "*".into()),
        ];
        add_git_config(&mut env, &[("a.b".into(), "c".into())]);
        assert_eq!(
            env,
            [
                ("GIT_CONFIG_KEY_0".to_string(), "safe.directory".to_string()),
                ("GIT_CONFIG_VALUE_0".into(), "*".into()),
                ("GIT_CONFIG_KEY_1".into(), "a.b".into()),
                ("GIT_CONFIG_VALUE_1".into(), "c".into()),
                ("GIT_CONFIG_COUNT".into(), "2".into()),
            ]
        );
        let mut none = vec![];
        add_git_config(&mut none, &[("x".into(), "y".into())]);
        assert_eq!(
            none.last().unwrap(),
            &("GIT_CONFIG_COUNT".into(), "1".into())
        );
    }
}
