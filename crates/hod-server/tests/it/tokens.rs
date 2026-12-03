//! Personal tokens, `hod login`'s code exchange and step-up through the
//! API (design/auth.md, section 6). Skipped when no Postgres is available.

use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hod_api::{
    AuditPage, CliCodeRedirect, CreatedToken, PersonalToken, PersonalTokenList, Problem,
};
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::auth::{As, Setup};

/// `who`'s request's status, and its body as text.
async fn call(
    t: &Setup,
    method: Method,
    path: &str,
    who: &As,
    body: Option<Value>,
) -> (StatusCode, String) {
    let r = t.send(method, path, who, body).await;
    let status = r.status();
    (status, r.text().await.unwrap())
}

fn problem(text: &str) -> Problem {
    serde_json::from_str(text).unwrap()
}

#[tokio::test]
async fn tokens_act_for_their_user_within_their_cap_and_org() {
    let Some(t) = Setup::new().await else {
        return;
    };
    let (_, owner) = t.user("olive", Some("owner")).await;
    t.s.app.store.ensure_org("other").await.unwrap();

    let run = t.token(&owner, "run").await;
    // Runs: yes. Org settings: no, the cap stops it.
    let (status, text) = call(
        &t,
        Method::POST,
        "/orgs/acme/runs",
        &run,
        Some(t.trigger_body()),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{text}");
    let (status, text) = call(&t, Method::GET, "/orgs/acme/members", &run, None).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{text}");
    // Another org doesn't exist for it, even where its user could look.
    let (status, _) = call(&t, Method::GET, "/orgs/other/projects", &run, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // A token never mints a token, whatever its cap.
    let full = t.token(&owner, "owner").await;
    let (status, text) = call(
        &t,
        Method::POST,
        "/orgs/acme/tokens",
        &full,
        Some(json!({"name": "again"})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{text}");
    assert!(problem(&text).detail.contains("browser"), "{text}");

    // It says what it is.
    let (status, text) = call(&t, Method::GET, "/tokens/current", &run, None).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let current: PersonalToken = serde_json::from_str(&text).unwrap();
    assert_eq!(
        (
            current.org.as_str(),
            current.role,
            current.user_name.as_str()
        ),
        ("acme", hod_api::TokenRole::Run, "olive")
    );
    let (status, _) = call(&t, Method::GET, "/tokens/current", &owner, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Minting is in the audit log, by the user, from where they called.
    let audit: AuditPage = t
        .send(Method::GET, "/orgs/acme/audit", &As::Admin, None)
        .await
        .json()
        .await
        .unwrap();
    let localhost = Some("127.0.0.1".parse().unwrap());
    assert!(
        audit.events.iter().any(|e| e.action == "TokenCreate"
            && e.actor_name.as_deref() == Some("olive")
            && e.ip == localhost),
        "{:?}",
        audit.events
    );
}

#[tokio::test]
async fn a_token_is_no_more_than_its_user_and_the_org_allow() {
    let Some(t) = Setup::new().await else {
        return;
    };
    let (_, member) = t.user("max", Some("member")).await;
    let mint =
        async |body: Value| call(&t, Method::POST, "/orgs/acme/tokens", &member, Some(body)).await;

    let (status, text) = mint(json!({"name": "x", "role": "owner"})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{text}");
    assert!(problem(&text).detail.contains("manage at most"), "{text}");

    // By default: the most the role allows, for 30 days.
    let (status, text) = mint(json!({"name": "laptop"})).await;
    assert_eq!(status, StatusCode::CREATED, "{text}");
    let made: CreatedToken = serde_json::from_str(&text).unwrap();
    assert_eq!(made.info.role, hod_api::TokenRole::Manage);
    let days = (made.info.expires_at - made.info.created_at).whole_days();
    assert_eq!(days, 30);
    assert!(made.token.starts_with("hod_pat_"));

    let (status, _) = call(
        &t,
        Method::PATCH,
        "/orgs/acme",
        &As::Admin,
        Some(json!({"token_max_days": 7})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, text) = mint(json!({"name": "x", "days": 8})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{text}");
    // The default shrinks to the org's maximum.
    let (status, text) = mint(json!({"name": "x"})).await;
    assert_eq!(status, StatusCode::CREATED, "{text}");
    let made: CreatedToken = serde_json::from_str(&text).unwrap();
    assert_eq!(
        (made.info.expires_at - made.info.created_at).whole_days(),
        7
    );
    let (status, _) = call(
        &t,
        Method::PATCH,
        "/orgs/acme",
        &As::Admin,
        Some(json!({"token_max_days": 0})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // The admin token has no tokens of its own.
    let (status, _) = call(
        &t,
        Method::POST,
        "/orgs/acme/tokens",
        &As::Admin,
        Some(json!({"name": "x"})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn tokens_end_when_revoked_expired_or_their_user_leaves() {
    let Some(t) = Setup::new().await else {
        return;
    };
    let (_, owner) = t.user("olive", Some("owner")).await;
    let (max_id, member) = t.user("max", Some("member")).await;
    let mine = t.token(&member, "read").await;
    let leaves = t.token(&member, "read").await;
    let runs = "/orgs/acme/projects/APP/runs";

    // Members list their own; owners everyone's; members can't ask for all.
    let list = async |who: &As, all: bool| {
        let path = if all {
            "/orgs/acme/tokens?all=true"
        } else {
            "/orgs/acme/tokens"
        };
        let (status, text) = call(&t, Method::GET, path, who, None).await;
        (
            status,
            serde_json::from_str::<PersonalTokenList>(&text).ok(),
        )
    };
    let (_, own) = list(&member, false).await;
    assert_eq!(own.unwrap().tokens.len(), 2);
    let (status, _) = list(&member, true).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    t.token(&owner, "read").await;
    let (_, all) = list(&owner, true).await;
    let all = all.unwrap().tokens;
    assert_eq!(all.len(), 3);
    let (_, owners_own) = list(&owner, false).await;
    assert_eq!(owners_own.unwrap().tokens.len(), 1);

    // A token revokes itself (hod logout); a member can't revoke an
    // owner's, an owner can revoke a member's.
    let (status, text) = call(&t, Method::GET, "/tokens/current", &mine, None).await;
    assert_eq!(status, StatusCode::OK);
    let id = serde_json::from_str::<PersonalToken>(&text).unwrap().id;
    let owners = all
        .iter()
        .find(|x| x.user_name == "olive")
        .unwrap()
        .id
        .clone();
    let (status, _) = call(
        &t,
        Method::DELETE,
        &format!("/orgs/acme/tokens/{owners}"),
        &member,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = call(
        &t,
        Method::DELETE,
        &format!("/orgs/acme/tokens/{id}"),
        &mine,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, text) = call(&t, Method::GET, runs, &mine, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{text}");
    assert!(problem(&text).detail.contains("hod login"), "{text}");

    // Leaving the org deletes the member's tokens.
    let (status, _) = call(&t, Method::GET, runs, &leaves, None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = call(
        &t,
        Method::DELETE,
        &format!("/orgs/acme/members/{max_id}"),
        &As::Admin,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = call(&t, Method::GET, runs, &leaves, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // Past its expiry, a token stops working.
    let soon = t.token(&owner, "read").await;
    t.s.advance(Duration::from_secs(31 * 24 * 3600));
    let (status, _) = call(&t, Method::GET, runs, &soon, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn malformed_tokens_are_refused_before_a_lookup() {
    let Some(t) = Setup::new().await else {
        return;
    };
    let (_, owner) = t.user("olive", Some("owner")).await;
    let As::Token(good) = t.token(&owner, "read").await else {
        unreachable!()
    };
    // One character changed: the checksum doesn't match.
    let mut bad = good.into_bytes();
    bad[10] = if bad[10] == b'0' { b'1' } else { b'0' };
    let bad = As::Token(String::from_utf8(bad).unwrap());
    let (status, text) = call(&t, Method::GET, "/orgs/acme/projects/APP/runs", &bad, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{text}");
    assert!(problem(&text).detail.contains("checksum"), "{text}");
}

#[tokio::test]
async fn step_up_changes_need_a_recent_sign_in() {
    let Some(t) = Setup::new().await else {
        return;
    };
    let (_, owner) = t.user("olive", Some("owner")).await;
    let token = t.token(&owner, "owner").await;
    t.s.advance(Duration::from_secs(11 * 60));

    let runner_token = || Some(json!({"pool": "default", "trust": "protected"}));
    let (status, text) = call(
        &t,
        Method::POST,
        "/orgs/acme/runner-tokens",
        &owner,
        runner_token(),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{text}");
    assert_eq!(problem(&text).code.as_deref(), Some("reauth"));
    let (status, text) = call(
        &t,
        Method::POST,
        "/orgs/acme/tokens",
        &owner,
        Some(json!({"name": "x"})),
    )
    .await;
    assert_eq!(
        problem(&text).code.as_deref(),
        Some("reauth"),
        "{status} {text}"
    );

    // Reads, and changes that don't need step-up, go on.
    let (status, _) = call(&t, Method::GET, "/orgs/acme/members", &owner, None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = call(
        &t,
        Method::POST,
        "/orgs/acme/projects/APP/runs/1/cancel",
        &owner,
        None,
    )
    .await;
    assert_ne!(status, StatusCode::UNAUTHORIZED);

    // Tokens and the admin token act without one.
    for who in [&token, &As::Admin] {
        let (status, text) = call(
            &t,
            Method::POST,
            "/orgs/acme/runner-tokens",
            who,
            runner_token(),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{text}");
    }

    // A fresh sign-in may again.
    let (id, _) = t.user("other", Some("owner")).await;
    let fresh = As::Session(t.s.session_for(id).await);
    let (status, _) = call(
        &t,
        Method::POST,
        "/orgs/acme/runner-tokens",
        &fresh,
        runner_token(),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
}

fn challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

#[tokio::test]
async fn hod_login_trades_a_code_and_its_verifier_for_a_token() {
    let Some(t) = Setup::new().await else {
        return;
    };
    let (_, member) = t.user("max", Some("member")).await;
    let verifier = "a-verifier-of-enough-length-for-the-test-0123456789";
    let approve = async |body: Value| {
        call(
            &t,
            Method::POST,
            "/orgs/acme/tokens/cli-codes",
            &member,
            Some(body),
        )
        .await
    };
    let ask = |port: u16| {
        json!({
            "port": port,
            "state": "st4te",
            "code_challenge": challenge(verifier),
            "name": "hod on laptop",
            "role": "run",
        })
    };
    let code_of = |text: &str| {
        let r: CliCodeRedirect = serde_json::from_str(text).unwrap();
        let url = url::Url::parse(&r.redirect).unwrap();
        assert_eq!(url.host_str(), Some("127.0.0.1"));
        assert_eq!(url.path(), "/callback");
        let q: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
        assert_eq!(q["state"], "st4te");
        (url.port(), q["code"].clone())
    };
    let exchange = async |code: &str, verifier: &str| {
        call(
            &t,
            Method::POST,
            "/tokens/exchange",
            &As::Nobody,
            Some(json!({"code": code, "code_verifier": verifier})),
        )
        .await
    };

    // A privileged port, a bad challenge and a role above the user's are
    // refused.
    assert_eq!(approve(ask(80)).await.0, StatusCode::BAD_REQUEST);
    let mut bad = ask(4000);
    bad["code_challenge"] = json!("short");
    assert_eq!(approve(bad).await.0, StatusCode::BAD_REQUEST);
    let mut bad = ask(4000);
    bad["role"] = json!("owner");
    assert_eq!(approve(bad).await.0, StatusCode::BAD_REQUEST);

    // The wrong verifier uses the code up.
    let (status, text) = approve(ask(4000)).await;
    assert_eq!(status, StatusCode::CREATED, "{text}");
    let (port, code) = code_of(&text);
    assert_eq!(port, Some(4000));
    assert_eq!(exchange(&code, "wrong").await.0, StatusCode::BAD_REQUEST);
    assert_eq!(exchange(&code, verifier).await.0, StatusCode::BAD_REQUEST);

    // The right one gets the token, once.
    let (_, text) = approve(ask(4000)).await;
    let (_, code) = code_of(&text);
    let (status, text) = exchange(&code, verifier).await;
    assert_eq!(status, StatusCode::CREATED, "{text}");
    let made: CreatedToken = serde_json::from_str(&text).unwrap();
    assert_eq!(
        (
            made.info.org.as_str(),
            made.info.role,
            made.info.name.as_str()
        ),
        ("acme", hod_api::TokenRole::Run, "hod on laptop")
    );
    assert_eq!(exchange(&code, verifier).await.0, StatusCode::BAD_REQUEST);
    let token = As::Token(made.token);
    let (status, _) = call(
        &t,
        Method::GET,
        "/orgs/acme/projects/APP/runs",
        &token,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    // The token can't approve another.
    assert_eq!(
        call(
            &t,
            Method::POST,
            "/orgs/acme/tokens/cli-codes",
            &token,
            Some(ask(4000))
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );

    // A code lasts a minute.
    let (_, text) = approve(ask(4000)).await;
    let (_, code) = code_of(&text);
    t.s.advance(Duration::from_secs(61));
    assert_eq!(exchange(&code, verifier).await.0, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn revoking_a_token_ends_its_streams() {
    let Some(t) = Setup::new().await else {
        return;
    };
    let (_, owner) = t.user("olive", Some("owner")).await;
    let token = t.token(&owner, "read").await;
    let mut events = t.stream("/orgs/acme/events", &token).await;
    let (_, text) = call(&t, Method::GET, "/tokens/current", &token, None).await;
    let id = serde_json::from_str::<PersonalToken>(&text).unwrap().id;
    let (status, _) = call(
        &t,
        Method::DELETE,
        &format!("/orgs/acme/tokens/{id}"),
        &owner,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    tokio::time::timeout(Duration::from_secs(10), crate::auth::closes(&mut events))
        .await
        .expect("the stream ends");
}

#[tokio::test]
async fn disabling_a_user_ends_their_token_streams() {
    let Some(t) = Setup::new().await else {
        return;
    };
    let (id, owner) = t.user("olive", Some("owner")).await;
    let token = t.token(&owner, "read").await;
    let mut events = t.stream("/orgs/acme/events", &token).await;
    t.s.app.store.set_user_disabled(id, true).await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), crate::auth::closes(&mut events))
        .await
        .expect("the stream ends");
    let (status, _) = call(
        &t,
        Method::GET,
        "/orgs/acme/projects/APP/runs",
        &token,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}
