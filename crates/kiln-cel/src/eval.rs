//! Evaluation with cel-rust.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cel::extractors::Arguments;
use cel::objects::Key;
use cel::{Context, Deadline, Env, ExecutionError, Program, RuntimeOptions, Value};

use crate::paths::Pattern;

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
    patterns: Patterns,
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
            patterns: Patterns::default(),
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
        let files = act
            .values
            .iter()
            .find(|(name, _)| name == "event")
            .map(|(_, ev)| changed_files(ev));
        if let Some(files) = files {
            let patterns = self.patterns.clone();
            ctx.add_function("changed", move |Arguments(args): Arguments| {
                changed(&files, &patterns, &args)
            })
            .map_err(|e| EvalError(e.to_string()))?;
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

/// Compiled `changed()` patterns, shared by every evaluation.
type Patterns = Arc<Mutex<HashMap<String, Pattern>>>;

/// `event.changed_files`, or an empty list if `event` has none. Shares the
/// event's list rather than copying it, since this runs for every
/// evaluation and the list can hold every file in the repository.
fn changed_files(event: &Value) -> Arc<Vec<Value>> {
    let Value::Map(m) = event else {
        return Arc::default();
    };
    let Some(Value::List(files)) = m.map.get(&Key::from("changed_files")) else {
        return Arc::default();
    };
    files.clone()
}

/// `changed(patterns...)`: whether a changed file matches one of the
/// patterns. True when Kiln doesn't know what changed (no changed files: a
/// tag, a manual run, `kiln local run`), since skipping work that should have run
/// is the worse mistake.
fn changed(
    files: &[Value],
    patterns: &Mutex<HashMap<String, Pattern>>,
    args: &[Value],
) -> Result<bool, ExecutionError> {
    let fail = |msg: String| ExecutionError::function_error("changed", msg);
    if args.is_empty() {
        return Err(fail("needs at least one pattern".into()));
    }
    let mut compiled = Vec::with_capacity(args.len());
    {
        let mut cache = patterns.lock().unwrap_or_else(|e| e.into_inner());
        for a in args {
            let Value::String(text) = a else {
                return Err(fail(format!("patterns are strings, not {a:?}")));
            };
            let p = match cache.get(text.as_str()) {
                Some(p) => p.clone(),
                None => {
                    let p = Pattern::new(text).map_err(|e| fail(format!("{text:?}: {e}")))?;
                    cache.insert(text.to_string(), p.clone());
                    p
                }
            };
            compiled.push(p);
        }
    }
    if files.is_empty() {
        return Ok(true);
    }
    Ok(files.iter().any(|f| match f {
        Value::String(f) => compiled.iter().any(|p| p.matches(f.as_str())),
        _ => false,
    }))
}
