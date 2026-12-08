//! The Hod server (ARCHITECTURE.md, hod-server): it serves the REST API
//! (api.rs, design/rest-api.md), the runner protocol (runners.rs,
//! design/runner-protocol.md), blobs, the git proxy, log streams and
//! each org's OIDC issuer; it takes forge webhooks and posts statuses
//! (forges.rs), plans and advances runs (trigger.rs, advance.rs), admits
//! concurrency groups, fires schedules, and keeps secrets
//! (design/server-state.md).

use hod_api::Chain;
use std::future::Future;
use std::sync::Arc;

use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, Method, Request, StatusCode, Uri};
use axum::routing::get;
use hod_store::{OrgId, Store};
use secrecy::ExposeSecret;
use tokio::net::TcpListener;
use tower_http::trace::TraceLayer;

pub mod advance;
pub mod api;
pub mod auth;
pub mod blobs;
pub mod cache;
pub mod client_ip;
pub mod components;
pub mod concurrency;
pub mod config;
pub mod events;
pub mod forges;
pub mod git;
mod headers;
pub mod limits;
mod log_stream;
pub mod logs;
pub mod oidc;
pub mod rows;
mod rows_stream;
pub mod runner_downloads;
pub mod runners;
pub mod schedules;
pub mod secrets;
mod sse;
pub mod stream_gate;
#[cfg(feature = "testing")]
pub mod testing;
pub mod tls;
pub mod tokens;
pub mod trigger;
pub mod ui;

pub use config::Config;

/// Hod's version, from HOD_VERSION at build time.
pub const VERSION: &str = match option_env!("HOD_VERSION") {
    Some(v) => v,
    None => env!("CARGO_PKG_VERSION"),
};

/// Hod's source repository. The server is AGPL-3.0-only: if you modify it
/// and let people use it over a network, point this at the source of your
/// version, so `GET /api/v1/server` offers it to them (AGPL-3.0, section 13).
pub const SOURCE_REPOSITORY: &str = "https://github.com/hod-ci/hod";

/// Where the source of this server's version is: the release tag, the
/// commit of a `0.0.0-<commit>` build (.hod/pipeline.yaml), or `main`.
pub fn source_url() -> String {
    source_url_for(SOURCE_REPOSITORY, VERSION)
}

fn source_url_for(repository: &str, version: &str) -> String {
    match version.strip_prefix("0.0.0") {
        Some("") => format!("{repository}/tree/main"),
        Some(rest) => match rest.strip_prefix('-') {
            Some(commit) if !commit.is_empty() && commit.bytes().all(|b| b.is_ascii_hexdigit()) => {
                format!("{repository}/tree/{commit}")
            }
            _ => format!("{repository}/tree/main"),
        },
        None => format!("{repository}/tree/v{version}"),
    }
}

