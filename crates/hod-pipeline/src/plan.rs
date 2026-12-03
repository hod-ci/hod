//! What a pipeline would do for an event, without running anything. Powers
//! `hod plan`.

use std::fmt::{self, Write as _};

use crate::concurrency::Group;
use crate::eval::{EvalError, Pipeline, Tri};
use crate::ir;

/// What would happen to a job or step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// Would run.
    Run,
    /// Would be skipped.
    Skip,
    /// Depends on results only known while running.
    Runtime,
}

/// The plan for one event.
#[derive(Debug, Clone)]
pub struct Plan {
    /// The event planned for.
    pub event: ir::Event,
    /// Whether the pipeline's triggers fire for the event.
    pub triggered: bool,
    /// Why the pipeline is or isn't triggered.
    pub trigger_reason: String,
    /// Evaluated vars, formatted for people, in dependency order.
    pub vars: Vec<(String, String)>,
    /// The run's concurrency group, if it joins one.
    pub group: Option<Group>,
    /// Jobs, in an order where needed jobs come first.
    pub jobs: Vec<JobPlan>,
    /// Show what presets and templates expand to (`hod plan --expand`).
    pub expand: bool,
}

/// The plan for one job.
#[derive(Debug, Clone)]
pub struct JobPlan {
    /// Job name.
    pub name: String,
    /// Its job key: the name, or the matrix it is an instance of.
    pub key: String,
    /// Its matrix's `fail_fast`.
    pub fail_fast: bool,
    /// Its matrix's `max_parallel`; 0 when unlimited.
    pub max_parallel: u32,
    /// Its concurrency group, if it has one.
    pub group: Option<Group>,
    /// Its own `timeout:` in milliseconds; 0 for the default.
    pub timeout_ms: u64,
    /// Its `retry:` rules.
    pub retry: Vec<ir::RetryRule>,
    /// Its `allow_failure:`.
    pub allow_failure: Option<ir::AllowFailure>,
    /// Jobs this one needs.
    pub needs: Vec<String>,
    /// What would happen.
    pub status: Status,
    /// Why, when not simply "runs".
    pub reason: String,
    /// The rendered image, if set.
    pub image: String,
    /// The job gets its own Docker daemon (`docker: true`).
    pub docker: bool,
    /// The job builds from scratch, with no cache (`fresh: true`).
    pub fresh: bool,
    /// Its services: names and rendered images.
    pub services: Vec<(String, String)>,
    /// Its dependency caches (job-level `cache:`), presets expanded.
    pub caches: Vec<ir::DependencyCache>,
    /// Plans for the steps, if the job isn't skipped.
    pub steps: Vec<StepPlan>,
    /// The template it comes from, if any: its origin, and the version
    /// `hod.lock` pins for a published one.
    pub template: Option<String>,
    /// The template's inputs, rendered where they can be.
    pub inputs: Vec<(String, String)>,
}

/// The plan for one step.
#[derive(Debug, Clone)]
pub struct StepPlan {
    /// Step name.
    pub name: String,
    /// What would happen.
    pub status: Status,
    /// Why, when not simply "runs".
    pub reason: String,
    /// Has a step cache, so it may be skipped on a cache hit.
    pub cached: bool,
    /// Refs it may push to (ADR-0014).
    pub push: Vec<String>,
    /// The push grant is withheld: pull requests never get one.
    pub push_withheld: bool,
    /// Its `timeout:` in milliseconds; 0 for none.
    pub timeout_ms: u64,
    /// Its `allow_failure:`.
    pub allow_failure: Option<ir::AllowFailure>,
    /// In a template's job, a step the pipeline gave it (a `steps` input).
    pub from_pipeline: bool,
}

/// An error planning: an expression failed to evaluate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanError {
    /// Which expression (`job build: if`).
    pub what: String,
    /// The evaluation error.
    pub error: EvalError,
}

impl fmt::Display for PlanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.what, self.error)
    }
}

impl std::error::Error for PlanError {}

