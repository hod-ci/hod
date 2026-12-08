//! GitHub, as a GitHub App ([ADR-0015](../../../design/adr/0015-github-app.md),
//! design/forges.md section 8): webhooks signed with
//! `X-Hub-Signature-256`, installation tokens minted from a JWT signed with
//! the App's key, and check runs.

use hod_api::Chain;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use aws_lc_rs::signature::RsaKeyPair;
use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use buffa::MessageField;
use hmac::Mac as _;
use hod_proto::hod::v1 as ir;
use rustls_pki_types::PrivateKeyDer;
use rustls_pki_types::pem::PemObject;
use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use crate::{
    AppRepo, AppRepos, BoxFuture, CommitStatus, DiffBase, FailedInstallation, Forge, ForgeInfo,
    ForgeRepo, ForgeSetup, GitAuth, HeaderMap, Hook, HookRun, RepoId, RepoRef, Repositories,
    RepositoriesAction, Rerun, RerunTarget, Selection, StatusError, StatusState, WebhookError,
    checked_delivery_id, header, hmac_sha256, is_zero_sha, retryable, truncate,
};

/// The REST API version Hod is written against.
pub(crate) const API_VERSION: &str = "2022-11-28";
/// How long a repository's installation ID is remembered.
const INSTALLATION_TTL: Duration = Duration::from_secs(3600);
/// How long a repository looked up stays known. Lookups without the App
/// installed are unauthenticated, and GitHub allows 60 of those an hour.
const REPO_TTL: Duration = Duration::from_secs(600);
/// How long the list of repositories the App can see is kept
/// ([`Forge::app_repositories`]).
const LISTED_TTL: Duration = Duration::from_secs(60);
/// The most pages of 100 read from one list: 10,000 installations, or
/// repositories of one installation.
const MAX_PAGES: u32 = 100;
/// A token this close to expiring is replaced.
const TOKEN_MARGIN: time::Duration = time::Duration::minutes(5);
/// GitHub's limit on a check run's summary, in characters.
const MAX_SUMMARY: usize = 65_535;

/// A GitHub App's credentials, as `hod github setup` writes them.
#[derive(Debug, Clone)]
pub struct GitHubApp {
    /// The App's ID.
    pub app_id: String,
    /// The App's client ID: the JWT's issuer, as GitHub recommends. The App
    /// ID is used when it is empty.
    pub client_id: String,
    /// The App's client secret, for signing people in through the App
    /// (design/auth.md, section 5). Sign-in is off without it.
    pub client_secret: Option<SecretString>,
    /// The App's private key, PEM (PKCS#1 as GitHub gives it, or PKCS#8).
    pub private_key: SecretString,
    /// The webhook secret.
    pub webhook_secret: SecretString,
    /// GitHub's web URL: `https://github.com`, or a GitHub Enterprise
    /// Server's.
    pub url: String,
}

/// Who owns a GitHub App, from `GET /app`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppOwner {
    /// The App's slug.
    pub slug: String,
    /// The owner's login.
    pub login: String,
    /// The owner's numeric ID.
    pub id: u64,
    /// Whether the owner is an org; else a user.
    pub organization: bool,
}

/// The App as `GET /app` describes it.
#[derive(Deserialize)]
struct AppInfo {
    slug: String,
    owner: Option<AppInfoOwner>,
}

/// The App's owner, as `GET /app` describes it.
#[derive(Deserialize)]
struct AppInfoOwner {
    #[serde(default)]
    login: String,
    #[serde(default)]
    id: u64,
    #[serde(default, rename = "type")]
    kind: String,
}

/// An installation token and when it expires.
#[derive(Clone)]
struct Token {
    token: SecretString,
    expires_at: OffsetDateTime,
}

/// GitHub, talked to as a GitHub App.
pub struct GitHub {
    url: String,
    api: String,
    issuer: String,
    key: RsaKeyPair,
    secret: SecretString,
    http: reqwest::Client,
    /// Repository → installation, and when that was looked up.
    installations: Mutex<HashMap<RepoRef, (u64, Instant)>>,
    /// Installation → its current token.
    tokens: Mutex<HashMap<u64, Token>>,
    /// Repositories looked up ([`Forge::repository`]), by ID or lowercased
    /// name, and when.
    repos: Mutex<HashMap<String, (ForgeRepo, Instant)>>,
    /// The App's slug, once `GET /app` has said it (the probe at startup).
    slug: std::sync::OnceLock<String>,
    /// The repositories the App can see, and when they were listed.
    listed: tokio::sync::Mutex<Option<(AppRepos, Instant)>>,
    /// Bumped by [`Forge::forget`], under the `installations` lock: an
    /// answer asked for before then isn't remembered, since GitHub may have
    /// given it before the App lost the repository.
    forgotten: AtomicU64,
}

/// The API URL for a GitHub web URL.
pub(crate) fn api_url(url: &str) -> String {
    if url == "https://github.com" {
        "https://api.github.com".into()
    } else {
        format!("{url}/api/v3")
    }
}

