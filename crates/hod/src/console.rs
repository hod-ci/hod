//! Prints run events for people.

use std::collections::{HashMap, VecDeque};
use std::io::{IsTerminal, Write};
use std::sync::Mutex;
use std::time::Duration;

use hod_engine::{JobResult, Reporter, RunEvent, RunReport, StepOutcome};

const PALETTE: &[&str] = &["36", "35", "33", "34", "32", "96", "95", "93"];

/// How many of a service's last lines are printed when its job fails.
const SERVICE_TAIL: usize = 20;

/// Prints each event as one line, prefixed with the job name. Colours on a
/// terminal unless `NO_COLOR` is set.
pub(crate) struct Console {
    width: usize,
    color: bool,
    job_colors: HashMap<String, &'static str>,
    out: Mutex<()>,
    /// Print services' output as it comes (`--service-logs`).
    service_logs: bool,
    /// Each running job's services' last lines, printed if it fails.
    tails: Mutex<HashMap<String, Vec<ServiceTail>>>,
}

/// A service's last lines.
#[derive(Default)]
struct ServiceTail {
    name: String,
    /// It got ready. A service that didn't fails its job's setup, and its
    /// last lines are in the setup log already.
    ready: bool,
    lines: VecDeque<String>,
}

impl Console {
    pub(crate) fn new(jobs: &[String]) -> Console {
        let color = std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none();
        let job_colors = jobs
            .iter()
            .enumerate()
            .map(|(i, j)| (j.clone(), PALETTE[i % PALETTE.len()]))
            .collect();
        Console {
            width: jobs.iter().map(|j| j.len()).max().unwrap_or(0),
            color,
            job_colors,
            out: Mutex::new(()),
            service_logs: false,
            tails: Mutex::default(),
        }
    }

    pub(crate) fn with_service_logs(mut self, on: bool) -> Console {
        self.service_logs = on;
        self
    }

    /// The kept tail of a job's service, made if new.
    fn with_tail(&self, job: &str, service: &str, f: impl FnOnce(&mut ServiceTail)) {
        let mut tails = self.tails.lock().unwrap_or_else(|e| e.into_inner());
        let services = tails.entry(job.to_string()).or_default();
        let i = match services.iter().position(|t| t.name == service) {
            Some(i) => i,
            None => {
                services.push(ServiceTail {
                    name: service.to_string(),
                    ..Default::default()
                });
                services.len() - 1
            }
        };
        f(&mut services[i]);
    }

    /// Keeps a service's line for [`Console::print_tails`].
    fn keep(&self, job: &str, service: &str, line: &str) {
        self.with_tail(job, service, |t| {
            if t.lines.len() == SERVICE_TAIL {
                t.lines.pop_front();
            }
            t.lines.push_back(line.to_string());
        });
    }

    /// Prints the last lines of a failed job's services, unless they were
    /// printed as they came.
    fn print_tails(&self, job: &str, failed: bool) {
        let services = self
            .tails
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(job)
            .unwrap_or_default();
        if !failed || self.service_logs {
            return;
        }
        for ServiceTail {
            name: service,
            ready,
            lines,
        } in services
        {
            if !ready {
                continue;
            }
            self.line(
                job,
                "◦",
                &self.paint("2", &format!("service {service}, its last lines:")),
            );
            for l in lines {
                self.line(job, "◦", &format!("{service}| {l}"));
            }
        }
    }

    fn paint(&self, code: &str, s: &str) -> String {
        if self.color {
            format!("\x1b[{code}m{s}\x1b[0m")
        } else {
            s.to_string()
        }
    }

    fn line(&self, job: &str, mark: &str, text: &str) {
        let name = format!("{job:<w$}", w = self.width);
        let name = self.paint(self.job_colors.get(job).copied().unwrap_or("0"), &name);
        let _guard = self.out.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = std::io::stdout().lock();
        let _ = writeln!(out, "{name} {mark} {text}");
    }

    fn ok(&self) -> String {
        self.paint("32", "✓")
    }

    fn bad(&self) -> String {
        self.paint("31", "✗")
    }

    fn skip(&self) -> String {
        self.paint("2", "–")
    }

    /// A failure that `allow_failure:` allows.
    fn allowed(&self) -> String {
        self.paint("33", "!")
    }