/// Plans `pipeline` for `event`.
pub fn plan(pipeline: &Pipeline, event: &ir::Event) -> Result<Plan, PlanError> {
    let (triggered, trigger_reason) = match_trigger(pipeline.ir.triggers.as_option(), event);
    let mut plan = Plan {
        event: event.clone(),
        triggered,
        trigger_reason,
        vars: Vec::new(),
        group: None,
        jobs: Vec::new(),
        expand: false,
    };
    if !triggered {
        return Ok(plan);
    }
    let vars = pipeline.eval_vars(event).map_err(|error| PlanError {
        what: "vars".into(),
        error,
    })?;
    plan.vars = vars
        .iter()
        .map(|(n, v)| (n.to_string(), hod_cel::display(v)))
        .collect();
    // The server names the built-in group after the project, which is
    // named after the repository.
    let project = event
        .repository
        .as_option()
        .and_then(|r| r.full_name.rsplit('/').next())
        .filter(|n| !n.is_empty())
        .unwrap_or("project");
    plan.group = pipeline
        .run_group(event, &vars, project)
        .map_err(|error| PlanError {
            what: "concurrency: group".into(),
            error,
        })?;
    for job in order(&pipeline.ir.jobs) {
        let ctx = pipeline.context(Some(job), event, &vars, None);
        let matrix = job.matrix.as_option();
        let mut jp = JobPlan {
            name: job.name.clone(),
            key: crate::job_key(job).to_string(),
            fail_fast: matrix.is_some_and(|m| m.fail_fast),
            max_parallel: matrix.map_or(0, |m| m.max_parallel),
            group: pipeline
                .job_group(job, event, &vars)
                .map_err(|error| PlanError {
                    what: format!("job {}: concurrency: group", job.name),
                    error,
                })?,
            timeout_ms: job.timeout_ms,
            retry: job.retry.clone(),
            allow_failure: job.allow_failure.as_option().cloned(),
            needs: job.needs.clone(),
            status: Status::Run,
            reason: String::new(),
            image: String::new(),
            docker: job.docker,
            fresh: job.fresh,
            services: Vec::new(),
            caches: job.dependency_caches.clone(),
            steps: Vec::new(),
            template: job.template.as_option().map(|t| {
                match t.published.as_option().filter(|p| !p.version.is_empty()) {
                    Some(p) => format!("{} = {}", t.origin, p.version),
                    None => t.origin.clone(),
                }
            }),
            inputs: job
                .inputs
                .iter()
                .map(|i| {
                    let v = pipeline
                        .template(i.value.as_option(), &ctx)
                        .map(|(v, _)| v)
                        .unwrap_or_else(|_| {
                            i.value
                                .as_option()
                                .and_then(|t| t.parts.first())
                                .and_then(|p| match &p.part {
                                    Some(ir::__buffa::oneof::template_part::Part::Expr(x)) => {
                                        Some(format!("${{{{ {} }}}}", x.source))
                                    }
                                    _ => None,
                                })
                                .unwrap_or_default()
                        });
                    (i.name.clone(), v)
                })
                .collect(),
        };
        // As in a run, a job whose `if:` reads its needs' results isn't
        // skipped with them: its `if:` decides.
        let reads_results = crate::decide::reads_results(job.condition.as_option());
        for n in job.needs.iter().filter(|_| !reads_results) {
            // A matrix is skipped only if all its instances are.
            let statuses: Vec<Status> = plan
                .jobs
                .iter()
                .filter(|j| j.key == *n)
                .map(|j| j.status)
                .collect();
            let status = if statuses.is_empty() {
                None
            } else if statuses.iter().all(|s| *s == Status::Skip) {
                Some(Status::Skip)
            } else if statuses.contains(&Status::Runtime) {
                Some(Status::Runtime)
            } else {
                Some(Status::Run)
            };
            match status {
                Some(Status::Skip) => {
                    jp.status = Status::Skip;
                    jp.reason = format!("needs {n}, which is skipped");
                    break;
                }
                Some(Status::Runtime) if jp.status == Status::Run => {
                    jp.status = Status::Runtime;
                    jp.reason = format!("runs only if {n} runs");
                }
                _ => {}
            }
        }
        if jp.status != Status::Skip {
            let what = format!("job {}: if", job.name);
            let cond = job.condition.as_option();
            match pipeline
                .condition(cond, &ctx)
                .map_err(|error| PlanError { what, error })?
            {
                Tri::False => {
                    jp.status = Status::Skip;
                    jp.reason = format!("if: {} is false", cond.map_or("", |c| c.source.as_str()));
                }
                Tri::Unknown => {
                    jp.status = Status::Runtime;
                    jp.reason = format!(
                        "if: {} depends on job results",
                        cond.map_or("", |c| c.source.as_str())
                    );
                }
                Tri::True => {}
            }
        }
        if jp.status != Status::Skip {
            let what = format!("job {}: image", job.name);
            jp.image = pipeline
                .template(job.image.as_option(), &ctx)
                .map_err(|error| PlanError { what, error })?
                .0;
            for svc in &job.services {
                let what = format!("job {}: services.{}: image", job.name, svc.name);
                let image = pipeline
                    .template(svc.image.as_option(), &ctx)
                    .map_err(|error| PlanError { what, error })?
                    .0;
                jp.services.push((svc.name.clone(), image));
            }
            for (i, step) in job.steps.iter().enumerate() {
                let mut sp = StepPlan {
                    name: step.name.clone(),
                    status: Status::Run,
                    reason: String::new(),
                    cached: step.cache.is_set(),
                    push: step.push.clone(),
                    push_withheld: !step.push.is_empty() && event.pull_request.is_set(),
                    timeout_ms: step.timeout_ms,
                    allow_failure: step.allow_failure.as_option().cloned(),
                    from_pipeline: job.template.is_set()
                        && step.location.as_option().is_some_and(|l| l.file.is_empty()),
                };
                let what = format!("job {}: step {}: if", job.name, i + 1);
                let cond = step.condition.as_option();
                match pipeline
                    .condition(cond, &ctx)
                    .map_err(|error| PlanError { what, error })?
                {
                    Tri::False => {
                        sp.status = Status::Skip;
                        sp.reason =
                            format!("if: {} is false", cond.map_or("", |c| c.source.as_str()));
                    }
                    Tri::Unknown => {
                        sp.status = Status::Runtime;
                        sp.reason = format!(
                            "if: {} depends on job results",
                            cond.map_or("", |c| c.source.as_str())
                        );
                    }
                    Tri::True => {}
                }
                jp.steps.push(sp);
            }
        }
        plan.jobs.push(jp);
    }
    Ok(plan)
}

