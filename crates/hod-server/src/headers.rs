//! Security headers on every response (design/public-exposure.md,
//! section 6): nosniff, `Referrer-Policy`, COOP, CORP, a CSP that loads
//! nothing and can't be framed, `X-Frame-Options`, HSTS when the public
//! URL is https, and `Cache-Control: no-store` under `/api`.
//!
//! A header the handler set itself is kept: the UI pages and the login
//! pages have their own CSPs, and OIDC and the UI's files their own
//! caching.

use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Request, State};
use axum::http::{HeaderName, HeaderValue, header};
use axum::middleware::Next;
use axum::response::Response;

/// The CSP of anything that sets none: load nothing, and be framed by
/// nobody.
pub(crate) const CSP: &str = "default-src 'none'; frame-ancestors 'none'";

/// The headers every response gets.
const EVERY: [(HeaderName, &str); 6] = [
    (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
    (header::REFERRER_POLICY, "same-origin"),
    (
        HeaderName::from_static("cross-origin-opener-policy"),
        "same-origin",
    ),
    (
        HeaderName::from_static("cross-origin-resource-policy"),
        "same-origin",
    ),
    (header::CONTENT_SECURITY_POLICY, CSP),
    (header::X_FRAME_OPTIONS, "DENY"),
];

/// What the layer adds that depends on the configuration.
pub(crate) struct Headers {
    /// `Strict-Transport-Security`, when the public URL is https and the
    /// age isn't 0.
    hsts: Option<HeaderValue>,
}

impl Headers {
    /// HSTS for `max_age` when `public_url` is https: browsers ignore it
    /// over plain http (RFC 6797, section 8.1), so the public scheme
    /// decides, wherever TLS ends.
    pub(crate) fn new(public_url: &str, max_age: Duration) -> Self {
        let https = public_url
            .get(..8)
            .is_some_and(|s| s.eq_ignore_ascii_case("https://"));
        let hsts = (https && !max_age.is_zero())
            .then(|| format!("max-age={}", max_age.as_secs()))
            .and_then(|v| HeaderValue::try_from(v).ok());
        Headers { hsts }
    }
}

/// The middleware: adds each header the response doesn't already have.
pub(crate) async fn layer(State(h): State<Arc<Headers>>, req: Request, next: Next) -> Response {
    let path = req.uri().path();
    let api = path == "/api" || path.starts_with("/api/");
    let mut res = next.run(req).await;
    let headers = res.headers_mut();
    for (name, value) in EVERY {
        headers
            .entry(name)
            .or_insert(HeaderValue::from_static(value));
    }
    if let Some(hsts) = &h.hsts {
        headers
            .entry(header::STRICT_TRANSPORT_SECURITY)
            .or_insert(hsts.clone());
    }
    if api {
        headers
            .entry(header::CACHE_CONTROL)
            .or_insert(HeaderValue::from_static("no-store"));
    }
    res
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use axum::Router;
    use axum::body::Body;
    use axum::http::{HeaderMap, Request, header};
    use axum::response::IntoResponse;
    use axum::routing::get;
    use tower_service::Service;

    use super::{CSP, Headers, layer};

    const YEAR: Duration = Duration::from_secs(365 * 86_400);

    #[test]
    fn hsts_only_for_an_https_url_and_a_nonzero_age() {
        let hsts = |url, age| {
            Headers::new(url, age)
                .hsts
                .map(|v| v.to_str().unwrap().to_owned())
        };
        assert_eq!(
            hsts("https://hod.example.com", YEAR).as_deref(),
            Some("max-age=31536000")
        );
        assert_eq!(
            hsts("HTTPS://hod.example.com:8443", Duration::from_secs(60)).as_deref(),
            Some("max-age=60")
        );
        assert_eq!(hsts("http://hod.example.com", YEAR), None);
        assert_eq!(hsts("https://hod.example.com", Duration::ZERO), None);
    }

    fn router(headers: Headers) -> Router {
        Router::new()
            .route("/api/v1/x", get(|| async { "api" }))
            .route("/page", get(|| async { "page" }))
            .route(
                "/api/v1/own",
                get(|| async {
                    (
                        [
                            (header::CONTENT_SECURITY_POLICY, "script-src 'self'"),
                            (header::CACHE_CONTROL, "public, max-age=60"),
                        ],
                        "own",
                    )
                        .into_response()
                }),
            )
            .layer(axum::middleware::from_fn_with_state(
                Arc::new(headers),
                layer,
            ))
    }

    async fn call(router: &Router, path: &str) -> HeaderMap {
        let mut svc = router.clone();
        svc.call(Request::get(path).body(Body::empty()).unwrap())
            .await
            .unwrap()
            .headers()
            .clone()
    }

    fn value<'a>(h: &'a HeaderMap, name: &str) -> Option<&'a str> {
        h.get(name).map(|v| v.to_str().unwrap())
    }

    fn assert_every(h: &HeaderMap) {
        assert_eq!(value(h, "x-content-type-options"), Some("nosniff"));
        assert_eq!(value(h, "referrer-policy"), Some("same-origin"));
        assert_eq!(value(h, "cross-origin-opener-policy"), Some("same-origin"));
        assert_eq!(
            value(h, "cross-origin-resource-policy"),
            Some("same-origin")
        );
        assert_eq!(value(h, "x-frame-options"), Some("DENY"));
    }

    #[tokio::test]
    async fn api_responses_get_every_header_and_no_store() {
        let r = router(Headers::new("http://localhost", YEAR));
        let h = call(&r, "/api").await;
        assert_eq!(value(&h, "cache-control"), Some("no-store"), "bare /api");
        let h = call(&r, "/api/v1/x").await;
        assert_every(&h);
        assert_eq!(value(&h, "content-security-policy"), Some(CSP));
        assert_eq!(value(&h, "cache-control"), Some("no-store"));
        assert_eq!(value(&h, "strict-transport-security"), None);
    }

    #[tokio::test]
    async fn other_responses_get_every_header_without_no_store() {
        let r = router(Headers::new("http://localhost", YEAR));
        for path in ["/page", "/nope", "/apix"] {
            let h = call(&r, path).await;
            assert_every(&h);
            assert_eq!(value(&h, "content-security-policy"), Some(CSP), "{path}");
            assert_eq!(value(&h, "cache-control"), None, "{path}");
        }
    }

    #[tokio::test]
    async fn a_handlers_own_headers_are_kept() {
        let r = router(Headers::new("http://localhost", YEAR));
        let h = call(&r, "/api/v1/own").await;
        assert_every(&h);
        assert_eq!(
            value(&h, "content-security-policy"),
            Some("script-src 'self'")
        );
        assert_eq!(value(&h, "cache-control"), Some("public, max-age=60"));
        assert_eq!(h.get_all("content-security-policy").iter().count(), 1);
    }

    #[tokio::test]
    async fn hsts_when_set() {
        let r = router(Headers::new("https://hod.example.com", YEAR));
        for path in ["/api/v1/x", "/page", "/nope"] {
            let h = call(&r, path).await;
            assert_eq!(
                value(&h, "strict-transport-security"),
                Some("max-age=31536000"),
                "{path}"
            );
        }
    }
}
