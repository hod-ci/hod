//! The `[auth]` table: sign-in providers and the server admins named in
//! config (docs/design/auth.md, section 5).

use secrecy::SecretString;
use serde::Deserialize;

/// Sign-in: the OIDC providers people can sign in with, and who is a server
/// admin by config. GitHub sign-in is on when the GitHub App has a client
/// ID and secret ([`kiln_forge::GitHubApp`]).
#[derive(Debug, Clone, Default)]
pub struct AuthConfig {
    /// The OIDC providers, in the order the login page lists them.
    pub providers: Vec<OidcProvider>,
    /// Server admins, by the provider's issuer and their stable ID there.
    /// Never by login or email, which can change hands.
    pub server_admins: Vec<IdentityRef>,
}

/// An OIDC provider people sign in with.
#[derive(Debug, Clone)]
pub struct OidcProvider {
    /// Shown on the login page and used in `/login/<name>`.
    pub name: String,
    /// The issuer URL, exactly as the provider's discovery document and ID
    /// tokens give it.
    pub issuer: String,
    /// Kiln's client ID at the provider.
    pub client_id: String,
    /// Kiln's client secret at the provider.
    pub client_secret: SecretString,
    /// The scopes asked for: `openid` always comes first.
    pub scopes: Vec<String>,
}

/// A user at a provider: the identity a user is found by.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct IdentityRef {
    /// The OIDC issuer, or the GitHub App's web URL for GitHub.
    pub issuer: String,
    /// The provider's stable ID for the user: OIDC `sub`, GitHub's
    /// numeric user ID.
    pub subject: String,
}

/// A mistake in `[auth]`, said for the person who wrote it.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct AuthConfigError(String);

impl From<String> for AuthConfigError {
    fn from(s: String) -> Self {
        AuthConfigError(s)
    }
}

impl From<&str> for AuthConfigError {
    fn from(s: &str) -> Self {
        AuthConfigError(s.into())
    }
}

/// The file's `[auth]` table.
#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct AuthFile {
    #[serde(default)]
    server_admins: Vec<String>,
    #[serde(default)]
    providers: Vec<ProviderFile>,
}

/// One of the file's `[[auth.providers]]`. No `Debug`: it may hold a
/// secret as a plain string.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProviderFile {
    name: String,
    issuer: String,
    client_id: String,
    client_secret: Option<String>,
    client_secret_file: Option<std::path::PathBuf>,
    scopes: Option<Vec<String>>,
}

/// The name `/login/<name>` uses for GitHub sign-in.
pub const GITHUB_PROVIDER: &str = "github";

/// `[auth]` from the file and `KILN_AUTH_SERVER_ADMINS` (comma-separated),
/// with `github:<id>` admins resolved against the GitHub App's URL.
pub(super) fn auth(
    f: AuthFile,
    env: &impl Fn(&str) -> Option<String>,
    github_url: Option<&str>,
) -> Result<AuthConfig, AuthConfigError> {
    let mut providers: Vec<OidcProvider> = Vec::new();
    for p in f.providers {
        let provider = provider(p)?;
        if providers.iter().any(|q| q.name == provider.name) {
            return Err(format!(
                "auth.providers: two providers are named {:?}",
                provider.name
            )
            .into());
        }
        providers.push(provider);
    }
    let admins = match env("KILN_AUTH_SERVER_ADMINS") {
        Some(v) => v
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect(),
        None => f.server_admins,
    };
    let server_admins = admins
        .iter()
        .map(|a| server_admin(a, &providers, github_url))
        .collect::<Result<_, _>>()?;
    Ok(AuthConfig {
        providers,
        server_admins,
    })
}