impl GitHub {
    /// GitHub for an App. Fails if the private key can't be read.
    pub fn new(app: &GitHubApp) -> Result<GitHub, String> {
        let key = match PrivateKeyDer::from_pem_slice(app.private_key.expose_secret().as_bytes()) {
            Ok(PrivateKeyDer::Pkcs1(k)) => RsaKeyPair::from_der(k.secret_pkcs1_der()),
            Ok(PrivateKeyDer::Pkcs8(k)) => RsaKeyPair::from_pkcs8(k.secret_pkcs8_der()),
            Ok(_) => return Err("the GitHub App's private key isn't an RSA key".into()),
            Err(e) => return Err(format!("reading the GitHub App's private key: {e}")),
        }
        .map_err(|e| format!("the GitHub App's private key: {e}"))?;
        let url = app.url.trim_end_matches('/').to_string();
        let issuer = if app.client_id.is_empty() {
            app.app_id.clone()
        } else {
            app.client_id.clone()
        };
        if issuer.is_empty() {
            return Err("the GitHub App needs its client ID or App ID".into());
        }
        Ok(GitHub {
            api: api_url(&url),
            url,
            issuer,
            key,
            secret: app.webhook_secret.clone(),
            http: crate::http_client(),
            installations: Mutex::new(HashMap::new()),
            tokens: Mutex::new(HashMap::new()),
            repos: Mutex::new(HashMap::new()),
            slug: std::sync::OnceLock::new(),
            listed: tokio::sync::Mutex::new(None),
            forgotten: AtomicU64::new(0),
        })
    }

    /// Talks to the API at `api` instead of GitHub's (for tests).
    pub fn with_api_url(mut self, api: &str) -> GitHub {
        self.api = api.trim_end_matches('/').to_string();
        self
    }

