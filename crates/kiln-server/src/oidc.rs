//! Kiln as an OIDC issuer (docs/design/secrets.md, phase S6; ADR-0019).
//!
//! A step granted `identity:` gets short-lived JWTs that clouds and Vault
//! trust instead of a stored key. Each org has its own issuer,
//! `<issuer base>/oidc/<org ID>`, so a trust policy that forgets to check
//! `sub` still trusts only that org. Every issuer publishes the same key set:
//! server-wide RS256 keys (Azure takes no other algorithm), stored in
//! `oidc_keys` with the private half sealed by the secrets keyring
//! (ADR-0018). Without a keyring there is no issuer.
//!
//! The discovery document and the JWKS are built from configuration, never
//! from the request's `Host`: `iss` has to match byte for byte everywhere.
//!
//! Keys rotate with `kiln-server oidc rotate-key`: the next key is published
//! at once and signs a day later, longer than verifiers cache the JWKS; the
//! old one leaves the JWKS an hour after that. `--now` is for a leaked key.

use std::sync::Arc;
use std::time::Duration;

use aws_lc_rs::encoding::AsDer;
use aws_lc_rs::rsa::{KeyPair, KeySize};
use aws_lc_rs::signature::{KeyPair as _, RSA_PKCS1_SHA256};
use axum::Router;
use axum::extract::{Path, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use kiln_store::oidc::{NewOidcKey, OidcKey};
use kiln_store::{OrgId, Store};
use secrecy::ExposeSecret;
use serde_json::{Map, Value, json};
use time::OffsetDateTime;

use crate::App;
use crate::secrets::{Context, Keyring};

/// How long a token is valid. The runner refreshes it before then.
pub const LIFETIME: Duration = Duration::from_secs(5 * 60);

/// How long verifiers may cache the JWKS and the discovery document.
pub const MAX_AGE: Duration = Duration::from_secs(15 * 60);

/// How long a rotated-in key is published before it signs: longer than
/// any verifier caches the JWKS.
pub const ACTIVATE_IN: Duration = Duration::from_secs(24 * 60 * 60);

/// How long an old key stays published after the next one starts signing:
/// longer than any token it signed lives, plus the JWKS's cache time.
pub const RETIRE_AFTER: Duration = Duration::from_secs(60 * 60);

/// Every claim a token carries, for the discovery document.
pub const CLAIMS: &[&str] = &[
    "iss",
    "sub",
    "aud",
    "exp",
    "iat",
    "nbf",
    "jti",
    "org",
    "org_id",
    "project",
    "project_id",
    "ref",
    "ref_type",
    "sha",
    "event",
    "is_default_branch",
    "run_id",
    "run_number",
    "run_attempt",
    "job",
    "job_attempt",
    "step",
];

/// What a token says about where it was signed: its claims, but for the
/// audience and times.
#[derive(Debug, Clone)]
pub struct Subject<'a> {
    /// The org.
    pub org: OrgId,
    /// Its name.
    pub org_name: &'a str,
    /// The project.
    pub project_id: uuid::Uuid,
    /// Its name.
    pub project: &'a str,
    /// The run's event.
    pub event: &'a kiln_pipeline::ir::Event,
    /// The run.
    pub run_id: uuid::Uuid,
    /// Its number in the project.
    pub run_number: i64,
    /// Its attempt.
    pub run_attempt: i32,
    /// The job's name (a matrix instance's, with its values).
    pub job: &'a str,
    /// The job's attempt.
    pub job_attempt: i32,
    /// The step, by index in the job.
    pub step: usize,
}

