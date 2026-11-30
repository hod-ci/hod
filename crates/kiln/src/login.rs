//! `kiln login` and `kiln logout` (design/auth.md, section 6): save a
//! server and a token for it in `hosts.yaml` (config.rs), so other commands
//! need neither `--server` nor `KILN_TOKEN`. Those still win when set, so CI
//! doesn't change.
//!
//! By default `kiln login` gets a personal `kiln_pat_` token through the
//! browser, as RFC 8252 has native apps do: it listens on 127.0.0.1 on a
//! port of its own, opens the server's `/cli-login` page with a PKCE
//! challenge, and the user approves the token there. The server sends the
//! browser back to the loopback address with a one-time code, which the CLI
//! trades, with its verifier, for the token. There is no device flow
//! (research: device-code phishing). `--with-token` takes a token on stdin
//! instead, for machines without a browser.

use anyhow::Context as _;
use std::io::{IsTerminal, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use clap::{Args, ValueEnum};
use kiln_api::{CreatedToken, ExchangeCliCode, PREFIX, PersonalToken, TokenRole};
use secrecy::{ExposeSecret, SecretString};
use sha2::{Digest, Sha256};
use time::format_description::well_known::Rfc3339;

use crate::Result;
use crate::api::{Api, Server, ServerArgs, env_token};
use crate::config::{Host, Hosts, OrgToken};

/// How long `kiln login` waits for the browser.
const WAIT: Duration = Duration::from_secs(5 * 60);

/// The most a token may do, for `--role`.
#[derive(Clone, Copy, Debug, ValueEnum)]
pub(crate) enum Cap {
    /// Read runs, logs and files
    Read,
    /// Also trigger, cancel and rerun runs
    Run,
    /// Also change project settings, secrets and schedules
    Manage,
    /// Also the org's secrets, runners, members and settings
    Owner,
}

impl From<Cap> for TokenRole {
    fn from(c: Cap) -> TokenRole {
        match c {
            Cap::Read => TokenRole::Read,
            Cap::Run => TokenRole::Run,
            Cap::Manage => TokenRole::Manage,
            Cap::Owner => TokenRole::Owner,
        }
    }
}

/// What to ask the browser for: a token's cap, lifetime and name.
#[derive(Args, Clone)]
pub(crate) struct AskArgs {
    /// The most the token may do [default: the most your org role allows]
    #[arg(long, value_enum)]
    pub(crate) role: Option<Cap>,
    /// How many days it lasts [default: 30, at most what the org allows]
    #[arg(long, value_name = "DAYS")]
    pub(crate) days: Option<u32>,
    /// Print the address to open instead of opening a browser
    #[arg(long)]
    pub(crate) no_open: bool,
}

/// `kiln login`.
#[derive(Args)]
pub(crate) struct LoginArgs {
    /// The server's URL [default: --server or KILN_SERVER]
    #[arg(value_name = "URL")]
    url: Option<String>,
    /// Read a token from stdin instead of getting one through the browser:
    /// a personal token (kiln_pat_) or the admin token
    #[arg(long)]
    with_token: bool,
    /// Get a token through the browser even without a terminal
    #[arg(long, conflicts_with = "with_token")]
    web: bool,
    #[command(flatten)]
    ask: AskArgs,
}

/// Saves a token for a server as the current server: one got through the
/// browser, else one from stdin (`--with-token`) or `KILN_TOKEN`.
pub(crate) fn login(args: LoginArgs, server: &ServerArgs) -> Result<ExitCode> {
    let url = match args.url.or_else(|| server.server.clone()) {
        Some(u) if !u.is_empty() => u.trim_end_matches('/').to_string(),
        _ => {
            return Err(anyhow::anyhow!(
                "kiln login: which server? For example: kiln login https://ci.example.com"
            ));
        }
    };
    let mut with_url = server.clone();
    with_url.server = Some(url.clone());
    let target = with_url.resolve_without_token()?;

    let given: Option<SecretString> = if args.with_token {
        let mut t = String::new();
        std::io::stdin().read_to_string(&mut t)?;
        Some(t.into())
    } else if args.web {
        None
    } else if let Some(t) = env_token() {
        Some(t)
    } else if std::io::stderr().is_terminal() {
        None
    } else {
        return Err(anyhow::anyhow!(
            "kiln login: no terminal for the browser; pipe a token in with --with-token, set KILN_TOKEN, or pass --web"
        ));
    };

    let path = match given {
        Some(token) => login_with_token(&url, &target, token)?,
        None => {
            let made = browser_token(&target, &args.ask, "kiln on")?;
            let info = made.info;
            let path = save(&url, &target, |h| {
                h.orgs.insert(
                    info.org.clone(),
                    OrgToken {
                        token: made.token.into(),
                        id: Some(info.id.clone()),
                        expires_at: info.expires_at.format(&Rfc3339).ok(),
                    },
                );
                h.org = Some(info.org.clone());
            })?;
            eprintln!(
                "logged in to {url} as {} in org {}, with a {} token that expires {}",
                info.user_name,
                info.org,
                info.role.as_str(),
                info.expires_at.date(),
            );
            path
        }
    };
    eprintln!("saved in {}", path.display());
    Ok(ExitCode::SUCCESS)
}

/// Checks a token from stdin or `KILN_TOKEN` and saves it: a personal
/// token for its org, any other (the admin token) for every org.
fn login_with_token(url: &str, target: &Server, token: SecretString) -> Result<std::path::PathBuf> {
    let trimmed = token.expose_secret().trim();
    if trimmed.is_empty() {
        return Err(anyhow::anyhow!("kiln login: the token is empty"));
    }
    let token = SecretString::from(trimmed);
    let api = Api::with_token(target, token.clone())?;
    if token
        .expose_secret()
        .starts_with(kiln_api::PERSONAL_TOKEN_PREFIX)
    {
        let t: PersonalToken = api.send(api.get("/tokens/current"))?;
        let path = save(url, target, |h| {
            h.orgs.insert(
                t.org.clone(),
                OrgToken {
                    token,
                    id: Some(t.id.clone()),
                    expires_at: t.expires_at.format(&Rfc3339).ok(),
                },
            );
            h.org = Some(t.org.clone());
        })?;
        eprintln!(
            "logged in to {url} as {} in org {}, with a {} token",
            t.user_name,
            t.org,
            t.role.as_str()
        );
        return Ok(path);
    }
    let info = api.info()?;
    let org = target.org.clone().unwrap_or(info.org);
    let path = save(url, target, |h| {
        h.token = Some(token);
        h.org = Some(org.clone());
    })?;
    eprintln!(
        "logged in to {url} (kiln {}, source {}, org {org})",
        info.version, info.source
    );
    Ok(path)
}

/// Updates the saved entry for `url` and makes it the current server.
fn save(url: &str, target: &Server, update: impl FnOnce(&mut Host)) -> Result<std::path::PathBuf> {
    // Saved for commands run from any directory, so not relative to this one.
    let ca_cert = match target.tls.ca_cert.clone() {
        Some(p) => Some(std::path::absolute(&p).with_context(|| p.display().to_string())?),
        None => None,
    };
    let mut hosts = Hosts::load()?;
    let host = hosts.hosts.entry(url.to_string()).or_default();
    host.ca_cert = ca_cert.or(host.ca_cert.take());
    host.insecure_http = target.tls.insecure_http;
    update(host);
    hosts.current = Some(url.to_string());
    hosts.save()
}

/// 32 random bytes, base64url.
fn random() -> Result<String> {
    let mut b = [0u8; 32];
    getrandom::fill(&mut b).map_err(|e| anyhow::anyhow!("no randomness: {e}"))?;
    Ok(URL_SAFE_NO_PAD.encode(b))
}

/// This machine's name, for the token's name.
fn hostname() -> String {
    std::env::var("HOSTNAME")
        .ok()
        .or_else(|| std::fs::read_to_string("/proc/sys/kernel/hostname").ok())
        .or_else(|| std::fs::read_to_string("/etc/hostname").ok())
        .map(|h| h.trim().to_string())
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| "this machine".into())
}

