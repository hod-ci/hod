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

/// Rate limits (design/public-exposure.md, section 4), with tiny limits
/// and the test clock.
mod rates {
    use std::time::Duration;

    use hod_api::Problem;
    use hod_server::limits::rate::RateLimits;
    use hod_server::testing::{GitRepo, TEST_TOKEN, TestOptions, TestServer};
    use reqwest::{Method, StatusCode};
    use serde_json::json;

    use crate::auth::{As, Setup};
    use crate::runners::Runner;

    async fn setup(rate: RateLimits) -> Option<Setup> {
        Setup::with(TestOptions {
            runner: TestServer::settings(),
            rate_limits: Some(rate),
            ..Default::default()
        })
        .await
    }

    /// Asserts `r` is a 429 with the code `rate_limited` and a wait.
    async fn refused(r: reqwest::Response) {
        assert_eq!(r.status(), StatusCode::TOO_MANY_REQUESTS);
        let wait: u32 = r.headers()["retry-after"]
            .to_str()
            .unwrap()
            .parse()
            .unwrap();
        assert!((1..=60).contains(&wait), "{wait}");
        let p: Problem = r.json().await.unwrap();
        assert_eq!(p.code.as_deref(), Some("rate_limited"));
    }

    #[tokio::test]
    async fn sign_ins_and_anonymous_requests_count_per_address() {
        let Some(t) = setup(RateLimits {
            sign_in: 2,
            anonymous: 3,
            ..RateLimits::OFF
        })
        .await
        else {
            return;
        };
        let sign_in = || t.send(Method::POST, "/sessions", &As::Nobody, Some(json!({})));
        for _ in 0..2 {
            assert_ne!(sign_in().await.status(), StatusCode::TOO_MANY_REQUESTS);
        }
        refused(sign_in().await).await;

        let list = |who| t.send(Method::GET, "/orgs/acme/projects", who, None);
        for _ in 0..3 {
            assert_ne!(
                list(&As::Nobody).await.status(),
                StatusCode::TOO_MANY_REQUESTS
            );
        }
        refused(list(&As::Nobody).await).await;
        // Signed in, from the same address: counted by user (off here).
        assert_eq!(list(&As::Admin).await.status(), StatusCode::OK);
        // The UI is anonymous traffic too; health checks never count.
        let ui = t.c.get(format!("{}/acme", t.s.url)).send().await.unwrap();
        assert_eq!(ui.status(), StatusCode::TOO_MANY_REQUESTS);
        for _ in 0..10 {
            let r =
                t.c.get(format!("{}/healthz", t.s.url))
                    .send()
                    .await
                    .unwrap();
            assert_eq!(r.status(), StatusCode::OK);
        }

        // A minute later the buckets are full again.
        t.s.advance(Duration::from_secs(60));
        assert_ne!(
            list(&As::Nobody).await.status(),
            StatusCode::TOO_MANY_REQUESTS
        );
        assert_ne!(sign_in().await.status(), StatusCode::TOO_MANY_REQUESTS);
    }

