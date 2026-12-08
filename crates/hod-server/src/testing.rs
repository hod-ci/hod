//! Helpers for tests of the server and its clients.

// Test helpers: a panic is a failed test.
#![allow(
    clippy::unwrap_used,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss
)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use hod_forge::{
    BoxFuture, CommitStatus, Forge, ForgeInfo, Forgejo, HeaderMap, Hook, RepoRef, StatusError,
    WebhookError,
};
use uuid::Uuid;

mod context;
mod garage;
mod gitlab;
mod idp;
mod vault;
pub use context::{TestContext, filter_common, sandbox_dir};
pub use garage::{GARAGE_BUCKET, GARAGE_IMAGE, GARAGE_PORT, Garage};
pub use gitlab::{GITLAB_PORT, GitLabServer};
pub use idp::{FakeIdp, IDP_CLIENT_ID, IDP_CLIENT_SECRET, IdpKnobs};
pub use vault::{VAULT_IMAGE, VAULT_PORT, VaultServer};

/// A git repository in a temporary directory, deleted on drop.
pub struct GitRepo {
    /// The working tree.
    pub dir: PathBuf,
}

impl GitRepo {
    /// A repository whose default branch is `trunk`, with one commit holding
    /// `files`.
    pub fn new(name: &str, files: &[(&str, &str)]) -> GitRepo {
        let dir = std::env::temp_dir().join(format!(
            "hod-fixture-{name}-{}-{}",
            std::process::id(),
            Uuid::now_v7()
        ));
        GitRepo::at(dir, files)
    }

    /// Like [`GitRepo::new`], in `dir`.
    pub fn at(dir: PathBuf, files: &[(&str, &str)]) -> GitRepo {
        std::fs::create_dir_all(&dir).unwrap();
        let f = GitRepo { dir };
        f.git(&["init", "--quiet", "--initial-branch=trunk"]);
        f.commit(files);
        f
    }

    /// Runs git in the repository; returns its trimmed output.
    pub fn git(&self, args: &[&str]) -> String {
        let out = Command::new("git")
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .current_dir(&self.dir)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }

    /// Commits `files`; returns the commit's SHA.
    pub fn commit(&self, files: &[(&str, &str)]) -> String {
        self.commit_with("commit", files)
    }

    /// Commits `files` with `message`; returns the commit's SHA.
    pub fn commit_with(&self, message: &str, files: &[(&str, &str)]) -> String {
        for (path, content) in files {
            let p = self.dir.join(path);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, content).unwrap();
        }
        self.git(&["add", "-A"]);
        self.git(&["commit", "--quiet", "--allow-empty", "-m", message]);
        self.git(&["rev-parse", "HEAD"])
    }

    /// The repository's `file://` URL.
    pub fn url(&self) -> String {
        format!("file://{}", self.dir.display())
    }

    /// The working tree.
    pub fn path(&self) -> &Path {
        &self.dir
    }
}

impl Drop for GitRepo {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// A server on a random local port with a fresh test database
/// (`hod_store::testing::database`), blob storage in a temporary directory,
/// org `acme`, admin token [`TEST_TOKEN`], runner token
/// [`TEST_RUNNER_TOKEN`], `file://` repositories allowed, and short runner
/// timings ([`TestServer::settings`]). Stops when dropped.
pub struct TestServer {
    /// Base URL, `http://127.0.0.1:<port>`, or `https://` with
    /// [`TestOptions::tls`].
    pub url: String,
    /// With [`TestOptions::tls`]: the CA its certificate is signed by.
    pub ca_cert: Option<PathBuf>,
    /// The server's state.
    pub app: std::sync::Arc<crate::App>,
    blobs: PathBuf,
    config: crate::Config,
    task: tokio::task::JoinHandle<std::io::Result<()>>,
    /// Starts the server's shutdown ([`TestServer::stop`]).
    stop: Option<tokio::sync::oneshot::Sender<()>>,
}

/// The admin token of a [`TestServer`].
pub const TEST_TOKEN: &str = "test-admin-token-0123456789abcdef";
/// The runner registration token of a [`TestServer`]: protected runners,
/// which take default-branch and tag jobs.
pub const TEST_RUNNER_TOKEN: &str = "test-runner-token-0123456789abcdef";
/// The registration token of a [`TestServer`] for unprotected runners,
/// which take pull requests' and other branches' jobs.
pub const TEST_RUNNER_TOKEN_UNPROTECTED: &str = "test-unprotected-token-0123456789abcdef";

impl TestServer {
    /// A `Cookie` header value signed in as `user`: a session made in the
    /// store, as sign-in will make one (design/auth.md, phase A2).
    pub async fn session_for(&self, user: hod_store::UserId) -> String {
        let token = crate::tokens::new(crate::tokens::Kind::Session).expect("random");
        self.app
            .store
            .create_session(
                &crate::tokens::hash(&token),
                hod_store::SessionOwner::User(user),
                Some("idp"),
                None,
                self.app.sessions,
            )
            .await
            .expect("store the session");
        format!(
            "{}={token}",
            crate::auth::session_cookie_name(&self.app.public_url)
        )
    }

    /// Starts a server, or returns `None` when no Postgres is available (see
    /// `hod_store::testing::database`).
    pub async fn start() -> Option<TestServer> {
        Self::start_with(Self::settings()).await
    }

    /// Runner timings short enough for tests: a 2 s long poll, 1 s
    /// heartbeat, 3 s leases checked every 200 ms, and a 2 s cancel grace.
    pub fn settings() -> crate::runners::RunnerSettings {
        use std::time::Duration;
        crate::runners::RunnerSettings {
            long_poll: Duration::from_secs(2),
            heartbeat: Duration::from_secs(1),
            lease_ttl: Duration::from_secs(3),
            lease_check: Duration::from_millis(200),
            cancel_grace: Duration::from_secs(2),
            ..Default::default()
        }
    }

    /// Timings for tests with real `hod runner` processes: as
    /// [`TestServer::settings`], with 10 s leases. A real runner fences a
    /// job it can't renew within two thirds of its lease, and on a loaded
    /// machine (a full parallel test run, or Hod's own pipeline) 3 s
    /// leases left too little room: jobs were fenced and retried.
    pub fn e2e_settings() -> crate::runners::RunnerSettings {
        crate::runners::RunnerSettings {
            lease_ttl: std::time::Duration::from_secs(10),
            ..Self::settings()
        }
    }

    /// Starts a server like [`TestServer::start`], with these runner
    /// timings.
    pub async fn start_with(settings: crate::runners::RunnerSettings) -> Option<TestServer> {
        Self::start_opts(TestOptions {
            runner: settings,
            ..Default::default()
        })
        .await
    }

