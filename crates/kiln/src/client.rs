//! Commands that talk to a Kiln server's REST API (docs/design/rest-api.md):
//! `kiln trigger`. They need the server's URL (`--server` or `KILN_SERVER`)
//! and the admin token (`KILN_TOKEN`; never a flag, so it doesn't show up in
//! `ps`).

use std::process::ExitCode;
use std::time::Duration;

use clap::Args;
use kiln_api::{PREFIX, Problem, Run, ServerInfo, TriggerRun};
use reqwest::blocking::{Client, RequestBuilder, Response};

use crate::Result;

/// Where the server is, and which org to use.
#[derive(Args)]
pub(crate) struct ServerArgs {
    /// Kiln server URL
    #[arg(long, env = "KILN_SERVER", default_value = "http://localhost:8080")]
    server: String,
    /// Org [default: the server's org]
    #[arg(long, env = "KILN_ORG")]
    org: Option<String>,
}

/// `kiln trigger`.
#[derive(Args)]
pub(crate) struct TriggerArgs {
    #[command(flatten)]
    server: ServerArgs,
    /// Repository URL, for example https://github.com/acme/app
    #[arg(long)]
    repo: String,
    /// Full commit SHA to build
    #[arg(long)]
    sha: String,
    /// Branch or tag the run is for (main, refs/tags/v1.0) [default: the
    /// repository's default branch]
    #[arg(long = "ref", value_name = "REF", default_value = "")]
    git_ref: String,
}

/// Starts a manual run and prints it.
pub(crate) fn trigger(args: TriggerArgs) -> Result<ExitCode> {
    let api = Api::new(&args.server)?;
    let org = api.org(&args.server)?;
    let run: Run = api.send(api.post(&format!("/orgs/{org}/runs")).json(&TriggerRun {
        repo_url: args.repo,
        sha: args.sha,
        git_ref: args.git_ref,
    }))?;
    print!("{}", show_run(&run));
    Ok(ExitCode::SUCCESS)
}

/// A run and its jobs, for people.
fn show_run(run: &Run) -> String {
    let short = &run.sha[..run.sha.len().min(12)];
    let mut out = format!(
        "run {} #{} {}: {} at {} ({})\n  id {}\n",
        run.project, run.number, run.status, run.git_ref, short, run.trigger, run.id
    );
    let width = run.jobs.iter().map(|j| j.name.len()).max().unwrap_or(0);
    for j in &run.jobs {
        let line = format!("  {:width$}  {:9} {}", j.name, j.status.as_str(), j.reason);
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out
}

/// A client for the server's REST API.
struct Api {
    http: Client,
    base: String,
    token: String,
}

impl Api {
    fn new(args: &ServerArgs) -> Result<Api> {
        let token = std::env::var("KILN_TOKEN")
            .ok()
            .filter(|t| !t.is_empty())
            .ok_or("set KILN_TOKEN to the server's admin token")?;
        let server = args.server.trim_end_matches('/');
        if !(server.starts_with("http://") || server.starts_with("https://")) {
            return Err(format!("--server {server}: want an http:// or https:// URL").into());
        }
        let http = Client::builder()
            .user_agent(concat!("kiln/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(Duration::from_secs(10))
            // Triggering fetches the repository, which can take a while.
            .timeout(Duration::from_secs(120))
            .build()?;
        Ok(Api {
            http,
            base: format!("{server}{PREFIX}"),
            token,
        })
    }

    /// The org from the flags, or else the server's.
    fn org(&self, args: &ServerArgs) -> Result<String> {
        match &args.org {
            Some(o) if !o.is_empty() => Ok(o.clone()),
            _ => Ok(self.send::<ServerInfo>(self.get("/server"))?.org),
        }
    }

    fn get(&self, path: &str) -> RequestBuilder {
        self.http
            .get(format!("{}{path}", self.base))
            .bearer_auth(&self.token)
    }

    fn post(&self, path: &str) -> RequestBuilder {
        self.http
            .post(format!("{}{path}", self.base))
            .bearer_auth(&self.token)
    }

    /// Sends a request and reads a JSON response, or the server's problem
    /// details as the error.
    fn send<T: serde::de::DeserializeOwned>(&self, req: RequestBuilder) -> Result<T> {
        let resp = req.send().map_err(|e| format!("{}: {e}", self.base))?;
        if resp.status().is_success() {
            return Ok(resp.json()?);
        }
        Err(error(resp).into())
    }
}

/// A failed response as a message: the problem's detail when the server sent
/// one.
fn error(resp: Response) -> String {
    let status = resp.status();
    let text = resp.text().unwrap_or_default();
    match serde_json::from_str::<Problem>(&text) {
        Ok(p) => format!("{} ({}): {}", p.title, p.status, p.detail),
        Err(_) => format!("{status}: {}", text.trim()),
    }
}

#[cfg(test)]
mod tests {
    use kiln_api::{Job, JobStatus, RunStatus};

    use super::*;

    #[test]
    fn shows_runs() {
        let job = |name: &str, status: JobStatus, reason: &str| Job {
            id: String::new(),
            name: name.into(),
            needs: vec![],
            status,
            reason: reason.into(),
            attempt: 0,
            queued_at: None,
            started_at: None,
            finished_at: None,
        };
        let run = Run {
            id: "0193".into(),
            org: "default".into(),
            project: "app".into(),
            number: 7,
            repo_url: String::new(),
            status: RunStatus::Queued,
            trigger: "manual".into(),
            sha: "0123456789abcdef0123".into(),
            git_ref: "refs/heads/main".into(),
            created_at: time::OffsetDateTime::UNIX_EPOCH,
            started_at: None,
            finished_at: None,
            jobs: vec![
                job("build", JobStatus::Queued, ""),
                job("docs", JobStatus::Skipped, "if: false is false"),
            ],
        };
        assert_eq!(
            show_run(&run),
            "run app #7 queued: refs/heads/main at 0123456789ab (manual)\n  id 0193\n  build  queued\n  docs   skipped   if: false is false\n"
        );
    }
}
