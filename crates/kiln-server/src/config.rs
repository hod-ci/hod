//! Configuration: a TOML file plus environment variables, which win.

use std::net::SocketAddr;
use std::path::Path;

use secrecy::SecretString;
use serde::Deserialize;

/// Where the quick start lives, for error messages.
const QUICK_START: &str = "see the quick start in docs/self-hosting.md (docker compose up)";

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
    pub database: kiln_store::DbSettings,
    /// The admin token: at least 32 characters.
    pub admin_token: SecretString,
    /// Blob storage URL (ADR-0009): `file:///path` or `s3://bucket/prefix`.
    pub storage: String,
    /// Name of the server's org (ADR-0011).
    pub org: String,
    /// URL schemes the server may fetch repositories with: `https` by
    /// default. `http` and `file` are for tests and trusted setups only.
    pub git_protocols: Vec<String>,
    /// The registration token runners join with (runner-protocol.md,
    /// section 2): at least 32 characters. Without one, no runner can
    /// register.
    pub runner_token: Option<SecretString>,
    /// The Forgejo that sends webhooks and gets commit statuses
    /// (docs/design/forges.md), if any.
    pub forgejo: Option<ForgejoConfig>,
    /// The GitHub App that sends webhooks and gets check runs
    /// (docs/design/forges.md, section 8), if any.
    pub github: Option<kiln_forge::GitHubApp>,
    /// The most bytes one cache scope may hold (runner-protocol.md,
    /// section 8): 10 GiB by default.
    pub cache_scope_limit: u64,
    /// Days a cache entry is kept after its last use: 7 by default.
    pub cache_keep_days: u64,
    /// How long a job without a `timeout:` may run: 6 h by default.
    pub job_timeout: std::time::Duration,
    /// How long any job may run, whatever its `timeout:`; no cap by
    /// default.
    pub max_job_timeout: Option<std::time::Duration>,
    /// The certificate and key to serve https with; plain http without.
    pub tls: Option<crate::tls::TlsFiles>,
}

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
    forgejo: Option<ForgejoFile>,
    github: Option<GitHubFile>,
    cache_scope_limit: Option<String>,
    cache_keep_days: Option<u64>,
    job_timeout: Option<String>,
    max_job_timeout: Option<String>,
    tls_cert: Option<std::path::PathBuf>,
    tls_key: Option<std::path::PathBuf>,
}

impl Config {
    /// Reads `file` (if given), then applies the environment as read by
    /// `env`: `KILN_LISTEN`, `KILN_PUBLIC_URL`, `DATABASE_URL`,
    /// `KILN_DATABASE_MAX_CONNECTIONS`, `KILN_DATABASE_STATEMENT_TIMEOUT` and
    /// `KILN_DATABASE_LOCK_TIMEOUT` (durations), `KILN_ADMIN_TOKEN`, `KILN_STORAGE`, `KILN_ORG`, `KILN_GIT_PROTOCOLS`
    /// (comma-separated), `KILN_RUNNER_TOKEN`, `KILN_FORGEJO_URL`,
    /// `KILN_FORGEJO_TOKEN`, `KILN_FORGEJO_WEBHOOK_SECRET`, `KILN_GITHUB_APP_ID`,
    /// `KILN_GITHUB_CLIENT_ID`, `KILN_GITHUB_PRIVATE_KEY_FILE` (or
    /// `KILN_GITHUB_PRIVATE_KEY`), `KILN_GITHUB_WEBHOOK_SECRET`, `KILN_GITHUB_URL`,
    /// `KILN_CACHE_SCOPE_LIMIT` (bytes, or with a `K`, `M`, `G` or `T`
    /// suffix, in powers of 1024), `KILN_CACHE_KEEP_DAYS`, `KILN_JOB_TIMEOUT`
    /// and `KILN_MAX_JOB_TIMEOUT` (durations such as `6h` or `1d12h`), and
    /// `KILN_TLS_CERT` and `KILN_TLS_KEY` (PEM files, both or neither).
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