    /// Starts a server like [`TestServer::start`], with these options.
    pub async fn start_opts(opts: TestOptions) -> Option<TestServer> {
        let settings = opts.runner;
        // Every test server's clock can be moved on (TestServer::advance);
        // until then it is the real time.
        let store = hod_store::testing::database_with_clock(hod_store::Clock::test()).await?;
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", opts.port))
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();
        // Before the directory, which nothing would remove after a `None`.
        let garage = match opts.storage {
            TestStorage::File => None,
            TestStorage::Garage => Some(Garage::start()?),
        };
        let blobs = std::env::temp_dir().join(format!("hod-test-blobs-{}", Uuid::now_v7()));
        std::fs::create_dir_all(&blobs).unwrap();
        let (storage, s3_options) = match garage {
            None => (format!("file://{}", blobs.display()), Vec::new()),
            // A prefix of the test's own in the shared bucket.
            Some(garage) => {
                let storage = format!("s3://{GARAGE_BUCKET}/{}", Uuid::now_v7());
                (storage, garage.s3_options())
            }
        };
        let certs = opts.tls.then(|| test_certificates(&blobs.join("tls")));
        // Every test server can store secrets.
        let secrets_key = blobs.join("secrets.key");
        crate::secrets::keyfile::generate(&secrets_key).unwrap();
        let scheme = if opts.tls { "https" } else { "http" };
        let config = crate::Config::load(None, |k| match k {
            "HOD_STORAGE" => Some(storage.clone()),
            "DATABASE_URL" => Some("unused: the test passes its own store".into()),
            "HOD_ADMIN_TOKEN" => Some(TEST_TOKEN.into()),
            "HOD_LISTEN" => Some(addr.to_string()),
            "HOD_ORG" => Some("acme".into()),
            "HOD_GIT_PROTOCOLS" => Some(opts.git_protocols.clone()),
            "HOD_FORGEJO_URL" => opts.forgejo.as_ref().map(|f| f.0.clone()),
            "HOD_FORGEJO_TOKEN" => opts.forgejo.as_ref().map(|f| f.1.clone()),
            "HOD_FORGEJO_WEBHOOK_SECRET" => opts.forgejo.as_ref().map(|f| f.2.clone()),
            "HOD_GITLAB_URL" => opts.gitlab.as_ref().map(|g| g.0.clone()),
            "HOD_GITLAB_TOKEN" => opts.gitlab.as_ref().map(|g| g.1.clone()),
            "HOD_GITLAB_WEBHOOK_SECRET" => opts.gitlab.as_ref().map(|g| g.2.clone()),
            "HOD_GITLAB_SIGNING_TOKEN" => opts.gitlab.as_ref().map(|g| g.3.clone()),
            "HOD_RUNNER_TOKEN" => Some(TEST_RUNNER_TOKEN.into()),
            "HOD_RUNNER_TOKEN_UNPROTECTED" => Some(TEST_RUNNER_TOKEN_UNPROTECTED.into()),
            "HOD_TLS_CERT" => certs.as_ref().map(|c| c.1.display().to_string()),
            "HOD_TLS_KEY" => certs.as_ref().map(|c| c.2.display().to_string()),
            "HOD_SECRETS_KEY_FILE" => Some(secrets_key.display().to_string()),
            "HOD_TRUSTED_PROXIES" => opts.trusted_proxies.clone(),
            "HOD_OUTBOUND_ALLOW" => Some(opts.outbound_allow.clone()),
            // Never the host's: a directory of the test's own, empty unless
            // the test gives one.
            "HOD_RUNNER_DOWNLOADS" => Some(
                opts.runner_downloads
                    .clone()
                    .unwrap_or_else(|| blobs.join("runner-downloads"))
                    .display()
                    .to_string(),
            ),
            _ => None,
        })
        .unwrap();
        let mut config = config;
        config.s3_options = s3_options;
        config.auth = opts.auth;
        let github_urls = opts.github.as_ref().map(|g| (g.1.clone(), g.2.clone()));
        config.github = opts.github.map(|g| g.0);
        // Off unless the test sets them: tests send many requests quickly.
        config.limits.rate = opts
            .rate_limits
            .unwrap_or(crate::limits::rate::RateLimits::OFF);
        let mut app = crate::App::new(store, &config).await.unwrap();
        if let Some((web, api)) = github_urls {
            app.sign_in = std::mem::take(&mut app.sign_in).with_github_urls(&web, &api);
        }
        if let Some(policy) = &opts.components {
            let json = serde_json::to_string(policy).unwrap();
            app.store
                .set_component_policy(app.org, &json)
                .await
                .unwrap();
        }
        app.runner = settings;
        app.forge_settings = opts.forge_settings;
        app.cache = opts.cache;
        app.shutdown_timeout = opts.shutdown_timeout;
        if let Some(limits) = opts.limits {
            app.limits = crate::limits::Limits {
                rate: config.limits.rate,
                ..limits
            };
            app.stream_caps = crate::limits::streams::StreamCaps::of(&app.limits);
        }
        for forge in opts.forge.into_iter().chain(opts.more_forges) {
            app.forges.set(forge);
        }
        let app = std::sync::Arc::new(app);
        let extra = opts.extra_task.into_iter().collect();
        let (task, stop) = spawn_serve(app.clone(), listener, extra);
        Some(TestServer {
            url: format!("{scheme}://{addr}"),
            ca_cert: certs.map(|c| c.0),
            app,
            blobs,
            config,
            task,
            stop: Some(stop),
        })
    }

    /// Starts a run as the admin with `body`, as `POST /api/v1/orgs/acme/runs`
    /// takes it: the run, once the server has answered 201 Created.
    pub async fn create_run(&self, body: serde_json::Value) -> hod_api::Run {
        let r = hod_tls::client()
            .post(format!("{}/api/v1/orgs/acme/runs", self.url))
            .bearer_auth(TEST_TOKEN)
            .json(&body)
            .send()
            .await
            .unwrap();
        let status = r.status();
        let text = r.text().await.unwrap();
        assert_eq!(status, reqwest::StatusCode::CREATED, "{text}");
        serde_json::from_str(&text).unwrap()
    }

    /// Moves the server's clock (Rust and Postgres) forward by `by`: leases,
    /// retries, backoff and schedules come due without waiting
    /// (design/testing.md, section 1). Real time goes on passing, so
    /// runners in other processes still work.
    pub fn advance(&self, by: std::time::Duration) {
        self.app.clock.advance(by);
    }

