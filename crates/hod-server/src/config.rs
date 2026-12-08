//! Configuration: a TOML file plus environment variables, which win.

use std::net::SocketAddr;
use std::path::Path;

use secrecy::SecretString;
use serde::Deserialize;

mod auth;

pub use auth::{AuthConfig, GITHUB_PROVIDER, IdentityRef, OidcProvider};

/// Where the quick start lives, for error messages.
const QUICK_START: &str =
    "see the quick start in docs/content/self-hosting/index.md (docker compose up)";

/// The server's configuration. Its secrets print as `[REDACTED]`.
#[derive(Debug, Clone)]
pub struct Config {
    /// Address to listen on.
    pub listen: SocketAddr,
    /// The server's URL as runners and clients reach it, for signed blob
    /// URLs. No trailing slash.
    pub public_url: String,
    /// Postgres URL (ADR-0008): a secret, as it often holds a password.
    pub database_url: SecretString,
    /// The pool's size and the timeouts of its connections.
    pub database: hod_store::DbSettings,
    /// The admin token: at least 32 characters.
    pub admin_token: SecretString,
    /// Blob storage URL (ADR-0009): `file:///path` or `s3://bucket/prefix`.
    pub storage: String,
    /// `object_store` S3 options (such as `aws_endpoint`) applied over the
    /// `AWS_*` environment; only tests set them.
    pub s3_options: Vec<(String, String)>,
    /// Name of the server's org (ADR-0011).
    pub org: String,
    /// URL schemes the server may fetch repositories with: `https` by
    /// default. `http` and `file` are for tests and trusted setups only.
    pub git_protocols: Vec<String>,
    /// The registration token protected runners join with
    /// (runner-protocol.md, section 2): at least 32 characters. They take
    /// the jobs of default-branch and tag runs.
    pub runner_token: Option<SecretString>,
    /// The registration token unprotected runners join with: they take
    /// the jobs of every other run, such as pull requests' (KIL-198). Keep
    /// them on machines of their own.
    pub runner_token_unprotected: Option<SecretString>,
    /// The Forgejo that sends webhooks and gets commit statuses
    /// (design/forges.md), if any.
    pub forgejo: Option<ForgejoConfig>,
    /// The GitLab that sends webhooks and gets commit statuses
    /// (design/forges.md, section 9), if any.
    pub gitlab: Option<GitLabConfig>,
    /// The GitHub App that sends webhooks and gets check runs
    /// (design/forges.md, section 8), if any.
    pub github: Option<hod_forge::GitHubApp>,
    /// The most bytes one cache scope may hold (runner-protocol.md,
    /// section 8): 10 GiB by default.
    pub cache_scope_limit: u64,
    /// Days a cache entry is kept after its last use: 7 by default.
    pub cache_keep_days: u64,
    /// The most bytes a job's file archives (`files:`) may hold in all:
    /// 10 GiB by default.
    pub job_files_limit: u64,
    /// The most bytes a job attempt's log may hold: past it the job is
    /// stopped (`log_limit`). 100 MiB by default.
    pub log_limit: u64,
    /// How long a job without a `timeout:` may run: 6 h by default.
    pub job_timeout: std::time::Duration,
    /// How long any job may run, whatever its `timeout:`; no cap by
    /// default.
    pub max_job_timeout: Option<std::time::Duration>,
    /// How long a persistent runner may be offline before its key is
    /// refused: 14 days by default.
    pub runner_forget: std::time::Duration,
    /// How long a stopping server waits for requests in flight before it
    /// drops them: 25 s by default, under Kubernetes' 30 s grace period.
    pub shutdown_timeout: std::time::Duration,
    /// The certificate and key to serve https with; plain http without.
    pub tls: Option<crate::tls::TlsFiles>,
    /// The key file stored secrets are sealed with (ADR-0018); without one,
    /// the server stores no secrets.
    pub secrets_key_file: Option<std::path::PathBuf>,
    /// Old key files, which only open secrets until `hod-server
    /// rotate-key` has rewrapped them with the primary key.
    pub secrets_old_key_files: Vec<std::path::PathBuf>,
    /// The base of each org's OIDC issuer URL, `<base>/oidc/<org ID>`
    /// (secrets.md, phase S6): `public_url` by default, or where the
    /// discovery document and JWKS are hosted for clouds that can't reach
    /// the server (`hod-server oidc export`). No trailing slash.
    pub oidc_issuer_url: String,
    /// Where the hod-runner builds the server hands out are:
    /// `<target>/hod-runner` (runner_downloads.rs). `/usr/share/hod/runners`
    /// by default, where the image puts them.
    pub runner_downloads: std::path::PathBuf,
    /// `[components]`: the org's component policy, seeded into Postgres on
    /// every start (design/components.md, section 8).
    pub components: crate::components::Policy,
    /// `[[components.registries]]`: the server's registry credentials, for
    /// fetching components.
    pub component_registries: Vec<crate::components::RegistryFile>,
    /// Sign-in providers and server admins (design/auth.md, section 5).
    pub auth: AuthConfig,
    /// Trusted proxies and the header they report the client in
    /// (design/public-exposure.md, section 1).
    pub client_ip: crate::client_ip::ClientIpConfig,
    /// Connection and request limits (design/public-exposure.md, sections
    /// 2 and 3): the settable ones from here, the rest their constants.
    pub limits: crate::limits::Limits,
    /// HSTS's `max-age`, sent when `public_url` is https; zero for none
    /// (design/public-exposure.md, section 6).
    pub hsts_max_age: std::time::Duration,
    /// What repository URLs org members supply may reach beyond public
    /// addresses (design/public-exposure.md, section 7).
    pub outbound_allow: hod_egress::Policy,
}