/// Gets a new personal token through the browser: the user approves it on
/// the server's `/cli-login` page, which sends the browser back here with a
/// code to trade for it. `what` starts the token's name, before this
/// machine's name.
pub(crate) fn browser_token(server: &Server, ask: &AskArgs, what: &str) -> Result<CreatedToken> {
    browser_token_named(server, ask, &format!("{what} {}", hostname()))
}

/// [`browser_token`], for a token named `name`.
pub(crate) fn browser_token_named(
    server: &Server,
    ask: &AskArgs,
    name: &str,
) -> Result<CreatedToken> {
    let listener = TcpListener::bind("127.0.0.1:0").context("listening on 127.0.0.1")?;
    let port = listener.local_addr()?.port();
    let state = random()?;
    let verifier = random()?;
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let mut page = url::Url::parse(&format!("{}/cli-login", server.url))
        .with_context(|| server.url.clone())?;
    {
        let mut q = page.query_pairs_mut();
        q.append_pair("port", &port.to_string())
            .append_pair("state", &state)
            .append_pair("code_challenge", &challenge)
            .append_pair("name", name);
        if let Some(org) = &server.org {
            q.append_pair("org", org);
        }
        if let Some(r) = ask.role {
            q.append_pair("role", TokenRole::from(r).as_str());
        }
        if let Some(d) = ask.days {
            q.append_pair("days", &d.to_string());
        }
    }
    if ask.no_open || crate::ui::open(page.as_str()).is_err() {
        eprintln!("Open this address in a browser to approve the token:\n  {page}");
    } else {
        eprintln!("Approve the token in your browser. If it didn't open, go to:\n  {page}");
    }
    let code = wait_for_code(&listener, &state, WAIT)?;
    let http = server.public_client(Duration::from_secs(30))?;
    let resp = http
        .post(format!("{}{PREFIX}/tokens/exchange", server.url))
        .json(&ExchangeCliCode {
            code,
            code_verifier: verifier,
        })
        .send()
        .with_context(|| server.url.clone())?;
    if !resp.status().is_success() {
        return Err(anyhow::Error::msg(crate::api::error(resp)));
    }
    Ok(resp.json()?)
}

