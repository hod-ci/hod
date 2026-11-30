//! A Kiln server's REST API from the CLI (design/rest-api.md): which
//! server to talk to (`--server`, or `KILN_SERVER`), its admin
//! token (`KILN_TOKEN`; never a flag, so it doesn't show up in `ps`), and
//! the HTTP client.

use std::time::Duration;

use clap::Args;
use kiln_api::{PREFIX, Problem, ServerInfo};
use reqwest::blocking::{Client, RequestBuilder, Response};
use secrecy::{ExposeSecret, SecretString};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use crate::Result;

/// Where the server is, and which org to use: the server options, on every
/// command that talks to a server ([`WithServer`], [`ServerGroup`]) and on
/// no other.
#[derive(Args, Clone, Default)]
pub(crate) struct ServerArgs {
    /// Kiln server URL
    #[arg(
        long,
        env = "KILN_SERVER",
        global = true,
        value_name = "URL",
        help_heading = "Server options"
    )]
    pub(crate) server: Option<String>,
    /// Org [default: the server's org]
    #[arg(long, env = "KILN_ORG", global = true, help_heading = "Server options")]
    pub(crate) org: Option<String>,
    #[command(flatten)]
    pub(crate) tls: kiln_api::TlsArgs,
}

/// A command that talks to a server: its own arguments and the server
/// options. Commands that never talk to one don't take them.
#[derive(Args)]
pub(crate) struct WithServer<T: Args> {
    #[command(flatten)]
    pub(crate) args: T,
    #[command(flatten)]
    pub(crate) server: ServerArgs,
}

/// A group of commands that talk to a server. The server options are
/// global within the group, so they can follow any of its subcommands.
#[derive(Args)]
pub(crate) struct ServerGroup<S: clap::Subcommand> {
    #[command(subcommand)]
    pub(crate) cmd: S,
    #[command(flatten)]
    pub(crate) server: ServerArgs,
}

impl ServerArgs {
    /// The server options from their environment variables alone, for code
    /// that runs without them on its command line: shell completion, and
    /// the commands that compile a pipeline.
    pub(crate) fn from_env() -> Result<Self> {
        use clap::FromArgMatches as _;
        let cmd = Self::augment_args(clap::Command::new("kiln").no_binary_name(true));
        let matches = cmd.try_get_matches_from(std::iter::empty::<&str>())?;
        Ok(Self::from_arg_matches(&matches)?)
    }

    /// [`ServerArgs::resolve`], for commands that don't use the admin
    /// token (`kiln runner start`, `kiln github setup`).
    pub(crate) fn resolve_without_token(&self) -> Result<Server> {
        self.resolve_with(false)
    }

    /// The server, its token, org and TLS settings: the flags and
    /// environment first, then what `kiln login` saved for that server. A
    /// broken `hosts.yaml` is an error, unless the server and token are
    /// given, as in CI: then it is skipped with a warning.
    pub(crate) fn resolve(&self) -> Result<Server> {
        self.resolve_with(true)
    }

    fn resolve_with(&self, uses_token: bool) -> Result<Server> {
        let server = self.server.as_deref().filter(|s| !s.is_empty());
        let env_token = env_token();
        let hosts = match crate::config::Hosts::load() {
            Ok(h) => h,
            // With the server and token given, as in CI and on runners, the
            // saved servers aren't needed: a broken file doesn't stop them.
            Err(e) if server.is_some() && (env_token.is_some() || !uses_token) => {
                eprintln!("warning: ignoring saved servers: {e}");
                crate::config::Hosts::default()
            }
            Err(e) => return Err(e),
        };
        let (url, from) = match server {
            Some(s) => (
                s.trim_end_matches('/').to_string(),
                "--server or KILN_SERVER",
            ),
            None => match &hosts.current {
                Some(c) => (c.clone(), "kiln login"),
                None => {
                    return Err(anyhow::anyhow!(
                        "no server: run `kiln login <url>`, or pass --server or set KILN_SERVER"
                    ));
                }
            },
        };
        let host = hosts.hosts.get(&url).cloned().unwrap_or_default();
        let org = self
            .org
            .clone()
            .filter(|o| !o.is_empty())
            .or(host.org.clone());
        let token = match env_token {
            Some(t) => Some(t),
            None => host.token_for(org.as_deref()).map(|(t, saved)| {
                if uses_token
                    && let (Some(o), Some(saved)) = (&org, saved)
                    && let Some(w) = expiry_warning(&url, o, saved, OffsetDateTime::now_utc())
                {
                    eprintln!("{w}");
                }
                t
            }),
        }
        .filter(|t| !t.expose_secret().is_empty());
        Ok(Server {
            org,
            tls: kiln_api::TlsArgs {
                ca_cert: self.tls.ca_cert.clone().or(host.ca_cert),
                insecure_http: self.tls.insecure_http || host.insecure_http,
            },
            url,
            token,
            from,
        })
    }
}