/// Where the image puts the hod-runner builds.
pub const DEFAULT_RUNNER_DOWNLOADS: &str = "/usr/share/hod/runners";

/// A Forgejo (or Gitea) instance.
#[derive(Debug, Clone)]
pub struct ForgejoConfig {
    /// Its URL, such as `https://codeberg.org`. No trailing slash.
    pub url: String,
    /// An API token that may write commit statuses.
    pub token: SecretString,
    /// The secret webhooks are signed with: at least 32 characters.
    pub webhook_secret: SecretString,
}

/// A GitLab instance (gitlab.com or self-managed).
#[derive(Debug, Clone)]
pub struct GitLabConfig {
    /// Its URL, such as `https://gitlab.com`. No trailing slash.
    pub url: String,
    /// An API token (scopes `api` and `read_repository`).
    pub token: SecretString,
    /// The webhooks' secret token (`X-Gitlab-Token`): at least 32
    /// characters, if set.
    pub webhook_secret: Option<SecretString>,
    /// The webhooks' signing token (`whsec_…`, GitLab 19.0 and later), if
    /// set. At least one of the two.
    pub signing_token: Option<SecretString>,
}

/// The file's `[gitlab]` table.
#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct GitLabFile {
    url: Option<String>,
    token: Option<String>,
    webhook_secret: Option<String>,
    signing_token: Option<String>,
}

/// The file's `[forgejo]` table.
#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ForgejoFile {
    url: Option<String>,
    token: Option<String>,
    webhook_secret: Option<String>,
}

/// The file's `[github]` table.
#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct GitHubFile {
    app_id: Option<String>,
    client_id: Option<String>,
    private_key: Option<String>,
    private_key_file: Option<std::path::PathBuf>,
    webhook_secret: Option<String>,
    url: Option<String>,
    client_secret: Option<String>,
    client_secret_file: Option<std::path::PathBuf>,
}

/// The file's `[secrets]` table.
#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct SecretsFile {
    key_file: Option<std::path::PathBuf>,
    old_key_files: Option<Vec<std::path::PathBuf>>,
}

/// The file's `[oidc]` table.
#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct OidcFile {
    issuer_url: Option<String>,
}

/// The file's shape. Every field is optional; defaults and the environment
/// fill the rest. No `Debug`: it holds secrets as plain strings.
#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    listen: Option<SocketAddr>,
    public_url: Option<String>,
    database_url: Option<String>,
    database_max_connections: Option<u32>,
    database_statement_timeout: Option<String>,
    database_lock_timeout: Option<String>,
    admin_token: Option<String>,
    storage: Option<String>,
    org: Option<String>,
    git_protocols: Option<Vec<String>>,
    runner_token: Option<String>,
    runner_token_unprotected: Option<String>,
    forgejo: Option<ForgejoFile>,
    gitlab: Option<GitLabFile>,
    github: Option<GitHubFile>,
    cache_scope_limit: Option<String>,
    cache_keep_days: Option<u64>,
    job_files_limit: Option<String>,
    log_limit: Option<String>,
    job_timeout: Option<String>,
    max_job_timeout: Option<String>,
    runner_forget: Option<String>,
    shutdown_timeout: Option<String>,
    tls_cert: Option<std::path::PathBuf>,
    tls_key: Option<std::path::PathBuf>,
    secrets: Option<SecretsFile>,
    oidc: Option<OidcFile>,
    runner_downloads: Option<std::path::PathBuf>,
    components: Option<crate::components::Policy>,
    auth: Option<auth::AuthFile>,
    trusted_proxies: Option<Vec<String>>,
    client_ip_header: Option<String>,
    max_connections: Option<usize>,
    request_timeout: Option<String>,
    max_requests: Option<usize>,
    max_runner_requests: Option<usize>,
    max_webhook_requests: Option<usize>,
    rate_limit_sign_in: Option<u32>,
    rate_limit_anonymous: Option<u32>,
    rate_limit_caller: Option<u32>,
    rate_limit_git: Option<u32>,
    max_streams: Option<usize>,
    max_streams_per_user: Option<usize>,
    max_streams_per_address: Option<usize>,
    hsts_max_age: Option<NumberOrText>,
    outbound_allow: Option<Vec<String>>,
}

/// A file value that may be a bare number (`hsts_max_age = 0`) or text.
#[derive(Deserialize)]
#[serde(untagged)]
enum NumberOrText {
    Number(u64),
    Text(String),
}

impl From<NumberOrText> for String {
    fn from(v: NumberOrText) -> String {
        match v {
            NumberOrText::Number(n) => n.to_string(),
            NumberOrText::Text(s) => s,
        }
    }
}

/// Names the server's own top-level paths use, which the web UI's
/// `/<org>` pages would collide with (ui.md, section 3).
pub const RESERVED_ORG_NAMES: &[&str] = &[
    "account",
    "admin",
    "api",
    "assets",
    "blobs",
    "cli-login",
    "git",
    "healthz",
    "hod.runner.v1.RunnerService",
    "invite",
    "login",
    "oidc",
    "readyz",
];

