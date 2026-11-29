//! The web UI (docs/design/ui.md, section 3): the files Vite built into
//! ui/dist, embedded with the `ui` feature (build.rs). Hashed files under
//! `/assets/` are cached for good; every other page path gets
//! `index.html`, and the app in the browser routes it. Brotli and gzip
//! copies were made at build time, so nothing is compressed per request.
//! Without the feature, pages say the UI isn't built.

use axum::body::Body;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};

mod embedded {
    include!(concat!(env!("OUT_DIR"), "/ui_assets.rs"));
}

/// The UI's files, by path under ui/dist.
pub struct Assets(&'static [(&'static str, &'static [u8])]);

impl Assets {
    /// What this build embeds: nothing without the `ui` feature.
    pub fn embedded() -> Assets {
        Assets(embedded::ASSETS)
    }

    /// A set of files, for tests.
    pub fn from_static(files: &'static [(&'static str, &'static [u8])]) -> Assets {
        Assets(files)
    }

    fn get(&self, path: &str) -> Option<&'static [u8]> {
        self.0.iter().find(|(p, _)| *p == path).map(|(_, b)| *b)
    }

    /// Whether there is a UI to serve.
    pub fn is_built(&self) -> bool {
        self.get("index.html").is_some()
    }
}

/// The page's Content-Security-Policy: scripts only from the server (no
/// inline scripts at all), connections only to it, never framed. Styles
/// allow inline `style` attributes, which Base UI's positioning sets.
const CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; \
                   img-src 'self' data:; font-src 'self'; connect-src 'self'; object-src 'none'; \
                   base-uri 'none'; form-action 'self'; frame-ancestors 'none'";

/// Answers a request no other route took: a UI file, the UI's page for
/// a page path, or 404.
pub fn serve(assets: &Assets, method: &Method, uri: &Uri, headers: &HeaderMap) -> Response {
    if !matches!(*method, Method::GET | Method::HEAD) {
        return not_found();
    }
    let path = uri.path().trim_start_matches('/');
    // The server's own paths never fall back to the page: a wrong API
    // URL should say 404, not return HTML.
    let first = path.split('/').next().unwrap_or_default();
    if crate::config::RESERVED_ORG_NAMES.contains(&first) && first != "login" {
        if first == "assets"
            && let Some(r) = file(assets, path, headers, true)
        {
            return r;
        }
        return not_found();
    }
    // Files at the top of ui/dist (favicon.svg, theme.js).
    if !path.is_empty()
        && !path.contains('/')
        && path != "index.html"
        && let Some(r) = file(assets, path, headers, false)
    {
        return r;
    }
    page(assets, headers)
}

/// `index.html`, never cached, with the page's security headers; or the
/// "not built" page.
fn page(assets: &Assets, headers: &HeaderMap) -> Response {
    let mut r = match file(assets, "index.html", headers, false) {
        Some(r) => r,
        None => (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
            NOT_BUILT,
        )
            .into_response(),
    };
    let h = r.headers_mut();
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(CSP),
    );
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("same-origin"),
    );
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    r
}

/// File `path`, as Brotli or gzip when the client takes it and a copy
/// exists. `immutable` for content-hashed names.
fn file(assets: &Assets, path: &str, headers: &HeaderMap, immutable: bool) -> Option<Response> {
    let plain = assets.get(path)?;
    let accepts = |enc: &str| {
        headers
            .get_all(header::ACCEPT_ENCODING)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .flat_map(|v| v.split(','))
            .any(|e| {
                let mut parts = e.split(';');
                let name = parts.next().unwrap_or_default().trim();
                let refused =
                    parts.any(|q| matches!(q.trim(), "q=0" | "q=0.0" | "q=0.00" | "q=0.000"));
                name == enc && !refused
            })
    };
    let (body, encoding) = [("br", ".br"), ("gzip", ".gz")]
        .into_iter()
        .find_map(|(enc, ext)| {
            accepts(enc)
                .then(|| assets.get(&format!("{path}{ext}")))
                .flatten()
                .map(|b| (b, Some(enc)))
        })
        .unwrap_or((plain, None));
    let mut r = Response::new(Body::from(body));
    let h = r.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(content_type(path)),
    );
    h.insert(header::VARY, HeaderValue::from_static("accept-encoding"));
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(if immutable {
            "public, max-age=31536000, immutable"
        } else {
            "no-cache"
        }),
    );
    if let Some(enc) = encoding {
        h.insert(header::CONTENT_ENCODING, HeaderValue::from_static(enc));
    }
    Some(r)
}