impl Subject<'_> {
    /// The `sub` claim: `org:NAME@ID:project:NAME@ID:ref:REF`, as GitHub's
    /// immutable subjects are. The IDs keep a renamed or recreated org or
    /// project from matching a policy written for the old one; the names
    /// keep policies readable. Names are `[A-Za-z0-9._-]` and can't hold
    /// the separators, and a git ref can't hold `:`, so it goes last.
    pub fn sub(&self) -> String {
        format!(
            "org:{}@{}:project:{}@{}:ref:{}",
            self.org_name, self.org, self.project, self.project_id, self.event.r#ref
        )
    }

    /// The claims of a token for `audience`, signed at `now`.
    pub fn claims(
        &self,
        iss: &str,
        audience: &str,
        now: OffsetDateTime,
        jti: uuid::Uuid,
    ) -> Map<String, Value> {
        let iat = now.unix_timestamp();
        let lifetime = i64::try_from(LIFETIME.as_secs()).unwrap_or(300);
        let e = self.event;
        let ref_type = if !e.tag.is_empty() {
            Some("tag")
        } else if !e.branch.is_empty() {
            Some("branch")
        } else {
            None
        };
        let mut c = Map::new();
        let mut put = |k: &str, v: Value| {
            c.insert(k.to_string(), v);
        };
        put("iss", iss.into());
        put("sub", self.sub().into());
        put("aud", audience.into());
        put("iat", iat.into());
        // A little in the past, for verifiers whose clock runs behind.
        put("nbf", (iat - 30).into());
        put("exp", (iat + lifetime).into());
        put("jti", jti.to_string().into());
        put("org", self.org_name.into());
        put("org_id", self.org.to_string().into());
        put("project", self.project.into());
        put("project_id", self.project_id.to_string().into());
        put("ref", e.r#ref.clone().into());
        if let Some(t) = ref_type {
            put("ref_type", t.into());
        }
        put("sha", e.sha.clone().into());
        put("event", e.r#type.clone().into());
        put("is_default_branch", e.is_default_branch.into());
        put("run_id", self.run_id.to_string().into());
        put("run_number", self.run_number.into());
        put("run_attempt", self.run_attempt.into());
        put("job", self.job.into());
        put("job_attempt", self.job_attempt.into());
        put("step", (self.step + 1).into());
        c
    }
}

/// Issuing tokens failed.
#[derive(Debug)]
pub enum Error {
    /// The database.
    Store(kiln_store::Error),
    /// Sealing or opening a key, or signing.
    Crypto(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Store(e) => write!(f, "OIDC keys: {e}"),
            Error::Crypto(e) => write!(f, "OIDC keys: {e}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<kiln_store::Error> for Error {
    fn from(e: kiln_store::Error) -> Error {
        Error::Store(e)
    }
}

/// A signed token.
#[derive(Debug, Clone)]
pub struct Signed {
    /// The compact JWT.
    pub token: String,
    /// The key that signed it.
    pub kid: String,
}

/// A key opened for signing.
struct Signer {
    kid: String,
    pair: KeyPair,
}

/// The server's issuer: signs tokens and publishes the keys.
pub struct Issuer {
    base: String,
    keys: Keyring,
    store: Store,
    /// Keys opened so far, by `kid`: opening one unwraps it with the KEK.
    opened: tokio::sync::Mutex<std::collections::HashMap<String, Arc<Signer>>>,
}

impl std::fmt::Debug for Issuer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Issuer")
            .field("base", &self.base)
            .finish_non_exhaustive()
    }
}

impl Issuer {
    /// An issuer whose URLs start with `base` (no trailing slash), sealing
    /// its keys with `keys`.
    pub fn new(base: &str, keys: Keyring, store: Store) -> Issuer {
        Issuer {
            base: base.trim_end_matches('/').to_string(),
            keys,
            store,
            opened: tokio::sync::Mutex::new(std::collections::HashMap::new()),
        }
    }

    /// `org`'s issuer URL: the tokens' `iss`.
    pub fn url(&self, org: OrgId) -> String {
        format!("{}/oidc/{org}", self.base)
    }

    /// `org`'s discovery document, served at
    /// `<issuer>/.well-known/openid-configuration`. Only what a verifier of
    /// ID tokens reads, with no empty lists (OIDC Discovery, section 4.2).
    pub fn discovery(&self, org: OrgId) -> Value {
        let iss = self.url(org);
        json!({
            "issuer": iss,
            "jwks_uri": format!("{iss}/jwks"),
            "response_types_supported": ["id_token"],
            "subject_types_supported": ["public"],
            "id_token_signing_alg_values_supported": ["RS256"],
            "scopes_supported": ["openid"],
            "claims_supported": CLAIMS,
        })
    }

    /// The published keys, as a JWKS: every key that hasn't retired, the
    /// next one included.
    pub async fn jwks(&self) -> Result<Value, Error> {
        jwks(&self.store.oidc_keys().await?)
    }

    /// Makes a key that signs at once when no published key can: the
    /// first key of a new server, or a replacement for keys sealed by a
    /// secrets key this server doesn't have (a lost or replaced key file).
    /// Returns whether it did.
    pub async fn ensure_key(&self) -> Result<bool, Error> {
        let keys = self.store.oidc_keys().await?;
        if keys.iter().any(|k| self.keys.knows(&k.sealed.kek_id)) {
            return Ok(false);
        }
        if keys.is_empty() {
            let key = generate(&self.keys).await?;
            return Ok(self.store.add_first_oidc_key(&key).await?);
        }
        self.rotate(true).await?;
        Ok(true)
    }

    /// Adds the next key: signing after [`ACTIVATE_IN`], or at once with
    /// `now` (a leaked key, whose tokens then stop verifying too). Returns
    /// its `kid`.
    pub async fn rotate(&self, now: bool) -> Result<String, Error> {
        let key = generate(&self.keys).await?;
        let (activate_in, retire_after) = if now {
            (Duration::ZERO, Duration::ZERO)
        } else {
            (ACTIVATE_IN, RETIRE_AFTER)
        };
        self.store
            .rotate_oidc_key(&key, activate_in, retire_after)
            .await?;
        Ok(key.kid)
    }

    /// Signs `claims` with the newest active key.
    pub async fn sign(&self, claims: &Map<String, Value>) -> Result<Signed, Error> {
        let signer = self.signer().await?;
        let header = json!({"alg": "RS256", "typ": "JWT", "kid": signer.kid});
        let input = format!(
            "{}.{}",
            URL_SAFE_NO_PAD.encode(header.to_string()),
            URL_SAFE_NO_PAD.encode(Value::Object(claims.clone()).to_string())
        );
        let mut sig = vec![0u8; signer.pair.public_modulus_len()];
        signer
            .pair
            .sign(
                &RSA_PKCS1_SHA256,
                &aws_lc_rs::rand::SystemRandom::new(),
                input.as_bytes(),
                &mut sig,
            )
            .map_err(|_| Error::Crypto("signing failed".into()))?;
        Ok(Signed {
            token: format!("{input}.{}", URL_SAFE_NO_PAD.encode(sig)),
            kid: signer.kid.clone(),
        })
    }

    /// The key to sign with: the newest published key that has activated,
    /// by the database's clock. The keys are read for every token, so a
    /// rotation by another server, or `rotate-key --now` for a leaked key,
    /// takes effect at once; only opened keys are kept.
    async fn signer(&self) -> Result<Arc<Signer>, Error> {
        let keys = self.store.oidc_keys().await?;
        let key = keys
            .iter()
            .rev()
            .find(|k| k.active)
            .ok_or_else(|| Error::Crypto("no signing key has activated".into()))?;
        let mut opened = self.opened.lock().await;
        opened.retain(|kid, _| keys.iter().any(|k| k.kid == *kid));
        if let Some(s) = opened.get(&key.kid) {
            return Ok(s.clone());
        }
        let signer = Arc::new(self.open(key).await?);
        opened.insert(key.kid.clone(), signer.clone());
        Ok(signer)
    }

    async fn open(&self, key: &OidcKey) -> Result<Signer, Error> {
        let der = self
            .keys
            .open(Context::OidcKey(&key.kid), &key.sealed)
            .await
            .map_err(|e| Error::Crypto(format!("key {}: {e}", key.kid)))?;
        let pair = KeyPair::from_pkcs8(der.expose_secret())
            .map_err(|e| Error::Crypto(format!("key {}: {e}", key.kid)))?;
        Ok(Signer {
            kid: key.kid.clone(),
            pair,
        })
    }
}

/// A new RSA-2048 key, its private half sealed for its `kid`.
pub async fn generate(keys: &Keyring) -> Result<NewOidcKey, Error> {
    let pair = KeyPair::generate(KeySize::Rsa2048)
        .map_err(|_| Error::Crypto("generating a key failed".into()))?;
    let public_der = pair.public_key().as_ref().to_vec();
    let jwk = jwk(&public_der)?;
    let kid = jwk["kid"].as_str().unwrap_or_default().to_string();
    let pkcs8 = AsDer::<aws_lc_rs::encoding::Pkcs8V1Der>::as_der(&pair)
        .map_err(|_| Error::Crypto("encoding a key failed".into()))?;
    let sealed = keys
        .seal(Context::OidcKey(&kid), pkcs8.as_ref())
        .await
        .map_err(|e| Error::Crypto(e.to_string()))?;
    Ok(NewOidcKey {
        kid,
        public_der,
        sealed,
    })
}

/// The JWKS of `keys`.
pub fn jwks(keys: &[OidcKey]) -> Result<Value, Error> {
    let keys = keys
        .iter()
        .map(|k| jwk(&k.public_der))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(json!({ "keys": keys }))
}

/// A public key as a JWK (RFC 7517), with its RFC 7638 thumbprint as `kid`.
pub fn jwk(public_der: &[u8]) -> Result<Value, Error> {
    let (n, e) = rsa_public_parts(public_der)
        .ok_or_else(|| Error::Crypto("a stored public key isn't PKCS#1".into()))?;
    let (n, e) = (URL_SAFE_NO_PAD.encode(n), URL_SAFE_NO_PAD.encode(e));
    // RFC 7638: the required members, in lexical order, no whitespace.
    let canonical = format!(r#"{{"e":"{e}","kty":"RSA","n":"{n}"}}"#);
    let kid = URL_SAFE_NO_PAD.encode(aws_lc_rs::digest::digest(
        &aws_lc_rs::digest::SHA256,
        canonical.as_bytes(),
    ));
    Ok(json!({
        "kty": "RSA",
        "use": "sig",
        "alg": "RS256",
        "kid": kid,
        "n": n,
        "e": e,
    }))
}

/// The modulus and exponent of a DER-encoded PKCS#1 RSAPublicKey
/// (`SEQUENCE { INTEGER n, INTEGER e }`), without leading zero bytes, as a
/// JWK has them (RFC 7518, section 6.3.1).
fn rsa_public_parts(der: &[u8]) -> Option<(&[u8], &[u8])> {
    let (seq, rest) = der_item(der, 0x30)?;
    if !rest.is_empty() {
        return None;
    }
    let (n, rest) = der_item(seq, 0x02)?;
    let (e, rest) = der_item(rest, 0x02)?;
    if !rest.is_empty() {
        return None;
    }
    Some((unsigned(n)?, unsigned(e)?))
}

/// One DER item with `tag`: its contents, and what follows it.
fn der_item(b: &[u8], tag: u8) -> Option<(&[u8], &[u8])> {
    let (&t, b) = b.split_first()?;
    if t != tag {
        return None;
    }
    let (&first, b) = b.split_first()?;
    let (len, b) = if first < 0x80 {
        (usize::from(first), b)
    } else {
        let n = usize::from(first & 0x7f);
        if n == 0 || n > 4 || b.len() < n {
            return None;
        }
        let (len, b) = b.split_at(n);
        (
            len.iter()
                .fold(0usize, |acc, &x| (acc << 8) | usize::from(x)),
            b,
        )
    };
    b.split_at_checked(len)
}

/// A non-negative DER INTEGER's magnitude, without its sign byte.
fn unsigned(int: &[u8]) -> Option<&[u8]> {
    let mut b = int;
    if b.first().is_none_or(|&x| x & 0x80 != 0) {
        return None;
    }
    while b.len() > 1 && b[0] == 0 {
        b = &b[1..];
    }
    Some(b)
}

/// The routes every org's issuer serves, without authentication: clouds
/// fetch them.
pub fn router() -> Router<Arc<App>> {
    Router::new()
        .route(
            "/oidc/{org}/.well-known/openid-configuration",
            get(discovery),
        )
        .route("/oidc/{org}/jwks", get(jwks_route))
}

/// The issuer when `org` is the server's org and it has one.
fn issuer_for<'a>(app: &'a App, org: &str) -> Option<&'a Issuer> {
    let issuer = app.oidc.as_ref()?;
    (org.parse::<uuid::Uuid>().ok()? == app.org.as_uuid()).then_some(issuer)
}

fn cached(body: Value) -> Response {
    (
        [
            (header::CONTENT_TYPE, "application/json".to_string()),
            (
                header::CACHE_CONTROL,
                format!("public, max-age={}", MAX_AGE.as_secs()),
            ),
        ],
        body.to_string(),
    )
        .into_response()
}

async fn discovery(State(app): State<Arc<App>>, Path(org): Path<String>) -> Response {
    match issuer_for(&app, &org) {
        Some(issuer) => cached(issuer.discovery(app.org)),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn jwks_route(State(app): State<Arc<App>>, Path(org): Path<String>) -> Response {
    let Some(issuer) = issuer_for(&app, &org) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    match issuer.jwks().await {
        Ok(body) => cached(body),
        Err(e) => {
            tracing::error!("serving the JWKS: {e}");
            StatusCode::SERVICE_UNAVAILABLE.into_response()
        }
    }
}

#[cfg(test)]
mod tests;