/// The reserved names that are the web UI's own pages, not the server's:
/// they fall back to the UI's page like an org's.
pub const UI_PAGES: &[&str] = &["account", "admin", "cli-login", "invite", "login"];

/// The web UI's files at the top of ui/dist (ui/public), which ui.rs serves
/// before any `/<org>` page: an org named after one would never show.
pub const UI_ROOT_FILES: &[&str] = &["favicon.svg", "index.html", "theme.js"];

impl Config {
    /// Reads `file` (if given), then applies the environment as read by
    /// `env`: `HOD_LISTEN`, `HOD_PUBLIC_URL`, `DATABASE_URL`,
    /// `HOD_DATABASE_MAX_CONNECTIONS`, `HOD_DATABASE_STATEMENT_TIMEOUT` and
    /// `HOD_DATABASE_LOCK_TIMEOUT` (durations), `HOD_ADMIN_TOKEN`, `HOD_STORAGE`, `HOD_ORG`, `HOD_GIT_PROTOCOLS`
    /// (comma-separated), `HOD_RUNNER_TOKEN`, `HOD_FORGEJO_URL`,
    /// `HOD_FORGEJO_TOKEN`, `HOD_FORGEJO_WEBHOOK_SECRET`, `HOD_GITLAB_URL`,
    /// `HOD_GITLAB_TOKEN`, `HOD_GITLAB_WEBHOOK_SECRET`,
    /// `HOD_GITLAB_SIGNING_TOKEN`, `HOD_GITHUB_APP_ID`,
    /// `HOD_GITHUB_CLIENT_ID`, `HOD_GITHUB_CLIENT_SECRET` (or
    /// `HOD_GITHUB_CLIENT_SECRET_FILE`), `HOD_GITHUB_PRIVATE_KEY_FILE` (or
    /// `HOD_GITHUB_PRIVATE_KEY`), `HOD_GITHUB_WEBHOOK_SECRET`, `HOD_GITHUB_URL`,
    /// `HOD_CACHE_SCOPE_LIMIT` (bytes, or with a `K`, `M`, `G` or `T`
    /// suffix, in powers of 1024), `HOD_CACHE_KEEP_DAYS`,
    /// `HOD_JOB_FILES_LIMIT` and `HOD_LOG_LIMIT` (bytes, as
    /// `HOD_CACHE_SCOPE_LIMIT`), `HOD_JOB_TIMEOUT`
    /// and `HOD_MAX_JOB_TIMEOUT` (durations such as `6h` or `1d12h`),
    /// `HOD_SHUTDOWN_TIMEOUT` (a duration), and
    /// `HOD_TLS_CERT` and `HOD_TLS_KEY` (PEM files, both or neither), and
    /// `HOD_SECRETS_KEY_FILE` and `HOD_SECRETS_OLD_KEY_FILES`
    /// (comma-separated paths), `HOD_OIDC_ISSUER_URL`,
    /// `HOD_RUNNER_DOWNLOADS` (a directory), `HOD_AUTH_SERVER_ADMINS`
    /// (comma-separated), `HOD_TRUSTED_PROXIES` (comma-separated addresses
    /// and CIDRs, or `private_ranges`), `HOD_CLIENT_IP_HEADER`,
    /// `HOD_MAX_CONNECTIONS`, `HOD_REQUEST_TIMEOUT` (a duration),
    /// `HOD_MAX_REQUESTS`, `HOD_MAX_RUNNER_REQUESTS` and
    /// `HOD_MAX_WEBHOOK_REQUESTS` (numbers, at least 1), and
    /// `HOD_RATE_LIMIT_SIGN_IN`, `HOD_RATE_LIMIT_ANONYMOUS`,
    /// `HOD_RATE_LIMIT_CALLER` and `HOD_RATE_LIMIT_GIT` (requests a minute,
    /// 0 for no limit), and `HOD_MAX_STREAMS`, `HOD_MAX_STREAMS_PER_USER`
    /// and `HOD_MAX_STREAMS_PER_ADDRESS` (open streams, 0 for no cap), and
    /// `HOD_HSTS_MAX_AGE` (a duration, `365d` by default, 0 for no HSTS),
    /// and `HOD_OUTBOUND_ALLOW` (comma-separated addresses, CIDRs and host
    /// names, or `private_ranges`).
    pub fn load(
        file: Option<&Path>,
        env: impl Fn(&str) -> Option<String>,
    ) -> Result<Config, String> {
        let f: File = match file {
            Some(path) => {
                let text = std::fs::read_to_string(path)
                    .map_err(|e| format!("{}: {e}", path.display()))?;
                toml::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?
            }
            None => File::default(),
        };
        let env = |k: &str| env(k).filter(|v| !v.is_empty());

        let listen = match env("HOD_LISTEN") {
            Some(v) => v.parse().map_err(|e| format!("HOD_LISTEN={v}: {e}"))?,
            None => f
                .listen
                .unwrap_or_else(|| "0.0.0.0:8080".parse().expect("valid")),
        };
        let tls = match (
            env("HOD_TLS_CERT").map(Into::into).or(f.tls_cert),
            env("HOD_TLS_KEY").map(Into::into).or(f.tls_key),
        ) {
            (Some(cert), Some(key)) => Some(crate::tls::TlsFiles { cert, key }),
            (None, None) => None,
            _ => {
                return Err(
                    "TLS needs both HOD_TLS_CERT and HOD_TLS_KEY (or tls_cert and tls_key)".into(),
                );
            }
        };
        let scheme = if tls.is_some() { "https" } else { "http" };
        let public_url = env("HOD_PUBLIC_URL")
            .or(f.public_url)
            .unwrap_or_else(|| {
                let host = if listen.ip().is_unspecified() {
                    "localhost".to_string()
                } else {
                    listen.ip().to_string()
                };
                format!("{scheme}://{host}:{}", listen.port())
            })
            .trim_end_matches('/')
            .to_string();
        let database_url = env("DATABASE_URL").or(f.database_url).ok_or_else(|| {
            format!("no database: set DATABASE_URL or database_url (Postgres 18+); {QUICK_START}")
        })?;
        let admin_token = env("HOD_ADMIN_TOKEN").or(f.admin_token).ok_or_else(|| {
            format!("no admin token: set HOD_ADMIN_TOKEN or admin_token; {QUICK_START}")
        })?;
        if admin_token.len() < 32 {
            return Err("the admin token must be at least 32 characters".into());
        }
        let storage = env("HOD_STORAGE")
            .or(f.storage)
            .unwrap_or_else(|| "file:///var/lib/hod/blobs".into());
        let org = env("HOD_ORG").or(f.org).unwrap_or_else(|| "default".into());
        if !hod_api::is_valid_name(&org) {
            return Err(format!(
                "org name {org:?}: use letters, digits, '.', '_' and '-' (it appears in API URLs)"
            ));
        }
        if RESERVED_ORG_NAMES.contains(&org.as_str()) || UI_ROOT_FILES.contains(&org.as_str()) {
            return Err(format!(
                "org name {org:?} is taken by the server's own paths: choose another (the web UI serves orgs at /<org>)"
            ));
        }
        let git_protocols: Vec<String> = match env("HOD_GIT_PROTOCOLS") {
            Some(v) => v.split(',').map(|p| p.trim().to_string()).collect(),
            None => f.git_protocols.unwrap_or_else(|| vec!["https".into()]),
        };
        if let Some(p) = git_protocols
            .iter()
            .find(|p| !matches!(p.as_str(), "https" | "http" | "file"))
        {
            return Err(format!(
                "git protocol {p:?} is not supported (https, http, file)"
            ));
        }
        let runner_token = env("HOD_RUNNER_TOKEN").or(f.runner_token);
        if runner_token.as_ref().is_some_and(|t| t.len() < 32) {
            return Err("the runner token must be at least 32 characters".into());
        }
        let runner_token_unprotected =
            env("HOD_RUNNER_TOKEN_UNPROTECTED").or(f.runner_token_unprotected);
        if runner_token_unprotected
            .as_ref()
            .is_some_and(|t| t.len() < 32)
        {
            return Err("the unprotected runner token must be at least 32 characters".into());
        }
        if runner_token.is_some() && runner_token == runner_token_unprotected {
            return Err(
                "HOD_RUNNER_TOKEN and HOD_RUNNER_TOKEN_UNPROTECTED must differ: one token can't register both kinds of runner".into(),
            );
        }
        let ff = f.forgejo.unwrap_or_default();
        let forgejo = match (
            env("HOD_FORGEJO_URL").or(ff.url),
            env("HOD_FORGEJO_TOKEN").or(ff.token),
            env("HOD_FORGEJO_WEBHOOK_SECRET").or(ff.webhook_secret),
        ) {
            (None, None, None) => None,
            (Some(url), Some(token), Some(webhook_secret)) => {
                let url = forge_url("HOD_FORGEJO_URL", &url, &git_protocols)?;
                if webhook_secret.len() < 32 {
                    return Err("the Forgejo webhook secret must be at least 32 characters".into());
                }
                Some(ForgejoConfig {
                    url,
                    token: token.into(),
                    webhook_secret: webhook_secret.into(),
                })
            }
            _ => {
                return Err(
                    "Forgejo needs all of HOD_FORGEJO_URL, HOD_FORGEJO_TOKEN and \
                     HOD_FORGEJO_WEBHOOK_SECRET"
                        .into(),
                );
            }
        };
        let gitlab = gitlab(f.gitlab.unwrap_or_default(), &env, &git_protocols)?;
        let github = github_app(f.github.unwrap_or_default(), &env, &git_protocols)?;
        let cache_scope_limit = match env("HOD_CACHE_SCOPE_LIMIT").or(f.cache_scope_limit) {
            Some(v) => parse_size(&v).ok_or_else(|| {
                format!("HOD_CACHE_SCOPE_LIMIT={v}: want bytes, such as 10G or 500M")
            })?,
            None => 10 << 30,
        };
        let job_files_limit = match env("HOD_JOB_FILES_LIMIT").or(f.job_files_limit) {
            Some(v) => parse_size(&v).ok_or_else(|| {
                format!("HOD_JOB_FILES_LIMIT={v}: want bytes, such as 10G or 500M")
            })?,
            None => 10 << 30,
        };
        let log_limit = match env("HOD_LOG_LIMIT").or(f.log_limit) {
            Some(v) => parse_size(&v)
                .filter(|&n| n > 0)
                .ok_or_else(|| format!("HOD_LOG_LIMIT={v}: want bytes, such as 100M or 1G"))?,
            None => hod_store::logs::DEFAULT_LOG_LIMIT,
        };
        let cache_keep_days = match env("HOD_CACHE_KEEP_DAYS") {
            Some(v) => v
                .parse()
                .map_err(|_| format!("HOD_CACHE_KEEP_DAYS={v}: want a number of days"))?,
            None => f.cache_keep_days.unwrap_or(7),
        };
        if cache_keep_days == 0 {
            return Err("HOD_CACHE_KEEP_DAYS must be at least 1".into());
        }
        let duration = |name: &str, v: String| {
            hod_pipeline::parse_duration(&v)
                .filter(|ms| *ms >= 1000)
                .map(std::time::Duration::from_millis)
                .ok_or_else(|| {
                    format!("{name}={v}: want a duration of at least 1s, such as 6h or 1d12h")
                })
        };
        let job_timeout = match env("HOD_JOB_TIMEOUT").or(f.job_timeout) {
            Some(v) => duration("HOD_JOB_TIMEOUT", v)?,
            None => std::time::Duration::from_secs(6 * 3600),
        };
        let max_job_timeout = env("HOD_MAX_JOB_TIMEOUT")
            .or(f.max_job_timeout)
            .map(|v| duration("HOD_MAX_JOB_TIMEOUT", v))
            .transpose()?;
        if max_job_timeout.is_some_and(|m| m < job_timeout) {
            return Err("HOD_MAX_JOB_TIMEOUT is shorter than HOD_JOB_TIMEOUT".into());
        }
        let runner_forget = match env("HOD_RUNNER_FORGET").or(f.runner_forget) {
            Some(v) => duration("HOD_RUNNER_FORGET", v)?,
            None => crate::runners::RunnerSettings::default().runner_forget,
        };
        let runner_offline = crate::runners::RunnerSettings::default().runner_offline;
        if runner_forget < runner_offline {
            return Err(format!(
                "HOD_RUNNER_FORGET must be at least {}: a runner counts as offline after that",
                hod_pipeline::failure::duration_text(runner_offline.as_secs() * 1000)
            ));
        }
        // The lease watcher subtracts it from the time in Postgres, whose
        // timestamps end at 4713 BC: a far larger value would fail every
        // sweep.
        if runner_forget > std::time::Duration::from_secs(3650 * 86400) {
            return Err("HOD_RUNNER_FORGET must be at most 3650d".into());
        }
        let shutdown_timeout = match env("HOD_SHUTDOWN_TIMEOUT").or(f.shutdown_timeout) {
            Some(v) => duration("HOD_SHUTDOWN_TIMEOUT", v)?,
            None => std::time::Duration::from_secs(25),
        };
        let hsts_max_age = match env("HOD_HSTS_MAX_AGE").or(f.hsts_max_age.map(String::from)) {
            Some(v) if v.trim() == "0" => std::time::Duration::ZERO,
            Some(v) => duration("HOD_HSTS_MAX_AGE", v)?,
            None => std::time::Duration::from_secs(365 * 86_400),
        };
        let mut limits = crate::limits::Limits::default();
        if let Some(v) = env("HOD_REQUEST_TIMEOUT").or(f.request_timeout) {
            limits.request_timeout = duration("HOD_REQUEST_TIMEOUT", v)?;
        }
        // Each count sizes a semaphore, which panics past its maximum.
        let fits = |n: &usize| (1..=tokio::sync::Semaphore::MAX_PERMITS).contains(n);
        let count = |name: &str, env_value: Option<String>, file_value: Option<usize>| match (
            env_value, file_value,
        ) {
            (Some(v), _) => v.parse().ok().filter(fits).map(Some).ok_or_else(|| {
                format!(
                    "{name}={v}: want a number from 1 to {}",
                    tokio::sync::Semaphore::MAX_PERMITS
                )
            }),
            (None, Some(n)) if !fits(&n) => Err(format!(
                "{name} must be from 1 to {}",
                tokio::sync::Semaphore::MAX_PERMITS
            )),
            (None, n) => Ok(n),
        };
        let counts = [
            (
                "HOD_MAX_CONNECTIONS",
                f.max_connections,
                &mut limits.max_connections,
            ),
            ("HOD_MAX_REQUESTS", f.max_requests, &mut limits.max_requests),
            (
                "HOD_MAX_RUNNER_REQUESTS",
                f.max_runner_requests,
                &mut limits.max_runner_requests,
            ),
            (
                "HOD_MAX_WEBHOOK_REQUESTS",
                f.max_webhook_requests,
                &mut limits.max_webhook_requests,
            ),
        ];
        for (name, file_value, slot) in counts {
            if let Some(n) = count(name, env(name), file_value)? {
                *slot = n;
            }
        }
        let rates = [
            (
                "HOD_RATE_LIMIT_SIGN_IN",
                f.rate_limit_sign_in,
                &mut limits.rate.sign_in,
            ),
            (
                "HOD_RATE_LIMIT_ANONYMOUS",
                f.rate_limit_anonymous,
                &mut limits.rate.anonymous,
            ),
            (
                "HOD_RATE_LIMIT_CALLER",
                f.rate_limit_caller,
                &mut limits.rate.caller,
            ),
            ("HOD_RATE_LIMIT_GIT", f.rate_limit_git, &mut limits.rate.git),
        ];
        for (name, file_value, slot) in rates {
            match env(name) {
                Some(v) => {
                    *slot = v.parse().map_err(|_| {
                        format!("{name}={v}: want a number of requests a minute (0 for no limit)")
                    })?;
                }
                None => {
                    if let Some(n) = file_value {
                        *slot = n;
                    }
                }
            }
        }
        let streams = [
            ("HOD_MAX_STREAMS", f.max_streams, &mut limits.max_streams),
            (
                "HOD_MAX_STREAMS_PER_USER",
                f.max_streams_per_user,
                &mut limits.max_streams_per_user,
            ),
            (
                "HOD_MAX_STREAMS_PER_ADDRESS",
                f.max_streams_per_address,
                &mut limits.max_streams_per_address,
            ),
        ];
        for (name, file_value, slot) in streams {
            match env(name) {
                Some(v) => {
                    *slot = v.parse().map_err(|_| {
                        format!("{name}={v}: want a number of open streams (0 for no cap)")
                    })?;
                }
                None => {
                    if let Some(n) = file_value {
                        *slot = n;
                    }
                }
            }
        }
        let mut database = hod_store::DbSettings::default();
        match env("HOD_DATABASE_MAX_CONNECTIONS") {
            Some(v) => {
                database.max_connections = v.parse().ok().filter(|n| *n >= 4).ok_or_else(|| {
                    format!("HOD_DATABASE_MAX_CONNECTIONS={v}: want a number, at least 4")
                })?
            }
            None => {
                if let Some(n) = f.database_max_connections {
                    if n < 4 {
                        return Err("database_max_connections must be at least 4".into());
                    }
                    database.max_connections = n;
                }
            }
        }
        // Postgres takes timeouts in milliseconds, as an int4.
        let db_timeout = |name: &str, v: String| {
            let d = duration(name, v.clone())?;
            if d.as_millis() > i32::MAX as u128 {
                return Err(format!("{name}={v}: want at most 24 days"));
            }
            Ok::<_, String>(d)
        };
        if let Some(v) = env("HOD_DATABASE_STATEMENT_TIMEOUT").or(f.database_statement_timeout) {
            database.statement_timeout = db_timeout("HOD_DATABASE_STATEMENT_TIMEOUT", v)?;
        }
        if let Some(v) = env("HOD_DATABASE_LOCK_TIMEOUT").or(f.database_lock_timeout) {
            database.lock_timeout = db_timeout("HOD_DATABASE_LOCK_TIMEOUT", v)?;
        }
        let sf = f.secrets.unwrap_or_default();
        let secrets_key_file = env("HOD_SECRETS_KEY_FILE").map(Into::into).or(sf.key_file);
        let secrets_old_key_files: Vec<std::path::PathBuf> = match env("HOD_SECRETS_OLD_KEY_FILES")
        {
            Some(v) => comma_list(&v),
            None => sf.old_key_files.unwrap_or_default(),
        };
        if secrets_key_file.is_none() && !secrets_old_key_files.is_empty() {
            return Err(
                "old secrets key files need a current one: set HOD_SECRETS_KEY_FILE \
                 (or secrets.key_file) to the new key"
                    .into(),
            );
        }
        let oidc_issuer_url = oidc_issuer_url(
            env("HOD_OIDC_ISSUER_URL").or(f.oidc.unwrap_or_default().issuer_url),
            &public_url,
        )?;
        let runner_downloads = env("HOD_RUNNER_DOWNLOADS")
            .map(Into::into)
            .or(f.runner_downloads)
            .unwrap_or_else(|| DEFAULT_RUNNER_DOWNLOADS.into());
        let mut components = f.components.unwrap_or_default();
        let component_registries = std::mem::take(&mut components.registries);
        let components = components.load()?;
        let auth = auth::auth(
            f.auth.unwrap_or_default(),
            &env,
            github
                .as_ref()
                .filter(|g| g.client_secret.is_some())
                .map(|g| g.url.as_str()),
        )
        .map_err(|e| e.to_string())?;
        let client_ip = client_ip(
            env("HOD_TRUSTED_PROXIES"),
            f.trusted_proxies,
            env("HOD_CLIENT_IP_HEADER").or(f.client_ip_header),
        )
        .map_err(|e| e.to_string())?;
        let mut outbound_allow = outbound_allow(env("HOD_OUTBOUND_ALLOW"), f.outbound_allow)?;
        // The proxies the server's clients go through (reqwest reads these):
        // the guard's resolver sees their names, not the targets'.
        for var in PROXY_VARS {
            if let Some(proxy) = env(var).filter(|v| !v.trim().is_empty()) {
                outbound_allow.allow_proxy(&proxy);
            }
        }
        Ok(Config {
            listen,
            public_url,
            database_url: database_url.into(),
            database,
            admin_token: admin_token.into(),
            storage,
            s3_options: Vec::new(),
            org,
            git_protocols,
            runner_token: runner_token.map(Into::into),
            runner_token_unprotected: runner_token_unprotected.map(Into::into),
            forgejo,
            gitlab,
            github,
            cache_scope_limit,
            cache_keep_days,
            job_files_limit,
            log_limit,
            job_timeout,
            max_job_timeout,
            runner_forget,
            shutdown_timeout,
            tls,
            secrets_key_file,
            secrets_old_key_files,
            oidc_issuer_url,
            runner_downloads,
            components,
            component_registries,
            auth,
            client_ip,
            limits,
            hsts_max_age,
            outbound_allow,
        })
    }
}

