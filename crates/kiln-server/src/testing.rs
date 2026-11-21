//! Helpers for tests of the server and its clients.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use kiln_forge::{
    BoxFuture, CommitStatus, Forge, ForgeInfo, Forgejo, HeaderMap, Hook, RepoRef, StatusError,
    WebhookError,
};
use uuid::Uuid;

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
            "kiln-fixture-{name}-{}-{}",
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
        for (path, content) in files {
            let p = self.dir.join(path);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, content).unwrap();
        }
        self.git(&["add", "-A"]);
        self.git(&["commit", "--quiet", "--allow-empty", "-m", "commit"]);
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
/// (`kiln_store::testing::database`), blob storage in a temporary directory,
/// org `acme`, admin token [`TEST_TOKEN`], runner token
/// [`TEST_RUNNER_TOKEN`], `file://` repositories allowed, and short runner
/// timings ([`TestServer::settings`]). Stops when dropped.
pub struct TestServer {
    /// Base URL, `http://127.0.0.1:<port>`.
    pub url: String,
    /// The server's state.
    pub app: std::sync::Arc<crate::App>,
    blobs: PathBuf,
    _shutdown: tokio::sync::oneshot::Sender<()>,
}

/// The admin token of a [`TestServer`].
pub const TEST_TOKEN: &str = "test-admin-token-0123456789abcdef";
/// The runner registration token of a [`TestServer`].
pub const TEST_RUNNER_TOKEN: &str = "test-runner-token-0123456789abcdef";

impl TestServer {
    /// Starts a server, or returns `None` when no Postgres is available (see
    /// `kiln_store::testing::database`).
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
        let store = kiln_store::testing::database().await?;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let blobs = std::env::temp_dir().join(format!("kiln-test-blobs-{}", Uuid::now_v7()));
        std::fs::create_dir_all(&blobs).unwrap();
        let storage = format!("file://{}", blobs.display());
        let config = crate::Config::load(None, |k| match k {
            "KILN_STORAGE" => Some(storage.clone()),
            "DATABASE_URL" => Some("unused: the test passes its own store".into()),
            "KILN_ADMIN_TOKEN" => Some(TEST_TOKEN.into()),
            "KILN_LISTEN" => Some(addr.to_string()),
            "KILN_ORG" => Some("acme".into()),
            "KILN_GIT_PROTOCOLS" => Some(opts.git_protocols.clone()),
            "KILN_FORGEJO_URL" => opts.forgejo.as_ref().map(|f| f.0.clone()),
            "KILN_FORGEJO_TOKEN" => opts.forgejo.as_ref().map(|f| f.1.clone()),
            "KILN_FORGEJO_WEBHOOK_SECRET" => opts.forgejo.as_ref().map(|f| f.2.clone()),
            "KILN_RUNNER_TOKEN" => Some(TEST_RUNNER_TOKEN.into()),
            _ => None,
        })
        .unwrap();
        let mut app = crate::App::new(store, &config).await.unwrap();
        app.runner = settings;
        app.forge_settings = opts.forge_settings;
        if let Some(forge) = opts.forge {
            app.forge = Some(forge);
        }
        let app = std::sync::Arc::new(app);
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(crate::serve(app.clone(), listener, async {
            let _ = rx.await;
        }));
        Some(TestServer {
            url: format!("http://{addr}"),
            app,
            blobs,
            _shutdown: tx,
        })
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.blobs);
    }
}

/// How to start a [`TestServer`].
pub struct TestOptions {
    /// Runner timings.
    pub runner: crate::runners::RunnerSettings,
    /// `KILN_GIT_PROTOCOLS`: `file` by default.
    pub git_protocols: String,
    /// A Forgejo to configure: URL, token, webhook secret.
    pub forgejo: Option<(String, String, String)>,
    /// A forge to use instead of the configured one, such as [`TestForge`].
    pub forge: Option<Arc<dyn Forge>>,
    /// Webhook and status timings: short ones by default.
    pub forge_settings: crate::forges::ForgeSettings,
}

impl Default for TestOptions {
    fn default() -> Self {
        use std::time::Duration;
        TestOptions {
            runner: TestServer::settings(),
            git_protocols: "file".into(),
            forgejo: None,
            forge: None,
            forge_settings: crate::forges::ForgeSettings {
                poll: Duration::from_millis(200),
                delivery_lease: Duration::from_secs(30),
                fetch_retries: vec![Duration::from_millis(200), Duration::from_millis(200)],
                status_lease: Duration::from_secs(5),
                status_backoff_max: Duration::from_millis(500),
                ..Default::default()
            },
        }
    }
}

