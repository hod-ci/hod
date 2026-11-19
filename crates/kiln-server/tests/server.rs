//! kiln-server over HTTP, against a test database (kiln_store::testing).
//! Skipped when no Postgres is available.

use std::sync::Arc;

use kiln_server::{App, Config};

const TOKEN: &str = "test-admin-token-0123456789abcdef";

/// A running server on a random port, and its base URL.
struct Running {
    url: String,
    _shutdown: tokio::sync::oneshot::Sender<()>,
}

async fn start() -> Option<Running> {
    let store = kiln_store::testing::database().await?;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let config = Config::load(None, |k| match k {
        "DATABASE_URL" => Some("unused: the test passes its own store".into()),
        "KILN_ADMIN_TOKEN" => Some(TOKEN.into()),
        "KILN_LISTEN" => Some(addr.to_string()),
        "KILN_ORG" => Some("acme".into()),
        _ => None,
    })
    .unwrap();
    let app = Arc::new(App::new(store, &config).await.unwrap());
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(kiln_server::serve(app, listener, async {
        let _ = rx.await;
    }));
    Some(Running {
        url: format!("http://{addr}"),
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
