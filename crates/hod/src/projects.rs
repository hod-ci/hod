//! `hod project`: add a repository as a project before its first run, so
//! its secrets can be stored first, and list an org's projects
//! (design/connect-repository.md, section 3).

use std::io::IsTerminal;
use std::process::ExitCode;

use clap::{Args, Subcommand};
use hod_api::{CreateProject, CreatedProject, Project, ProjectList};

use crate::Result;
use crate::api::{Api, Refused, ServerArgs};
use crate::output::{OutputArg, table};

/// `hod project`.
#[derive(Subcommand)]
pub(crate) enum ProjectsCmd {
    /// Add a repository as a project, before its first run
    #[command(after_help = "Examples:
  hod project add https://github.com/acme/app
  hod project add https://forge.example.com/acme/site --public

A repository that is a project already gets that project back. On GitHub,
the server's GitHub App must be able to see the repository: if it can't,
the command prints the page where it is added to the App.")]
    Add(AddArgs),
    /// List the org's projects
    List(ListArgs),
}

/// `hod project add`.
#[derive(Args)]
pub(crate) struct AddArgs {
    /// The repository's URL, such as https://github.com/acme/app
    repo_url: String,
    /// Anyone, signed in or not, may read its runs, logs and files (only for
    /// a new project)
    #[arg(long)]
    public: bool,
    #[command(flatten)]
    output: OutputArg,
}

/// `hod project list`.
#[derive(Args)]
pub(crate) struct ListArgs {
    #[command(flatten)]
    output: OutputArg,
}

/// Runs `hod project`.
pub(crate) fn run(cmd: ProjectsCmd, server: &ServerArgs) -> Result<ExitCode> {
    let api = Api::new(server)?;
    let org = api.org()?;
    match cmd {
        ProjectsCmd::Add(a) => add(&api, &org, a),
        ProjectsCmd::List(a) => {
            let list: ProjectList = api.send(api.get(&format!("/orgs/{org}/projects")))?;
            a.output.print(&list, || show_list(&list.projects))?;
            Ok(ExitCode::SUCCESS)
        }
    }
}

fn add(api: &Api, org: &str, a: AddArgs) -> Result<ExitCode> {
    let req = api
        .post(&format!("/orgs/{}/projects", hod_api::path_segment(org)))
        .json(&CreateProject {
            repo_url: a.repo_url.clone(),
            public: a.public,
        });
    let added: CreatedProject = match api.send(req) {
        Ok(added) => added,
        Err(e) => {
            let install = e
                .downcast_ref::<Refused>()
                .and_then(|r| r.problem.as_ref())
                .filter(|p| p.code.as_deref() == Some("not_installed"))
                .and_then(|p| p.install_url.clone());
            let Some(url) = install else {
                return Err(e);
            };
            eprint!("{}", not_installed(&a.repo_url, &url));
            if std::io::stderr().is_terminal() {
                crate::github::open_browser(&url);
            }
            return Ok(ExitCode::FAILURE);
        }
    };
    a.output.print(&added, || {
        let page = format!(
            "{}/{}/{}",
            api.server_url(),
            hod_api::path_segment(org),
            hod_api::path_segment(&added.project.name)
        );
        shown(&added, &page)
    })?;
    if a.public && !added.created && !added.project.public {
        eprintln!(
            "warning: project {} exists already and stays private: --public applies only to a new project",
            added.project.name
        );
    }
    Ok(ExitCode::SUCCESS)
}

/// What to do when the GitHub App can't see the repository.
fn not_installed(repo_url: &str, install_url: &str) -> String {
    let name = hod_api::RepoUrl::parse(repo_url)
        .map(|u| u.path)
        .filter(|p| !p.is_empty())
        .unwrap_or(repo_url);
    format!(
        "The Hod GitHub App can't see {name}. Add it to the App's repositories:\n  \
         {install_url}\nThen run this command again.\n"
    )
}

/// The project and what is left to do: the GitHub App or a webhook, where
/// the server says one is missing, then its secrets and its pipeline file.
fn shown(added: &CreatedProject, page: &str) -> String {
    let p = &added.project;
    let mut out = if added.created {
        format!("Created project {}: {page}\n", p.name)
    } else {
        format!("Project {} exists already: {page}\n", p.name)
    };
    let secrets = format!("hod secret set NAME --project {}", p.name);
    let forge = p.forge.as_ref().map(|f| (f.kind.as_str(), f.repo.as_str()));
    match (forge, &added.install_url, &added.webhook_url) {
        (Some((_, repo)), Some(install), _) => out.push_str(&format!(
            "Next: install the Hod GitHub App on {repo}: Hod can read it, but its pushes start \
             no runs until then:\n  {install}\n\
             Then store its secrets ({secrets}) and push .hod/pipeline.yaml.\n"
        )),
        (Some((kind, repo)), None, Some(webhook)) => {
            let (forge, events, secret) = if kind == "forgejo" {
                (
                    "Forgejo",
                    "push, pull request",
                    "HOD_FORGEJO_WEBHOOK_SECRET from the server's config",
                )
            } else {
                (
                    "GitLab",
                    "push, tag push, merge request",
                    "HOD_GITLAB_SIGNING_TOKEN (or HOD_GITLAB_WEBHOOK_SECRET) from the server's config",
                )
            };
            out.push_str(&format!(
                "Next: add a webhook to {repo} on {forge}:\n  \
                 URL     {webhook}\n  Events  {events}\n  Secret  {secret}\n\
                 Then store its secrets ({secrets}) and push .hod/pipeline.yaml.\n"
            ));
        }
        (Some(_), None, None) => out.push_str(&format!(
            "Next: store its secrets ({secrets}), then push .hod/pipeline.yaml.\n"
        )),
        // On no forge, nothing sends webhooks: runs start by hand.
        (None, ..) => out.push_str(&format!(
            "Next: store its secrets ({secrets}), then start a run: hod run trigger --repo {}\n",
            p.repo_url
        )),
    }
    out
}

fn show_list(projects: &[Project]) -> String {
    if projects.is_empty() {
        return "no projects: add one with hod project add <repo-url>\n".into();
    }
    let rows: Vec<[String; 4]> = projects
        .iter()
        .map(|p| {
            [
                p.name.clone(),
                p.forge
                    .as_ref()
                    .map_or_else(|| p.repo_url.clone(), |f| format!("{} {}", f.kind, f.repo)),
                p.default_branch.clone(),
                if p.public { "public" } else { "private" }.into(),
            ]
        })
        .collect();
    table(["PROJECT", "REPOSITORY", "BRANCH", "VISIBILITY"], &rows)
}

#[cfg(test)]
mod tests;