        let listen = match env("KILN_LISTEN") {
            Some(v) => v.parse().map_err(|e| format!("KILN_LISTEN={v}: {e}"))?,
            None => f
                .listen
                .unwrap_or_else(|| "0.0.0.0:8080".parse().expect("valid")),
        };
        let tls = match (
            env("KILN_TLS_CERT").map(Into::into).or(f.tls_cert),
            env("KILN_TLS_KEY").map(Into::into).or(f.tls_key),
        ) {
            (Some(cert), Some(key)) => Some(crate::tls::TlsFiles { cert, key }),
            (None, None) => None,
            _ => {
                return Err(
                    "TLS needs both KILN_TLS_CERT and KILN_TLS_KEY (or tls_cert and tls_key)"
                        .into(),
                );
            }
        };
        let scheme = if tls.is_some() { "https" } else { "http" };
        let public_url = env("KILN_PUBLIC_URL")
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
        let admin_token = env("KILN_ADMIN_TOKEN").or(f.admin_token).ok_or_else(|| {
            format!("no admin token: set KILN_ADMIN_TOKEN or admin_token; {QUICK_START}")
        })?;
        if admin_token.len() < 32 {
            return Err("the admin token must be at least 32 characters".into());
        }
        let storage = env("KILN_STORAGE")
            .or(f.storage)
            .unwrap_or_else(|| "file:///var/lib/kiln/blobs".into());
        let org = env("KILN_ORG")
            .or(f.org)
            .unwrap_or_else(|| "default".into());
        if !kiln_api::is_valid_name(&org) {
            return Err(format!(
                "org name {org:?}: use letters, digits, '.', '_' and '-' (it appears in API URLs)"
            ));
        }
        let git_protocols: Vec<String> = match env("KILN_GIT_PROTOCOLS") {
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
        let runner_token = env("KILN_RUNNER_TOKEN").or(f.runner_token);
        if runner_token.as_ref().is_some_and(|t| t.len() < 32) {
            return Err("the runner token must be at least 32 characters".into());
        }
        let ff = f.forgejo.unwrap_or_default();
        let forgejo = match (
            env("KILN_FORGEJO_URL").or(ff.url),
            env("KILN_FORGEJO_TOKEN").or(ff.token),
            env("KILN_FORGEJO_WEBHOOK_SECRET").or(ff.webhook_secret),
        ) {
            (None, None, None) => None,
            (Some(url), Some(token), Some(webhook_secret)) => {
                let url = url.trim_end_matches('/').to_string();
                let parsed =
                    url::Url::parse(&url).map_err(|e| format!("KILN_FORGEJO_URL={url}: {e}"))?;
                if !matches!(parsed.scheme(), "http" | "https") {
                    return Err(format!("KILN_FORGEJO_URL={url}: want an http or https URL"));
                }
                if !git_protocols.iter().any(|p| p == parsed.scheme()) {
                    return Err(format!(
                        "KILN_FORGEJO_URL is {}, but KILN_GIT_PROTOCOLS doesn't allow {:?}: \
                         the server couldn't fetch its repositories",
                        url,
                        parsed.scheme()
                    ));
                }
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
                    "Forgejo needs all of KILN_FORGEJO_URL, KILN_FORGEJO_TOKEN and \
                     KILN_FORGEJO_WEBHOOK_SECRET"
                        .into(),
                );
            }
        };
        let github = github_app(f.github.unwrap_or_default(), &env, &git_protocols)?;
        let cache_scope_limit = match env("KILN_CACHE_SCOPE_LIMIT").or(f.cache_scope_limit) {
            Some(v) => parse_size(&v).ok_or_else(|| {
                format!("KILN_CACHE_SCOPE_LIMIT={v}: want bytes, such as 10G or 500M")
            })?,
            None => 10 << 30,
        };
        let cache_keep_days = match env("KILN_CACHE_KEEP_DAYS") {
            Some(v) => v
                .parse()
                .map_err(|_| format!("KILN_CACHE_KEEP_DAYS={v}: want a number of days"))?,
            None => f.cache_keep_days.unwrap_or(7),
        };
        if cache_keep_days == 0 {
            return Err("KILN_CACHE_KEEP_DAYS must be at least 1".into());
        }
        let duration = |name: &str, v: String| {
            kiln_pipeline::parse_duration(&v)
                .filter(|ms| *ms >= 1000)
                .map(std::time::Duration::from_millis)
                .ok_or_else(|| {
                    format!("{name}={v}: want a duration of at least 1s, such as 6h or 1d12h")
                })
        };
        let job_timeout = match env("KILN_JOB_TIMEOUT").or(f.job_timeout) {
            Some(v) => duration("KILN_JOB_TIMEOUT", v)?,
            None => std::time::Duration::from_secs(6 * 3600),
        };
        let max_job_timeout = env("KILN_MAX_JOB_TIMEOUT")
            .or(f.max_job_timeout)
            .map(|v| duration("KILN_MAX_JOB_TIMEOUT", v))
            .transpose()?;
        if max_job_timeout.is_some_and(|m| m < job_timeout) {
            return Err("KILN_MAX_JOB_TIMEOUT is shorter than KILN_JOB_TIMEOUT".into());
        }
        let mut database = kiln_store::DbSettings::default();
        match env("KILN_DATABASE_MAX_CONNECTIONS") {
            Some(v) => {
                database.max_connections = v.parse().ok().filter(|n| *n >= 4).ok_or_else(|| {
                    format!("KILN_DATABASE_MAX_CONNECTIONS={v}: want a number, at least 4")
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
        if let Some(v) = env("KILN_DATABASE_STATEMENT_TIMEOUT").or(f.database_statement_timeout) {
            database.statement_timeout = db_timeout("KILN_DATABASE_STATEMENT_TIMEOUT", v)?;
        }
        if let Some(v) = env("KILN_DATABASE_LOCK_TIMEOUT").or(f.database_lock_timeout) {
            database.lock_timeout = db_timeout("KILN_DATABASE_LOCK_TIMEOUT", v)?;
        }
        Ok(Config {
            listen,
            public_url,
            database_url: database_url.into(),
            database,
            admin_token: admin_token.into(),
            storage,
            org,
            git_protocols,
            runner_token: runner_token.map(Into::into),
            forgejo,
            github,
            cache_scope_limit,
            cache_keep_days,
            job_timeout,
            max_job_timeout,
            tls,
        })
    }
}

/// The GitHub App from `KILN_GITHUB_*` and the `[github]` table: all of its
/// ID, private key and webhook secret, or none of them.
fn github_app(
    gf: GitHubFile,
    env: &impl Fn(&str) -> Option<String>,
    git_protocols: &[String],
) -> Result<Option<kiln_forge::GitHubApp>, String> {
    let key_file = env("KILN_GITHUB_PRIVATE_KEY_FILE")
        .map(std::path::PathBuf::from)
        .or(gf.private_key_file);
    let key = match (env("KILN_GITHUB_PRIVATE_KEY").or(gf.private_key), key_file) {
        (Some(_), Some(_)) => {
            return Err(
                "set the GitHub App's private key or its file (KILN_GITHUB_PRIVATE_KEY_FILE), \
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
        env("KILN_GITHUB_APP_ID").or(gf.app_id),
        env("KILN_GITHUB_WEBHOOK_SECRET").or(gf.webhook_secret),
    );
    let (app_id, private_key, webhook_secret) = match (app_id, key, secret) {
        (None, None, None) => return Ok(None),
        (Some(a), Some(k), Some(s)) => (a, k, s),
        _ => {
            return Err(
                "the GitHub App needs all of KILN_GITHUB_APP_ID, KILN_GITHUB_PRIVATE_KEY_FILE \
                 (or KILN_GITHUB_PRIVATE_KEY) and KILN_GITHUB_WEBHOOK_SECRET"
                    .into(),
            );
        }
    };
    if webhook_secret.len() < 20 {
        return Err("the GitHub App's webhook secret must be at least 20 characters".into());
    }
    let url = env("KILN_GITHUB_URL")
        .or(gf.url)
        .unwrap_or_else(|| "https://github.com".into())
        .trim_end_matches('/')
        .to_string();
    let parsed = url::Url::parse(&url).map_err(|e| format!("KILN_GITHUB_URL={url}: {e}"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(format!("KILN_GITHUB_URL={url}: want an http or https URL"));
    }
    if !git_protocols.iter().any(|p| p == parsed.scheme()) {
        return Err(format!(
            "KILN_GITHUB_URL is {url}, but KILN_GIT_PROTOCOLS doesn't allow {:?}: \
             the server couldn't fetch its repositories",
            parsed.scheme()
        ));
    }
    Ok(Some(kiln_forge::GitHubApp {
        app_id,
        client_id: env("KILN_GITHUB_CLIENT_ID")
            .or(gf.client_id)
            .unwrap_or_default(),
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
mod tests {
    use super::*;
    use secrecy::ExposeSecret;

    fn env<'a>(vars: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |k| {
            vars.iter()
                .find(|(n, _)| *n == k)
                .map(|(_, v)| v.to_string())
        }
    }

    const TOKEN: &str = "0123456789abcdef0123456789abcdef";

    #[test]
    fn database_settings_have_defaults_and_take_durations() {
        let base = [("DATABASE_URL", "x"), ("KILN_ADMIN_TOKEN", TOKEN)];
        let c = Config::load(None, env(&base)).unwrap();
        assert_eq!(c.database, kiln_store::DbSettings::default());
        let mut vars = base.to_vec();
        vars.extend_from_slice(&[
            ("KILN_DATABASE_MAX_CONNECTIONS", "40"),
            ("KILN_DATABASE_STATEMENT_TIMEOUT", "2m"),
            ("KILN_DATABASE_LOCK_TIMEOUT", "5s"),
        ]);
        let c = Config::load(None, env(&vars)).unwrap();
        assert_eq!(
            c.database,
            kiln_store::DbSettings {
                max_connections: 40,
                statement_timeout: std::time::Duration::from_secs(120),
                lock_timeout: std::time::Duration::from_secs(5),
            }
        );
        let mut vars = base.to_vec();
        vars.push(("KILN_DATABASE_MAX_CONNECTIONS", "2"));
        assert!(
            Config::load(None, env(&vars)).is_err(),
            "too few connections"
        );
    }

    #[test]
    fn cache_limits_have_defaults_and_take_sizes() {
        let base = [("DATABASE_URL", "x"), ("KILN_ADMIN_TOKEN", TOKEN)];
        let c = Config::load(None, env(&base)).unwrap();
        assert_eq!(c.cache_scope_limit, 10 << 30);
        assert_eq!(c.cache_keep_days, 7);
        let with = |extra: &[(&'static str, &'static str)]| {
            let mut vars = base.to_vec();
            vars.extend_from_slice(extra);
            Config::load(None, env(&vars))
        };
        let c = with(&[
            ("KILN_CACHE_SCOPE_LIMIT", "500M"),
            ("KILN_CACHE_KEEP_DAYS", "3"),
        ])
        .unwrap();
        assert_eq!(c.cache_scope_limit, 500 << 20);
        assert_eq!(c.cache_keep_days, 3);
        assert_eq!(
            with(&[("KILN_CACHE_SCOPE_LIMIT", "4096")])
                .unwrap()
                .cache_scope_limit,
            4096
        );
        for bad in ["G", "-1G", "0", "1.5G", "99999999999T"] {
            assert!(with(&[("KILN_CACHE_SCOPE_LIMIT", bad)]).is_err(), "{bad:?}");
        }
        assert!(with(&[("KILN_CACHE_KEEP_DAYS", "0")]).is_err());
    }

    #[test]
    fn job_timeouts_have_defaults_and_take_durations() {
        let base = [("DATABASE_URL", "x"), ("KILN_ADMIN_TOKEN", TOKEN)];
        let c = Config::load(None, env(&base)).unwrap();
        assert_eq!(c.job_timeout, std::time::Duration::from_secs(6 * 3600));
        assert_eq!(c.max_job_timeout, None);
        let with = |extra: &[(&'static str, &'static str)]| {
            let mut vars = base.to_vec();
            vars.extend_from_slice(extra);
            Config::load(None, env(&vars))
        };
        let c = with(&[("KILN_JOB_TIMEOUT", "1h"), ("KILN_MAX_JOB_TIMEOUT", "2d")]).unwrap();
        assert_eq!(c.job_timeout, std::time::Duration::from_secs(3600));
        assert_eq!(
            c.max_job_timeout,
            Some(std::time::Duration::from_secs(2 * 86400))
        );
        assert!(with(&[("KILN_JOB_TIMEOUT", "60")]).is_err());
        assert!(
            with(&[("KILN_MAX_JOB_TIMEOUT", "1h")]).is_err(),
            "shorter than 6h"
        );
    }

    #[test]
    fn secrets_stay_out_of_debug_output() {
        const RUNNER: &str = "a-runner-token-of-32-characters!!";
        let c = Config::load(
            None,
            env(&[
                ("DATABASE_URL", "postgres://kiln:db-password@db/kiln"),
                ("KILN_ADMIN_TOKEN", TOKEN),
                ("KILN_RUNNER_TOKEN", RUNNER),
            ]),
        )
        .unwrap();
        let debug = format!("{c:?}");
        for secret in [TOKEN, RUNNER, "db-password"] {
            assert!(!debug.contains(secret), "{secret} in {debug}");
        }
    }

    #[test]
    fn defaults_and_environment() {
        let c = Config::load(
            None,
            env(&[
                ("DATABASE_URL", "postgres://db"),
                ("KILN_ADMIN_TOKEN", TOKEN),
            ]),
        )
        .unwrap();
        assert_eq!(c.listen.to_string(), "0.0.0.0:8080");
        assert_eq!(c.public_url, "http://localhost:8080");
        assert_eq!(c.storage, "file:///var/lib/kiln/blobs");
        assert_eq!(c.org, "default");
        assert_eq!(c.git_protocols, ["https"]);
    }

    #[test]
    fn environment_wins_over_the_file() {
        let dir = std::env::temp_dir().join(format!("kiln-config-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("kiln-server.toml");
        std::fs::write(
            &file,
            format!("database_url = \"postgres://file\"\nadmin_token = \"{TOKEN}\"\norg = \"acme\"\npublic_url = \"https://ci.example.com/\"\n"),
        )
        .unwrap();
        let c = Config::load(Some(&file), env(&[("DATABASE_URL", "postgres://env")])).unwrap();
        assert_eq!(c.database_url.expose_secret(), "postgres://env");
        assert_eq!(c.org, "acme");
        assert_eq!(c.public_url, "https://ci.example.com");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn missing_or_weak_secrets_are_errors() {
        let e = Config::load(None, env(&[("KILN_ADMIN_TOKEN", TOKEN)])).unwrap_err();
        assert!(
            e.contains("DATABASE_URL") && e.contains("docker compose"),
            "{e}"
        );
        let e = Config::load(None, env(&[("DATABASE_URL", "postgres://db")])).unwrap_err();
        assert!(e.contains("KILN_ADMIN_TOKEN"), "{e}");
        let e = Config::load(
            None,
            env(&[("DATABASE_URL", "x"), ("KILN_ADMIN_TOKEN", "short")]),
        )
        .unwrap_err();
        assert!(e.contains("32 characters"), "{e}");
        let e = Config::load(
            None,
            env(&[
                ("DATABASE_URL", "x"),
                ("KILN_ADMIN_TOKEN", TOKEN),
                ("KILN_GIT_PROTOCOLS", "https,ext"),
            ]),
        )
        .unwrap_err();
        assert!(e.contains("\"ext\""), "{e}");
        let e = Config::load(
            None,
            env(&[
                ("DATABASE_URL", "x"),
                ("KILN_ADMIN_TOKEN", TOKEN),
                ("KILN_RUNNER_TOKEN", "short"),
            ]),
        )
        .unwrap_err();
        assert!(e.contains("runner token"), "{e}");
    }

    #[test]
    fn github() {
        const SECRET: &str = "a-github-webhook-secret";
        let key = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../kiln-forge/tests/fixtures/github/test-app-key.pem"
        );
        let base = [("DATABASE_URL", "x"), ("KILN_ADMIN_TOKEN", TOKEN)];
        let with = |extra: &[(&'static str, &'static str)]| {
            let mut vars = base.to_vec();
            vars.extend_from_slice(extra);
            Config::load(None, env(&vars))
        };
        assert!(with(&[]).unwrap().github.is_none());
        let c = with(&[
            ("KILN_GITHUB_APP_ID", "123"),
            ("KILN_GITHUB_CLIENT_ID", "Iv1.abc"),
            ("KILN_GITHUB_PRIVATE_KEY_FILE", key),
            ("KILN_GITHUB_WEBHOOK_SECRET", SECRET),
        ])
        .unwrap();
        let g = c.github.unwrap();
        assert_eq!(
            (g.app_id.as_str(), g.client_id.as_str(), g.url.as_str()),
            ("123", "Iv1.abc", "https://github.com")
        );
        assert!(
            g.private_key
                .expose_secret()
                .contains("BEGIN RSA PRIVATE KEY")
        );
        assert!(kiln_forge::GitHub::new(&g).is_ok());
        let debug = format!("{g:?}");
        assert!(
            !debug.contains(SECRET) && !debug.contains("PRIVATE"),
            "secrets stay out of logs: {debug}"
        );
        let e = with(&[("KILN_GITHUB_APP_ID", "123")]).unwrap_err();
        assert!(e.contains("all of"), "{e}");
        let e = with(&[
            ("KILN_GITHUB_APP_ID", "123"),
            ("KILN_GITHUB_PRIVATE_KEY_FILE", "/nonexistent/key.pem"),
            ("KILN_GITHUB_WEBHOOK_SECRET", SECRET),
        ])
        .unwrap_err();
        assert!(e.contains("/nonexistent/key.pem"), "{e}");
        let e = with(&[
            ("KILN_GITHUB_APP_ID", "123"),
            ("KILN_GITHUB_PRIVATE_KEY", "pem"),
            ("KILN_GITHUB_WEBHOOK_SECRET", "short"),
        ])
        .unwrap_err();
        assert!(e.contains("at least 20"), "{e}");
    }

    #[test]
    fn forgejo() {
        const SECRET: &str = "a-webhook-secret-of-32-characters!";
        let base = [("DATABASE_URL", "x"), ("KILN_ADMIN_TOKEN", TOKEN)];
        let with = |extra: &[(&'static str, &'static str)]| {
            let mut vars = base.to_vec();
            vars.extend_from_slice(extra);
            Config::load(None, env(&vars))
        };
        assert!(with(&[]).unwrap().forgejo.is_none());
        let c = with(&[
            ("KILN_FORGEJO_URL", "https://forge.test/"),
            ("KILN_FORGEJO_TOKEN", "tok"),
            ("KILN_FORGEJO_WEBHOOK_SECRET", SECRET),
        ])
        .unwrap();
        let f = c.forgejo.unwrap();
        assert_eq!(f.url, "https://forge.test");
        assert!(
            !format!("{f:?}").contains(SECRET),
            "secrets stay out of logs"
        );
        let e = with(&[("KILN_FORGEJO_URL", "https://forge.test")]).unwrap_err();
        assert!(e.contains("all of"), "{e}");
        let e = with(&[
            ("KILN_FORGEJO_URL", "http://forge.test"),
            ("KILN_FORGEJO_TOKEN", "tok"),
            ("KILN_FORGEJO_WEBHOOK_SECRET", SECRET),
        ])
        .unwrap_err();
        assert!(e.contains("KILN_GIT_PROTOCOLS"), "{e}");
        let e = with(&[
            ("KILN_FORGEJO_URL", "https://forge.test"),
            ("KILN_FORGEJO_TOKEN", "tok"),
            ("KILN_FORGEJO_WEBHOOK_SECRET", "short"),
        ])
        .unwrap_err();
        assert!(e.contains("32 characters"), "{e}");
    }
}
