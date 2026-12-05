//! hod-server over HTTP, against a test database (hod_store::testing).
//! Skipped when no Postgres is available.

use std::time::Duration;

use hod_server::blobs::Blobs;
use hod_server::testing::{TEST_TOKEN, TestOptions, TestServer, TestStorage};

const TOKEN: &str = TEST_TOKEN;

async fn start() -> Option<TestServer> {
    TestServer::start().await
}

#[tokio::test]
async fn health_checks() {
    let Some(s) = start().await else { return };
    let c = hod_tls::client();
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
    let tls = hod_tls::client_config(s.ca_cert.as_deref()).unwrap();
    let c = hod_tls::http(Some(tls)).unwrap().build().unwrap();
    let r = c.get(format!("{}/healthz", s.url)).send().await.unwrap();
    assert_eq!(r.status(), 200);
    // Without the CA, or in plain http, nothing.
    assert!(
        hod_tls::client()
            .get(format!("{}/healthz", s.url))
            .send()
            .await
            .is_err()
    );
    let plain = s.url.replacen("https://", "http://", 1);
    let r = hod_tls::http(None)
        .unwrap()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap()
        .get(format!("{plain}/healthz"))
        .send()
        .await;
    assert!(r.is_err() || !r.unwrap().status().is_success());
}

#[tokio::test]
async fn server_info_is_open_to_anyone_but_a_wrong_token() {
    let Some(s) = start().await else { return };
    let c = hod_tls::client();
    let call = |token: Option<&str>| {
        let mut r = c.get(format!("{}/api/v1/server", s.url));
        if let Some(t) = token {
            r = r.bearer_auth(t);
        }
        r.send()
    };
    // Signed out too: the web UI links to the source for everyone
    // (AGPL-3.0, section 13).
    assert_eq!(call(None).await.unwrap().status(), 200);
    assert_eq!(call(Some("not-the-token")).await.unwrap().status(), 403);
    let ok = call(Some(TOKEN)).await.unwrap();
    assert_eq!(ok.status(), 200);
    let info: hod_api::ServerInfo = ok.json().await.unwrap();
    assert_eq!(info.org, "acme");
    assert!(!info.version.is_empty());
    assert!(
        info.source.starts_with(hod_server::SOURCE_REPOSITORY),
        "{}",
        info.source
    );
}

fn sha256_hex(data: &[u8]) -> String {
    use sha2::Digest;
    hex::encode(sha2::Sha256::digest(data))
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
    let data: Vec<u8> = (0..20 * 1024 * 1024u32).map(|i| (i % 251) as u8).collect();
    let put = s
        .app
        .blobs
        .put_url(&key, ttl, data.len() as u64, &sha256_hex(&data))
        .await
        .unwrap();
    let get = s.app.blobs.get_url(&key, ttl).await.unwrap();
    assert!(
        put.url.starts_with(&format!("{}/blobs/", s.url)),
        "{}",
        put.url
    );
    assert!(put.headers.is_empty());

    let c = hod_tls::client();
    let r = c.put(&put.url).body(data.clone()).send().await.unwrap();
    assert_eq!(r.status(), 201);
    let r = c.get(&get).send().await.unwrap();
    assert_eq!(r.status(), 200);
    // A download a browser won't sniff, show or run.
    assert_eq!(r.headers()["content-type"], "application/octet-stream");
    assert_eq!(r.headers()["content-disposition"], "attachment");
    assert!(
        r.headers()["content-security-policy"]
            .to_str()
            .unwrap()
            .starts_with("sandbox; ")
    );
    assert_eq!(r.headers()["cache-control"], "private, no-store");
    assert_security_headers("blob download", &r);
    let got = r.bytes().await.unwrap();
    assert_eq!(got.len(), data.len());
    assert!(got == data, "the blob comes back unchanged");

    let missing = Blobs::key(s.app.org, "nothing-here").unwrap();
    let url = s.app.blobs.get_url(&missing, ttl).await.unwrap();
    assert_eq!(c.get(&url).send().await.unwrap().status(), 404);
}