    #[tokio::test]
    async fn made_up_credentials_count_against_the_address() {
        let Some(t) = setup(RateLimits {
            anonymous: 2,
            ..RateLimits::OFF
        })
        .await
        else {
            return;
        };
        // Well formed, but no such token: a lookup, then 401.
        let fake = As::Token(hod_server::tokens::new(hod_server::tokens::Kind::Personal).unwrap());
        for _ in 0..2 {
            let r = t
                .send(Method::GET, "/orgs/acme/projects", &fake, None)
                .await;
            assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
        }
        refused(
            t.send(Method::GET, "/orgs/acme/projects", &fake, None)
                .await,
        )
        .await;
        // Refused before any lookup: credentials from that address wait,
        // good ones too, until the bucket refills.
        refused(
            t.send(Method::GET, "/orgs/acme/projects", &As::Admin, None)
                .await,
        )
        .await;
        t.s.advance(Duration::from_secs(60));
        let r = t
            .send(Method::GET, "/orgs/acme/projects", &As::Admin, None)
            .await;
        assert_eq!(r.status(), StatusCode::OK);
        // Anonymous traffic has a bucket of its own.
        let r = t
            .send(Method::GET, "/orgs/acme/projects", &As::Nobody, None)
            .await;
        assert_ne!(r.status(), StatusCode::TOO_MANY_REQUESTS);

        // A handler that never checks credentials counts its request
        // against the address too, and answers it.
        let junk = As::Token("junk".into());
        for _ in 0..2 {
            let r = t
                .send(Method::GET, "/sessions/providers", &junk, None)
                .await;
            assert_eq!(r.status(), StatusCode::OK);
        }
        refused(
            t.send(Method::GET, "/sessions/providers", &junk, None)
                .await,
        )
        .await;
    }