fn provider(p: ProviderFile) -> Result<OidcProvider, AuthConfigError> {
    let name = p.name;
    let valid = !name.is_empty()
        && name.len() <= 32
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !name.starts_with('-');
    if !valid {
        return Err(format!(
            "auth.providers: name {name:?}: want lowercase letters, digits and '-', at most 32"
        )
        .into());
    }
    if name == GITHUB_PROVIDER {
        return Err(
            "auth.providers: \"github\" is GitHub sign-in through the GitHub App \
             (KILN_GITHUB_CLIENT_ID and KILN_GITHUB_CLIENT_SECRET): pick another name"
                .into(),
        );
    }
    issuer_url(&name, &p.issuer)?;
    if p.client_id.is_empty() {
        return Err(format!("auth.providers {name:?}: client_id is empty").into());
    }
    let client_secret = match (p.client_secret, p.client_secret_file) {
        (Some(s), None) => s,
        (None, Some(path)) => std::fs::read_to_string(&path)
            .map_err(|e| {
                format!(
                    "auth.providers {name:?}: reading client_secret_file {}: {e}",
                    path.display()
                )
            })?
            .trim()
            .to_string(),
        _ => {
            return Err(format!(
                "auth.providers {name:?}: set one of client_secret_file and client_secret"
            )
            .into());
        }
    };
    if client_secret.is_empty() {
        return Err(format!("auth.providers {name:?}: the client secret is empty").into());
    }
    let mut scopes = vec!["openid".to_string()];
    for s in p
        .scopes
        .unwrap_or_else(|| vec!["profile".into(), "email".into()])
    {
        if s.is_empty() || s.contains(char::is_whitespace) {
            return Err(format!("auth.providers {name:?}: scope {s:?} isn't one word").into());
        }
        if !scopes.contains(&s) {
            scopes.push(s);
        }
    }
    Ok(OidcProvider {
        name,
        issuer: p.issuer,
        client_id: p.client_id,
        client_secret: client_secret.into(),
        scopes,
    })
}

/// An issuer must be https, except on the machine itself (tests, a local
/// identity provider), and have no query or fragment (OIDC Discovery,
/// section 2).
fn issuer_url(name: &str, issuer: &str) -> Result<(), AuthConfigError> {
    let u = url::Url::parse(issuer)
        .map_err(|e| AuthConfigError(format!("auth.providers {name:?}: issuer {issuer:?}: {e}")))?;
    let loopback = match u.host() {
        Some(url::Host::Domain(d)) => d == "localhost",
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    };
    let ok_scheme = u.scheme() == "https" || (u.scheme() == "http" && loopback);
    if !ok_scheme || u.query().is_some() || u.fragment().is_some() || u.host().is_none() {
        return Err(format!(
            "auth.providers {name:?}: issuer {issuer:?}: want an https URL with no query or \
             fragment (http only for localhost)"
        )
        .into());
    }
    Ok(())
}

/// `github:<numeric id>`, or `<provider name>:<subject>` for a configured
/// OIDC provider.
fn server_admin(
    s: &str,
    providers: &[OidcProvider],
    github_url: Option<&str>,
) -> Result<IdentityRef, AuthConfigError> {
    let bad = |why: &str| AuthConfigError(format!("auth.server_admins {s:?}: {why}"));
    let (who, subject) = s
        .split_once(':')
        .ok_or_else(|| bad("want github:<user ID> or <provider>:<subject>"))?;
    if subject.is_empty() {
        return Err(bad("the ID is empty"));
    }
    if who == GITHUB_PROVIDER {
        let url = github_url.ok_or_else(|| bad("GitHub sign-in isn't set up"))?;
        if !subject.bytes().all(|b| b.is_ascii_digit()) {
            return Err(bad(
                "want GitHub's numeric user ID (https://api.github.com/users/<login> shows it), \
                 not a login",
            ));
        }
        return Ok(IdentityRef {
            issuer: url.to_string(),
            subject: subject.to_string(),
        });
    }
    let p = providers
        .iter()
        .find(|p| p.name == who)
        .ok_or_else(|| bad(&format!("no provider named {who:?} in auth.providers")))?;
    Ok(IdentityRef {
        issuer: p.issuer.clone(),
        subject: subject.to_string(),
    })
}