    /// The mark for a job that ended as `result`: a failure it was
    /// `allowed` has its own.
    fn job_mark(&self, result: JobResult, allowed: bool) -> String {
        match result {
            JobResult::Success => self.ok(),
            JobResult::Skipped => self.skip(),
            _ if allowed => self.allowed(),
            _ => self.bad(),
        }
    }

    /// Prints the per-job summary after a run.
    pub(crate) fn summary(&self, report: &RunReport) {
        let _guard = self.out.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = std::io::stdout().lock();
        let _ = writeln!(out, "\nsummary:");
        let mut jobs: Vec<_> = report.jobs.iter().collect();
        jobs.sort_by(|a, b| a.name.cmp(&b.name));
        for j in jobs {
            let mark = self.job_mark(j.result, j.allowed);
            let cached = j
                .steps
                .iter()
                .filter(|s| s.outcome == StepOutcome::Cached)
                .count();
            let mut notes = Vec::new();
            if j.duration > Duration::ZERO {
                notes.push(fmt_duration(j.duration));
            }
            if cached > 0 {
                notes.push(format!("{cached} cached"));
            }
            if j.attempts > 1 {
                notes.push(format!("{} attempts", j.attempts));
            }
            if j.allowed {
                notes.push("allowed to fail".into());
            }
            if !j.reason.is_empty() {
                notes.push(j.reason.clone());
            }
            let _ = writeln!(
                out,
                "  {mark} {:<w$}  {:<9} {}",
                j.name,
                j.result.cel(),
                notes.join("; "),
                w = self.width
            );
            // Its outputs, as JSON, under it: `version = "1.2.0"`.
            for (name, value) in &j.outputs {
                let _ = writeln!(
                    out,
                    "      {name} = {}",
                    hod_pipeline::outputs::to_json(value)
                );
            }
            if let Some(g) = &j.guard {
                let steps: Vec<String> = j.steps.iter().map(|s| s.name.clone()).collect();
                let hosts: Vec<GuardLine> = g
                    .hosts
                    .iter()
                    .map(|h| GuardLine {
                        step: h.step,
                        name: h.name.clone(),
                        address: h.address.clone(),
                        port: h.port,
                        verdict: h.verdict.clone(),
                        count: h.count,
                    })
                    .collect();
                let _ = write!(out, "{}", guard_text(&g.origin, &g.mode, &hosts, &steps));
            }
        }
        let _ = writeln!(out, "logs: {}", report.dir.join("logs").display());
    }
}

