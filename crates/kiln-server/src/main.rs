//! `kiln-server`: the Kiln control plane (ARCHITECTURE.md).

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use clap::{Parser, Subcommand};
use kiln_server::{App, Config, VERSION};
use tracing_subscriber::EnvFilter;

#[derive(Parser)]
#[command(name = "kiln-server", version = VERSION, about = "The Kiln server")]
struct Args {
    /// TOML configuration file; environment variables override it
    #[arg(short, long, value_name = "FILE", env = "KILN_CONFIG")]
    config: Option<PathBuf>,
    #[command(subcommand)]
    command: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Print the REST API's OpenAPI document (committed as api/openapi.json)
    Openapi,
}

fn main() -> ExitCode {
    let args = Args::parse();
    if let Some(Cmd::Openapi) = args.command {
        print!("{}", kiln_server::api::openapi_json());
        return ExitCode::SUCCESS;
    }
    init_tracing();
    let config = match Config::load(args.config.as_deref(), |k| std::env::var(k).ok()) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("kiln-server: {e}");
            return ExitCode::FAILURE;
        }
    };
    let runtime = tokio::runtime::Runtime::new().expect("starting the tokio runtime");
    match runtime.block_on(run(config)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            tracing::error!(error = %e, "kiln-server stopped");
            ExitCode::FAILURE
        }
    }
}

async fn run(config: Config) -> Result<(), kiln_server::Error> {
    let app = Arc::new(App::start(&config).await?);
    let listener = tokio::net::TcpListener::bind(config.listen).await?;
    kiln_server::serve(app, listener, shutdown_signal()).await?;
    tracing::info!("kiln-server stopped");
    Ok(())
}

/// `RUST_LOG` filters (default `info`); `KILN_LOG_FORMAT=json` logs JSON.
fn init_tracing() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let fmt = tracing_subscriber::fmt().with_env_filter(filter);
    if std::env::var("KILN_LOG_FORMAT").is_ok_and(|f| f == "json") {
        fmt.json().init();
    } else {
        fmt.init();
    }
}

/// Completes on Ctrl-C or SIGTERM.
async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let term = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut s) => {
                s.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! {
        () = ctrl_c => {},
        () = term => {},
    }
    tracing::info!("shutting down");
}