    /// A second server on another port, with this one's database, blob
    /// storage and settings, as when several servers share a database.
    /// The blob storage stays this one's: keep this one until it's dropped.
    pub async fn another(&self) -> TestServer {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let old = &self.app;
        let mut config = self.config.clone();
        config.listen = addr;
        let app = std::sync::Arc::new(app_like(old, &config).await);
        let (task, stop) = spawn_serve(app.clone(), listener, Vec::new());
        TestServer {
            url: format!("http://{addr}"),
            ca_cert: self.ca_cert.clone(),
            app,
            // Nothing of its own to remove.
            blobs: std::env::temp_dir().join(format!("hod-test-none-{}", Uuid::now_v7())),
            config,
            task,
            stop: Some(stop),
        }
    }

    /// Kills the server, as a crash would, and starts a new one on the same
    /// address, database and blob storage. What only the old one held in
    /// memory (live log viewers, waiting long polls) is gone.
    pub async fn restart(&mut self) {
        self.task.abort();
        let _ = (&mut self.task).await;
        let old = self.app.clone();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let listener = loop {
            match tokio::net::TcpListener::bind(self.config.listen).await {
                Ok(l) => break l,
                Err(e) if std::time::Instant::now() < deadline => {
                    let _ = e;
                    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                }
                Err(e) => panic!("binding {} again: {e}", self.config.listen),
            }
        };
        self.app = std::sync::Arc::new(app_like(&old, &self.config).await);
        let (task, stop) = spawn_serve(self.app.clone(), listener, Vec::new());
        self.task = task;
        self.stop = Some(stop);
    }

    /// Stops the server as SIGTERM does, and waits for it: what `serve`
    /// returned, and how long it took.
    pub async fn stop(&mut self) -> (std::io::Result<()>, std::time::Duration) {
        let started = std::time::Instant::now();
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        let done = match (&mut self.task).await {
            Ok(r) => r,
            Err(e) => Err(std::io::Error::other(e)),
        };
        (done, started.elapsed())
    }
}

/// Serves `app` on `listener`, with `extra` background tasks, until the
/// returned sender is used (or dropped).
fn spawn_serve(
    app: std::sync::Arc<crate::App>,
    listener: tokio::net::TcpListener,
    extra: Vec<crate::Task>,
) -> (
    tokio::task::JoinHandle<std::io::Result<()>>,
    tokio::sync::oneshot::Sender<()>,
) {
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    let shutdown = async move {
        let _ = rx.await;
    };
    (
        tokio::spawn(crate::serve_with(app, listener, shutdown, extra)),
        tx,
    )
}

/// A TCP proxy in front of a server, whose connection can be cut, as a
/// network failure would: [`TcpProxy::cut`] drops every connection and
/// refuses new ones until [`TcpProxy::restore`].
pub struct TcpProxy {
    /// Its URL: the server's, with the proxy's address.
    pub url: String,
    cut: Arc<std::sync::atomic::AtomicBool>,
    conns: Arc<Mutex<Vec<tokio::task::AbortHandle>>>,
    task: tokio::task::JoinHandle<()>,
}

impl TcpProxy {
    /// A proxy to `server_url`, an `http://` or `https://` URL on
    /// 127.0.0.1.
    pub async fn start(server_url: &str) -> TcpProxy {
        let (scheme, target) = server_url.split_once("://").unwrap();
        let target: std::net::SocketAddr = target.trim_end_matches('/').parse().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let cut = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let conns: Arc<Mutex<Vec<tokio::task::AbortHandle>>> = Arc::default();
        let (c, cs) = (cut.clone(), conns.clone());
        let task = tokio::spawn(async move {
            while let Ok((mut down, _)) = listener.accept().await {
                if c.load(std::sync::atomic::Ordering::SeqCst) {
                    continue; // dropped: the connection is reset
                }
                let conn = tokio::spawn(async move {
                    if let Ok(mut up) = tokio::net::TcpStream::connect(target).await {
                        let _ = tokio::io::copy_bidirectional(&mut down, &mut up).await;
                    }
                });
                cs.lock().unwrap().push(conn.abort_handle());
            }
        });
        TcpProxy {
            url: format!("{scheme}://{addr}"),
            cut,
            conns,
            task,
        }
    }

    /// Drops every connection and refuses new ones.
    pub fn cut(&self) {
        self.cut.store(true, std::sync::atomic::Ordering::SeqCst);
        for c in self.conns.lock().unwrap().drain(..) {
            c.abort();
        }
    }

