//! `kiln login` and `kiln logout`: save a server and its admin token in
//! `hosts.yaml` (config.rs), so other commands need neither `--server` nor
//! `KILN_TOKEN`. Those still win when set, so CI doesn't change.

use anyhow::Context as _;
use std::io::{IsTerminal, Read};
use std::process::ExitCode;

use clap::Args;
use secrecy::{ExposeSecret, SecretString};

use crate::Result;
use crate::api::{Api, ServerArgs, env_token};
use crate::config::{Host, Hosts};

/// `kiln login`.
#[derive(Args)]
pub(crate) struct LoginArgs {
    /// The server's URL [default: --server or KILN_SERVER]
    #[arg(value_name = "URL")]
    url: Option<String>,
    /// Read the token from stdin. Without it, the token comes from
    /// KILN_TOKEN, else a prompt
    #[arg(long)]
    with_token: bool,
}

/// Checks a token against the server, then saves both as the current
/// server. The token comes from stdin with `--with-token`, else from
/// `KILN_TOKEN`, else from a prompt on a terminal.
pub(crate) fn login(args: LoginArgs, server: &ServerArgs) -> Result<ExitCode> {
    let url = match args.url.or_else(|| server.server.clone()) {
        Some(u) if !u.is_empty() => u.trim_end_matches('/').to_string(),
        _ => {
            return Err(anyhow::anyhow!(
                "kiln login: which server? For example: kiln login https://ci.example.com"
            ));
        }
    };
    let token: SecretString = if args.with_token {
        let mut t = String::new();
        std::io::stdin().read_to_string(&mut t)?;
        t.into()
    } else if let Some(t) = env_token() {
        t
    } else if std::io::stdin().is_terminal() && std::io::stderr().is_terminal() {
        dialoguer::Password::new()
            .with_prompt(format!("Admin token for {url}"))
            .interact()?
            .into()
    } else {
        return Err(anyhow::anyhow!(
            "kiln login: no token; pipe it in with --with-token, or set KILN_TOKEN"
        ));
    };
    let trimmed = token.expose_secret().trim();
    if trimmed.is_empty() {
        return Err(anyhow::anyhow!("kiln login: the token is empty"));
    }
    let token = SecretString::from(trimmed);

    let mut with_url = server.clone();
    with_url.server = Some(url.clone());
    let mut target = with_url.resolve()?;
    let api = Api::with_token(&target, token.clone())?;
    let info = api.info()?;
    target.org = target.org.or(Some(info.org));

    // Saved for commands run from any directory, so not relative to this one.
    let ca_cert = match target.tls.ca_cert.clone() {
        Some(p) => Some(std::path::absolute(&p).with_context(|| p.display().to_string())?),
        None => None,
    };
    let mut hosts = Hosts::load()?;
    hosts.hosts.insert(
        url.clone(),
        Host {
            token,
            org: target.org.clone(),
            ca_cert,
            insecure_http: target.tls.insecure_http,
        },
    );
    hosts.current = Some(url.clone());
    let path = hosts.save()?;
    eprintln!(
        "logged in to {url} (kiln {}, source {}, org {}); saved in {}",
        info.version,
        info.source,
        target.org.unwrap_or_default(),
        path.display()
    );
    Ok(ExitCode::SUCCESS)
}

/// `kiln logout`.
#[derive(Args)]
pub(crate) struct LogoutArgs {
    /// The server to forget [default: the current one]
    #[arg(value_name = "URL")]
    url: Option<String>,
}

/// Forgets a saved server and its token.
pub(crate) fn logout(args: LogoutArgs) -> Result<ExitCode> {
    let mut hosts = Hosts::load()?;
    let url = match args.url.or_else(|| hosts.current.clone()) {
        Some(u) => u.trim_end_matches('/').to_string(),
        None => return Err(anyhow::anyhow!("kiln logout: not logged in to any server")),
    };
    if hosts.hosts.remove(&url).is_none() {
        let known: Vec<_> = hosts.hosts.keys().map(String::as_str).collect();
        return Err(anyhow::Error::msg(if known.is_empty() {
            format!("kiln logout: not logged in to {url}")
        } else {
            format!(
                "kiln logout: not logged in to {url}; logged in to {}",
                known.join(", ")
            )
        }));
    }
    if hosts.current.as_deref() == Some(&url) {
        hosts.current = None;
    }
    hosts.save()?;
    eprintln!("logged out of {url}");
    Ok(ExitCode::SUCCESS)
}
