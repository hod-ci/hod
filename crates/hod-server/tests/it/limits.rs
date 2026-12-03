//! Connection and request limits (design/public-exposure.md, sections 2
//! and 3), over real TCP with limits shrunk to milliseconds.

use std::time::{Duration, Instant};

use hod_server::blobs::Blobs;
use hod_server::limits::Limits;
use hod_server::testing::{TEST_TOKEN, TestOptions, TestServer};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// Limits in milliseconds, with HTTP/2 pings out of the way.
fn fast() -> Limits {
    Limits {
        tls_handshake: Duration::from_millis(300),
        first_bytes: Duration::from_millis(300),
        header_read: Duration::from_millis(300),
        idle: Duration::from_millis(600),
        write_stall: Duration::from_millis(500),
        h2_ping_interval: Duration::from_secs(60),
        ..Default::default()
    }
}

async fn start(limits: Limits) -> Option<TestServer> {
    TestServer::start_opts(TestOptions {
        limits: Some(limits),
        ..Default::default()
    })
    .await
}

async fn connect(s: &TestServer) -> TcpStream {
    TcpStream::connect(s.url.split("://").nth(1).unwrap())
        .await
        .unwrap()
}

/// Reads until the server closes `conn`, which must happen `within`;
/// returns what came and how long it took.
async fn closed(conn: &mut TcpStream, within: Duration) -> (Vec<u8>, Duration) {
    let start = Instant::now();
    let mut got = Vec::new();
    tokio::time::timeout(within, async {
        let mut buf = vec![0; 64 << 10];
        loop {
            match conn.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => got.extend_from_slice(&buf[..n]),
            }
        }
    })
    .await
    .expect("the server closes the connection");
    (got, start.elapsed())
}

/// Whether `conn` is still open after `wait`: nothing came and it didn't
/// close.
async fn still_open(conn: &mut TcpStream, wait: Duration) -> bool {
    let mut buf = [0; 1];
    tokio::time::timeout(wait, conn.read(&mut buf))
        .await
        .is_err()
}

#[tokio::test]
async fn a_silent_connection_is_closed() {
    let Some(s) = start(fast()).await else { return };
    let mut c = connect(&s).await;
    assert!(still_open(&mut c, Duration::from_millis(100)).await);
    let (got, took) = closed(&mut c, Duration::from_secs(3)).await;
    assert!(got.is_empty());
    assert!(took < Duration::from_secs(2), "closed after {took:?}");
}

#[tokio::test]
async fn a_silent_tls_connection_is_closed() {
    let Some(s) = TestServer::start_opts(TestOptions {
        tls: true,
        limits: Some(fast()),
        ..Default::default()
    })
    .await
    else {
        return;
    };
    let mut c = connect(&s).await;
    let (_, took) = closed(&mut c, Duration::from_secs(3)).await;
    assert!(took < Duration::from_secs(2), "closed after {took:?}");
}

#[tokio::test]
async fn half_an_http2_preface_is_closed() {
    let Some(s) = start(fast()).await else { return };
    let mut c = connect(&s).await;
    c.write_all(b"PRI * HTTP/2.0\r\n").await.unwrap();
    let (got, took) = closed(&mut c, Duration::from_secs(3)).await;
    assert!(got.is_empty());
    assert!(took < Duration::from_secs(2), "closed after {took:?}");
}

#[tokio::test]
async fn a_request_head_sent_a_line_at_a_time_is_cut_off() {
    let Some(s) = start(fast()).await else { return };
    let mut c = connect(&s).await;
    c.write_all(b"GET /healthz HTTP/1.1\r\nHost: x\r\n")
        .await
        .unwrap();
    let start = Instant::now();
    // A header every 100 ms never finishes the head.
    let mut cut = false;
    for _ in 0..30 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        if c.write_all(b"X-Slow: 1\r\n").await.is_err() {
            cut = true;
            break;
        }
    }
    let (got, _) = closed(&mut c, Duration::from_secs(3)).await;
    assert!(
        !String::from_utf8_lossy(&got).contains("200 OK"),
        "{}",
        String::from_utf8_lossy(&got)
    );
    assert!(
        cut || start.elapsed() < Duration::from_secs(3),
        "the head was never cut off"
    );
}

#[tokio::test]
async fn an_idle_http1_connection_is_closed() {
    let Some(s) = start(fast()).await else { return };
    let mut c = connect(&s).await;
    c.write_all(b"GET /healthz HTTP/1.1\r\nHost: x\r\n\r\n")
        .await
        .unwrap();
    let (got, took) = closed(&mut c, Duration::from_secs(3)).await;
    let got = String::from_utf8_lossy(&got);
    assert!(got.starts_with("HTTP/1.1 200"), "{got}");
    assert!(took < Duration::from_secs(2), "closed after {took:?}");
}