    #[tokio::test]
    async fn signed_in_callers_count_per_user_across_their_tokens() {
        let Some(t) = setup(RateLimits {
            caller: 3,
            ..RateLimits::OFF
        })
        .await
        else {
            return;
        };
        // The admin token has a bucket of its own: refill it between the
        // setup's calls.
        t.s.advance(Duration::from_secs(60));
        let (_, olive) = t.user("olive", Some("member")).await;
        t.s.advance(Duration::from_secs(60));
        let (_, pat) = t.user("pat", Some("member")).await;
        t.s.advance(Duration::from_secs(60));

        let token = t.token(&olive, "run").await; // 1 of olive's 3
        let me = |who| t.send(Method::GET, "/orgs/acme/projects", who, None);
        assert_eq!(me(&olive).await.status(), StatusCode::OK);
        assert_eq!(me(&token).await.status(), StatusCode::OK);
        // Her session and her token share one bucket.
        refused(me(&olive).await).await;
        refused(me(&token).await).await;
        // Another user, and the admin token, have their own.
        assert_eq!(me(&pat).await.status(), StatusCode::OK);
        assert_eq!(me(&As::Admin).await.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn the_git_proxy_counts_per_job() {
        const TWO_JOBS: &str = "version: 0\non:\n  push: {}\njobs:\n  a:\n    \
                                image: alpine\n    steps:\n      - run: true\n  b:\n    \
                                image: alpine\n    steps:\n      - run: true\n";
        let Some(s) = TestServer::start_opts(TestOptions {
            // Leases outlast the test, which renews none and moves the clock.
            runner: hod_server::runners::RunnerSettings {
                lease_ttl: Duration::from_secs(3600),
                ..TestServer::settings()
            },
            rate_limits: Some(RateLimits {
                git: 2,
                anonymous: 3,
                ..RateLimits::OFF
            }),
            ..Default::default()
        })
        .await
        else {
            return;
        };
        let repo = GitRepo::new("rates", &[(".hod/pipeline.yaml", TWO_JOBS)]);
        let c = hod_tls::client();
        let sha = repo.git(&["rev-parse", "HEAD"]);
        let r = c
            .post(format!("{}/api/v1/orgs/acme/runs", s.url))
            .bearer_auth(TEST_TOKEN)
            .json(&json!({"repo_url": repo.url(), "sha": sha, "ref": "refs/heads/trunk"}))
            .send()
            .await
            .unwrap();
        assert_eq!(
            r.status(),
            StatusCode::CREATED,
            "{}",
            r.text().await.unwrap()
        );
        // A runner each: a runner's next poll gives up what it didn't
        // report as running.
        let (ra, rb) = (
            Runner::register(&s, &[]).await,
            Runner::register(&s, &[]).await,
        );
        let a = ra.take().await;
        let b = rb.take().await;
        let refs = |job: &str, token: &str| {
            c.get(format!(
                "{}/git/{job}/info/refs?service=git-upload-pack",
                s.url
            ))
            .bearer_auth(token)
            .send()
        };
        // The repository isn't on a forge, so the proxy answers 404 after
        // the token checks out: counted against the job.
        for _ in 0..2 {
            let r = refs(&a.job_id, &a.job_token).await.unwrap();
            assert_eq!(
                r.status(),
                StatusCode::NOT_FOUND,
                "{}",
                r.text().await.unwrap()
            );
        }
        let r = refs(&a.job_id, &a.job_token).await.unwrap();
        assert_eq!(r.status(), StatusCode::TOO_MANY_REQUESTS);
        assert!(r.headers().contains_key("retry-after"));
        let r = refs(&b.job_id, &b.job_token).await.unwrap();
        assert_ne!(
            r.status(),
            StatusCode::TOO_MANY_REQUESTS,
            "another job's own"
        );
        // A stranger's refusals count against their address, not the job.
        for _ in 0..3 {
            let r = refs(&b.job_id, "hod_job_nope").await.unwrap();
            assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
        }
        let r = refs(&b.job_id, "hod_job_nope").await.unwrap();
        assert_eq!(r.status(), StatusCode::TOO_MANY_REQUESTS);
        // That address waits, the job's own token too, and only it.
        let r = refs(&b.job_id, &b.job_token).await.unwrap();
        assert_eq!(r.status(), StatusCode::TOO_MANY_REQUESTS);
        s.advance(Duration::from_secs(60));
        let r = refs(&b.job_id, &b.job_token).await.unwrap();
        assert_eq!(r.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn webhooks_and_runners_are_never_limited() {
        let Some(t) = setup(RateLimits {
            sign_in: 1,
            anonymous: 1,
            caller: 1,
            git: 1,
        })
        .await
        else {
            return;
        };
        for _ in 0..5 {
            let r =
                t.c.post(format!("{}/api/v1/orgs/acme/webhooks/github", t.s.url))
                    .body("{}")
                    .send()
                    .await
                    .unwrap();
            assert_ne!(r.status(), StatusCode::TOO_MANY_REQUESTS);
        }
        let runner = Runner::register(&t.s, &[]).await;
        for _ in 0..3 {
            runner.sync(&[], 0).await;
        }
    }
}

/// Stream caps (design/public-exposure.md, section 5), with caps of a
/// few streams.
mod streams {
    use std::time::Duration;

    use hod_api::Problem;
    use hod_server::limits::Limits;
    use hod_server::testing::{TestOptions, TestServer};
    use reqwest::{Method, StatusCode};
    use serde_json::json;

    use crate::auth::{As, Setup};

    const EVENTS: &str = "/orgs/acme/events";
    const ROWS: &str = "/orgs/acme/projects/APP/runs/1/jobs/build/rows/stream";
    const LOG: &str = "/orgs/acme/projects/APP/runs/1/jobs/build/log/stream";

    async fn setup(per_user: usize, per_address: usize, total: usize) -> Option<Setup> {
        Setup::with(TestOptions {
            runner: TestServer::settings(),
            limits: Some(Limits {
                max_streams_per_user: per_user,
                max_streams_per_address: per_address,
                max_streams: total,
                ..Limits::default()
            }),
            ..Default::default()
        })
        .await
    }

    /// Opens the stream at `path` as `who`, which must be let in.
    async fn open(t: &Setup, path: &str, who: &As) -> reqwest::Response {
        let r = t.send(Method::GET, path, who, None).await;
        assert_eq!(r.status(), StatusCode::OK, "GET {path}");
        r
    }

    /// Asserts that opening `path` as `who` is refused by the cap `whose`.
    async fn refused(t: &Setup, path: &str, who: &As, whose: &str) {
        let r = t.send(Method::GET, path, who, None).await;
        assert_eq!(r.status(), StatusCode::TOO_MANY_REQUESTS, "GET {path}");
        assert_eq!(r.headers()["retry-after"], "5");
        let p: Problem = r.json().await.unwrap();
        assert_eq!(p.code.as_deref(), Some("too_many_streams"));
        assert!(p.detail.contains(whose), "{}", p.detail);
    }

    /// Opens `path` as `who` once a place is free: the server lets go of
    /// a stream once it notices its client went away.
    async fn opens_soon(t: &Setup, path: &str, who: &As) -> reqwest::Response {
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let r = t.send(Method::GET, path, who, None).await;
                if r.status() == StatusCode::OK {
                    return r;
                }
                assert_eq!(r.status(), StatusCode::TOO_MANY_REQUESTS);
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("no place came free")
    }

    async fn set_public(t: &Setup, public: bool) {
        let r = t
            .send(
                Method::PATCH,
                "/orgs/acme/projects/APP",
                &As::Admin,
                Some(json!({ "public": public })),
            )
            .await;
        assert_eq!(r.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn a_users_sessions_and_tokens_share_one_cap() {
        let Some(t) = setup(2, 0, 0).await else {
            return;
        };
        // Users first: adding a member ends the org's open streams.
        let (_, bob) = t.user("bob", Some("member")).await;
        let (_, carol) = t.user("carol", Some("member")).await;
        let token = t.token(&bob, "run").await;
        let events = open(&t, EVENTS, &bob).await;
        let _rows = open(&t, ROWS, &token).await;
        refused(&t, LOG, &bob, "for this user").await;
        refused(&t, EVENTS, &token, "for this user").await;
        // Another user, and the admin token, have places of their own.
        let _c = open(&t, LOG, &carol).await;
        let _a = open(&t, EVENTS, &As::Admin).await;
        let _a = open(&t, EVENTS, &As::Admin).await;
        refused(&t, EVENTS, &As::Admin, "for this user").await;
        // A closed stream gives its place back.
        drop(events);
        let _log = opens_soon(&t, LOG, &bob).await;
    }

    #[tokio::test]
    async fn anonymous_streams_count_per_address() {
        let Some(t) = setup(0, 2, 0).await else {
            return;
        };
        let (_, bob) = t.user("bob", Some("member")).await;
        set_public(&t, true).await;
        let _a = open(&t, EVENTS, &As::Nobody).await;
        let _b = open(&t, ROWS, &As::Nobody).await;
        refused(&t, LOG, &As::Nobody, "from this address").await;
        // A signed-in user from the same address isn't held to it.
        let mut bobs = Vec::new();
        for _ in 0..3 {
            bobs.push(open(&t, EVENTS, &bob).await);
        }
    }

    #[tokio::test]
    async fn the_server_cap_counts_everyone() {
        let Some(t) = setup(0, 0, 3).await else {
            return;
        };
        let (_, bob) = t.user("bob", Some("member")).await;
        let (_, carol) = t.user("carol", Some("member")).await;
        set_public(&t, true).await;
        let _a = open(&t, EVENTS, &As::Admin).await;
        let _b = open(&t, EVENTS, &bob).await;
        let _n = open(&t, EVENTS, &As::Nobody).await;
        refused(&t, EVENTS, &carol, "on this server").await;
        refused(&t, EVENTS, &As::Nobody, "on this server").await;
    }

    #[tokio::test]
    async fn a_stream_ended_by_an_access_change_gives_its_place_back() {
        let Some(t) = setup(1, 0, 0).await else {
            return;
        };
        let (_, bob) = t.user("bob", Some("member")).await;
        let mut s = t.stream(EVENTS, &bob).await;
        assert_eq!(s.next().await.unwrap().event, "hello");
        refused(&t, EVENTS, &bob, "for this user").await;
        // Any access change in the org ends its streams.
        set_public(&t, true).await;
        crate::auth::closes(&mut s).await;
        let _again = opens_soon(&t, EVENTS, &bob).await;
    }
}