    /// GitHub's web URL, without a trailing slash.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// A JWT that authenticates as the App: RS256, issued a minute ago (for
    /// clock drift), valid for nine minutes (GitHub allows ten).
    pub fn jwt(&self) -> String {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"RS256","typ":"JWT"}"#);
        let claims = serde_json::json!({
            "iat": now.saturating_sub(60),
            "exp": now + 540,
            "iss": self.issuer,
        });
        let claims = URL_SAFE_NO_PAD.encode(claims.to_string());
        let input = format!("{header}.{claims}");
        let mut sig = vec![0; self.key.public_modulus_len()];
        self.key
            .sign(
                &aws_lc_rs::signature::RSA_PKCS1_SHA256,
                &aws_lc_rs::rand::SystemRandom::new(),
                input.as_bytes(),
                &mut sig,
            )
            .expect("signing with an RSA key");
        format!("{input}.{}", URL_SAFE_NO_PAD.encode(sig))
    }

    /// The App (`GET /app`), with the App's JWT.
    async fn app(&self) -> Result<AppInfo, StatusError> {
        let r = self
            .request(reqwest::Method::GET, "/app", &self.jwt())
            .send()
            .await
            .map_err(|e| network(&self.api, e))?;
        let app: AppInfo = ok(r, "checking the GitHub App (are its ID and key right?)")
            .await?
            .json()
            .await
            .map_err(|e| bad_answer("an App", e))?;
        let _ = self.slug.set(app.slug.clone());
        Ok(app)
    }

    /// The App's slug: from the probe at startup, or `GET /app`.
    async fn slug(&self) -> Result<String, StatusError> {
        Ok(match self.slug.get() {
            Some(s) => s.clone(),
            None => self.app().await?.slug,
        })
    }

    /// The page that installs the App, or adds repositories to an
    /// installation: `{github}/apps/{slug}/installations/new`. For an App
    /// already installed on the account, GitHub goes straight to that
    /// installation's settings.
    pub async fn install_page(&self) -> Result<String, StatusError> {
        let slug = self.slug().await?;
        Ok(self.install_page_of(&slug))
    }

    fn install_page_of(&self, slug: &str) -> String {
        format!("{}/apps/{slug}/installations/new", self.url)
    }

    /// The repositories of every installation of the App: `GET
    /// /app/installations` with the App's JWT, then `GET
    /// /installation/repositories` with each installation's token, 100 a
    /// page. Suspended installations, whose tokens GitHub refuses, and
    /// installations gone since they were listed are left out. An
    /// installation that fails is named in [`AppRepos::failed`], and the
    /// others are listed; an error only when none could be. Each
    /// repository's installation is remembered, as [`GitHub::token`] would
    /// look it up.
    async fn list_repositories(&self) -> Result<AppRepos, StatusError> {
        #[derive(Deserialize)]
        struct Installation {
            id: u64,
            #[serde(default)]
            account: Option<Account>,
            #[serde(default)]
            suspended_at: Option<String>,
        }
        #[derive(Deserialize)]
        struct Account {
            #[serde(default)]
            login: String,
        }
        let mut installations = Vec::new();
        for page in 1..=MAX_PAGES {
            let r = self
                .request(
                    reqwest::Method::GET,
                    &format!("/app/installations?per_page=100&page={page}"),
                    &self.jwt(),
                )
                .send()
                .await
                .map_err(|e| network(&self.api, e))?;
            let got: Vec<Installation> = ok(r, "listing the GitHub App's installations")
                .await?
                .json()
                .await
                .map_err(|e| bad_answer("a list of installations", e))?;
            let last = got.len() < 100;
            installations.extend(got);
            if last {
                break;
            }
        }
        let mut out = AppRepos::default();
        let mut first_error = None;
        let mut listed_any = false;
        for i in installations.iter().filter(|i| i.suspended_at.is_none()) {
            match self.installation_repositories(i.id).await {
                Ok(Some(repos)) => {
                    listed_any = true;
                    out.repos.extend(repos);
                }
                Ok(None) => listed_any = true,
                Err(e) => {
                    let account = i
                        .account
                        .as_ref()
                        .map(|a| a.login.clone())
                        .filter(|l| !l.is_empty())
                        .unwrap_or_else(|| format!("installation {}", i.id));
                    out.failed.push(FailedInstallation {
                        account,
                        reason: e.message.clone(),
                    });
                    first_error.get_or_insert(e);
                }
            }
        }
        if !listed_any && let Some(e) = first_error {
            return Err(e);
        }
        out.repos.sort_by(|a, b| {
            a.full_name
                .to_ascii_lowercase()
                .cmp(&b.full_name.to_ascii_lowercase())
        });
        out.repos.dedup_by_key(|r| r.id);
        Ok(out)
    }

    /// The repositories of installation `id`, 100 a page, each remembered
    /// as the installation's. `None` if the installation is gone.
    async fn installation_repositories(
        &self,
        id: u64,
    ) -> Result<Option<Vec<AppRepo>>, StatusError> {
        #[derive(Deserialize)]
        struct Page {
            #[serde(default)]
            total_count: Option<usize>,
            repositories: Vec<Listed>,
        }
        #[derive(Deserialize)]
        struct Listed {
            id: i64,
            full_name: String,
            clone_url: String,
            #[serde(default)]
            private: bool,
            #[serde(default)]
            archived: bool,
        }
        let asked = self.forgotten.load(Ordering::SeqCst);
        let Some(token) = self.mint(id).await? else {
            return Ok(None);
        };
        let mut repos = Vec::new();
        let mut seen = 0;
        for page in 1..=MAX_PAGES {
            let r = self
                .request(
                    reqwest::Method::GET,
                    &format!("/installation/repositories?per_page=100&page={page}"),
                    &token,
                )
                .send()
                .await
                .map_err(|e| network(&self.api, e))?;
            let got: Page = ok(r, &format!("listing the repositories of installation {id}"))
                .await?
                .json()
                .await
                .map_err(|e| bad_answer("a list of repositories", e))?;
            seen += got.repositories.len();
            let last =
                got.repositories.len() < 100 || got.total_count.is_some_and(|total| seen >= total);
            for l in got.repositories {
                repos.push(AppRepo {
                    id: l.id,
                    full_name: l.full_name,
                    clone_url: l.clone_url,
                    private: l.private,
                    archived: l.archived,
                });
            }
            if last {
                break;
            }
        }
        // Remembered only once the whole installation is listed, and only
        // if nothing was forgotten meanwhile.
        let now = Instant::now();
        let mut known = lock(&self.installations);
        if self.forgotten.load(Ordering::SeqCst) == asked {
            for r in &repos {
                if let Some(name) = RepoRef::parse(&r.full_name) {
                    known.insert(name, (id, now));
                }
            }
        }
        Ok(Some(repos))
    }

    /// Who owns the App (`GET /app`): the GitHub org or user it was
    /// created under.
    pub async fn app_owner(&self) -> Result<AppOwner, StatusError> {
        let app = self.app().await?;
        let owner = app.owner.ok_or_else(|| StatusError {
            retryable: false,
            message: format!("GitHub didn't say who owns the App {}", app.slug),
        })?;
        Ok(AppOwner {
            slug: app.slug,
            login: owner.login,
            id: owner.id,
            organization: owner.kind == "Organization",
        })
    }

    /// Whether the App is installed on the GitHub org `org`.
    pub async fn installed_on_org(&self, org: &str) -> Result<bool, StatusError> {
        let r = self
            .request(
                reqwest::Method::GET,
                &format!("/orgs/{org}/installation"),
                &self.jwt(),
            )
            .send()
            .await
            .map_err(|e| network(&self.api, e))?;
        if r.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(false);
        }
        ok(r, &format!("finding the App's installation on {org}")).await?;
        Ok(true)
    }

    fn request(&self, method: reqwest::Method, path: &str, auth: &str) -> reqwest::RequestBuilder {
        self.http
            .request(method, format!("{}{path}", self.api))
            .header("accept", "application/vnd.github+json")
            .header("x-github-api-version", API_VERSION)
            .header("authorization", format!("Bearer {auth}"))
    }

    /// The installation of the App on `repo`.
    async fn installation(&self, repo: &RepoRef) -> Result<u64, StatusError> {
        self.find_installation(repo)
            .await?
            .ok_or_else(|| StatusError {
                retryable: false,
                message: format!("the GitHub App isn't installed on {repo}"),
            })
    }

    /// The installation of the App on `repo`, or `None` if it isn't
    /// installed there.
    async fn find_installation(&self, repo: &RepoRef) -> Result<Option<u64>, StatusError> {
        if let Some((id, at)) = lock(&self.installations).get(repo)
            && at.elapsed() < INSTALLATION_TTL
        {
            return Ok(Some(*id));
        }
        #[derive(Deserialize)]
        struct Installation {
            id: u64,
        }
        let asked = self.forgotten.load(Ordering::SeqCst);
        let r = self
            .request(
                reqwest::Method::GET,
                &format!("/repos/{}/{}/installation", repo.owner, repo.name),
                &self.jwt(),
            )
            .send()
            .await
            .map_err(|e| network(&self.api, e))?;
        if r.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let i: Installation = ok(r, &format!("finding the App's installation on {repo}"))
            .await?
            .json()
            .await
            .map_err(|e| bad_answer("an installation", e))?;
        let mut known = lock(&self.installations);
        if self.forgotten.load(Ordering::SeqCst) == asked {
            known.insert(repo.clone(), (i.id, Instant::now()));
        }
        Ok(Some(i.id))
    }

    /// An installation token for `repo`: a cached one, or a new one.
    pub async fn token(&self, repo: &RepoRef) -> Result<String, StatusError> {
        let installation = self.installation(repo).await?;
        match self.mint(installation).await? {
            Some(token) => Ok(token),
            // Uninstalled (and maybe installed again, with a new ID) since it
            // was looked up: look it up again, once.
            None => {
                let installation = self.installation(repo).await?;
                self.mint(installation).await?.ok_or_else(|| StatusError {
                    retryable: true,
                    message: format!("the GitHub App's installation on {repo} is gone"),
                })
            }
        }
    }

    /// A token for `installation`: a cached one, or a new one. `None` if
    /// the installation is gone; the repositories remembered as its are
    /// forgotten.
    async fn mint(&self, installation: u64) -> Result<Option<String>, StatusError> {
        if let Some(t) = lock(&self.tokens).get(&installation)
            && t.expires_at - TOKEN_MARGIN > OffsetDateTime::now_utc()
        {
            return Ok(Some(t.token.expose_secret().to_owned()));
        }
        #[derive(Deserialize)]
        struct NewToken {
            token: String,
            expires_at: String,
        }
        let r = self
            .request(
                reqwest::Method::POST,
                &format!("/app/installations/{installation}/access_tokens"),
                &self.jwt(),
            )
            .send()
            .await
            .map_err(|e| network(&self.api, e))?;
        if r.status() == reqwest::StatusCode::NOT_FOUND {
            lock(&self.installations).retain(|_, (id, _)| *id != installation);
            lock(&self.tokens).remove(&installation);
            return Ok(None);
        }
        let t: NewToken = ok(r, "minting an installation token")
            .await?
            .json()
            .await
            .map_err(|e| bad_answer("a token", e))?;
        let expires_at = OffsetDateTime::parse(&t.expires_at, &Rfc3339)
            .map_err(|e| bad_answer("a token's expiry", e))?;
        lock(&self.tokens).insert(
            installation,
            Token {
                token: t.token.as_str().into(),
                expires_at,
            },
        );
        Ok(Some(t.token))
    }

    /// Forgets `repo`'s token, after GitHub refused it.
    fn forget_token(&self, repo: &RepoRef) {
        let id = lock(&self.installations).remove(repo);
        if let Some((id, _)) = id {
            lock(&self.tokens).remove(&id);
        }
    }

    /// Creates a check run, or updates `prev`. Returns its ID.
    async fn post_check_run(
        &self,
        repo: &RepoRef,
        body: &serde_json::Value,
        prev: Option<&str>,
    ) -> Result<String, StatusError> {
        let token = self.token(repo).await?;
        let base = format!("/repos/{}/{}/check-runs", repo.owner, repo.name);
        if let Some(id) = prev.filter(|id| id.bytes().all(|b| b.is_ascii_digit())) {
            let r = self
                .request(reqwest::Method::PATCH, &format!("{base}/{id}"), &token)
                .json(body)
                .send()
                .await
                .map_err(|e| network(&self.api, e))?;
            // Gone (deleted, or more than 1000 of that name): make another.
            if r.status() != reqwest::StatusCode::NOT_FOUND {
                if r.status() == reqwest::StatusCode::UNAUTHORIZED {
                    self.forget_token(repo);
                }
                ok(r, &format!("updating check run {id} on {repo}")).await?;
                return Ok(id.to_string());
            }
        }
        #[derive(Deserialize)]
        struct Created {
            id: u64,
        }
        let r = self
            .request(reqwest::Method::POST, &base, &token)
            .json(body)
            .send()
            .await
            .map_err(|e| network(&self.api, e))?;
        if r.status() == reqwest::StatusCode::UNAUTHORIZED {
            self.forget_token(repo);
        }
        let c: Created = ok(r, &format!("creating a check run on {repo}"))
            .await?
            .json()
            .await
            .map_err(|e| bad_answer("a check run", e))?;
        Ok(c.id.to_string())
    }
}