/// Locks `m`, carrying on past a panic that poisoned it: every mutex the
/// server holds guards plain state (maps, counters, instants) that a panic
/// can't leave half-changed in a way that matters more than stopping.
pub(crate) fn lock<T>(m: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// What every request handler shares.
pub struct App {
    /// The database.
    pub store: Store,
    /// The clock the server's deadlines run on: the store's
    /// ([`hod_store::Clock`]), which a test can move forward.
    pub clock: hod_store::Clock,
    /// The server's org.
    pub org: OrgId,
    /// The org's name.
    pub org_name: String,
    /// Admin token check.
    pub admin: auth::AdminAuth,
    /// How long web UI sessions last.
    pub sessions: hod_store::sessions::SessionLimits,
    /// Blob storage (ADR-0009).
    pub blobs: blobs::Blobs,
    /// Fetches pipelines from repositories.
    pub git: git::Git,
    /// What repository URLs org members supply may reach beyond public
    /// addresses: fetches of URLs not under a configured forge are guarded
    /// with it (design/public-exposure.md, section 7).
    pub egress: hod_egress::Policy,
    /// Timings of the runner protocol.
    pub runner: runners::RunnerSettings,
    /// Running jobs' logs.
    pub logs: logs::LogHub,
    /// Streams of changes to runs and jobs.
    pub events: events::EventHub,
    /// Ends open streams when access or a session changes.
    pub streams: stream_gate::StreamGate,
    /// Runners waiting for work.
    pub wake: runners::Wake,
    /// The webhook and status loops, waiting for work.
    pub forge_wake: forges::ForgeWake,
    /// Concurrency group admission, waiting for members to join or leave.
    pub groups_wake: tokio::sync::Notify,
    /// The schedule loops, waiting for changed schedules and new fires.
    pub schedules_wake: schedules::ScheduleWake,
    /// The forges that send webhooks and get commit statuses or check
    /// runs, at most one of each kind.
    pub forges: hod_forge::Forges,
    /// Timings of webhook processing and status sending.
    pub forge_settings: forges::ForgeSettings,
    /// The server's URL, for links in commit statuses. No trailing slash.
    pub public_url: String,
    /// HSTS's `max-age` when `public_url` is https; zero for none
    /// (design/public-exposure.md, section 6).
    pub hsts_max_age: std::time::Duration,
    /// Cache limits and timings.
    pub cache: cache::CacheSettings,
    /// The certificate and key to serve https with; plain http without.
    pub tls: Option<tls::TlsFiles>,
    /// The keys stored secrets are sealed with (ADR-0018); `None` when no
    /// key file is configured, and then no secret can be stored.
    pub secrets: Option<secrets::Keyring>,
    /// The OIDC issuer that signs steps' identity tokens (secrets.md,
    /// phase S6); `None` without a secrets key, which seals its keys.
    pub oidc: Option<oidc::Issuer>,
    /// The hod-runner builds the server hands out.
    pub runner_downloads: runner_downloads::RunnerDownloads,
    /// Fetching and verifying published components.
    pub components: components::Components,
    /// Cancelled when the server starts to stop: long-lived responses (log
    /// streams, runner long polls) end then, instead of holding the
    /// shutdown up.
    pub stopping: tokio_util::sync::CancellationToken,
    /// How long a stopping server waits for requests in flight.
    pub shutdown_timeout: std::time::Duration,
    /// The providers people sign in with (design/auth.md, section 5).
    pub sign_in: auth::SignIn,
    /// Which proxies to believe about the client's address
    /// (design/public-exposure.md, section 1).
    pub client_ip: Arc<client_ip::ClientIpConfig>,
    /// Connection and request limits (design/public-exposure.md, sections
    /// 2 and 3).
    pub limits: limits::Limits,
    /// Rate limits' counts (design/public-exposure.md, section 4).
    pub rates: Arc<limits::rate::Rates>,
    /// Open event, log and rows streams, and their caps.
    pub(crate) stream_caps: Arc<limits::streams::StreamCaps>,
}

impl App {
    /// Connects to the database in `config`, then starts as [`App::new`].
    pub async fn start(config: &Config) -> Result<App, Error> {
        let store = Store::connect_with(config.database_url.expose_secret(), &config.database)
            .await
            .map_err(|e| format!("connecting to Postgres: {e}"))?;
        App::new(store, config).await
    }

    /// Migrates the database and ensures the org.
    pub async fn new(store: Store, config: &Config) -> Result<App, Error> {
        store.migrate().await?;
        let org = store.ensure_org(&config.org).await?;
        tracing::info!(org = %config.org, org_id = %org, "org ready");
        let blobs = blobs::Blobs::open(
            &config.storage,
            &config.public_url,
            &store,
            &config.s3_options,
        )
        .await?;
        let hash = |t: &Option<secrecy::SecretString>| {
            t.as_ref().map(|t| runners::hash(t.expose_secret()))
        };
        let (protected, unprotected) = (
            hash(&config.runner_token),
            hash(&config.runner_token_unprotected),
        );
        let configured: Vec<hod_store::ConfiguredToken<'_>> = [
            (
                runners::DEFAULT_POOL,
                hod_store::RunnerTrust::Protected,
                &protected,
            ),
            (
                runners::UNPROTECTED_POOL,
                hod_store::RunnerTrust::Unprotected,
                &unprotected,
            ),
        ]
        .into_iter()
        .filter_map(|(pool, trust, hash)| {
            Some(hod_store::ConfiguredToken {
                pool,
                trust,
                token_hash: hash.as_deref()?,
            })
        })
        .collect();
        store.set_registration_tokens(org, &configured).await?;
        if protected.is_none() {
            tracing::warn!(
                "no HOD_RUNNER_TOKEN: protected runners can register only with tokens made through the API (a configured token from before is revoked)"
            );
        }
        if unprotected.is_none() {
            tracing::info!(
                "no HOD_RUNNER_TOKEN_UNPROTECTED: pull requests and other branches need unprotected runners registered with tokens made through the API"
            );
        }
        let policy = serde_json::to_string(&config.components)
            .map_err(|e| components::ComponentError(format!("component policy: {e}")))?;
        store.set_component_policy(org, &policy).await?;
        let components = components::Components::new(&config.component_registries)?;
        let mut forges = hod_forge::Forges::new();
        if let Some(f) = &config.forgejo {
            tracing::info!(url = %f.url, "Forgejo webhooks, commit statuses and clones on");
            forges.set(Arc::new(hod_forge::Forgejo::new(
                &f.url,
                f.token.expose_secret(),
                f.webhook_secret.expose_secret(),
            )));
        }
        if let Some(g) = &config.gitlab {
            let gitlab = hod_forge::GitLab::new(
                &g.url,
                g.token.expose_secret(),
                g.webhook_secret.as_ref().map(|s| s.expose_secret()),
                g.signing_token.as_ref().map(|s| s.expose_secret()),
            )?;
            tracing::info!(url = %g.url, "GitLab webhooks, commit statuses and clones on");
            if gitlab.token_only() {
                tracing::warn!(
                    "GitLab webhooks are checked only by their secret token, which GitLab no \
                     longer recommends: set HOD_GITLAB_SIGNING_TOKEN (GitLab 19.0 and later)"
                );
            }
            forges.set(Arc::new(gitlab));
        }
        if let Some(g) = &config.github {
            let github = hod_forge::GitHub::new(g)?;
            tracing::info!(url = %g.url, app = %g.app_id, "GitHub App webhooks, check runs and clones on");
            forges.set(Arc::new(github));
        }
        let keys = secrets::load(config)?;
        match &keys {
            Some(k) => tracing::info!(key = k.primary_id(), "stored secrets on"),
            None => tracing::info!("no HOD_SECRETS_KEY_FILE: secrets can't be stored"),
        }
        for warning in secrets::rotate::check_keys(&store, keys.as_ref()).await? {
            tracing::warn!("{warning}");
        }
        let oidc = match &keys {
            Some(k) => {
                let issuer = oidc::Issuer::new(&config.oidc_issuer_url, k.clone(), store.clone());
                if issuer.ensure_key().await? {
                    tracing::info!("made the first OIDC signing key");
                }
                tracing::info!(issuer = %issuer.url(org), "OIDC identity for steps on");
                Some(issuer)
            }
            None => {
                tracing::info!("no HOD_SECRETS_KEY_FILE: no OIDC identity for steps");
                None
            }
        };
        let dir = config.runner_downloads.clone();
        let runner_downloads =
            tokio::task::spawn_blocking(move || runner_downloads::RunnerDownloads::scan(&dir))
                .await??;
        match runner_downloads.builds() {
            [] => tracing::info!(
                dir = %config.runner_downloads.display(),
                "no hod-runner builds to hand out"
            ),
            builds => tracing::info!(
                targets = %builds.iter().map(|b| b.target.as_str()).collect::<Vec<_>>().join(","),
                "hod-runner downloads on"
            ),
        }
        let sign_in = auth::SignIn::new(config);
        let changed = store
            .reconcile_config_admins(&sign_in.config_admins())
            .await?;
        if changed > 0 {
            tracing::info!(
                changed,
                "server admins brought in line with [auth] server_admins"
            );
        }
        for p in sign_in.providers() {
            tracing::info!(provider = %p.name, kind = p.kind, "sign-in on");
        }
        tracing::info!("{}", config.client_ip.describe());
        if config.outbound_allow.is_empty() {
            tracing::info!(
                "repository URLs not on a configured forge may reach public addresses only"
            );
        } else {
            let allowed: Vec<String> = config.outbound_allow.entries().collect();
            tracing::info!(
                allowed = %allowed.join(", "),
                "repository URLs not on a configured forge may reach public addresses and these"
            );
        }
        let rates = Arc::new(limits::rate::Rates::new(config.limits.rate, store.clock()));
        Ok(App {
            client_ip: Arc::new(config.client_ip.clone()),
            sign_in,
            secrets: keys,
            oidc,
            clock: store.clock().clone(),
            store,
            org,
            org_name: config.org.clone(),
            admin: auth::AdminAuth::new(config.admin_token.expose_secret()),
            sessions: hod_store::sessions::SessionLimits::default(),
            blobs,
            git: git::Git::new(&config.git_protocols),
            egress: config.outbound_allow.clone(),
            runner: runners::RunnerSettings {
                job_timeout: config.job_timeout,
                max_job_timeout: config.max_job_timeout,
                runner_forget: config.runner_forget,
                job_files_limit: config.job_files_limit,
                log_limit: config.log_limit,
                ..Default::default()
            },
            logs: logs::LogHub::default(),
            events: events::EventHub::default(),
            streams: stream_gate::StreamGate::default(),
            wake: runners::Wake::default(),
            forge_wake: forges::ForgeWake::default(),
            groups_wake: tokio::sync::Notify::new(),
            schedules_wake: schedules::ScheduleWake::default(),
            forges,
            forge_settings: forges::ForgeSettings::default(),
            public_url: config.public_url.clone(),
            hsts_max_age: config.hsts_max_age,
            cache: cache::CacheSettings::from_config(config),
            tls: config.tls.clone(),
            runner_downloads,
            components,
            stopping: tokio_util::sync::CancellationToken::new(),
            shutdown_timeout: config.shutdown_timeout,
            stream_caps: limits::streams::StreamCaps::of(&config.limits),
            limits: config.limits.clone(),
            rates,
        })
    }
}