/// The variables an outbound proxy is set in, as reqwest reads them.
const PROXY_VARS: [&str; 6] = [
    "HTTPS_PROXY",
    "https_proxy",
    "HTTP_PROXY",
    "http_proxy",
    "ALL_PROXY",
    "all_proxy",
];

/// A forge's URL from setting `var`, without trailing slashes: an http or
/// https URL whose scheme `HOD_GIT_PROTOCOLS` allows, or the server
/// couldn't fetch the forge's repositories.
fn forge_url(var: &str, url: &str, git_protocols: &[String]) -> Result<String, String> {
    let url = url.trim_end_matches('/');
    let parsed = url::Url::parse(url).map_err(|e| format!("{var}={url}: {e}"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(format!("{var}={url}: want an http or https URL"));
    }
    if !git_protocols.iter().any(|p| p == parsed.scheme()) {
        return Err(format!(
            "{var} is {url}, but HOD_GIT_PROTOCOLS doesn't allow {:?}: \
             the server couldn't fetch its repositories",
            parsed.scheme()
        ));
    }
    Ok(url.to_string())
}

/// The items of a comma-separated setting, trimmed, without empty ones.
fn comma_list<T: for<'a> From<&'a str>>(v: &str) -> Vec<T> {
    v.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(T::from)
        .collect()
}

/// What member-supplied repository URLs may reach beyond public
/// addresses, from `HOD_OUTBOUND_ALLOW` (comma-separated) or the file's
/// list.
fn outbound_allow(
    env: Option<String>,
    file: Option<Vec<String>>,
) -> Result<hod_egress::Policy, String> {
    let entries: Vec<String> = match env {
        Some(v) => comma_list(&v),
        None => file.unwrap_or_default(),
    };
    hod_egress::Policy::parse(&entries)
        .map_err(|e| format!("HOD_OUTBOUND_ALLOW (outbound_allow): {e}"))
}

/// A client-IP setting that isn't valid.
#[derive(Debug, thiserror::Error)]
enum ClientIpError {
    #[error("HOD_TRUSTED_PROXIES (trusted_proxies): {0}")]
    Proxies(hod_client_ip::Error),
    #[error("HOD_CLIENT_IP_HEADER (client_ip_header): {0}")]
    Header(hod_client_ip::Error),
    #[error(
        "HOD_CLIENT_IP_HEADER (client_ip_header) is {0:?} but no proxy is trusted: \
         set HOD_TRUSTED_PROXIES (trusted_proxies) to the proxies that set it"
    )]
    NoProxies(String),
}

