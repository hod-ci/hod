use super::conn::Sniff;

const PREFACE: &[u8] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";

#[test]
fn the_sniff_ends_on_the_first_byte_off_the_preface() {
    assert_eq!(Sniff::Matching(0).feed(b"GET / HTTP/1.1\r\n"), Sniff::Done);
    assert_eq!(Sniff::Matching(0).feed(b"PRX"), Sniff::Done);
    assert_eq!(Sniff::Matching(0).feed(b""), Sniff::Matching(0));
}

#[test]
fn the_sniff_waits_through_a_prefix_of_the_preface() {
    assert_eq!(Sniff::Matching(0).feed(b"PRI * HTTP"), Sniff::Matching(10));
    let mut sniff = Sniff::Matching(0);
    for (i, b) in PREFACE.iter().enumerate() {
        sniff = sniff.feed(&[*b]);
        if i + 1 < PREFACE.len() {
            assert_eq!(sniff, Sniff::Matching(i + 1), "byte {i}");
        }
    }
    assert_eq!(sniff, Sniff::Done, "the whole preface");
}

#[test]
fn the_sniff_ends_with_the_whole_preface_whatever_follows() {
    let mut bytes = PREFACE.to_vec();
    bytes.extend_from_slice(b"\0\0\x12\x04");
    assert_eq!(Sniff::Matching(0).feed(&bytes), Sniff::Done);
    assert_eq!(Sniff::Done.feed(b"PRI"), Sniff::Done);
}

#[test]
fn the_cap_fits_under_the_open_file_limit() {
    // Whatever the machine's limit, the cap never grows and stays at
    // least 1.
    let fit = super::raise_nofile(usize::MAX);
    assert!((1..usize::MAX).contains(&fit));
    assert_eq!(super::raise_nofile(1), 1);
}

mod requests {
    use std::sync::Arc;
    use std::time::Duration;

    use axum::Router;
    use axum::body::Body;
    use axum::http::{Method, Request, StatusCode};
    use axum::routing::get;
    use tower_service::Service;

    use crate::limits::Limits;
    use crate::limits::request::{Class, Pools, classify, layer};

    #[test]
    fn requests_are_classified_by_path() {
        let cases = [
            (
                Method::POST,
                "/hod.runner.v1.RunnerService/Sync",
                Class::Runner,
            ),
            (
                Method::POST,
                "/api/v1/orgs/acme/webhooks/github",
                Class::Webhook,
            ),
            (
                Method::POST,
                "/api/v1/orgs/acme/webhooks/gitlab",
                Class::Webhook,
            ),
            (
                Method::POST,
                "/api/v1/orgs/acme/webhooks/forgejo",
                Class::Webhook,
            ),
            (
                Method::GET,
                "/api/v1/orgs/acme/webhooks/github",
                Class::General,
            ),
            (
                Method::GET,
                "/api/v1/orgs/acme/webhooks/deliveries",
                Class::General,
            ),
            (
                Method::POST,
                "/api/v1/orgs/acme/webhooks/bitbucket",
                Class::General,
            ),
            (
                Method::POST,
                "/api/v1/orgs//webhooks/github",
                Class::General,
            ),
            (
                Method::POST,
                "/api/v1/orgs/acme/webhooks/github/x",
                Class::General,
            ),
            (Method::PUT, "/blobs/org/key", Class::Exempt),
            (Method::POST, "/git/job/git-receive-pack", Class::Exempt),
            (Method::GET, "/healthz", Class::Exempt),
            (Method::GET, "/readyz", Class::Exempt),
            (Method::GET, "/healthz/x", Class::General),
            (Method::GET, "/api/v1/orgs/acme/runs", Class::General),
            (Method::GET, "/acme", Class::General),
            (Method::GET, "/oidc/x/jwks", Class::General),
        ];
        for (method, path, class) in cases {
            assert_eq!(classify(&method, path), class, "{method} {path}");
        }
    }

    /// A router with a slow route, a route that waits to be released, and
    /// the health check, under the middleware.
    fn router(limits: &Limits) -> (Router, Arc<tokio::sync::Notify>) {
        let release = Arc::new(tokio::sync::Notify::new());
        let held = release.clone();
        let pools = Arc::new(Pools::new(limits));
        let router = Router::new()
            .route(
                "/slow",
                get(|| async {
                    tokio::time::sleep(Duration::from_secs(5)).await;
                    "late"
                }),
            )
            .route(
                "/hold",
                get(move || {
                    let held = held.clone();
                    async move {
                        held.notified().await;
                        "released"
                    }
                }),
            )
            .route("/healthz", get(|| async { "ok" }))
            .layer(axum::middleware::from_fn_with_state(pools, layer));
        (router, release)
    }

    async fn call(router: &Router, path: &str) -> axum::response::Response {
        let mut svc = router.clone();
        svc.call(Request::get(path).body(Body::empty()).unwrap())
            .await
            .unwrap()
    }

