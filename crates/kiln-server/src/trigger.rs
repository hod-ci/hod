//! Triggering a run by hand (walking-skeleton.md, phase 3): fetch the
//! pipeline at a commit, compile it, and plan the run.

use std::cell::RefCell;

use buffa::{Message, MessageField};
use kiln_pipeline::ir;
use kiln_store::{NewJob, NewRun, OrgId};
use uuid::Uuid;

use crate::git::{self, PIPELINE_FILE};
use crate::{App, scheduler};

/// Why a trigger failed.
#[derive(Debug)]
pub enum Error {
    /// The request is wrong.
    Invalid(String),
    /// The repository, commit or file couldn't be fetched.
    Fetch(String),
    /// The pipeline doesn't compile, or its vars don't evaluate.
    Pipeline(String),
    /// Something on the server failed.
    Internal(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Invalid(m) | Error::Fetch(m) | Error::Pipeline(m) | Error::Internal(m) => {
                f.write_str(m)
            }
        }
    }
}

impl std::error::Error for Error {}

impl From<git::Error> for Error {
    fn from(e: git::Error) -> Self {
        match e {
            git::Error::Invalid(m) => Error::Invalid(m),
            git::Error::Fetch(m) => Error::Fetch(m),
        }
    }
}

/// Triggers a manual run of `repo_url` at `sha` in `org`. Returns the run's
/// ID.
pub async fn trigger(
    app: &App,
    org: OrgId,
    repo_url: &str,
    sha: &str,
    git_ref: &str,
) -> Result<Uuid, Error> {
    let fetched = app.git.fetch_pipeline(repo_url, sha, git_ref).await?;
    let full_name = full_name(repo_url);
    let event = ir::Event {
        r#type: "manual".into(),
        sha: sha.to_string(),
        r#ref: fetched.git_ref.clone(),
        branch: fetched
            .git_ref
            .strip_prefix("refs/heads/")
            .unwrap_or_default()
            .to_string(),
        tag: fetched
            .git_ref
            .strip_prefix("refs/tags/")
            .unwrap_or_default()
            .to_string(),
        repository: MessageField::some(ir::Repository {
            full_name: full_name.clone(),
            default_branch: fetched.default_branch.clone(),
            ..Default::default()
        }),
        actor: MessageField::some(ir::Actor {
            login: "admin".into(),
            ..Default::default()
        }),
        ..Default::default()
    };
    let (pipeline_ir, event) = compile(fetched.pipeline, event).await?;

    let name = project_name(&full_name);
    let project = app
        .store
        .ensure_project(org, repo_url, &name, &fetched.default_branch)
        .await
        .map_err(|e| Error::Internal(e.to_string()))?;
    let run = NewRun {
        project_id: project.id,
        trigger: "manual".into(),
        sha: sha.to_string(),
        git_ref: fetched.git_ref,
        event: event.encode_to_vec(),
        pipeline_ir: pipeline_ir.encode_to_vec(),
        jobs: pipeline_ir
            .jobs
            .iter()
            .map(|j| NewJob {
                name: j.name.clone(),
                needs: j.needs.clone(),
                runs_on: j.runs_on.clone(),
                capabilities: job_capabilities(j),
            })
            .collect(),
    };
    scheduler::plan_run(&app.store, org, run)
        .await
        .map_err(|e| Error::Internal(e.to_string()))
}

/// Compiles the pipeline and checks that its vars evaluate for the event, on
/// a blocking thread: compiling is CPU work, and the CEL checker runs wasm
/// that can't run on a tokio thread at all (ADR-0010).
async fn compile(src: String, event: ir::Event) -> Result<(ir::Pipeline, ir::Event), Error> {
    thread_local! {
        // Loading the checker's wasm module is the slow part; keep one per
        // blocking thread (it isn't thread-safe).
        static CHECKER: RefCell<Option<kiln_cel::Checker>> = const { RefCell::new(None) };
    }
    tokio::task::spawn_blocking(move || {
        CHECKER.with_borrow_mut(|slot| {
            if slot.is_none() {
                *slot = Some(
                    kiln_cel::Checker::new(kiln_proto::DESCRIPTOR_SET)
                        .map_err(|e| Error::Internal(format!("CEL checker: {e}")))?,
                );
            }
            let checker = slot.as_mut().expect("just set");
            let pipeline = kiln_pipeline::compile(PIPELINE_FILE, &src, checker)
                .map_err(|d| Error::Pipeline(d.to_string()))?;
            pipeline
                .eval_vars(&event)
                .map_err(|e| Error::Pipeline(format!("{PIPELINE_FILE}: vars: {e}")))?;
            Ok((pipeline.ir, event))
        })
    })
    .await
    .map_err(|e| Error::Internal(format!("compiling: {e}")))?
}

/// "owner/name" from a repository URL's path, without `.git`.
fn full_name(repo_url: &str) -> String {
    let path = url::Url::parse(repo_url)
        .map(|u| u.path().to_string())
        .unwrap_or_default();
    let path = path.trim_matches('/');
    path.strip_suffix(".git").unwrap_or(path).to_string()
}

/// A project name from a repository's "owner/name": the last segment, with
/// characters that can't appear in API paths replaced by `-`.
fn project_name(full_name: &str) -> String {
    let last = full_name.rsplit('/').next().unwrap_or_default();
    let name: String = last
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '-'
            }
        })
        .take(100)
        .collect();
    let name = name.trim_start_matches(['.', '-']).to_string();
    if kiln_api::is_valid_name(&name) {
        name
    } else {
        "project".into()
    }
}

/// The runner capabilities a job needs: `dind` for `docker: true`.
pub(crate) fn job_capabilities(job: &ir::Job) -> Vec<String> {
    let mut caps = Vec::new();
    if job.docker {
        caps.push(kiln_api::CAPABILITY_DIND.to_string());
    }
    caps
}

#[cfg(test)]
mod tests {
    #[test]
    fn full_names() {
        assert_eq!(
            super::full_name("https://github.com/acme/app.git"),
            "acme/app"
        );
        assert_eq!(super::full_name("https://git.test/a/b/c/"), "a/b/c");
        assert_eq!(super::full_name("file:///tmp/x/repo"), "tmp/x/repo");
    }

    #[test]
    fn project_names_fit_in_paths() {
        assert_eq!(super::project_name("acme/app"), "app");
        assert_eq!(super::project_name("acme/my app+x"), "my-app-x");
        assert_eq!(super::project_name("acme/.hidden"), "hidden");
        assert_eq!(super::project_name(""), "project");
        assert_eq!(super::project_name("a/ü"), "project");
    }
}
