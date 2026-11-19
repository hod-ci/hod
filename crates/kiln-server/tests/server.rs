//! kiln-server over HTTP, against a test database (kiln_store::testing).
//! Skipped when no Postgres is available.

use std::sync::Arc;
use std::time::Duration;

use axum::http::Method;
use kiln_server::blobs::Blobs;
use kiln_server::{App, Config};

const TOKEN: &str = "test-admin-token-0123456789abcdef";

/// A running server on a random port, and its base URL.
struct Running {
    url: String,
    app: Arc<App>,
    _blobs: TempDir,
    _shutdown: tokio::sync::oneshot::Sender<()>,
}

async fn start() -> Option<Running> {
    let store = kiln_store::testing::database().await?;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let blobs = TempDir::new(&format!("blobs-{}", addr.port()));
    let storage = format!("file://{}", blobs.0.display());
    let config = Config::load(None, |k| match k {
        "KILN_STORAGE" => Some(storage.clone()),
        "DATABASE_URL" => Some("unused: the test passes its own store".into()),
        "KILN_ADMIN_TOKEN" => Some(TOKEN.into()),
        "KILN_LISTEN" => Some(addr.to_string()),
        "KILN_ORG" => Some("acme".into()),
        _ => None,
    })
    .unwrap();
    let app = Arc::new(App::new(store, &config).await.unwrap());
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(kiln_server::serve(app.clone(), listener, async {
        let _ = rx.await;
    }));
    Some(Running {
        url: format!("http://{addr}"),
        app,
        _blobs: blobs,
        _shutdown: tx,
    })
}

#[tokio::test]
async fn health_checks() {
    let Some(s) = start().await else { return };
    let c = reqwest::Client::new();
    for path in ["/healthz", "/readyz"] {
        let r = c.get(format!("{}{path}", s.url)).send().await.unwrap();
        assert_eq!(r.status(), 200, "{path}");
        assert_eq!(r.text().await.unwrap(), "ok");
    }
}

#[tokio::test]
async fn server_info_needs_the_admin_token() {
    let Some(s) = start().await else { return };
    let c = reqwest::Client::new();
    let call = |token: Option<&str>| {
        let mut r = c
            .post(format!("{}/kiln.v1.ServerService/GetServerInfo", s.url))
            .header("content-type", "application/json")
            .body("{}");
        if let Some(t) = token {
            r = r.bearer_auth(t);
        }
        r.send()
    };
    let none = call(None).await.unwrap();
    assert_eq!(none.status(), 401);
    let wrong = call(Some("not-the-token")).await.unwrap();
    assert_eq!(wrong.status(), 403);
    let ok = call(Some(TOKEN)).await.unwrap();
    assert_eq!(ok.status(), 200);
    let body = ok.text().await.unwrap();
    assert!(body.contains("\"org\":\"acme\""), "{body}");
    assert!(body.contains("\"version\":"), "{body}");
}

/// A directory removed when dropped.
struct TempDir(std::path::PathBuf);

impl TempDir {
    fn new(name: &str) -> TempDir {
        let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        TempDir(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[tokio::test]
async fn signed_urls_round_trip_a_large_blob() {
    let Some(s) = start().await else { return };
    let key = Blobs::key(s.app.org, "outputs/build.tar").unwrap();
    assert!(
        key.starts_with(&s.app.org.to_string()),
        "keys start with the org"
    );
    let ttl = Duration::from_secs(60);
    let put = s.app.blobs.url(Method::PUT, &key, ttl).await.unwrap();
    let get = s.app.blobs.url(Method::GET, &key, ttl).await.unwrap();
    assert!(put.starts_with(&format!("{}/blobs/", s.url)), "{put}");

    let data: Vec<u8> = (0..20 * 1024 * 1024u32).map(|i| (i % 251) as u8).collect();
    let c = reqwest::Client::new();
    let r = c.put(&put).body(data.clone()).send().await.unwrap();
    assert_eq!(r.status(), 201);
    let r = c.get(&get).send().await.unwrap();
    assert_eq!(r.status(), 200);
    let got = r.bytes().await.unwrap();
    assert_eq!(got.len(), data.len());
    assert!(got == data, "the blob comes back unchanged");

    let missing = Blobs::key(s.app.org, "nothing-here").unwrap();
    let url = s.app.blobs.url(Method::GET, &missing, ttl).await.unwrap();
    assert_eq!(c.get(&url).send().await.unwrap().status(), 404);
}

#[tokio::test]
async fn bad_blob_urls_are_refused() {
    let Some(s) = start().await else { return };
    let c = reqwest::Client::new();
    let key = Blobs::key(s.app.org, "a.txt").unwrap();
    let ttl = Duration::from_secs(60);
    let put = s.app.blobs.url(Method::PUT, &key, ttl).await.unwrap();
    assert_eq!(c.put(&put).body("x").send().await.unwrap().status(), 201);
    let get = s.app.blobs.url(Method::GET, &key, ttl).await.unwrap();

    // A PUT URL doesn't allow GET, and the reverse.
    assert_eq!(c.get(&put).send().await.unwrap().status(), 403);
    assert_eq!(c.put(&get).body("y").send().await.unwrap().status(), 403);
    // Tampered signature, another key with the same signature.
    let tampered = format!("{}0", &get[..get.len() - 1]);
    assert_eq!(c.get(&tampered).send().await.unwrap().status(), 403);
    let other = get.replace("a.txt", "b.txt");
    assert_eq!(c.get(&other).send().await.unwrap().status(), 403);
    // Expired.
    let expired = s
        .app
        .blobs
        .url(Method::GET, &key, Duration::ZERO)
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert_eq!(c.get(&expired).send().await.unwrap().status(), 403);
    // Escaping the storage directory. Sent raw: HTTP clients resolve "%2E%2E"
    // themselves, but an attacker's needn't.
    let escape = format!(
        "GET /blobs/{}/%2E%2E/%2E%2E/etc/passwd?exp=9999999999&sig=00 HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
        s.app.org
    );
    assert!(raw(&s.url, &escape).await.starts_with("HTTP/1.1 403"));
    // No signature at all.
    let bare = format!("{}/blobs/{key}", s.url);
    assert_ne!(c.get(&bare).send().await.unwrap().status(), 200);
    assert!(Blobs::key(s.app.org, "../x").is_err());
}

/// Sends a raw HTTP request and returns the response's text.
async fn raw(base: &str, request: &str) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let addr = base.trim_start_matches("http://");
    let mut conn = tokio::net::TcpStream::connect(addr).await.unwrap();
    conn.write_all(request.as_bytes()).await.unwrap();
    let mut out = String::new();
    conn.read_to_string(&mut out).await.unwrap();
    out
}