#[tokio::test]
async fn an_upload_url_takes_only_the_content_it_was_signed_for() {
    let Some(s) = start().await else { return };
    let c = hod_tls::client();
    let ttl = Duration::from_secs(60);
    let key = |name: &str| Blobs::key(s.app.org, name).unwrap();
    let url = |k: String, body: &'static [u8]| {
        let blobs = &s.app.blobs;
        async move {
            blobs
                .put_url(&k, ttl, body.len() as u64, &sha256_hex(body))
                .await
                .unwrap()
                .url
        }
    };
    let stored = |k: String| {
        let blobs = &s.app.blobs;
        async move { blobs.size(&k).await.unwrap() }
    };

    // One byte more than signed for: 413, with Content-Length and without
    // (a stream of unknown length).
    let u = url(key("big"), b"hello").await;
    assert_eq!(c.put(&u).body("hello!").send().await.unwrap().status(), 413);
    let chunks: Vec<Result<&'static [u8], std::io::Error>> = vec![Ok(b"hel"), Ok(b"lo!")];
    let stream = reqwest::Body::wrap_stream(futures_util::stream::iter(chunks));
    assert_eq!(c.put(&u).body(stream).send().await.unwrap().status(), 413);
    assert_eq!(stored(key("big")).await, None, "nothing is stored");
    // The right size, other bytes; fewer bytes.
    assert_eq!(c.put(&u).body("jello").send().await.unwrap().status(), 400);
    assert_eq!(c.put(&u).body("hell").send().await.unwrap().status(), 400);
    assert_eq!(stored(key("big")).await, None, "nothing is stored");
    // The content itself, twice: using the URL again can only write it
    // again.
    assert_eq!(c.put(&u).body("hello").send().await.unwrap().status(), 201);
    assert_eq!(c.put(&u).body("hello").send().await.unwrap().status(), 201);
    assert_eq!(stored(key("big")).await, Some(5));
    // A URL changed to allow more, or other content: its signature fails.
    let more = u.replace("size=5", "size=6");
    assert_eq!(
        c.put(&more).body("hello!").send().await.unwrap().status(),
        403
    );
    let other = u.replace(&sha256_hex(b"hello"), &sha256_hex(b"jello"));
    assert_eq!(
        c.put(&other).body("jello").send().await.unwrap().status(),
        403
    );
    // Without size and hash, it isn't an upload URL.
    let bare = u.replace(&format!("&size=5&sha256={}", sha256_hex(b"hello")), "");
    assert_eq!(
        c.put(&bare).body("hello").send().await.unwrap().status(),
        403
    );
}

