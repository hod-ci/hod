//! YAML → `kiln.v1.Pipeline`, with every CEL expression type-checked.

mod component;
mod exprs;
mod failure;
mod guards;
mod jobs;
mod matrix;
mod names;
mod services;
mod steps;
mod template;
#[cfg(test)]
mod tests;
mod triggers;

use std::borrow::Cow;
use std::collections::HashMap;
use std::rc::Rc;

use buffa::MessageField;
use kiln_cel::{Checker, Evaluator};
use kiln_proto::kiln::v1 as ir;

use crate::diag::{Diagnostics, Pos};
use crate::files::Files;
use crate::yaml::{self, Kind, Node};
use names::closest;
use steps::declared_outputs;
use yaml_rust2::scanner::TScalarStyle;

pub use component::{component_refs, export_problem, published_refs, published_refs_with};
pub use failure::parse_duration;
pub use services::is_service_name;

// Keys accepted in v0, and keys from the design (docs/design/) that v0 rejects
// with "not supported in v0 yet" instead of "unknown key".
const TOP_KEYS: &[&str] = &["version", "on", "vars", "concurrency", "jobs"];
const TOP_FUTURE: &[&str] = &["inputs", "registries"];
const TRIGGER_KEYS: &[&str] = &["push", "pull_request"];
const TRIGGER_FUTURE: &[&str] = &["manual", "api"];
const JOB_KEYS: &[&str] = &[
    "needs",
    "runs-on",
    "image",
    "if",
    "env",
    "docker",
    "cache",
    "steps",
    "matrix",
    "fail_fast",
    "max_parallel",
    "concurrency",
    "timeout",
    "retry",
    "allow_failure",
    "services",
    "secrets",
    "identity",
    "guards",
];
const JOB_FUTURE: &[&str] = &["environment", "resources", "checkout", "post"];
const STEP_KEYS: &[&str] = &[
    "id",
    "uses",
    "with",
    "name",
    "run",
    "dir",
    "env",
    "if",
    "cache",
    "files",
    "outputs",
    "push",
    "timeout",
    "allow_failure",
    "secrets",
    "identity",
];
const CONCURRENCY_KEYS: &[&str] = &["group", "policy"];
const STEP_FUTURE: &[&str] = &["reports", "annotate", "image"];
const RETRY_KEYS: &[&str] = &["when", "exit_codes", "max"];

/// Most attempts one `retry:` rule may add (Buildkite's limit).
pub const MAX_RETRIES: u32 = 10;

/// Most instances one job's matrix may make (GitHub's and Tekton's limit).
pub const MAX_MATRIX_JOBS: usize = 256;

/// Most jobs a pipeline may have once its matrices are expanded.
pub const MAX_JOBS: usize = 512;

/// The types a step's `outputs:` may declare, as CEL writes them.
pub const OUTPUT_TYPES: &[&str] = &["string", "bool", "int", "list(string)"];

/// CEL's reserved words: an output can't be named one, since
/// `jobs.x.outputs.<name>` wouldn't parse.
const CEL_RESERVED: &[&str] = &[
    "true",
    "false",
    "null",
    "in",
    "as",
    "break",
    "const",
    "continue",
    "else",
    "for",
    "function",
    "if",
    "import",
    "let",
    "loop",
    "package",
    "namespace",
    "return",
    "var",
    "void",
    "while",
];

/// Result types a `${{ }}` part may have; they are converted to text.
const TEXT_TYPES: &[&str] = &["string", "int", "uint", "double", "bool", "dyn"];

/// What type an expression must have.
#[derive(Clone, Copy, PartialEq)]
enum Want {
    Any,
    Bool,
    Text,
}

