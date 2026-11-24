//! Concurrency groups: which group a run or a job joins, and how
//! (pipeline-format.md, section 12). The server plans runs with these, and
//! `kiln run` and `kiln plan` use the same rules.

use std::fmt;

use crate::eval::{EvalError, Pipeline, VarValues};
use crate::ir;

/// What a member does when it joins a busy group.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Policy {
    /// Wait, behind every member that joined earlier (the default).
    BufferAll,
    /// Wait, and supersede the members waiting before it.
    BufferOne,
    /// Don't run if the group is busy.
    Skip,
    /// Supersede every other member, running or waiting, then run.
    CancelOther,
}

impl Policy {
    /// The policy's name, as written in a pipeline and stored by the server.
    pub fn as_str(self) -> &'static str {
        match self {
            Policy::BufferAll => "buffer_all",
            Policy::BufferOne => "buffer_one",
            Policy::Skip => "skip",
            Policy::CancelOther => "cancel_other",
        }
    }

    /// A policy from its name.
    pub fn parse(s: &str) -> Option<Policy> {
        Some(match s {
            "buffer_all" => Policy::BufferAll,
            "buffer_one" => Policy::BufferOne,
            "skip" => Policy::Skip,
            "cancel_other" => Policy::CancelOther,
            _ => return None,
        })
    }
}

impl fmt::Display for Policy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A group a run or a job is in, with its name evaluated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    /// The group's name. Groups are shared across an org's projects.
    pub name: String,
    /// What the member does when the group is busy.
    pub policy: Policy,
    /// The built-in group of a pull request's runs, not one the pipeline
    /// declared.
    pub builtin: bool,
}

/// The name of the built-in group of a pull request's runs: a new push to
/// the pull request supersedes its older runs.
pub fn pull_request_group(project: &str, number: i64) -> String {
    format!("pr:{project}:{number}")
}

fn policy(c: &ir::Concurrency) -> Option<Policy> {
    use buffa::EnumValue::Known;
    use ir::ConcurrencyPolicy as P;
    match c.policy {
        Known(P::CONCURRENCY_POLICY_ALLOW) => None,
        Known(P::CONCURRENCY_POLICY_BUFFER_ONE) => Some(Policy::BufferOne),
        Known(P::CONCURRENCY_POLICY_SKIP) => Some(Policy::Skip),
        Known(P::CONCURRENCY_POLICY_CANCEL_OTHER) => Some(Policy::CancelOther),
        _ => Some(Policy::BufferAll),
    }
}