#[tokio::test]
async fn bad_blob_urls_are_refused() {
    let Some(s) = start().await else { return };
    let c = hod_tls::client();
    let key = Blobs::key(s.app.org, "a.txt").unwrap();
    let ttl = Duration::from_secs(60);
    let put = s
        .app
        .blobs
        .put_url(&key, ttl, 1, &sha256_hex(b"x"))
        .await
        .unwrap()
        .url;
    assert_eq!(c.put(&put).body("x").send().await.unwrap().status(), 201);
    let get = s.app.blobs.get_url(&key, ttl).await.unwrap();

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
    let expired = s.app.blobs.get_url(&key, Duration::ZERO).await.unwrap();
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
    let dir = std::env::temp_dir().join(format!("hod-test-runners-{}", uuid::Uuid::now_v7()));
    let target = "x86_64-unknown-linux-musl";
    std::fs::create_dir_all(dir.join(target)).unwrap();
    let binary: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
    std::fs::write(dir.join(target).join("hod-runner"), &binary).unwrap();
    let Some(s) = TestServer::start_opts(TestOptions {
        runner_downloads: Some(dir.clone()),
        ..Default::default()
    })
    .await
    else {
        return;
    };
    let c = hod_tls::client();
    // No token.
    let list: hod_api::RunnerDownloads = c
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
    let list: hod_api::RunnerDownloads = hod_tls::client()
        .get(format!("{}/api/v1/runner-downloads", s.url))
        .send()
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

#[tokio::test]
async fn s3_upload_urls_take_only_the_content_they_were_signed_for() {
    let Some(s) = TestServer::start_opts(TestOptions {
        storage: TestStorage::Garage,
        ..Default::default()
    })
    .await
    else {
        return;
    };
    let c = hod_tls::client();
    let ttl = Duration::from_secs(60);
    let blobs = &s.app.blobs;
    let key = |name: &str| Blobs::key(s.app.org, name).unwrap();
    let put = |url: &str, headers: &[(String, String)], body: &'static str| {
        let mut req = c.put(url).body(body);
        for (name, value) in headers {
            req = req.header(name, value);
        }
        async move { req.send().await.unwrap().status().as_u16() }
    };

    let k = key("files/a.tar.gz");
    let up = blobs
        .put_url(&k, ttl, 5, &sha256_hex(b"hello"))
        .await
        .unwrap();
    assert!(
        up.url.starts_with("http://127.0.0.1:"),
        "S3's own URL: {}",
        up.url
    );
    assert_eq!(up.headers.len(), 1, "{:?}", up.headers);
    assert_eq!(up.headers[0].0, "x-amz-checksum-sha256");
    // Without the signed header, the request doesn't match its signature
    // (Garage says 400, S3 403).
    let refused = put(&up.url, &[], "hello").await;
    assert!((400..500).contains(&refused), "{refused}");
    // Other bytes of the same size, more bytes: the store refuses them.
    let refused = put(&up.url, &up.headers, "jello").await;
    assert!((400..500).contains(&refused), "{refused}");
    let refused = put(&up.url, &up.headers, "hello!").await;
    assert!((400..500).contains(&refused), "{refused}");
    assert_eq!(blobs.size(&k).await.unwrap(), None, "nothing is stored");
    // The content itself.
    assert_eq!(put(&up.url, &up.headers, "hello").await, 200);
    assert_eq!(blobs.size(&k).await.unwrap(), Some(5));
    let get = blobs.get_url(&k, ttl).await.unwrap();
    let got = c.get(&get).send().await.unwrap().text().await.unwrap();
    assert_eq!(got, "hello");
    assert_eq!(
        blobs.total_size(&key("files")).await.unwrap(),
        5,
        "sizes add up by prefix"
    );
}

#[tokio::test]
async fn other_paths_get_the_web_ui_and_unknown_api_paths_404() {
    let Some(s) = start().await else { return };
    let c = hod_tls::client();
    let r = c
        .get(format!("{}/acme/app/runs/1", s.url))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    assert!(
        r.headers()["content-security-policy"]
            .to_str()
            .unwrap()
            .contains("frame-ancestors 'none'")
    );
    let page = r.text().await.unwrap();
    // Without the `ui` feature, the page says so; with it, it's the app.
    assert!(
        page.contains("isn't built") || page.contains("<div id=\"root\">"),
        "{page}"
    );
    let r = c
        .get(format!("{}/api/v1/nope", s.url))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 404);
    assert_eq!(r.headers()["content-type"], "application/problem+json");
    let r = c.post(format!("{}/acme", s.url)).send().await.unwrap();
    assert_eq!(r.status(), 404);
}

/// Asserts the headers every response carries (design/public-exposure.md,
/// section 6), and `no-store` on `/api/` ones.
fn assert_security_headers(what: &str, r: &reqwest::Response) {
    let h = |name: &str| {
        r.headers()
            .get(name)
            .map(|v| v.to_str().unwrap().to_owned())
            .unwrap_or_else(|| panic!("{what}: no {name}: {:?}", r.headers()))
    };
    assert_eq!(h("x-content-type-options"), "nosniff", "{what}");
    assert!(
        ["same-origin", "no-referrer"].contains(&h("referrer-policy").as_str()),
        "{what}"
    );
    assert_eq!(h("cross-origin-opener-policy"), "same-origin", "{what}");
    assert_eq!(h("cross-origin-resource-policy"), "same-origin", "{what}");
    assert!(
        h("content-security-policy").contains("frame-ancestors 'none'"),
        "{what}"
    );
    assert_eq!(h("x-frame-options"), "DENY", "{what}");
    if r.url().path().starts_with("/api/") {
        assert_eq!(h("cache-control"), "no-store", "{what}");
    }
}