    /// Lets connections through again.
    pub fn restore(&self) {
        self.cut.store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

impl Drop for TcpProxy {
    fn drop(&mut self) {
        self.cut();
        self.task.abort();
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.task.abort();
        let _ = std::fs::remove_dir_all(&self.blobs);
    }
}

/// How to start a [`TestServer`].
pub struct TestOptions {
    /// Runner timings.
    pub runner: crate::runners::RunnerSettings,
    /// `HOD_GIT_PROTOCOLS`: `file` by default.
    pub git_protocols: String,
    /// A Forgejo to configure: URL, token, webhook secret.
    pub forgejo: Option<(String, String, String)>,
    /// A GitLab to configure: URL, token, webhook secret, signing token.
    pub gitlab: Option<(String, String, String, String)>,
    /// A forge to use instead of the configured one of its kind, such as
    /// [`TestForge`].
    pub forge: Option<Arc<dyn Forge>>,
    /// More forges, of other kinds.
    pub more_forges: Vec<Arc<dyn Forge>>,
    /// Webhook and status timings: short ones by default.
    pub forge_settings: crate::forges::ForgeSettings,
    /// Cache limits and timings.
    pub cache: crate::cache::CacheSettings,
    /// Serve https with a certificate from a throwaway CA
    /// ([`TestServer::ca_cert`]).
    pub tls: bool,
    /// `HOD_RUNNER_DOWNLOADS`: hod-runner builds to hand out, as
    /// `<target>/hod-runner`. None by default.
    pub runner_downloads: Option<PathBuf>,
    /// The org's component policy, instead of the default (only `hod/`).
    pub components: Option<crate::components::Policy>,
    /// How long a stopping server waits for requests in flight: 2 s.
    pub shutdown_timeout: std::time::Duration,
    /// A background task to run beside the server's own, by name: one that
    /// ends stops the server.
    pub extra_task: Option<(&'static str, futures_util::future::BoxFuture<'static, ()>)>,
    /// Where blobs go: a directory of the test's own by default.
    pub storage: TestStorage,
    /// The port to listen on: any free one (0) by default.
    pub port: u16,
    /// Sign-in providers and server admins (design/auth.md, section 5).
    pub auth: crate::config::AuthConfig,
    /// A GitHub App to configure, with its sign-in talking to these web
    /// and API URLs (a fake GitHub) instead of GitHub's.
    pub github: Option<(hod_forge::GitHubApp, String, String)>,
    /// `HOD_TRUSTED_PROXIES`: none by default.
    pub trusted_proxies: Option<String>,
    /// Connection and request limits instead of the defaults.
    pub limits: Option<crate::limits::Limits>,
    /// Rate limits: off unless set (their `limits.rate` is ignored).
    pub rate_limits: Option<crate::limits::rate::RateLimits>,
    /// `HOD_OUTBOUND_ALLOW`: loopback by default, since tests fetch from
    /// local servers that aren't configured forges.
    pub outbound_allow: String,
}

/// A [`TestServer`]'s blob storage.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TestStorage {
    /// `file://`, in a directory of the test's own.
    #[default]
    File,
    /// `s3://`, under a prefix of the test's own in the shared test Garage
    /// ([`Garage`]); the server doesn't start without Docker.
    Garage,
}

impl Default for TestOptions {
    fn default() -> Self {
        use std::time::Duration;
        TestOptions {
            runner: TestServer::settings(),
            git_protocols: "file".into(),
            forgejo: None,
            gitlab: None,
            forge: None,
            more_forges: Vec::new(),
            forge_settings: crate::forges::ForgeSettings {
                poll: Duration::from_millis(200),
                fetch_retries: vec![Duration::from_millis(200), Duration::from_millis(200)],
                status_lease: Duration::from_secs(5),
                status_backoff_max: Duration::from_millis(500),
                ..Default::default()
            },
            cache: crate::cache::CacheSettings::default(),
            tls: false,
            runner_downloads: None,
            components: None,
            shutdown_timeout: Duration::from_secs(2),
            extra_task: None,
            storage: TestStorage::File,
            port: 0,
            auth: crate::config::AuthConfig::default(),
            github: None,
            trusted_proxies: None,
            limits: None,
            rate_limits: None,
            outbound_allow: "127.0.0.0/8, ::1".into(),
        }
    }
}

/// A new app on `old`'s database with `config`, and the settings a test
/// server sets after [`crate::App::new`]: runner, forge and cache settings,
/// forges and the shutdown timeout.
async fn app_like(old: &crate::App, config: &crate::Config) -> crate::App {
    let mut app = crate::App::new(old.store.clone(), config).await.unwrap();
    app.runner = old.runner.clone();
    app.forge_settings = old.forge_settings.clone();
    app.cache = old.cache.clone();
    app.forges = old.forges.clone();
    app.shutdown_timeout = old.shutdown_timeout;
    app
}

/// 8 characters that tell this test's names from other tests': the random
/// end of a UUIDv7, where tests started in the same millisecond differ.
fn short_id() -> String {
    let id = Uuid::now_v7().simple().to_string();
    id[id.len() - 8..].to_string()
}

/// A throwaway CA and a certificate it signed for `localhost` and
/// `127.0.0.1`, as PEM files in `dir`: the CA's, the certificate's and its
/// key.
pub fn test_certificates(dir: &Path) -> (PathBuf, PathBuf, PathBuf) {
    use rcgen::{BasicConstraints, CertificateParams, DnType, IsCa, Issuer, KeyPair};
    std::fs::create_dir_all(dir).unwrap();
    let ca_key = KeyPair::generate().unwrap();
    let mut ca_params = CertificateParams::new(Vec::<String>::new()).unwrap();
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca_params
        .distinguished_name
        .push(DnType::CommonName, "Hod test CA");
    let ca = ca_params.self_signed(&ca_key).unwrap();
    let issuer = Issuer::new(ca_params, ca_key);
    let key = KeyPair::generate().unwrap();
    let cert = CertificateParams::new(vec!["localhost".to_string(), "127.0.0.1".to_string()])
        .unwrap()
        .signed_by(&key, &issuer)
        .unwrap();
    let paths = (
        dir.join("ca.pem"),
        dir.join("cert.pem"),
        dir.join("key.pem"),
    );
    std::fs::write(&paths.0, ca.pem()).unwrap();
    std::fs::write(&paths.1, cert.pem()).unwrap();
    std::fs::write(&paths.2, key.serialize_pem()).unwrap();
    paths
}

/// The webhook secret of a [`TestForge`].
pub const TEST_WEBHOOK_SECRET: &str = "test-webhook-secret-0123456789abcdef";

/// A forge for server tests: webhooks are parsed and signed as Forgejo's
/// ([`TestForge::new`]) or GitHub's ([`TestForge::github`]), its
/// repositories are local `file://` ones in a directory of its own, and the
/// statuses it is sent are recorded.
pub struct TestForge {
    forgejo: Forgejo,
    /// Parses and verifies webhooks as GitHub's, if set.
    github: Option<hod_forge::GitHub>,
    root: PathBuf,
    url: String,
    /// Statuses posted, in order: repository, commit, status.
    posted: Mutex<Vec<(String, String, CommitStatus)>>,
    /// For each post, in order: the ID of the post it updates, if any, and
    /// the ID it returned (GitHub's check runs: new IDs from 1).
    ids: Mutex<Vec<(Option<String>, Option<String>)>>,
    /// While set, its probe fails as an unreachable forge's does.
    pub unreachable: std::sync::atomic::AtomicBool,
    /// Errors to answer posts with, first to last, before accepting them.
    pub failures: Mutex<Vec<StatusError>>,
    /// How long posts take to answer, first to last; then at once.
    pub delays: Mutex<Vec<std::time::Duration>>,
    /// While set, the URL its git credential covers, instead of the
    /// forge's own: one owner's, as GitHub's installation tokens do.
    pub auth_url: Mutex<Option<String>>,
    /// While set, it has no git credential: as GitHub reads a public
    /// repository the App isn't installed on.
    pub no_installation: std::sync::atomic::AtomicBool,
    /// Repositories, by `owner/name`, its GitHub App lists as archived.
    pub archived: Mutex<Vec<String>>,
    /// Installations its GitHub App lists as failing, beside its
    /// repositories.
    pub failed_installations: Mutex<Vec<hod_forge::FailedInstallation>>,
    /// While set, its GitHub App's setup fails, as when `GET /app` does.
    pub setup_fails: std::sync::atomic::AtomicBool,
    /// Errors to answer repository lookups with, first to last, before
    /// answering them.
    pub lookup_failures: Mutex<Vec<StatusError>>,
    /// Its repositories as a forge's API knows them: ID, owner and name.
    /// IDs count from 1 in the order repositories are made, and a new
    /// repository never gets an old one's.
    repos: Mutex<Vec<(i64, String, String)>>,
    /// The last ID given.
    last_id: Mutex<i64>,
    /// Old names of renamed repositories, and their IDs: forges redirect
    /// an old name to the repository until another takes it.
    redirects: Mutex<Vec<(String, String, i64)>>,
}

impl TestForge {
    /// A forge with an empty directory for repositories.
    pub fn new() -> Arc<TestForge> {
        TestForge::build(None)
    }