/// Whether the pipeline's `on:` triggers fire for an event, and why: the
/// server's check before it starts a run for a forge event. Manual runs
/// always fire.
pub fn triggered(ir: &ir::Pipeline, event: &ir::Event) -> (bool, String) {
    match_trigger(ir.triggers.as_option(), event)
}

/// Whether the triggers fire for an event, and why.
fn match_trigger(t: Option<&ir::Triggers>, ev: &ir::Event) -> (bool, String) {
    let push = t.and_then(|t| t.push.as_option());
    match ev.r#type.as_str() {
        "push" | "tag" => {
            let tag = ev.r#type == "tag";
            let Some(p) = push else {
                return (false, "on.push is not set".into());
            };
            if p.branches.is_empty() && p.tags.is_empty() {
                return (true, "on.push has no filters".into());
            }
            let (patterns, name, field, other) = if tag {
                (&p.tags, &ev.tag, "on.push.tags", "branches")
            } else {
                (&p.branches, &ev.branch, "on.push.branches", "tags")
            };
            if patterns.is_empty() {
                return (false, format!("on.push only lists {other}"));
            }
            globs(patterns, name, field)
        }
        "pull_request" => {
            let Some(pr) = t.and_then(|t| t.pull_request.as_option()) else {
                return (false, "on.pull_request is not set".into());
            };
            if pr.branches.is_empty() {
                return (true, "on.pull_request has no filters".into());
            }
            let base = ev
                .pull_request
                .as_option()
                .map(|p| p.base_branch.as_str())
                .unwrap_or("");
            globs(&pr.branches, base, "on.pull_request.branches")
        }
        "manual" => (true, "manual runs are always allowed".into()),
        "schedule" => (true, "scheduled runs are always allowed".into()),
        other => (false, format!("event type {other:?} has no trigger")),
    }
}

fn globs(patterns: &[String], name: &str, field: &str) -> (bool, String) {
    match patterns.iter().find(|p| glob_match(p, name)) {
        Some(p) => (true, format!("{field} matches {p:?}")),
        None => (
            false,
            format!("{name:?} matches none of {field} {patterns:?}"),
        ),
    }
}

