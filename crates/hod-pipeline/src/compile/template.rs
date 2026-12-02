//! Template components (design/components.md, section 9): a job-level
//! `uses:` that names a `component.yaml` with `jobs:`. The template's jobs
//! are compiled once per pipeline job that uses it, in the template's file,
//! with the caller's `needs`, `if`, `matrix`, inputs and secrets.

use std::collections::HashMap;
use std::rc::Rc;

use hod_proto::hod::v1 as ir;

use super::component::Manifest;
use super::names::{closest, is_ident};
use super::{CALLER_KEYS, Compiler, Entry, JOB_FUTURE, JOB_KEYS, Matrix, Want};
use crate::diag::Pos;
use crate::yaml::{Kind, Node};

/// A template, as its `component.yaml` declares it.
pub(super) struct Def {
    /// Its jobs, as written in its file.
    pub jobs: Vec<Entry>,
    /// The secret names its grants use, which a caller maps to its own.
    pub secrets: Vec<String>,
    /// Its `component.yaml`, and the path messages name it by.
    pub src: String,
    pub path: String,
}

/// A pipeline job that uses a template, read before any job compiles.
#[derive(Clone)]
pub(super) struct Call {
    /// The template; `None` if it can't be used (reported).
    pub manifest: Option<Rc<Manifest>>,
    /// Each of its jobs, as (the template's name, the pipeline's name).
    pub names: Vec<(String, String)>,
}

/// What a template's expressions may read of its inputs, while its jobs
/// compile.
pub(super) struct Scope {
    pub inputs: Vec<InputInfo>,
    /// The steps for each `steps` input: the caller's, in the pipeline's
    /// file (true), or the input's default, in the template's (false).
    pub steps: HashMap<String, (Vec<Node>, bool)>,
    /// The pipeline file, for the caller's steps.
    pub caller_src: String,
    pub caller_path: Option<String>,
    /// True while the caller's steps compile: they can't read `inputs.*`.
    pub in_caller_steps: std::cell::Cell<bool>,
    /// The template is published, so its own steps can't use `./`
    /// components: those are paths in the caller's repository.
    pub published: bool,
}

/// One input, as the template's expressions see it.
pub(super) struct InputInfo {
    pub name: String,
    pub ty: String,
    /// Its value reads `jobs.*`, so a concurrency group can't read it.
    pub reads_jobs: bool,
}

/// One of a template's or a group's jobs, as the pipeline job that makes
/// it (its caller) sets it up.
pub(super) struct Caller<'a> {
    /// Its name in the pipeline: `<key>/<job>`, or for a one-job template
    /// the caller's key.
    pub name: String,
    /// Where it comes from, for `hod plan`.
    pub origin: ir::JobTemplate,
    /// Its siblings' short names, to the pipeline's.
    pub siblings: &'a HashMap<String, String>,
    pub caller_needs: &'a [String],
    pub caller_matrix: Option<&'a Matrix>,
    pub caller_if: Option<&'a ir::Expr>,
    /// The file it's written in, for locations.
    pub file: &'a str,
    pub via: Via<'a>,
}

/// What kind of caller made a job, with what only a template has.
pub(super) enum Via<'a> {
    Template {
        inputs: &'a [ir::JobInput],
        /// The template's secret names, to the caller's.
        secrets: &'a HashMap<String, String>,
        declared_secrets: &'a [String],
    },
    /// A job group (`from:`): the pipeline's own jobs, so no inputs, and
    /// secrets granted as in the pipeline file.
    Group,
}

impl Caller<'_> {
    pub fn is_template(&self) -> bool {
        matches!(self.via, Via::Template { .. })
    }

    /// What its kind of job is called in messages.
    pub fn kind(&self) -> &'static str {
        if self.is_template() {
            "template"
        } else {
            "group"
        }
    }
}

/// The node of a job's `uses:`, if it has one.
fn uses_node(job: &Node) -> Option<&Node> {
    let Kind::Map(pairs) = &job.kind else {
        return None;
    };
    pairs.iter().find_map(|(k, v)| match &k.kind {
        Kind::Scalar(s) if s.value == "uses" => Some(v),
        _ => None,
    })
}