/// The trusted proxies, from `HOD_TRUSTED_PROXIES` (comma-separated) or
/// the file's list, and the header they set. A header with no proxies
/// would do nothing, so it's refused.
fn client_ip(
    env_proxies: Option<String>,
    file_proxies: Option<Vec<String>>,
    header: Option<String>,
) -> Result<crate::client_ip::ClientIpConfig, ClientIpError> {
    use crate::client_ip::{ClientIpConfig, Source, TrustedProxies};
    let proxies: Vec<String> = match env_proxies {
        Some(v) => comma_list(&v),
        None => file_proxies.unwrap_or_default(),
    };
    let proxies = TrustedProxies::parse(&proxies).map_err(ClientIpError::Proxies)?;
    let source = match header {
        Some(h) if proxies.is_empty() => return Err(ClientIpError::NoProxies(h)),
        Some(h) => Source::parse(&h).map_err(ClientIpError::Header)?,
        None => Source::default(),
    };
    Ok(ClientIpConfig { proxies, source })
}

/// The OIDC issuer base: `public_url` unless set. It is compared byte for
/// byte by clouds, so it has no trailing slash, query or fragment.
fn oidc_issuer_url(set: Option<String>, public_url: &str) -> Result<String, String> {
    let Some(set) = set else {
        return Ok(public_url.to_string());
    };
    let base = set.trim_end_matches('/').to_string();
    let bad = |why: &str| {
        Err(format!(
            "HOD_OIDC_ISSUER_URL (oidc.issuer_url) {set:?} {why}"
        ))
    };
    match url::Url::parse(&base) {
        Ok(u) if !matches!(u.scheme(), "http" | "https") => bad("must be an http(s) URL"),
        Ok(u) if u.query().is_some() || u.fragment().is_some() => {
            bad("can't have a query or a fragment")
        }
        Ok(u) if u.host_str().is_none_or(str::is_empty) => bad("has no host"),
        Ok(_) => Ok(base),
        Err(e) => bad(&format!("isn't a URL: {e}")),
    }
}