/// A startup error.
pub type Error = Box<dyn std::error::Error + Send + Sync>;

/// The HTTP routes: health checks, blobs, the git proxy, OIDC, the REST
/// API under `/api` (api.rs), the runner protocol's Connect service
/// (runners.rs), and the web UI for everything else (ui.rs).
pub fn router(app: Arc<App>) -> Router {
    use hod_runner_proto::connect::hod::runner::v1::RunnerServiceExt;
    let connect = Arc::new(runners::Runners(app.clone())).register(connectrpc::Router::new());
    let client_ip = app.client_ip.clone();
    let pools = Arc::new(limits::request::Pools::new(&app.limits));
    let rates_app = app.clone();
    let security = Arc::new(headers::Headers::new(&app.public_url, app.hsts_max_age));
    let runner_limits = connectrpc::Limits::default()
        .with_max_message_size(limits::RUNNER_MAX_MESSAGE)
        .with_max_request_body_size(limits::RUNNER_MAX_MESSAGE);
    Router::new()
        .route("/healthz", get(|| async { "ok" }))
        .route("/readyz", get(ready))
        .route("/blobs/{*key}", get(blobs::get).put(blobs::put))
        .merge(git::proxy::router())
        .merge(oidc::router())
        .merge(auth::router())
        .merge(api::router())
        // The runner protocol, by its service's path.
        .route_service(
            "/hod.runner.v1.RunnerService/{*method}",
            connect.into_axum_service().with_limits(runner_limits),
        )
        .with_state(app.clone())
        // The web UI gets every other path (ui.rs).
        .fallback(
            move |method: Method,
                  uri: Uri,
                  ip: Option<axum::Extension<client_ip::ClientIp>>,
                  headers: HeaderMap| {
                let app = app.clone();
                let ip = ip.map(|axum::Extension(client_ip::ClientIp(ip))| ip);
                async move {
                    ui::serve_app(&app, &ui::Assets::embedded(), &method, &uri, &headers, ip).await
                }
            },
        )
        // Requests in flight, deadlines and quiet bodies (limits/request.rs),
        // inside the trace span so rejections are logged with the address.
        .layer(axum::middleware::from_fn_with_state(
            pools,
            limits::request::layer,
        ))
        // Requests a minute per client (limits/rate.rs): outside the pools,
        // so a refused flood takes no slots, and inside the trace span.
        .layer(axum::middleware::from_fn_with_state(
            rates_app,
            limits::rate::layer,
        ))
        // Security headers (headers.rs): outside the limits, so their
        // refusals get them too.
        .layer(axum::middleware::from_fn_with_state(
            security,
            headers::layer,
        ))
        // Only the method, path and client's address are logged: query
        // strings carry blob URL signatures, and headers carry tokens.
        .layer(
            TraceLayer::new_for_http().make_span_with(|req: &Request<_>| {
                let ip = req
                    .extensions()
                    .get::<client_ip::ClientIp>()
                    .map(|c| tracing::field::display(c.0));
                tracing::info_span!(
                    "request",
                    method = %req.method(),
                    path = %req.uri().path(),
                    client_ip = ip,
                )
            }),
        )
        // Outermost, so the span above and every handler see the address.
        .layer(axum::middleware::from_fn_with_state(
            client_ip,
            client_ip::layer,
        ))
}

