//! Signing people in through Kiln's GitHub App (design/auth.md,
//! section 5). GitHub isn't an OIDC provider for people: this is the App's
//! user authorization (the OAuth web flow, with PKCE), then `GET /user` for
//! the numeric ID that identifies them, and the org memberships and teams a role rule
//! may read. The user's token is dropped when that's done.

use std::collections::BTreeMap;
use std::time::Duration;

use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;

use crate::github::GitHubApp;

const API_VERSION: &str = "2022-11-28";

/// The most pages of orgs or teams read (100 a page).
const MAX_PAGES: usize = 10;

/// Why a GitHub sign-in failed: for the server's log.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct SignInError(String);

/// Who signed in through GitHub.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitHubUser {
    /// The numeric user ID: the identity's subject. Logins can change
    /// hands; the ID never does.
    pub id: u64,
    /// Their login.
    pub login: String,
    /// Their display name, if they set one.
    pub name: Option<String>,
    /// Their public email, if they set one.
    pub email: Option<String>,
    /// The orgs they are an active member of (not an outside
    /// collaborator), among those where the App is installed with the
    /// `members: read` permission.
    pub orgs: Vec<String>,
    /// Their role in each of `orgs`: `admin` or `member`.
    pub org_roles: BTreeMap<String, String>,
    /// Their teams as `org/slug`, if asked for: only in orgs where the App
    /// is installed with the `members: read` permission.
    pub teams: Option<Vec<String>>,
}

/// GitHub sign-in through the App.
pub struct GitHubSignIn {
    url: String,
    api: String,
    client_id: String,
    client_secret: SecretString,
    http: reqwest::Client,
}

impl GitHubSignIn {
    /// Sign-in through `app`, if it has a client ID and secret.
    pub fn new(app: &GitHubApp) -> Option<GitHubSignIn> {
        let secret = app.client_secret.clone()?;
        if app.client_id.is_empty() {
            return None;
        }
        let url = app.url.trim_end_matches('/').to_string();
        Some(GitHubSignIn {
            api: crate::github::api_url(&url),
            url,
            client_id: app.client_id.clone(),
            client_secret: secret,
            http: kiln_tls::http(None)
                .expect("TLS with the system's roots")
                .connect_timeout(Duration::from_secs(10))
                .timeout(Duration::from_secs(30))
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .expect("building the HTTP client"),
        })
    }

    /// Talks to `web` and `api` instead of GitHub (for tests). The issuer
    /// identities record stays the App's URL.
    pub fn with_urls(mut self, web: &str, api: &str) -> GitHubSignIn {
        self.url = web.trim_end_matches('/').to_string();
        self.api = api.trim_end_matches('/').to_string();
        self
    }

    /// The URL to send the browser to. With `reauth` (step-up), GitHub
    /// shows its account picker, so a person has to click even when the
    /// browser is signed in there: GitHub has no `max_age` or
    /// `prompt=login` (design/auth.md, section 6).
    pub fn authorize_url(
        &self,
        state: &str,
        pkce_challenge: &str,
        redirect_uri: &str,
        reauth: bool,
    ) -> String {
        let mut url = url::Url::parse(&format!("{}/login/oauth/authorize", self.url))
            .expect("GitHub's URL was checked in config");
        url.query_pairs_mut()
            .append_pair("client_id", &self.client_id)
            .append_pair("redirect_uri", redirect_uri)
            .append_pair("state", state)
            .append_pair("code_challenge", pkce_challenge)
            .append_pair("code_challenge_method", "S256")
            // Never sign up for GitHub in the middle of signing in to Kiln.
            .append_pair("allow_signup", "false");
        if reauth {
            url.query_pairs_mut()
                .append_pair("prompt", "select_account");
        }
        url.into()
    }

    /// Trades `code` for a user token, reads who they are (and their teams
    /// with `teams`), and drops the token.
    pub async fn finish(
        &self,
        code: &str,
        pkce_verifier: &str,
        redirect_uri: &str,
        teams: bool,
    ) -> Result<GitHubUser, SignInError> {
        #[derive(Deserialize)]
        struct Token {
            access_token: Option<String>,
            error: Option<String>,
            error_description: Option<String>,
        }
        let url = format!("{}/login/oauth/access_token", self.url);
        let r = self
            .http
            .post(&url)
            .header("accept", "application/json")
            .form(&[
                ("client_id", self.client_id.as_str()),
                ("client_secret", self.client_secret.expose_secret()),
                ("code", code),
                ("redirect_uri", redirect_uri),
                ("code_verifier", pkce_verifier),
            ])
            .send()
            .await
            .map_err(|e| SignInError(format!("POST {url}: {}", kiln_api::Chain(&e))))?;
        if !r.status().is_success() {
            return Err(SignInError(format!("POST {url}: {}", r.status())));
        }
        // GitHub answers a bad code with 200 and an `error`.
        let t: Token = r
            .json()
            .await
            .map_err(|e| SignInError(format!("POST {url}: {e}")))?;
        let token = match (t.access_token, t.error) {
            (Some(t), None) => SecretString::from(t),
            (_, e) => {
                return Err(SignInError(format!(
                    "GitHub refused the code: {} {}",
                    e.unwrap_or_default(),
                    t.error_description.unwrap_or_default()
                )));
            }
        };
        #[derive(Deserialize)]
        struct User {
            id: u64,
            login: String,
            name: Option<String>,
            email: Option<String>,
        }
        let user: User = self.get(&token, "/user").await?;
        // Org memberships, not installations: an outside collaborator on one
        // repository can see the org's installation, but isn't a member.
        #[derive(Deserialize)]
        struct OrgRef {
            login: String,
        }
        #[derive(Deserialize)]
        struct Membership {
            organization: OrgRef,
            role: String,
            #[serde(default)]
            state: String,
        }
        let mut orgs = Vec::new();
        let mut org_roles = BTreeMap::new();
        for page in 1..=MAX_PAGES {
            let m: Vec<Membership> = self
                .get(
                    &token,
                    &format!("/user/memberships/orgs?state=active&per_page=100&page={page}"),
                )
                .await?;
            let n = m.len();
            for m in m
                .into_iter()
                .filter(|m| m.state.is_empty() || m.state == "active")
            {
                org_roles.insert(m.organization.login.clone(), m.role);
                orgs.push(m.organization.login);
            }
            if n < 100 {
                break;
            }
        }
        let teams = if teams {
            #[derive(Deserialize)]
            struct Org {
                login: String,
            }
            #[derive(Deserialize)]
            struct Team {
                slug: String,
                organization: Org,
            }
            let mut all = Vec::new();
            for page in 1..=MAX_PAGES {
                let t: Vec<Team> = self
                    .get(&token, &format!("/user/teams?per_page=100&page={page}"))
                    .await?;
                let n = t.len();
                all.extend(
                    t.into_iter()
                        .map(|t| format!("{}/{}", t.organization.login, t.slug)),
                );
                if n < 100 {
                    break;
                }
            }
            Some(all)
        } else {
            None
        };
        Ok(GitHubUser {
            id: user.id,
            login: user.login,
            name: user.name.filter(|n| !n.is_empty()),
            email: user.email.filter(|e| !e.is_empty()),
            orgs,
            org_roles,
            teams,
        })
    }

