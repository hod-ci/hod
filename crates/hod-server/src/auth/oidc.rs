//! Signing in through an OIDC provider: Hod as the relying party
//! (design/auth.md, section 5). Hod's own issuer, for jobs, is
//! `crate::oidc`.
//!
//! The authorization code flow with PKCE (RFC 7636, S256), then the ID
//! token checked as OIDC Core 3.1.3.7 says: signature with a key from the
//! provider's JWKS (fetched again when the token names a key it doesn't
//! have), `iss`, `aud`, `azp`, `exp`, `iat` and `nonce`. The provider's
//! access token is used only for its userinfo endpoint, then dropped.

use std::time::{Duration, Instant};

use jsonwebtoken::jwk::JwkSet;
use jsonwebtoken::{Algorithm, DecodingKey, Validation};
use secrecy::ExposeSecret;
use serde::Deserialize;
use serde_json::{Map, Value};
use tokio::sync::Mutex;

use crate::config::OidcProvider;

/// How long a discovery document is kept.
const DISCOVERY_TTL: Duration = Duration::from_secs(3600);

/// The signature algorithms an ID token may use: public-key ones only,
/// never `none` or an HMAC keyed with the client secret.
const ALGORITHMS: &[Algorithm] = &[
    Algorithm::RS256,
    Algorithm::RS384,
    Algorithm::RS512,
    Algorithm::PS256,
    Algorithm::PS384,
    Algorithm::PS512,
    Algorithm::ES256,
    Algorithm::ES384,
    Algorithm::EdDSA,
];

/// Why a sign-in failed. The message is for the server's log; people see
/// only that it failed.
#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    /// The provider couldn't be reached, or answered wrongly.
    #[error("{0}")]
    Provider(String),
    /// The ID token isn't valid for this sign-in.
    #[error("the ID token isn't valid: {0}")]
    Token(String),
}

/// What the provider says about who signed in.
#[derive(Debug, Clone)]
pub(crate) struct Identity {
    /// The `sub` claim.
    pub subject: String,
    /// Every claim, for the role rule: the ID token's, with userinfo's
    /// added where the token had none.
    pub claims: Map<String, Value>,
}

/// The parts of a discovery document Hod uses.
#[derive(Debug, Clone, Deserialize)]
struct Discovery {
    issuer: String,
    authorization_endpoint: String,
    token_endpoint: String,
    jwks_uri: String,
    #[serde(default)]
    userinfo_endpoint: Option<String>,
    #[serde(default)]
    token_endpoint_auth_methods_supported: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct TokenResponse {
    id_token: Option<String>,
    access_token: Option<String>,
}

/// One OIDC provider people sign in with.
pub(crate) struct Client {
    config: OidcProvider,
    http: reqwest::Client,
    discovery: Mutex<Option<(Discovery, Instant)>>,
    jwks: Mutex<Option<JwkSet>>,
}

impl Client {
    /// A client for `config`, which finds the provider's endpoints when
    /// first used.
    pub(crate) fn new(config: OidcProvider) -> Client {
        Client {
            config,
            http: hod_tls::http(None)
                .expect("TLS with the system's roots")
                .connect_timeout(Duration::from_secs(10))
                .timeout(Duration::from_secs(30))
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .expect("building the HTTP client"),
            discovery: Mutex::new(None),
            jwks: Mutex::new(None),
        }
    }

    /// The provider's name in `/login/<name>`.
    pub(crate) fn name(&self) -> &str {
        &self.config.name
    }

    /// The issuer, as user identities record it.
    pub(crate) fn issuer(&self) -> &str {
        &self.config.issuer
    }

    async fn discovery(&self) -> Result<Discovery, Error> {
        let mut cached = self.discovery.lock().await;
        if let Some((d, at)) = &*cached
            && at.elapsed() < DISCOVERY_TTL
        {
            return Ok(d.clone());
        }
        let url = format!(
            "{}/.well-known/openid-configuration",
            self.config.issuer.trim_end_matches('/')
        );
        let d: Discovery = self.get_json(&url).await?;
        // OIDC Discovery 4.3: the document must be the issuer's own.
        if d.issuer != self.config.issuer {
            return Err(Error::Provider(format!(
                "{url} names issuer {:?}, not {:?}: set the provider's issuer exactly as \
                 its discovery document gives it",
                d.issuer, self.config.issuer
            )));
        }
        *cached = Some((d.clone(), Instant::now()));
        Ok(d)
    }

