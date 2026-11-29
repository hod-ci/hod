//! Evaluating a compiled pipeline's expressions against an event.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use buffa::Message;
use kiln_cel::objects_compat::{Key, Map};
use kiln_cel::{Activation, Evaluator, Outcome, Reflector, Value};
use kiln_proto::kiln::v1 as ir;

/// A compiled, type-checked pipeline that can evaluate its expressions.
pub struct Pipeline {
    /// The pipeline IR.
    pub ir: ir::Pipeline,
    evaluator: Arc<Evaluator>,
    reflector: Reflector,
    /// Each job key's jobs (indexes into `ir.jobs`): one, or a matrix's
    /// instances in order.
    instances: HashMap<String, Vec<usize>>,
    /// The job key of each job name.
    keys: HashMap<String, String>,
}

/// The result of a condition that may depend on values not known yet, such
/// as the results of other jobs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tri {
    /// The condition is false.
    False,
    /// The condition is true.
    True,
    /// The result depends on job results that aren't known yet.
    Unknown,
}

/// An error evaluating an expression, with its source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvalError {
    /// The expression's source text.
    pub source: String,
    /// What went wrong.
    pub message: String,
}

impl std::fmt::Display for EvalError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}: {}", self.source, self.message)
    }
}

impl std::error::Error for EvalError {}

/// The evaluated vars of a pipeline, in dependency order.
#[derive(Debug, Clone, Default)]
pub struct VarValues(Vec<(String, Value)>);

impl VarValues {
    /// The value of `vars.<name>`.
    pub fn get(&self, name: &str) -> Option<&Value> {
        self.0.iter().find(|(n, _)| n == name).map(|(_, v)| v)
    }

    /// Every var and its value, in dependency order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &Value)> {
        self.0.iter().map(|(n, v)| (n.as_str(), v))
    }

    fn as_value(&self) -> Value {
        let map = self
            .0
            .iter()
            .map(|(n, v)| (Key::from(n.clone()), v.clone()))
            .collect();
        Value::Map(Map { map: Arc::new(map) })
    }
}

/// The values expressions are evaluated against.
#[derive(Clone)]
pub struct Context {
    activation: Activation,
    /// The needed jobs' results and output names by job key, to explain a
    /// missing output.
    results: HashMap<String, (String, Vec<String>)>,
    /// A template job's inputs that depend on values not known yet: an
    /// expression that reads one is unknown.
    unknown_inputs: Vec<String>,
    /// A template job's inputs that failed to evaluate: an expression that
    /// reads one fails with the input's error.
    failed_inputs: Vec<(String, EvalError)>,
}

/// What a step that has an `id` left for the steps after it:
/// `steps.<id>.result` and `steps.<id>.outputs`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct StepState {
    /// `success`, `failure`, `skipped` or `cancelled`, before
    /// `allow_failure:` applies.
    pub result: String,
    /// Its outputs: none unless it succeeded.
    pub outputs: BTreeMap<String, ir::OutputValue>,
}

/// Evaluates a job's step expressions while it runs, once the steps before
/// them have ended ([`Pipeline::step_eval`]). Owned, so the job's thread can
/// hold it.
pub struct StepEval {
    evaluator: Arc<Evaluator>,
    ctx: Context,
}

impl StepEval {
    /// The job's context with `steps` set to the steps that ran so far.
    fn with_steps(&self, steps: &BTreeMap<String, StepState>) -> Context {
        let map = steps
            .iter()
            .map(|(id, s)| {
                let step: HashMap<Key, Value> = HashMap::from([
                    (Key::from("result"), Value::from(s.result.clone())),
                    (Key::from("outputs"), crate::outputs::to_cel_map(&s.outputs)),
                ]);
                (
                    Key::from(id.clone()),
                    Value::Map(Map {
                        map: Arc::new(step),
                    }),
                )
            })
            .collect();
        let mut ctx = self.ctx.clone();
        ctx.activation = ctx
            .activation
            .set("steps", Value::Map(Map { map: Arc::new(map) }));
        ctx
    }

    /// Evaluates a step's `if:` after `steps` ran. `None` means "always".
    pub fn condition(
        &self,
        x: Option<&ir::Expr>,
        steps: &BTreeMap<String, StepState>,
    ) -> Result<Tri, EvalError> {
        condition(&self.evaluator, x, &self.with_steps(steps))
    }

    /// Renders a step's template after `steps` ran.
    pub fn template(
        &self,
        t: Option<&ir::Template>,
        steps: &BTreeMap<String, StepState>,
    ) -> Result<(String, bool), EvalError> {
        template(&self.evaluator, t, &self.with_steps(steps))
    }