/// The steps input a template's step places (`- steps: ${{ inputs.x }}`):
/// `Some(Ok(name))`, `Some(Err(()))` if written wrong, `None` if the step
/// isn't a placeholder.
pub(super) fn placeholder(step: &Node) -> Option<Result<(String, Pos), Pos>> {
    let Kind::Map(pairs) = &step.kind else {
        return None;
    };
    let [(k, v)] = pairs.as_slice() else {
        return None;
    };
    if !matches!(&k.kind, Kind::Scalar(s) if s.value == "steps") {
        return None;
    }
    let Kind::Scalar(s) = &v.kind else {
        return Some(Err(v.pos));
    };
    let inner = s.value.trim();
    let name = inner
        .strip_prefix("${{")
        .and_then(|r| r.strip_suffix("}}"))
        .map(str::trim)
        .and_then(|r| r.strip_prefix("inputs."))
        .filter(|n| is_ident(n));
    Some(name.map(|n| (n.to_string(), v.pos)).ok_or(v.pos))
}

impl Compiler<'_> {
    /// For a pipeline job that uses a template: reads the template, and
    /// records the jobs it makes and their outputs, for the jobs that need
    /// them. False if the job doesn't use one.
    pub(super) fn template_names(&mut self, e: &Entry) -> bool {
        let Some(uses) = uses_node(&e.value) else {
            return false;
        };
        let what = format!("job {}", e.key);
        let manifest = self.component(uses, &what);
        let mut names = Vec::new();
        if let Some(t) = manifest.as_ref().and_then(|m| m.template.as_ref()) {
            for j in &t.jobs {
                let name = if t.jobs.len() == 1 {
                    e.key.clone()
                } else {
                    format!("{}/{}", e.key, j.key)
                };
                self.job_outputs
                    .insert(name.clone(), super::declared_outputs(&j.value));
                self.job_names.push(name.clone());
                names.push((j.key.clone(), name));
            }
        }
        if names.is_empty() {
            self.job_names.push(e.key.clone());
        }
        self.templates
            .insert(e.key.clone(), Call { manifest, names });
        true
    }

    /// `needs:` with each job that uses a template, and each group, replaced
    /// by the jobs it makes. A group that makes none (reported) is dropped.
    pub(super) fn expand_needs(&self, needs: Vec<String>) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for n in needs {
            let names: Vec<&String> = match (self.templates.get(&n), self.groups.get(&n)) {
                (Some(call), _) if !call.names.is_empty() => {
                    call.names.iter().map(|(_, name)| name).collect()
                }
                (_, Some(g)) => g.jobs.iter().map(|(_, _, name)| name).collect(),
                _ => vec![&n],
            };
            for name in names {
                if !out.contains(name) {
                    out.push(name.clone());
                }
            }
        }
        out
    }

    /// The jobs a pipeline job that uses a template makes.
    pub(super) fn template_call(&mut self, e: &Entry) -> Vec<ir::Job> {
        let what = format!("job {}", e.key);
        let entries = self.mapping(&e.value, &what);
        for f in &entries {
            if CALLER_KEYS.contains(&f.key.as_str()) {
                continue;
            }
            if JOB_KEYS.contains(&f.key.as_str()) || JOB_FUTURE.contains(&f.key.as_str()) {
                self.diags.add(
                    f.key_pos,
                    format!(
                        "{what}: {} can't be set on a job that uses a template: the template's jobs set it, or the template takes an input for it; next to uses: a job sets only {}",
                        f.key,
                        CALLER_KEYS[1..].join(", ")
                    ),
                );
            } else {
                let hint = closest(&f.key, CALLER_KEYS)
                    .map(|s| format!(" (did you mean {s:?}?)"))
                    .unwrap_or_default();
                self.diags
                    .add(f.key_pos, format!("{what}: unknown key {:?}{hint}", f.key));
            }
        }
        let Some(call) = self.templates.get(&e.key).cloned() else {
            return Vec::new();
        };
        let Some(m) = call.manifest else {
            return Vec::new();
        };
        let Some(t) = m.template.as_ref() else {
            let at = entries
                .iter()
                .find(|f| f.key == "uses")
                .map_or(e.key_pos, |f| f.value.pos);
            self.diags.add(
                at,
                format!(
                    "{what}: uses: {} is a step component: use it in a step's uses:, or give its component.yaml jobs: to make it a template",
                    m.ir.origin
                ),
            );
            return Vec::new();
        };
        let get = |k: &str| entries.iter().find(|f| f.key == k);
        let siblings: HashMap<String, String> = call.names.iter().cloned().collect();
        let needs = match get("needs") {
            Some(f) => {
                let list = self.string_list(&f.value, &format!("{what}: needs"));
                self.check_caller_needs(&list, &siblings, &e.key, &what, f.value.pos);
                self.expand_needs(list)
            }
            None => Vec::new(),
        };
        let matrix = get("matrix").map(|f| self.matrix(&f.value, &e.key));
        let keys = matrix.as_ref().map(|m| &m.keys);
        let scope = super::Scope::Job(&needs, keys, None);
        let caller_if =
            get("if").and_then(|f| self.expr(&f.value, format!("{what}: if"), Want::Bool, scope));
        let (inputs, steps, info) =
            self.template_inputs(get("with").map(|f| &f.value), &m, &what, e.key_pos, scope);
        let secrets = self.secret_map(get("secrets"), t, &m.ir.origin, &what, e.key_pos);

        let published = m.ir.published.clone();
        self.tmpl = Some(Rc::new(Scope {
            inputs: info,
            steps,
            caller_src: self.src.to_string(),
            caller_path: self.diags.current.clone(),
            in_caller_steps: std::cell::Cell::new(false),
            published: published.is_set(),
        }));
        let old = self.siblings.replace(Rc::new(siblings.clone()));
        let mut out = Vec::new();
        for (j, (tname, name)) in t.jobs.iter().zip(&call.names) {
            let tj = Caller {
                name: name.clone(),
                origin: ir::JobTemplate {
                    key: e.key.clone(),
                    job: tname.clone(),
                    origin: m.ir.origin.clone(),
                    published: published.clone(),
                    ..Default::default()
                },
                siblings: &siblings,
                caller_needs: &needs,
                caller_matrix: matrix.as_ref(),
                caller_if: caller_if.as_ref(),
                file: &t.path,
                via: Via::Template {
                    inputs: &inputs,
                    secrets: &secrets,
                    declared_secrets: &t.secrets,
                },
            };
            let jobs = self.in_file(&t.path, t.src.clone(), |c| c.job_with(j, Some(&tj)));
            out.extend(jobs);
        }
        self.siblings = old;
        self.tmpl = None;
        out
    }

    /// The caller's `with:` for a template: each input typed in the
    /// caller's scope, defaults filled in, with the steps of `steps` inputs
    /// apart.
    #[allow(clippy::type_complexity)]
    fn template_inputs(
        &mut self,
        n: Option<&Node>,
        m: &Manifest,
        what: &str,
        at: Pos,
        scope: super::Scope<'_>,
    ) -> (
        Vec<ir::JobInput>,
        HashMap<String, (Vec<Node>, bool)>,
        Vec<InputInfo>,
    ) {
        let what = format!("{what}: with");
        let entries = n.map(|n| self.mapping(n, &what)).unwrap_or_default();
        self.unknown_inputs(&entries, m, &what);
        let (mut inputs, mut steps, mut info) = (Vec::new(), HashMap::new(), Vec::new());
        for input in &m.inputs {
            let given = entries.iter().find(|e| e.key == input.name);
            if input.ty == "steps" {
                let nodes = match (given, &input.steps_default) {
                    (Some(e), _) => match &e.value.kind {
                        Kind::Seq(items) => Some((items.clone(), true)),
                        _ if e.value.is_null() => Some((Vec::new(), true)),
                        _ => {
                            self.diags.add(
                                e.value.pos,
                                format!(
                                    "{what}: {}: a steps input takes a list of steps",
                                    input.name
                                ),
                            );
                            None
                        }
                    },
                    // The template's own steps, in its file.
                    (None, Some(d)) => Some((d.clone(), false)),
                    (None, None) => {
                        self.missing_input(n, at, &what, &input.name, &input.ty, &m.ir.origin);
                        None
                    }
                };
                if let Some(nodes) = nodes {
                    steps.insert(input.name.clone(), nodes);
                }
                continue;
            }
            let value = match (given, &input.default) {
                (Some(e), _) => self.input_value(&e.value, input, &what, scope),
                (None, Some(d)) => Some(super::component::literal_template(d)),
                (None, None) => {
                    self.missing_input(n, at, &what, &input.name, &input.ty, &m.ir.origin);
                    None
                }
            };
            let Some(value) = value else { continue };
            let reads_jobs = value.parts.iter().any(|p| match &p.part {
                Some(ir::__buffa::oneof::template_part::Part::Expr(x)) => {
                    hod_cel::references(&x.source).is_some_and(|r| !r.jobs.is_empty())
                }
                _ => false,
            });
            info.push(InputInfo {
                name: input.name.clone(),
                ty: input.ty.clone(),
                reads_jobs,
            });
            inputs.push(ir::JobInput {
                name: input.name.clone(),
                r#type: input.ty.clone(),
                value: buffa::MessageField::some(value),
                ..Default::default()
            });
        }
        (inputs, steps, info)
    }

    fn missing_input(
        &mut self,
        n: Option<&Node>,
        at: Pos,
        what: &str,
        name: &str,
        ty: &str,
        origin: &str,
    ) {
        self.diags.add(
            n.map_or(at, |n| n.pos),
            format!("{what}: missing input {name:?} ({ty}), which {origin} requires"),
        );
    }

    /// The caller's `secrets:` for a template: each of the template's names
    /// mapped to one of the caller's secrets.
    fn secret_map(
        &mut self,
        f: Option<&Entry>,
        t: &Def,
        origin: &str,
        what: &str,
        at: Pos,
    ) -> HashMap<String, String> {
        let what = format!("{what}: secrets");
        let mut out = HashMap::new();
        if let Some(f) = f {
            if matches!(f.value.kind, Kind::Seq(_)) {
                self.diags.add(
                    f.value.pos,
                    format!(
                        "{what}: on a job that uses a template, secrets: maps the template's names to yours, such as {{{}: MY_SECRET}}",
                        t.secrets.first().map_or("token", String::as_str)
                    ),
                );
                return out;
            }
            for e in self.mapping(&f.value, &what) {
                if !t.secrets.contains(&e.key) {
                    let hint = closest(&e.key, &t.secrets)
                        .map(|s| format!(" (did you mean {s:?}?)"))
                        .unwrap_or_default();
                    let has = if t.secrets.is_empty() {
                        "it takes none".to_string()
                    } else {
                        format!("it takes {}", t.secrets.join(", "))
                    };
                    self.diags.add(
                        e.key_pos,
                        format!("{what}: {origin} has no secret {:?}{hint}; {has}", e.key),
                    );
                    continue;
                }
                let Some(name) = self.scalar(&e.value, &format!("{what}: {}", e.key)) else {
                    continue;
                };
                if !is_ident(&name) {
                    self.diags.add(
                        e.value.pos,
                        format!("{what}: {name:?} is not a valid secret name (letters, digits, _)"),
                    );
                    continue;
                }
                out.insert(e.key, name);
            }
        }
        for name in &t.secrets {
            if !out.contains_key(name) && f.is_none_or(|f| !self.mapping_has(&f.value, name)) {
                self.diags.add(
                    f.map_or(at, |f| f.key_pos),
                    format!(
                        "{what}: {origin} needs its secret {name:?} mapped to one of yours: secrets: {{{name}: MY_SECRET}}"
                    ),
                );
            }
        }
        out
    }

    /// Whether mapping `n` has `key`, without reporting anything.
    fn mapping_has(&self, n: &Node, key: &str) -> bool {
        matches!(&n.kind, Kind::Map(pairs) if pairs.iter().any(|(k, _)| matches!(&k.kind, Kind::Scalar(s) if s.value == key)))
    }

    /// A template's own grants, renamed to the caller's secrets. The file
    /// in `$HOD_SECRETS` keeps the template's name, and so does the env
    /// var, so the template's scripts don't change with the caller.
    pub(super) fn rename_grants(
        &mut self,
        grants: &mut [ir::StepSecret],
        t: &Caller<'_>,
        what: &str,
        at: Pos,
    ) {
        let Via::Template {
            secrets,
            declared_secrets,
            ..
        } = &t.via
        else {
            return;
        };
        for g in grants {
            if !declared_secrets.contains(&g.name) {
                self.diags.add(
                    at,
                    format!(
                        "{what}: secrets: {} isn't in the template's secrets:, so a caller can't map it to one of theirs",
                        g.name
                    ),
                );
                continue;
            }
            if let Some(name) = secrets.get(&g.name) {
                g.file = std::mem::replace(&mut g.name, name.clone());
            }
        }
    }
}
