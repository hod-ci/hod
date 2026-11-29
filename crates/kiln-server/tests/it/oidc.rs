//! The OIDC issuer (docs/design/secrets.md, phase S6): per-org discovery
//! and JWKS, tokens that verify with the published keys, and key rotation.
//! Skipped when no Postgres is available.

use std::time::Duration;

use aws_lc_rs::signature::{RSA_PKCS1_2048_8192_SHA256, RsaPublicKeyComponents};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use kiln_server::oidc::{ACTIVATE_IN, RETIRE_AFTER};
use kiln_server::testing::TestServer;
use serde_json::{Map, Value, json};

async fn get(url: &str) -> (u16, Option<String>, String) {
    let r = kiln_tls::client().get(url).send().await.unwrap();
    let status = r.status().as_u16();
    let cache = r
        .headers()
        .get("cache-control")
        .map(|v| v.to_str().unwrap().to_string());
    (status, cache, r.text().await.unwrap())
}

async fn jwks(s: &TestServer) -> Value {
    let iss = s.app.oidc.as_ref().unwrap().url(s.app.org);
    let (status, _, body) = get(&format!("{iss}/jwks")).await;
    assert_eq!(status, 200, "{body}");
    serde_json::from_str(&body).unwrap()
}

fn kids(jwks: &Value) -> Vec<String> {
    jwks["keys"]
        .as_array()
        .unwrap()
        .iter()
        .map(|k| k["kid"].as_str().unwrap().to_string())
        .collect()
}

/// Checks `token`'s signature against `jwks` alone, as a cloud would, and
/// returns its header and claims.
fn verify(token: &str, jwks: &Value) -> (Value, Value) {
    let parts: Vec<&str> = token.split('.').collect();
    assert_eq!(parts.len(), 3, "{token}");
    let decode =
        |p: &str| -> Value { serde_json::from_slice(&URL_SAFE_NO_PAD.decode(p).unwrap()).unwrap() };
    let header = decode(parts[0]);
    assert_eq!(header["alg"], "RS256");
    assert_eq!(header["typ"], "JWT");
    let key = jwks["keys"]
        .as_array()
        .unwrap()
        .iter()
        .find(|k| k["kid"] == header["kid"])
        .unwrap_or_else(|| panic!("{} isn't published", header["kid"]));
    let b = |m: &str| URL_SAFE_NO_PAD.decode(key[m].as_str().unwrap()).unwrap();
    RsaPublicKeyComponents {
        n: b("n"),
        e: b("e"),
    }
    .verify(
        &RSA_PKCS1_2048_8192_SHA256,
        format!("{}.{}", parts[0], parts[1]).as_bytes(),
        &URL_SAFE_NO_PAD.decode(parts[2]).unwrap(),
    )
    .expect("the signature verifies with the published key");
    (header, decode(parts[1]))
}

fn claims() -> Map<String, Value> {
    json!({"aud": "vault", "sub": "x"})
        .as_object()
        .unwrap()
        .clone()
}

#[tokio::test]
async fn each_org_has_an_issuer_that_publishes_the_keys() {
    let Some(s) = TestServer::start().await else {
        return;
    };
    let issuer = s
        .app
        .oidc
        .as_ref()
        .expect("the test server has a secrets key");
    let iss = format!("{}/oidc/{}", s.url, s.app.org);
    assert_eq!(issuer.url(s.app.org), iss, "the public URL by default");

    let (status, cache, body) = get(&format!("{iss}/.well-known/openid-configuration")).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(cache.as_deref(), Some("public, max-age=900"));
    let d: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(d["issuer"], iss, "byte for byte the URL it is served under");
    assert_eq!(d["jwks_uri"], format!("{iss}/jwks"));
    assert_eq!(d["id_token_signing_alg_values_supported"], json!(["RS256"]));
    for (k, v) in d.as_object().unwrap() {
        assert!(v.as_array().is_none_or(|a| !a.is_empty()), "{k} is empty");
    }

    let keys = jwks(&s).await;
    assert_eq!(kids(&keys).len(), 1, "the server made its first key");

    // Another org's issuer, or a malformed one, isn't here.
    for org in [uuid::Uuid::nil().to_string(), "acme".to_string()] {
        let (status, _, _) = get(&format!("{}/oidc/{org}/jwks", s.url)).await;
        assert_eq!(status, 404, "{org}");
    }

    let signed = issuer.sign(&claims()).await.unwrap();
    let (header, c) = verify(&signed.token, &keys);
    assert_eq!(header["kid"], signed.kid);
    assert_eq!(c["aud"], "vault");
}