    /// Renders a component input (`with:`) of type `ty` after `steps` ran,
    /// in the output file format: a string's text, `true`, `42`, or a list
    /// as a JSON array. The caller checks the result against `ty`.
    pub fn input(
        &self,
        t: &ir::Template,
        ty: &str,
        steps: &BTreeMap<String, StepState>,
    ) -> Result<String, EvalError> {
        use ir::__buffa::oneof::template_part::Part;
        let ctx = self.with_steps(steps);
        if ty == "list(string)"
            && let [part] = t.parts.as_slice()
            && let Some(Part::Expr(x)) = &part.part
        {
            let Outcome::Value(v) = eval_in(&self.evaluator, x, &ctx)? else {
                return Err(EvalError {
                    source: x.source.clone(),
                    message: "depends on values not known yet".into(),
                });
            };
            let Value::List(items) = &v else {
                return Err(EvalError {
                    source: x.source.clone(),
                    message: format!("evaluated to {}, not a list", kiln_cel::display(&v)),
                });
            };
            let mut out = Vec::with_capacity(items.len());
            for item in items.iter() {
                match item {
                    Value::String(s) => out.push(serde_json::Value::String(s.to_string())),
                    other => {
                        return Err(EvalError {
                            source: x.source.clone(),
                            message: format!(
                                "holds {}, not only strings",
                                kiln_cel::display(other)
                            ),
                        });
                    }
                }
            }
            return Ok(serde_json::Value::Array(out).to_string());
        }
        template(&self.evaluator, Some(t), &ctx).map(|(s, _)| s)
    }

    /// Evaluates a step's `if:` before the job starts, with no step known:
    /// [`Tri::Unknown`] when it depends on earlier steps.
    pub fn condition_now(&self, x: Option<&ir::Expr>) -> Result<Tri, EvalError> {
        condition(&self.evaluator, x, &self.ctx)
    }
}

impl Pipeline {
    /// A pipeline from IR compiled earlier, such as the snapshot a runner
    /// receives with a job. Expressions are trusted to be type-checked.
    pub fn from_ir(ir: ir::Pipeline) -> Self {
        Pipeline::new(ir)
    }

    pub(crate) fn new(ir: ir::Pipeline) -> Self {
        let reflector =
            Reflector::new(kiln_proto::DESCRIPTOR_SET).expect("kiln-proto's descriptors are valid");
        let mut instances: HashMap<String, Vec<usize>> = HashMap::new();
        let mut keys = HashMap::new();
        for (i, job) in ir.jobs.iter().enumerate() {
            let key = crate::job_key(job).to_string();
            instances.entry(key.clone()).or_default().push(i);
            keys.insert(job.name.clone(), key);
        }
        Pipeline {
            ir,
            evaluator: Arc::new(Evaluator::new()),
            reflector,
            instances,
            keys,
        }
    }

    /// The jobs of a job key: the job itself, or every instance of its
    /// matrix, in order. Nothing for an unknown key.
    pub fn instances(&self, key: &str) -> impl Iterator<Item = &ir::Job> {
        self.instances
            .get(key)
            .into_iter()
            .flatten()
            .map(|&i| &self.ir.jobs[i])
    }

    /// The names of the jobs `job` waits for: its needs, with each matrix
    /// expanded into its instances.
    pub fn concrete_needs(&self, job: &ir::Job) -> Vec<String> {
        job.needs
            .iter()
            .flat_map(|n| self.instances(n).map(|j| j.name.clone()))
            .collect()
    }

    /// Results by job key, from results by job name, as `jobs.<name>` reads
    /// them. A matrix's result, once all its instances have one, is
    /// `failure` if any failed, else `cancelled` if any was cancelled, else
    /// `skipped` if all were skipped, else `success`: instances skipped by
    /// their `if:` don't skip the jobs that need the matrix. Names the
    /// pipeline doesn't know are kept as they are.
    pub fn aggregate(
        &self,
        results: &HashMap<String, ir::JobResult>,
    ) -> HashMap<String, ir::JobResult> {
        let mut out = HashMap::new();
        for (name, r) in results {
            let Some(key) = self.keys.get(name) else {
                out.insert(name.clone(), r.clone());
                continue;
            };
            if out.contains_key(key) {
                continue;
            }
            let all: Option<Vec<&str>> = self
                .instances(key)
                .map(|j| results.get(&j.name).map(|r| r.result.as_str()))
                .collect();
            let Some(all) = all else { continue };
            let result = if all.contains(&"failure") {
                "failure"
            } else if all.contains(&"cancelled") {
                "cancelled"
            } else if all.iter().all(|r| *r == "skipped") {
                "skipped"
            } else {
                "success"
            };
            // The instances that succeeded wrote every output they
            // declare; with different values, the first one's is kept here
            // and `output_conflict` reports them.
            let mut outputs = ir::JobResult::default().outputs;
            for j in self.instances(key) {
                if let Some(r) = results.get(&j.name).filter(|r| r.result == "success") {
                    for (name, v) in &r.outputs {
                        outputs.entry(name.clone()).or_insert_with(|| v.clone());
                    }
                }
            }
            out.insert(
                key.clone(),
                ir::JobResult {
                    result: result.into(),
                    outputs,
                    ..Default::default()
                },
            );
        }
        out
    }

