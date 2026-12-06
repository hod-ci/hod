//! The SSRF guard on repository fetches (design/public-exposure.md,
//! section 7): a repository URL not on a configured forge reaches only
//! public addresses and those `HOD_OUTBOUND_ALLOW` allows, with a fixed
//! text for refusals, and follows no redirects. Skipped when no Postgres
//! is available.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use hod_api::Problem;
use hod_server::testing::{TEST_TOKEN, TestOptions, TestServer};
use reqwest::StatusCode;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const REFUSED: &str = "resolves to an address Hod doesn't fetch from (private, loopback or link-local); see HOD_OUTBOUND_ALLOW";

async fn server(outbound_allow: &str) -> Option<TestServer> {
    TestServer::start_opts(TestOptions {
        git_protocols: "http".into(),
        outbound_allow: outbound_allow.into(),
        ..Default::default()
    })
    .await
}

/// A local TCP server that counts the connections it accepts, and answers
/// each request with `reply`, or closes it unanswered.
struct Listener {
    port: u16,
    hits: Arc<AtomicUsize>,
}

async fn listen(reply: Option<String>) -> Listener {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    let hits = Arc::new(AtomicUsize::new(0));
    let counted = hits.clone();
    tokio::spawn(async move {
        while let Ok((mut conn, _)) = l.accept().await {
            counted.fetch_add(1, Ordering::SeqCst);
            let reply = reply.clone();
            tokio::spawn(async move {
                let Some(reply) = reply else { return };
                // The request's head, then the reply.
                let mut buf = Vec::new();
                let mut chunk = [0u8; 1024];
                while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    match conn.read(&mut chunk).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => buf.extend_from_slice(&chunk[..n]),
                    }
                }
                let _ = conn.write_all(reply.as_bytes()).await;
            });
        }
    });
    Listener { port, hits }
}

/// Triggers a run of `repo_url`'s `main`, which must fail to fetch: the
/// problem's detail.
async fn trigger(s: &TestServer, repo_url: &str) -> String {
    let r = hod_tls::client()
        .post(format!("{}/api/v1/orgs/acme/runs", s.url))
        .bearer_auth(TEST_TOKEN)
        .json(&json!({"repo_url": repo_url, "ref": "main"}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::UNPROCESSABLE_ENTITY, "{repo_url}");
    r.json::<Problem>().await.unwrap().detail
}

#[tokio::test]
async fn private_addresses_are_refused_with_a_fixed_text() {
    let Some(s) = server("").await else { return };
    let repo = listen(None).await;
    let port = repo.port;
    for (url, host) in [
        (format!("http://127.0.0.1:{port}/x"), "127.0.0.1"),
        (format!("http://localhost:{port}/x"), "localhost"),
        // Cloud metadata, by address.
        (
            "http://169.254.169.254/latest".to_string(),
            "169.254.169.254",
        ),
    ] {
        assert_eq!(trigger(&s, &url).await, format!("{host} {REFUSED}"));
    }
    assert_eq!(repo.hits.load(Ordering::SeqCst), 0, "nothing connected");
}

#[tokio::test]
async fn schedule_checks_refuse_private_addresses_too() {
    let Some(s) = server("").await else { return };
    let repo = listen(None).await;
    let url = format!("http://127.0.0.1:{}/x", repo.port);
    let target = hod_server::trigger::resolve(&s.app, hod_server::trigger::Target::Url(&url))
        .await
        .unwrap();
    let warnings = hod_server::trigger::check_schedule(&s.app, &target, "main", "nightly")
        .await
        .unwrap();
    assert_eq!(warnings, [format!("127.0.0.1 {REFUSED}")]);
    assert_eq!(repo.hits.load(Ordering::SeqCst), 0, "nothing connected");
}

#[tokio::test]
async fn allowed_addresses_are_fetched() {
    let Some(s) = server("127.0.0.0/8, ::1").await else {
        return;
    };
    let repo = listen(None).await;
    let detail = trigger(&s, &format!("http://localhost:{}/x", repo.port)).await;
    assert!(!detail.contains("HOD_OUTBOUND_ALLOW"), "{detail}");
    assert!(repo.hits.load(Ordering::SeqCst) > 0, "connected");
}

#[tokio::test]
async fn redirects_are_not_followed() {
    let Some(s) = server("127.0.0.0/8").await else {
        return;
    };
    let target = listen(None).await;
    let redirect = listen(Some(format!(
        "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{}/y/info/refs?service=git-upload-pack\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        target.port
    )))
    .await;
    let detail = trigger(&s, &format!("http://127.0.0.1:{}/x", redirect.port)).await;
    assert!(!detail.contains("HOD_OUTBOUND_ALLOW"), "{detail}");
    assert!(redirect.hits.load(Ordering::SeqCst) > 0, "asked");
    assert_eq!(
        target.hits.load(Ordering::SeqCst),
        0,
        "not followed: {detail}"
    );
}