    async fn get<T: serde::de::DeserializeOwned>(
        &self,
        token: &SecretString,
        path: &str,
    ) -> Result<T, SignInError> {
        let url = format!("{}{path}", self.api);
        let r = self
            .http
            .get(&url)
            .header("accept", "application/vnd.github+json")
            .header("x-github-api-version", API_VERSION)
            .bearer_auth(token.expose_secret())
            .send()
            .await
            .map_err(|e| SignInError(format!("GET {url}: {}", kiln_api::Chain(&e))))?;
        if !r.status().is_success() {
            return Err(SignInError(format!("GET {url}: {}", r.status())));
        }
        r.json()
            .await
            .map_err(|e| SignInError(format!("GET {url}: {e}")))
    }
}

#[cfg(test)]
mod tests {
    use wiremock::matchers::{body_string_contains, header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;

    fn app(secret: Option<&str>) -> GitHubApp {
        GitHubApp {
            app_id: "1".into(),
            client_id: "Iv1.kiln".into(),
            client_secret: secret.map(Into::into),
            private_key: "unused".into(),
            webhook_secret: "unused".into(),
            url: "https://github.com".into(),
        }
    }

    #[test]
    fn needs_the_client_secret_and_builds_the_authorize_url() {
        assert!(GitHubSignIn::new(&app(None)).is_none());
        let s = GitHubSignIn::new(&app(Some("s"))).unwrap();
        let u = s.authorize_url("st", "ch", "https://ci.test/login/github/callback", false);
        assert_eq!(
            u,
            "https://github.com/login/oauth/authorize?client_id=Iv1.kiln\
             &redirect_uri=https%3A%2F%2Fci.test%2Flogin%2Fgithub%2Fcallback&state=st\
             &code_challenge=ch&code_challenge_method=S256&allow_signup=false"
        );
        let again = s.authorize_url("st", "ch", "https://ci.test/login/github/callback", true);
        assert_eq!(again, format!("{u}&prompt=select_account"));
    }

    #[tokio::test]
    async fn reads_the_user_their_orgs_and_teams() {
        let gh = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/login/oauth/access_token"))
            .and(body_string_contains("code=good"))
            .and(body_string_contains("code_verifier=ver"))
            .and(body_string_contains("client_secret=s3"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({"access_token": "ghu_x", "token_type": "bearer"}),
            ))
            .mount(&gh)
            .await;
        Mock::given(method("POST"))
            .and(path("/login/oauth/access_token"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"error": "bad_verification_code"})),
            )
            .mount(&gh)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v3/user"))
            .and(header("authorization", "Bearer ghu_x"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({"id": 42, "login": "octo", "name": "", "email": "o@x.test"}),
            ))
            .mount(&gh)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v3/user/memberships/orgs"))
            .and(query_param("state", "active"))
            .and(query_param("page", "1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                {"organization": {"login": "acme"}, "role": "admin", "state": "active"},
                {"organization": {"login": "pending"}, "role": "member", "state": "pending"}
            ])))
            .mount(&gh)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v3/user/teams"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                {"slug": "sre", "organization": {"login": "acme"}}
            ])))
            .mount(&gh)
            .await;
        let s = GitHubSignIn::new(&app(Some("s3")))
            .unwrap()
            .with_urls(&gh.uri(), &format!("{}/api/v3", gh.uri()));
        let u = s
            .finish("good", "ver", "https://ci.test/cb", true)
            .await
            .unwrap();
        assert_eq!(
            u,
            GitHubUser {
                id: 42,
                login: "octo".into(),
                name: None,
                email: Some("o@x.test".into()),
                orgs: vec!["acme".into()],
                org_roles: [("acme".to_string(), "admin".to_string())].into(),
                teams: Some(vec!["acme/sre".into()]),
            }
        );
        let u = s
            .finish("good", "ver", "https://ci.test/cb", false)
            .await
            .unwrap();
        assert_eq!(u.teams, None);
        let e = s
            .finish("bad", "ver", "https://ci.test/cb", false)
            .await
            .unwrap_err();
        assert!(e.to_string().contains("bad_verification_code"), "{e}");
    }
}