#[tokio::test]
async fn a_rotated_key_is_published_before_it_signs() {
    let Some(s) = TestServer::start().await else {
        return;
    };
    let issuer = s.app.oidc.as_ref().unwrap();
    let first = kids(&jwks(&s).await).remove(0);
    let next = issuer.rotate(false).await.unwrap();
    assert_eq!(kids(&jwks(&s).await), [first.clone(), next.clone()]);
    assert_eq!(
        issuer.sign(&claims()).await.unwrap().kid,
        first,
        "the next key doesn't sign yet"
    );

    s.advance(ACTIVATE_IN + Duration::from_secs(1));
    let signed = issuer.sign(&claims()).await.unwrap();
    assert_eq!(signed.kid, next, "it signs once it activates");
    verify(&signed.token, &jwks(&s).await);
    assert_eq!(kids(&jwks(&s).await).len(), 2, "the old key is still out");

    s.advance(RETIRE_AFTER);
    assert_eq!(kids(&jwks(&s).await), [next], "then it retires");
}

#[tokio::test]
async fn rotating_now_drops_a_leaked_key_at_once() {
    let Some(s) = TestServer::start().await else {
        return;
    };
    let issuer = s.app.oidc.as_ref().unwrap();
    let leaked = issuer.sign(&claims()).await.unwrap();
    let next = issuer.rotate(true).await.unwrap();
    let keys = jwks(&s).await;
    assert_eq!(kids(&keys), std::slice::from_ref(&next));
    assert!(!kids(&keys).contains(&leaked.kid));
    assert_eq!(issuer.sign(&claims()).await.unwrap().kid, next);
}

#[tokio::test]
async fn servers_starting_together_make_one_key() {
    let Some(s) = TestServer::start().await else {
        return;
    };
    let issuer = s.app.oidc.as_ref().unwrap();
    assert!(!issuer.ensure_key().await.unwrap(), "a key exists already");
    assert_eq!(kids(&jwks(&s).await).len(), 1);
}

#[tokio::test]
async fn another_servers_rotation_takes_effect_at_once() {
    let Some(s) = TestServer::start().await else {
        return;
    };
    let issuer = s.app.oidc.as_ref().unwrap();
    let leaked = issuer.sign(&claims()).await.unwrap().kid;
    // `kiln-server oidc rotate-key --now` runs in a process of its own.
    let other =
        kiln_server::oidc::Issuer::new(&s.url, s.app.secrets.clone().unwrap(), s.app.store.clone());
    let next = other.rotate(true).await.unwrap();
    let signed = issuer.sign(&claims()).await.unwrap();
    assert_ne!(signed.kid, leaked);
    assert_eq!(signed.kid, next);
    verify(&signed.token, &jwks(&s).await);
}

/// A server whose secrets key was replaced can open the next key, but not
/// the one that signs: that isn't enough (bug sweep 2026-11-29, #14).
#[tokio::test]
async fn a_next_key_it_can_open_doesnt_stand_in_for_the_signing_key() {
    let Some(s) = TestServer::start().await else {
        return;
    };
    let old = s.app.oidc.as_ref().unwrap();
    let signing = old.sign(&claims()).await.unwrap().kid;
    // The secrets key was replaced: the new one opens what it seals only.
    let new_kek: std::sync::Arc<dyn kiln_server::secrets::KeyWrap> =
        std::sync::Arc::new(kiln_server::secrets::FileKey::new(&[42; 32]));
    let ring = kiln_server::secrets::Keyring::new(new_kek, Vec::new()).unwrap();
    let issuer = kiln_server::oidc::Issuer::new(&s.url, ring, s.app.store.clone());
    issuer.rotate(false).await.unwrap();
    assert!(
        issuer.sign(&claims()).await.is_err(),
        "the active key is sealed by the old secrets key"
    );
    assert!(
        issuer.ensure_key().await.unwrap(),
        "a key that signs at once"
    );
    let signed = issuer.sign(&claims()).await.unwrap();
    assert_ne!(signed.kid, signing);
    verify(&signed.token, &jwks(&s).await);
}
