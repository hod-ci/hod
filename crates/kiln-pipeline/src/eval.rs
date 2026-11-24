//! Evaluating a compiled pipeline's expressions against an event.

use std::collections::HashMap;
use std::sync::Arc;

use buffa::Message;
use kiln_cel::objects_compat::{Key, Map};
use kiln_cel::{Activation, Evaluator, Outcome, Reflector, Value};
use kiln_proto::kiln::v1 as ir;

/// A compiled, type-checked pipeline that can evaluate its expressions.
pub struct Pipeline {
    /// The pipeline IR.
    pub ir: ir::Pipeline,
    evaluator: Evaluator,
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
pub struct Context {
    activation: Activation,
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
            evaluator: Evaluator::new(),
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
            out.insert(
                key.clone(),
                ir::JobResult {
                    result: result.into(),
                    ..Default::default()
                },
            );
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
        act = match jobs {
            Some(jobs) => {
                let map = self
                    .aggregate(jobs)
                    .iter()
                    .map(|(name, r)| {
                        (
                            Key::from(name.clone()),
                            self.message("kiln.v1.JobResult", r),
                        )
                    })
                    .collect();
                act.set("jobs", Value::Map(Map { map: Arc::new(map) }))
            }
            None => act.unknown("jobs"),
        };
        Context { activation: act }
    }

    /// Evaluates an `if:`. `None` means "always".
    pub fn condition(&self, x: Option<&ir::Expr>, ctx: &Context) -> Result<Tri, EvalError> {
        let Some(x) = x else { return Ok(Tri::True) };
        match self.eval(x, &ctx.activation)? {
            Outcome::Unknown => Ok(Tri::Unknown),
            Outcome::Value(Value::Bool(true)) => Ok(Tri::True),
            Outcome::Value(Value::Bool(false)) => Ok(Tri::False),
            Outcome::Value(v) => Err(EvalError {
                source: x.source.clone(),
                message: format!("evaluated to {}, not bool", kiln_cel::display(&v)),
            }),
        }
    }

    /// Renders a template. The flag is false if a part depends on values not
    /// known yet; those parts are left as `${{ expr }}`.
    pub fn template(
        &self,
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
                Some(Part::Expr(x)) => match self.eval(x, &ctx.activation)? {
                    Outcome::Unknown => {
                        known = false;
                        out.push_str(&format!("${{{{ {} }}}}", x.source));
                    }
                    Outcome::Value(v) => match kiln_cel::to_text(&v) {
                        Some(s) => out.push_str(&s),
                        None => {
                            return Err(EvalError {
                                source: x.source.clone(),
                                message: format!(
                                    "{} can't be put into text",
                                    kiln_cel::display(&v)
                                ),
                            });
                        }
                    },
                },
                None => {}
            }
        }
        Ok((out, known))
    }

    fn eval(&self, x: &ir::Expr, act: &Activation) -> Result<Outcome, EvalError> {
        self.evaluator.eval(&x.source, act).map_err(|e| EvalError {
            source: x.source.clone(),
            message: e.0,
        })
    }
}