/// Go's `path.Match`: `*` matches any run of characters except `/`, `?` one
/// character except `/`, `[...]` a class (`[^...]` or `[!...]` negates), and
/// `\` escapes. A malformed pattern matches nothing.
///
/// Linear in the pattern times the name: patterns come from pipelines and
/// names from pushes, so neither is trusted. Only the last `*` is ever
/// backtracked to. That is enough because `*` doesn't cross `/`: a `/` in
/// the pattern matches the name's `/` at the same depth, so an earlier
/// segment's `*` never needs to change, and within a segment a later `*`
/// can absorb whatever an earlier one would.
pub fn glob_match(pattern: &str, name: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let n: Vec<char> = name.chars().collect();
    let (mut pi, mut ni) = (0, 0);
    // The pattern after the last `*`, and where in the name its run ends.
    let mut star: Option<(usize, usize)> = None;
    loop {
        if p.get(pi) == Some(&'*') {
            pi += 1;
            star = Some((pi, ni));
            continue;
        }
        match (p.get(pi), n.get(ni)) {
            (None, None) => return true,
            (Some(_), Some(&c)) => match token(&p, pi, c) {
                None => return false,
                Some(Some(next)) => {
                    pi = next;
                    ni += 1;
                    continue;
                }
                Some(None) => {}
            },
            _ => {}
        }
        // A mismatch: the last `*` takes one more character, if it can.
        match star {
            Some((sp, sn)) if n.get(sn).is_some_and(|&c| c != '/') => {
                star = Some((sp, sn + 1));
                (pi, ni) = (sp, sn + 1);
            }
            _ => return false,
        }
    }
}

/// Matches one name character `c` against the pattern token at `pi` (not a
/// `*`): `None` if the token is malformed, `Some(None)` if it doesn't
/// match, else where the next token starts.
fn token(p: &[char], pi: usize, c: char) -> Option<Option<usize>> {
    let matched = |ok: bool, next: usize| Some(ok.then_some(next));
    match *p.get(pi)? {
        '?' => matched(c != '/', pi + 1),
        '[' => {
            let rest = p.get(pi + 1..)?;
            let (ok, after) = class(rest, c)?;
            matched(ok && c != '/', p.len() - after.len())
        }
        '\\' => matched(*p.get(pi + 1)? == c, pi + 2),
        lit => matched(lit == c, pi + 1),
    }
}

/// Matches `c` against a class body after `[`. Returns whether it matched and
/// the pattern after `]`, or `None` if the class is malformed.
fn class(p: &[char], c: char) -> Option<(bool, &[char])> {
    let (negate, mut i) = match p.first() {
        Some('^' | '!') => (true, 1),
        _ => (false, 0),
    };
    let mut matched = false;
    let mut first = true;
    loop {
        let lo = *p.get(i)?;
        if lo == ']' && !first {
            return Some((matched != negate, &p[i + 1..]));
        }
        first = false;
        let lo = if lo == '\\' {
            i += 1;
            *p.get(i)?
        } else {
            lo
        };
        i += 1;
        let hi = if p.get(i) == Some(&'-') && p.get(i + 1).is_some_and(|&h| h != ']') {
            let h = p[i + 1];
            i += 2;
            h
        } else {
            lo
        };
        if lo <= c && c <= hi {
            matched = true;
        }
    }
}

/// Jobs ordered so needed jobs come first, ties in IR order (by job key,
/// a matrix's instances in order).
fn order(jobs: &[ir::Job]) -> Vec<&ir::Job> {
    let mut remaining: Vec<&ir::Job> = jobs.iter().collect();
    let mut done: Vec<&str> = Vec::new();
    let mut out = Vec::new();
    while !remaining.is_empty() {
        let (ready, next): (Vec<&ir::Job>, Vec<&ir::Job>) = remaining
            .iter()
            .partition(|j| j.needs.iter().all(|n| done.contains(&n.as_str())));
        if ready.is_empty() {
            // A cycle; the compiler rejects these.
            out.extend(next);
            break;
        }
        for j in ready {
            done.push(crate::job_key(j));
            out.push(j);
        }
        remaining = next;
    }
    out
}

