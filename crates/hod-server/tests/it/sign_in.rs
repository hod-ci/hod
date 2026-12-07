//! Signing in through an OIDC provider and through the GitHub App
//! (design/auth.md, section 5), against [`FakeIdp`] and a fake GitHub.
//! Skipped when no Postgres is available.

use std::sync::{Arc, Mutex};

use hod_api::CurrentSession;
use hod_server::config::{AuthConfig, IdentityRef};
use hod_server::testing::{FakeIdp, IdpKnobs, TEST_TOKEN, TestOptions, TestServer};
use reqwest::StatusCode;
use reqwest::header::{COOKIE, LOCATION, SET_COOKIE};
use serde_json::{Value, json};

/// A client that doesn't follow redirects: the tests walk them.
fn client() -> reqwest::Client {
    hod_tls::http(None)
        .unwrap()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap()
}

async fn start(idp: &FakeIdp, auth: impl FnOnce(&mut AuthConfig)) -> Option<TestServer> {
    let mut config = AuthConfig {
        providers: vec![idp.provider("idp")],
        server_admins: Vec::new(),
    };
    auth(&mut config);
    TestServer::start_opts(TestOptions {
        auth: config,
        ..Default::default()
    })
    .await
}

/// The value `name` gets in a response's `Set-Cookie`s.
fn set_cookie(r: &reqwest::Response, name: &str) -> Option<String> {
    r.headers()
        .get_all(SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find_map(|v| v.strip_prefix(&format!("{name}=")))
        .map(|v| v.split(';').next().unwrap_or_default().to_string())
}

/// The `SameSite` of cookie `name` that `r` sets.
fn same_site(r: &reqwest::Response, name: &str) -> Option<String> {
    r.headers()
        .get_all(SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find(|v| v.starts_with(&format!("{name}=")))?
        .split("; ")
        .find_map(|a| a.strip_prefix("SameSite="))
        .map(String::from)
}

fn location(r: &reqwest::Response) -> String {
    r.headers()[LOCATION].to_str().unwrap().to_string()
}

/// A browser part-way through signing in: back from the provider, before
/// the callback.
struct Returning {
    callback: String,
    login_cookie: String,
}

/// Starts signing in with `provider`, and goes through the provider.
async fn to_callback(s: &TestServer, c: &reqwest::Client, provider: &str) -> Returning {
    to_callback_query(s, c, provider, "").await
}

/// [`to_callback`], with more of `/login/<provider>`'s query (`&a=b`).
async fn to_callback_query(
    s: &TestServer,
    c: &reqwest::Client,
    provider: &str,
    more: &str,
) -> Returning {
    let r = c
        .get(format!("{}/login/{provider}?next=/acme/app{more}", s.url))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::SEE_OTHER, "{:?}", r.text().await);
    let port = s.url.rsplit(':').next().unwrap();
    let login_cookie = set_cookie(&r, &format!("hod_login_{port}")).unwrap();
    // It comes back with the provider's redirect, as only a Lax cookie does.
    let lax = same_site(&r, &format!("hod_login_{port}"));
    assert_eq!(lax.as_deref(), Some("Lax"));
    let r = c.get(location(&r)).send().await.unwrap();
    assert!(r.status().is_redirection(), "{:?}", r.text().await);
    Returning {
        callback: location(&r),
        login_cookie,
    }
}

/// Finishes signing in: the session cookie header, or the login page's
/// error code.
async fn finish(s: &TestServer, c: &reqwest::Client, at: &Returning) -> Result<String, String> {
    let port = s.url.rsplit(':').next().unwrap();
    let r = c
        .get(&at.callback)
        .header(COOKIE, format!("hod_login_{port}={}", at.login_cookie))
        .send()
        .await
        .unwrap();
    callback_result(s, r).await
}

async fn callback_result(s: &TestServer, r: reqwest::Response) -> Result<String, String> {
    let port = s.url.rsplit(':').next().unwrap();
    if r.status() == StatusCode::SEE_OTHER {
        let to = location(&r);
        return Err(to
            .strip_prefix("/login?error=")
            .unwrap_or_else(|| panic!("redirected to {to}"))
            .to_string());
    }
    assert_eq!(r.status(), StatusCode::OK);
    let name = format!("hod_session_{port}");
    let session = set_cookie(&r, &name).unwrap();
    assert_eq!(same_site(&r, &name).as_deref(), Some("Strict"));
    assert_eq!(
        set_cookie(&r, &format!("hod_login_{port}")).as_deref(),
        Some("")
    );
    let page = r.text().await.unwrap();
    assert!(page.contains("url=/acme/app"), "{page}");
    Ok(format!("{name}={session}"))
}

async fn sign_in(s: &TestServer, provider: &str) -> Result<String, String> {
    let c = client();
    let at = to_callback(s, &c, provider).await;
    finish(s, &c, &at).await
}

async fn current(s: &TestServer, cookie: &str) -> CurrentSession {
    let r = client()
        .get(format!("{}/api/v1/sessions/current", s.url))
        .header(COOKIE, cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    r.json().await.unwrap()
}

async fn set_rule(s: &TestServer, rule: &str) -> reqwest::Response {
    client()
        .patch(format!("{}/api/v1/orgs/acme", s.url))
        .bearer_auth(TEST_TOKEN)
        .json(&json!({ "role_rule": rule }))
        .send()
        .await
        .unwrap()
}

#[tokio::test]
async fn signing_in_finds_or_creates_the_user() {
    let idp = FakeIdp::start().await;
    let Some(s) = start(&idp, |_| {}).await else {
        return;
    };
    let providers: Value = client()
        .get(format!("{}/api/v1/sessions/providers", s.url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        providers,
        json!({"providers": [{"name": "idp", "kind": "oidc"}]})
    );

    let cookie = sign_in(&s, "idp").await.unwrap();
    let me = current(&s, &cookie).await;
    let user = me.user.unwrap();
    assert_eq!(user.name, "Alice");
    assert!(me.orgs.is_empty(), "nobody gave a role yet");
    assert!(!me.server_admin);
    // No role: the org isn't there for them.
    let r = client()
        .get(format!("{}/api/v1/orgs/acme/projects", s.url))
        .header(COOKIE, &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::NOT_FOUND);

    // Signing in again finds the same user, with a new session.
    idp.next(json!({"sub": "alice", "name": "Alice Smith"}));
    let again = sign_in(&s, "idp").await.unwrap();
    assert_ne!(again, cookie);
    let me = current(&s, &again).await;
    assert_eq!(me.user.as_ref().unwrap().id, user.id);
    assert_eq!(me.user.unwrap().name, "Alice Smith");
    // Someone else is another user.
    idp.next(json!({"sub": "bob"}));
    let bob = sign_in(&s, "idp").await.unwrap();
    assert_ne!(current(&s, &bob).await.user.unwrap().id, user.id);

    // A disabled user can't sign in, and their sessions end.
    let id = hod_store::UserId::from_uuid(user.id.parse().unwrap());
    s.app.store.set_user_disabled(id, true).await.unwrap();
    idp.next(json!({"sub": "alice"}));
    assert_eq!(sign_in(&s, "idp").await.unwrap_err(), "disabled");
    let r = client()
        .get(format!("{}/api/v1/sessions/current", s.url))
        .header(COOKIE, &again)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);

    // Unknown providers.
    let r = client()
        .get(format!("{}/login/nope", s.url))
        .send()
        .await
        .unwrap();
    assert_eq!(location(&r), "/login?error=unknown_provider");
}

#[tokio::test]
async fn id_tokens_that_arent_for_this_sign_in_are_refused() {
    let idp = FakeIdp::start().await;
    let Some(s) = start(&idp, |_| {}).await else {
        return;
    };
    let other_aud = json!(["hod-test", "someone-else"]);
    for (name, knobs) in [
        (
            "nonce",
            IdpKnobs {
                wrong_nonce: true,
                ..Default::default()
            },
        ),
        (
            "aud",
            IdpKnobs {
                aud: Some(json!("someone-else")),
                ..Default::default()
            },
        ),
        (
            "aud without azp",
            IdpKnobs {
                aud: Some(other_aud.clone()),
                ..Default::default()
            },
        ),
        (
            "azp",
            IdpKnobs {
                aud: Some(other_aud.clone()),
                azp: Some("someone-else".into()),
                ..Default::default()
            },
        ),
        (
            "signature",
            IdpKnobs {
                bad_signature: true,
                ..Default::default()
            },
        ),
        (
            "key",
            IdpKnobs {
                unknown_key: true,
                ..Default::default()
            },
        ),
        (
            "hmac",
            IdpKnobs {
                hmac: true,
                ..Default::default()
            },
        ),
    ] {
        idp.knobs(knobs);
        assert_eq!(sign_in(&s, "idp").await.unwrap_err(), "failed", "{name}");
    }
    // Several audiences with Hod as azp are fine.
    idp.knobs(IdpKnobs {
        aud: Some(other_aud),
        azp: Some("hod-test".into()),
        ..Default::default()
    });
    sign_in(&s, "idp").await.unwrap();
}

#[tokio::test]
async fn the_callback_needs_the_browser_that_started_it() {
    let idp = FakeIdp::start().await;
    let Some(s) = start(&idp, |_| {}).await else {
        return;
    };
    let c = client();
    // Without the sign-in cookie: another browser, given the link.
    let at = to_callback(&s, &c, "idp").await;
    let r = c.get(&at.callback).send().await.unwrap();
    assert_eq!(callback_result(&s, r).await.unwrap_err(), "expired");
    // ... which leaves it for the browser that started it.
    finish(&s, &c, &at).await.unwrap();

    // Another browser's own cookie doesn't do either.
    let mine = to_callback(&s, &c, "idp").await;
    let theirs = to_callback(&s, &c, "idp").await;
    let swapped = Returning {
        callback: mine.callback.clone(),
        login_cookie: theirs.login_cookie.clone(),
    };
    assert_eq!(finish(&s, &c, &swapped).await.unwrap_err(), "expired");
    finish(&s, &c, &theirs).await.unwrap();

    // A callback works once.
    let at = to_callback(&s, &c, "idp").await;
    finish(&s, &c, &at).await.unwrap();
    assert_eq!(finish(&s, &c, &at).await.unwrap_err(), "expired");

    // And for ten minutes.
    let at = to_callback(&s, &c, "idp").await;
    s.advance(std::time::Duration::from_secs(11 * 60));
    assert_eq!(finish(&s, &c, &at).await.unwrap_err(), "expired");

    // The provider saying no.
    let r = c
        .get(format!(
            "{}/login/idp/callback?error=access_denied&state=x",
            s.url
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(callback_result(&s, r).await.unwrap_err(), "refused");
}

#[tokio::test]
async fn a_rotated_key_is_fetched() {
    let idp = FakeIdp::start().await;
    let Some(s) = start(&idp, |_| {}).await else {
        return;
    };
    sign_in(&s, "idp").await.unwrap();
    sign_in(&s, "idp").await.unwrap();
    assert_eq!(idp.jwks_fetches(), 1, "the JWKS is cached");
    idp.rotate();
    sign_in(&s, "idp").await.unwrap();
    assert_eq!(idp.jwks_fetches(), 2);
}

#[tokio::test]
async fn an_unknown_key_fetches_the_jwks_once() {
    let idp = FakeIdp::start().await;
    let Some(s) = start(&idp, |_| {}).await else {
        return;
    };
    idp.knobs(IdpKnobs {
        unknown_key: true,
        ..Default::default()
    });
    assert!(sign_in(&s, "idp").await.is_err());
    assert_eq!(idp.jwks_fetches(), 1, "nothing was cached: one fetch");
    assert!(sign_in(&s, "idp").await.is_err());
    assert_eq!(idp.jwks_fetches(), 2, "not in the cached set: one more");
}

#[tokio::test]
async fn the_role_rule_gives_roles_at_sign_in() {
    let idp = FakeIdp::start().await;
    let Some(s) = start(&idp, |_| {}).await else {
        return;
    };
    let r = set_rule(&s, "claims.groups.size()").await;
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);
    // Someone else owns the org, so the rule may take roles away.
    let boss: Value = client()
        .post(format!("{}/api/v1/users", s.url))
        .bearer_auth(TEST_TOKEN)
        .json(&json!({"name": "boss"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let boss = boss["id"].as_str().unwrap();
    let r = client()
        .put(format!("{}/api/v1/orgs/acme/members/{boss}", s.url))
        .bearer_auth(TEST_TOKEN)
        .json(&json!({"role": "owner"}))
        .send()
        .await
        .unwrap();
    assert!(r.status().is_success(), "{:?}", r.text().await);
    let rule = r#""platform" in claims.groups ? "owner" : "eng" in claims.groups ? "member" : """#;
    let r = set_rule(&s, rule).await;
    assert_eq!(r.status(), StatusCode::OK);
    let org: Value = r.json().await.unwrap();
    assert_eq!(org["role_rule"], rule);

    let role = |me: CurrentSession| me.orgs.first().map(|m| m.role);
    idp.next(json!({"sub": "carol", "groups": ["eng"]}));
    let cookie = sign_in(&s, "idp").await.unwrap();
    assert_eq!(
        role(current(&s, &cookie).await),
        Some(hod_api::OrgRole::Member)
    );
    let r = client()
        .get(format!("{}/api/v1/orgs/acme/projects", s.url))
        .header(COOKIE, &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);

    // Groups from userinfo count when the ID token has none.
    idp.next(json!({"sub": "carol"}));
    idp.knobs(IdpKnobs {
        userinfo: json!({"groups": ["platform"]}).as_object().unwrap().clone(),
        ..Default::default()
    });
    let cookie = sign_in(&s, "idp").await.unwrap();
    assert_eq!(
        role(current(&s, &cookie).await),
        Some(hod_api::OrgRole::Owner)
    );

    // Leaving the group removes the role at the next sign-in; a manual
    // grant stays.
    idp.knobs(IdpKnobs::default());
    idp.next(json!({"sub": "carol", "groups": []}));
    let cookie = sign_in(&s, "idp").await.unwrap();
    assert_eq!(role(current(&s, &cookie).await), None);
    let id = current(&s, &cookie).await.user.unwrap().id;
    let r = client()
        .put(format!("{}/api/v1/orgs/acme/members/{id}", s.url))
        .bearer_auth(TEST_TOKEN)
        .json(&json!({"role": "viewer"}))
        .send()
        .await
        .unwrap();
    assert!(r.status().is_success(), "{:?}", r.text().await);
    idp.next(json!({"sub": "carol", "groups": ["eng"]}));
    let cookie = sign_in(&s, "idp").await.unwrap();
    assert_eq!(
        role(current(&s, &cookie).await),
        Some(hod_api::OrgRole::Member)
    );
    idp.next(json!({"sub": "carol", "groups": []}));
    let cookie = sign_in(&s, "idp").await.unwrap();
    assert_eq!(
        role(current(&s, &cookie).await),
        Some(hod_api::OrgRole::Viewer)
    );

    // A rule that fails leaves roles as they were, and sign-in works.
    set_rule(&s, r#""eng" in claims.groups ? "member" : "viewer""#).await;
    idp.next(json!({"sub": "carol"}));
    let cookie = sign_in(&s, "idp").await.unwrap();
    assert_eq!(
        role(current(&s, &cookie).await),
        Some(hod_api::OrgRole::Viewer)
    );
    // Removing the rule.
    let r = set_rule(&s, "").await;
    let org: Value = r.json().await.unwrap();
    assert_eq!(org.get("role_rule"), None);
}

#[tokio::test]
async fn config_names_server_admins_by_identity() {
    let idp = FakeIdp::start().await;
    let issuer = idp.issuer();
    let Some(s) = start(&idp, |a| {
        a.server_admins.push(IdentityRef {
            issuer: issuer.clone(),
            subject: "root".into(),
        });
    })
    .await
    else {
        return;
    };
    idp.next(json!({"sub": "root"}));
    let cookie = sign_in(&s, "idp").await.unwrap();
    let me = current(&s, &cookie).await;
    assert!(me.server_admin);
    assert!(me.user.unwrap().config_admin);
    let r = client()
        .get(format!("{}/api/v1/users", s.url))
        .header(COOKIE, &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    // Same subject, another login: still found by subject only.
    idp.next(json!({"sub": "alice", "preferred_username": "root"}));
    let cookie = sign_in(&s, "idp").await.unwrap();
    assert!(!current(&s, &cookie).await.server_admin);
}

/// A fake GitHub: the OAuth endpoints and the API calls sign-in makes.
async fn fake_github(teams_calls: Arc<Mutex<usize>>) -> String {
    use axum::routing::{get, post};
    let app = axum::Router::new()
        .route(
            "/login/oauth/access_token",
            post(|body: String| async move {
                if body.contains("code=good") && body.contains("code_verifier=") {
                    axum::Json(json!({"access_token": "ghu_test"}))
                } else {
                    axum::Json(json!({"error": "bad_verification_code"}))
                }
            }),
        )
        .route(
            "/api/user",
            get(|| async { axum::Json(json!({"id": 4242, "login": "octo", "name": "Octo Cat"})) }),
        )
        .route(
            "/api/user/memberships/orgs",
            get(|| async {
                axum::Json(json!([
                    {"organization": {"login": "acme-gh"}, "role": "member", "state": "active"}
                ]))
            }),
        )
        // The App, owned by the org `acme-gh` and installed there.
        .route(
            "/api/app",
            get(|| async {
                axum::Json(json!({
                    "slug": "hod-acme",
                    "owner": {"login": "acme-gh", "id": 77, "type": "Organization"}
                }))
            }),
        )
        .route(
            "/api/orgs/acme-gh/installation",
            get(|| async { axum::Json(json!({"id": 9})) }),
        )
        .route(
            "/api/user/teams",
            get(move || {
                *teams_calls.lock().unwrap() += 1;
                async { axum::Json(json!([{"slug": "sre", "organization": {"login": "acme-gh"}}])) }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    url
}

#[tokio::test]
async fn github_sign_in_reads_orgs_and_teams_only_when_a_rule_needs_them() {
    let teams = Arc::new(Mutex::new(0));
    let gh = fake_github(teams.clone()).await;
    let app = hod_forge::GitHubApp {
        app_id: "1".into(),
        client_id: "Iv1.test".into(),
        client_secret: Some("gh-secret".into()),
        private_key: hod_server::testing::TEST_GITHUB_KEY.into(),
        webhook_secret: hod_server::testing::TEST_WEBHOOK_SECRET.into(),
        url: "https://github.com".into(),
    };
    let Some(s) = TestServer::start_opts(TestOptions {
        github: Some((app, gh.clone(), format!("{gh}/api"))),
        ..Default::default()
    })
    .await
    else {
        return;
    };
    let c = client();
    let r = c
        .get(format!("{}/login/github?next=/acme/app", s.url))
        .send()
        .await
        .unwrap();
    let to = location(&r);
    assert!(
        to.starts_with(&format!("{gh}/login/oauth/authorize?client_id=Iv1.test")),
        "{to}"
    );
    assert!(to.contains("code_challenge_method=S256"), "{to}");
    let state = url::Url::parse(&to)
        .unwrap()
        .query_pairs()
        .find(|(k, _)| k == "state")
        .unwrap()
        .1
        .to_string();
    let port = s.url.rsplit(':').next().unwrap();
    let at = Returning {
        callback: format!("{}/login/github/callback?code=good&state={state}", s.url),
        login_cookie: set_cookie(&r, &format!("hod_login_{port}")).unwrap(),
    };
    let cookie = finish(&s, &c, &at).await.unwrap();
    let me = current(&s, &cookie).await;
    assert_eq!(me.user.unwrap().name, "Octo Cat");
    assert_eq!(*teams.lock().unwrap(), 0, "no rule reads teams");
    let id = s
        .app
        .store
        .user_by_identity("https://github.com", "4242")
        .await
        .unwrap();
    assert!(
        id.is_some(),
        "the identity is GitHub's numeric ID at the App's URL"
    );

    set_rule(
        &s,
        r#""acme-gh/sre" in claims.teams && claims.org_roles["acme-gh"] == "member" ? "member" : """#,
    )
    .await;
    let r = c
        .get(format!("{}/login/github?next=/acme/app", s.url))
        .send()
        .await
        .unwrap();
    let state = url::Url::parse(&location(&r))
        .unwrap()
        .query_pairs()
        .find(|(k, _)| k == "state")
        .unwrap()
        .1
        .to_string();
    let at = Returning {
        callback: format!("{}/login/github/callback?code=good&state={state}", s.url),
        login_cookie: set_cookie(&r, &format!("hod_login_{port}")).unwrap(),
    };
    let cookie = finish(&s, &c, &at).await.unwrap();
    assert_eq!(*teams.lock().unwrap(), 1);
    assert_eq!(
        current(&s, &cookie).await.orgs.first().map(|m| m.role),
        Some(hod_api::OrgRole::Member)
    );
}

/// The GitHub App the tests sign in through, at `https://github.com`.
fn test_app() -> hod_forge::GitHubApp {
    hod_forge::GitHubApp {
        app_id: "1".into(),
        client_id: "Iv1.test".into(),
        client_secret: Some("gh-secret".into()),
        private_key: hod_server::testing::TEST_GITHUB_KEY.into(),
        webhook_secret: hod_server::testing::TEST_WEBHOOK_SECRET.into(),
        url: "https://github.com".into(),
    }
}

/// A test server whose GitHub sign-in and App talk to the fake at `gh`.
async fn github_server(gh: &str) -> Option<(TestServer, hod_forge::GitHub)> {
    let s = TestServer::start_opts(TestOptions {
        github: Some((test_app(), gh.to_string(), format!("{gh}/api"))),
        ..Default::default()
    })
    .await?;
    let github = hod_forge::GitHub::new(&test_app())
        .unwrap()
        .with_api_url(&format!("{gh}/api"));
    Some((s, github))
}

/// Signs in through the fake GitHub as `octo`: the session cookie.
async fn sign_in_github(s: &TestServer, c: &reqwest::Client) -> String {
    let r = c
        .get(format!("{}/login/github?next=/acme/app", s.url))
        .send()
        .await
        .unwrap();
    let state = url::Url::parse(&location(&r))
        .unwrap()
        .query_pairs()
        .find(|(k, _)| k == "state")
        .unwrap()
        .1
        .to_string();
    let port = s.url.rsplit(':').next().unwrap();
    let at = Returning {
        callback: format!("{}/login/github/callback?code=good&state={state}", s.url),
        login_cookie: set_cookie(&r, &format!("hod_login_{port}")).unwrap(),
    };
    finish(s, c, &at).await.unwrap()
}

#[tokio::test]
async fn the_default_rule_from_github_is_set_once_for_the_apps_org() {
    let gh = fake_github(Arc::new(Mutex::new(0))).await;
    let Some((s, github)) = github_server(&gh).await else {
        return;
    };
    let seed = || hod_server::auth::default_rule::seed(&s.app, &github);

    let rule = seed().await.unwrap().expect("a fresh org gets the rule");
    assert!(rule.contains(r#""acme-gh" in claims.org_roles"#), "{rule}");
    assert_eq!(
        s.app.store.role_rule(s.app.org).await.unwrap().as_deref(),
        Some(rule.as_str())
    );
    let by_hod = hod_store::AuditFilter {
        actor: Some(hod_store::AuditActor::Server),
        ..Default::default()
    };
    let events = s
        .app
        .store
        .audit_events(s.app.org, &by_hod, None, 10)
        .await
        .unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].details["seeded"], json!(true));

    // octo is a member of acme-gh on GitHub.
    let cookie = sign_in_github(&s, &client()).await;
    assert_eq!(
        current(&s, &cookie).await.orgs.first().map(|m| m.role),
        Some(hod_api::OrgRole::Member)
    );

    // Seeded once: an owner who removes it keeps it removed.
    assert_eq!(seed().await.unwrap(), None);
    assert!(set_rule(&s, "").await.status().is_success());
    assert_eq!(seed().await.unwrap(), None);
    assert_eq!(s.app.store.role_rule(s.app.org).await.unwrap(), None);
}

#[tokio::test]
async fn an_org_with_a_rule_of_its_own_keeps_it() {
    let gh = fake_github(Arc::new(Mutex::new(0))).await;
    let Some((s, github)) = github_server(&gh).await else {
        return;
    };
    let mine = r#"claims.login == "octo" ? "viewer" : """#;
    assert!(set_rule(&s, mine).await.status().is_success());
    let seeded = hod_server::auth::default_rule::seed(&s.app, &github).await;
    assert_eq!(seeded.unwrap(), None);
    assert_eq!(
        s.app.store.role_rule(s.app.org).await.unwrap().as_deref(),
        Some(mine)
    );
}

#[tokio::test]
async fn a_manual_run_is_linked_to_the_user_who_triggered_it() {
    let idp = FakeIdp::start().await;
    let Some(s) = start(&idp, |_| {}).await else {
        return;
    };
    set_rule(&s, r#""member""#).await;
    let cookie = sign_in(&s, "idp").await.unwrap();
    let me = current(&s, &cookie).await.user.unwrap();
    let repo = hod_server::testing::GitRepo::new(
        "sign-in-run",
        &[(
            ".hod/pipeline.yaml",
            "version: 0\non:\n  push: {}\njobs:\n  build:\n    steps: [{run: make}]\n",
        )],
    );
    let r = client()
        .post(format!("{}/api/v1/orgs/acme/runs", s.url))
        .header(COOKIE, &cookie)
        .json(&json!({"repo_url": repo.url(), "sha": repo.git(&["rev-parse", "HEAD"])}))
        .send()
        .await
        .unwrap();
    assert!(r.status().is_success(), "{:?}", r.text().await);
    let run: Value = r.json().await.unwrap();
    let id = run["id"].as_str().unwrap().parse().unwrap();
    let user = s.app.store.run_actor_user(s.app.org, id).await.unwrap();
    assert_eq!(user.map(|u| u.to_string()), Some(me.id));
}

#[tokio::test]
async fn step_up_signs_in_again_through_the_provider() {
    let idp = FakeIdp::start().await;
    let Some(s) = start(&idp, |_| {}).await else {
        return;
    };
    let c = client();
    let cookie = sign_in(&s, "idp").await.unwrap();
    let me = current(&s, &cookie).await;
    assert_eq!(me.provider.as_deref(), Some("idp"));
    let id = me.user.unwrap().id;
    let r = c
        .put(format!("{}/api/v1/orgs/acme/members/{id}", s.url))
        .bearer_auth(TEST_TOKEN)
        .json(&json!({"role": "owner"}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::NO_CONTENT);
    let runner_token = async |cookie: &str| {
        c.post(format!("{}/api/v1/orgs/acme/runner-tokens", s.url))
            .header(COOKIE, cookie)
            .header("sec-fetch-site", "same-origin")
            .json(&json!({"pool": "default", "trust": "protected"}))
            .send()
            .await
            .unwrap()
    };
    assert_eq!(runner_token(&cookie).await.status(), StatusCode::CREATED);

    // Eleven minutes on, the change needs a new sign-in.
    let ahead = 11 * 60;
    s.advance(std::time::Duration::from_secs(ahead));
    let r = runner_token(&cookie).await;
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
    let p: hod_api::Problem = r.json().await.unwrap();
    assert_eq!(p.code.as_deref(), Some("reauth"));

    // A provider that doesn't sign the user in again is refused.
    let at = to_callback_query(&s, &c, "idp", "&reauth=1").await;
    assert_eq!(idp.last_authorize("prompt").as_deref(), Some("login"));
    assert_eq!(idp.last_authorize("max_age").as_deref(), Some("0"));
    assert_eq!(finish(&s, &c, &at).await.unwrap_err(), "reauth_failed");

    // One that does gives a new session that may.
    idp.knobs(IdpKnobs {
        auth_time_ahead: i64::try_from(ahead).unwrap(),
        ..IdpKnobs::default()
    });
    let at = to_callback_query(&s, &c, "idp", "&reauth=1").await;
    let fresh = finish(&s, &c, &at).await.unwrap();
    assert_eq!(runner_token(&fresh).await.status(), StatusCode::CREATED);

    // An ordinary sign-in doesn't ask the provider for one, and one the
    // provider waved through on an hour-old sign-in of its own isn't
    // recent either.
    idp.knobs(IdpKnobs {
        auth_time_ahead: i64::try_from(ahead).unwrap() - 3600,
        ..IdpKnobs::default()
    });
    let at = to_callback(&s, &c, "idp").await;
    assert_eq!(idp.last_authorize("prompt"), None);
    let silent = finish(&s, &c, &at).await.unwrap();
    let r = runner_token(&silent).await;
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn owners_try_a_role_rule_on_their_own_sign_in() {
    let idp = FakeIdp::start().await;
    let Some(s) = start(&idp, |_| {}).await else {
        return;
    };
    assert_eq!(
        set_rule(&s, r#""admins" in claims.groups ? "owner" : """#)
            .await
            .status(),
        StatusCode::OK
    );
    idp.next(json!({"sub": "olga", "name": "Olga", "preferred_username": "olga", "groups": ["admins", "eng"]}));
    let cookie = sign_in(&s, "idp").await.unwrap();

    // The sign-in is recorded on the user, with the provider's name.
    let me = current(&s, &cookie).await;
    let user = me.user.unwrap();
    assert!(user.last_sign_in_at.is_some());
    assert_eq!(user.identities.len(), 1);
    assert_eq!(
        (
            user.identities[0].provider.as_str(),
            user.identities[0].login.as_str()
        ),
        ("idp", "olga")
    );

    let try_rule = |cookie: String, rule: &'static str| {
        let s = &s;
        async move {
            client()
                .post(format!("{}/api/v1/orgs/acme/role-rule/try", s.url))
                .header(COOKIE, cookie)
                .header("sec-fetch-site", "same-origin")
                .json(&json!({ "rule": rule }))
                .send()
                .await
                .unwrap()
        }
    };
    let r = try_rule(cookie.clone(), r#""eng" in claims.groups ? "member" : """#).await;
    assert_eq!(r.status(), StatusCode::OK);
    let trial: hod_api::RoleRuleTrial = r.json().await.unwrap();
    assert_eq!(trial.role, Some(hod_api::OrgRole::Member));
    assert_eq!(trial.claims["groups"], json!(["admins", "eng"]));
    let r = try_rule(cookie.clone(), r#""ops" in claims.groups ? "member" : """#).await;
    let trial: hod_api::RoleRuleTrial = r.json().await.unwrap();
    assert_eq!(trial.role, None);
    // A rule that doesn't check is refused, as when saving it.
    let r = try_rule(cookie.clone(), "claims.groups +").await;
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);

    // A session that didn't come from a provider has no claims to try.
    let owner = me_id(&user.id);
    let plain = s.session_for(owner).await;
    let r = try_rule(plain, r#""""#).await;
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);
    let p: hod_api::Problem = r.json().await.unwrap();
    assert_eq!(p.code.as_deref(), Some("no_claims"));
}

fn me_id(id: &str) -> hod_auth::UserId {
    hod_auth::UserId::from_uuid(id.parse().unwrap())
}