/// What an expression can read besides `event` and `vars.*`.
#[derive(Clone, Copy)]
enum Scope<'a> {
    /// A var: no `jobs` or `matrix`, since vars are evaluated before any job
    /// runs, once for all of them.
    Var,
    /// Inside a job: `jobs.<name>` for the jobs it needs, and `matrix.*` if
    /// it has a matrix. In a step, also `steps.<id>` for the steps before it
    /// that have an id (`Some`, maybe empty); `None` at the job's level.
    Job(&'a [String], Option<&'a MatrixKeys>, Option<&'a [StepDecl]>),
    /// A matrix job's `runs-on`, resolved when the pipeline compiles: only
    /// `matrix.*`, not even `event` or `vars`.
    RunsOn(&'a MatrixKeys),
    /// A concurrency group's name, evaluated when the run is planned:
    /// `event`, `vars` and a job's `matrix.*`, but no `jobs`. `None` for
    /// the pipeline's group, or a job without a matrix.
    Group(Option<&'a MatrixKeys>),
}

/// A step that has an `id`, as the steps after it see it.
struct StepDecl {
    id: String,
    /// Its outputs, as (name, type).
    outputs: Vec<(String, String)>,
}

/// The keys of a job's matrix entries.
#[derive(Default, Clone)]
struct MatrixKeys {
    /// Every key, in order of first appearance.
    all: Vec<String>,
    /// Each entry's keys.
    entries: Vec<Vec<String>>,
}

impl MatrixKeys {
    /// Keys every entry sets: the ones expressions may read.
    fn common(&self) -> impl Iterator<Item = &String> {
        self.all
            .iter()
            .filter(|k| self.entries.iter().all(|e| e.contains(k)))
    }

    /// The first entry (1-based) that doesn't set `key`.
    fn missing_from(&self, key: &str) -> Option<usize> {
        self.entries
            .iter()
            .position(|e| !e.iter().any(|k| k == key))
            .map(|i| i + 1)
    }
}

/// A job's parsed `matrix:`.
#[derive(Default, Clone)]
struct Matrix {
    keys: MatrixKeys,
    /// Every instance's values, in expansion order. Empty after an error.
    instances: Vec<Vec<(String, String)>>,
}

/// Where an expression is, for messages and exact error columns.
struct Site {
    what: String,
    pos: Pos,
    /// Byte offset of the expression's first character in the file, if exact.
    start: Option<usize>,
}

#[derive(Clone)]
struct Entry {
    key: String,
    key_pos: Pos,
    value: Node,
}

/// Compiles a pipeline file. `path` is used in messages and stored in the
/// IR. `files` holds the repository's other files at the same commit, for
/// the components the pipeline uses.
pub fn compile(
    path: &str,
    src: &str,
    files: &dyn Files,
    published: Option<&crate::files::Published>,
    checker: &mut Checker,
) -> Result<ir::Pipeline, Diagnostics> {
    let mut c = Compiler {
        src: Cow::Borrowed(src),
        diags: Diagnostics::new(path),
        checker,
        files,
        published,
        lock: None,
        components: HashMap::new(),
        var_names: Vec::new(),
        var_types: Vec::new(),
        job_names: Vec::new(),
        job_outputs: HashMap::new(),
        templates: HashMap::new(),
        tmpl: None,
        evaluator: None,
    };
    let pipeline = c.pipeline();
    match pipeline {
        Some(mut p) if c.diags.is_empty() => {
            p.source_path = path.to_string();
            Ok(p)
        }
        _ => Err(c.diags),
    }
}

struct Compiler<'a> {
    /// The file being compiled: the pipeline file, or a component's
    /// `component.yaml` while it is read ([`Compiler::in_file`]).
    src: Cow<'a, str>,
    diags: Diagnostics,
    checker: &'a mut Checker,
    /// The repository's files, for the components the pipeline uses.
    files: &'a dyn Files,
    /// Published components' files, by digest.
    published: Option<&'a crate::files::Published>,
    /// `kiln.lock`, read at the first published `uses:`; `None` inside if it
    /// had problems (reported once).
    lock: Option<Option<Rc<crate::lock::Lock>>>,
    /// The components read so far, by origin; `None` if one had problems.
    components: HashMap<String, Option<Rc<component::Manifest>>>,
    var_names: Vec<String>,
    /// Checked vars and their types, in dependency order.
    var_types: Vec<(String, String)>,
    job_names: Vec<String>,
    /// Each job's declared outputs and their types, read before any job is
    /// compiled, for the expressions of the jobs that need it.
    job_outputs: HashMap<String, Vec<(String, String)>>,
    /// The pipeline's jobs that use a template, by key: the template and
    /// the jobs it makes, read before any job is compiled.
    templates: HashMap<String, template::Call>,
    /// While a template's job is compiled: what its expressions may read.
    tmpl: Option<Rc<template::Scope>>,
    /// Evaluates matrix jobs' `runs-on`, made when first needed.
    evaluator: Option<Evaluator>,
}

fn loc(p: Pos) -> MessageField<ir::Location, buffa::Inline<ir::Location>> {
    MessageField::some(ir::Location {
        line: p.line,
        column: p.column,
        ..Default::default()
    })
}

impl Compiler<'_> {
    fn pipeline(&mut self) -> Option<ir::Pipeline> {
        let root = match yaml::parse(&self.src) {
            Ok(root) => root,
            Err(e) => {
                self.diags
                    .add(e.pos, format!("invalid YAML: {}", e.message));
                return None;
            }
        };
        let entries = self.mapping(&root, "pipeline");
        self.check_keys(&entries, TOP_KEYS, TOP_FUTURE, "pipeline");
        let get = |k: &str| entries.iter().find(|e| e.key == k);
        let mut p = ir::Pipeline::default();

        match get("version") {
            None => self
                .diags
                .add(root.pos, "pipeline: missing required key \"version\""),
            Some(e) => {
                if let Some(v) = self.scalar(&e.value, "version")
                    && v != "0"
                {
                    self.diags.add(
                        e.value.pos,
                        format!("version: only version 0 is supported, got {v:?}"),
                    );
                }
            }
        }
        match get("on") {
            None => self
                .diags
                .add(root.pos, "pipeline: missing required key \"on\""),
            Some(e) => p.triggers = MessageField::some(self.triggers(&e.value)),
        }
        // Job names first, for suggestions in expressions that name jobs,
        // and their outputs, for the jobs that need them. Problems with
        // either are reported when the job itself is compiled.
        // A job that uses a template stands for the jobs it makes.
        if let Some(e) = get("jobs") {
            for job in self.mapping(&e.value, "jobs") {
                if self.template_names(&job) {
                    continue;
                }
                self.job_outputs
                    .insert(job.key.clone(), declared_outputs(&job.value));
                self.job_names.push(job.key);
            }
        }
        if let Some(e) = get("vars") {
            p.vars = self.vars(&e.value);
        }
        if let Some(e) = get("concurrency")
            && let Some(c) = self.concurrency(&e.value, "concurrency", None, true)
        {
            p.concurrency = MessageField::some(c);
        }
        match get("jobs") {
            None => self
                .diags
                .add(root.pos, "pipeline: missing required key \"jobs\""),
            Some(e) => p.jobs = self.jobs(e),
        }
        Some(p)
    }

    // --- YAML helpers ---

    /// The entries of a mapping. A null value is an empty mapping.
    fn mapping(&mut self, n: &Node, what: &str) -> Vec<Entry> {
        let pairs = match &n.kind {
            _ if n.is_null() => return Vec::new(),
            Kind::Map(pairs) => pairs,
            Kind::Alias => {
                self.diags
                    .add(n.pos, format!("{what}: YAML aliases are not supported"));
                return Vec::new();
            }
            _ => {
                self.diags.add(n.pos, format!("{what} must be a mapping"));
                return Vec::new();
            }
        };
        let mut out: Vec<Entry> = Vec::new();
        for (k, v) in pairs {
            let Kind::Scalar(key) = &k.kind else {
                self.diags
                    .add(k.pos, format!("{what}: keys must be strings"));
                continue;
            };
            if key.value == "<<" {
                self.diags.add(
                    k.pos,
                    format!("{what}: YAML merge keys (<<) are not supported"),
                );
                continue;
            }
            if let Some(first) = out.iter().find(|e| e.key == key.value) {
                let at = first.key_pos;
                self.diags.add(
                    k.pos,
                    format!(
                        "{what}: duplicate key {:?} (first defined at {}:{})",
                        key.value, at.line, at.column
                    ),
                );
                continue;
            }
            // An empty value is positioned where the next token starts; point at the key instead.
            let mut value = v.clone();
            if value.is_null() {
                value.pos = k.pos;
            }
            out.push(Entry {
                key: key.value.clone(),
                key_pos: k.pos,
                value,
            });
        }
        out
    }

    /// A scalar's text. Numbers and booleans are returned as written.
    fn scalar(&mut self, n: &Node, what: &str) -> Option<String> {
        match &n.kind {
            _ if n.is_null() => self.diags.add(n.pos, format!("{what} must not be empty")),
            Kind::Scalar(s) => return Some(s.value.clone()),
            Kind::Alias => self
                .diags
                .add(n.pos, format!("{what}: YAML aliases are not supported")),
            _ => self.diags.add(n.pos, format!("{what} must be a string")),
        }
        None
    }

    /// A plain `true` or `false`. Quoted strings and YAML 1.1 spellings
    /// (`yes`, `on`) are rejected rather than guessed at.
    fn boolean(&mut self, n: &Node, what: &str) -> Option<bool> {
        if let Kind::Scalar(s) = &n.kind
            && s.style == TScalarStyle::Plain
        {
            match s.value.as_str() {
                "true" => return Some(true),
                "false" => return Some(false),
                _ => {}
            }
        }
        if !matches!(n.kind, Kind::Alias) && !n.is_null() {
            self.diags
                .add(n.pos, format!("{what} must be true or false"));
            return None;
        }
        self.scalar(n, what);
        None
    }

    /// A single scalar or a sequence of scalars.
    fn string_list(&mut self, n: &Node, what: &str) -> Vec<String> {
        match &n.kind {
            _ if n.is_null() => Vec::new(),
            Kind::Seq(items) => items
                .iter()
                .filter_map(|item| self.scalar(item, &format!("{what} item")))
                .collect(),
            _ => self.scalar(n, what).into_iter().collect(),
        }
    }

    /// Reports keys that aren't allowed. `future` keys are known parts of the
    /// design that v0 doesn't implement yet.
    fn check_keys(&mut self, entries: &[Entry], allowed: &[&str], future: &[&str], what: &str) {
        for e in entries {
            if allowed.contains(&e.key.as_str()) {
                continue;
            }
            if what == "on" && e.key == "schedule" {
                self.diags.add(
                    e.key_pos,
                    "on: schedules aren't part of the pipeline: create them on the server \
                     with `kiln schedules create`, and every pipeline runs on them"
                        .to_string(),
                );
                continue;
            }
            if future.contains(&e.key.as_str()) {
                self.diags.add(
                    e.key_pos,
                    format!("{what}: {:?} is not supported in v0 yet", e.key),
                );
                continue;
            }
            let hint = closest(&e.key, allowed)
                .map(|s| format!(" (did you mean {s:?}?)"))
                .unwrap_or_default();
            self.diags
                .add(e.key_pos, format!("{what}: unknown key {:?}{hint}", e.key));
        }
    }

    // --- Triggers ---

    // --- Vars ---

    // --- Jobs ---

    // --- Expressions ---
}