/// Listens for the database's announcements, for as long as the server
/// runs, on one connection: queued jobs wake long polls, pending
/// deliveries, changed statuses and concurrency groups wake their loops,
/// changed runs and new projects go to the event streams, and changed
/// access and ended sessions end open streams. When the connection drops, everyone is woken
/// to look again, and every stream ends: announcements were lost.
async fn listen(app: Arc<App>) {
    use hod_store::concurrency::GROUPS_CHANNEL;
    use hod_store::forges::{STATUSES_CHANNEL, WEBHOOKS_CHANNEL};
    use hod_store::runners::JOBS_CHANNEL;
    use hod_store::runs::{PROJECTS_CHANNEL, RUNS_CHANNEL, parse_project_change, parse_run_change};
    use hod_store::schedules::SCHEDULES_CHANNEL;
    use hod_store::users::{ACCESS_CHANNEL, AccessChange, parse_access_change};
    let wake_all = || {
        app.wake.wake(None);
        app.forge_wake.deliveries.notify_one();
        app.forge_wake.statuses.notify_one();
        app.groups_wake.notify_one();
        app.schedules_wake.tick.notify_one();
        app.schedules_wake.fires.notify_one();
        app.events.resync(None);
        app.streams.access_changed(None);
    };
    loop {
        let channels = [
            JOBS_CHANNEL,
            WEBHOOKS_CHANNEL,
            STATUSES_CHANNEL,
            GROUPS_CHANNEL,
            SCHEDULES_CHANNEL,
            RUNS_CHANNEL,
            PROJECTS_CHANNEL,
            ACCESS_CHANNEL,
        ];
        let mut listener = match app.store.listener(&channels).await {
            Ok(l) => l,
            Err(e) => {
                tracing::warn!(error = %Chain(&e), "listening for announcements; retrying");
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                continue;
            }
        };
        loop {
            match listener.recv().await {
                Ok(n) => match n.channel.as_str() {
                    JOBS_CHANNEL => app.wake.wake(n.payload.parse().ok()),
                    WEBHOOKS_CHANNEL => app.forge_wake.deliveries.notify_one(),
                    GROUPS_CHANNEL => app.groups_wake.notify_one(),
                    RUNS_CHANNEL => {
                        if let Some((org, run)) = parse_run_change(&n.payload) {
                            events::EventHub::changed(&app, org, run);
                        }
                    }
                    PROJECTS_CHANNEL => {
                        if let Some((org, name)) = parse_project_change(&n.payload) {
                            app.events.publish(org, events::Change::Project(name));
                        }
                    }
                    ACCESS_CHANNEL => match parse_access_change(&n.payload) {
                        Some(AccessChange::Org(org)) => app.streams.access_changed(Some(org)),
                        Some(AccessChange::Session(hash)) => app.streams.session_ended(&hash),
                        None => tracing::warn!(payload = %n.payload, "unknown access change"),
                    },
                    SCHEDULES_CHANNEL => {
                        app.schedules_wake.tick.notify_one();
                        app.schedules_wake.fires.notify_one();
                    }
                    _ => app.forge_wake.statuses.notify_one(),
                },
                Err(e) => {
                    tracing::warn!(error = %Chain(&e), "listening for announcements");
                    wake_all();
                    break;
                }
            }
        }
    }
}

