//! Expressions: parsing, `${{ }}` templates, type-checking, and what each
//! one may read.

use hod_cel::{COST_LIMIT, Decl};
use hod_proto::hod::v1 as ir;

use super::names::closest;
use super::{Compiler, Scope, Site, TEXT_TYPES, Want, loc};
use crate::yaml;
use crate::yaml::{Kind, Node};

impl Compiler<'_> {
    /// Reads an expression field (`if:`, a var) without checking it.
    pub(super) fn parse_expr(&mut self, n: &Node, what: String) -> Option<(ir::Expr, Site)> {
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
        let pos = start.map(|b| yaml::position(&self.src, b)).unwrap_or(n.pos);
        let x = ir::Expr {
            source: source.to_string(),
            location: loc(pos),
            ..Default::default()
        };
        Some((x, Site { what, pos, start }))
    }

    /// Reads and checks an expression field.
    pub(super) fn expr(
        &mut self,
        n: &Node,
        what: String,
        want: Want,
        scope: Scope<'_>,
    ) -> Option<ir::Expr> {
        let (mut x, site) = self.parse_expr(n, what)?;
        self.check(&mut x, &site, want, scope)?;
        Some(x)
    }

    /// Splits a string into literal parts and checked `${{ expr }}` parts.
    pub(super) fn template(
        &mut self,
        n: &Node,
        what: String,
        scope: Scope<'_>,
    ) -> Option<ir::Template> {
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
            let pos = start.map(|b| yaml::position(&self.src, b)).unwrap_or(n.pos);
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
    pub(super) fn check(
        &mut self,
        x: &mut ir::Expr,
        site: &Site,
        want: Want,
        scope: Scope<'_>,
    ) -> Option<String> {
        // Inside a group's or a template's file, `jobs.<short>` names a
        // sibling: store the full name, which is what runs see. Columns of
        // later errors would be off, so they point at the expression.
        let renamed_site;
        let mut site = site;
        let in_caller = self.tmpl.as_ref().is_some_and(|t| t.in_caller_steps.get());
        if let Some(siblings) = self.siblings.clone().filter(|_| !in_caller)
            && let Some(renamed) = hod_cel::rename_jobs(&x.source, &|n| siblings.get(n).cloned())
            && renamed != x.source
        {
            x.source = renamed;
            renamed_site = Site {
                what: site.what.clone(),
                pos: site.pos,
                start: None,
            };
            site = &renamed_site;
        }
        let what = &site.what;
        if !self.check_references(x, site, scope) {
            return None;
        }
        let mut decls = Vec::new();
        if !matches!(scope, Scope::RunsOn(_)) {
            decls.push(Decl::new("event", "hod.v1.Event"));
            decls.extend(
                self.var_types
                    .iter()
                    .map(|(n, t)| Decl::new(format!("vars.{n}"), t.clone())),
            );
        }
        // What a job reads of the jobs it needs, typed: `jobs.<need>.result`
        // and each of their outputs. celcheck rewrites `jobs["<need>"]` into
        // these names.
        if let Scope::Job(needs, _, prior) = scope {
            for need in needs.iter() {
                decls.push(Decl::new(format!("jobs.{need}.result"), "string"));
                for (name, ty) in self.job_outputs.get(need).into_iter().flatten() {
                    decls.push(Decl::new(format!("jobs.{need}.outputs.{name}"), ty.clone()));
                }
            }
            // A step reads the steps before it: `steps.<id>.result` and
            // their outputs. Those of a step whose component couldn't be
            // read are whatever this expression reads.
            let reads = prior
                .is_some_and(|p| p.iter().any(|s| s.unknown))
                .then(|| hod_cel::references(&x.source))
                .flatten()
                .map(|r| r.step_outputs)
                .unwrap_or_default();
            for step in prior.into_iter().flatten() {
                if step.unknown {
                    for (id, name) in reads.iter().filter(|(id, _)| id == &step.id) {
                        decls.push(Decl::new(format!("steps.{id}.outputs.{name}"), "dyn"));
                    }
                }
                decls.push(Decl::new(format!("steps.{}.result", step.id), "string"));
                for (name, ty) in &step.outputs {
                    decls.push(Decl::new(
                        format!("steps.{}.outputs.{name}", step.id),
                        ty.clone(),
                    ));
                }
            }
        }
        // A template's inputs, in its own file: all of them in a job, those
        // that don't read jobs.* in a concurrency group (chosen when the run
        // is planned). Never in runs-on, resolved when the pipeline compiles.
        if let Some(t) = self.tmpl.as_ref().filter(|t| !t.in_caller_steps.get()) {
            for i in &t.inputs {
                let ok = match scope {
                    Scope::Job(..) => true,
                    Scope::Group(_) => !i.reads_jobs,
                    Scope::RunsOn(_) | Scope::Var => false,
                };
                if ok {
                    decls.push(Decl::new(format!("inputs.{}", i.name), i.ty.clone()));
                }
            }
        }
        let keys = match scope {
            Scope::Job(_, keys, _) | Scope::Group(keys) => keys,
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
                    .map(|b| yaml::position(&self.src, b + issue.offset))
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

    /// Reports `steps.<id>` outside a step, for an id no earlier step has,
    /// and for an output that step doesn't declare.
    fn check_step_references(
        &mut self,
        refs: &hod_cel::References,
        site: &Site,
        scope: Scope<'_>,
    ) -> bool {
        let what = &site.what;
        let Some(first) = refs.steps.first() else {
            return true;
        };
        let Scope::Job(_, _, Some(prior)) = scope else {
            self.diags.add(
                site.pos,
                format!("{what}: steps.{first}: only a step's if:, env and with can read the steps before it"),
            );
            return false;
        };
        let ids: Vec<&str> = prior.iter().map(|p| p.id.as_str()).collect();
        let mut ok = true;
        for id in &refs.steps {
            if !ids.contains(&id.as_str()) {
                let hint = closest(id, &ids)
                    .map(|s| format!(" (did you mean \"steps.{s}\"?)"))
                    .unwrap_or_default();
                self.diags.add(
                    site.pos,
                    format!("{what}: steps.{id}: no step before this one has id {id:?}{hint}"),
                );
                ok = false;
            }
        }
        for (id, name) in &refs.step_outputs {
            let Some(step) = prior.iter().find(|p| &p.id == id) else {
                continue; // reported above
            };
            if step.unknown {
                continue; // its component's problem is reported
            }
            let declared: Vec<&str> = step.outputs.iter().map(|(n, _)| n.as_str()).collect();
            if declared.contains(&name.as_str()) {
                continue;
            }
            let msg = if declared.is_empty() {
                format!("{what}: steps.{id}.outputs.{name}: step {id} declares no outputs")
            } else {
                let hint = closest(name, &declared)
                    .map(|s| format!(" (did you mean \"steps.{id}.outputs.{s}\"?)"))
                    .unwrap_or_default();
                format!(
                    "{what}: step {id} has no output \"{name}\"{hint}; it has {}",
                    declared.join(", ")
                )
            };
            self.diags.add(site.pos, msg);
            ok = false;
        }
        ok
    }

    /// Reports `vars.<name>` for vars that don't exist and `jobs.<name>` for
    /// jobs that aren't needed, which cel-go would only report as an unknown
    /// map key at run time or an undeclared reference.
    pub(super) fn check_references(&mut self, x: &ir::Expr, site: &Site, scope: Scope<'_>) -> bool {
        let Some(refs) = hod_cel::references(&x.source) else {
            return true;
        };
        let what = &site.what;
        let mut ok = true;
        if let Some(first) = refs.inputs.first() {
            let problem = match self.tmpl.as_ref() {
                None => Some(format!("inputs.{first}: inputs.* exist only in a template's component.yaml")),
                Some(t) if t.in_caller_steps.get() => Some(format!(
                    "inputs.{first}: the steps you give a template can't read its inputs; they're the template's"
                )),
                Some(t) => refs.inputs.iter().find_map(|name| {
                    let Some(i) = t.inputs.iter().find(|i| &i.name == name) else {
                        let names: Vec<&str> = t.inputs.iter().map(|i| i.name.as_str()).collect();
                        let hint = closest(name, &names)
                            .map(|s| format!(" (did you mean \"inputs.{s}\"?)"))
                            .unwrap_or_default();
                        return Some(format!("inputs.{name}: the template has no input {name:?}{hint}"));
                    };
                    match scope {
                        Scope::RunsOn(_) => Some(format!(
                            "inputs.{name}: runs-on is resolved when the pipeline compiles, so it can only read matrix.*"
                        )),
                        Scope::Group(_) if i.reads_jobs => Some(format!(
                            "inputs.{name}: its value reads jobs.*, which a concurrency group can't: the group is chosen when the run is planned"
                        )),
                        _ => None,
                    }
                }),
            };
            if let Some(problem) = problem {
                self.diags.add(site.pos, format!("{what}: {problem}"));
                return false;
            }
        }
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
                Some(p) => hod_cel::paths::Pattern::new(p)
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
                Scope::Job(_, None, _) | Scope::Group(None) => {
                    Some(format!("matrix.{k}: this job has no matrix"))
                }
                Scope::Job(_, Some(keys), _) | Scope::RunsOn(keys) | Scope::Group(Some(keys)) => {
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
                Scope::Job(needs, _, _) if !needs.contains(j) => {
                    let msg = if self.job_names.contains(j) {
                        format!(
                            "{what}: {} is only available to jobs that need {j:?}; add it to needs",
                            job_ref(j)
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
        ok &= self.check_step_references(&refs, site, scope);
        if let Scope::Job(needs, _, _) = scope {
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
                    format!(
                        "{what}: {}.outputs.{name}: job {job} declares no outputs",
                        job_ref(job)
                    )
                } else {
                    let hint = closest(name, &declared)
                        .map(|s| format!(" (did you mean \"{}.outputs.{s}\"?)", job_ref(job)))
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

/// How an expression names job `name`: `jobs.<name>`, or `jobs["<name>"]`
/// for a name CEL can't select, such as a group's `test/unit`.
fn job_ref(name: &str) -> String {
    if super::names::is_ident(name) {
        format!("jobs.{name}")
    } else {
        format!("jobs[{name:?}]")
    }
}
