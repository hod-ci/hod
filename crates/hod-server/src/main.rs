//! `hod-server`: the Hod control plane (ARCHITECTURE.md).

use hod_api::Chain;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use clap::{Parser, Subcommand};
use hod_server::{App, Config, VERSION};
use secrecy::ExposeSecret;
use tracing_subscriber::EnvFilter;

#[derive(Parser)]
#[command(name = "hod-server", version = VERSION, about = "The Hod server")]
struct Args {
    /// TOML configuration file; environment variables override it
    #[arg(short, long, value_name = "FILE", env = "HOD_CONFIG")]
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
        after_help = "Point HOD_SECRETS_KEY_FILE (or secrets.key_file) at it. Back it up \
apart from the database: without it, stored secrets can't be read.

To rotate: make the new key secrets.key_file, list the old one in
secrets.old_key_files (HOD_SECRETS_OLD_KEY_FILES), restart every server,
then run hod-server rotate-key."
    )]
    GenerateKey {
        /// Where to write the key; an existing file is never replaced
        file: PathBuf,
    },
    /// Rewrap the data keys of every stored secret and OIDC signing key with
    /// the current key (secrets.key_file), so old keys can be removed
    RotateKey,
    /// The OIDC issuer that signs steps' identity tokens
    #[command(subcommand)]
    Oidc(OidcCmd),
}

#[derive(Subcommand)]
enum OidcCmd {
    /// Add the next signing key: published now, signing in 24 hours, when
    /// the current key starts to retire
    #[command(
        after_help = "Clouds and Vault that fetch the JWKS from the issuer pick the new key up by themselves. Keys uploaded to GCP (--jwk-json-path) or pasted into Vault (jwt_validation_pubkeys), and files hosted with `hod-server oidc export`, must be updated before it signs: the new JWKS is printed."
    )]
    RotateKey {
        /// For a leaked key: the new key signs at once and every other key
        /// leaves the JWKS now, so tokens they signed stop verifying
        #[arg(long)]
        now: bool,
    },
    /// Write the org's discovery document and JWKS under DIR, to host where
    /// clouds can reach them; set oidc.issuer_url to where they are served
    #[command(
        after_help = "Writes DIR/oidc/<org ID>/.well-known/openid-configuration and DIR/oidc/<org ID>/jwks. Export again after every key rotation."
    )]
    Export {
        /// The directory to write into
        dir: PathBuf,
    },
}

fn main() -> ExitCode {
    let args = Args::parse();
    match &args.command {
        Some(Cmd::Openapi) => {
            print!("{}", hod_server::api::openapi_json());
            return ExitCode::SUCCESS;
        }
        Some(Cmd::GenerateKey { file }) => {
            return match hod_server::secrets::keyfile::generate(file) {
                Ok(id) => {
                    println!("wrote key {id} to {}", file.display());
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("hod-server: {e}");
                    ExitCode::FAILURE
                }
            };
        }
        Some(Cmd::RotateKey | Cmd::Oidc(_)) | None => {}
    }
    // The server holds keys and secrets in memory: no core dumps, and no
    // ptrace or /proc/<pid>/mem for other processes of the same user.
    if let Err(e) = hod_server::secrets::disable_core_dumps() {
        eprintln!("hod-server: disabling core dumps: {e}");
        return ExitCode::FAILURE;
    }
    init_tracing();
    let config = match Config::load(args.config.as_deref(), |k| std::env::var(k).ok()) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("hod-server: {e}");
            return ExitCode::FAILURE;
        }
    };
    let runtime = tokio::runtime::Runtime::new().expect("starting the tokio runtime");
    match args.command {
        Some(Cmd::RotateKey) => return runtime.block_on(rotate_key(config)),
        Some(Cmd::Oidc(cmd)) => return runtime.block_on(oidc(config, cmd)),
        _ => {}
    }
    match runtime.block_on(run(config)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            tracing::error!(error = %Chain(&*e), "hod-server stopped");
            ExitCode::FAILURE
        }
    }
}

async fn run(config: Config) -> Result<(), hod_server::Error> {
    tracing::info!(
        version = VERSION,
        license = "AGPL-3.0-only",
        source = %hod_server::source_url(),
        "starting hod-server"
    );
    let app = Arc::new(App::start(&config).await?);
    if let Some(g) = &config.github {
        seed_default_rule(&app, g).await;
    }
    let listener = tokio::net::TcpListener::bind(config.listen).await?;
    hod_server::serve(app, listener, shutdown_signal()).await?;
    tracing::info!("hod-server stopped");
    Ok(())
}