impl Pipeline {
    /// The group a run of this pipeline for `event` joins: the pipeline's
    /// `concurrency:`, or for a pull request without one, the built-in
    /// group of the pull request in `project`.
    pub fn run_group(
        &self,
        event: &ir::Event,
        vars: &VarValues,
        project: &str,
    ) -> Result<Option<Group>, EvalError> {
        match self.ir.concurrency.as_option() {
            Some(c) => self.group(c, None, event, vars),
            None => Ok(event
                .pull_request
                .as_option()
                .filter(|_| event.r#type == "pull_request")
                .map(|pr| Group {
                    name: pull_request_group(project, pr.number),
                    policy: Policy::CancelOther,
                    builtin: true,
                })),
        }
    }

    /// The group `job` joins (its own `concurrency:`), if any.
    pub fn job_group(
        &self,
        job: &ir::Job,
        event: &ir::Event,
        vars: &VarValues,
    ) -> Result<Option<Group>, EvalError> {
        match job.concurrency.as_option() {
            Some(c) => self.group(c, Some(job), event, vars),
            None => Ok(None),
        }
    }

    fn group(
        &self,
        c: &ir::Concurrency,
        job: Option<&ir::Job>,
        event: &ir::Event,
        vars: &VarValues,
    ) -> Result<Option<Group>, EvalError> {
        let Some(policy) = policy(c) else {
            return Ok(None);
        };
        let ctx = self.context(job, event, vars, None);
        let (name, _) = self.template(c.group.as_option(), &ctx)?;
        if name.trim().is_empty() {
            let source = c
                .group
                .as_option()
                .map(|t| {
                    t.parts
                        .iter()
                        .filter_map(|p| match &p.part {
                            Some(ir::__buffa::oneof::template_part::Part::Expr(x)) => {
                                Some(format!("${{{{ {} }}}}", x.source))
                            }
                            Some(ir::__buffa::oneof::template_part::Part::Literal(s)) => {
                                Some(s.clone())
                            }
                            None => None,
                        })
                        .collect::<String>()
                })
                .unwrap_or_default();
            return Err(EvalError {
                source,
                message: "the concurrency group's name is empty".into(),
            });
        }
        Ok(Some(Group {
            name,
            policy,
            builtin: false,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pipeline(src: &str) -> Pipeline {
        let mut checker = kiln_cel::Checker::new(kiln_proto::DESCRIPTOR_SET).unwrap();
        crate::compile("p.yaml", src, &mut checker).unwrap_or_else(|d| panic!("{d}"))
    }

    fn pull_request(number: i64) -> ir::Event {
        ir::Event {
            r#type: "pull_request".into(),
            branch: "feature".into(),
            pull_request: buffa::MessageField::some(ir::PullRequest {
                number,
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    fn push(branch: &str) -> ir::Event {
        ir::Event {
            r#type: "push".into(),
            branch: branch.into(),
            ..Default::default()
        }
    }

    const JOBS: &str = "jobs:\n  a:\n    steps: [{run: 'true'}]\n";

    #[test]
    fn pull_requests_get_a_built_in_group() {
        let p = pipeline(&format!("version: 0\non: {{pull_request: {{}}}}\n{JOBS}"));
        let vars = p.eval_vars(&pull_request(7)).unwrap();
        let g = p
            .run_group(&pull_request(7), &vars, "web")
            .unwrap()
            .unwrap();
        assert_eq!(g.name, "pr:web:7");
        assert_eq!(g.policy, Policy::CancelOther);
        assert!(g.builtin);
        assert_eq!(p.run_group(&push("main"), &vars, "web").unwrap(), None);
    }

    #[test]
    fn the_pipelines_group_replaces_the_built_in_one() {
        let p = pipeline(&format!(
            "version: 0\non: {{push: {{}}, pull_request: {{}}}}\nconcurrency: {{group: 'ci-${{{{ event.branch }}}}', policy: buffer_one}}\n{JOBS}"
        ));
        let vars = p.eval_vars(&push("main")).unwrap();
        let g = p.run_group(&push("main"), &vars, "web").unwrap().unwrap();
        assert_eq!(
            g,
            Group {
                name: "ci-main".into(),
                policy: Policy::BufferOne,
                builtin: false
            }
        );
        let g = p
            .run_group(&pull_request(7), &vars, "web")
            .unwrap()
            .unwrap();
        assert_eq!(g.name, "ci-feature");

        let p = pipeline(&format!(
            "version: 0\non: {{pull_request: {{}}}}\nconcurrency: {{policy: allow}}\n{JOBS}"
        ));
        assert_eq!(p.run_group(&pull_request(7), &vars, "web").unwrap(), None);
    }

    #[test]
    fn job_groups_read_their_matrix() {
        let p = pipeline(
            "version: 0\non: {push: {}}\njobs:\n  deploy:\n    matrix: {env: [staging, prod]}\n    concurrency: {group: 'deploy-${{ matrix.env }}'}\n    steps: [{run: 'true'}]\n  b:\n    steps: [{run: 'true'}]\n",
        );
        let ev = push("main");
        let vars = p.eval_vars(&ev).unwrap();
        let groups: Vec<_> =
            p.ir.jobs
                .iter()
                .map(|j| {
                    p.job_group(j, &ev, &vars)
                        .unwrap()
                        .map(|g| (g.name, g.policy))
                })
                .collect();
        assert_eq!(
            groups,
            [
                None,
                Some(("deploy-staging".into(), Policy::BufferAll)),
                Some(("deploy-prod".into(), Policy::BufferAll)),
            ]
        );
    }

    #[test]
    fn an_empty_group_name_is_an_error() {
        let p = pipeline(&format!(
            "version: 0\non: {{push: {{}}}}\nconcurrency: {{group: '${{{{ event.tag }}}}'}}\n{JOBS}"
        ));
        let ev = push("main");
        let vars = p.eval_vars(&ev).unwrap();
        let err = p.run_group(&ev, &vars, "web").unwrap_err();
        assert!(err.message.contains("empty"), "{err}");
    }
}