#[tokio::test]
async fn an_idle_http2_connection_is_closed() {
    let Some(s) = start(fast()).await else { return };
    let mut c = connect(&s).await;
    // The preface and an empty SETTINGS frame, then nothing.
    c.write_all(b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n\0\0\0\x04\0\0\0\0\0")
        .await
        .unwrap();
    let (got, took) = closed(&mut c, Duration::from_secs(3)).await;
    assert_eq!(got.get(3), Some(&4), "the server's SETTINGS came first");
    assert!(
        took >= Duration::from_millis(400),
        "closed after {took:?}: the idle limit is 600 ms"
    );
}

/// Opens the org's event stream with `client`, and reads what it sends at
/// once.
async fn open_events(s: &TestServer, client: &reqwest::Client) -> reqwest::Response {
    let mut r = client
        .get(format!("{}/api/v1/orgs/acme/events", s.url))
        .bearer_auth(TEST_TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    while let Ok(chunk) = tokio::time::timeout(Duration::from_millis(300), r.chunk()).await {
        assert!(chunk.unwrap().is_some(), "the stream ended at once");
    }
    r
}

#[tokio::test]
async fn an_event_stream_outlives_the_idle_and_header_limits() {
    let Some(s) = start(fast()).await else { return };
    let h1 = hod_tls::client();
    let h2 = hod_tls::http(None)
        .unwrap()
        .http2_prior_knowledge()
        .build()
        .unwrap();
    let mut streams = Vec::new();
    for (client, version) in [
        (&h1, reqwest::Version::HTTP_11),
        (&h2, reqwest::Version::HTTP_2),
    ] {
        let r = open_events(&s, client).await;
        assert_eq!(r.version(), version);
        streams.push(r);
    }
    // Several idle and header limits.
    tokio::time::sleep(Duration::from_secs(2)).await;
    for mut r in streams {
        let version = r.version();
        let next = tokio::time::timeout(Duration::from_millis(300), r.chunk()).await;
        assert!(
            next.is_err(),
            "{version:?}: the stream ended or failed: {next:?}"
        );
    }
}

#[tokio::test]
async fn past_the_connection_cap_new_connections_are_closed() {
    let Some(s) = start(Limits {
        max_connections: 2,
        first_bytes: Duration::from_secs(30),
        ..fast()
    })
    .await
    else {
        return;
    };
    let mut first = connect(&s).await;
    let mut second = connect(&s).await;
    let mut third = connect(&s).await;
    let (got, took) = closed(&mut third, Duration::from_secs(2)).await;
    assert!(got.is_empty());
    assert!(took < Duration::from_millis(500), "closed after {took:?}");
    assert!(still_open(&mut first, Duration::from_millis(50)).await);
    assert!(still_open(&mut second, Duration::from_millis(50)).await);
    drop(first);
    tokio::time::sleep(Duration::from_millis(200)).await;
    let r = hod_tls::client()
        .get(format!("{}/healthz", s.url))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200, "a slot is free again");
}

#[tokio::test]
async fn a_client_that_stops_reading_is_cut_off() {
    let Some(s) = start(fast()).await else { return };
    let key = Blobs::key(s.app.org, "outputs/big.tar").unwrap();
    let ttl = Duration::from_secs(60);
    let data: Vec<u8> = (0..32 << 20).map(|i: u32| (i % 251) as u8).collect();
    let digest = {
        use sha2::Digest;
        hex::encode(sha2::Sha256::digest(&data))
    };
    let put = s
        .app
        .blobs
        .put_url(&key, ttl, data.len() as u64, &digest)
        .await
        .unwrap();
    let r = hod_tls::client()
        .put(&put.url)
        .body(data.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 201);
    let get = s.app.blobs.get_url(&key, ttl).await.unwrap();
    let path = get.split_once("://").unwrap().1;
    let path = &path[path.find('/').unwrap()..];
    let mut c = connect(&s).await;
    c.write_all(format!("GET {path} HTTP/1.1\r\nHost: x\r\n\r\n").as_bytes())
        .await
        .unwrap();
    // The socket buffers fill, and the server's write stalls.
    tokio::time::sleep(Duration::from_secs(2)).await;
    let (got, _) = closed(&mut c, Duration::from_secs(10)).await;
    assert!(
        got.len() < data.len(),
        "the whole blob came ({} bytes)",
        got.len()
    );
}

#[tokio::test]
async fn an_upload_that_goes_quiet_is_ended() {
    let Some(s) = start(Limits {
        body_idle: Duration::from_millis(300),
        ..fast()
    })
    .await
    else {
        return;
    };
    let key = Blobs::key(s.app.org, "outputs/quiet").unwrap();
    let data = [7u8; 100];
    let digest = {
        use sha2::Digest;
        hex::encode(sha2::Sha256::digest(data))
    };
    let put = s
        .app
        .blobs
        .put_url(&key, Duration::from_secs(60), 100, &digest)
        .await
        .unwrap();
    let path = put.url.split_once("://").unwrap().1;
    let path = &path[path.find('/').unwrap()..];
    let mut c = connect(&s).await;
    c.write_all(
        format!("PUT {path} HTTP/1.1\r\nHost: x\r\nContent-Length: 100\r\n\r\nab").as_bytes(),
    )
    .await
    .unwrap();
    let (got, took) = closed(&mut c, Duration::from_secs(3)).await;
    let got = String::from_utf8_lossy(&got);
    assert!(!got.starts_with("HTTP/1.1 201"), "{got}");
    assert!(took < Duration::from_secs(2), "ended after {took:?}");
}

#[tokio::test]
async fn oversized_bodies_are_refused() {
    let Some(s) = start(Limits::default()).await else {
        return;
    };
    let c = hod_tls::client();
    // The runner protocol: 4 MiB.
    let r = c
        .post(format!(
            "{}/hod.runner.v1.RunnerService/RegisterRunner",
            s.url
        ))
        .header("content-type", "application/proto")
        .body(vec![0u8; (4 << 20) + 1])
        .send()
        .await
        .unwrap();
    let status = r.status();
    let body = r.text().await.unwrap();
    assert!(body.contains("resource_exhausted"), "{status}: {body}");
    // The API: 5 MiB.
    let r = c
        .post(format!("{}/api/v1/orgs/acme/webhooks/github", s.url))
        .body(vec![b'x'; (5 << 20) + 1])
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 413);
}