/// The GitLab from `HOD_GITLAB_*` or the file's `[gitlab]` table: the URL
/// and token, and a webhook secret, a signing token or both; or none of it.
fn gitlab(
    f: GitLabFile,
    env: &impl Fn(&str) -> Option<String>,
    git_protocols: &[String],
) -> Result<Option<GitLabConfig>, String> {
    let url = env("HOD_GITLAB_URL").or(f.url);
    let token = env("HOD_GITLAB_TOKEN").or(f.token);
    let secret = env("HOD_GITLAB_WEBHOOK_SECRET").or(f.webhook_secret);
    let signing = env("HOD_GITLAB_SIGNING_TOKEN").or(f.signing_token);
    let (url, token) = match (url, token, &secret, &signing) {
        (None, None, None, None) => return Ok(None),
        (Some(url), Some(token), s, k) if s.is_some() || k.is_some() => (url, token),
        _ => {
            return Err("GitLab needs HOD_GITLAB_URL, HOD_GITLAB_TOKEN and \
                 HOD_GITLAB_SIGNING_TOKEN or HOD_GITLAB_WEBHOOK_SECRET (or both)"
                .into());
        }
    };
    let url = forge_url("HOD_GITLAB_URL", &url, git_protocols)?;
    if secret.as_ref().is_some_and(|s| s.len() < 32) {
        return Err("the GitLab webhook secret must be at least 32 characters".into());
    }
    // Checks the signing token's shape.
    hod_forge::GitLab::new(&url, &token, secret.as_deref(), signing.as_deref())
        .map_err(|e| format!("HOD_GITLAB_SIGNING_TOKEN: {e}"))?;
    Ok(Some(GitLabConfig {
        url,
        token: token.into(),
        webhook_secret: secret.map(Into::into),
        signing_token: signing.map(Into::into),
    }))
}

