//! Evaluation with cel-rust.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cel::{Context, Deadline, Env, ExecutionError, Program, RuntimeOptions, Value};

/// How long one evaluation may run.
const DEADLINE: Duration = Duration::from_millis(250);

/// How many comprehension iterations one evaluation may run.
const MAX_ITERATIONS: u64 = 1_000_000;

/// The variables an expression is evaluated against.
#[derive(Default, Clone)]
pub struct Activation {
    values: Vec<(String, Value)>,
    unknown: Vec<String>,
}

impl Activation {
    /// An empty activation.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets variable `name` to `value`.
    pub fn set(mut self, name: impl Into<String>, value: Value) -> Self {
        self.values.push((name.into(), value));
        self
    }

    /// Marks `name` as not known yet, such as `jobs` before any job has run.
    /// An expression whose result depends on it evaluates to
    /// [`Outcome::Unknown`]; one that doesn't (`false && jobs.a...`) still
    /// evaluates.
    pub fn unknown(mut self, name: impl Into<String>) -> Self {
        self.unknown.push(name.into());
        self
    }
}

/// The result of an evaluation.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    /// The expression's value.
    Value(Value),
    /// The result depends on a variable marked [`Activation::unknown`].
    Unknown,
}

/// An evaluation error, such as a failed conversion or reading a message
/// field that isn't set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvalError(pub String);

impl std::fmt::Display for EvalError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for EvalError {}

/// Evaluates CEL expressions with the standard library and the `strings` and
/// `bindings` extensions, with an iteration limit and a deadline. Programs
/// are compiled once per source text and cached.
pub struct Evaluator {
    env: Arc<Env>,
    programs: Mutex<HashMap<String, Arc<Program>>>,
}

impl Default for Evaluator {
    fn default() -> Self {
        Self::new()
    }
}

impl Evaluator {
    /// An evaluator with Kiln's CEL environment.
    pub fn new() -> Self {
        let mut env = Env::stdlib();
        cel::extensions::strings(&mut env).expect("strings extension");
        cel::extensions::bindings(&mut env).expect("bindings extension");
        env.set_options(RuntimeOptions::default().with_max_iterations(MAX_ITERATIONS));
        Evaluator {
            env: Arc::new(env),
            programs: Mutex::new(HashMap::new()),
        }
    }

    /// Evaluates `source` against `act`.
    pub fn eval(&self, source: &str, act: &Activation) -> Result<Outcome, EvalError> {
        let program = self.program(source)?;
        let deadline = Deadline::after(DEADLINE);
        let mut ctx = Context::with_env(self.env.clone());
        for (name, value) in &act.values {
            ctx.add_variable_from_value(name.clone(), value.clone());
        }
        ctx.set_interrupt(&deadline);
        match program.execute(&ctx) {
            Ok(v) => Ok(Outcome::Value(v)),
            Err(ExecutionError::UndeclaredReference(name))
                if act.unknown.iter().any(|u| **u == *name) =>
            {
                Ok(Outcome::Unknown)
            }
            Err(e) => Err(EvalError(describe(&e))),
        }
    }

    fn program(&self, source: &str) -> Result<Arc<Program>, EvalError> {
        let mut programs = self.programs.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(p) = programs.get(source) {
            return Ok(p.clone());
        }
        let p = Arc::new(
            self.env
                .compile(source)
                .map_err(|e| EvalError(format!("syntax error: {e}")))?,
        );
        programs.insert(source.to_string(), p.clone());
        Ok(p)
    }
}

fn describe(e: &ExecutionError) -> String {
    match e {
        ExecutionError::NoSuchKey(k) => {
            format!("field '{k}' is not set for this event; check it with has() first")
        }
        ExecutionError::Interrupted => format!("evaluation took longer than {DEADLINE:?}"),
        e => e.to_string(),
    }
}