/// A request that didn't reach GitHub: worth retrying.
fn network(api: &str, e: reqwest::Error) -> StatusError {
    StatusError {
        retryable: true,
        message: format!("{api}: {}", Chain(&e)),
    }
}

fn bad_answer(what: &str, e: impl std::fmt::Display) -> StatusError {
    StatusError {
        retryable: false,
        message: format!("GitHub's answer isn't {what}: {e}"),
    }
}

/// `r` if it succeeded, otherwise why not, and whether trying again may
/// help: on network errors, 5xx, 429 and 401/403 (an admin can fix the App,
/// and GitHub answers 403 when rate limited), but not 404 or 422.
async fn ok(r: reqwest::Response, doing: &str) -> Result<reqwest::Response, StatusError> {
    let code = r.status();
    if code.is_success() {
        return Ok(r);
    }
    let text = r.text().await.unwrap_or_default();
    Err(StatusError {
        retryable: retryable(code),
        message: format!(
            "{doing}: {} {}: {}",
            code.as_u16(),
            code.canonical_reason().unwrap_or(""),
            truncate(text.trim(), 200)
        ),
    })
}

/// The signature of `body`, as GitHub sends it in `X-Hub-Signature-256`:
/// `sha256=` and the lowercase hex HMAC-SHA256 of the raw body, keyed by the
/// secret.
pub fn signature(secret: &str, body: &[u8]) -> String {
    let mac = hmac_sha256(secret.as_bytes(), &[body]);
    format!("sha256={}", hex::encode(mac.finalize().into_bytes()))
}

/// A check run's name: the status context without `hod/`, since GitHub
/// shows the App's name next to it; `pipeline (<trigger>)` for a run's own,
/// `hod (<trigger>)`.
pub fn check_run_name(context: &str) -> String {
    if let Some(rest) = context.strip_prefix("hod/") {
        return rest.to_string();
    }
    if let Some(trigger) = context.strip_prefix("hod (") {
        return format!("pipeline ({trigger}");
    }
    match context {
        "hod" => "pipeline".into(),
        _ => context.to_string(),
    }
}