    /// A forge whose webhooks are GitHub's, signed with
    /// [`TEST_WEBHOOK_SECRET`], and whose posts return check run IDs.
    pub fn github() -> Arc<TestForge> {
        let github = hod_forge::GitHub::new(&hod_forge::GitHubApp {
            client_secret: None,
            app_id: "1".into(),
            client_id: "Iv1.test".into(),
            private_key: TEST_GITHUB_KEY.into(),
            webhook_secret: TEST_WEBHOOK_SECRET.into(),
            url: "https://github.com".into(),
        })
        .unwrap();
        TestForge::build(Some(github))
    }

    /// A forge with an empty directory for repositories, whose webhooks are
    /// `github`'s if given, else Forgejo's.
    fn build(github: Option<hod_forge::GitHub>) -> Arc<TestForge> {
        let root = std::env::temp_dir().join(format!("hod-forge-{}", Uuid::now_v7()));
        std::fs::create_dir_all(&root).unwrap();
        let url = format!("file://{}", root.display());
        Arc::new(TestForge {
            forgejo: Forgejo::new(&url, "token", TEST_WEBHOOK_SECRET),
            github,
            root,
            url,
            posted: Mutex::new(Vec::new()),
            ids: Mutex::new(Vec::new()),
            unreachable: std::sync::atomic::AtomicBool::new(false),
            failures: Mutex::new(Vec::new()),
            delays: Mutex::new(Vec::new()),
            auth_url: Mutex::new(None),
            no_installation: std::sync::atomic::AtomicBool::new(false),
            archived: Mutex::new(Vec::new()),
            failed_installations: Mutex::new(Vec::new()),
            setup_fails: std::sync::atomic::AtomicBool::new(false),
            lookup_failures: Mutex::new(Vec::new()),
            repos: Mutex::new(Vec::new()),
            last_id: Mutex::new(0),
            redirects: Mutex::new(Vec::new()),
        })
    }

    /// The webhooks it parses: GitHub's or Forgejo's.
    fn hooks(&self) -> &dyn Forge {
        match &self.github {
            Some(g) => g,
            None => &self.forgejo,
        }
    }

    /// A repository `owner/name` on it, like [`GitRepo::new`], with the
    /// next ID.
    pub fn repo(&self, owner: &str, name: &str, files: &[(&str, &str)]) -> GitRepo {
        let repo = GitRepo::at(self.dir(owner, name), files);
        let mut last = self.last_id.lock().unwrap();
        *last += 1;
        self.repos
            .lock()
            .unwrap()
            .push((*last, owner.to_string(), name.to_string()));
        repo
    }

    fn dir(&self, owner: &str, name: &str) -> PathBuf {
        self.root.join(owner).join(format!("{name}.git"))
    }

    /// The forge's ID for `owner/name`.
    pub fn repo_id(&self, owner: &str, name: &str) -> i64 {
        self.repos
            .lock()
            .unwrap()
            .iter()
            .find(|(_, o, n)| o == owner && n == name)
            .map(|(id, ..)| *id)
            .unwrap_or_else(|| panic!("no repository {owner}/{name}"))
    }

    /// Renames or moves `owner/name` to `to_owner/to_name`: its ID stays.
    pub fn rename(&self, owner: &str, name: &str, to_owner: &str, to_name: &str) {
        let to = self.dir(to_owner, to_name);
        std::fs::create_dir_all(to.parent().unwrap()).unwrap();
        std::fs::rename(self.dir(owner, name), &to).unwrap();
        for r in self.repos.lock().unwrap().iter_mut() {
            if r.1 == owner && r.2 == name {
                self.redirects
                    .lock()
                    .unwrap()
                    .push((owner.to_string(), name.to_string(), r.0));
                *r = (r.0, to_owner.to_string(), to_name.to_string());
            }
        }
    }

    /// Deletes `owner/name`: its ID is gone, and a repository made under
    /// the name again gets a new one.
    pub fn delete(&self, owner: &str, name: &str) {
        std::fs::remove_dir_all(self.dir(owner, name)).unwrap();
        self.repos
            .lock()
            .unwrap()
            .retain(|(_, o, n)| !(o == owner && n == name));
    }

    /// A repository as the forge's API answers: by `id` if given, else by
    /// name, ignoring case, or by an old name it was renamed from.
    fn find_repo(&self, name: &RepoRef, id: Option<i64>) -> Option<hod_forge::ForgeRepo> {
        let named = |o: &str, n: &str| {
            o.eq_ignore_ascii_case(&name.owner) && n.eq_ignore_ascii_case(&name.name)
        };
        let repos = self.repos.lock().unwrap();
        let id = id.or_else(|| {
            let current = repos.iter().find(|(_, o, n)| named(o, n));
            let redirected = || {
                let redirects = self.redirects.lock().unwrap();
                redirects
                    .iter()
                    .rev()
                    .find(|(o, n, _)| named(o, n))
                    .map(|r| r.2)
            };
            current.map(|r| r.0).or_else(redirected)
        })?;
        let (id, owner, repo) = repos.iter().find(|(i, ..)| *i == id)?;
        Some(hod_forge::ForgeRepo {
            id: *id,
            name: RepoRef {
                owner: owner.clone(),
                name: repo.clone(),
            },
            clone_url: self.clone_url(owner, repo),
            default_branch: String::new(),
        })
    }

    /// The clone URL of `owner/name`.
    pub fn clone_url(&self, owner: &str, name: &str) -> String {
        format!("{}/{owner}/{name}.git", self.url)
    }

    /// The statuses posted so far.
    pub fn posted(&self) -> Vec<(String, String, CommitStatus)> {
        self.posted.lock().unwrap().clone()
    }

    /// For each post so far: the ID it updated, and the ID it returned.
    pub fn ids(&self) -> Vec<(Option<String>, Option<String>)> {
        self.ids.lock().unwrap().clone()
    }
}

impl Drop for TestForge {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

impl Forge for TestForge {
    fn kind(&self) -> &'static str {
        self.hooks().kind()
    }