/// `allow_failure`, or `allow_failure 1, 2` for some exit codes.
fn allow_text(a: &ir::AllowFailure) -> String {
    if a.any {
        return "allow_failure".into();
    }
    let codes: Vec<String> = a.exit_codes.iter().map(i32::to_string).collect();
    format!("allow_failure {}", codes.join(", "))
}

fn mark(s: Status) -> &'static str {
    match s {
        Status::Run => "✓",
        Status::Skip => "✗",
        Status::Runtime => "?",
    }
}

/// A dependency cache's short name: its preset, or its first path.
fn cache_name(c: &ir::DependencyCache) -> String {
    match c.origin.rsplit_once('/') {
        Some((_, name)) => name.split('@').next().unwrap_or(name).to_string(),
        None => c.paths.first().cloned().unwrap_or_default(),
    }
}

impl fmt::Display for Plan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let ev = &self.event;
        let sha: String = ev.sha.chars().take(7).collect();
        writeln!(f, "event:   {} {} {sha}", ev.r#type, ev.r#ref)?;
        if !self.triggered {
            return writeln!(f, "trigger: not triggered ({})", self.trigger_reason);
        }
        writeln!(f, "trigger: {}", self.trigger_reason)?;
        if let Some(g) = &self.group {
            let builtin = if g.builtin {
                ", built in for pull requests"
            } else {
                ""
            };
            writeln!(f, "group:   {} ({}{builtin})", g.name, g.policy)?;
        }
        if !self.vars.is_empty() {
            writeln!(f, "\nvars:")?;
            let width = self.vars.iter().map(|(n, _)| n.len()).max().unwrap_or(0);
            for (n, v) in &self.vars {
                writeln!(f, "  {n:<width$} = {v}")?;
            }
        }
        writeln!(f, "\njobs:")?;
        let width = self.jobs.iter().map(|j| j.name.len()).max().unwrap_or(0);
        for j in &self.jobs {
            let mut line = format!("  {} {:<width$}", mark(j.status), j.name);
            let mut notes = Vec::new();
            if let Some(t) = &j.template {
                notes.push(format!("from {t}"));
            }
            if !j.needs.is_empty() {
                notes.push(format!("needs {}", j.needs.join(", ")));
            }
            if !j.image.is_empty() {
                notes.push(format!("image {}", j.image));
            }
            if j.docker {
                notes.push("docker".into());
            }
            if j.fresh {
                notes.push("fresh".into());
            }
            if !j.services.is_empty() {
                let list: Vec<String> = j
                    .services
                    .iter()
                    .map(|(n, i)| format!("{n} ({i})"))
                    .collect();
                notes.push(format!("services {}", list.join(", ")));
            }
            if j.fail_fast {
                notes.push("fail_fast".into());
            }
            if j.max_parallel > 0 {
                notes.push(format!("max_parallel {}", j.max_parallel));
            }
            if let Some(g) = &j.group {
                notes.push(format!("group {} ({})", g.name, g.policy));
            }
            if j.timeout_ms > 0 {
                notes.push(format!(
                    "timeout {}",
                    crate::failure::duration_text(j.timeout_ms)
                ));
            }
            match j.retry.as_slice() {
                [] => {}
                [r] if r.when.is_empty() && r.exit_codes.is_empty() => {
                    notes.push(format!("retry {}", r.max))
                }
                rules => notes.push(format!("retry ({} rules)", rules.len())),
            }
            if let Some(a) = &j.allow_failure {
                notes.push(allow_text(a));
            }
            if !j.caches.is_empty() {
                let names: Vec<String> = j.caches.iter().map(cache_name).collect();
                notes.push(format!("cache {}", names.join(", ")));
            }
            if !j.reason.is_empty() {
                notes.push(j.reason.clone());
            }
            if !notes.is_empty() {
                write!(line, "  {}", notes.join("; "))?;
            }
            writeln!(f, "{}", line.trim_end())?;
            if self.expand {
                if !j.inputs.is_empty() {
                    let list: Vec<String> =
                        j.inputs.iter().map(|(n, v)| format!("{n} = {v}")).collect();
                    writeln!(f, "      inputs: {}", list.join(", "))?;
                }
                for c in &j.caches {
                    let from = if c.origin.is_empty() {
                        String::new()
                    } else {
                        format!(" ({})", c.origin)
                    };
                    writeln!(f, "      cache {}{from}", cache_name(c))?;
                    writeln!(f, "        paths:     {}", c.paths.join(", "))?;
                    writeln!(f, "        key_files: {}", c.key_files.join(", "))?;
                }
            }
            for s in &j.steps {
                let mut sl = format!("      {} {}", mark(s.status), s.name);
                if s.cached {
                    sl.push_str("  (cached by inputs)");
                }
                if self.expand && s.from_pipeline {
                    sl.push_str("  (from the pipeline)");
                }
                if s.push_withheld {
                    write!(sl, "  (no push: pull requests can't push)")?;
                } else if !s.push.is_empty() {
                    write!(sl, "  (may push {})", s.push.join(", "))?;
                }
                if s.timeout_ms > 0 {
                    write!(
                        sl,
                        "  (timeout {})",
                        crate::failure::duration_text(s.timeout_ms)
                    )?;
                }
                if let Some(a) = &s.allow_failure {
                    write!(sl, "  ({})", allow_text(a))?;
                }
                if !s.reason.is_empty() {
                    write!(sl, "  {}", s.reason)?;
                }
                writeln!(f, "{sl}")?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::glob_match;

    #[test]
    fn globs_follow_go_path_match() {
        let cases = [
            ("main", "main", true),
            ("release/*", "release/1.0", true),
            ("release/*", "release/1.0/x", false),
            ("*", "feature/x", false),
            ("v*", "v1.2.0", true),
            ("v?", "v1", true),
            ("v[0-9]*", "v1.0", true),
            ("v[!0-9]*", "v1.0", false),
            ("v[^0-9]*", "vx", true),
            ("a\\*b", "a*b", true),
            ("[", "[", false),
        ];
        for (p, n, want) in cases {
            assert_eq!(glob_match(p, n), want, "{p} vs {n}");
        }
    }

    /// The straightforward recursive matcher, exponential in `*`s: the
    /// reference the linear one is checked against.
    fn reference(p: &[char], n: &[char]) -> bool {
        match p.first() {
            None => n.is_empty(),
            Some('*') => (0..=n.len())
                .take_while(|&i| i == 0 || n[i - 1] != '/')
                .any(|i| reference(&p[1..], &n[i..])),
            Some('?') => matches!(n.first(), Some(c) if *c != '/') && reference(&p[1..], &n[1..]),
            Some('[') => {
                let Some(&c) = n.first().filter(|&&c| c != '/') else {
                    return false;
                };
                match super::class(&p[1..], c) {
                    Some((matched, rest)) => matched && reference(rest, &n[1..]),
                    None => false,
                }
            }
            Some('\\') => match (p.get(1), n.first()) {
                (Some(a), Some(b)) => a == b && reference(&p[2..], &n[1..]),
                _ => false,
            },
            Some(c) => n.first() == Some(c) && reference(&p[1..], &n[1..]),
        }
    }

    /// Every string up to `max` characters long over `alphabet`.
    fn strings(alphabet: &[char], max: usize) -> Vec<String> {
        let mut all = vec![String::new()];
        let mut last = vec![String::new()];
        for _ in 0..max {
            last = last
                .iter()
                .flat_map(|s| alphabet.iter().map(move |c| format!("{s}{c}")))
                .collect();
            all.extend(last.iter().cloned());
        }
        all
    }

    #[test]
    fn globs_agree_with_the_reference_matcher() {
        let patterns = strings(&['a', '/', '*', '?', '[', ']', '\\', '!'], 4);
        let names = strings(&['a', 'b', '/', ']'], 4);
        for p in &patterns {
            let pc: Vec<char> = p.chars().collect();
            for n in &names {
                let nc: Vec<char> = n.chars().collect();
                assert_eq!(glob_match(p, n), reference(&pc, &nc), "{p:?} vs {n:?}");
            }
        }
    }

    #[test]
    fn globs_take_linear_time() {
        // Exponential before: 8 stars against 60 characters took 12 s.
        let pattern = format!("{}b", "*a".repeat(20));
        let name = "a".repeat(255);
        assert!(!glob_match(&pattern, &name));
        assert!(glob_match(&pattern, &format!("{name}b")));
        let deep = format!("{}/x", "a".repeat(200));
        assert!(!glob_match(&format!("{}/y", "*a".repeat(20)), &deep));
    }
}
