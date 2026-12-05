//! Whether a job runs, once the jobs it needs have ended. `hod local run` and the
//! server's scheduler both decide with this, so a pipeline behaves the same
//! locally and in CI (runner-protocol.md, section 4).

use std::collections::HashMap;

use crate::eval::{Pipeline, Tri, VarValues};
use crate::ir;

/// What happens to a job whose needs have all ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// The job runs.
    Run,
    /// The job is skipped, for this reason.
    Skip(Skip, String),
    /// The job fails without running: its `if:` couldn't be evaluated (an
    /// `expression` failure), for this reason.
    Fail(String),
    /// The job fails without running: instances of a matrix it needs wrote
    /// different values for an output it reads (an `output_conflict`).
    Conflict(String),
}

/// Why a job is skipped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Skip {
    /// Its `if:` was false.
    Condition,
    /// A job it needs didn't succeed.
    Dependency,
}

/// Decides `job` from the results of the jobs it needs, by name, which must
/// all be in `results` (every instance of a matrix it needs; see
/// [`Pipeline::aggregate`]):
/// - a needed job that didn't succeed skips it, unless its `if:` reads a
///   needed job's `result` (`jobs.<x>.result`), so it can react to
///   failures; reading only outputs doesn't count, as on GitHub, since a
///   job that didn't succeed has none;
/// - an `if:` that is false skips it;
/// - an `if:` that fails to evaluate, or can't be known, fails it;
/// - an output it reads that a needed matrix's instances wrote with
///   different values fails it.
pub fn decide_job(
    pipeline: &Pipeline,
    job: &ir::Job,
    event: &ir::Event,
    vars: &VarValues,
    results: &HashMap<String, ir::JobResult>,
) -> Decision {
    let raw = results;
    let results = &pipeline.aggregate(raw);
    let cond = job.condition.as_option();
    if !reads_results(cond)
        && let Some(n) = job
            .needs
            .iter()
            .find(|n| results.get(*n).is_none_or(|r| r.result != "success"))
    {
        let r = results.get(n).map_or("unknown", |r| r.result.as_str());
        return Decision::Skip(Skip::Dependency, format!("needs {n}, which ended with {r}"));
    }
    if let Some(conflict) = pipeline.output_conflict(job, raw) {
        return Decision::Conflict(conflict);
    }
    let context = pipeline.context(Some(job), event, vars, Some(raw));
    match pipeline.condition(cond, &context) {
        Ok(Tri::True) => Decision::Run,
        // Every need has ended, so nothing should be left unknown; never
        // read an unknown as false.
        Ok(Tri::Unknown) => Decision::Fail(format!(
            "if: {} depends on values that aren't known",
            cond.map_or("", |c| c.source.as_str())
        )),
        Ok(Tri::False) => Decision::Skip(Skip::Condition, if_false(cond)),
        Err(e) => Decision::Fail(format!("if: {e}")),
    }
}

/// Why a job or step whose `if:` is false doesn't run: the same in a
/// plan and in a run.
pub(crate) fn if_false(cond: Option<&ir::Expr>) -> String {
    format!("if: {} is false", cond.map_or("", |c| c.source.as_str()))
}

/// Whether an `if:` reads a job's result (or the whole job): such a job
/// decides itself whether to run after a need that didn't succeed, rather
/// than being skipped with it.
pub(crate) fn reads_results(cond: Option<&ir::Expr>) -> bool {
    cond.and_then(|c| hod_cel::references(&c.source))
        .is_some_and(|r| !r.results.is_empty())
}
