//! Commands that talk to a Kiln server: `kiln trigger`. They need the
//! server's URL (`--server` or `KILN_SERVER`) and the admin token
//! (`KILN_TOKEN`; never a flag, so it doesn't show up in `ps`).

use std::process::ExitCode;
use std::sync::Arc;

use clap::Args;
use connectrpc::client::{ClientConfig, HttpClient};
use kiln_proto::connect::kiln::v1::RunServiceClient;
use kiln_proto::kiln::v1::{Run, TriggerRunRequest};

use crate::Result;

/// Where the server is.
#[derive(Args)]
pub(crate) struct ServerArgs {
    /// Kiln server URL
    #[arg(long, env = "KILN_SERVER", default_value = "http://localhost:8080")]
    server: String,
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
    let client = runs_client(&args.server)?;
    let run = block_on(async {
        client
            .trigger_run(TriggerRunRequest {
                repo_url: args.repo.clone(),
                sha: args.sha.clone(),
                r#ref: args.git_ref.clone(),
                ..Default::default()
            })
            .await
    })?
    .map_err(call_error)?
    .into_owned()
    .run
    .into_option()
    .ok_or("the server returned no run")?;
    print!("{}", show_run(&run));
    Ok(ExitCode::SUCCESS)
}

/// A run and its jobs, for people.
fn show_run(run: &Run) -> String {
    let short = &run.sha[..run.sha.len().min(12)];
    let mut out = format!(
        "run {} #{} {}: {} at {} ({})\n  id {}\n",
        run.project, run.number, run.status, run.r#ref, short, run.trigger, run.id
    );
    let width = run.jobs.iter().map(|j| j.name.len()).max().unwrap_or(0);
    for j in &run.jobs {
        let line = format!("  {:width$}  {:9} {}", j.name, j.status, j.reason);
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out
}

fn runs_client(args: &ServerArgs) -> Result<RunServiceClient<HttpClient>> {
    let token = std::env::var("KILN_TOKEN")
        .ok()
        .filter(|t| !t.is_empty())
        .ok_or("set KILN_TOKEN to the server's admin token")?;
    let url = args.server.trim_end_matches('/');
    let uri = url.parse().map_err(|e| format!("--server {url}: {e}"))?;
    let http = if url.starts_with("https://") {
        let roots =
            rustls::RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let tls = rustls::ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()?
        .with_root_certificates(roots)
        .with_no_client_auth();
        HttpClient::with_tls(Arc::new(tls))
    } else if url.starts_with("http://") {
        HttpClient::plaintext()
    } else {
        return Err(format!("--server {url}: want an http:// or https:// URL").into());
    };
    let config =
        ClientConfig::new(uri).with_default_header("authorization", format!("Bearer {token}"));
    Ok(RunServiceClient::new(http, config))
}

/// Runs a future on a current-thread runtime: client commands make a few
/// calls and exit, so the rest of the CLI stays synchronous.
fn block_on<F: Future>(f: F) -> Result<F::Output> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    Ok(rt.block_on(f))
}

fn call_error(e: connectrpc::ConnectError) -> Box<dyn std::error::Error> {
    let msg = e.message.clone().unwrap_or_default();
    format!("{:?}: {msg}", e.code).into()
}

#[cfg(test)]
mod tests {
    use kiln_proto::kiln::v1::RunJob;

    use super::*;

    #[test]
    fn shows_runs() {
        let job = |name: &str, status: &str, reason: &str| RunJob {
            name: name.into(),
            status: status.into(),
            reason: reason.into(),
            ..Default::default()
        };
        let run = Run {
            id: "0193".into(),
            project: "app".into(),
            number: 7,
            status: "queued".into(),
            trigger: "manual".into(),
            sha: "0123456789abcdef0123".into(),
            r#ref: "refs/heads/main".into(),
            jobs: vec![
                job("build", "queued", ""),
                job("docs", "skipped", "if: false is false"),
            ],
            ..Default::default()
        };
        assert_eq!(
            show_run(&run),
            "run app #7 queued: refs/heads/main at 0123456789ab (manual)\n  id 0193\n  build  queued\n  docs   skipped   if: false is false\n"
        );
    }
}