    /// The first output `job` reads that two instances of a needed matrix
    /// wrote with different values, described for people. Instances must
    /// agree, as with files (docs/design/execution.md, section 5).
    pub fn output_conflict(
        &self,
        job: &ir::Job,
        results: &HashMap<String, ir::JobResult>,
    ) -> Option<String> {
        for (key, name) in self.outputs_read(job) {
            let mut first: Option<(&str, &ir::OutputValue)> = None;
            for j in self.instances(&key) {
                let Some(v) = results.get(&j.name).and_then(|r| r.outputs.get(&name)) else {
                    continue;
                };
                match first {
                    None => first = Some((&j.name, v)),
                    Some((other, theirs)) if theirs != v => {
                        return Some(format!(
                            "{other} and {} wrote different values for output {name:?} ({} and {}), which {} reads",
                            j.name,
                            crate::outputs::to_json(theirs),
                            crate::outputs::to_json(v),
                            job.name
                        ));
                    }
                    Some(_) => {}
                }
            }
        }
        None
    }

    /// The outputs `job`'s expressions read, as (job key, output name): in
    /// its `if:`, image, env, template inputs, guards, services and steps
    /// (`if:`, env and `with:`).
    pub fn outputs_read(&self, job: &ir::Job) -> Vec<(String, String)> {
        use ir::__buffa::oneof::template_part::Part;
        let mut exprs: Vec<&ir::Expr> = Vec::new();
        let mut templates: Vec<&ir::Template> = Vec::new();
        exprs.extend(job.condition.as_option());
        templates.extend(job.image.as_option());
        templates.extend(job.env.values());
        templates.extend(job.inputs.iter().filter_map(|i| i.value.as_option()));
        for g in &job.guards {
            templates.extend(g.with.values());
        }
        for s in &job.services {
            templates.extend(s.image.as_option());
            templates.extend(s.env.values());
            templates.extend(&s.command);
            templates.extend(&s.entrypoint);
        }
        for s in &job.steps {
            exprs.extend(s.condition.as_option());
            templates.extend(s.env.values());
            templates.extend(s.with.values());
        }
        for t in templates {
            exprs.extend(t.parts.iter().filter_map(|p| match &p.part {
                Some(Part::Expr(x)) => Some(&**x),
                _ => None,
            }));
        }
        let mut out: Vec<(String, String)> = Vec::new();
        for x in exprs {
            for r in kiln_cel::references(&x.source)
                .map(|r| r.outputs)
                .unwrap_or_default()
            {
                if !out.contains(&r) {
                    out.push(r);
                }
            }
        }
        out
    }

    fn message(&self, name: &str, m: &impl Message) -> Value {
        self.reflector
            .message(name, &m.encode_to_vec())
            .expect("kiln-proto's types match its descriptors")
    }

    /// Evaluates the vars in dependency order; each sees the ones before it.
    pub fn eval_vars(&self, event: &ir::Event) -> Result<VarValues, EvalError> {
        let event = self.message("kiln.v1.Event", event);
        let mut values = VarValues::default();
        for var in &self.ir.vars {
            let Some(x) = var.expr.as_option() else {
                continue;
            };
            let act = Activation::new()
                .set("event", event.clone())
                .set("vars", values.as_value());
            match self.eval(x, &act)? {
                Outcome::Value(v) => values.0.push((var.name.clone(), v)),
                Outcome::Unknown => {
                    return Err(EvalError {
                        source: x.source.clone(),
                        message: "depends on unknown values".into(),
                    });
                }
            }
        }
        Ok(values)
    }

