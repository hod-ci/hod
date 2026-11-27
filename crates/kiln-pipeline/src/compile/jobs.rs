//! `vars:` and `jobs:`: each job's keys, its needs and its env.

use std::collections::{BTreeMap, HashMap, HashSet};

use buffa::MessageField;
use kiln_proto::kiln::v1 as ir;

use super::matrix::{instance_index, instance_name};
use super::names::{closest, is_ident, is_job_name};
use super::{Compiler, Entry, JOB_FUTURE, JOB_KEYS, MAX_JOBS, Scope, Site, StepDecl, Want, loc};
use crate::diag::Pos;
use crate::yaml::{Kind, Node};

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

impl Compiler<'_> {
    /// The vars in dependency order. A var may read others as `vars.<name>`;
    /// cycles are errors.
    pub(super) fn vars(&mut self, n: &Node) -> Vec<ir::Var> {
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

    pub(super) fn jobs(&mut self, e: &Entry) -> Vec<ir::Job> {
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
    pub(super) fn job(&mut self, e: &Entry) -> Vec<ir::Job> {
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
        let scope = Scope::Job(&needs, keys, None);
        let mut have_steps = false;
        let mut runs_on = Vec::new();
        let (mut fail_fast, mut max_parallel) = (false, 0);
        let mut job_secrets = Vec::new();
        let mut job_identities = Vec::new();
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
                "secrets" => job_secrets = self.secrets(&f.value, &format!("{what}: secrets")),
                "identity" => {
                    job_identities = self.identities(&f.value, &format!("{what}: identity"))
                }
                "steps" => {
                    have_steps = true;
                    match &f.value.kind {
                        Kind::Seq(items) if !items.is_empty() => {
                            // Each step reads the steps before it that have an id.
                            let mut prior: Vec<StepDecl> = Vec::new();
                            for (i, s) in items.iter().enumerate() {
                                let scope = Scope::Job(&needs, keys, Some(&prior));
                                let step = self.step(s, &what, i + 1, scope);
                                if !step.id.is_empty() && !prior.iter().any(|p| p.id == step.id) {
                                    // A component step's outputs are its component's.
                                    let outputs = match step.component.as_option() {
                                        Some(c) => &c.outputs,
                                        None => &step.outputs,
                                    };
                                    prior.push(StepDecl {
                                        id: step.id.clone(),
                                        outputs: outputs
                                            .iter()
                                            .map(|o| (o.name.clone(), o.r#type.clone()))
                                            .collect(),
                                    });
                                }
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
        self.grant_secrets(&mut j, &job_secrets, &job_identities, &what, e.key_pos);
        self.check_exports(&j, &what, e.key_pos);
        // Later steps read steps by id, so an id names one step.
        let mut ids: HashMap<&str, usize> = HashMap::new();
        for (i, step) in j.steps.iter().enumerate() {
            if step.id.is_empty() {
                continue;
            }
            if let Some(first) = ids.insert(&step.id, i + 1) {
                let pos = step.location.as_option().map_or(e.key_pos, |l| Pos {
                    line: l.line,
                    column: l.column,
                });
                self.diags.add(
                    pos,
                    format!(
                        "{what}: step {}: id {:?} is already step {first}'s; ids are unique in a job",
                        i + 1,
                        step.id
                    ),
                );
            }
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

    pub(super) fn env(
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
    pub(super) fn check_needs(&mut self, jobs: &[ir::Job]) {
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
}