impl Reporter for Console {
    fn report(&self, event: RunEvent) {
        match event {
            RunEvent::Started { id, .. } => {
                let _guard = self.out.lock().unwrap_or_else(|e| e.into_inner());
                println!("{}", self.paint("2", &format!("run {id}")));
            }
            RunEvent::JobStarted {
                job,
                executor,
                image,
            } => {
                let on = if image.is_empty() {
                    executor
                } else {
                    format!("{executor} {image}")
                };
                self.line(&job, "▶", &self.paint("2", &format!("started on {on}")));
            }
            RunEvent::StepStarted { job, name, .. } => {
                self.line(&job, "▸", &self.paint("1", &name))
            }
            RunEvent::Log { job, line, .. } => self.line(&job, "│", &line),
            RunEvent::ServiceLog { job, service, line } => {
                if self.service_logs {
                    self.line(&job, "◦", &format!("{service}| {line}"));
                } else {
                    self.keep(&job, &service, &line);
                }
            }
            // The setup log says when they're ready, and the step's log
            // when one stops.
            RunEvent::ServiceReady { job, service, .. } => {
                self.with_tail(&job, &service, |t| t.ready = true)
            }
            RunEvent::ServiceExited { .. } => {}
            RunEvent::StepFinished {
                job,
                name,
                outcome,
                allowed: true,
                duration,
                oom,
                ..
            } => {
                let what = match outcome {
                    StepOutcome::Failure(code) if oom.is_some() => {
                        format!("exit {code}, out of memory")
                    }
                    StepOutcome::Failure(code) => format!("exit {code}"),
                    StepOutcome::TimedOut => "timed out".into(),
                    StepOutcome::Error(e) => e,
                    _ => "failed".into(),
                };
                self.line(
                    &job,
                    &self.allowed(),
                    &format!(
                        "{name} ({what}, allowed to fail, {})",
                        fmt_duration(duration)
                    ),
                )
            }
            RunEvent::StepFinished {
                job,
                name,
                outcome,
                duration,
                oom,
                ..
            } => match outcome {
                StepOutcome::Success => self.line(
                    &job,
                    &self.ok(),
                    &format!("{name} ({})", fmt_duration(duration)),
                ),
                StepOutcome::Cached => self.line(&job, &self.ok(), &format!("{name} (cached)")),
                StepOutcome::Failure(code) => {
                    let oom = if oom.is_some() { ", out of memory" } else { "" };
                    self.line(
                        &job,
                        &self.bad(),
                        &format!("{name} (exit {code}{oom}, {})", fmt_duration(duration)),
                    )
                }
                StepOutcome::Error(e) => self.line(&job, &self.bad(), &format!("{name}: {e}")),
                StepOutcome::Skipped(reason) => {
                    self.line(&job, &self.skip(), &format!("{name} (skipped: {reason})"))
                }
                StepOutcome::Cancelled => {
                    self.line(&job, &self.bad(), &format!("{name} (cancelled)"))
                }
                StepOutcome::TimedOut => self.line(
                    &job,
                    &self.bad(),
                    &format!("{name} (timed out after {})", fmt_duration(duration)),
                ),
            },
            RunEvent::JobFinished {
                job,
                result,
                reason,
                allowed,
                duration,
            } => {
                let allowed_note = if allowed { " (allowed to fail)" } else { "" };
                let text = match (result, reason.is_empty()) {
                    (JobResult::Success, _) => format!("success ({})", fmt_duration(duration)),
                    (r, true) => format!("{}{allowed_note}", r.as_str()),
                    (r, false) => format!("{}{allowed_note}: {reason}", r.as_str()),
                };
                self.print_tails(
                    &job,
                    !matches!(result, JobResult::Success | JobResult::Skipped),
                );
                let mark = self.job_mark(result, allowed);
                self.line(&job, &mark, &text);
            }
            RunEvent::Warning { message } => {
                let _guard = self.out.lock().unwrap_or_else(|e| e.into_inner());
                eprintln!("hod: warning: {message}");
            }
        }
    }
}

fn fmt_duration(d: Duration) -> String {
    let secs = d.as_secs_f64();
    if secs < 60.0 {
        format!("{secs:.1}s")
    } else {
        format!("{}m{:02}s", d.as_secs() / 60, d.as_secs() % 60)
    }
}

/// One host a guard saw, for [`guard_text`].
pub(crate) struct GuardLine {
    pub step: u32,
    pub name: String,
    pub address: String,
    pub port: u32,
    pub verdict: String,
    pub count: u32,
}

/// What a job's guard saw, indented under the job: each step's hosts, and
/// in audit mode the `allow:` list that would let them all through.
pub(crate) fn guard_text(
    origin: &str,
    mode: &str,
    hosts: &[GuardLine],
    steps: &[String],
) -> String {
    let mut out = format!("      guard {origin} ({mode})\n");
    if hosts.is_empty() {
        out.push_str("        no lookups or connections\n");
    }
    let mut last = None;
    for h in hosts {
        if last != Some(h.step) {
            last = Some(h.step);
            let which = match h.step {
                0 => "outside the steps".to_string(),
                n => match steps.get(n as usize - 1) {
                    Some(name) => format!("step {n} ({name})"),
                    None => format!("step {n}"),
                },
            };
            out.push_str(&format!("        {which}:\n"));
        }
        let mut what = if h.name.is_empty() {
            h.address.clone()
        } else {
            h.name.clone()
        };
        if !h.address.is_empty() && !h.name.is_empty() {
            what.push_str(&format!(" ({})", h.address));
        }
        if h.port > 0 {
            what.push_str(&format!(" port {}", h.port));
        }
        let times = if h.count > 1 {
            format!(" ×{}", h.count)
        } else {
            String::new()
        };
        out.push_str(&format!("          {} {what}{times}\n", h.verdict));
    }
    if mode == "audit" {
        let mut names: Vec<&str> = hosts
            .iter()
            .map(|h| h.name.as_str())
            .filter(|n| !n.is_empty())
            .collect();
        names.sort_unstable();
        names.dedup();
        if !names.is_empty() {
            out.push_str(&format!(
                "        to block the rest: with: {{mode: block, allow: [{}]}}\n",
                names.join(", ")
            ));
        }
    }
    out
}
