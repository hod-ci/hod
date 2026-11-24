//! Prints run events for people.

use std::collections::HashMap;
use std::io::{IsTerminal, Write};
use std::sync::Mutex;
use std::time::Duration;

use kiln_engine::{JobResult, Reporter, RunEvent, RunReport, StepOutcome};

const PALETTE: &[&str] = &["36", "35", "33", "34", "32", "96", "95", "93"];

/// Prints each event as one line, prefixed with the job name. Colours on a
/// terminal unless `NO_COLOR` is set.
pub(crate) struct Console {
    width: usize,
    color: bool,
    job_colors: HashMap<String, &'static str>,
    out: Mutex<()>,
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

    /// Prints the per-job summary after a run.
    pub(crate) fn summary(&self, report: &RunReport) {
        let _guard = self.out.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = std::io::stdout().lock();
        let _ = writeln!(out, "\nsummary:");
        let mut jobs: Vec<_> = report.jobs.iter().collect();
        jobs.sort_by(|a, b| a.name.cmp(&b.name));
        for j in jobs {
            let mark = match j.result {
                JobResult::Success => self.ok(),
                JobResult::Skipped => self.skip(),
                _ if j.allowed => self.allowed(),
                _ => self.bad(),
            };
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
            RunEvent::StepFinished {
                job,
                name,
                outcome,
                allowed: true,
                duration,
                ..
            } => {
                let what = match outcome {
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
                ..
            } => match outcome {
                StepOutcome::Success => self.line(
                    &job,
                    &self.ok(),
                    &format!("{name} ({})", fmt_duration(duration)),
                ),
                StepOutcome::Cached => self.line(&job, &self.ok(), &format!("{name} (cached)")),
                StepOutcome::Failure(code) => self.line(
                    &job,
                    &self.bad(),
                    &format!("{name} (exit {code}, {})", fmt_duration(duration)),
                ),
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
                let mark = match result {
                    JobResult::Success => self.ok(),
                    JobResult::Skipped => self.skip(),
                    _ if allowed => self.allowed(),
                    _ => self.bad(),
                };
                self.line(&job, &mark, &text);
            }
            RunEvent::Warning { message } => {
                let _guard = self.out.lock().unwrap_or_else(|e| e.into_inner());
                eprintln!("kiln: warning: {message}");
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