    async fn get_json<T: serde::de::DeserializeOwned>(&self, url: &str) -> Result<T, Error> {
        let r = self
            .http
            .get(url)
            .header(reqwest::header::ACCEPT, "application/json")
            .send()
            .await
            .map_err(|e| Error::Provider(format!("GET {url}: {}", hod_api::Chain(&e))))?;
        if !r.status().is_success() {
            return Err(Error::Provider(format!("GET {url}: {}", r.status())));
        }
        r.json()
            .await
            .map_err(|e| Error::Provider(format!("GET {url}: {e}")))
    }

    /// The URL to send the browser to. With `reauth` (step-up), the
    /// provider is asked to sign the user in again (`prompt=login`,
    /// `max_age=0`), and must say when it did (`auth_time`).
    pub(crate) async fn authorize_url(
        &self,
        state: &str,
        pkce_challenge: &str,
        nonce: &str,
        redirect_uri: &str,
        reauth: bool,
    ) -> Result<String, Error> {
        let d = self.discovery().await?;
        let mut url = url::Url::parse(&d.authorization_endpoint).map_err(|e| {
            Error::Provider(format!(
                "authorization_endpoint {:?}: {e}",
                d.authorization_endpoint
            ))
        })?;
        url.query_pairs_mut()
            .append_pair("response_type", "code")
            .append_pair("client_id", &self.config.client_id)
            .append_pair("redirect_uri", redirect_uri)
            .append_pair("scope", &self.config.scopes.join(" "))
            .append_pair("state", state)
            .append_pair("nonce", nonce)
            .append_pair("code_challenge", pkce_challenge)
            .append_pair("code_challenge_method", "S256");
        if reauth {
            url.query_pairs_mut()
                .append_pair("prompt", "login")
                .append_pair("max_age", "0");
        }
        Ok(url.into())
    }

    /// Trades `code` for tokens and checks the ID token.
    pub(crate) async fn finish(
        &self,
        code: &str,
        pkce_verifier: &str,
        nonce: &str,
        redirect_uri: &str,
    ) -> Result<Identity, Error> {
        let d = self.discovery().await?;
        let mut form = vec![
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", redirect_uri),
            ("code_verifier", pkce_verifier),
        ];
        let secret = self.config.client_secret.expose_secret();
        // client_secret_basic is the default (OIDC Discovery 3); a provider
        // that lists only client_secret_post gets the secret in the form.
        let post = d
            .token_endpoint_auth_methods_supported
            .as_ref()
            .is_some_and(|m| {
                !m.iter().any(|m| m == "client_secret_basic")
                    && m.iter().any(|m| m == "client_secret_post")
            });
        let mut req = self
            .http
            .post(&d.token_endpoint)
            .header(reqwest::header::ACCEPT, "application/json");
        if post {
            form.push(("client_id", &self.config.client_id));
            form.push(("client_secret", secret));
        } else {
            // RFC 6749, 2.3.1: both form-encoded before Basic.
            let enc =
                |s: &str| url::form_urlencoded::byte_serialize(s.as_bytes()).collect::<String>();
            req = req.basic_auth(enc(&self.config.client_id), Some(enc(secret)));
        }
        let r = req
            .form(&form)
            .send()
            .await
            .map_err(|e| Error::Provider(format!("token request: {}", hod_api::Chain(&e))))?;
        let status = r.status();
        if !status.is_success() {
            let body = r.text().await.unwrap_or_default();
            let body: String = body.chars().take(300).collect();
            return Err(Error::Provider(format!("token request: {status}: {body}")));
        }
        let tokens: TokenResponse = r
            .json()
            .await
            .map_err(|e| Error::Provider(format!("token response: {e}")))?;
        let id_token = tokens
            .id_token
            .ok_or_else(|| Error::Provider("the token response has no id_token".into()))?;
        let mut claims = self.verify(&d, &id_token, nonce).await?;
        let subject = match claims.get("sub") {
            Some(Value::String(s)) if !s.is_empty() => s.clone(),
            _ => return Err(Error::Token("no sub".into())),
        };
        if let (Some(url), Some(access)) = (&d.userinfo_endpoint, tokens.access_token) {
            self.add_userinfo(url, &access, &subject, &mut claims)
                .await?;
        }
        Ok(Identity { subject, claims })
    }

