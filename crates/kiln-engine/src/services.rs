//! A job's service containers: their rendered specs and their output.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use kiln_executor::{ServiceLog, ServiceSpec};
use kiln_pipeline::{Context, Pipeline, ir};

use crate::job::render_env;
use crate::log_file::LogFile;
use crate::{Masker, RunCtx, RunEvent};

/// How long a service may take to be ready without `ready: {timeout}`.
const SERVICE_READY: Duration = Duration::from_secs(60);

/// A job's services with their templates rendered.
pub(crate) fn render_services(
    pipeline: &Pipeline,
    services: &[ir::Service],
    ctx: &Context,
) -> Result<Vec<ServiceSpec>, String> {
    let mut out = Vec::new();
    for s in services {
        let render = |what: &str, t: &ir::Template| {
            pipeline
                .template(Some(t), ctx)
                .map(|v| v.0)
                .map_err(|e| format!("services.{}.{what}: {e}", s.name))
        };
        let list = |what: &str, ts: &[ir::Template]| -> Result<Vec<String>, String> {
            ts.iter().map(|t| render(what, t)).collect()
        };
        let image = match s.image.as_option() {
            Some(t) => render("image", t)?,
            None => String::new(),
        };
        out.push(ServiceSpec {
            name: s.name.clone(),
            image,
            env: render_env(pipeline, &s.env, ctx)
                .map_err(|e| format!("services.{}.env.{e}", s.name))?,
            command: list("command", &s.command)?,
            entrypoint: list("entrypoint", &s.entrypoint)?,
            ports: s
                .ports
                .iter()
                .filter_map(|p| u16::try_from(*p).ok())
                .collect(),
            ready: s.ready.as_option().map(|r| r.run.clone()),
            ready_timeout: if s.ready_timeout_ms > 0 {
                Duration::from_millis(s.ready_timeout_ms)
            } else {
                SERVICE_READY
            },
        });
    }
    Ok(out)
}

/// Where a job's services' output goes: `service-<name>.log` in its logs
/// directory, and [`RunEvent::ServiceLog`], with secrets masked.
pub(crate) fn service_log(ctx: &RunCtx, job: &str, logs: &Path, masker: Masker) -> ServiceLog {
    let files: Mutex<HashMap<String, LogFile>> = Mutex::default();
    let (reporter, job, logs) = (ctx.reporter.clone(), job.to_string(), logs.to_path_buf());
    ServiceLog(Arc::new(move |service, line| {
        let line = masker.mask(line);
        let warning = files
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(service.to_string())
            .or_insert_with(|| LogFile::create(logs.join(format!("service-{service}.log"))))
            .write(&line);
        if let Some(warning) = warning {
            reporter.report(RunEvent::ServiceLog {
                job: job.clone(),
                service: service.to_string(),
                line: warning,
            });
        }
        reporter.report(RunEvent::ServiceLog {
            job: job.clone(),
            service: service.to_string(),
            line: line.into_owned(),
        });
    }))
}
