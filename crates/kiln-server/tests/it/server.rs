//! kiln-server over HTTP, against a test database (kiln_store::testing).
//! Skipped when no Postgres is available.

use std::time::Duration;

use axum::http::Method;
use kiln_server::blobs::Blobs;
use kiln_server::testing::{TEST_TOKEN, TestOptions, TestServer};

const TOKEN: &str = TEST_TOKEN;

async fn start() -> Option<TestServer> {
    TestServer::start().await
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
async fn serves_https_with_its_certificate() {
    let Some(s) = TestServer::start_opts(TestOptions {
        tls: true,
        ..Default::default()
    })
    .await
    else {
        return;
    };
    assert!(s.url.starts_with("https://"), "{}", s.url);
    assert!(
        s.app.public_url.starts_with("https://"),
        "{}",
        s.app.public_url
    );
    let ca = std::fs::read(s.ca_cert.as_ref().unwrap()).unwrap();
    let c = reqwest::Client::builder()
        .add_root_certificate(reqwest::Certificate::from_pem(&ca).unwrap())
        .build()
        .unwrap();
    let r = c.get(format!("{}/healthz", s.url)).send().await.unwrap();
    assert_eq!(r.status(), 200);
    // Without the CA, or in plain http, nothing.
    assert!(reqwest::get(format!("{}/healthz", s.url)).await.is_err());
    let plain = s.url.replacen("https://", "http://", 1);
    let r = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap()
        .get(format!("{plain}/healthz"))
        .send()
        .await;
    assert!(r.is_err() || !r.unwrap().status().is_success());
}

#[tokio::test]
async fn server_info_needs_the_admin_token() {
    let Some(s) = start().await else { return };
    let c = reqwest::Client::new();
    let call = |token: Option<&str>| {
        let mut r = c.get(format!("{}/api/v1/server", s.url));
        if let Some(t) = token {
            r = r.bearer_auth(t);
        }
        r.send()
    };
    assert_eq!(call(None).await.unwrap().status(), 401);
    assert_eq!(call(Some("not-the-token")).await.unwrap().status(), 403);
    let ok = call(Some(TOKEN)).await.unwrap();
    assert_eq!(ok.status(), 200);
    let info: kiln_api::ServerInfo = ok.json().await.unwrap();
    assert_eq!(info.org, "acme");
    assert!(!info.version.is_empty());
    assert!(
        info.source.starts_with(kiln_server::SOURCE_REPOSITORY),
        "{}",
        info.source
    );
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
    // Change the signature's last hex digit (to another digit, always).
    let last = if get.ends_with('0') { "1" } else { "0" };
    let tampered = format!("{}{last}", &get[..get.len() - 1]);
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

#[tokio::test]
async fn runner_downloads_are_public_and_match_their_checksums() {
    use sha2::{Digest, Sha256};
    let dir = std::env::temp_dir().join(format!("kiln-test-runners-{}", uuid::Uuid::now_v7()));
    let target = "x86_64-unknown-linux-musl";
    std::fs::create_dir_all(dir.join(target)).unwrap();
    let binary: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
    std::fs::write(dir.join(target).join("kiln-runner"), &binary).unwrap();
    let Some(s) = TestServer::start_opts(TestOptions {
        runner_downloads: Some(dir.clone()),
        ..Default::default()
    })
    .await
    else {
        return;
    };
    let c = reqwest::Client::new();
    // No token.
    let list: kiln_api::RunnerDownloads = c
        .get(format!("{}/api/v1/runner-downloads", s.url))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(!list.version.is_empty());
    assert_eq!(list.downloads.len(), 1);
    let d = &list.downloads[0];
    assert_eq!(d.target, target);
    assert_eq!(d.size, binary.len() as u64);
    let r = c
        .get(format!("{}/api/v1/runner-downloads/{target}", s.url))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(r.headers()["content-type"], "application/octet-stream");
    let body = r.bytes().await.unwrap();
    assert_eq!(hex::encode(Sha256::digest(&body)), d.sha256);
    for missing in [
        "aarch64-unknown-linux-musl",
        "..",
        "x86_64-unknown-linux-musl%2F..%2F..",
    ] {
        let r = c
            .get(format!("{}/api/v1/runner-downloads/{missing}", s.url))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 404, "{missing}");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

#[tokio::test]
async fn a_server_without_runner_builds_lists_none() {
    let Some(s) = start().await else { return };
    let list: kiln_api::RunnerDownloads =
        reqwest::get(format!("{}/api/v1/runner-downloads", s.url))
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
    assert!(list.downloads.is_empty());
}

#[tokio::test]
async fn a_request_that_never_finishes_holds_a_stop_only_until_the_deadline() {
    use tokio::io::AsyncWriteExt;
    for tls in [false, true] {
        let Some(mut s) = TestServer::start_opts(TestOptions {
            tls,
            shutdown_timeout: Duration::from_secs(1),
            ..Default::default()
        })
        .await
        else {
            return;
        };
        let addr = s.url.split("://").nth(1).unwrap().to_string();
        // Plain http: a PUT whose body never comes. https: a connection that
        // never even finishes its handshake.
        let mut c = tokio::net::TcpStream::connect(&addr).await.unwrap();
        if !tls {
            c.write_all(
                b"PUT /blobs/x?exp=1&sig=0 HTTP/1.1\r\nHost: x\r\nContent-Length: 100\r\n\r\nab",
            )
            .await
            .unwrap();
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        let (done, took) = s.stop().await;
        done.unwrap();
        assert!(
            took < Duration::from_secs(4),
            "tls {tls}: stopping took {took:?}, past the 1 s deadline"
        );
        drop(c);
    }
}