/// The server's background tasks, by name. Each runs for as long as the
/// server does, so one that ends (a panic, or a return) is a bug: the
/// server stops, and its supervisor (Kubernetes, systemd, Compose)
/// starts it again. Every task resumes from the database. Dropping the
/// set aborts them.
#[derive(Default)]
struct Tasks {
    set: tokio::task::JoinSet<()>,
    names: std::collections::HashMap<tokio::task::Id, &'static str>,
}

impl Tasks {
    fn spawn(&mut self, name: &'static str, task: impl Future<Output = ()> + Send + 'static) {
        let id = self.set.spawn(task).id();
        self.names.insert(id, name);
    }

    /// Waits for a task to end, and says which and how; never returns
    /// while they all run.
    async fn ended(&mut self) -> String {
        let (id, how) = match self.set.join_next_with_id().await {
            Some(Ok((id, ()))) => (id, "returned".to_string()),
            Some(Err(e)) => {
                let id = e.id();
                let how = match e.try_into_panic() {
                    Ok(panic) => match panic
                        .downcast_ref::<&str>()
                        .map(|s| (*s).to_string())
                        .or_else(|| panic.downcast_ref::<String>().cloned())
                    {
                        Some(msg) => format!("panicked: {msg}"),
                        None => "panicked".to_string(),
                    },
                    Err(_) => "was cancelled".to_string(),
                };
                (id, how)
            }
            None => return std::future::pending().await,
        };
        let name = self.names.get(&id).copied().unwrap_or("unknown");
        format!("{name} {how}")
    }
}