    fn verify(&self, headers: &HeaderMap, body: &[u8]) -> Result<(), WebhookError> {
        self.hooks().verify(headers, body)
    }

    fn delivery_id(&self, headers: &HeaderMap) -> Result<String, WebhookError> {
        self.hooks().delivery_id(headers)
    }

    fn event_name(&self, headers: &HeaderMap) -> Result<String, WebhookError> {
        self.hooks().event_name(headers)
    }

    fn parse(&self, event: &str, body: &[u8]) -> Result<Hook, WebhookError> {
        self.hooks().parse(event, body)
    }

    fn identity_issuer(&self) -> Option<&str> {
        self.hooks().identity_issuer()
    }

    fn repo_for_url(&self, url: &str) -> Option<RepoRef> {
        self.forgejo.repo_for_url(url)
    }

    fn repository<'a>(
        &'a self,
        name: &'a RepoRef,
        id: Option<i64>,
    ) -> BoxFuture<'a, Result<Option<hod_forge::ForgeRepo>, StatusError>> {
        Box::pin(async move {
            let mut failures = self.lookup_failures.lock().unwrap();
            if !failures.is_empty() {
                return Err(failures.remove(0));
            }
            drop(failures);
            Ok(self.find_repo(name, id))
        })
    }

    fn proxies_git(&self) -> bool {
        self.forgejo.proxies_git()
    }

    fn git_auth<'a>(
        &'a self,
        repo: &'a RepoRef,
    ) -> BoxFuture<'a, Result<Option<hod_forge::GitAuth>, StatusError>> {
        if self
            .no_installation
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return Box::pin(async { Ok(None) });
        }
        match crate::lock(&self.auth_url).clone() {
            Some(url) => Box::pin(async move {
                Ok(Some(hod_forge::GitAuth {
                    url,
                    authorization: "token test".into(),
                }))
            }),
            None => self.forgejo.git_auth(repo),
        }
    }

    fn set_status<'a>(
        &'a self,
        repo: &'a RepoRef,
        sha: &'a str,
        status: &'a CommitStatus,
        prev: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Option<String>, StatusError>> {
        Box::pin(async move {
            let delay = {
                let mut delays = self.delays.lock().unwrap();
                (!delays.is_empty()).then(|| delays.remove(0))
            };
            if let Some(d) = delay {
                tokio::time::sleep(d).await;
            }
            let mut failures = self.failures.lock().unwrap();
            if !failures.is_empty() {
                return Err(failures.remove(0));
            }
            drop(failures);
            let mut ids = self.ids.lock().unwrap();
            // GitHub updates the check run it is given, or makes a new one.
            let id = self.github.as_ref().map(|_| match prev {
                Some(p) => p.to_string(),
                None => (ids.iter().filter(|(p, _)| p.is_none()).count() + 1).to_string(),
            });
            ids.push((prev.map(str::to_string), id.clone()));
            self.posted
                .lock()
                .unwrap()
                .push((repo.to_string(), sha.to_string(), status.clone()));
            Ok(id)
        })
    }

    fn probe(&self) -> BoxFuture<'_, Result<ForgeInfo, StatusError>> {
        Box::pin(async {
            if self.unreachable.load(std::sync::atomic::Ordering::Relaxed) {
                return Err(StatusError {
                    retryable: true,
                    message: "connection refused".into(),
                });
            }
            Ok(ForgeInfo {
                version: "test".into(),
                user: "hod".into(),
            })
        })
    }

    fn install_url(&self) -> BoxFuture<'_, Result<Option<String>, StatusError>> {
        let url = self.github.as_ref().map(|_| TEST_INSTALL_URL.to_string());
        Box::pin(async move { Ok(url) })
    }

    fn setup(&self) -> BoxFuture<'_, Result<hod_forge::ForgeSetup, StatusError>> {
        let fails = self.setup_fails.load(std::sync::atomic::Ordering::Relaxed);
        match &self.github {
            Some(_) if fails => Box::pin(async {
                Err(StatusError {
                    retryable: true,
                    message: "checking the GitHub App: 401 Unauthorized".into(),
                })
            }),
            Some(_) => Box::pin(async {
                Ok(hod_forge::ForgeSetup::App {
                    slug: "hod-test".into(),
                    install_url: TEST_INSTALL_URL.into(),
                })
            }),
            None => self.forgejo.setup(),
        }
    }

    /// For a GitHub forge: its repositories, as its App sees them; none
    /// while [`TestForge::no_installation`] is set. Those named in
    /// [`TestForge::archived`] are archived.
    fn app_repositories(
        &self,
        _fresh: bool,
    ) -> BoxFuture<'_, Result<hod_forge::AppRepos, StatusError>> {
        let installed = self.github.is_some()
            && !self
                .no_installation
                .load(std::sync::atomic::Ordering::Relaxed);
        let archived = self.archived.lock().unwrap().clone();
        let mut repos: Vec<hod_forge::AppRepo> = if installed {
            self.repos
                .lock()
                .unwrap()
                .iter()
                .map(|(id, owner, name)| hod_forge::AppRepo {
                    id: *id,
                    full_name: format!("{owner}/{name}"),
                    clone_url: self.clone_url(owner, name),
                    private: false,
                    archived: archived.contains(&format!("{owner}/{name}")),
                })
                .collect()
        } else {
            Vec::new()
        };
        repos.sort_by(|a, b| a.full_name.cmp(&b.full_name));
        let failed = self.failed_installations.lock().unwrap().clone();
        Box::pin(async move { Ok(hod_forge::AppRepos { repos, failed }) })
    }
}

/// The GitHub App install page a GitHub [`TestForge`] gives.
pub const TEST_INSTALL_URL: &str = "https://github.com/apps/hod-test/installations/new";

/// The throwaway private key of the GitHub App in tests
/// (crates/hod-forge/tests/fixtures/github/README.md).
pub const TEST_GITHUB_KEY: &str =
    include_str!("../../hod-forge/tests/fixtures/github/test-app-key.pem");

/// Sends a signed GitHub webhook to `server`.
pub async fn deliver_github(
    server: &TestServer,
    event: &str,
    delivery: &str,
    payload: &serde_json::Value,
) -> reqwest::Response {
    let body = serde_json::to_vec(payload).unwrap();
    hod_tls::client()
        .post(format!("{}/api/v1/orgs/acme/webhooks/github", server.url))
        .header("content-type", "application/json")
        .header("x-github-event", event)
        .header("x-github-delivery", delivery)
        .header(
            "x-hub-signature-256",
            hod_forge::github_signature(TEST_WEBHOOK_SECRET, &body),
        )
        .body(body)
        .send()
        .await
        .unwrap()
}