    /// A context for evaluating `job`'s expressions, with its `matrix.*`
    /// values. `jobs` holds the results of finished jobs by name (see
    /// [`Pipeline::aggregate`]); `None` means none are known yet, so
    /// conditions that depend on them are [`Tri::Unknown`].
    pub fn context(
        &self,
        job: Option<&ir::Job>,
        event: &ir::Event,
        vars: &VarValues,
        jobs: Option<&HashMap<String, ir::JobResult>>,
    ) -> Context {
        let mut act = Activation::new()
            .set("event", self.message("kiln.v1.Event", event))
            .set("vars", vars.as_value());
        if let Some(m) = job.and_then(|j| j.matrix.as_option()) {
            let map = m
                .values
                .iter()
                .map(|v| (Key::from(v.key.clone()), Value::from(v.value.clone())))
                .collect();
            act = act.set("matrix", Value::Map(Map { map: Arc::new(map) }));
        }
        // A step's expressions may read earlier steps; those are known only
        // while the job runs ([`StepEval`]).
        act = act.unknown("steps");
        let mut results = HashMap::new();
        act = match jobs {
            Some(jobs) => {
                let map = self
                    .aggregate(jobs)
                    .into_iter()
                    .map(|(name, r)| {
                        let job: HashMap<Key, Value> = HashMap::from([
                            (Key::from("result"), Value::from(r.result.clone())),
                            (Key::from("outputs"), crate::outputs::to_cel_map(&r.outputs)),
                        ]);
                        results.insert(name.clone(), (r.result, r.outputs.into_keys().collect()));
                        (Key::from(name), Value::Map(Map { map: Arc::new(job) }))
                    })
                    .collect();
                act.set("jobs", Value::Map(Map { map: Arc::new(map) }))
            }
            None => act.unknown("jobs"),
        };
        let mut ctx = Context {
            activation: act,
            results,
            unknown_inputs: Vec::new(),
            failed_inputs: Vec::new(),
        };
        // A template's job reads its inputs, which are evaluated in the
        // job's own context: they may read what the job may. Each is
        // evaluated on its own, so one that isn't known yet (it reads
        // jobs.* before they ran) leaves the others usable.
        if let Some(job) = job.filter(|j| !j.inputs.is_empty()) {
            let mut known = HashMap::new();
            let (mut unknown, mut failed) = (Vec::new(), Vec::new());
            for input in &job.inputs {
                match self.input(input, &ctx) {
                    Ok(Some(v)) => {
                        known.insert(Key::from(input.name.clone()), v);
                    }
                    Ok(None) => unknown.push(input.name.clone()),
                    Err(e) => failed.push((input.name.clone(), e)),
                }
            }
            ctx.activation = ctx.activation.set(
                "inputs",
                Value::Map(Map {
                    map: Arc::new(known),
                }),
            );
            ctx.unknown_inputs = unknown;
            ctx.failed_inputs = failed;
        }
        ctx
    }

    /// One of a template job's inputs, typed: `None` while it depends on
    /// values not known yet. An error when it doesn't evaluate, doesn't
    /// parse as its type, or is larger than an output may be (16 KiB, which
    /// cost estimates assume).
    fn input(&self, input: &ir::JobInput, ctx: &Context) -> Result<Option<Value>, EvalError> {
        use ir::__buffa::oneof::template_part::Part;
        let what = || format!("inputs.{}", input.name);
        let too_large = |n: usize| EvalError {
            source: what(),
            message: format!(
                "the value is {n} bytes; an input may be at most {} bytes",
                crate::outputs::MAX_OUTPUT_BYTES
            ),
        };
        let Some(t) = input.value.as_option() else {
            return Err(EvalError {
                source: what(),
                message: "it has no value".into(),
            });
        };
        // A list is one expression of type list(string), or a literal JSON
        // array.
        if input.r#type != "string"
            && let [part] = t.parts.as_slice()
            && let Some(Part::Expr(x)) = &part.part
        {
            return match eval_in(&self.evaluator, x, ctx)? {
                Outcome::Value(v) => {
                    let n = kiln_cel::display(&v).len();
                    if n > crate::outputs::MAX_OUTPUT_BYTES {
                        return Err(too_large(n));
                    }
                    Ok(Some(v))
                }
                Outcome::Unknown => Ok(None),
            };
        }
        let (raw, known) = template(&self.evaluator, Some(t), ctx)?;
        if !known {
            return Ok(None);
        }
        if raw.len() > crate::outputs::MAX_OUTPUT_BYTES {
            return Err(too_large(raw.len()));
        }
        let v =
            crate::outputs::parse(&input.r#type, raw.as_bytes()).map_err(|message| EvalError {
                source: what(),
                message,
            })?;
        Ok(Some(crate::outputs::to_cel(&v)))
    }

    /// Evaluates an `if:`. `None` means "always".
    pub fn condition(&self, x: Option<&ir::Expr>, ctx: &Context) -> Result<Tri, EvalError> {
        condition(&self.evaluator, x, ctx)
    }

    /// Renders a template. The flag is false if a part depends on values not
    /// known yet; those parts are left as `${{ expr }}`.
    pub fn template(
        &self,
        t: Option<&ir::Template>,
        ctx: &Context,
    ) -> Result<(String, bool), EvalError> {
        template(&self.evaluator, t, ctx)
    }

    /// An evaluator for the expressions of a job's steps while it runs, with
    /// the values of the steps before them. `ctx` is the job's context.
    pub fn step_eval(&self, ctx: Context) -> StepEval {
        StepEval {
            evaluator: self.evaluator.clone(),
            ctx,
        }
    }

    fn eval(&self, x: &ir::Expr, act: &Activation) -> Result<Outcome, EvalError> {
        self.evaluator.eval(&x.source, act).map_err(|e| EvalError {
            source: x.source.clone(),
            message: e.0,
        })
    }
}

