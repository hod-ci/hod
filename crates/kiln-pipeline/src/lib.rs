//! Compiles `.kiln/pipeline.yaml` into the pipeline IR (`kiln.v1.Pipeline`),
//! type-checks its CEL expressions, evaluates them against events, and plans
//! what a run would do.
//!
//! ```no_run
//! let mut checker = kiln_cel::Checker::new(kiln_proto::DESCRIPTOR_SET)?;
//! let src = std::fs::read_to_string(".kiln/pipeline.yaml")?;
//! match kiln_pipeline::compile(".kiln/pipeline.yaml", &src, &mut checker) {
//!     Ok(p) => println!("{} jobs", p.ir.jobs.len()),
//!     Err(diags) => eprintln!("{diags}"),
//! }
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

mod compile;
mod decide;
mod diag;
mod eval;
pub mod event;
pub mod plan;
pub mod presets;
pub mod push;
mod yaml;

pub use decide::{Decision, Skip, decide_job};
pub use diag::{Diagnostic, Diagnostics, Pos};
pub use eval::{Context, EvalError, Pipeline, Tri, VarValues};
pub use kiln_proto::kiln::v1 as ir;

/// The environment variables Kiln sets in every job. A pipeline's `env:`
/// can't set them (other `KILN_*` names are free, such as the CLI's
/// `KILN_SERVER`), and they are left out of step cache keys.
pub const BUILTIN_ENV: &[&str] = &[
    "KILN",
    "KILN_RUN_ID",
    "KILN_RUN_ATTEMPT",
    "KILN_JOB",
    "KILN_EVENT",
    "KILN_REF",
    "KILN_SHA",
    "KILN_BRANCH",
    "KILN_TAG",
    "KILN_BASE_BRANCH",
    "KILN_WORKSPACE",
];

/// Compiles and type-checks a pipeline file. `path` is used in messages and
/// stored in the IR. On failure, returns every problem found.
pub fn compile(
    path: &str,
    src: &str,
    checker: &mut kiln_cel::Checker,
) -> Result<Pipeline, Diagnostics> {
    compile::compile(path, src, checker).map(Pipeline::new)
}
