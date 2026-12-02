//! CEL for Hod (ADR-0002).
//!
//! - [`Checker`] type-checks expressions with cel-go's checker, compiled to
//!   WebAssembly and run in wasmtime. It returns result types, errors and a
//!   cost estimate. Behind the `check` feature (on by default).
//! - [`Evaluator`] evaluates checked expressions with cel-rust.
//! - [`Reflector`] turns protobuf messages into CEL values, using Hod's
//!   descriptors so field names match what the checker saw.

#[cfg(feature = "check")]
mod check;
mod eval;
mod refs;
mod value;

pub mod paths;

#[cfg(feature = "check")]
pub use check::{Checked, Checker, Cost, Decl, Issue, cache_dir};
pub use eval::{Activation, EvalError, Evaluator, Outcome};
pub use refs::{References, references, rename_jobs};
pub use value::{Reflector, display, to_text};

/// Re-exported so callers can build and inspect values.
pub use cel::Value;

/// A JSON value as a CEL value: objects become maps, arrays lists. Used
/// for claims (auth.md, section 5), whose shape no descriptor knows.
pub fn from_json(v: &serde_json::Value) -> Value {
    cel::to_value(v).unwrap_or(Value::Null)
}

/// cel-rust's map types, for building map values.
pub mod objects_compat {
    pub use cel::objects::{Key, Map};
}

/// An error setting up CEL: loading the checker module or the descriptors.
#[derive(Debug, Clone)]
pub struct Error(String);

impl Error {
    pub(crate) fn new(msg: impl Into<String>) -> Self {
        Error(msg.into())
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

/// Upper bound on an expression's estimated cost. Pipelines with a more
/// expensive expression are rejected when they compile, so untrusted
/// pipelines can be evaluated safely on the server.
pub const COST_LIMIT: u64 = 1_000_000;