#[tokio::test]
async fn every_route_group_gets_security_headers() {
    let Some(s) = start().await else { return };
    let c = hod_tls::client();
    let get = |path: String| c.get(format!("{}{path}", s.url));
    let oidc = format!("/oidc/{}/.well-known/openid-configuration", s.app.org);
    let key = Blobs::key(s.app.org, "nothing-here").unwrap();
    let cases = [
        ("health check", get("/healthz".into()), 200),
        (
            "API",
            get("/api/v1/orgs/acme/projects".into()).bearer_auth(TOKEN),
            200,
        ),
        (
            "API without a token",
            get("/api/v1/orgs/acme/projects".into()),
            401,
        ),
        ("unknown API path", get("/api/v1/nope".into()), 404),
        ("UI page", get("/acme".into()), 200),
        ("UI file", get("/favicon.svg".into()), 200),
        ("OIDC discovery", get(oidc), 200),
        (
            "blob with a bad signature",
            get(format!("/blobs/{key}?exp=9999999999&sig=00")),
            403,
        ),
    ];
    for (what, req, status) in cases {
        let r = req.send().await.unwrap();
        assert_eq!(r.status(), status, "{what}");
        assert_security_headers(what, &r);
        assert!(
            r.headers().get("strict-transport-security").is_none(),
            "{what}: no HSTS over http"
        );
        let header = |name| r.headers()[name].to_str().unwrap();
        match what {
            // Their own CSP and caching stay.
            "UI page" => {
                assert!(header("content-security-policy").contains("script-src 'self'"));
                assert_eq!(header("cache-control"), "no-cache");
            }
            "OIDC discovery" => {
                assert!(header("cache-control").starts_with("public, max-age="));
            }
            _ => {}
        }
    }
}

#[tokio::test]
async fn hsts_over_https_and_on_refusals() {
    use hod_server::limits::rate::RateLimits;
    let Some(s) = TestServer::start_opts(TestOptions {
        tls: true,
        rate_limits: Some(RateLimits {
            anonymous: 1,
            ..RateLimits::OFF
        }),
        ..Default::default()
    })
    .await
    else {
        return;
    };
    let tls = hod_tls::client_config(s.ca_cert.as_deref()).unwrap();
    let c = hod_tls::http(Some(tls)).unwrap().build().unwrap();
    let get = |path: &str| c.get(format!("{}{path}", s.url));
    let first = get("/acme").send().await.unwrap();
    assert_eq!(first.status(), 200);
    let refused = get("/acme").send().await.unwrap();
    assert_eq!(refused.status(), 429);
    let api = get("/api/v1/orgs/acme/projects")
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(api.status(), 200);
    for (what, r) in [("UI page", first), ("429", refused), ("API", api)] {
        assert_security_headers(what, &r);
        assert_eq!(
            r.headers()["strict-transport-security"],
            "max-age=31536000",
            "{what}"
        );
    }
}

/// Every blob operation refuses a key that leaves its segments, such as one
/// with `..`, before it reaches the storage.
#[tokio::test]
async fn blob_keys_outside_their_segments_are_refused() {
    let Some(s) = TestServer::start().await else {
        return;
    };
    let blobs = &s.app.blobs;
    let ttl = Duration::from_secs(60);
    let sha = "ab".repeat(32);
    fn err<T>(r: Result<T, hod_server::Error>) -> String {
        r.map(|_| ()).unwrap_err().to_string()
    }
    for key in ["a/../b", "../escape"] {
        let refused = |what: &str, e: String| {
            assert!(e.contains("invalid blob"), "{what} {key:?}: {e}");
        };
        refused("put", err(blobs.put(key, b"x".to_vec()).await));
        refused("read", err(blobs.read(key).await));
        refused("read_range", err(blobs.read_range(key, 0..1).await));
        refused("size", err(blobs.size(key).await));
        refused("delete", err(blobs.delete(key).await));
        refused("get_url", err(blobs.get_url(key, ttl).await));
        refused("put_url", err(blobs.put_url(key, ttl, 1, &sha).await));
        refused("list", err(blobs.list(key).await));
        refused("total_size", err(blobs.total_size(key).await));
    }
}