/// The JSON body that creates or updates a check run for `status`.
pub fn check_run_body(sha: &str, status: &CommitStatus) -> serde_json::Value {
    let name = check_run_name(&status.context);
    let time = |t: OffsetDateTime| {
        // GitHub wants `YYYY-MM-DDTHH:MM:SSZ`.
        t.replace_nanosecond(0)
            .unwrap_or(t)
            .to_offset(time::UtcOffset::UTC)
            .format(&Rfc3339)
            .unwrap_or_default()
    };
    let conclusion = match status.state {
        StatusState::Pending => None,
        StatusState::Success => Some("success"),
        StatusState::Failure | StatusState::Error => Some("failure"),
        StatusState::Skipped => Some("skipped"),
        StatusState::Cancelled => Some("cancelled"),
        StatusState::TimedOut => Some("timed_out"),
    };
    let title = if status.description.is_empty() {
        name.clone()
    } else {
        truncate(&status.description, 255)
    };
    let mut summary = status.description.clone();
    if !status.target_url.is_empty() {
        if !summary.is_empty() {
            summary.push_str("\n\n");
        }
        summary.push_str(&status.target_url);
    }
    let mut body = serde_json::json!({
        "name": name,
        "head_sha": sha,
        "output": {
            "title": title,
            "summary": truncate(&summary, MAX_SUMMARY),
        },
    });
    match conclusion {
        Some(c) => {
            body["status"] = "completed".into();
            body["conclusion"] = c.into();
            body["completed_at"] =
                time(status.completed_at.unwrap_or_else(OffsetDateTime::now_utc)).into();
        }
        None if status.started_at.is_some() => body["status"] = "in_progress".into(),
        None => body["status"] = "queued".into(),
    }
    if let Some(t) = status.started_at {
        body["started_at"] = time(t).into();
    }
    if !status.external_id.is_empty() {
        body["external_id"] = status.external_id.clone().into();
    }
    // GitHub may refuse links that aren't https.
    if status.target_url.starts_with("https://") {
        body["details_url"] = status.target_url.clone().into();
    }
    body
}

