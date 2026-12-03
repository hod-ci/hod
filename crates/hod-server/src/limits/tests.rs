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