    /// Adds the userinfo endpoint's claims that the ID token didn't have:
    /// providers such as Keycloak and Dex put groups only there unless set
    /// up otherwise.
    async fn add_userinfo(
        &self,
        url: &str,
        access_token: &str,
        subject: &str,
        claims: &mut Map<String, Value>,
    ) -> Result<(), Error> {
        let r = self
            .http
            .get(url)
            .bearer_auth(access_token)
            .header(reqwest::header::ACCEPT, "application/json")
            .send()
            .await
            .map_err(|e| Error::Provider(format!("userinfo: {}", hod_api::Chain(&e))))?;
        if !r.status().is_success() {
            // The ID token is enough to sign in.
            tracing::warn!(provider = %self.config.name, status = %r.status(), "userinfo failed");
            return Ok(());
        }
        let Ok(Value::Object(info)) = r.json::<Value>().await else {
            // A signed (JWT) userinfo response isn't read.
            return Ok(());
        };
        // OIDC Core 5.3.2: userinfo's sub must be the ID token's.
        if info.get("sub").and_then(Value::as_str) != Some(subject) {
            return Err(Error::Token("userinfo is for another sub".into()));
        }
        for (k, v) in info {
            claims.entry(k).or_insert(v);
        }
        Ok(())
    }

    /// The ID token's claims, if its signature and claims are valid for
    /// this client and `nonce`.
    async fn verify(
        &self,
        d: &Discovery,
        token: &str,
        nonce: &str,
    ) -> Result<Map<String, Value>, Error> {
        let header = jsonwebtoken::decode_header(token).map_err(|e| Error::Token(e.to_string()))?;
        if !ALGORITHMS.contains(&header.alg) {
            return Err(Error::Token(format!(
                "algorithm {:?} isn't allowed",
                header.alg
            )));
        }
        let key = self.key(d, header.kid.as_deref()).await?;
        let mut v = Validation::new(header.alg);
        v.set_issuer(&[&self.config.issuer]);
        v.set_audience(&[&self.config.client_id]);
        v.set_required_spec_claims(&["exp", "iat", "iss", "aud", "sub"]);
        v.leeway = 60;
        let data = jsonwebtoken::decode::<Map<String, Value>>(token, &key, &v)
            .map_err(|e| Error::Token(e.to_string()))?;
        let claims = data.claims;
        // OIDC Core 3.1.3.7, 4 and 5: with several audiences, azp must be
        // Hod; when present, it must be Hod anyway.
        let several = matches!(claims.get("aud"), Some(Value::Array(a)) if a.len() > 1);
        match claims.get("azp") {
            Some(Value::String(azp)) if *azp == self.config.client_id => {}
            None if !several => {}
            _ => return Err(Error::Token("azp isn't Hod's client ID".into())),
        }
        if claims.get("nonce").and_then(Value::as_str) != Some(nonce) {
            return Err(Error::Token("nonce doesn't match this sign-in".into()));
        }
        Ok(claims)
    }

    /// The key `kid` names in the provider's JWKS (or its only key, if the
    /// token names none), fetching the JWKS again once if it isn't there:
    /// the provider may have rotated its keys.
    async fn key(&self, d: &Discovery, kid: Option<&str>) -> Result<DecodingKey, Error> {
        fn decode(jwk: &jsonwebtoken::jwk::Jwk) -> Result<DecodingKey, Error> {
            DecodingKey::from_jwk(jwk).map_err(|e| Error::Token(format!("key: {e}")))
        }
        let mut jwks = self.jwks.lock().await;
        if let Some(jwk) = jwks.as_ref().and_then(|set| pick(set, kid)) {
            return decode(jwk);
        }
        let set = jwks.insert(self.get_json(&d.jwks_uri).await?);
        let jwk = pick(set, kid).ok_or_else(|| {
            Error::Token(format!(
                "no key {} in the provider's JWKS",
                kid.unwrap_or("(none named)")
            ))
        })?;
        decode(jwk)
    }
}

/// The key `kid` names in `set`, or its only key if the token names none.
fn pick<'a>(set: &'a JwkSet, kid: Option<&str>) -> Option<&'a jsonwebtoken::jwk::Jwk> {
    match kid {
        Some(kid) => set.find(kid),
        None if set.keys.len() == 1 => set.keys.first(),
        None => None,
    }
}