/// The webhook secret of a [`TestForge`].
pub const TEST_WEBHOOK_SECRET: &str = "test-webhook-secret-0123456789abcdef";

/// A forge for server tests: webhooks are parsed and signed as Forgejo's,
/// its repositories are local `file://` ones under [`TestForge::root`], and
/// the statuses it is sent are recorded.
pub struct TestForge {
    forgejo: Forgejo,
    root: PathBuf,
    url: String,
    /// Statuses posted, in order: repository, commit, status.
    pub posted: Mutex<Vec<(String, String, CommitStatus)>>,
    /// Errors to answer posts with, first to last, before accepting them.
    pub failures: Mutex<Vec<StatusError>>,
}

impl TestForge {
    /// A forge with an empty directory for repositories.
    pub fn new() -> Arc<TestForge> {
        let root = std::env::temp_dir().join(format!("kiln-forge-{}", Uuid::now_v7()));
        std::fs::create_dir_all(&root).unwrap();
        let url = format!("file://{}", root.display());
        Arc::new(TestForge {
            forgejo: Forgejo::new(&url, "token", TEST_WEBHOOK_SECRET),
            root,
            url,
            posted: Mutex::new(Vec::new()),
            failures: Mutex::new(Vec::new()),
        })
    }

    /// Where its repositories are.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// A repository `owner/name` on it, like [`GitRepo::new`].
    pub fn repo(&self, owner: &str, name: &str, files: &[(&str, &str)]) -> GitRepo {
        GitRepo::at(self.root.join(owner).join(format!("{name}.git")), files)
    }

    /// The clone URL of `owner/name`.
    pub fn clone_url(&self, owner: &str, name: &str) -> String {
        format!("{}/{owner}/{name}.git", self.url)
    }

    /// The statuses posted so far.
    pub fn posted(&self) -> Vec<(String, String, CommitStatus)> {
        self.posted.lock().unwrap().clone()
    }
}

impl Drop for TestForge {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

impl Forge for TestForge {
    fn kind(&self) -> &'static str {
        self.forgejo.kind()
    }

    fn verify(&self, headers: &HeaderMap, body: &[u8]) -> Result<(), WebhookError> {
        self.forgejo.verify(headers, body)
    }

    fn delivery_id(&self, headers: &HeaderMap) -> Result<String, WebhookError> {
        self.forgejo.delivery_id(headers)
    }

    fn event_name(&self, headers: &HeaderMap) -> Result<String, WebhookError> {
        self.forgejo.event_name(headers)
    }

    fn parse(&self, event: &str, body: &[u8]) -> Result<Hook, WebhookError> {
        self.forgejo.parse(event, body)
    }

    fn repo_for_url(&self, url: &str) -> Option<RepoRef> {
        self.forgejo.repo_for_url(url)
    }

    fn set_status<'a>(
        &'a self,
        repo: &'a RepoRef,
        sha: &'a str,
        status: &'a CommitStatus,
    ) -> BoxFuture<'a, Result<(), StatusError>> {
        Box::pin(async move {
            let mut failures = self.failures.lock().unwrap();
            if !failures.is_empty() {
                return Err(failures.remove(0));
            }
            drop(failures);
            self.posted
                .lock()
                .unwrap()
                .push((repo.to_string(), sha.to_string(), status.clone()));
            Ok(())
        })
    }

    fn probe(&self) -> BoxFuture<'_, Result<ForgeInfo, StatusError>> {
        Box::pin(async {
            Ok(ForgeInfo {
                version: "test".into(),
                user: "kiln".into(),
            })
        })
    }
}

/// Sends a signed Forgejo webhook to `server`.
pub async fn deliver(
    server: &TestServer,
    event: &str,
    delivery: &str,
    payload: &serde_json::Value,
) -> reqwest::Response {
    let body = serde_json::to_vec(payload).unwrap();
    reqwest::Client::new()
        .post(format!("{}/api/v1/orgs/acme/webhooks/forgejo", server.url))
        .header("content-type", "application/json")
        .header("x-forgejo-event", event)
        .header("x-forgejo-delivery", delivery)
        .header(
            "x-forgejo-signature",
            kiln_forge::forgejo_signature(TEST_WEBHOOK_SECRET, &body),
        )
        .body(body)
        .send()
        .await
        .unwrap()
}
