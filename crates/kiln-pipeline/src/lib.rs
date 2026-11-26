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

#[cfg(feature = "compile")]
mod compile;
pub mod concurrency;
mod decide;
mod diag;
mod eval;
pub mod event;
pub mod failure;
pub mod outputs;
pub mod plan;
pub mod presets;
pub mod push;
#[cfg(feature = "compile")]
mod yaml;

#[cfg(feature = "compile")]
pub use compile::{MAX_JOBS, MAX_MATRIX_JOBS, MAX_RETRIES, is_service_name, parse_duration};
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
    "KILN_SCHEDULE",
    "KILN_BASE_BRANCH",
    "KILN_WORKSPACE",
    "KILN_OUTPUTS",
    "KILN_SECRETS",
];

/// The job key a compiled job belongs to: the name under `jobs:`, which
/// `needs` and `jobs.<name>` use. A matrix instance's name adds its values.
pub fn job_key(job: &ir::Job) -> &str {
    job.matrix.as_option().map_or(&job.name, |m| &m.job)
}

/// A job name that is safe as a file name and in a container name. Plain
/// job names are already; a matrix instance's, such as `test (linux, 1.22)`,
/// becomes `test.linux-1.22.<hash>`: its values with anything but letters,
/// digits, `_`, `.` and `-` replaced, and a hash of the whole name, so two
/// instances never share one. Only the name is needed, so the engine, the
/// runner and storage agree without the pipeline.
pub fn path_name(name: &str) -> String {
    let Some((key, values)) = name.split_once(" (") else {
        return name.to_string();
    };
    let values = values.strip_suffix(')').unwrap_or(values);
    let mut safe: String = values
        .split(", ")
        .map(|v| {
            v.chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-') {
                        c
                    } else {
                        '_'
                    }
                })
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("-");
    if let Some((i, _)) = safe.char_indices().nth(60) {
        safe.truncate(i);
    }
    // FNV-1a: stable across builds and platforms, unlike std's hasher.
    let hash = name.bytes().fold(0x811c_9dc5_u32, |h, b| {
        (h ^ u32::from(b)).wrapping_mul(0x0100_0193)
    });
    format!("{key}.{safe}.{hash:08x}")
}

#[cfg(feature = "compile")]
/// Compiles and type-checks a pipeline file. `path` is used in messages and
/// stored in the IR. On failure, returns every problem found.
pub fn compile(
    path: &str,
    src: &str,
    checker: &mut kiln_cel::Checker,
) -> Result<Pipeline, Diagnostics> {
    compile::compile(path, src, checker).map(Pipeline::new)
}

#[cfg(test)]
mod tests {
    use super::path_name;

    #[test]
    fn path_names_are_safe_and_distinct() {
        assert_eq!(path_name("build"), "build");
        let a = path_name("test (linux, 1.22)");
        assert!(a.starts_with("test.linux-1.22."), "{a}");
        let b = path_name("test (node:20, ubuntu/22.04)");
        assert!(b.starts_with("test.node_20-ubuntu_22.04."), "{b}");
        assert_ne!(path_name("t (a/b)"), path_name("t (a:b)"));
        assert_eq!(a, path_name("test (linux, 1.22)"), "stable");
    }
}