/// Sends a signed Forgejo webhook to `server`.
pub async fn deliver(
    server: &TestServer,
    event: &str,
    delivery: &str,
    payload: &serde_json::Value,
) -> reqwest::Response {
    let body = serde_json::to_vec(payload).unwrap();
    hod_tls::client()
        .post(format!("{}/api/v1/orgs/acme/webhooks/forgejo", server.url))
        .header("content-type", "application/json")
        .header("x-forgejo-event", event)
        .header("x-forgejo-delivery", delivery)
        .header(
            "x-forgejo-signature",
            hod_forge::forgejo_signature(TEST_WEBHOOK_SECRET, &body),
        )
        .body(body)
        .send()
        .await
        .unwrap()
}

/// The Forgejo image tests and the dev environment use.
pub const FORGEJO_IMAGE: &str = "codeberg.org/forgejo/forgejo:17-rootless";

/// A Forgejo in a container, on the host's network on 127.0.0.1 (so it
/// reaches a [`TestServer`], and webhooks to loopback are allowed), with a
/// user and an API token for it. Needs Docker; see [`ForgejoServer::start`].
///
/// Tests share one container, `hod-test-forgejo` on port
/// [`FORGEJO_PORT`], started by the first test that needs it and kept for
/// later runs: Forgejo takes 5 s or more to start. Each test gets its own
/// users, named `<name>-<id>` and deleted when it is dropped, so tests and
/// runs at once don't see each other's repositories.
///
/// With `HOD_RECORD_FIXTURES` set, the test gets a fresh container instead,
/// removed when dropped, and its users keep their plain names (`hod`,
/// `other`): the recorded payloads hold them.
pub struct ForgejoServer {
    /// Its URL, `http://127.0.0.1:<port>`.
    pub url: String,
    /// The user's API token.
    pub token: String,
    /// The user's login, which owns the repositories this makes:
    /// `hod-<id>`, or `hod` in a fresh container.
    pub owner: String,
    container: String,
    /// Appended to user names: `-<id>` in the shared container.
    suffix: String,
    /// Whether the container is this test's own, removed when dropped.
    fresh: bool,
    /// Users created, deleted when dropped from a shared container.
    users: std::sync::Mutex<Vec<String>>,
    http: reqwest::Client,
}

/// The port of the shared test Forgejo (next to the test Postgres's 54330).
pub const FORGEJO_PORT: u16 = 54331;
const FORGEJO_CONTAINER: &str = "hod-test-forgejo";
const FORGEJO_IMAGE_LABEL: &str = "sh.hod.forgejo-image";