    async fn problem(res: axum::response::Response) -> serde_json::Value {
        assert_eq!(
            res.headers()["content-type"],
            "application/problem+json",
            "{res:?}"
        );
        let body = axum::body::to_bytes(res.into_body(), 1 << 20)
            .await
            .unwrap();
        serde_json::from_slice(&body).unwrap()
    }

    #[tokio::test]
    async fn a_request_past_its_deadline_gets_503_timeout() {
        let (router, _) = router(&Limits {
            request_timeout: Duration::from_millis(100),
            ..Default::default()
        });
        let res = call(&router, "/slow").await;
        assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert!(res.headers().get("retry-after").is_none());
        assert_eq!(problem(res).await["code"], "timeout");
    }

    #[tokio::test]
    async fn a_full_pool_gets_503_overloaded_with_retry_after() {
        let (router, release) = router(&Limits {
            max_requests: 1,
            ..Default::default()
        });
        let first = tokio::spawn({
            let router = router.clone();
            async move { call(&router, "/hold").await }
        });
        tokio::time::sleep(Duration::from_millis(100)).await;
        let res = call(&router, "/hold").await;
        assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(res.headers()["retry-after"], "1");
        assert_eq!(problem(res).await["code"], "overloaded");
        assert_eq!(call(&router, "/healthz").await.status(), 200, "exempt");
        release.notify_waiters();
        assert_eq!(first.await.unwrap().status(), 200);
        // The slot is free again.
        let again = tokio::spawn({
            let router = router.clone();
            async move { call(&router, "/hold").await }
        });
        tokio::time::sleep(Duration::from_millis(100)).await;
        release.notify_waiters();
        assert_eq!(again.await.unwrap().status(), 200);
    }
}

mod bodies {
    use std::time::Duration;

    use axum::body::Body;
    use futures_util::StreamExt;
    use http_body::Body as _;

    use crate::limits::request::QuietBody;

    #[test]
    fn a_quiet_body_keeps_its_size_and_end() {
        let body = QuietBody::new(Body::from("hello"), Duration::from_secs(1));
        assert_eq!(body.size_hint().exact(), Some(5));
        let empty = QuietBody::new(Body::empty(), Duration::from_secs(1));
        assert!(empty.is_end_stream());
    }

    #[tokio::test]
    async fn a_body_that_goes_quiet_fails() {
        let (tx, mut rx) = tokio::sync::mpsc::channel::<Result<bytes::Bytes, std::io::Error>>(1);
        tx.send(Ok(bytes::Bytes::from_static(b"ab"))).await.unwrap();
        let stream = futures_util::stream::poll_fn(move |cx| rx.poll_recv(cx));
        let body = Body::new(QuietBody::new(
            Body::from_stream(stream),
            Duration::from_millis(100),
        ));
        let start = std::time::Instant::now();
        let mut frames = body.into_data_stream();
        assert_eq!(&frames.next().await.unwrap().unwrap()[..], b"ab");
        let err = frames.next().await.unwrap().unwrap_err();
        assert!(err.to_string().contains("quiet"), "{err}");
        assert!(start.elapsed() < Duration::from_secs(2));
        drop(tx);
    }
}

mod rates {
    use std::net::IpAddr;
    use std::time::Duration;

    use axum::http::Method;
    use hod_store::Clock;

    use crate::limits::rate::{Class, Gcra, Key, Limit, RateLimits, Rates, classify, refused};

    fn ip(s: &str) -> Key {
        Key::ip(s.parse::<IpAddr>().unwrap())
    }

    #[test]
    fn n_come_at_once_then_one_every_sixtieth_of_n() {
        let clock = Clock::test();
        let g = Gcra::new(3, clock.clone());
        let k = ip("192.0.2.1");
        for i in 0..3 {
            assert!(g.check(&k).is_ok(), "request {i}");
        }
        let wait = g.check(&k).unwrap_err();
        assert!(
            wait > Duration::from_secs(19) && wait <= Duration::from_secs(20),
            "{wait:?}"
        );
        clock.advance(Duration::from_secs(20));
        assert!(g.check(&k).is_ok(), "one more after 60/N s");
        assert!(g.check(&k).is_err(), "and only one");
        assert!(
            g.check(&ip("192.0.2.2")).is_ok(),
            "another key has its own bucket"
        );
    }

    #[test]
    fn a_full_minute_refills_the_whole_bucket() {
        let clock = Clock::test();
        let g = Gcra::new(2, clock.clone());
        let k = Key::Admin;
        assert!(g.check(&k).is_ok() && g.check(&k).is_ok() && g.check(&k).is_err());
        clock.advance(Duration::from_secs(120));
        assert!(g.check(&k).is_ok() && g.check(&k).is_ok() && g.check(&k).is_err());
    }

    #[test]
    fn a_peek_counts_nothing() {
        let g = Gcra::new(1, Clock::test());
        let k = Key::Admin;
        assert!(g.peek(&k).is_ok() && g.peek(&k).is_ok());
        assert!(g.check(&k).is_ok());
        assert!(g.peek(&k).is_err() && g.check(&k).is_err());
    }

