//! [`FakeIdp`]: an OIDC provider for sign-in tests (design/auth.md,
//! phase A2). Its `/authorize` signs in whoever [`FakeIdp::next`] names at
//! once and redirects back with a code; `/token` checks the client secret
//! and the PKCE verifier, and answers with an RS256 ID token. Knobs make
//! it misbehave the ways sign-in must refuse.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use aws_lc_rs::rsa::{KeyPair, KeySize};
use aws_lc_rs::signature::{KeyPair as _, RSA_PKCS1_SHA256};
use axum::Router;
use axum::extract::{Form, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

/// The client ID a [`FakeIdp`] knows Kiln by.
pub const IDP_CLIENT_ID: &str = "kiln-test";
/// Its client secret.
pub const IDP_CLIENT_SECRET: &str = "kiln-test-secret";

/// How a [`FakeIdp`] misbehaves.
#[derive(Debug, Clone, Default)]
pub struct IdpKnobs {
    /// Sign ID tokens with a nonce that isn't the request's.
    pub wrong_nonce: bool,
    /// Give ID tokens this audience instead of the client ID.
    pub aud: Option<Value>,
    /// Give ID tokens this `azp`.
    pub azp: Option<String>,
    /// Sign ID tokens with a key that isn't in the JWKS.
    pub unknown_key: bool,
    /// Break ID tokens' signatures.
    pub bad_signature: bool,
    /// Sign with HS256 and the client secret, which must be refused.
    pub hmac: bool,
    /// Claims userinfo adds, for the subject it signs in.
    pub userinfo: Map<String, Value>,
    /// Seconds added to `auth_time` (now): a test whose server clock runs
    /// ahead sets it to match, and a negative one makes a sign-in stale.
    pub auth_time_ahead: i64,
}

struct Pending {
    nonce: String,
    challenge: String,
    redirect_uri: String,
    claims: Map<String, Value>,
}

struct Key {
    pair: KeyPair,
    jwk: Value,
}

impl Key {
    fn new() -> Key {
        let pair = KeyPair::generate(KeySize::Rsa2048).unwrap();
        let jwk = crate::oidc::jwk(pair.public_key().as_ref()).unwrap();
        Key { pair, jwk }
    }

    fn kid(&self) -> &str {
        self.jwk["kid"].as_str().unwrap()
    }
}

struct Inner {
    url: String,
    /// The JWKS; the first key signs.
    keys: Vec<Key>,
    next: Map<String, Value>,
    knobs: IdpKnobs,
    codes: HashMap<String, Pending>,
    tokens: HashMap<String, String>,
    jwks_fetches: usize,
    /// The last authorization request's query.
    last_authorize: HashMap<String, String>,
}

/// A fake OIDC provider on a port of its own. Stops when dropped.
#[derive(Clone)]
pub struct FakeIdp {
    inner: Arc<Mutex<Inner>>,
    _task: Arc<AbortOnDrop>,
}

struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl FakeIdp {
    /// Starts a provider that signs in subject `alice` until told otherwise.
    pub async fn start() -> FakeIdp {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let inner = Arc::new(Mutex::new(Inner {
            url,
            keys: vec![Key::new()],
            next: json!({ "sub": "alice", "name": "Alice", "preferred_username": "alice" })
                .as_object()
                .unwrap()
                .clone(),
            knobs: IdpKnobs::default(),
            codes: HashMap::new(),
            tokens: HashMap::new(),
            jwks_fetches: 0,
            last_authorize: HashMap::new(),
        }));
        let app = Router::new()
            .route("/.well-known/openid-configuration", get(discovery))
            .route("/jwks", get(jwks))
            .route("/authorize", get(authorize))
            .route("/token", post(token))
            .route("/userinfo", get(userinfo))
            // Who signs in next, for tests outside the process (Playwright).
            .route("/next", post(set_next))
            .with_state(inner.clone());
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        FakeIdp {
            inner,
            _task: Arc::new(AbortOnDrop(task)),
        }
    }

    /// Its issuer URL.
    pub fn issuer(&self) -> String {
        self.inner.lock().unwrap().url.clone()
    }

    /// The provider to configure, named `name`.
    pub fn provider(&self, name: &str) -> crate::config::OidcProvider {
        crate::config::OidcProvider {
            name: name.into(),
            issuer: self.issuer(),
            client_id: IDP_CLIENT_ID.into(),
            client_secret: IDP_CLIENT_SECRET.into(),
            scopes: vec!["openid".into(), "profile".into(), "groups".into()],
        }
    }

    /// Signs in a user with these claims next (`sub` among them).
    pub fn next(&self, claims: Value) {
        self.inner.lock().unwrap().next = claims.as_object().unwrap().clone();
    }

    /// Sets how it misbehaves.
    pub fn knobs(&self, knobs: IdpKnobs) {
        self.inner.lock().unwrap().knobs = knobs;
    }

    /// Replaces its key with a new one, as providers rotate keys.
    pub fn rotate(&self) {
        self.inner.lock().unwrap().keys = vec![Key::new()];
    }

    /// The last authorization request's query parameter `name`.
    pub fn last_authorize(&self, name: &str) -> Option<String> {
        self.inner.lock().unwrap().last_authorize.get(name).cloned()
    }

    /// How many times its JWKS was fetched.
    pub fn jwks_fetches(&self) -> usize {
        self.inner.lock().unwrap().jwks_fetches
    }
}

type St = State<Arc<Mutex<Inner>>>;

async fn discovery(State(s): St) -> Response {
    let url = s.lock().unwrap().url.clone();
    axum::Json(json!({
        "issuer": url,
        "authorization_endpoint": format!("{url}/authorize"),
        "token_endpoint": format!("{url}/token"),
        "jwks_uri": format!("{url}/jwks"),
        "userinfo_endpoint": format!("{url}/userinfo"),
        "response_types_supported": ["code"],
        "subject_types_supported": ["public"],
        "id_token_signing_alg_values_supported": ["RS256"],
        "token_endpoint_auth_methods_supported": ["client_secret_basic"],
    }))
    .into_response()
}

async fn set_next(State(s): St, axum::Json(claims): axum::Json<Value>) -> Response {
    match claims.as_object() {
        Some(c) if c.contains_key("sub") => {
            s.lock().unwrap().next = c.clone();
            StatusCode::NO_CONTENT.into_response()
        }
        _ => (StatusCode::BAD_REQUEST, "claims with a sub").into_response(),
    }
}

async fn jwks(State(s): St) -> Response {
    let mut i = s.lock().unwrap();
    i.jwks_fetches += 1;
    let keys: Vec<Value> = i.keys.iter().map(|k| k.jwk.clone()).collect();
    axum::Json(json!({ "keys": keys })).into_response()
}

async fn authorize(State(s): St, Query(q): Query<HashMap<String, String>>) -> Response {
    let get = |k: &str| q.get(k).cloned().unwrap_or_default();
    if get("client_id") != IDP_CLIENT_ID
        || get("response_type") != "code"
        || get("code_challenge_method") != "S256"
        || !get("scope").split(' ').any(|s| s == "openid")
    {
        return (StatusCode::BAD_REQUEST, "bad authorization request").into_response();
    }
    let code = URL_SAFE_NO_PAD.encode(rand_bytes());
    let mut i = s.lock().unwrap();
    i.last_authorize = q.clone();
    let pending = Pending {
        nonce: get("nonce"),
        challenge: get("code_challenge"),
        redirect_uri: get("redirect_uri"),
        claims: i.next.clone(),
    };
    i.codes.insert(code.clone(), pending);
    let mut to = url::Url::parse(&get("redirect_uri")).unwrap();
    to.query_pairs_mut()
        .append_pair("code", &code)
        .append_pair("state", &get("state"));
    Redirect::to(to.as_str()).into_response()
}

fn rand_bytes() -> [u8; 24] {
    let mut b = [0u8; 24];
    getrandom::fill(&mut b).unwrap();
    b
}

async fn token(
    State(s): St,
    headers: HeaderMap,
    Form(f): Form<HashMap<String, String>>,
) -> Response {
    let basic = format!(
        "Basic {}",
        STANDARD.encode(format!("{IDP_CLIENT_ID}:{IDP_CLIENT_SECRET}"))
    );
    if headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        != Some(basic.as_str())
    {
        return (
            StatusCode::UNAUTHORIZED,
            axum::Json(json!({"error": "invalid_client"})),
        )
            .into_response();
    }
    let get = |k: &str| f.get(k).cloned().unwrap_or_default();
    let mut i = s.lock().unwrap();
    let Some(p) = i.codes.remove(&get("code")) else {
        return (
            StatusCode::BAD_REQUEST,
            axum::Json(json!({"error": "invalid_grant"})),
        )
            .into_response();
    };
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(get("code_verifier").as_bytes()));
    if challenge != p.challenge || get("redirect_uri") != p.redirect_uri {
        return (
            StatusCode::BAD_REQUEST,
            axum::Json(json!({"error": "invalid_grant"})),
        )
            .into_response();
    }
    let now = time::OffsetDateTime::now_utc().unix_timestamp();
    let mut claims = p.claims.clone();
    let k = i.knobs.clone();
    claims.insert("iss".into(), json!(i.url));
    claims.insert("aud".into(), k.aud.clone().unwrap_or(json!(IDP_CLIENT_ID)));
    if let Some(azp) = &k.azp {
        claims.insert("azp".into(), json!(azp));
    }
    claims.insert("iat".into(), json!(now));
    claims.insert("exp".into(), json!(now + 300));
    claims.insert("auth_time".into(), json!(now + k.auth_time_ahead));
    let nonce = if k.wrong_nonce {
        "not-it".into()
    } else {
        p.nonce
    };
    claims.insert("nonce".into(), json!(nonce));
    let id_token = if k.hmac {
        let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"HS256","typ":"JWT"}"#);
        let body = URL_SAFE_NO_PAD.encode(Value::Object(claims.clone()).to_string());
        let input = format!("{header}.{body}");
        let key =
            aws_lc_rs::hmac::Key::new(aws_lc_rs::hmac::HMAC_SHA256, IDP_CLIENT_SECRET.as_bytes());
        let sig = aws_lc_rs::hmac::sign(&key, input.as_bytes());
        format!("{input}.{}", URL_SAFE_NO_PAD.encode(sig.as_ref()))
    } else {
        let other;
        let key = if k.unknown_key {
            other = Key::new();
            &other
        } else {
            &i.keys[0]
        };
        let mut t = sign(key, &claims);
        if k.bad_signature {
            // Flip a bit in the signature's first character.
            let at = t.rfind('.').unwrap() + 1;
            let c = if t.as_bytes()[at] == b'A' { "B" } else { "A" };
            t.replace_range(at..=at, c);
        }
        t
    };
    let access = URL_SAFE_NO_PAD.encode(rand_bytes());
    let sub = claims["sub"].as_str().unwrap_or_default().to_string();
    i.tokens.insert(access.clone(), sub);
    axum::Json(json!({
        "access_token": access,
        "token_type": "Bearer",
        "expires_in": 300,
        "id_token": id_token,
    }))
    .into_response()
}

fn sign(key: &Key, claims: &Map<String, Value>) -> String {
    let header = URL_SAFE_NO_PAD
        .encode(json!({ "alg": "RS256", "typ": "JWT", "kid": key.kid() }).to_string());
    let body = URL_SAFE_NO_PAD.encode(Value::Object(claims.clone()).to_string());
    let input = format!("{header}.{body}");
    let mut sig = vec![0; key.pair.public_modulus_len()];
    key.pair
        .sign(
            &RSA_PKCS1_SHA256,
            &aws_lc_rs::rand::SystemRandom::new(),
            input.as_bytes(),
            &mut sig,
        )
        .unwrap();
    format!("{input}.{}", URL_SAFE_NO_PAD.encode(sig))
}

async fn userinfo(State(s): St, headers: HeaderMap) -> Response {
    let i = s.lock().unwrap();
    let token = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or_default();
    let Some(sub) = i.tokens.get(token) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let mut info = i.knobs.userinfo.clone();
    info.insert("sub".into(), json!(sub));
    axum::Json(Value::Object(info)).into_response()
}
