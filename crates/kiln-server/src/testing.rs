//! Helpers for tests of the server and its clients.

use std::path::{Path, PathBuf};
use std::process::Command;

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
            "KILN_GIT_PROTOCOLS" => Some("file".into()),
            "KILN_RUNNER_TOKEN" => Some(TEST_RUNNER_TOKEN.into()),
            _ => None,
        })
        .unwrap();
        let mut app = crate::App::new(store, &config).await.unwrap();
        app.runner = settings;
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