/// Evaluates an `if:` in `ctx`. `None` means "always".
fn condition(ev: &Evaluator, x: Option<&ir::Expr>, ctx: &Context) -> Result<Tri, EvalError> {
    let Some(x) = x else { return Ok(Tri::True) };
    match eval_in(ev, x, ctx)? {
        Outcome::Unknown => Ok(Tri::Unknown),
        Outcome::Value(Value::Bool(true)) => Ok(Tri::True),
        Outcome::Value(Value::Bool(false)) => Ok(Tri::False),
        Outcome::Value(v) => Err(EvalError {
            source: x.source.clone(),
            message: format!("evaluated to {}, not bool", kiln_cel::display(&v)),
        }),
    }
}

/// Renders a template in `ctx`; see [`Pipeline::template`].
fn template(
    ev: &Evaluator,
    t: Option<&ir::Template>,
    ctx: &Context,
) -> Result<(String, bool), EvalError> {
    use ir::__buffa::oneof::template_part::Part;
    let Some(t) = t else {
        return Ok((String::new(), true));
    };
    let (mut out, mut known) = (String::new(), true);
    for part in &t.parts {
        match &part.part {
            Some(Part::Literal(s)) => out.push_str(s),
            Some(Part::Expr(x)) => match eval_in(ev, x, ctx)? {
                Outcome::Unknown => {
                    known = false;
                    out.push_str(&format!("${{{{ {} }}}}", x.source));
                }
                Outcome::Value(v) => match kiln_cel::to_text(&v) {
                    Some(s) => out.push_str(&s),
                    None => {
                        return Err(EvalError {
                            source: x.source.clone(),
                            message: format!("{} can't be put into text", kiln_cel::display(&v)),
                        });
                    }
                },
            },
            None => {}
        }
    }
    Ok((out, known))
}

/// Evaluates `x` in `ctx`. When it reads an output its job doesn't
/// have, which cel-rust reports as a missing key, the error says why:
/// only a job that succeeded has outputs. When it reads a template input
/// that failed it fails with that input's error, and when it reads one
/// that isn't known yet it is unknown.
fn eval_in(ev: &Evaluator, x: &ir::Expr, ctx: &Context) -> Result<Outcome, EvalError> {
    if !ctx.unknown_inputs.is_empty() || !ctx.failed_inputs.is_empty() {
        let read = kiln_cel::references(&x.source)
            .map(|r| r.inputs)
            .unwrap_or_default();
        if let Some((name, e)) = ctx.failed_inputs.iter().find(|(n, _)| read.contains(n)) {
            return Err(EvalError {
                source: x.source.clone(),
                message: format!("inputs.{name}: {e}"),
            });
        }
        if ctx.unknown_inputs.iter().any(|n| read.contains(n)) {
            return Ok(Outcome::Unknown);
        }
    }
    ev.eval(&x.source, &ctx.activation).map_err(|e| EvalError {
            source: x.source.clone(),
            message: e.0,
        }).map_err(|mut e| {
            let missing = kiln_cel::references(&x.source)
                .map(|r| r.outputs)
                .unwrap_or_default()
                .into_iter()
                .find_map(|(job, name)| {
                    let (result, has) = ctx.results.get(&job)?;
                    (!has.contains(&name)).then(|| (job, name, result.clone()))
                });
            if let Some((job, name, result)) = missing {
                e.message = if result == "success" {
                    format!(
                        "jobs.{job}.outputs.{name}: {job} has no value for it (the step that writes it was skipped by its `if:`, or failed and allow_failure let it through)"
                    )
                } else {
                    format!(
                        "jobs.{job}.outputs.{name}: {job} ended with {result}, so it has no outputs; read it only after checking jobs.{job}.result == \"success\""
                    )
                };
            }
            e
        })
}