impl Forge for GitHub {
    fn kind(&self) -> &'static str {
        "github"
    }

    fn verify(&self, headers: &HeaderMap, body: &[u8]) -> Result<(), WebhookError> {
        let Some(got) = header(headers, "x-hub-signature-256") else {
            return Err(WebhookError::Signature(
                "no X-Hub-Signature-256: set the App's webhook secret".into(),
            ));
        };
        let Some(Ok(got)) = got.strip_prefix("sha256=").map(hex::decode) else {
            return Err(WebhookError::Signature("malformed signature".into()));
        };
        let mac = hmac_sha256(self.secret.expose_secret().as_bytes(), &[body]);
        if mac.verify_slice(&got).is_ok() {
            Ok(())
        } else {
            Err(WebhookError::Signature(
                "the signature doesn't match: is the App's webhook secret Hod's?".into(),
            ))
        }
    }

    fn delivery_id(&self, headers: &HeaderMap) -> Result<String, WebhookError> {
        let id = header(headers, "x-github-delivery")
            .ok_or_else(|| WebhookError::Invalid("no X-GitHub-Delivery header".into()))?;
        checked_delivery_id(id, "X-GitHub-Delivery")
    }

    fn event_name(&self, headers: &HeaderMap) -> Result<String, WebhookError> {
        header(headers, "x-github-event")
            .map(str::to_string)
            .ok_or_else(|| WebhookError::Invalid("no X-GitHub-Event header".into()))
    }

    fn parse(&self, event: &str, body: &[u8]) -> Result<Hook, WebhookError> {
        let invalid = |e: serde_json::Error| WebhookError::Invalid(format!("{event} payload: {e}"));
        match event {
            "push" => convert_push(serde_json::from_slice(body).map_err(invalid)?),
            "pull_request" => convert_pull_request(serde_json::from_slice(body).map_err(invalid)?),
            "check_run" => convert_check_run(serde_json::from_slice(body).map_err(invalid)?),
            "check_suite" => convert_check_suite(serde_json::from_slice(body).map_err(invalid)?),
            "ping" => Ok(Hook::Ignore("ping: the webhook reaches Hod".into())),
            "installation" => convert_installation(serde_json::from_slice(body).map_err(invalid)?),
            "installation_repositories" => {
                convert_installation_repositories(serde_json::from_slice(body).map_err(invalid)?)
            }
            other => Ok(Hook::Ignore(format!("{other} events don't start runs"))),
        }
    }

    fn repo_for_url(&self, url: &str) -> Option<RepoRef> {
        RepoRef::parse(crate::repo_path(&self.url, url)?)
    }

    /// With the App's installation token where it is installed, else
    /// without credentials: public repositories, within GitHub's 60
    /// unauthenticated calls an hour, so those answers are kept for a while.
    fn repository<'a>(
        &'a self,
        name: &'a RepoRef,
        id: Option<i64>,
    ) -> BoxFuture<'a, Result<Option<ForgeRepo>, StatusError>> {
        Box::pin(async move {
            let key = match id {
                Some(id) => format!("id:{id}"),
                None => format!("name:{}", name.to_string().to_ascii_lowercase()),
            };
            // Only unauthenticated answers are kept: a kept name or clone URL
            // may be one a new repository took meanwhile, so the window is
            // kept to where the rate limit needs it.
            let installed = self.find_installation(name).await?.is_some();
            if !installed
                && let Some((repo, at)) = lock(&self.repos).get(&key)
                && at.elapsed() < REPO_TTL
            {
                return Ok(Some(repo.clone()));
            }
            // Not in GitHub's REST reference, but stable for years: the only
            // way to find a repository by its ID.
            let path = match id {
                Some(id) => format!("/repositories/{id}"),
                None => format!("/repos/{}/{}", name.owner, name.name),
            };
            let mut req = self
                .http
                .get(format!("{}{path}", self.api))
                .header("accept", "application/vnd.github+json")
                .header("x-github-api-version", API_VERSION);
            if installed {
                req = req.header(
                    "authorization",
                    format!("Bearer {}", self.token(name).await?),
                );
            }
            let r = req.send().await.map_err(|e| network(&self.api, e))?;
            if r.status() == reqwest::StatusCode::NOT_FOUND {
                return Ok(None);
            }
            let found: Repository = ok(r, &format!("reading {name} on GitHub"))
                .await?
                .json()
                .await
                .map_err(|e| bad_answer("a repository", e))?;
            let repo = forge_repo(&found).map_err(|e| bad_answer("a repository", e))?;
            if !installed {
                let mut repos = lock(&self.repos);
                repos.retain(|_, (_, at)| at.elapsed() < REPO_TTL);
                repos.insert(key, (repo.clone(), Instant::now()));
            }
            Ok(Some(repo))
        })
    }

    fn proxies_git(&self) -> bool {
        true
    }

    fn forget(&self, repos: &[RepoRef], account: Option<&str>) {
        // GitHub's names aren't case-sensitive, and one remembered from a
        // URL someone typed may differ in case from the event's.
        let gone = |r: &RepoRef| {
            repos.iter().any(|g| {
                g.owner.eq_ignore_ascii_case(&r.owner) && g.name.eq_ignore_ascii_case(&r.name)
            }) || account.is_some_and(|a| r.owner.eq_ignore_ascii_case(a))
        };
        let mut lost = Vec::new();
        {
            let mut known = lock(&self.installations);
            self.forgotten.fetch_add(1, Ordering::SeqCst);
            known.retain(|r, (id, _)| {
                let keep = !gone(r);
                if !keep && account.is_some() {
                    lost.push(*id);
                }
                keep
            });
        }
        // An uninstalled or suspended installation's token is refused now.
        lock(&self.tokens).retain(|id, _| !lost.contains(id));
        lock(&self.repos).retain(|_, (r, _)| !gone(&r.name));
        if let Ok(mut listed) = self.listed.try_lock() {
            *listed = None;
        }
    }

    fn identity_issuer(&self) -> Option<&str> {
        Some(&self.url)
    }

    fn git_auth<'a>(
        &'a self,
        repo: &'a RepoRef,
    ) -> BoxFuture<'a, Result<Option<GitAuth>, StatusError>> {
        Box::pin(async move {
            // Not installed there: only a public repository can be read,
            // without a credential, as on a server with no forge.
            if self.find_installation(repo).await?.is_none() {
                return Ok(None);
            }
            let token = self.token(repo).await?;
            Ok(Some(GitAuth {
                // Only the installation's account: its token reaches nothing
                // else, and the header shouldn't go to other accounts on
                // GitHub. (Not the repository's own URL: git matches it
                // segment by segment, and clone URLs end in `.git`.)
                url: format!("{}/{}", self.url, repo.owner),
                authorization: format!(
                    "Basic {}",
                    STANDARD.encode(format!("x-access-token:{token}"))
                ),
            }))
        })
    }

    fn set_status<'a>(
        &'a self,
        repo: &'a RepoRef,
        sha: &'a str,
        status: &'a CommitStatus,
        prev: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Option<String>, StatusError>> {
        Box::pin(async move {
            let body = check_run_body(sha, status);
            self.post_check_run(repo, &body, prev).await.map(Some)
        })
    }

    fn probe(&self) -> BoxFuture<'_, Result<ForgeInfo, StatusError>> {
        Box::pin(async move {
            let app = self.app().await?;
            Ok(ForgeInfo {
                version: format!("App {}", app.slug),
                user: app.owner.map(|o| o.login).unwrap_or_default(),
            })
        })
    }

    fn install_url(&self) -> BoxFuture<'_, Result<Option<String>, StatusError>> {
        Box::pin(async move { self.install_page().await.map(Some) })
    }

    fn setup(&self) -> BoxFuture<'_, Result<ForgeSetup, StatusError>> {
        Box::pin(async move {
            let slug = self.slug().await?;
            Ok(ForgeSetup::App {
                install_url: self.install_page_of(&slug),
                slug,
            })
        })
    }

    /// Kept for [`LISTED_TTL`]: a list costs a request per installation
    /// and per 100 repositories. One list is made at a time, so a burst
    /// of requests waits for it instead of asking GitHub again.
    fn app_repositories(&self, fresh: bool) -> BoxFuture<'_, Result<AppRepos, StatusError>> {
        Box::pin(async move {
            let asked = Instant::now();
            let mut listed = self.listed.lock().await;
            // `at` is when the list was started: one started while this
            // request waited for the lock counts as fresh, one started
            // before it was asked doesn't.
            if let Some((repos, at)) = &*listed
                && (*at >= asked || (!fresh && at.elapsed() < LISTED_TTL))
            {
                return Ok(repos.clone());
            }
            let started = Instant::now();
            let asked = self.forgotten.load(Ordering::SeqCst);
            let repos = self.list_repositories().await?;
            // Not kept if the App lost repositories meanwhile: the list
            // may still have them.
            *listed =
                (self.forgotten.load(Ordering::SeqCst) == asked).then(|| (repos.clone(), started));
            Ok(repos)
        })
    }
}

// --- Payloads: only the fields Hod reads. ---

#[derive(Deserialize)]
struct PushPayload {
    #[serde(rename = "ref")]
    git_ref: String,
    #[serde(default)]
    before: String,
    after: String,
    #[serde(default)]
    created: bool,
    #[serde(default)]
    deleted: bool,
    #[serde(default)]
    commits: Vec<PayloadCommit>,
    repository: Repository,
    sender: Option<User>,
}

#[derive(Deserialize)]
struct PayloadCommit {
    #[serde(default)]
    message: String,
}

#[derive(Deserialize)]
struct Repository {
    id: i64,
    full_name: String,
    #[serde(default)]
    default_branch: String,
    clone_url: String,
}

#[derive(Deserialize)]
struct User {
    #[serde(default)]
    login: String,
    #[serde(default)]
    id: u64,
}

