//! One job: deciding whether it runs, preparing it, and running its steps
//! in a workspace of its own.

use std::collections::HashMap;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use kiln_executor::{JobSpec, StepSpec, WORKSPACE};
use kiln_pipeline::{Context, Decision, Pipeline, Skip, Tri, VarValues, ir};
use sha2::{Digest, Sha256};

use crate::files::Inputs;
use crate::matrix::FailFast;
use crate::services::{render_services, service_log};
use crate::{
    Cause, JobReport, JobResult, JobWork, Placement, ReasonCode, RunCtx, RunEvent,
    SERVER_CA_IN_CONTAINER, StepOutcome, StepReport, StepWork, container_name, deps, files,
    placement,
};

/// Decides a job whose needs are done without running it, if it won't run:
/// the run is cancelled, or [`kiln_pipeline::decide_job`] skips or fails it.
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
    match kiln_pipeline::decide_job(pipeline, job, event, vars, results) {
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
                ReasonCode::Setup,
                "docker: true needs a container job, and this one runs on the host".into(),
            ));
        }
        Placement::Host if !job.services.is_empty() => {
            return Err((
                ReasonCode::Setup,
                "services need a container job, and this one runs on the host".into(),
            ));
        }
        Placement::Host => (ctx.opts.host.clone(), String::new()),
    };
    let services = render_services(pipeline, &job.services, &context)
        .map_err(|e| (ReasonCode::Expression, e))?;
    let mut env = job_env(job, event, ctx, executor.name() == "docker");
    env.extend(
        render_env(pipeline, &job.env, &context)
            .map_err(|e| (ReasonCode::Expression, format!("env.{e}")))?,
    );

    let mut steps = Vec::new();
    for (index, step) in job.steps.iter().enumerate() {
        let mut gate = match pipeline.condition(step.condition.as_option(), &context) {
            Ok(Tri::True) => Ok(()),
            Ok(_) => Err(StepOutcome::Skipped(format!(
                "if: {} is false",
                step.condition.as_option().map_or("", |c| c.source.as_str())
            ))),
            Err(e) => Err(StepOutcome::Error(format!("if: {e}"))),
        };
        // A skipped step's env is never evaluated: it may read fields its
        // `if:` guards, such as `event.pull_request` behind `has(...)`.
        let mut env = Vec::new();
        if gate.is_ok() {
            match render_env(pipeline, &step.env, &context) {
                Ok(e) => env = e,
                Err(e) => gate = Err(StepOutcome::Error(format!("env.{e}"))),
            }
        }
        steps.push(StepWork {
            name: step.name.clone(),
            script: step.run.clone(),
            dir: step.dir.clone(),
            env,
            gate,
            cache_inputs: step.cache.as_option().map(|c| c.inputs.clone()),
            files: step.files.clone(),
            git_config: ctx
                .opts
                .step_git_config
                .get(&index)
                .cloned()
                .unwrap_or_default(),
            timeout: (step.timeout_ms > 0).then(|| Duration::from_millis(step.timeout_ms)),
            allow: step.allow_failure.as_option().cloned(),
        });
    }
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
        steps,
        caches: job.dependency_caches.clone(),
        attempt: ctx.attempt,
        retried: 0,
        timeout,
        timed_out: Arc::new(AtomicBool::new(false)),
        retry: job.retry.clone(),
        retry_used: Vec::new(),
        allow: job.allow_failure.as_option().cloned(),
    })
}

