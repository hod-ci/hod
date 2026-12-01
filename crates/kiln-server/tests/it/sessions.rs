//! `/sessions`: the web UI's session cookie (rest-api.md, section 7).

use std::time::Duration;

use kiln_api::LoginCode;
use kiln_server::testing::{TEST_TOKEN, TestServer};
use kiln_store::sessions::SessionLimits;
use reqwest::header::{COOKIE, SET_COOKIE};
use serde_json::json;

use crate::sse::SseStream;

/// The session cookie's name on a plain-http server: by its port.
fn cookie_name(s: &TestServer) -> String {
    format!("kiln_session_{}", s.url.rsplit(':').next().unwrap())
}

/// What a browser's `fetch` from Kiln's own pages sends.
const SAME_ORIGIN: (&str, &str) = ("sec-fetch-site", "same-origin");

async fn login_code(s: &TestServer) -> String {
    let r = kiln_tls::client()
        .post(format!("{}/api/v1/sessions/codes", s.url))
        .bearer_auth(TEST_TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 201);
    let c: LoginCode = r.json().await.unwrap();
    assert!(c.code.starts_with("kiln_login_"), "{c:?}");
    c.code
}

/// Signs in with `body`: the status, and the cookie it set as `name=value`.
async fn sign_in(s: &TestServer, body: serde_json::Value) -> (u16, Option<String>) {
    let r = kiln_tls::client()
        .post(format!("{}/api/v1/sessions", s.url))
        .header(SAME_ORIGIN.0, SAME_ORIGIN.1)
        .json(&body)
        .send()
        .await
        .unwrap();
    let cookie = r
        .headers()
        .get(SET_COOKIE)
        .map(|v| v.to_str().unwrap().to_string());
    if let Some(c) = &cookie {
        assert!(c.contains("; HttpOnly; SameSite=Strict"), "{c}");
        assert!(!c.contains("Secure"), "plain http: {c}");
    }
    let pair = cookie.map(|c| c.split(';').next().unwrap().to_string());
    (r.status().as_u16(), pair)
}

/// `GET /server` with `cookie`.
/// The status of a request that needs signing in, sent with `cookie`.
async fn signed_in(s: &TestServer, cookie: &str) -> u16 {
    kiln_tls::client()
        .get(format!("{}/api/v1/sessions/current", s.url))
        .header(COOKIE, cookie)
        .send()
        .await
        .unwrap()
        .status()
        .as_u16()
}

#[tokio::test]
async fn a_login_code_signs_a_browser_in_once() {
    let Some(s) = TestServer::start().await else {
        return;
    };
    let code = login_code(&s).await;
    let (status, cookie) = sign_in(&s, json!({ "code": code })).await;
    assert_eq!(status, 204);
    let cookie = cookie.unwrap();
    let name = cookie_name(&s);
    assert!(
        cookie.starts_with(&format!("{name}=kiln_sess_")),
        "{cookie}"
    );
    assert_eq!(signed_in(&s, &cookie).await, 200);
    assert_eq!(signed_in(&s, &format!("{name}=kiln_sess_nope")).await, 401);
    // Another server's cookie on the same host isn't this one's.
    let elsewhere = cookie.replacen(&name, "kiln_session_1", 1);
    assert_eq!(signed_in(&s, &elsewhere).await, 401);

    // Once only.
    assert_eq!(sign_in(&s, json!({ "code": code })).await, (403, None));
    // For a minute only.
    let late = login_code(&s).await;
    s.advance(Duration::from_secs(61));
    assert_eq!(sign_in(&s, json!({ "code": late })).await, (403, None));
}

#[tokio::test]
async fn the_admin_token_signs_a_browser_in() {
    let Some(s) = TestServer::start().await else {
        return;
    };
    let (status, cookie) = sign_in(&s, json!({ "token": TEST_TOKEN })).await;
    assert_eq!(status, 204);
    assert_eq!(signed_in(&s, &cookie.unwrap()).await, 200);
    assert_eq!(sign_in(&s, json!({ "token": "wrong" })).await, (403, None));
    assert_eq!(sign_in(&s, json!({})).await, (400, None));
    let both = json!({ "token": TEST_TOKEN, "code": "kiln_login_x" });
    assert_eq!(sign_in(&s, both).await, (400, None));
}