#[derive(Deserialize)]
struct PullRequestPayload {
    action: String,
    pull_request: PullRequest,
    repository: Repository,
    sender: Option<User>,
}

#[derive(Deserialize)]
struct PullRequest {
    number: i64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    labels: Vec<Label>,
    base: Branch,
    head: Branch,
}

#[derive(Deserialize)]
struct Label {
    name: String,
}

#[derive(Deserialize)]
struct Branch {
    #[serde(rename = "ref")]
    git_ref: String,
    sha: String,
    /// Null when the head's repository (a fork) was deleted.
    repo: Option<HeadRepo>,
}

#[derive(Deserialize)]
struct HeadRepo {
    id: i64,
}

#[derive(Deserialize)]
struct CheckRunPayload {
    action: String,
    check_run: CheckRun,
    repository: Repository,
}

#[derive(Deserialize)]
struct CheckRun {
    #[serde(default)]
    external_id: Option<String>,
    #[serde(default)]
    name: String,
}

#[derive(Deserialize)]
struct CheckSuitePayload {
    action: String,
    check_suite: CheckSuite,
    repository: Repository,
}

#[derive(Deserialize)]
struct CheckSuite {
    head_sha: String,
}

fn repository(r: &Repository) -> ir::Repository {
    ir::Repository {
        full_name: r.full_name.clone(),
        default_branch: r.default_branch.clone(),
        forge: "github".into(),
        ..Default::default()
    }
}

fn forge_repo(r: &Repository) -> Result<ForgeRepo, WebhookError> {
    let name = RepoRef::parse(&r.full_name).ok_or_else(|| {
        WebhookError::Invalid(format!(
            "repository name {:?} isn't owner/name",
            r.full_name
        ))
    })?;
    Ok(ForgeRepo {
        id: r.id,
        name,
        clone_url: r.clone_url.clone(),
        default_branch: r.default_branch.clone(),
    })
}

fn actor(login: Option<&User>) -> ir::Actor {
    ir::Actor {
        login: login.map(|u| u.login.clone()).unwrap_or_default(),
        id: login
            .map(|u| u.id)
            .filter(|id| *id > 0)
            .map(|id| id.to_string())
            .unwrap_or_default(),
        ..Default::default()
    }
}

fn convert_push(p: PushPayload) -> Result<Hook, WebhookError> {
    if p.deleted || is_zero_sha(&p.after) {
        return Ok(Hook::Ignore(format!("{} was deleted", p.git_ref)));
    }
    // GitHub's pusher has a name, not a login; the sender is the account.
    let actor = actor(p.sender.as_ref());
    if let Some(tag) = p.git_ref.strip_prefix("refs/tags/") {
        let event = ir::Event {
            r#type: "tag".into(),
            r#ref: p.git_ref.clone(),
            sha: p.after.clone(),
            tag: tag.into(),
            repository: MessageField::some(repository(&p.repository)),
            actor: MessageField::some(actor),
            ..Default::default()
        };
        return Ok(Hook::Run(Box::new(HookRun {
            event,
            repo: forge_repo(&p.repository)?,
            diff: DiffBase::None,
            // An annotated tag's ref names the tag object.
            peel_tag: true,
        })));
    }
    let Some(branch) = p.git_ref.strip_prefix("refs/heads/") else {
        return Ok(Hook::Ignore(format!(
            "pushes to {} don't start runs",
            p.git_ref
        )));
    };
    let new_branch = p.created || p.before.is_empty() || is_zero_sha(&p.before);
    // GitHub lists commits oldest first, up to 2048.
    let commit_messages = p.commits.iter().map(|c| c.message.clone()).collect();
    let event = ir::Event {
        r#type: "push".into(),
        r#ref: p.git_ref.clone(),
        sha: p.after.clone(),
        before_sha: if new_branch {
            String::new()
        } else {
            p.before.clone()
        },
        branch: branch.into(),
        commit_messages,
        repository: MessageField::some(repository(&p.repository)),
        actor: MessageField::some(actor),
        ..Default::default()
    };
    Ok(Hook::Run(Box::new(HookRun {
        event,
        repo: forge_repo(&p.repository)?,
        diff: if new_branch {
            DiffBase::NewBranch
        } else {
            DiffBase::Before(p.before)
        },
        peel_tag: false,
    })))
}

fn convert_pull_request(p: PullRequestPayload) -> Result<Hook, WebhookError> {
    // Opened, new commits, reopened. Edits, labels, reviews and closing don't
    // change the code.
    if !matches!(p.action.as_str(), "opened" | "synchronize" | "reopened") {
        return Ok(Hook::Ignore(format!(
            "pull request action {:?} doesn't start runs",
            p.action
        )));
    }
    let pr = &p.pull_request;
    let from_fork = match (&pr.head.repo, &pr.base.repo) {
        (Some(h), Some(b)) => h.id != b.id,
        // The head's repository is gone: a deleted fork.
        _ => true,
    };
    if from_fork {
        return Ok(Hook::Ignore(
            "pull requests from forks don't run yet: they need approval, which Hod doesn't have"
                .into(),
        ));
    }
    let event = ir::Event {
        r#type: "pull_request".into(),
        r#ref: format!("refs/pull/{}/head", pr.number),
        sha: pr.head.sha.clone(),
        repository: MessageField::some(repository(&p.repository)),
        actor: MessageField::some(actor(p.sender.as_ref())),
        pull_request: MessageField::some(ir::PullRequest {
            number: pr.number,
            title: pr.title.clone(),
            base_branch: pr.base.git_ref.clone(),
            head_branch: pr.head.git_ref.clone(),
            from_fork,
            draft: pr.draft,
            labels: pr.labels.iter().map(|l| l.name.clone()).collect(),
            ..Default::default()
        }),
        ..Default::default()
    };
    Ok(Hook::Run(Box::new(HookRun {
        event,
        repo: forge_repo(&p.repository)?,
        // The payload has no merge base: the base branch's head stands in
        // (forges.md section 8), as on a Forgejo that doesn't send one.
        diff: DiffBase::Before(pr.base.sha.clone()),
        peel_tag: false,
    })))
}