/// `hod-server rotate-key`: rewraps data keys with the primary key and
/// says what is left.
async fn rotate_key(config: Config) -> ExitCode {
    let result = async {
        let keys = hod_server::secrets::load(&config)?.ok_or(
            "no key to rotate to: set HOD_SECRETS_KEY_FILE (or secrets.key_file) to the new key",
        )?;
        let store =
            hod_store::Store::connect_with(config.database_url.expose_secret(), &config.database)
                .await
                .map_err(|e| format!("connecting to Postgres: {e}"))?;
        store.migrate().await?;
        let report = hod_server::secrets::rotate::rotate(&store, &keys).await?;
        Ok::<_, hod_server::Error>((keys, report))
    }
    .await;
    let (keys, report) = match result {
        Ok(r) => r,
        Err(e) => {
            eprintln!("hod-server: {}", hod_api::Chain(&*e));
            return ExitCode::FAILURE;
        }
    };
    println!(
        "rewrapped {} secrets and OIDC signing keys with key {}",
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
        println!(
            "{} secrets and OIDC signing keys are still wrapped by other keys",
            report.left
        );
    }
    if report.failed.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// `hod-server oidc ...`: works on the database directly, like
/// rotate-key, so any server's configuration will do.
async fn oidc(config: Config, cmd: OidcCmd) -> ExitCode {
    let result = async {
        let keys = hod_server::secrets::load(&config)?.ok_or(
            "no OIDC issuer without a secrets key: set HOD_SECRETS_KEY_FILE (or \
             secrets.key_file)",
        )?;
        let store =
            hod_store::Store::connect_with(config.database_url.expose_secret(), &config.database)
                .await
                .map_err(|e| format!("connecting to Postgres: {e}"))?;
        store.migrate().await?;
        let org = store.ensure_org(&config.org).await?;
        let issuer = hod_server::oidc::Issuer::new(&config.oidc_issuer_url, keys, store);
        match cmd {
            OidcCmd::RotateKey { now } => {
                issuer.ensure_key().await?;
                let kid = issuer.rotate(now).await?;
                if now {
                    println!("key {kid} signs now; every other key has left the JWKS");
                } else {
                    println!(
                        "key {kid} is published now and signs in {} hours",
                        hod_server::oidc::ACTIVATE_IN.as_secs() / 3600
                    );
                }
                println!(
                    "update keys uploaded to GCP or pasted into Vault, and files from \
                     `hod-server oidc export`, before then. The JWKS:"
                );
                println!("{}", serde_json::to_string_pretty(&issuer.jwks().await?)?);
            }
            OidcCmd::Export { dir } => {
                issuer.ensure_key().await?;
                let root = dir.join("oidc").join(org.to_string());
                let well_known = root.join(".well-known");
                std::fs::create_dir_all(&well_known)?;
                std::fs::write(
                    well_known.join("openid-configuration"),
                    serde_json::to_string_pretty(&issuer.discovery(org))?,
                )?;
                std::fs::write(
                    root.join("jwks"),
                    serde_json::to_string_pretty(&issuer.jwks().await?)?,
                )?;
                println!(
                    "wrote {} for issuer {}; serve both as application/json",
                    root.display(),
                    issuer.url(org)
                );
            }
        }
        Ok::<_, hod_server::Error>(())
    }
    .await;
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("hod-server: {}", hod_api::Chain(&*e));
            ExitCode::FAILURE
        }
    }
}

/// `RUST_LOG` filters (default `info`); `HOD_LOG_FORMAT=json` logs JSON.
fn init_tracing() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let fmt = tracing_subscriber::fmt().with_env_filter(filter);
    if std::env::var("HOD_LOG_FORMAT").is_ok_and(|f| f == "json") {
        fmt.json().init();
    } else {
        fmt.init();
    }
}

/// Seeds the org with the default role rule from the GitHub App's owner
/// (design/auth.md, section 5), if it has never had a rule. GitHub being
/// slow or down doesn't stop the server: it tries again at the next start.
async fn seed_default_rule(app: &App, github: &hod_forge::GitHubApp) {
    let seeded = async {
        let github = hod_forge::GitHub::new(github)?;
        hod_server::auth::default_rule::seed(app, &github).await
    };
    let failed = match tokio::time::timeout(std::time::Duration::from_secs(10), seeded).await {
        Ok(Ok(_)) => return,
        Ok(Err(e)) => e.to_string(),
        Err(_) => "GitHub didn't answer in 10 seconds".to_string(),
    };
    tracing::warn!(
        error = %failed,
        "the default role rule from GitHub wasn't set; the next start tries again"
    );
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
