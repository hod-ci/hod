//! YAML → `kiln.v1.Pipeline`, with every CEL expression type-checked.

use std::collections::{BTreeMap, HashMap};

use buffa::MessageField;
use kiln_cel::{COST_LIMIT, Checker, Decl};
use kiln_proto::kiln::v1 as ir;

use crate::diag::{Diagnostics, Pos};
use crate::presets;
use crate::yaml::{self, Kind, Node};
use yaml_rust2::scanner::TScalarStyle;

// Keys accepted in v0, and keys from the design (docs/design/) that v0 rejects
// with "not supported in v0 yet" instead of "unknown key".
const TOP_KEYS: &[&str] = &["version", "on", "vars", "jobs"];
const TOP_FUTURE: &[&str] = &["inputs", "registries"];
const TRIGGER_KEYS: &[&str] = &["push", "pull_request"];
const TRIGGER_FUTURE: &[&str] = &["schedule", "manual", "api"];
const JOB_KEYS: &[&str] = &[
    "needs", "runs-on", "image", "if", "env", "docker", "cache", "steps",
];
const JOB_FUTURE: &[&str] = &[
    "matrix",
    "services",
    "environment",
    "secrets",
    "identity",
    "concurrency",
    "resources",
    "checkout",
    "timeout",
    "uses",
    "with",
    "post",
];
const STEP_KEYS: &[&str] = &[
    "name", "run", "dir", "env", "if", "cache", "outputs", "push",
];
const STEP_FUTURE: &[&str] = &[
    "uses", "with", "id", "secrets", "identity", "reports", "annotate", "timeout", "image",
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
    /// A var: no `jobs`, since vars are evaluated before any job runs.
    Var,
    /// Inside a job: `jobs.<name>` for the jobs it needs.
    Job(&'a [String]),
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
        // Job names first, for suggestions in expressions that name jobs.
        if let Some(e) = get("jobs") {
            self.job_names = self
                .mapping(&e.value, "jobs")
                .into_iter()
                .map(|e| e.key)
                .collect();
        }
        if let Some(e) = get("vars") {
            p.vars = self.vars(&e.value);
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
            let (mut x, site) = defs.remove(&name).unwrap();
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
            jobs.push(self.job(je));
        }
        jobs.sort_by(|a, b| a.name.cmp(&b.name));
        self.check_needs(&jobs);
        jobs
    }

    fn job(&mut self, e: &Entry) -> ir::Job {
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
        let scope = Scope::Job(&needs);
        let mut have_steps = false;
        for f in &entries {
            match f.key.as_str() {
                "runs-on" => j.runs_on = self.string_list(&f.value, &format!("{what}: runs-on")),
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
        j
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
                "outputs" => s.outputs = self.string_list(&f.value, &format!("{what}: outputs")),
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
        let names: Vec<String> = jobs.iter().map(|j| j.name.clone()).collect();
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
        for j in jobs {
            for n in &j.needs {
                if *n == j.name {
                    self.diags
                        .add(pos(j), format!("job {}: needs itself", j.name));
                } else if !names.contains(n) {
                    let hint = closest(n, &names)
                        .map(|s| format!(" (did you mean {s:?}?)"))
                        .unwrap_or_default();
                    self.diags.add(
                        pos(j),
                        format!("job {}: needs unknown job {n:?}{hint}", j.name),
                    );
                } else {
                    deps.entry(j.name.clone()).or_default().push(n.clone());
                }
            }
        }
        if let Err(cycle) = topo_sort(&names, &deps) {
            let first = jobs.iter().find(|j| j.name == cycle[0]).unwrap();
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
        let mut decls = vec![Decl::new("event", "kiln.v1.Event")];
        if let Scope::Job(_) = scope {
            decls.push(Decl::new("jobs", "map(string, kiln.v1.JobResult)"));
        }
        decls.extend(
            self.var_types
                .iter()
                .map(|(n, t)| Decl::new(format!("vars.{n}"), t.clone())),
        );

        let checked = match self.checker.check(&x.source, &decls) {
            Ok(c) => c,
            Err(e) => {
                self.diags
                    .add(site.pos, format!("{what}: internal error: {e}"));
                return None;
            }
        };
        if !checked.issues.is_empty() {
            for issue in &checked.issues {
                let pos = site
                    .start
                    .map(|b| yaml::position(self.src, b + issue.offset))
                    .unwrap_or(site.pos);
                self.diags.add(
                    pos,
                    format!("{what}: {} (in {:?})", issue.message, x.source),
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
                Scope::Job(needs) if !needs.contains(j) => {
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
                Scope::Job(_) => {}
            }
        }
        ok
    }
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
                let i = stack.iter().position(|s| s == n).unwrap();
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