fn convert_check_run(p: CheckRunPayload) -> Result<Hook, WebhookError> {
    // Hod's own check runs echo back on every change: not worth storing.
    if p.action != "rerequested" {
        return Ok(Hook::Discard(format!(
            "check run action {:?} needs nothing from Hod",
            p.action
        )));
    }
    let id = p.check_run.external_id.unwrap_or_default();
    let Some((run, job)) = id
        .split_once('/')
        .filter(|(r, j)| !r.is_empty() && !j.is_empty())
    else {
        return Ok(Hook::Ignore(format!(
            "check run {:?} isn't one of Hod's jobs",
            p.check_run.name
        )));
    };
    Ok(Hook::Rerun(Rerun {
        repo: forge_repo(&p.repository)?,
        target: RerunTarget::Job {
            run: run.into(),
            job: job.into(),
        },
    }))
}

fn convert_check_suite(p: CheckSuitePayload) -> Result<Hook, WebhookError> {
    // Hod's own check runs echo back on every change: not worth storing.
    if p.action != "rerequested" {
        return Ok(Hook::Discard(format!(
            "check suite action {:?} needs nothing from Hod",
            p.action
        )));
    }
    Ok(Hook::Rerun(Rerun {
        repo: forge_repo(&p.repository)?,
        target: RerunTarget::Commit {
            sha: p.check_suite.head_sha,
        },
    }))
}

#[derive(Deserialize)]
struct InstallationPayload {
    action: String,
    installation: PayloadInstallation,
    /// Missing for `suspend` and `unsuspend`.
    #[serde(default)]
    repositories: Vec<ShortRepo>,
}

#[derive(Deserialize)]
struct InstallationRepositoriesPayload {
    action: String,
    installation: PayloadInstallation,
    repository_selection: String,
    #[serde(default)]
    repositories_added: Vec<ShortRepo>,
    #[serde(default)]
    repositories_removed: Vec<ShortRepo>,
}

#[derive(Deserialize)]
struct PayloadInstallation {
    account: User,
    #[serde(default)]
    repository_selection: String,
}

/// A repository as installation events name it: `id`, `node_id`, `name`,
/// `full_name` and `private`, no more.
#[derive(Deserialize)]
struct ShortRepo {
    id: i64,
    full_name: String,
}

fn selection(s: &str) -> Selection {
    // Anything but "all" picks repositories one by one: the case that
    // creates projects only for the ones named.
    if s == "all" {
        Selection::All
    } else {
        Selection::Selected
    }
}

fn repo_ids(repos: Vec<ShortRepo>) -> Result<Vec<RepoId>, WebhookError> {
    repos
        .into_iter()
        .map(|r| {
            let name = RepoRef::parse(&r.full_name).ok_or_else(|| {
                WebhookError::Invalid(format!("repository name {:?}", r.full_name))
            })?;
            Ok(RepoId { id: r.id, name })
        })
        .collect()
}

fn convert_installation(p: InstallationPayload) -> Result<Hook, WebhookError> {
    let (action, gained) = match p.action.as_str() {
        "created" => (RepositoriesAction::Installed, true),
        "unsuspend" => (RepositoriesAction::Unsuspended, true),
        "deleted" => (RepositoriesAction::Uninstalled, false),
        "suspend" => (RepositoriesAction::Suspended, false),
        "new_permissions_accepted" => {
            return Ok(Hook::Ignore(
                "installation new_permissions_accepted: the App's new permissions need nothing from Hod"
                    .into(),
            ));
        }
        other => {
            return Ok(Hook::Ignore(format!(
                "installation action {other:?} needs nothing from Hod"
            )));
        }
    };
    let repos = repo_ids(p.repositories)?;
    let (added, removed) = if gained {
        (repos, Vec::new())
    } else {
        (Vec::new(), repos)
    };
    Ok(Hook::Repositories(Repositories {
        action,
        account: p.installation.account.login,
        added,
        removed,
        selection: selection(&p.installation.repository_selection),
    }))
}

fn convert_installation_repositories(
    p: InstallationRepositoriesPayload,
) -> Result<Hook, WebhookError> {
    if !matches!(p.action.as_str(), "added" | "removed") {
        return Ok(Hook::Ignore(format!(
            "installation_repositories action {:?} needs nothing from Hod",
            p.action
        )));
    }
    Ok(Hook::Repositories(Repositories {
        action: RepositoriesAction::Changed,
        account: p.installation.account.login,
        added: repo_ids(p.repositories_added)?,
        removed: repo_ids(p.repositories_removed)?,
        selection: selection(&p.repository_selection),
    }))
}

/// Locks `m`. The maps behind these locks only cache what the server can
/// look up again, so one a panicking thread left half-updated is still
/// usable.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn api_urls() {
        assert_eq!(api_url("https://github.com"), "https://api.github.com");
        assert_eq!(
            api_url("https://ghe.example.com"),
            "https://ghe.example.com/api/v3"
        );
    }

    #[test]
    fn check_run_names() {
        assert_eq!(check_run_name("hod/test (push)"), "test (push)");
        assert_eq!(check_run_name("hod"), "pipeline");
        assert_eq!(
            check_run_name("hod (pull_request)"),
            "pipeline (pull_request)"
        );
        assert_eq!(
            check_run_name("hod/test (linux, 1.22) (push)"),
            "test (linux, 1.22) (push)"
        );
    }
}