#[tokio::test]
async fn changes_from_other_sites_are_refused() {
    let Some(s) = TestServer::start().await else {
        return;
    };
    let cookie = sign_in(&s, json!({ "token": TEST_TOKEN })).await.1.unwrap();
    let create = |headers: &[(&str, &str)]| {
        let mut r = kiln_tls::client()
            .post(format!("{}/api/v1/orgs/acme/runner-tokens", s.url))
            .header(COOKIE, &cookie)
            .json(&json!({}));
        for (k, v) in headers {
            r = r.header(*k, *v);
        }
        r
    };
    let status = |r: reqwest::RequestBuilder| async { r.send().await.unwrap().status().as_u16() };
    assert_eq!(
        status(create(&[("sec-fetch-site", "cross-site")])).await,
        403
    );
    assert_eq!(
        status(create(&[("sec-fetch-site", "same-site")])).await,
        403
    );
    assert_eq!(
        status(create(&[("origin", "https://evil.example")])).await,
        403
    );
    assert_eq!(status(create(&[SAME_ORIGIN])).await, 201);
    let host = s.url.trim_start_matches("http://");
    let origin = format!("http://{host}");
    assert_eq!(status(create(&[("origin", origin.as_str())])).await, 201);
    // Reading is fine from anywhere: SameSite keeps the cookie off other
    // sites' requests anyway.
    let read = kiln_tls::client()
        .get(format!("{}/api/v1/orgs/acme/runner-tokens", s.url))
        .header(COOKIE, &cookie)
        .header("sec-fetch-site", "cross-site");
    assert_eq!(status(read).await, 200);
    // A bearer token isn't checked: browsers never add one on their own.
    let bearer = kiln_tls::client()
        .post(format!("{}/api/v1/orgs/acme/runner-tokens", s.url))
        .bearer_auth(TEST_TOKEN)
        .header("sec-fetch-site", "cross-site")
        .json(&json!({}));
    assert_eq!(status(bearer).await, 201);
    // Nor can another site sign a browser in.
    let r = kiln_tls::client()
        .post(format!("{}/api/v1/sessions", s.url))
        .header("sec-fetch-site", "cross-site")
        .json(&json!({ "token": TEST_TOKEN }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 403);
    assert!(r.headers().get(SET_COOKIE).is_none());
}

#[tokio::test]
async fn sessions_end() {
    let Some(s) = TestServer::start().await else {
        return;
    };
    let limits = SessionLimits::default();

    // Unused for longer than the idle limit.
    let idle = sign_in(&s, json!({ "token": TEST_TOKEN })).await.1.unwrap();
    // Used now and then, until the longest a session lasts.
    let used = sign_in(&s, json!({ "token": TEST_TOKEN })).await.1.unwrap();
    s.advance(limits.idle - Duration::from_secs(3600));
    assert_eq!(signed_in(&s, &used).await, 200);
    s.advance(Duration::from_secs(7200));
    assert_eq!(signed_in(&s, &idle).await, 401);
    assert_eq!(signed_in(&s, &used).await, 200);
    let mut left = limits.max - limits.idle;
    while left > Duration::ZERO {
        let step = left.min(limits.idle / 2);
        s.advance(step);
        left -= step;
        assert_eq!(
            signed_in(&s, &used).await,
            if left > Duration::ZERO { 200 } else { 401 }
        );
    }

    // Made with another admin token: changing the token ends sessions.
    // A well-formed token, so the store's check is what refuses it.
    let old = kiln_server::tokens::new(kiln_server::tokens::Kind::Session).unwrap();
    let other = &format!("{}={old}", cookie_name(&s));
    s.app
        .store
        .create_session(
            &kiln_server::tokens::hash(&old),
            kiln_store::SessionOwner::Admin(b"the old token's fingerprint"),
            None,
            None,
            limits,
        )
        .await
        .unwrap();
    assert_eq!(signed_in(&s, other).await, 401);

    // Signing out.
    let mine = sign_in(&s, json!({ "token": TEST_TOKEN })).await.1.unwrap();
    let r = kiln_tls::client()
        .delete(format!("{}/api/v1/sessions/current", s.url))
        .header(COOKIE, &mine)
        .header(SAME_ORIGIN.0, SAME_ORIGIN.1)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 204);
    let cleared = r.headers().get(SET_COOKIE).unwrap().to_str().unwrap();
    assert!(
        cleared.starts_with(&format!("{}=;", cookie_name(&s))) && cleared.contains("Max-Age=0"),
        "{cleared}"
    );
    assert_eq!(signed_in(&s, &mine).await, 401);
}

#[tokio::test]
async fn the_event_stream_takes_the_cookie() {
    let Some(s) = TestServer::start().await else {
        return;
    };
    let cookie = sign_in(&s, json!({ "token": TEST_TOKEN })).await.1.unwrap();
    let req = kiln_tls::client()
        .get(format!("{}/api/v1/orgs/acme/events", s.url))
        .header(COOKIE, &cookie);
    let mut stream = SseStream::open(req).await;
    let hello = stream.next().await.expect("hello");
    assert_eq!(hello.event, "hello");

    // Signing out (in another tab) ends it; reconnecting is refused.
    let r = kiln_tls::client()
        .delete(format!("{}/api/v1/sessions/current", s.url))
        .header(COOKIE, &cookie)
        .header(SAME_ORIGIN.0, SAME_ORIGIN.1)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 204);
    assert!(stream.next().await.is_none());
    let r = kiln_tls::client()
        .get(format!("{}/api/v1/orgs/acme/events", s.url))
        .header(COOKIE, &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 401);
}
