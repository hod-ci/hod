//! YAML → `kiln.v1.Pipeline`, with every CEL expression type-checked.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use buffa::MessageField;
use kiln_cel::objects_compat::{Key, Map};
use kiln_cel::{Activation, COST_LIMIT, Checker, Decl, Evaluator, Outcome, Value};
use kiln_proto::kiln::v1 as ir;

use crate::diag::{Diagnostics, Pos};
use crate::presets;
use crate::yaml::{self, Kind, Node};
use yaml_rust2::scanner::TScalarStyle;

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
];
const JOB_FUTURE: &[&str] = &[
    "environment",
    "secrets",
    "identity",
    "resources",
    "checkout",
    "uses",
    "with",
    "post",
];
const STEP_KEYS: &[&str] = &[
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
];
const CONCURRENCY_KEYS: &[&str] = &["group", "policy"];
const STEP_FUTURE: &[&str] = &[
    "uses", "with", "id", "secrets", "identity", "reports", "annotate", "image",
];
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
    /// it has a matrix.
    Job(&'a [String], Option<&'a MatrixKeys>),
    /// A matrix job's `runs-on`, resolved when the pipeline compiles: only
    /// `matrix.*`, not even `event` or `vars`.
    RunsOn(&'a MatrixKeys),
    /// A concurrency group's name, evaluated when the run is planned:
    /// `event`, `vars` and a job's `matrix.*`, but no `jobs`. `None` for
    /// the pipeline's group, or a job without a matrix.
    Group(Option<&'a MatrixKeys>),
}

/// The keys of a job's matrix entries.
#[derive(Default)]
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
#[derive(Default)]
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

struct Entry {
    key: String,
    key_pos: Pos,
    value: Node,
}

/// Compiles a pipeline file. `path` is used in messages and stored in the IR.
pub fn compile(path: &str, src: &str, checker: &mut Checker) -> Result<ir::Pipeline, Diagnostics> {
    let mut c = Compiler {
        src,
        diags: Diagnostics::new(path),
        checker,
        var_names: Vec::new(),
        var_types: Vec::new(),
        job_names: Vec::new(),
        job_outputs: HashMap::new(),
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
    src: &'a str,
    diags: Diagnostics,
    checker: &'a mut Checker,
    var_names: Vec<String>,
    /// Checked vars and their types, in dependency order.
    var_types: Vec<(String, String)>,
    job_names: Vec<String>,
    /// Each job's declared outputs and their types, read before any job is
    /// compiled, for the expressions of the jobs that need it.
    job_outputs: HashMap<String, Vec<(String, String)>>,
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
        let root = match yaml::parse(self.src) {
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
        if let Some(e) = get("jobs") {
            for job in self.mapping(&e.value, "jobs") {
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

    /// `on: [push, pull_request]` or a mapping with filters.
    fn triggers(&mut self, n: &Node) -> ir::Triggers {
        let mut t = ir::Triggers::default();
        if let Kind::Seq(items) = &n.kind {
            for item in items {
                let Some(name) = self.scalar(item, "on item") else {
                    continue;
                };
                let entry = Entry {
                    key: name.clone(),
                    key_pos: item.pos,
                    value: null_at(item.pos),
                };
                self.check_keys(
                    std::slice::from_ref(&entry),
                    TRIGGER_KEYS,
                    TRIGGER_FUTURE,
                    "on",
                );
                self.set_trigger(&mut t, &name, &entry.value);
            }
            return t;
        }
        let entries = self.mapping(n, "on");
        self.check_keys(&entries, TRIGGER_KEYS, TRIGGER_FUTURE, "on");
        for e in &entries {
            self.set_trigger(&mut t, &e.key, &e.value);
        }
        t
    }

    fn set_trigger(&mut self, t: &mut ir::Triggers, name: &str, filters: &Node) {
        match name {
            "push" => {
                let mut push = ir::PushTrigger::default();
                let entries = self.mapping(filters, "on.push");
                self.check_keys(
                    &entries,
                    &["branches", "tags"],
                    &["paths", "paths-ignore"],
                    "on.push",
                );
                for e in &entries {
                    match e.key.as_str() {
                        "branches" => {
                            push.branches = self.string_list(&e.value, "on.push.branches")
                        }
                        "tags" => push.tags = self.string_list(&e.value, "on.push.tags"),
                        _ => {}
                    }
                }
                t.push = MessageField::some(push);
            }
            "pull_request" => {
                let mut pr = ir::PullRequestTrigger::default();
                let entries = self.mapping(filters, "on.pull_request");
                self.check_keys(
                    &entries,
                    &["branches"],
                    &["paths", "paths-ignore", "types"],
                    "on.pull_request",
                );
                for e in &entries {
                    if e.key == "branches" {
                        pr.branches = self.string_list(&e.value, "on.pull_request.branches");
                    }
                }
                t.pull_request = MessageField::some(pr);
            }
            _ => {}
        }
    }

    // --- Vars ---

    /// The vars in dependency order. A var may read others as `vars.<name>`;
    /// cycles are errors.
    fn vars(&mut self, n: &Node) -> Vec<ir::Var> {
        let entries = self.mapping(n, "vars");
        let mut defs: BTreeMap<String, (ir::Expr, Site)> = BTreeMap::new();
        for e in &entries {
            if !is_ident(&e.key) {
                self.diags.add(
                    e.key_pos,
                    format!("vars: {:?} is not a valid name (letters, digits, _)", e.key),
                );
                continue;
            }
            self.var_names.push(e.key.clone());
            if let Some(parsed) = self.parse_expr(&e.value, format!("vars.{}", e.key)) {
                defs.insert(e.key.clone(), parsed);
            }
        }

        let names: Vec<String> = defs.keys().cloned().collect();
        let mut deps: HashMap<String, Vec<String>> = HashMap::new();
        for (name, (x, _)) in &defs {
            let refs = kiln_cel::references(&x.source).unwrap_or_default();
            deps.insert(
                name.clone(),
                refs.vars
                    .into_iter()
                    .filter(|v| defs.contains_key(v))
                    .collect(),
            );
        }
        let order = match topo_sort(&names, &deps) {
            Ok(order) => order,
            Err(cycle) => {
                let pos = defs[&cycle[0]].1.pos;
                let mut path = cycle.clone();
                path.push(cycle[0].clone());
                self.diags
                    .add(pos, format!("vars: cycle: {}", path.join(" -> ")));
                return Vec::new();
            }
        };

        let mut out = Vec::new();
        for name in order {
            let (mut x, site) = defs
                .remove(&name)
                .expect("the order lists each definition once");
            let ty = self
                .check(&mut x, &site, Want::Any, Scope::Var)
                .unwrap_or_else(|| "dyn".into());
            self.var_types.push((name.clone(), ty));
            out.push(ir::Var {
                name,
                expr: MessageField::some(x),
                ..Default::default()
            });
        }
        out
    }

    // --- Jobs ---

    fn jobs(&mut self, e: &Entry) -> Vec<ir::Job> {
        let entries = self.mapping(&e.value, "jobs");
        if entries.is_empty() {
            self.diags
                .add(e.key_pos, "jobs: at least one job is required");
        }
        let mut jobs = Vec::new();
        for je in &entries {
            if !is_job_name(&je.key) {
                self.diags.add(
                    je.key_pos,
                    format!(
                        "jobs: {:?} is not a valid job name (letters, digits, _ and -)",
                        je.key
                    ),
                );
                continue;
            }
            jobs.extend(self.job(je));
        }
        if jobs.len() > MAX_JOBS {
            self.diags.add(
                e.key_pos,
                format!(
                    "jobs: the pipeline has {} jobs once matrices are expanded; at most {MAX_JOBS} are allowed",
                    jobs.len()
                ),
            );
        }
        // By key, then a matrix's instances in expansion order (not by
        // name, which would put "1.10" before "1.9").
        jobs.sort_by(|a, b| {
            crate::job_key(a)
                .cmp(crate::job_key(b))
                .then_with(|| instance_index(a).cmp(&instance_index(b)))
        });
        self.check_needs(&jobs);
        jobs
    }

    /// A job, or one job per instance of its matrix.
    fn job(&mut self, e: &Entry) -> Vec<ir::Job> {
        let what = format!("job {}", e.key);
        let mut j = ir::Job {
            name: e.key.clone(),
            location: loc(e.key_pos),
            ..Default::default()
        };
        let entries = self.mapping(&e.value, &what);
        self.check_keys(&entries, JOB_KEYS, JOB_FUTURE, &what);
        // needs first: expressions anywhere in the job may read jobs.<needed>.
        if let Some(f) = entries.iter().find(|f| f.key == "needs") {
            j.needs = self.string_list(&f.value, &format!("{what}: needs"));
        }
        let needs = j.needs.clone();
        let matrix = entries
            .iter()
            .find(|f| f.key == "matrix")
            .map(|f| self.matrix(&f.value, &e.key));
        let keys = matrix.as_ref().map(|m| &m.keys);
        let scope = Scope::Job(&needs, keys);
        let mut have_steps = false;
        let mut runs_on = Vec::new();
        let (mut fail_fast, mut max_parallel) = (false, 0);
        for f in &entries {
            match f.key.as_str() {
                "runs-on" => runs_on = self.runs_on(&f.value, &what, keys),
                "fail_fast" | "max_parallel" if matrix.is_none() => self.diags.add(
                    f.key_pos,
                    format!("{what}: {} only applies to a job with a matrix", f.key),
                ),
                "fail_fast" => {
                    fail_fast = self
                        .boolean(&f.value, &format!("{what}: fail_fast"))
                        .unwrap_or_default()
                }
                "max_parallel" => {
                    max_parallel = self
                        .count(&f.value, &format!("{what}: max_parallel"))
                        .unwrap_or_default()
                }
                "concurrency" => {
                    let w = format!("{what}: concurrency");
                    if let Some(c) = self.concurrency(&f.value, &w, keys, false) {
                        j.concurrency = MessageField::some(c);
                    }
                }
                "timeout" => {
                    j.timeout_ms = self
                        .duration(&f.value, &format!("{what}: timeout"))
                        .unwrap_or_default()
                }
                "retry" => j.retry = self.retry(&f.value, &format!("{what}: retry")),
                "allow_failure" => {
                    let w = format!("{what}: allow_failure");
                    if let Some(a) = self.allow_failure(&f.value, &w) {
                        j.allow_failure = MessageField::some(a);
                    }
                }
                "image" => {
                    if let Some(t) = self.template(&f.value, format!("{what}: image"), scope) {
                        j.image = MessageField::some(t);
                    }
                }
                "if" => {
                    if let Some(x) = self.expr(&f.value, format!("{what}: if"), Want::Bool, scope) {
                        j.condition = MessageField::some(x);
                    }
                }
                "env" => j.env = self.env(&f.value, &format!("{what}: env"), scope),
                "docker" => {
                    j.docker = self
                        .boolean(&f.value, &format!("{what}: docker"))
                        .unwrap_or_default()
                }
                "cache" => j.dependency_caches = self.dependency_caches(&f.value, &what),
                "services" => j.services = self.services(&f.value, &what, scope),
                "steps" => {
                    have_steps = true;
                    match &f.value.kind {
                        Kind::Seq(items) if !items.is_empty() => {
                            for (i, s) in items.iter().enumerate() {
                                let step = self.step(s, &what, i + 1, scope);
                                j.steps.push(step);
                            }
                        }
                        _ => self.diags.add(
                            f.value.pos,
                            format!("{what}: steps must be a non-empty list"),
                        ),
                    }
                }
                _ => {}
            }
        }
        if !have_steps {
            self.diags
                .add(e.key_pos, format!("{what}: missing required key \"steps\""));
        }
        // Other jobs read outputs by name, so a name is declared once.
        let mut seen: HashMap<&str, usize> = HashMap::new();
        for (i, step) in j.steps.iter().enumerate() {
            for o in &step.outputs {
                if let Some(first) = seen.insert(&o.name, i + 1) {
                    let pos = step.location.as_option().map_or(e.key_pos, |l| Pos {
                        line: l.line,
                        column: l.column,
                    });
                    self.diags.add(
                        pos,
                        format!(
                            "{what}: step {}: output {:?} is already declared by step {first}; output names are unique in a job",
                            i + 1,
                            o.name
                        ),
                    );
                }
            }
        }
        let instances = matrix.map(|m| m.instances).unwrap_or_default();
        if instances.is_empty() {
            j.runs_on = self.resolve_runs_on(&runs_on, &[], &what);
            return vec![j];
        }
        let mut out = Vec::with_capacity(instances.len());
        for (i, values) in instances.into_iter().enumerate() {
            let mut inst = j.clone();
            inst.name = instance_name(&e.key, &values);
            inst.runs_on = self.resolve_runs_on(&runs_on, &values, &format!("job {}", inst.name));
            inst.matrix = MessageField::some(ir::MatrixInstance {
                job: e.key.clone(),
                values: values
                    .into_iter()
                    .map(|(key, value)| ir::MatrixValue {
                        key,
                        value,
                        ..Default::default()
                    })
                    .collect(),
                // At most MAX_MATRIX_JOBS.
                index: u32::try_from(i + 1).unwrap_or(u32::MAX),
                fail_fast,
                max_parallel,
                ..Default::default()
            });
            out.push(inst);
        }
        out
    }

    /// A job's `matrix:`: a list of mappings from keys to values, each
    /// expanded into every combination of its values, or one such mapping.
    fn matrix(&mut self, n: &Node, job: &str) -> Matrix {
        let what = format!("job {job}: matrix");
        let maps: Vec<&Node> = match &n.kind {
            Kind::Map(_) => vec![n],
            Kind::Seq(items) if !items.is_empty() => items.iter().collect(),
            Kind::Alias => {
                self.diags
                    .add(n.pos, format!("{what}: YAML aliases are not supported"));
                return Matrix::default();
            }
            _ => {
                self.diags.add(
                    n.pos,
                    format!(
                        "{what} must be a list of mappings from keys to values, or one mapping"
                    ),
                );
                return Matrix::default();
            }
        };
        let single = matches!(n.kind, Kind::Map(_));
        let mut ok = true;
        let mut m = Matrix::default();
        let mut products: Vec<Vec<(String, Vec<String>)>> = Vec::new();
        for (i, node) in maps.iter().enumerate() {
            let ewhat = if single {
                what.clone()
            } else {
                format!("{what}: entry {}", i + 1)
            };
            let mut dims = Vec::new();
            if !matches!(node.kind, Kind::Map(_)) {
                self.diags.add(
                    node.pos,
                    format!("{ewhat} must be a mapping from keys to values"),
                );
                ok = false;
            } else {
                let entries = self.mapping(node, &ewhat);
                if entries.is_empty() {
                    self.diags
                        .add(node.pos, format!("{ewhat} needs at least one key"));
                    ok = false;
                }
                for e in entries {
                    if !is_ident(&e.key) {
                        self.diags.add(
                            e.key_pos,
                            format!(
                                "{ewhat}: {:?} is not a valid key (letters, digits and _)",
                                e.key
                            ),
                        );
                        ok = false;
                        continue;
                    }
                    let vwhat = format!("{ewhat}: {}", e.key);
                    let errors = self.diags.items.len();
                    let values = self.string_list(&e.value, &vwhat);
                    if self.diags.items.len() > errors {
                        ok = false;
                    } else if values.is_empty() {
                        self.diags
                            .add(e.value.pos, format!("{vwhat} needs at least one value"));
                        ok = false;
                    } else if values
                        .iter()
                        .any(|v| v.trim().is_empty() || v.chars().any(char::is_control))
                    {
                        self.diags.add(
                            e.value.pos,
                            format!(
                                "{vwhat}: values must not be empty or contain control characters"
                            ),
                        );
                        ok = false;
                    }
                    dims.push((e.key, values));
                }
            }
            let names: Vec<String> = dims.iter().map(|(k, _)| k.clone()).collect();
            for k in &names {
                if !m.keys.all.contains(k) {
                    m.keys.all.push(k.clone());
                }
            }
            m.keys.entries.push(names);
            products.push(dims);
        }
        if !ok {
            return m;
        }
        let total = products.iter().try_fold(0usize, |t, dims| {
            dims.iter()
                .try_fold(1usize, |p, (_, v)| p.checked_mul(v.len()))
                .and_then(|p| t.checked_add(p))
        });
        match total {
            Some(t) if t <= MAX_MATRIX_JOBS => {}
            Some(t) => {
                self.diags.add(
                    n.pos,
                    format!("{what} makes {t} jobs; at most {MAX_MATRIX_JOBS} are allowed"),
                );
                return m;
            }
            None => {
                self.diags.add(
                    n.pos,
                    format!("{what} makes more than {MAX_MATRIX_JOBS} jobs"),
                );
                return m;
            }
        }
        // Every combination, the first key outermost, as GitHub orders them.
        let mut instances: Vec<Vec<(String, String)>> = Vec::new();
        for dims in &products {
            let mut combos: Vec<Vec<(String, String)>> = vec![Vec::new()];
            for (k, values) in dims {
                combos = combos
                    .into_iter()
                    .flat_map(|c| {
                        values.iter().map(move |v| {
                            let mut c = c.clone();
                            c.push((k.clone(), v.clone()));
                            c
                        })
                    })
                    .collect();
            }
            instances.extend(combos);
        }
        let mut sets: Vec<Vec<(String, String)>> = Vec::new();
        let mut names: Vec<String> = Vec::new();
        for (i, values) in instances.iter().enumerate() {
            let mut set = values.clone();
            set.sort();
            let name = instance_name(job, values);
            if let Some(first) = sets.iter().position(|s| *s == set) {
                self.diags.add(
                    n.pos,
                    format!(
                        "{what}: {name:?} is listed twice (combinations {} and {})",
                        first + 1,
                        i + 1
                    ),
                );
                ok = false;
            } else if let Some(first) = names.iter().position(|s| *s == name) {
                self.diags.add(
                    n.pos,
                    format!(
                        "{what}: combinations {} and {} would both be named {name:?}",
                        first + 1,
                        i + 1
                    ),
                );
                ok = false;
            }
            sets.push(set);
            names.push(name);
        }
        if ok {
            m.instances = instances;
        }
        m
    }

    /// A job's `runs-on` labels, as templates. Only a matrix job's labels may
    /// contain `${{ }}`, reading `matrix.*`: labels are fixed when the
    /// pipeline compiles, since the server matches them to runners.
    fn runs_on(&mut self, n: &Node, what: &str, keys: Option<&MatrixKeys>) -> Vec<ir::Template> {
        let what = format!("{what}: runs-on");
        let items: Vec<Node> = match &n.kind {
            _ if n.is_null() => Vec::new(),
            Kind::Seq(items) => items.clone(),
            _ => vec![n.clone()],
        };
        let mut out = Vec::new();
        for item in &items {
            let Some(text) = self.scalar(item, &format!("{what} item")) else {
                continue;
            };
            if !text.contains("${{") {
                out.push(ir::Template {
                    parts: vec![ir::TemplatePart {
                        part: Some(ir::__buffa::oneof::template_part::Part::Literal(text)),
                        ..Default::default()
                    }],
                    location: loc(item.pos),
                    ..Default::default()
                });
                continue;
            }
            match keys {
                None => self.diags.add(
                    item.pos,
                    format!("{what}: ${{{{ }}}} is only allowed in a job with a matrix, as ${{{{ matrix.<key> }}}}"),
                ),
                Some(keys) => {
                    if let Some(t) = self.template(item, what.clone(), Scope::RunsOn(keys)) {
                        out.push(t);
                    }
                }
            }
        }
        out
    }

    /// Renders `runs-on` labels for one matrix instance (no values for a
    /// plain job).
    fn resolve_runs_on(
        &mut self,
        labels: &[ir::Template],
        values: &[(String, String)],
        what: &str,
    ) -> Vec<String> {
        use ir::__buffa::oneof::template_part::Part;
        let matrix: HashMap<Key, Value> = values
            .iter()
            .map(|(k, v)| (Key::from(k.clone()), Value::from(v.clone())))
            .collect();
        let act = Activation::new().set(
            "matrix",
            Value::Map(Map {
                map: Arc::new(matrix),
            }),
        );
        let evaluator = self.evaluator.get_or_insert_with(Evaluator::new);
        let mut out = Vec::new();
        let mut problems = Vec::new();
        for t in labels {
            let mut label = String::new();
            for part in &t.parts {
                match &part.part {
                    Some(Part::Literal(s)) => label.push_str(s),
                    Some(Part::Expr(x)) => match evaluator.eval(&x.source, &act) {
                        Ok(Outcome::Value(v)) => match kiln_cel::to_text(&v) {
                            Some(s) => label.push_str(&s),
                            None => problems.push(format!(
                                "{what}: runs-on: {:?} is {}, not text",
                                x.source,
                                kiln_cel::display(&v)
                            )),
                        },
                        Ok(Outcome::Unknown) => {}
                        Err(e) => {
                            problems.push(format!("{what}: runs-on: {:?}: {}", x.source, e.0))
                        }
                    },
                    None => {}
                }
            }
            if label.trim().is_empty() {
                problems.push(format!("{what}: runs-on: a label is empty"));
            }
            out.push(label);
        }
        let pos = labels
            .first()
            .and_then(|t| t.location.as_option())
            .map(|l| Pos {
                line: l.line,
                column: l.column,
            })
            .unwrap_or_default();
        for p in problems {
            self.diags.add(pos, p);
        }
        out
    }

    /// A `concurrency:` mapping: `group` (a template) and `policy`. The
    /// pipeline's group can't read `matrix.*`, and only the pipeline can
    /// use `policy: allow`, which needs no group.
    fn concurrency(
        &mut self,
        n: &Node,
        what: &str,
        keys: Option<&MatrixKeys>,
        top: bool,
    ) -> Option<ir::Concurrency> {
        use ir::ConcurrencyPolicy as P;
        if !matches!(n.kind, Kind::Map(_)) {
            self.diags.add(
                n.pos,
                format!("{what} must be a mapping with group and policy"),
            );
            return None;
        }
        let entries = self.mapping(n, what);
        self.check_keys(&entries, CONCURRENCY_KEYS, &[], what);
        let mut c = ir::Concurrency::default();
        let mut policy = P::CONCURRENCY_POLICY_BUFFER_ALL;
        let mut ok = true;
        if let Some(e) = entries.iter().find(|e| e.key == "policy") {
            let w = format!("{what}: policy");
            match self.scalar(&e.value, &w).as_deref() {
                Some("buffer_all") => policy = P::CONCURRENCY_POLICY_BUFFER_ALL,
                Some("buffer_one") => policy = P::CONCURRENCY_POLICY_BUFFER_ONE,
                Some("skip") => policy = P::CONCURRENCY_POLICY_SKIP,
                Some("cancel_other") => policy = P::CONCURRENCY_POLICY_CANCEL_OTHER,
                Some("allow") if top => policy = P::CONCURRENCY_POLICY_ALLOW,
                Some("allow") => {
                    self.diags.add(
                        e.value.pos,
                        format!("{w}: allow only applies to the pipeline's concurrency; leave concurrency out to run the job in parallel"),
                    );
                    ok = false;
                }
                Some(other) => {
                    let known = ["buffer_all", "buffer_one", "skip", "cancel_other", "allow"];
                    let hint = closest(other, &known)
                        .map(|s| format!(" (did you mean {s:?}?)"))
                        .unwrap_or_default();
                    self.diags.add(
                        e.value.pos,
                        format!("{w}: unknown policy {other:?}{hint}; use buffer_all, buffer_one, skip, cancel_other or allow"),
                    );
                    ok = false;
                }
                None => ok = false,
            }
        }
        let allow = policy == P::CONCURRENCY_POLICY_ALLOW;
        match entries.iter().find(|e| e.key == "group") {
            Some(e) if allow => {
                self.diags
                    .add(e.key_pos, format!("{what}: policy allow takes no group"));
                ok = false;
            }
            Some(e) => {
                let w = format!("{what}: group");
                match self.template(&e.value, w.clone(), Scope::Group(keys)) {
                    Some(t) if t.parts.is_empty() => {
                        self.diags
                            .add(e.value.pos, format!("{w} must not be empty"));
                        ok = false;
                    }
                    Some(t) => c.group = MessageField::some(t),
                    None => ok = false,
                }
            }
            None if allow => {}
            None => {
                self.diags
                    .add(n.pos, format!("{what}: missing required key \"group\""));
                ok = false;
            }
        }
        c.policy = policy.into();
        ok.then_some(c)
    }

    /// A duration such as `90s`, `30m` or `1h30m` (units `d`, `h`, `m`
    /// and `s`, largest first), of at least a second, in milliseconds.
    fn duration(&mut self, n: &Node, what: &str) -> Option<u64> {
        let text = self.scalar(n, what)?;
        match parse_duration(&text) {
            Some(ms) if ms >= 1000 => Some(ms),
            Some(_) => {
                self.diags.add(n.pos, format!("{what} must be at least 1s"));
                None
            }
            None => {
                self.diags.add(
                    n.pos,
                    format!("{what}: {text:?} is not a duration; write it like 90s, 30m or 1h30m"),
                );
                None
            }
        }
    }

    /// A list of exit codes, from 1 to 255: one, or a list.
    fn exit_codes(&mut self, n: &Node, what: &str) -> Vec<i32> {
        let items = match &n.kind {
            Kind::Seq(items) if !items.is_empty() => items.clone(),
            Kind::Seq(_) => {
                self.diags
                    .add(n.pos, format!("{what} needs at least one exit code"));
                return Vec::new();
            }
            _ => vec![n.clone()],
        };
        let mut out = Vec::new();
        for item in &items {
            let code = match &item.kind {
                Kind::Scalar(s) if s.style == TScalarStyle::Plain => s.value.parse::<i32>().ok(),
                _ => None,
            };
            match code {
                Some(c @ 1..=255) => out.push(c),
                _ => self.diags.add(
                    item.pos,
                    format!("{what}: exit codes are whole numbers from 1 to 255"),
                ),
            }
        }
        out
    }

    /// `allow_failure:`: `true` (every failure), `false`, or
    /// `{exit_codes: [...]}` (failures with those exit codes).
    fn allow_failure(&mut self, n: &Node, what: &str) -> Option<ir::AllowFailure> {
        if let Kind::Map(_) = &n.kind {
            let entries = self.mapping(n, what);
            self.check_keys(&entries, &["exit_codes"], &[], what);
            let Some(e) = entries.iter().find(|e| e.key == "exit_codes") else {
                self.diags.add(
                    n.pos,
                    format!(
                        "{what}: missing required key \"exit_codes\" (or write allow_failure: true)"
                    ),
                );
                return None;
            };
            let codes = self.exit_codes(&e.value, &format!("{what}: exit_codes"));
            return (!codes.is_empty()).then(|| ir::AllowFailure {
                exit_codes: codes,
                ..Default::default()
            });
        }
        let any = self.boolean(n, &format!("{what} (or {{exit_codes: [...]}})"))?;
        any.then(|| ir::AllowFailure {
            any: true,
            ..Default::default()
        })
    }

    /// `retry:`: a number of attempts (`retry: 2`, one rule matching every
    /// failure), or a list of rules `{when, exit_codes, max}`.
    fn retry(&mut self, n: &Node, what: &str) -> Vec<ir::RetryRule> {
        let max = |c: &mut Self, n: &Node, what: &str| -> Option<u32> {
            let v = c.count(n, what)?;
            if v > MAX_RETRIES {
                c.diags
                    .add(n.pos, format!("{what} is at most {MAX_RETRIES}"));
                return None;
            }
            Some(v)
        };
        let items = match &n.kind {
            Kind::Seq(items) if !items.is_empty() => items.clone(),
            Kind::Scalar(_) => {
                return max(self, n, what)
                    .map(|m| {
                        vec![ir::RetryRule {
                            max: m,
                            ..Default::default()
                        }]
                    })
                    .unwrap_or_default();
            }
            _ => {
                self.diags.add(
                    n.pos,
                    format!("{what} must be a number of attempts, or a list of rules {{when, exit_codes, max}}"),
                );
                return Vec::new();
            }
        };
        let mut rules = Vec::new();
        for (i, item) in items.iter().enumerate() {
            let rwhat = format!("{what}: rule {}", i + 1);
            if !matches!(item.kind, Kind::Map(_)) {
                self.diags.add(
                    item.pos,
                    format!("{rwhat} must be a mapping with when, exit_codes and max"),
                );
                continue;
            }
            let entries = self.mapping(item, &rwhat);
            self.check_keys(&entries, RETRY_KEYS, &[], &rwhat);
            let mut rule = ir::RetryRule {
                max: 2,
                ..Default::default()
            };
            for e in &entries {
                match e.key.as_str() {
                    "max" => rule.max = max(self, &e.value, &format!("{rwhat}: max")).unwrap_or(2),
                    "exit_codes" => {
                        rule.exit_codes = self.exit_codes(&e.value, &format!("{rwhat}: exit_codes"))
                    }
                    "when" => {
                        use ir::RetryWhen as W;
                        for w in self.string_list(&e.value, &format!("{rwhat}: when")) {
                            let when = match w.as_str() {
                                "failure" => W::RETRY_WHEN_FAILURE,
                                "timeout" => W::RETRY_WHEN_TIMEOUT,
                                "error" => W::RETRY_WHEN_ERROR,
                                other => {
                                    self.diags.add(
                                        e.value.pos,
                                        format!("{rwhat}: when: unknown {other:?}; use failure, timeout or error"),
                                    );
                                    continue;
                                }
                            };
                            rule.when.push(when.into());
                        }
                    }
                    _ => {}
                }
            }
            // Exit codes come from failed steps, so a rule with them can
            // only match failures.
            if !rule.exit_codes.is_empty()
                && !rule.when.is_empty()
                && !rule
                    .when
                    .contains(&ir::RetryWhen::RETRY_WHEN_FAILURE.into())
            {
                self.diags.add(
                    item.pos,
                    format!(
                        "{rwhat}: exit_codes only match failures, so when must include failure"
                    ),
                );
            }
            rules.push(rule);
        }
        rules
    }

    /// A whole number of at least 1.
    fn count(&mut self, n: &Node, what: &str) -> Option<u32> {
        if let Kind::Scalar(s) = &n.kind
            && s.style == TScalarStyle::Plain
            && let Ok(v) = s.value.parse::<u32>()
            && v >= 1
        {
            return Some(v);
        }
        if !matches!(n.kind, Kind::Alias) && !n.is_null() {
            self.diags.add(
                n.pos,
                format!("{what} must be a whole number of at least 1"),
            );
            return None;
        }
        self.scalar(n, what);
        None
    }

    /// A job's `cache:`: a list of preset names and `{paths, key_files}`
    /// mappings (pipeline-format.md, section 7).
    fn dependency_caches(&mut self, n: &Node, job: &str) -> Vec<ir::DependencyCache> {
        let what = format!("{job}: cache");
        let Kind::Seq(items) = &n.kind else {
            self.diags.add(
                n.pos,
                format!(
                    "{what} must be a list of presets ({}) or {{paths, key_files}} entries",
                    presets::cache_presets().join(", ")
                ),
            );
            return Vec::new();
        };
        let mut out: Vec<ir::DependencyCache> = Vec::new();
        for item in items {
            let mut c = if let Kind::Scalar(name) = &item.kind {
                match presets::cache_preset(&name.value) {
                    Some(c) => c,
                    None => {
                        let known = presets::cache_presets();
                        let hint = closest(&name.value, &known)
                            .map(|s| format!(" (did you mean {s:?}?)"))
                            .unwrap_or_default();
                        self.diags.add(
                            item.pos,
                            format!(
                                "{what}: unknown preset {:?}{hint}; built in: {}",
                                name.value,
                                known.join(", ")
                            ),
                        );
                        continue;
                    }
                }
            } else {
                let entries = self.mapping(item, &what);
                if entries.is_empty() {
                    continue;
                }
                self.check_keys(&entries, &["paths", "key_files"], &[], &what);
                let mut c = ir::DependencyCache::default();
                for e in &entries {
                    match e.key.as_str() {
                        "paths" => c.paths = self.string_list(&e.value, &format!("{what}: paths")),
                        "key_files" => {
                            c.key_files = self.string_list(&e.value, &format!("{what}: key_files"))
                        }
                        _ => {}
                    }
                }
                // Without key files an entry's key never changes, so it
                // would be saved once and never refreshed.
                for (key, list) in [("paths", &c.paths), ("key_files", &c.key_files)] {
                    if list.is_empty() {
                        self.diags.add(
                            item.pos,
                            format!("{what}: needs at least one entry in {key}"),
                        );
                    }
                }
                let problems: Vec<String> = c
                    .paths
                    .iter()
                    .filter_map(|p| presets::check_path(p).err())
                    .chain(
                        c.key_files
                            .iter()
                            .filter_map(|k| presets::check_key_file(k).err()),
                    )
                    .collect();
                for p in problems {
                    self.diags.add(item.pos, format!("{what}: {p}"));
                }
                c
            };
            if out
                .iter()
                .any(|o| o.paths == c.paths && o.origin == c.origin)
            {
                self.diags
                    .add(item.pos, format!("{what}: the same entry is listed twice"));
                continue;
            }
            c.location = loc(item.pos);
            out.push(c);
        }
        out
    }

    /// A step's `outputs:`: a mapping from names to types.
    fn step_outputs(&mut self, n: &Node, what: &str) -> Vec<ir::StepOutput> {
        let what = format!("{what}: outputs");
        if matches!(n.kind, Kind::Seq(_)) {
            self.diags.add(
                n.pos,
                format!(
                    "{what}: file paths are listed in `files:`; `outputs:` declares typed values, such as {{version: string}}"
                ),
            );
            return Vec::new();
        }
        let mut out: Vec<ir::StepOutput> = Vec::new();
        for e in self.mapping(n, &what) {
            if let Some(problem) = output_name_problem(&e.key) {
                self.diags.add(e.key_pos, format!("{what}: {problem}"));
                continue;
            }
            let Some(ty) = self.scalar(&e.value, &format!("{what}: {}", e.key)) else {
                continue;
            };
            let Some(ty) = output_type(&ty) else {
                self.diags.add(
                    e.value.pos,
                    format!(
                        "{what}: {}: unknown type {ty:?}; an output is one of {}",
                        e.key,
                        OUTPUT_TYPES.join(", ")
                    ),
                );
                continue;
            };
            out.push(ir::StepOutput {
                name: e.key,
                r#type: ty.to_string(),
                ..Default::default()
            });
        }
        out
    }

    fn step(&mut self, n: &Node, job: &str, index: usize, scope: Scope<'_>) -> ir::Step {
        let what = format!("{job}: step {index}");
        let mut s = ir::Step {
            location: loc(n.pos),
            ..Default::default()
        };
        let entries = self.mapping(n, &what);
        self.check_keys(&entries, STEP_KEYS, STEP_FUTURE, &what);
        let mut have_run = false;
        for f in &entries {
            match f.key.as_str() {
                "name" => {
                    s.name = self
                        .scalar(&f.value, &format!("{what}: name"))
                        .unwrap_or_default()
                }
                "run" => {
                    have_run = true;
                    s.run = self
                        .scalar(&f.value, &format!("{what}: run"))
                        .unwrap_or_default();
                    if s.run.contains("${{") {
                        self.diags.add(
                            f.value.pos,
                            format!(
                                "{what}: run must not contain ${{{{ }}}} expressions; \
                                 pass values through env and read them as $VARS (ADR-0002)"
                            ),
                        );
                    }
                }
                "dir" => {
                    s.dir = self
                        .scalar(&f.value, &format!("{what}: dir"))
                        .unwrap_or_default()
                }
                "env" => s.env = self.env(&f.value, &format!("{what}: env"), scope),
                "if" => {
                    if let Some(x) = self.expr(&f.value, format!("{what}: if"), Want::Bool, scope) {
                        s.condition = MessageField::some(x);
                    }
                }
                "cache" => {
                    let entries = self.mapping(&f.value, &format!("{what}: cache"));
                    self.check_keys(&entries, &["inputs"], &[], &format!("{what}: cache"));
                    let mut cache = ir::StepCache::default();
                    for x in &entries {
                        cache.inputs = self.string_list(&x.value, &format!("{what}: cache.inputs"));
                    }
                    if cache.inputs.is_empty() {
                        self.diags.add(
                            f.value.pos,
                            format!("{what}: cache needs at least one entry in inputs"),
                        );
                    }
                    s.cache = MessageField::some(cache);
                }
                "files" => s.files = self.string_list(&f.value, &format!("{what}: files")),
                "outputs" => s.outputs = self.step_outputs(&f.value, &what),
                "timeout" => {
                    s.timeout_ms = self
                        .duration(&f.value, &format!("{what}: timeout"))
                        .unwrap_or_default()
                }
                "allow_failure" => {
                    let w = format!("{what}: allow_failure");
                    if let Some(a) = self.allow_failure(&f.value, &w) {
                        s.allow_failure = MessageField::some(a);
                    }
                }
                "push" => {
                    s.push = self.string_list(&f.value, &format!("{what}: push"));
                    if s.push.is_empty() {
                        self.diags.add(
                            f.value.pos,
                            format!(
                                "{what}: push needs at least one ref pattern, such as refs/tags/v*"
                            ),
                        );
                    }
                    for p in &s.push {
                        if let Some(e) = crate::push::pattern_error(p) {
                            self.diags.add(f.value.pos, format!("{what}: push: {e}"));
                        }
                    }
                }
                _ => {}
            }
        }
        if !s.push.is_empty() && s.cache.is_set() {
            let pos = entries
                .iter()
                .find(|e| e.key == "cache")
                .map_or(n.pos, |e| e.key_pos);
            self.diags.add(
                pos,
                format!("{what}: a step that pushes has side effects, so it can't have cache:"),
            );
        }
        if !have_run && !entries.iter().any(|e| e.key == "uses") {
            self.diags
                .add(n.pos, format!("{what}: missing required key \"run\""));
        }
        if s.name.is_empty() {
            s.name = first_line(&s.run, 60);
        }
        s
    }

    /// A job's `services:`: a mapping from names to a service, or to an
    /// image (`redis: redis:7`).
    fn services(&mut self, n: &Node, job: &str, scope: Scope<'_>) -> Vec<ir::Service> {
        const KEYS: &[&str] = &["image", "env", "command", "entrypoint", "ports", "ready"];
        let what = format!("{job}: services");
        let mut out = Vec::new();
        for e in self.mapping(n, &what) {
            let swhat = format!("{what}.{}", e.key);
            if !is_service_name(&e.key) {
                self.diags.add(
                    e.key_pos,
                    format!(
                        "{what}: {:?} is not a valid service name: use lowercase letters, digits and \"-\", up to 63 characters",
                        e.key
                    ),
                );
                continue;
            }
            if e.key == "localhost" {
                self.diags.add(
                    e.key_pos,
                    format!("{what}: a service can't be named localhost"),
                );
                continue;
            }
            let mut s = ir::Service {
                name: e.key.clone(),
                location: loc(e.key_pos),
                ..Default::default()
            };
            if let Kind::Scalar(_) = &e.value.kind {
                if let Some(t) = self.template(&e.value, format!("{swhat}: image"), scope) {
                    s.image = MessageField::some(t);
                    out.push(s);
                }
                continue;
            }
            let entries = self.mapping(&e.value, &swhat);
            self.check_keys(&entries, KEYS, &[], &swhat);
            let mut have_image = false;
            for f in &entries {
                let fwhat = format!("{swhat}: {}", f.key);
                match f.key.as_str() {
                    "image" => {
                        have_image = true;
                        if let Some(t) = self.template(&f.value, fwhat, scope) {
                            s.image = MessageField::some(t);
                        }
                    }
                    "env" => {
                        for v in self.mapping(&f.value, &fwhat) {
                            if !is_ident(&v.key) {
                                self.diags.add(
                                    v.key_pos,
                                    format!("{fwhat}: {:?} is not a valid variable name", v.key),
                                );
                            } else if let Some(t) =
                                self.template(&v.value, format!("{fwhat}.{}", v.key), scope)
                            {
                                s.env.insert(v.key, t);
                            }
                        }
                    }
                    "command" | "entrypoint" => {
                        let Kind::Seq(items) = &f.value.kind else {
                            self.diags.add(
                                f.value.pos,
                                format!(
                                    "{fwhat} must be a list of arguments, such as [-c, fsync=off]"
                                ),
                            );
                            continue;
                        };
                        let args: Vec<ir::Template> = items
                            .iter()
                            .enumerate()
                            .filter_map(|(i, a)| {
                                self.template(a, format!("{fwhat} item {}", i + 1), scope)
                            })
                            .collect();
                        if f.key == "command" {
                            s.command = args;
                        } else {
                            s.entrypoint = args;
                        }
                    }
                    "ports" => {
                        let items: Vec<&Node> = match &f.value.kind {
                            Kind::Seq(items) => items.iter().collect(),
                            _ => vec![&f.value],
                        };
                        for p in items {
                            let text = self.scalar(p, &fwhat);
                            match text.as_deref().map(str::parse::<u16>) {
                                Some(Ok(port)) if port > 0 => s.ports.push(port.into()),
                                Some(_) => self.diags.add(
                                    p.pos,
                                    format!(
                                        "{fwhat}: {:?} is not a port number from 1 to 65535",
                                        text.unwrap_or_default()
                                    ),
                                ),
                                None => {}
                            }
                        }
                    }
                    "ready" => match &f.value.kind {
                        Kind::Map(_) => {
                            let r = self.mapping(&f.value, &fwhat);
                            self.check_keys(&r, &["run", "timeout"], &[], &fwhat);
                            let mut have_run = false;
                            for g in &r {
                                match g.key.as_str() {
                                    "run" => {
                                        have_run = true;
                                        if let Some(run) =
                                            self.scalar(&g.value, &format!("{fwhat}: run"))
                                        {
                                            s.ready = MessageField::some(ir::ReadyCheck {
                                                run,
                                                ..Default::default()
                                            });
                                        }
                                    }
                                    "timeout" => {
                                        s.ready_timeout_ms = self
                                            .duration(&g.value, &format!("{fwhat}: timeout"))
                                            .unwrap_or_default()
                                    }
                                    _ => {}
                                }
                            }
                            if !have_run && s.ready_timeout_ms == 0 {
                                self.diags
                                    .add(f.key_pos, format!("{fwhat}: needs run or timeout"));
                            }
                        }
                        _ => {
                            if let Some(run) = self.scalar(&f.value, &fwhat) {
                                s.ready = MessageField::some(ir::ReadyCheck {
                                    run,
                                    ..Default::default()
                                });
                            }
                        }
                    },
                    _ => {}
                }
            }
            if !have_image {
                self.diags.add(
                    e.key_pos,
                    format!("{swhat}: missing required key \"image\""),
                );
                continue;
            }
            out.push(s);
        }
        out
    }

    fn env(
        &mut self,
        n: &Node,
        what: &str,
        scope: Scope<'_>,
    ) -> buffa::__private::HashMap<String, ir::Template> {
        let mut out = buffa::__private::HashMap::default();
        for e in self.mapping(n, what) {
            if !is_ident(&e.key) {
                self.diags.add(
                    e.key_pos,
                    format!("{what}: {:?} is not a valid variable name", e.key),
                );
                continue;
            }
            if crate::BUILTIN_ENV.contains(&e.key.as_str()) {
                self.diags.add(
                    e.key_pos,
                    format!("{what}: {} is set by Kiln and can't be changed", e.key),
                );
                continue;
            }
            if let Some(t) = self.template(&e.value, format!("{what}.{}", e.key), scope) {
                out.insert(e.key, t);
            }
        }
        out
    }

    /// Checks that needs name real jobs and have no cycles.
    fn check_needs(&mut self, jobs: &[ir::Job]) {
        // A matrix's instances share their needs: check each job key once.
        let mut seen = HashSet::new();
        let jobs: Vec<&ir::Job> = jobs
            .iter()
            .filter(|j| seen.insert(crate::job_key(j)))
            .collect();
        let names: Vec<String> = jobs.iter().map(|j| crate::job_key(j).to_string()).collect();
        let mut deps: HashMap<String, Vec<String>> = HashMap::new();
        let pos = |j: &ir::Job| {
            j.location
                .as_option()
                .map(|l| Pos {
                    line: l.line,
                    column: l.column,
                })
                .unwrap_or_default()
        };
        for &j in &jobs {
            let key = crate::job_key(j);
            for n in &j.needs {
                if n == key {
                    self.diags.add(pos(j), format!("job {key}: needs itself"));
                } else if let Some((k, _)) = n.split_once(" (")
                    && names.iter().any(|x| x == k)
                {
                    self.diags.add(
                        pos(j),
                        format!(
                            "job {key}: needs {n:?}: needing one instance of a matrix isn't supported; need {k:?}, which waits for all of them"
                        ),
                    );
                } else if !names.contains(n) {
                    let hint = closest(n, &names)
                        .map(|s| format!(" (did you mean {s:?}?)"))
                        .unwrap_or_default();
                    self.diags
                        .add(pos(j), format!("job {key}: needs unknown job {n:?}{hint}"));
                } else {
                    deps.entry(key.to_string()).or_default().push(n.clone());
                }
            }
        }
        if let Err(cycle) = topo_sort(&names, &deps) {
            let first = jobs
                .iter()
                .find(|j| crate::job_key(j) == cycle[0])
                .expect("a cycle is made of job keys");
            let mut path = cycle.clone();
            path.push(cycle[0].clone());
            self.diags.add(
                pos(first),
                format!("jobs: needs cycle: {}", path.join(" -> ")),
            );
        }
    }

    // --- Expressions ---

    /// Reads an expression field (`if:`, a var) without checking it.
    fn parse_expr(&mut self, n: &Node, what: String) -> Option<(ir::Expr, Site)> {
        let raw = self.scalar(n, &what)?;
        let source = raw.trim();
        if source.starts_with("${{") {
            self.diags.add(
                n.pos,
                format!(
                    "{what}: write the expression without ${{{{ }}}}; this field is always CEL"
                ),
            );
            return None;
        }
        let lead = raw.len() - raw.trim_start().len();
        let start = match &n.kind {
            Kind::Scalar(s) => s.verbatim_at.map(|b| b + lead),
            _ => None,
        };
        let pos = start.map(|b| yaml::position(self.src, b)).unwrap_or(n.pos);
        let x = ir::Expr {
            source: source.to_string(),
            location: loc(pos),
            ..Default::default()
        };
        Some((x, Site { what, pos, start }))
    }

    /// Reads and checks an expression field.
    fn expr(&mut self, n: &Node, what: String, want: Want, scope: Scope<'_>) -> Option<ir::Expr> {
        let (mut x, site) = self.parse_expr(n, what)?;
        self.check(&mut x, &site, want, scope)?;
        Some(x)
    }

    /// Splits a string into literal parts and checked `${{ expr }}` parts.
    fn template(&mut self, n: &Node, what: String, scope: Scope<'_>) -> Option<ir::Template> {
        let value = self.scalar(n, &what)?;
        let base = match &n.kind {
            Kind::Scalar(s) => s.verbatim_at,
            _ => None,
        };
        let mut t = ir::Template {
            location: loc(n.pos),
            ..Default::default()
        };
        let literal = |s: &str| ir::TemplatePart {
            part: Some(ir::__buffa::oneof::template_part::Part::Literal(
                s.to_string(),
            )),
            ..Default::default()
        };
        let mut rest = 0;
        loop {
            let Some(open) = value[rest..].find("${{").map(|i| rest + i) else {
                if rest < value.len() {
                    t.parts.push(literal(&value[rest..]));
                }
                return Some(t);
            };
            if open > rest {
                t.parts.push(literal(&value[rest..open]));
            }
            let Some(close) = value[open..].find("}}").map(|i| open + i) else {
                self.diags.add(n.pos, format!("{what}: unclosed ${{{{"));
                return None;
            };
            let inner = &value[open + 3..close];
            let source = inner.trim();
            if source.is_empty() {
                self.diags.add(n.pos, format!("{what}: empty ${{{{ }}}}"));
                return None;
            }
            let start = base.map(|b| b + open + 3 + (inner.len() - inner.trim_start().len()));
            let pos = start.map(|b| yaml::position(self.src, b)).unwrap_or(n.pos);
            let mut x = ir::Expr {
                source: source.to_string(),
                location: loc(pos),
                ..Default::default()
            };
            let site = Site {
                what: what.clone(),
                pos,
                start,
            };
            self.check(&mut x, &site, Want::Text, scope);
            t.parts.push(ir::TemplatePart {
                part: Some(ir::__buffa::oneof::template_part::Part::Expr(Box::new(x))),
                ..Default::default()
            });
            rest = close + 2;
        }
    }

    /// Type-checks one expression and records its result type. Returns the
    /// type, or `None` after reporting problems.
    fn check(
        &mut self,
        x: &mut ir::Expr,
        site: &Site,
        want: Want,
        scope: Scope<'_>,
    ) -> Option<String> {
        let what = &site.what;
        if !self.check_references(x, site, scope) {
            return None;
        }
        let mut decls = Vec::new();
        if !matches!(scope, Scope::RunsOn(_)) {
            decls.push(Decl::new("event", "kiln.v1.Event"));
            decls.extend(
                self.var_types
                    .iter()
                    .map(|(n, t)| Decl::new(format!("vars.{n}"), t.clone())),
            );
        }
        // What a job reads of the jobs it needs, typed: `jobs.<need>.result`
        // and each of their outputs. celcheck rewrites `jobs["<need>"]` into
        // these names.
        if let Scope::Job(needs, _) = scope {
            for need in needs.iter() {
                decls.push(Decl::new(format!("jobs.{need}.result"), "string"));
                for (name, ty) in self.job_outputs.get(need).into_iter().flatten() {
                    decls.push(Decl::new(format!("jobs.{need}.outputs.{name}"), ty.clone()));
                }
            }
        }
        let keys = match scope {
            Scope::Job(_, keys) | Scope::Group(keys) => keys,
            Scope::RunsOn(keys) => Some(keys),
            Scope::Var => None,
        };
        if let Some(keys) = keys {
            decls.extend(
                keys.common()
                    .map(|k| Decl::new(format!("matrix.{k}"), "string")),
            );
        }

        let checked = match self.checker.check(&x.source, &decls) {
            Ok(c) => c,
            Err(e) => {
                self.diags
                    .add(site.pos, format!("{what}: internal error: {e}"));
                return None;
            }
        };
        if !checked.issues.is_empty() {
            let hint = if matches!(scope, Scope::RunsOn(_)) {
                " (runs-on is resolved when the pipeline compiles, so it can only read matrix.*)"
            } else {
                ""
            };
            for issue in &checked.issues {
                let pos = site
                    .start
                    .map(|b| yaml::position(self.src, b + issue.offset))
                    .unwrap_or(site.pos);
                self.diags.add(
                    pos,
                    format!("{what}: {} (in {:?}){hint}", issue.message, x.source),
                );
            }
            return None;
        }
        let ty = checked.result_type.unwrap_or_else(|| "dyn".into());
        match want {
            Want::Bool if ty != "bool" && ty != "dyn" => {
                self.diags.add(
                    site.pos,
                    format!("{what}: must be bool, but {:?} is {ty}", x.source),
                );
                return None;
            }
            Want::Text if !TEXT_TYPES.contains(&ty.as_str()) => {
                self.diags.add(
                    site.pos,
                    format!(
                        "{what}: ${{{{ {} }}}} is {ty}; only strings, numbers and booleans can be put into text",
                        x.source
                    ),
                );
                return None;
            }
            _ => {}
        }
        if checked.cost.max > COST_LIMIT {
            self.diags.add(
                site.pos,
                format!(
                    "{what}: {:?} may be too expensive to evaluate: estimated cost up to {}, limit {COST_LIMIT}",
                    x.source, checked.cost.max
                ),
            );
            return None;
        }
        x.result_type = ty.clone();
        Some(ty)
    }

    /// Reports `vars.<name>` for vars that don't exist and `jobs.<name>` for
    /// jobs that aren't needed, which cel-go would only report as an unknown
    /// map key at run time or an undeclared reference.
    fn check_references(&mut self, x: &ir::Expr, site: &Site, scope: Scope<'_>) -> bool {
        let Some(refs) = kiln_cel::references(&x.source) else {
            return true;
        };
        let what = &site.what;
        let mut ok = true;
        for p in &refs.patterns {
            let problem = match p {
                None => {
                    Some("changed() takes string literals, such as changed(\"proto/**\")".into())
                }
                // Changed files are paths inside the repository, so these
                // would never match and silently skip work. (`./src` is
                // fine: `.` segments are dropped.)
                Some(p)
                    if p.is_empty() || p.starts_with('/') || p.split('/').any(|s| s == "..") =>
                {
                    Some(format!(
                        "changed({p:?}): patterns are relative to the repository root, with no leading \"/\" and no \"..\""
                    ))
                }
                Some(p) => kiln_cel::paths::Pattern::new(p)
                    .err()
                    .map(|e| format!("changed({p:?}): {e}")),
            };
            if let Some(problem) = problem {
                self.diags.add(site.pos, format!("{what}: {problem}"));
                ok = false;
            }
        }
        if let Scope::RunsOn(_) = scope
            && let Some(name) = refs
                .vars
                .iter()
                .map(|v| format!("vars.{v}"))
                .chain(refs.jobs.iter().map(|j| format!("jobs.{j}")))
                .next()
        {
            self.diags.add(
                site.pos,
                format!("{what}: runs-on is resolved when the pipeline compiles, so it can only read matrix.*, not {name}"),
            );
            return false;
        }
        for k in &refs.matrix {
            let problem = match scope {
                Scope::Var => Some(format!(
                    "vars can't read matrix.{k}: vars are the same for every job"
                )),
                Scope::Job(_, None) | Scope::Group(None) => {
                    Some(format!("matrix.{k}: this job has no matrix"))
                }
                Scope::Job(_, Some(keys)) | Scope::RunsOn(keys) | Scope::Group(Some(keys)) => {
                    if !keys.all.contains(k) {
                        let hint = closest(k, &keys.all)
                            .map(|s| format!(" (did you mean \"matrix.{s}\"?)"))
                            .unwrap_or_default();
                        Some(format!("unknown matrix key \"matrix.{k}\"{hint}"))
                    } else {
                        keys.missing_from(k).map(|entry| {
                            format!(
                                "matrix.{k} is set by only some of the job's matrix entries (not entry {entry}); set it in every entry to read it"
                            )
                        })
                    }
                }
            };
            if let Some(problem) = problem {
                self.diags.add(site.pos, format!("{what}: {problem}"));
                ok = false;
            }
        }
        for v in &refs.vars {
            if !self.var_names.contains(v) {
                let hint = closest(v, &self.var_names)
                    .map(|s| format!(" (did you mean \"vars.{s}\"?)"))
                    .unwrap_or_default();
                self.diags
                    .add(site.pos, format!("{what}: unknown var \"vars.{v}\"{hint}"));
                ok = false;
            }
        }
        for j in &refs.jobs {
            match scope {
                Scope::Var => {
                    self.diags.add(
                        site.pos,
                        format!("{what}: vars can't read jobs.{j}: vars are evaluated before any job runs"),
                    );
                    ok = false;
                }
                Scope::Job(needs, _) if !needs.contains(j) => {
                    let msg = if self.job_names.contains(j) {
                        format!(
                            "{what}: jobs.{j} is only available to jobs that need {j:?}; add it to needs"
                        )
                    } else {
                        let hint = closest(j, &self.job_names)
                            .map(|s| format!(" (did you mean \"jobs.{s}\"?)"))
                            .unwrap_or_default();
                        format!("{what}: unknown job \"jobs.{j}\"{hint}")
                    };
                    self.diags.add(site.pos, msg);
                    ok = false;
                }
                Scope::Group(_) => {
                    self.diags.add(
                        site.pos,
                        format!("{what}: a concurrency group can't read jobs.{j}: it is chosen when the run is planned, before any job runs"),
                    );
                    ok = false;
                }
                Scope::Job(..) | Scope::RunsOn(_) => {}
            }
        }
        if let Scope::Job(needs, _) = scope {
            for (job, name) in &refs.outputs {
                if !needs.contains(job) {
                    continue; // reported above
                }
                let declared: Vec<&str> = self
                    .job_outputs
                    .get(job)
                    .into_iter()
                    .flatten()
                    .map(|(n, _)| n.as_str())
                    .collect();
                if declared.contains(&name.as_str()) {
                    continue;
                }
                let msg = if declared.is_empty() {
                    format!("{what}: jobs.{job}.outputs.{name}: job {job} declares no outputs")
                } else {
                    let hint = closest(name, &declared)
                        .map(|s| format!(" (did you mean \"jobs.{job}.outputs.{s}\"?)"))
                        .unwrap_or_default();
                    format!(
                        "{what}: job {job} has no output \"{name}\"{hint}; it has {}",
                        declared.join(", ")
                    )
                };
                self.diags.add(site.pos, msg);
                ok = false;
            }
        }
        ok
    }
}

/// The outputs a job's steps declare, read without reporting anything:
/// the ones with a valid name and type, for the jobs that need it. The
/// job's own compilation reports the rest.
fn declared_outputs(job: &Node) -> Vec<(String, String)> {
    fn field<'a>(m: &'a [(Node, Node)], key: &str) -> Option<&'a Node> {
        m.iter()
            .find(|(k, _)| matches!(&k.kind, Kind::Scalar(s) if s.value == key))
            .map(|(_, v)| v)
    }
    let Kind::Map(fields) = &job.kind else {
        return Vec::new();
    };
    let Some(Kind::Seq(steps)) = field(fields, "steps").map(|n| &n.kind) else {
        return Vec::new();
    };
    let mut out: Vec<(String, String)> = Vec::new();
    for step in steps {
        let Kind::Map(step) = &step.kind else {
            continue;
        };
        let Some(Kind::Map(decls)) = field(step, "outputs").map(|n| &n.kind) else {
            continue;
        };
        for (k, v) in decls {
            if let (Kind::Scalar(name), Kind::Scalar(ty)) = (&k.kind, &v.kind)
                && output_name_problem(&name.value).is_none()
                && let Some(ty) = output_type(&ty.value)
                && !out.iter().any(|(n, _)| *n == name.value)
            {
                out.push((name.value.clone(), ty.to_string()));
            }
        }
    }
    out
}

/// Why `name` can't name an output, if it can't.
fn output_name_problem(name: &str) -> Option<String> {
    if !is_ident(name) {
        return Some(format!(
            "{name:?} is not a valid output name (letters, digits and _, not starting with a digit)"
        ));
    }
    if CEL_RESERVED.contains(&name) {
        return Some(format!(
            "{name:?} is a reserved word in expressions; pick another name"
        ));
    }
    None
}

/// The output type `ty` names, spaces ignored: one of [`OUTPUT_TYPES`].
fn output_type(ty: &str) -> Option<&'static str> {
    let ty: String = ty.chars().filter(|c| !c.is_whitespace()).collect();
    OUTPUT_TYPES.iter().copied().find(|t| *t == ty)
}

/// A duration such as `1h30m` in milliseconds: numbers with units `d`,
/// `h`, `m` and `s`, each at most once, largest first. `None` if it isn't
/// one.
pub fn parse_duration(s: &str) -> Option<u64> {
    let units = [
        ('d', 86_400_000u64),
        ('h', 3_600_000),
        ('m', 60_000),
        ('s', 1000),
    ];
    let mut rest = s.trim();
    let mut next = 0;
    let mut total = 0u64;
    if rest.is_empty() {
        return None;
    }
    while !rest.is_empty() {
        let digits = rest
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(rest.len());
        if digits == 0 {
            return None;
        }
        let n: u64 = rest[..digits].parse().ok()?;
        let unit = rest[digits..].chars().next()?;
        let i = units[next..].iter().position(|(u, _)| *u == unit)? + next;
        total = total.checked_add(n.checked_mul(units[i].1)?)?;
        next = i + 1;
        rest = &rest[digits + 1..];
    }
    Some(total)
}

/// A matrix instance's name: `test (linux, 1.22)`.
fn instance_name(job: &str, values: &[(String, String)]) -> String {
    let values: Vec<&str> = values.iter().map(|(_, v)| v.as_str()).collect();
    format!("{job} ({})", values.join(", "))
}

fn instance_index(j: &ir::Job) -> u32 {
    j.matrix.as_option().map_or(0, |m| m.index)
}

fn null_at(pos: Pos) -> Node {
    Node {
        kind: Kind::Scalar(yaml::Scalar {
            value: String::new(),
            style: yaml_rust2::scanner::TScalarStyle::Plain,
            verbatim_at: None,
        }),
        pos,
    }
}

fn is_ident(s: &str) -> bool {
    let mut chars = s.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn is_job_name(s: &str) -> bool {
    let mut chars = s.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// Orders names so dependencies come first, ties broken by name. Returns a
/// cycle if there is one.
pub(crate) fn topo_sort(
    names: &[String],
    deps: &HashMap<String, Vec<String>>,
) -> Result<Vec<String>, Vec<String>> {
    #[derive(Clone, Copy, PartialEq)]
    enum State {
        Visiting,
        Done,
    }
    fn visit(
        n: &str,
        deps: &HashMap<String, Vec<String>>,
        state: &mut HashMap<String, State>,
        stack: &mut Vec<String>,
        order: &mut Vec<String>,
    ) -> Result<(), Vec<String>> {
        match state.get(n) {
            Some(State::Done) => return Ok(()),
            Some(State::Visiting) => {
                let i = stack
                    .iter()
                    .position(|s| s == n)
                    .expect("a node being visited is on the stack");
                return Err(stack[i..].to_vec());
            }
            None => {}
        }
        state.insert(n.to_string(), State::Visiting);
        stack.push(n.to_string());
        let mut ds = deps.get(n).cloned().unwrap_or_default();
        ds.sort();
        for d in &ds {
            visit(d, deps, state, stack, order)?;
        }
        stack.pop();
        state.insert(n.to_string(), State::Done);
        order.push(n.to_string());
        Ok(())
    }
    let mut sorted = names.to_vec();
    sorted.sort();
    let (mut state, mut stack, mut order) = (HashMap::new(), Vec::new(), Vec::new());
    for n in &sorted {
        visit(n, deps, &mut state, &mut stack, &mut order)?;
    }
    Ok(order)
}

/// The candidate within edit distance 2 of `s`, if any.
fn closest<S: AsRef<str>>(s: &str, candidates: &[S]) -> Option<String> {
    let s = s.to_lowercase();
    let mut sorted: Vec<&str> = candidates.iter().map(|c| c.as_ref()).collect();
    sorted.sort();
    let mut best: Option<(usize, &str)> = None;
    for c in sorted {
        let d = edit_distance(&s, c);
        if d < 3 && best.is_none_or(|(bd, _)| d < bd) {
            best = Some((d, c));
        }
    }
    best.map(|(_, c)| c.to_string())
}

/// Optimal string alignment distance: insertions, deletions, substitutions and
/// swaps of adjacent letters each cost 1, so "rnu" is closest to "run".
fn edit_distance(a: &str, b: &str) -> usize {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let mut d = vec![vec![0usize; b.len() + 1]; a.len() + 1];
    for (i, row) in d.iter_mut().enumerate() {
        row[0] = i;
    }
    for (j, cell) in d[0].iter_mut().enumerate() {
        *cell = j;
    }
    for i in 1..=a.len() {
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            d[i][j] = (d[i - 1][j] + 1)
                .min(d[i][j - 1] + 1)
                .min(d[i - 1][j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                d[i][j] = d[i][j].min(d[i - 2][j - 2] + 1);
            }
        }
    }
    d[a.len()][b.len()]
}

/// A service name: a DNS label, so it can be the service's hostname.
pub fn is_service_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 63
        && !name.starts_with('-')
        && !name.ends_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// The first line of `s`, shortened to `max` characters.
fn first_line(s: &str, max: usize) -> String {
    let s = s.trim();
    let mut line = match s.split_once('\n') {
        Some((first, _)) => format!("{first} …"),
        None => s.to_string(),
    };
    if line.chars().count() > max {
        line = line.chars().take(max).collect::<String>() + "…";
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edit_distance_counts_swaps_once() {
        assert_eq!(edit_distance("rnu", "run"), 1);
        assert_eq!(edit_distance("need", "needs"), 1);
        assert_eq!(closest("need", &["needs", "env"]), Some("needs".into()));
        assert_eq!(closest("xyz", &["needs"]), None);
    }

    #[test]
    fn first_line_shortens() {
        assert_eq!(first_line("  go test ./...\nmore", 60), "go test ./... …");
        assert_eq!(first_line("ééééé", 3), "ééé…");
    }

    #[test]
    fn topo_sort_orders_and_finds_cycles() {
        let names: Vec<String> = ["a", "b", "c"].map(String::from).to_vec();
        let deps = HashMap::from([("a".to_string(), vec!["c".to_string()])]);
        assert_eq!(topo_sort(&names, &deps).unwrap(), ["c", "a", "b"]);
        let deps = HashMap::from([
            ("a".to_string(), vec!["b".to_string()]),
            ("b".to_string(), vec!["a".to_string()]),
        ]);
        assert_eq!(topo_sort(&names, &deps).unwrap_err(), ["a", "b"]);
    }
}