    #[test]
    fn a_clock_that_steps_back_locks_no_one_out() {
        let clock = Clock::test();
        // Ten minutes ahead, then back: as NTP correcting a fast clock.
        clock.advance(Duration::from_secs(600));
        let ahead = Gcra::new(2, clock.clone());
        let k = Key::Admin;
        assert!(ahead.check(&k).is_ok() && ahead.check(&k).is_ok());
        let tat = ahead.shard(&k)[&k];
        let back = Gcra::new(2, Clock::test());
        back.shard(&k).insert(k, tat);
        let wait = back.check(&k).unwrap_err();
        assert!(
            wait <= Duration::from_secs(30),
            "an empty bucket at worst: {wait:?}"
        );
        back.sweep();
        assert_eq!(back.len(), 0, "the sweep forgets it");
    }

    #[test]
    fn zero_is_no_limit() {
        let g = Gcra::new(0, Clock::test());
        for _ in 0..10_000 {
            assert!(g.check(&Key::Admin).is_ok());
        }
        assert_eq!(g.len(), 0, "nothing kept");
    }

    #[test]
    fn ipv6_counts_by_its_64_and_mapped_ipv4_as_ipv4() {
        assert_eq!(ip("2001:db8:1:2:aaaa::1"), ip("2001:db8:1:2:bbbb::9"));
        assert_ne!(ip("2001:db8:1:2::1"), ip("2001:db8:1:3::1"));
        assert_eq!(ip("::ffff:192.0.2.7"), ip("192.0.2.7"));
        assert_ne!(ip("192.0.2.7"), ip("192.0.2.8"));
    }

    #[test]
    fn the_sweep_forgets_full_buckets_only() {
        let clock = Clock::test();
        let g = Gcra::new(60, clock.clone());
        g.check(&ip("192.0.2.1")).unwrap();
        clock.advance(Duration::from_secs(2));
        g.check(&ip("192.0.2.2")).unwrap();
        g.sweep();
        assert_eq!(g.len(), 1, "the first is full again, the second not yet");
        clock.advance(Duration::from_secs(2));
        g.sweep();
        assert_eq!(g.len(), 0);
    }

    #[test]
    fn a_refusal_waits_whole_seconds_and_is_a_429() {
        let clock = Clock::test();
        let rates = Rates::new(
            RateLimits {
                sign_in: 1,
                ..RateLimits::OFF
            },
            &clock,
        );
        let k = ip("192.0.2.1");
        assert!(rates.check(Limit::SignIn, &k).is_ok());
        assert_eq!(rates.check(Limit::SignIn, &k), Err(60));
        assert!(rates.check(Limit::Caller, &k).is_ok(), "off");
        let res = axum::response::IntoResponse::into_response(refused(7));
        assert_eq!(res.status(), 429);
        assert_eq!(res.headers()["retry-after"], "7");
    }

    #[test]
    fn requests_are_classified_by_path() {
        let cases = [
            (Method::GET, "/healthz", Class::Exempt),
            (Method::GET, "/readyz", Class::Exempt),
            (Method::GET, "/blobs/abc?sig=x", Class::Exempt),
            (
                Method::POST,
                "/hod.runner.v1.RunnerService/Sync",
                Class::Exempt,
            ),
            (
                Method::POST,
                "/api/v1/orgs/acme/webhooks/github",
                Class::Exempt,
            ),
            (
                Method::GET,
                "/api/v1/orgs/acme/webhooks/deliveries",
                Class::Caller,
            ),
            (Method::GET, "/git/abc/info/refs", Class::Git),
            (Method::POST, "/git/abc/git-upload-pack", Class::Git),
            (Method::POST, "/git/abc/git-receive-pack", Class::Git),
            (Method::GET, "/git/a/b/c", Class::Ip),
            (Method::GET, "/git//info/refs", Class::Ip),
            (Method::GET, "/login/github", Class::SignIn),
            (Method::GET, "/login/github/callback", Class::Ip),
            (Method::GET, "/login/github/other", Class::Ip),
            (Method::GET, "/login/", Class::Ip),
            (Method::GET, "/login", Class::Ip),
            (Method::POST, "/api/v1/sessions", Class::SignIn),
            (Method::POST, "/api/v1/tokens/exchange", Class::SignIn),
            (Method::GET, "/api/v1/sessions/current", Class::Caller),
            (Method::POST, "/api/v1/orgs/acme/runs", Class::Caller),
            (Method::GET, "/api/v1/openapi.json", Class::Ip),
            (Method::GET, "/api/v1x", Class::Ip),
            (Method::GET, "/oidc/acme/jwks", Class::Ip),
            (Method::GET, "/acme/app/runs/1", Class::Ip),
            (Method::GET, "/assets/index.js", Class::Exempt),
        ];
        for (method, path, want) in cases {
            assert_eq!(classify(&method, path), want, "{method} {path}");
        }
    }
}