/// The variables Kiln sets for every step of `job`.
fn job_env(
    job: &ir::Job,
    event: &ir::Event,
    ctx: &RunCtx,
    in_docker: bool,
) -> Vec<(String, String)> {
    let workspace_var = if in_docker {
        WORKSPACE.to_string()
    } else {
        ctx.dir
            .join("work")
            .join(kiln_pipeline::path_name(&job.name))
            .to_string_lossy()
            .into_owned()
    };
    let mut env: Vec<(String, String)> = vec![
        ("CI".into(), "true".into()),
        ("KILN".into(), "true".into()),
        ("KILN_RUN_ID".into(), ctx.id.clone()),
        ("KILN_RUN_ATTEMPT".into(), ctx.run_attempt.to_string()),
        ("KILN_JOB".into(), job.name.clone()),
        ("KILN_EVENT".into(), event.r#type.clone()),
        ("KILN_REF".into(), event.r#ref.clone()),
        ("KILN_SHA".into(), event.sha.clone()),
        ("KILN_BRANCH".into(), event.branch.clone()),
        ("KILN_TAG".into(), event.tag.clone()),
        ("KILN_SCHEDULE".into(), event.name.clone()),
        (
            "KILN_BASE_BRANCH".into(),
            event
                .pull_request
                .as_option()
                .map(|pr| pr.base_branch.clone())
                .unwrap_or_default(),
        ),
        ("KILN_WORKSPACE".into(), workspace_var),
    ];
    if in_docker {
        // The mounted .git belongs to another user with rootful Docker.
        env.extend([
            ("GIT_CONFIG_COUNT".into(), "1".into()),
            ("GIT_CONFIG_KEY_0".into(), "safe.directory".into()),
            ("GIT_CONFIG_VALUE_0".into(), "*".into()),
        ]);
        if job.docker {
            env.push(("DOCKER_HOST".into(), kiln_executor::DOCKER_HOST.into()));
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
    let log = |step: Option<usize>, line: &str| {
        reporter.report(RunEvent::Log {
            job: job.clone(),
            step,
            line: line.to_string(),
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
        let (flag, executor) = (work.timed_out.clone(), work.executor.clone());
        let (container, timeout) = (container_name(ctx, &job, work.attempt), work.timeout);
        let (reporter, name, why) = (ctx.reporter.clone(), job.clone(), work.timeout_reason());
        thread::spawn(move || {
            if watch.recv_timeout(timeout) == Err(mpsc::RecvTimeoutError::Timeout) {
                flag.store(true, Ordering::SeqCst);
                reporter.report(RunEvent::Log {
                    job: name,
                    step: None,
                    line: format!("kiln: {why}: stopping it"),
                });
                executor.interrupt(&container);
            }
        });
    }
    let (mut code, mut reason, steps) = match execute(&work, ctx, &log) {
        Ok((code, reason, steps)) => (code, reason, steps),
        // Cancelling removes the job's container, which can make starting
        // it fail: that is the cancel, not a setup error.
        Err(reason) if let Some(why) = work.cancelled(ctx) => (
            Some(ReasonCode::Cancelled),
            format!("{why} ({reason})"),
            Vec::new(),
        ),
        Err(reason) => (Some(ReasonCode::Setup), reason, Vec::new()),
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
    };
    report.allowed = report
        .cause()
        .is_some_and(|c| kiln_pipeline::failure::allowed(work.allow.as_ref(), c));
    let workspace = ctx.dir.join("work").join(kiln_pipeline::path_name(&job));
    if !ctx.opts.keep_workspaces {
        let _ = fs::remove_dir_all(&workspace);
    }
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

/// Sends a line of a job's output: for a step (1-based) or the setup.
type Log<'a> = &'a dyn Fn(Option<usize>, &str);

/// Runs a prepared job's steps in a fresh workspace. An `Err` is a setup
/// error; every other way a job ends is in the `Executed`.
fn execute(work: &JobWork, ctx: &RunCtx, log: Log<'_>) -> Result<Executed, String> {
    let job = &work.name;
    let path = kiln_pipeline::path_name(job);
    let workspace = ctx.dir.join("work").join(&path);
    let _ = fs::remove_dir_all(&workspace);
    fs::create_dir_all(&workspace).map_err(|e| format!("workspace: {e}"))?;
    ctx.opts
        .source
        .copy_to(&workspace)
        .map_err(|e| format!("copying the source into the workspace: {e}"))?;
    let upstream = match receive_needs(work, ctx, &workspace)? {
        Ok(upstream) => upstream,
        Err(ended) => return Ok(ended),
    };

    let mut logs = ctx.dir.join("logs").join(&path);
    if work.retried > 0 {
        logs = logs.join(format!("attempt-{}", work.retried + 1));
    }
    fs::create_dir_all(&logs).map_err(|e| format!("logs: {e}"))?;
    let spec = JobSpec {
        name: container_name(ctx, job, work.attempt),
        image: work.image.clone(),
        workspace: workspace.clone(),
        git_dir: ctx.opts.source.git_dir.clone(),
        docker: work.docker,
        services: work.services.clone(),
        service_log: service_log(ctx, job, &logs),
    };
    let mut setup_log = fs::File::create(logs.join("00-setup.log")).ok();
    let mut setup = |line: &str| {
        if let Some(f) = setup_log.as_mut() {
            let _ = writeln!(f, "{line}");
        }
        log(None, line);
    };
    let mut env = work
        .executor
        .start(&spec, &mut setup)
        .map_err(|e| e.to_string())?;
    for s in &work.services {
        ctx.reporter.report(RunEvent::ServiceReady {
            job: job.clone(),
            service: s.name.clone(),
            image: s.image.clone(),
        });
    }
    let mut deps = if ctx.opts.use_cache {
        let identity = env.identity().to_string();
        deps::DepCaches::prepare(
            &work.caches,
            job,
            &identity,
            &work.env,
            env.as_mut(),
            &workspace,
            &mut setup,
        )
    } else {
        deps::DepCaches::default()
    };

    let run = JobRun {
        work,
        ctx,
        workspace,
        logs,
        upstream,
        log,
    };
    let (reports, failed) = run.steps(env.as_mut(), &mut deps);
    let cancelled = reports.iter().any(|s| s.outcome == StepOutcome::Cancelled);
    if failed.is_none() && !cancelled {
        deps.save(
            ctx.storage.as_ref(),
            env.as_mut(),
            &run.workspace,
            &ctx.dir.join("stage"),
            &mut setup,
        );
    }
    env.finish();

    if cancelled {
        let why = work
            .cancelled(ctx)
            .unwrap_or_else(|| "the run was cancelled".into());
        return Ok((Some(ReasonCode::Cancelled), why, reports));
    }
    if let Some((f, code)) = failed {
        let detail = reports
            .iter()
            .filter(|s| !s.allowed)
            .find_map(|s| match &s.outcome {
                StepOutcome::Failure(code) => Some(format!(" failed with exit code {code}")),
                StepOutcome::Error(e) => Some(format!(" failed: {e}")),
                StepOutcome::TimedOut => Some(" ran out of time".into()),
                _ => None,
            })
            .unwrap_or_else(|| " failed".into());
        return Ok((Some(code), format!("{f}{detail}"), reports));
    }
    run.store_files(reports)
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
        files::copy_entry(dir, workspace).map_err(|e| format!("files of {need}: {e}"))?;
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
    logs: PathBuf,
    /// The hash of the needed jobs' files, for step cache keys.
    upstream: Vec<u8>,
    log: Log<'a>,
}

impl JobRun<'_> {
    /// Runs the steps in order. Returns their reports, and the first step
    /// that failed the job (once one has, the others are skipped) with its
    /// reason code.
    fn steps(
        &self,
        env: &mut dyn kiln_executor::JobEnv,
        deps: &mut deps::DepCaches,
    ) -> (Vec<StepReport>, Option<(String, ReasonCode)>) {
        let (work, ctx, job) = (self.work, self.ctx, &self.work.name);
        let mut reports = Vec::new();
        let mut failed: Option<(String, ReasonCode)> = None;
        for (i, step) in work.steps.iter().enumerate() {
            let index = i + 1;
            let start = Instant::now();
            let outcome = if work.cancelled(ctx).is_some() {
                StepOutcome::Cancelled
            } else if let Some((f, _)) = &failed {
                StepOutcome::Skipped(format!("{f} failed"))
            } else if let Err(outcome) = &step.gate {
                outcome.clone()
            } else {
                ctx.reporter.report(RunEvent::StepStarted {
                    job: job.clone(),
                    index,
                    name: step.name.clone(),
                });
                run_step(
                    work,
                    step,
                    index,
                    env,
                    &self.workspace,
                    &self.logs,
                    &self.upstream,
                    deps,
                    ctx,
                    self.log,
                )
            };
            let duration = start.elapsed();
            self.service_exits(env, index);
            let cause = match &outcome {
                StepOutcome::Failure(code) => Some(Cause::Failure(Some(*code))),
                StepOutcome::Error(_) => Some(Cause::Failure(None)),
                StepOutcome::TimedOut => Some(Cause::TimedOut),
                _ => None,
            };
            let allowed =
                cause.is_some_and(|c| kiln_pipeline::failure::allowed(step.allow.as_ref(), c));
            if let Some(cause) = cause.filter(|_| !allowed && failed.is_none()) {
                failed = Some((
                    format!("step {index} ({})", step.name),
                    self.failed(step, cause),
                ));
            }
            if allowed {
                (self.log)(
                    Some(index),
                    "kiln: the step failed, which allow_failure allows: going on",
                );
            }
            ctx.reporter.report(RunEvent::StepFinished {
                job: job.clone(),
                index,
                name: step.name.clone(),
                outcome: outcome.clone(),
                allowed,
                duration,
            });
            reports.push(StepReport {
                name: step.name.clone(),
                outcome,
                allowed,
                duration,
            });
        }
        (reports, failed)
    }

    /// Reports the services that exited during step `index`.
    fn service_exits(&self, env: &mut dyn kiln_executor::JobEnv, index: usize) {
        if self.work.services.is_empty() {
            return;
        }
        for exit in env.service_exits() {
            (self.log)(
                Some(index),
                &format!("kiln: service {} exited with code {}", exit.name, exit.code),
            );
            self.ctx.reporter.report(RunEvent::ServiceExited {
                job: self.work.name.clone(),
                service: exit.name,
                code: exit.code,
            });
        }
    }

    /// The reason code of `step`'s failure, which fails the job. A failure
    /// that ends the job (not one a retry or allow_failure takes care of)
    /// cancels its matrix's other instances with `fail_fast`.
    fn failed(&self, step: &StepWork, cause: Cause) -> ReasonCode {
        if let Some(f) = &self.work.fail_fast
            && self.work.final_failure(cause)
        {
            f.fail(&self.work.name, self.ctx.reporter.as_ref());
        }
        // A step whose `if:` or env couldn't be evaluated never ran.
        if step.gate.is_err() {
            ReasonCode::Expression
        } else if cause == Cause::TimedOut {
            ReasonCode::Timeout
        } else {
            ReasonCode::Script
        }
    }

    /// Stores the declared files of the steps that ran, for the jobs that
    /// need this one.
    fn store_files(&self, reports: Vec<StepReport>) -> Result<Executed, String> {
        let (work, ctx) = (self.work, self.ctx);
        let ran: Vec<(usize, &StepWork)> = work
            .steps
            .iter()
            .enumerate()
            .filter(|(_, s)| s.gate.is_ok() && !s.files.is_empty())
            .collect();
        if ran.is_empty() {
            return Ok((None, String::new(), reports));
        }
        let path = kiln_pipeline::path_name(&work.name);
        let staged = ctx.dir.join("stage").join(format!("{path}-files"));
        let _ = fs::remove_dir_all(&staged);
        fs::create_dir_all(&staged).map_err(|e| format!("files: {e}"))?;
        for (i, step) in ran {
            if let Err(missing) = stage_files(&step.files, &self.workspace, &staged)? {
                let msg = format!(
                    "step {} ({}) declares the file {missing:?}, but it doesn't exist",
                    i + 1,
                    step.name
                );
                let _ = fs::remove_dir_all(&staged);
                return Ok((Some(ReasonCode::MissingOutput), msg, reports));
            }
        }
        let stored = ctx.storage.put_files(&work.name, &staged);
        let _ = fs::remove_dir_all(&staged);
        match stored {
            Ok(()) => Ok((None, String::new(), reports)),
            Err(e) => {
                let reason = format!("storing files: {e}");
                Ok((Some(ReasonCode::Storage), reason, reports))
            }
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

/// Copies declared files from the workspace into `staged`, at the same
/// relative paths. `Ok(Err(path))` names a declared file that doesn't
/// exist.
fn stage_files(
    files: &[String],
    workspace: &Path,
    staged: &Path,
) -> Result<Result<(), String>, String> {
    for o in files {
        let rel = crate::files::relative(o)?;
        let src = workspace.join(&rel);
        if src.symlink_metadata().is_err() {
            return Ok(Err(o.clone()));
        }
        crate::files::copy_entry(&src, &staged.join(&rel)).map_err(|e| format!("file {o}: {e}"))?;
    }
    Ok(Ok(()))
}

#[allow(clippy::too_many_arguments)]
fn run_step(
    work: &JobWork,
    step: &StepWork,
    index: usize,
    env: &mut dyn kiln_executor::JobEnv,
    workspace: &Path,
    logs: &Path,
    upstream: &[u8],
    deps: &mut deps::DepCaches,
    ctx: &RunCtx,
    log: Log<'_>,
) -> StepOutcome {
    let mut user_env: Vec<(String, String)> = work.env.clone();
    for (k, v) in &step.env {
        user_env.retain(|(ek, _)| ek != k);
        user_env.push((k.clone(), v.clone()));
    }

    let key = match (&step.cache_inputs, ctx.opts.use_cache) {
        (Some(inputs), true) => {
            // Services are part of what the step ran against.
            let identity = match env.services_identity() {
                "" => env.identity().to_string(),
                services => format!("{}\n{services}", env.identity()),
            };
            match cache_key(&identity, step, &user_env, inputs, upstream, workspace) {
                Ok(k) => Some(k),
                Err(e) => return StepOutcome::Error(format!("step cache: {e}")),
            }
        }
        _ => None,
    };
    if let Some(k) = &key {
        match ctx.storage.cache_get(k) {
            Ok(Some(entry)) => {
                if entry.is_dir() && files::copy_entry(&entry, workspace).is_err() {
                    return StepOutcome::Error("restoring cached files failed".into());
                }
                log(
                    Some(index),
                    &format!("cache hit {}: skipped, files restored", &k[..12]),
                );
                return StepOutcome::Cached;
            }
            Ok(None) => {}
            // A cache that can't be read only costs time: run the step.
            Err(e) => log(Some(index), &format!("step cache unavailable: {e}")),
        }
    }

    // Dependency caches only matter to a step that runs.
    deps.restore(ctx.storage.as_ref(), env, workspace, &mut |line| {
        log(Some(index), line)
    });
    let mut file = fs::File::create(logs.join(format!("{index:02}.log"))).ok();
    // A grant's git config, with the git config already there, goes out of
    // band: it carries a token.
    let mut secret_env = Vec::new();
    let mut git_config = step.git_config.clone();
    if let (false, Some(ca)) = (git_config.is_empty(), &ctx.opts.server_ca) {
        let path = if env.can_copy() {
            // copy_in puts the file into that directory, under its name.
            if let Err(e) = env.copy_in(&ca.file, SERVER_CA_IN_CONTAINER) {
                return StepOutcome::Error(format!("the server's CA: {e}"));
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
    let spec = StepSpec {
        script: step.script.clone(),
        dir: step.dir.clone(),
        env: user_env,
        secret_env,
        timeout: step.timeout,
        grace: ctx.opts.stop_grace,
    };
    let exit = match env.run(&spec, &mut |line| {
        if let Some(f) = file.as_mut() {
            let _ = writeln!(f, "{line}");
        }
        log(Some(index), line);
    }) {
        Ok(exit) => exit,
        Err(e) => return StepOutcome::Error(e.to_string()),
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
        store_cache(ctx, &k, step, workspace);
    }
    StepOutcome::Success
}

/// The step cache key: what runs it (image ID or host), the script, `dir`,
/// the user's env (not Kiln's per-run variables), declared files, the
/// contents of the declared inputs, and the files received from needed jobs.
fn cache_key(
    identity: &str,
    step: &StepWork,
    env: &[(String, String)],
    inputs: &[String],
    upstream: &[u8],
    workspace: &Path,
) -> Result<String, String> {
    let mut h = Sha256::new();
    h.update(format!(
        "kiln step cache v2\n{identity}\n{}\n{}\n",
        step.dir, step.script
    ));
    let mut env: Vec<&(String, String)> = env
        .iter()
        .filter(|(k, _)| {
            k != "CI"
                && !kiln_pipeline::BUILTIN_ENV.contains(&k.as_str())
                && !k.starts_with("GIT_CONFIG")
        })
        .collect();
    env.sort();
    for (k, v) in env {
        h.update(format!("env {k}={v}\n"));
    }
    for o in &step.files {
        h.update(format!("output {o}\n"));
    }
    Inputs::new(inputs)?
        .hash(workspace, &mut h)
        .map_err(|e| e.to_string())?;
    h.update(upstream);
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// Stores a successful step's files under its key. Best effort: a failure
/// only means the next run runs the step again.
fn store_cache(ctx: &RunCtx, key: &str, step: &StepWork, workspace: &Path) {
    let staged = ctx
        .dir
        .join("stage")
        .join(format!("{key}-{:?}", thread::current().id()));
    let _ = fs::remove_dir_all(&staged);
    if fs::create_dir_all(&staged).is_ok()
        && matches!(stage_files(&step.files, workspace, &staged), Ok(Ok(())))
    {
        let _ = ctx.storage.cache_put(key, &staged);
    }
    let _ = fs::remove_dir_all(&staged);
}

#[cfg(test)]
mod tests {
    use super::*;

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