impl ForgejoServer {
    /// Starts one, or reuses the shared one, or returns `None` when Docker
    /// isn't available (panicking instead if `HOD_REQUIRE_DOCKER` is set).
    pub async fn start() -> Option<ForgejoServer> {
        if !hod_executor_available() {
            return None;
        }
        let fresh = std::env::var_os("HOD_RECORD_FIXTURES").is_some_and(|v| !v.is_empty());
        let (container, port, suffix) = if fresh {
            let port = std::net::TcpListener::bind("127.0.0.1:0")
                .unwrap()
                .local_addr()
                .unwrap()
                .port();
            let container = format!("hod-test-forgejo-{}", Uuid::now_v7().simple());
            forgejo_container(&container, port).unwrap_or_else(|e| panic!("starting Forgejo: {e}"));
            (container, port, String::new())
        } else {
            shared_forgejo();
            let suffix = format!("-{}", short_id());
            (FORGEJO_CONTAINER.to_string(), FORGEJO_PORT, suffix)
        };
        let url = format!("http://127.0.0.1:{port}");
        let mut server = ForgejoServer {
            url: url.clone(),
            token: String::new(),
            owner: String::new(),
            container: container.clone(),
            suffix,
            fresh,
            users: Default::default(),
            http: hod_tls::client(),
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
        loop {
            let ok = server
                .http
                .get(format!("{url}/api/healthz"))
                .send()
                .await
                .is_ok_and(|r| r.status().is_success());
            if ok {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "Forgejo didn't start: docker logs {container}"
            );
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        }
        // An admin only in a fresh container: Forgejo won't delete its last
        // admin, and the recorded payloads say the sender is one.
        (server.owner, server.token) = server.create_user("hod", fresh);
        Some(server)
    }

    /// Creates a user `<name>-<id>` (`<name>` in a fresh container);
    /// returns its login and an API token for it.
    pub fn create_user(&self, name: &str, admin: bool) -> (String, String) {
        let login = format!("{name}{}", self.suffix);
        let email = format!("--email={login}@localhost.invalid");
        let username = format!("--username={login}");
        let mut args = vec![
            "exec",
            self.container.as_str(),
            "forgejo",
            "admin",
            "user",
            "create",
            username.as_str(),
            email.as_str(),
            "--random-password",
            "--access-token",
            "--access-token-name=test",
            "--access-token-scopes=all",
            "--must-change-password=false",
        ];
        if admin {
            args.push("--admin");
        }
        let out = docker(&args).unwrap_or_else(|e| panic!("creating user {login}: {e}"));
        self.users.lock().unwrap().push(login.clone());
        let token = out
            .lines()
            .find_map(|l| l.strip_prefix("Access token was successfully created... "))
            .unwrap_or_else(|| panic!("no token in: {out}"))
            .trim()
            .to_string();
        (login, token)
    }

    /// Calls the API as `token`; panics unless it answers 2xx. Returns the
    /// JSON body (`null` when empty).
    pub async fn api_as(
        &self,
        token: &str,
        method: reqwest::Method,
        path: &str,
        body: Option<serde_json::Value>,
    ) -> serde_json::Value {
        let mut r = self
            .http
            .request(method.clone(), format!("{}/api/v1{path}", self.url))
            .header("authorization", format!("token {token}"));
        if let Some(b) = body {
            r = r.json(&b);
        }
        let r = r.send().await.unwrap();
        let status = r.status();
        let text = r.text().await.unwrap();
        assert!(status.is_success(), "{method} {path}: {status} {text}");
        if text.trim().is_empty() {
            serde_json::Value::Null
        } else {
            serde_json::from_str(&text).unwrap()
        }
    }

    /// Calls the API as the admin.
    pub async fn api(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<serde_json::Value>,
    ) -> serde_json::Value {
        self.api_as(&self.token, method, path, body).await
    }

    /// Creates the public repository `<owner>/<name>` with default branch
    /// `trunk`; returns its clone URL.
    pub async fn create_repo(&self, name: &str) -> String {
        self.new_repo(name, false).await
    }

    /// Creates the private repository `<owner>/<name>` with default branch
    /// `trunk`; returns its clone URL.
    pub async fn create_private_repo(&self, name: &str) -> String {
        self.new_repo(name, true).await
    }

    async fn new_repo(&self, name: &str, private: bool) -> String {
        let r = self
            .api(
                reqwest::Method::POST,
                "/user/repos",
                Some(
                    serde_json::json!({"name": name, "private": private, "default_branch": "trunk"}),
                ),
            )
            .await;
        r["clone_url"].as_str().unwrap().to_string()
    }

    /// Adds a webhook to `owner/repo` for push and pull request events,
    /// signed with `secret`.
    pub async fn add_webhook(&self, repo: &str, url: &str, secret: &str) {
        self.api(
            reqwest::Method::POST,
            &format!("/repos/{repo}/hooks"),
            Some(serde_json::json!({
                "type": "forgejo",
                "config": {"url": url, "content_type": "json", "secret": secret},
                "events": ["push", "pull_request"],
                "active": true,
            })),
        )
        .await;
    }

    /// Pushes `refspec` from the local repository `repo` to `url` as
    /// `token`.
    pub fn push(&self, repo: &GitRepo, url: &str, token: &str, refspec: &str) {
        repo.git(&[
            "-c",
            &format!("http.extraHeader=Authorization: token {token}"),
            "push",
            "--quiet",
            "--force",
            url,
            refspec,
        ]);
    }

    /// The latest commit status of each context on `sha` in `owner/repo`
    /// (Forgejo's combined status): context, state and description.
    pub async fn statuses(&self, repo: &str, sha: &str) -> Vec<(String, String, String)> {
        let r = self
            .api(
                reqwest::Method::GET,
                &format!("/repos/{repo}/commits/{sha}/status"),
                None,
            )
            .await;
        r["statuses"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| {
                (
                    s["context"].as_str().unwrap_or_default().to_string(),
                    s["status"].as_str().unwrap_or_default().to_string(),
                    s["description"].as_str().unwrap_or_default().to_string(),
                )
            })
            .collect()
    }
}

impl Drop for ForgejoServer {
    fn drop(&mut self) {
        if self.fresh {
            let _ = docker(["rm", "--force", "--volumes", &self.container]);
            return;
        }
        // Newest first: a fork goes before the repository it came from.
        let users = std::mem::take(&mut *self.users.lock().unwrap());
        for user in users.iter().rev() {
            let username = format!("--username={user}");
            let _ = docker([
                "exec",
                &self.container,
                "forgejo",
                "admin",
                "user",
                "delete",
                "--purge",
                &username,
            ]);
        }
    }
}

/// Starts a Forgejo container `name` listening on `port`.
fn forgejo_container(name: &str, port: u16) -> Result<String, String> {
    let url = format!("http://127.0.0.1:{port}");
    let env = [
        format!("FORGEJO__server__HTTP_PORT={port}"),
        "FORGEJO__server__HTTP_ADDR=127.0.0.1".into(),
        format!("FORGEJO__server__ROOT_URL={url}/"),
        "FORGEJO__security__INSTALL_LOCK=true".into(),
        "FORGEJO__server__DISABLE_SSH=true".into(),
        "FORGEJO__server__START_SSH_SERVER=false".into(),
        "FORGEJO__database__DB_TYPE=sqlite3".into(),
        "FORGEJO__service__DISABLE_REGISTRATION=true".into(),
        "FORGEJO__webhook__ALLOWED_HOST_LIST=loopback".into(),
        // Hod test servers with TLS use a throwaway CA.
        "FORGEJO__webhook__SKIP_TLS_VERIFY=true".into(),
        // Deliver webhooks at once rather than in batches.
        "FORGEJO__queue__TYPE=channel".into(),
    ];
    let mut args = vec![
        "run".to_string(),
        "--detach".into(),
        "--name".into(),
        name.into(),
        "--label".into(),
        "sh.hod.test=true".into(),
        "--label".into(),
        format!("{FORGEJO_IMAGE_LABEL}={FORGEJO_IMAGE}"),
        "--network".into(),
        "host".into(),
    ];
    for e in env {
        args.extend(["--env".into(), e]);
    }
    args.push(FORGEJO_IMAGE.into());
    docker(&args)
}

/// What [`shared_container`] found.
enum Container {
    Running,
    Stopped,
    Missing,
}

/// The state of the shared test container `name`, once it is removed if it
/// was made from an image other than `image`, as its `label` says.
fn shared_container(name: &str, image: &str, label: &str) -> Container {
    let inspect = |format: &str| {
        docker(["inspect", "--format", format, name])
            .ok()
            .map(|s| s.trim().to_string())
    };
    let made_from = inspect(&format!("{{{{index .Config.Labels \"{label}\"}}}}"));
    if made_from.as_deref().is_some_and(|i| i != image) {
        let _ = docker(["rm", "--force", "--volumes", name]);
    }
    match inspect("{{.State.Running}}").as_deref() {
        Some("true") => Container::Running,
        Some(_) => Container::Stopped,
        None => Container::Missing,
    }
}

/// Makes sure the shared test Forgejo is running, from [`FORGEJO_IMAGE`]:
/// starts it if it is stopped, and replaces it if it runs another image.
fn shared_forgejo() {
    match shared_container(FORGEJO_CONTAINER, FORGEJO_IMAGE, FORGEJO_IMAGE_LABEL) {
        Container::Running => {}
        Container::Stopped => {
            let _ = docker(["start", FORGEJO_CONTAINER]);
        }
        // Another test may create it at the same moment: then this fails
        // on the name, and the container is there anyway.
        Container::Missing => {
            let _ = forgejo_container(FORGEJO_CONTAINER, FORGEJO_PORT);
        }
    }
}

/// Whether Docker answers, as `hod_executor::Docker::available_for_tests`
/// says (without the dependency).
fn hod_executor_available() -> bool {
    let ok = Command::new("docker")
        .args(["version", "--format", "{{.Server.Version}}"])
        .output()
        .is_ok_and(|o| o.status.success());
    if ok {
        return true;
    }
    if std::env::var_os("HOD_REQUIRE_DOCKER").is_some_and(|v| !v.is_empty()) {
        panic!("HOD_REQUIRE_DOCKER is set, but Docker isn't available");
    }
    eprintln!("skipping: Docker isn't available");
    false
}

fn docker<I, S>(args: I) -> Result<String, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<std::ffi::OsStr>,
{
    let out = Command::new("docker")
        .args(args)
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}