fn content_type(path: &str) -> &'static str {
    match path.rsplit_once('.').map(|(_, ext)| ext) {
        Some("html") => "text/html; charset=utf-8",
        Some("js" | "mjs") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("json") => "application/json",
        Some("woff2") => "font/woff2",
        Some("woff") => "font/woff",
        Some("png") => "image/png",
        Some("wasm") => "application/wasm",
        Some("txt") => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

fn not_found() -> Response {
    crate::api::not_found_problem()
}

/// What a server built without the `ui` feature shows for a page.
const NOT_BUILT: &str = r#"<!doctype html>
<html lang="en">
<head><meta charset="utf-8"><title>Kiln</title>
<style>body{font:15px/1.5 system-ui,sans-serif;background:#0d0c12;color:#edebf5;display:grid;place-items:center;height:100vh;margin:0}main{max-width:34rem;padding:2rem}code{font-family:ui-monospace,monospace;color:#ff7a45}</style>
</head>
<body><main>
<h1>Kiln's web UI isn't built into this server</h1>
<p>The API works (<code>/api/v1</code>). To get the UI, build it and then the server with it:</p>
<p><code>just ui-build</code><br><code>cargo build -p kiln-server --features ui</code></p>
<p>The Docker image, which is how the server is released, includes it.</p>
</main></body>
</html>
"#;

#[cfg(test)]
mod tests {
    use super::*;

    static FILES: &[(&str, &[u8])] = &[
        ("index.html", b"<html>app</html>"),
        ("index.html.br", b"brotli page"),
        ("favicon.svg", b"<svg/>"),
        ("assets/app-1234.js", b"js"),
        ("assets/app-1234.js.br", b"js br"),
        ("assets/app-1234.js.gz", b"js gz"),
    ];

    fn get(path: &str, accept: Option<&str>) -> Response {
        let mut h = HeaderMap::new();
        if let Some(a) = accept {
            h.insert(header::ACCEPT_ENCODING, a.parse().unwrap());
        }
        serve(
            &Assets::from_static(FILES),
            &Method::GET,
            &path.parse().unwrap(),
            &h,
        )
    }

    async fn body(r: Response) -> String {
        let b = axum::body::to_bytes(r.into_body(), 1 << 20).await.unwrap();
        String::from_utf8(b.to_vec()).unwrap()
    }

    fn header(r: &Response, h: header::HeaderName) -> &str {
        r.headers()
            .get(h)
            .map(|v| v.to_str().unwrap())
            .unwrap_or("")
    }

    #[tokio::test]
    async fn assets_are_cached_for_good_in_the_best_encoding() {
        let r = get("/assets/app-1234.js", Some("gzip, deflate, br"));
        assert_eq!(header(&r, header::CONTENT_ENCODING), "br");
        assert_eq!(
            header(&r, header::CACHE_CONTROL),
            "public, max-age=31536000, immutable"
        );
        assert_eq!(
            header(&r, header::CONTENT_TYPE),
            "text/javascript; charset=utf-8"
        );
        assert_eq!(body(r).await, "js br");
        let r = get("/assets/app-1234.js", Some("gzip"));
        assert_eq!(body(r).await, "js gz");
        let r = get("/assets/app-1234.js", Some("br;q=0, gzip"));
        assert_eq!(body(r).await, "js gz");
        let r = get("/assets/app-1234.js", None);
        assert_eq!(header(&r, header::CONTENT_ENCODING), "");
        assert_eq!(body(r).await, "js");
        assert_eq!(get("/assets/gone.js", None).status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn page_paths_get_the_app_with_its_policy() {
        for path in ["/", "/acme", "/acme/app/runs/142", "/login", "/index.html"] {
            let r = get(path, None);
            assert_eq!(r.status(), StatusCode::OK, "{path}");
            assert_eq!(header(&r, header::CACHE_CONTROL), "no-cache", "{path}");
            assert!(header(&r, header::CONTENT_SECURITY_POLICY).contains("script-src 'self';"));
            assert_eq!(header(&r, header::X_FRAME_OPTIONS), "DENY");
            assert_eq!(body(r).await, "<html>app</html>", "{path}");
        }
        assert_eq!(body(get("/", Some("br"))).await, "brotli page");
        let r = get("/favicon.svg", None);
        assert_eq!(header(&r, header::CONTENT_TYPE), "image/svg+xml");
        assert_eq!(body(r).await, "<svg/>");
    }

    #[tokio::test]
    async fn the_servers_paths_and_other_methods_never_get_the_page() {
        for path in ["/api/v1/nope", "/git", "/oidc/x", "/blobs/x", "/assets"] {
            assert_eq!(get(path, None).status(), StatusCode::NOT_FOUND, "{path}");
        }
        let r = serve(
            &Assets::from_static(FILES),
            &Method::POST,
            &"/acme".parse().unwrap(),
            &HeaderMap::new(),
        );
        assert_eq!(r.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn without_a_build_pages_say_so() {
        let none = Assets::from_static(&[]);
        assert!(!none.is_built());
        let r = serve(
            &none,
            &Method::GET,
            &"/acme".parse().unwrap(),
            &HeaderMap::new(),
        );
        assert_eq!(r.status(), StatusCode::OK);
        assert!(body(r).await.contains("isn't built"));
    }
}