/// Waits up to `wait` for the browser to come back with the code: a
/// `GET /callback?code=…&state=…` whose state is ours. Other requests get
/// a 404 and are ignored; `error=…` means the user said no.
fn wait_for_code(listener: &TcpListener, state: &str, wait: Duration) -> Result<String> {
    listener.set_nonblocking(true)?;
    let deadline = Instant::now() + wait;
    loop {
        match listener.accept() {
            Ok((stream, _)) => {
                if let Some(result) = callback(stream, state) {
                    return result;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                if Instant::now() > deadline {
                    return Err(anyhow::anyhow!(
                        "kiln login: no answer from the browser in {} minutes; run it again",
                        wait.as_secs() / 60
                    ));
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(e) => return Err(e.into()),
        }
    }
}

/// Answers one request to the loopback address: the code if it is the
/// callback with our state, an error if it says the user refused, `None`
/// for anything else.
fn callback(mut stream: TcpStream, state: &str) -> Option<Result<String>> {
    stream.set_nonblocking(false).ok()?;
    stream.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    let mut buf = Vec::new();
    let mut chunk = [0u8; 1024];
    while !buf.windows(4).any(|w| w == b"\r\n\r\n") && buf.len() < 16 * 1024 {
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
    let head = String::from_utf8_lossy(&buf);
    let target = head
        .lines()
        .next()
        .and_then(|l| l.strip_prefix("GET "))
        .and_then(|l| l.split(' ').next())
        .unwrap_or_default();
    let url = url::Url::parse(&format!("http://127.0.0.1{target}")).ok();
    let q = |name: &str| {
        url.as_ref()?
            .query_pairs()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.into_owned())
    };
    let ours = url.as_ref().is_some_and(|u| u.path() == "/callback")
        && q("state").as_deref() == Some(state);
    if !ours {
        let _ = respond(&mut stream, "404 Not Found", "Not found.");
        return None;
    }
    if let Some(e) = q("error") {
        let _ = respond(
            &mut stream,
            "200 OK",
            "The token was not approved. You can close this tab.",
        );
        return Some(Err(anyhow::anyhow!(
            "kiln login: the token was not approved in the browser ({e})"
        )));
    }
    let Some(code) = q("code") else {
        let _ = respond(&mut stream, "400 Bad Request", "No code in the address.");
        return None;
    };
    let _ = respond(
        &mut stream,
        "200 OK",
        "Kiln: approved. You can close this tab and go back to the terminal.",
    );
    Some(Ok(code))
}

fn respond(stream: &mut TcpStream, status: &str, text: &str) -> std::io::Result<()> {
    let body = format!(
        "<!doctype html><meta charset=utf-8><title>Kiln</title>\
         <body style=\"font-family:system-ui;margin:4rem\"><p>{text}</p>"
    );
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n\
         Cache-Control: no-store\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

/// `kiln logout`.
#[derive(Args)]
pub(crate) struct LogoutArgs {
    /// The server to forget [default: the current one]
    #[arg(value_name = "URL")]
    url: Option<String>,
}

/// Forgets a saved server and its tokens, revoking its personal tokens on
/// the server when it can.
pub(crate) fn logout(args: LogoutArgs) -> Result<ExitCode> {
    let mut hosts = Hosts::load()?;
    let url = match args.url.or_else(|| hosts.current.clone()) {
        Some(u) => u.trim_end_matches('/').to_string(),
        None => return Err(anyhow::anyhow!("kiln logout: not logged in to any server")),
    };
    let Some(host) = hosts.hosts.remove(&url) else {
        let known: Vec<_> = hosts.hosts.keys().map(String::as_str).collect();
        return Err(anyhow::Error::msg(if known.is_empty() {
            format!("kiln logout: not logged in to {url}")
        } else {
            format!(
                "kiln logout: not logged in to {url}; logged in to {}",
                known.join(", ")
            )
        }));
    };
    for (org, t) in &host.orgs {
        if let Err(e) = revoke(&url, &host, org, t) {
            eprintln!("warning: couldn't revoke the token for org {org} on {url}: {e}");
        }
    }
    if hosts.current.as_deref() == Some(&url) {
        hosts.current = None;
    }
    hosts.save()?;
    eprintln!("logged out of {url}");
    Ok(ExitCode::SUCCESS)
}

/// Revokes a saved personal token with itself.
fn revoke(url: &str, host: &Host, org: &str, t: &OrgToken) -> Result<()> {
    let Some(id) = &t.id else {
        return Ok(());
    };
    let args = ServerArgs {
        server: Some(url.to_string()),
        org: Some(org.to_string()),
        tls: kiln_api::TlsArgs {
            ca_cert: host.ca_cert.clone(),
            insecure_http: host.insecure_http,
        },
    };
    let server = args.resolve_without_token()?;
    let api = Api::with_token(&server, t.token.clone())?;
    api.request(api.delete(&format!("/orgs/{org}/tokens/{id}")))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Sends `request` to a loopback listener and returns what the callback
    /// made of it, and the response.
    fn answer(request: &str) -> (Option<Result<String>>, String) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let request = request.to_string();
        let client = std::thread::spawn(move || {
            let mut s = TcpStream::connect(addr).unwrap();
            s.write_all(request.as_bytes()).unwrap();
            let mut out = String::new();
            s.read_to_string(&mut out).unwrap();
            out
        });
        let (stream, _) = listener.accept().unwrap();
        let got = callback(stream, "st");
        (got, client.join().unwrap())
    }

    #[test]
    fn the_callback_needs_our_state() {
        let (got, resp) =
            answer("GET /callback?code=kiln_cli_1&state=st HTTP/1.1\r\nHost: x\r\n\r\n");
        assert_eq!(got.unwrap().unwrap(), "kiln_cli_1");
        assert!(resp.starts_with("HTTP/1.1 200 OK"), "{resp}");
        let (got, resp) = answer("GET /callback?code=kiln_cli_1&state=other HTTP/1.1\r\n\r\n");
        assert!(got.is_none());
        assert!(resp.starts_with("HTTP/1.1 404"), "{resp}");
        let (got, _) = answer("GET /favicon.ico HTTP/1.1\r\n\r\n");
        assert!(got.is_none());
        let (got, _) = answer("GET /callback?error=denied&state=st HTTP/1.1\r\n\r\n");
        assert!(got.unwrap().is_err());
    }
}