/// The GitHub App from `HOD_GITHUB_*` and the `[github]` table: all of its
/// ID, private key and webhook secret, or none of them.
fn github_app(
    gf: GitHubFile,
    env: &impl Fn(&str) -> Option<String>,
    git_protocols: &[String],
) -> Result<Option<hod_forge::GitHubApp>, String> {
    let key_file = env("HOD_GITHUB_PRIVATE_KEY_FILE")
        .map(std::path::PathBuf::from)
        .or(gf.private_key_file);
    let key = match (env("HOD_GITHUB_PRIVATE_KEY").or(gf.private_key), key_file) {
        (Some(_), Some(_)) => {
            return Err(
                "set the GitHub App's private key or its file (HOD_GITHUB_PRIVATE_KEY_FILE), \
                 not both"
                    .into(),
            );
        }
        (Some(k), None) => Some(k),
        (None, Some(path)) => Some(std::fs::read_to_string(&path).map_err(|e| {
            format!(
                "reading the GitHub App's private key {}: {e}",
                path.display()
            )
        })?),
        (None, None) => None,
    };
    let (app_id, secret) = (
        env("HOD_GITHUB_APP_ID").or(gf.app_id),
        env("HOD_GITHUB_WEBHOOK_SECRET").or(gf.webhook_secret),
    );
    let (app_id, private_key, webhook_secret) = match (app_id, key, secret) {
        (None, None, None) => return Ok(None),
        (Some(a), Some(k), Some(s)) => (a, k, s),
        _ => {
            return Err(
                "the GitHub App needs all of HOD_GITHUB_APP_ID, HOD_GITHUB_PRIVATE_KEY_FILE \
                 (or HOD_GITHUB_PRIVATE_KEY) and HOD_GITHUB_WEBHOOK_SECRET"
                    .into(),
            );
        }
    };
    if webhook_secret.len() < 20 {
        return Err("the GitHub App's webhook secret must be at least 20 characters".into());
    }
    let client_secret_file = env("HOD_GITHUB_CLIENT_SECRET_FILE")
        .map(std::path::PathBuf::from)
        .or(gf.client_secret_file);
    let client_secret = match (
        env("HOD_GITHUB_CLIENT_SECRET").or(gf.client_secret),
        client_secret_file,
    ) {
        (Some(_), Some(_)) => {
            return Err(
                "set the GitHub App's client secret or its file (HOD_GITHUB_CLIENT_SECRET_FILE), \
                 not both"
                    .into(),
            );
        }
        (Some(s), None) => Some(s),
        (None, Some(path)) => Some(
            std::fs::read_to_string(&path)
                .map_err(|e| {
                    format!(
                        "reading the GitHub App's client secret {}: {e}",
                        path.display()
                    )
                })?
                .trim()
                .to_string(),
        ),
        (None, None) => None,
    };
    let client_id = env("HOD_GITHUB_CLIENT_ID")
        .or(gf.client_id)
        .unwrap_or_default();
    if client_secret.is_some() && client_id.is_empty() {
        return Err(
            "GitHub sign-in needs the App's client ID (HOD_GITHUB_CLIENT_ID) with its secret"
                .into(),
        );
    }
    let url = env("HOD_GITHUB_URL")
        .or(gf.url)
        .unwrap_or_else(|| "https://github.com".into());
    let url = forge_url("HOD_GITHUB_URL", &url, git_protocols)?;
    Ok(Some(hod_forge::GitHubApp {
        app_id,
        client_id,
        client_secret: client_secret.filter(|s| !s.is_empty()).map(Into::into),
        private_key: private_key.into(),
        webhook_secret: webhook_secret.into(),
        url,
    }))
}

/// `10G`, `500M`, `64K`, `1T` (powers of 1024) or plain bytes.
fn parse_size(s: &str) -> Option<u64> {
    let s = s.trim();
    let (num, shift) = match s.chars().last()?.to_ascii_uppercase() {
        'K' => (&s[..s.len() - 1], 10),
        'M' => (&s[..s.len() - 1], 20),
        'G' => (&s[..s.len() - 1], 30),
        'T' => (&s[..s.len() - 1], 40),
        _ => (s, 0),
    };
    let n: u64 = num.trim().parse().ok()?;
    n.checked_mul(1 << shift)
        .filter(|&b| b > 0 && b <= i64::MAX as u64)
}

#[cfg(test)]
mod tests;