/// A warning for a saved token that expires within three days, or has.
fn expiry_warning(
    url: &str,
    org: &str,
    saved: &crate::config::OrgToken,
    now: OffsetDateTime,
) -> Option<String> {
    let at = OffsetDateTime::parse(saved.expires_at.as_deref()?, &Rfc3339).ok()?;
    let again = format!("run `kiln login {url} --org {org}`");
    if at <= now {
        Some(format!(
            "warning: your token for org {org} on {url} has expired: {again}"
        ))
    } else if at - now < time::Duration::days(3) {
        Some(format!(
            "warning: your token for org {org} on {url} expires in {}: {again}",
            crate::output::duration(at - now)
        ))
    } else {
        None
    }
}

/// The admin token in `KILN_TOKEN`, if set and not empty. It is read from
/// the environment only, never a flag, so it doesn't show up in `ps`.
pub(crate) fn env_token() -> Option<SecretString> {
    std::env::var("KILN_TOKEN")
        .ok()
        .filter(|t| !t.is_empty())
        .map(SecretString::from)
}

/// A server to talk to, resolved by [`ServerArgs::resolve`].
pub(crate) struct Server {
    /// Its URL, without a trailing slash.
    pub(crate) url: String,
    /// The admin token: `KILN_TOKEN`, else the one `kiln login` saved.
    pub(crate) token: Option<SecretString>,
    /// The org: `--org`, else the one `kiln login` saved.
    pub(crate) org: Option<String>,
    pub(crate) tls: kiln_api::TlsArgs,
    /// Where the URL came from, for errors.
    from: &'static str,
}

/// A client for the server's REST API.
#[derive(Clone)]
pub(crate) struct Api {
    http: Client,
    /// For log streams: no overall timeout.
    streams: Client,
    base: String,
    token: SecretString,
    org: Option<String>,
    /// Where the server's URL came from, for errors.
    from: &'static str,
}

impl Server {
    /// An HTTP client for this server's public routes, which need no token,
    /// with its TLS settings and `timeout` for a whole request.
    pub(crate) fn public_client(&self, timeout: Duration) -> Result<Client> {
        self.tls
            .check_url(&self.url)
            .map_err(|e| anyhow::anyhow!("{e} (the server came from {})", self.from))?;
        let tls = self.tls.client_config().map_err(anyhow::Error::msg)?;
        Ok(kiln_tls::blocking_http(Some(tls))?
            .connect_timeout(Duration::from_secs(10))
            .timeout(timeout)
            .build()?)
    }
}

impl Api {
    /// A client for the server the flags, the environment or `kiln login`
    /// name, with its token.
    pub(crate) fn new(args: &ServerArgs) -> Result<Api> {
        let server = args.resolve()?;
        let token = server
            .token
            .clone()
            .ok_or_else(|| {
                let org = server
                    .org
                    .as_ref()
                    .map(|o| format!(" --org {o}"))
                    .unwrap_or_default();
                let which = server
                    .org
                    .as_ref()
                    .map(|o| format!(" (org {o})"))
                    .unwrap_or_default();
                format!(
                    "not logged in to {}{which}: run `kiln login {}{org}`, or set KILN_TOKEN",
                    server.url, server.url
                )
            })
            .map_err(anyhow::Error::msg)?;
        Api::with_token(&server, token)
    }