async fn ready(State(app): State<Arc<App>>) -> (StatusCode, &'static str) {
    match app.store.ping().await {
        Ok(()) => (StatusCode::OK, "ok"),
        Err(e) => {
            tracing::warn!(error = %Chain(&e), "database not ready");
            (StatusCode::SERVICE_UNAVAILABLE, "database unavailable")
        }
    }
}

/// Serves `app` on `listener` until `shutdown` completes, then stops:
/// long-lived responses end at once ([`App::stopping`]), and other requests
/// in flight get [`App::shutdown_timeout`] to finish before they are
/// dropped. A background task that ends stops the server the same way,
/// and `serve` returns an error naming it.
pub async fn serve(
    app: Arc<App>,
    listener: TcpListener,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    serve_with(app, listener, shutdown, Vec::new()).await
}

/// A background task for [`serve_with`]: its name and what it runs.
pub(crate) type Task = (&'static str, futures_util::future::BoxFuture<'static, ()>);

/// [`serve`], with `extra` background tasks beside the server's own (for
/// tests).
pub(crate) async fn serve_with(
    app: Arc<App>,
    listener: TcpListener,
    shutdown: impl Future<Output = ()> + Send + 'static,
    extra: Vec<Task>,
) -> std::io::Result<()> {
    tracing::info!(addr = %listener.local_addr()?, version = VERSION, "hod-server listening");
    let mut tasks = Tasks::default();
    tasks.spawn("listen", listen(app.clone()));
    tasks.spawn("runners::watch_leases", runners::watch_leases(app.clone()));
    // Without a forge there are no webhooks or statuses to handle.
    if !app.forges.is_empty() {
        tasks.spawn(
            "forges::process_deliveries",
            forges::process_deliveries(app.clone()),
        );
        tasks.spawn("forges::send_statuses", forges::send_statuses(app.clone()));
    }
    tasks.spawn("cache::collect", cache::collect(app.clone()));
    tasks.spawn("logs::archive", logs::archive(app.clone()));
    tasks.spawn("limits::rate::sweep", limits::rate::sweep(app.clone()));
    tasks.spawn(
        "concurrency::admit_loop",
        concurrency::admit_loop(app.clone()),
    );
    tasks.spawn("schedules::tick_loop", schedules::tick_loop(app.clone()));
    tasks.spawn("schedules::fire_loop", schedules::fire_loop(app.clone()));
    for (name, task) in extra {
        tasks.spawn(name, task);
    }
    let handle = axum_server::Handle::new();
    // The peer's address, for the client's IP (client_ip.rs).
    let routes = router(app.clone()).into_make_service_with_connect_info::<std::net::SocketAddr>();
    let listener = listener.into_std()?;
    // Every connection is guarded (limits/conn.rs): a cap, and deadlines
    // hyper doesn't have.
    let max_connections = limits::raise_nofile(app.limits.max_connections);
    let server: futures_util::future::BoxFuture<'static, std::io::Result<()>> = match &app.tls {
        None => {
            let mut server = axum_server::from_tcp(listener)?
                .acceptor(limits::conn::Guard::new(
                    axum_server::accept::DefaultAcceptor,
                    &app.limits,
                    max_connections,
                ))
                .handle(handle.clone());
            limits::conn::configure(server.http_builder(), &app.limits);
            Box::pin(server.serve(routes))
        }
        Some(files) => {
            let (config, reload) = tls::serving(files).map_err(std::io::Error::other)?;
            tasks.spawn("tls::reload", reload);
            tracing::info!(cert = %files.cert.display(), "serving https");
            let tls = axum_server::tls_rustls::RustlsAcceptor::new(config)
                .handshake_timeout(app.limits.tls_handshake);
            let mut server = axum_server::from_tcp(listener)?
                .acceptor(limits::conn::Guard::new(tls, &app.limits, max_connections))
                .handle(handle.clone());
            limits::conn::configure(server.http_builder(), &app.limits);
            Box::pin(server.serve(routes))
        }
    };
    tokio::pin!(server);
    let failed = tokio::select! {
        done = &mut server => return done,
        () = shutdown => None,
        why = tasks.ended() => Some(why),
    };
    match &failed {
        Some(why) => tracing::error!(
            task = %why,
            timeout = ?app.shutdown_timeout,
            "a background task ended: stopping, finishing the requests in flight"
        ),
        None => tracing::info!(
            timeout = ?app.shutdown_timeout,
            "stopping: finishing the requests in flight"
        ),
    }
    app.stopping.cancel();
    handle.graceful_shutdown(Some(app.shutdown_timeout));
    server.await?;
    match failed {
        Some(why) => Err(std::io::Error::other(format!("background task {why}"))),
        None => Ok(()),
    }
}

#[cfg(test)]
mod source_tests {
    use super::source_url_for;

    #[test]
    fn source_url_follows_the_version() {
        let repo = "https://example.com/hod";
        assert_eq!(
            source_url_for(repo, "0.1.0"),
            "https://example.com/hod/tree/v0.1.0"
        );
        assert_eq!(
            source_url_for(repo, "0.0.1-alpha.1"),
            "https://example.com/hod/tree/v0.0.1-alpha.1"
        );
        assert_eq!(
            source_url_for(repo, "0.0.0-9f097c0"),
            "https://example.com/hod/tree/9f097c0"
        );
        assert_eq!(
            source_url_for(repo, "0.0.0"),
            "https://example.com/hod/tree/main"
        );
        assert_eq!(
            source_url_for(repo, "0.0.0-dirty"),
            "https://example.com/hod/tree/main"
        );
    }
}
