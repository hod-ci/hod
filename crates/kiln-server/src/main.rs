//! `kiln-server`: the Kiln control plane (ARCHITECTURE.md).

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use clap::{Parser, Subcommand};
use kiln_server::{App, Config, VERSION};
use secrecy::ExposeSecret;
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
    /// Write a new key for stored secrets to FILE, readable by you only
    #[command(
        after_help = "Point KILN_SECRETS_KEY_FILE (or secrets.key_file) at it. Back it up \
apart from the database: without it, stored secrets can't be read.

To rotate: make the new key secrets.key_file, list the old one in
secrets.old_key_files (KILN_SECRETS_OLD_KEY_FILES), restart every server,
then run kiln-server rotate-key."
    )]
    GenerateKey {
        /// Where to write the key; an existing file is never replaced
        file: PathBuf,
    },
    /// Rewrap every stored secret's data key with the current key
    /// (secrets.key_file), so old keys can be removed
    RotateKey,
}

fn main() -> ExitCode {
    let args = Args::parse();
    match &args.command {
        Some(Cmd::Openapi) => {
            print!("{}", kiln_server::api::openapi_json());
            return ExitCode::SUCCESS;
        }
        Some(Cmd::GenerateKey { file }) => {
            return match kiln_server::secrets::keyfile::generate(file) {
                Ok(id) => {
                    println!("wrote key {id} to {}", file.display());
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("kiln-server: {e}");
                    ExitCode::FAILURE
                }
            };
        }
        Some(Cmd::RotateKey) | None => {}
    }
    // The server holds keys and secrets in memory: no core dumps, and no
    // ptrace or /proc/<pid>/mem for other processes of the same user.
    if let Err(e) = kiln_server::secrets::disable_core_dumps() {
        eprintln!("kiln-server: disabling core dumps: {e}");
        return ExitCode::FAILURE;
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
    if let Some(Cmd::RotateKey) = args.command {
        return runtime.block_on(rotate_key(config));
    }
    match runtime.block_on(run(config)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            tracing::error!(error = %e, "kiln-server stopped");
            ExitCode::FAILURE
        }
    }
}

async fn run(config: Config) -> Result<(), kiln_server::Error> {
    tracing::info!(
        version = VERSION,
        license = "AGPL-3.0-only",
        source = %kiln_server::source_url(),
        "starting kiln-server"
    );
    let app = Arc::new(App::start(&config).await?);
    let listener = tokio::net::TcpListener::bind(config.listen).await?;
    kiln_server::serve(app, listener, shutdown_signal()).await?;
    tracing::info!("kiln-server stopped");
    Ok(())
}

/// `kiln-server rotate-key`: rewraps data keys with the primary key and
/// says what is left.
async fn rotate_key(config: Config) -> ExitCode {
    let result = async {
        let keys = kiln_server::secrets::load(&config)?.ok_or(
            "no key to rotate to: set KILN_SECRETS_KEY_FILE (or secrets.key_file) to the new key",
        )?;
        let store =
            kiln_store::Store::connect_with(config.database_url.expose_secret(), &config.database)
                .await
                .map_err(|e| format!("connecting to Postgres: {e}"))?;
        store.migrate().await?;
        let report = kiln_server::secrets::rotate::rotate(&store, &keys).await?;
        Ok::<_, kiln_server::Error>((keys, report))
    }
    .await;
    let (keys, report) = match result {
        Ok(r) => r,
        Err(e) => {
            eprintln!("kiln-server: {e}");
            return ExitCode::FAILURE;
        }
    };
    println!(
        "rewrapped {} secrets with key {}",
        report.rewrapped,
        keys.primary_id()
    );
    if report.changed > 0 {
        println!(
            "{} changed meanwhile and were left as they are",
            report.changed
        );
    }
    for f in &report.failed {
        eprintln!("failed: {f}");
    }
    if report.left == 0 {
        if !keys.old_ids().is_empty() {
            println!(
                "no secret needs an old key any more: remove {} from secrets.old_key_files",
                keys.old_ids().join(", ")
            );
        }
    } else {
        println!("{} secrets are still wrapped by other keys", report.left);
    }
    if report.failed.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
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