    /// A client for `server` with `token`.
    pub(crate) fn with_token(server: &Server, token: SecretString) -> Result<Api> {
        server
            .tls
            .check_url(&server.url)
            .map_err(|e| anyhow::anyhow!("{e} (the server came from {})", server.from))?;
        let tls = server.tls.client_config().map_err(anyhow::Error::msg)?;
        let builder =
            || -> Result<reqwest::blocking::ClientBuilder> {
                Ok(kiln_tls::blocking_http(Some(tls.clone()))?
                    .connect_timeout(Duration::from_secs(10)))
            };
        // Triggering fetches the repository, which can take a while.
        let http = builder()?.timeout(Duration::from_secs(120)).build()?;
        // A stream lasts as long as its job. A blocking response applies
        // the timeout to each read of its body, and the server sends a
        // comment every 15 s, so only a dead connection times out.
        let streams = builder()?.timeout(Duration::from_secs(60)).build()?;
        Ok(Api {
            http,
            streams,
            base: format!("{}{PREFIX}", server.url),
            token,
            org: server.org.clone(),
            from: server.from,
        })
    }

    /// The server's URL, without the API's prefix.
    pub(crate) fn server_url(&self) -> &str {
        self.base.strip_suffix(PREFIX).unwrap_or(&self.base)
    }

    /// The org: `--org` or the saved one, else the server's.
    pub(crate) fn org(&self) -> Result<String> {
        match &self.org {
            Some(o) => Ok(o.clone()),
            None => Ok(self.info()?.org),
        }
    }

    /// What the server is; also checks the token.
    pub(crate) fn info(&self) -> Result<ServerInfo> {
        self.send(self.get("/server"))
    }

    pub(crate) fn get(&self, path: &str) -> RequestBuilder {
        self.http
            .get(format!("{}{path}", self.base))
            .bearer_auth(self.token.expose_secret())
    }

    /// A Server-Sent Events request.
    pub(crate) fn stream(&self, path: &str) -> RequestBuilder {
        self.streams
            .get(format!("{}{path}", self.base))
            .bearer_auth(self.token.expose_secret())
            .header("accept", "text/event-stream")
    }

    pub(crate) fn post(&self, path: &str) -> RequestBuilder {
        self.http
            .post(format!("{}{path}", self.base))
            .bearer_auth(self.token.expose_secret())
    }

    pub(crate) fn delete(&self, path: &str) -> RequestBuilder {
        self.http
            .delete(format!("{}{path}", self.base))
            .bearer_auth(self.token.expose_secret())
    }

    pub(crate) fn put(&self, path: &str) -> RequestBuilder {
        self.http
            .put(format!("{}{path}", self.base))
            .bearer_auth(self.token.expose_secret())
    }

    pub(crate) fn patch(&self, path: &str) -> RequestBuilder {
        self.http
            .patch(format!("{}{path}", self.base))
            .bearer_auth(self.token.expose_secret())
    }

    /// Sends a request and reads a JSON response, or the server's problem
    /// details as the error.
    pub(crate) fn send<T: serde::de::DeserializeOwned>(&self, req: RequestBuilder) -> Result<T> {
        let resp = self.request(req)?;
        Ok(resp.json()?)
    }

    /// Sends a request; a failed response becomes an error that says how to
    /// fix it.
    pub(crate) fn request(&self, req: RequestBuilder) -> Result<Response> {
        let resp = req
            .send()
            .map_err(|e| {
                let server = self.base.strip_suffix(PREFIX).unwrap_or(&self.base);
                let mut msg = format!("{server}: {e}");
                if e.is_connect() || e.is_timeout() {
                    msg.push_str(&format!(
                        "\n  is the server running? (this server came from {})",
                        self.from
                    ));
                }
                msg
            })
            .map_err(anyhow::Error::msg)?;
        if resp.status().is_success() {
            return Ok(resp);
        }
        let status = resp.status();
        let mut msg = error(resp);
        if matches!(status.as_u16(), 401 | 403) {
            let server = self.base.strip_suffix(PREFIX).unwrap_or(&self.base);
            msg.push_str(&format!("\n  run `kiln login {server}`, or set KILN_TOKEN"));
        }
        Err(anyhow::Error::msg(msg))
    }
}

/// A failed response as a message: the problem's detail when the server sent
/// one.
pub(crate) fn error(resp: Response) -> String {
    let status = resp.status();
    let text = resp.text().unwrap_or_default();
    match serde_json::from_str::<Problem>(&text) {
        Ok(p) => format!("{} ({}): {}", p.title, p.status, p.detail),
        Err(_) => format!("{status}: {}", text.trim()),
    }
}
