//! `hod github setup`: registers a GitHub App for a Hod server with
//! GitHub's manifest flow, from the admin's machine (ADR-0015,
//! design/forges.md section 8).
//!
//! It listens on 127.0.0.1, opens the browser on a page that posts the
//! App's manifest to GitHub, and waits for GitHub to redirect back with a
//! code. It exchanges the code for the App's ID, private key and webhook
//! secret, writes them to files only the admin can read, and prints the
//! server's config and the link that installs the App.

use anyhow::Context as _;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

use clap::{Args, Subcommand};
use serde::Deserialize;

use crate::Result;

/// `hod github`.
#[derive(Subcommand)]
pub(crate) enum GithubCmd {
    /// Register a GitHub App for a Hod server (GitHub's manifest flow) and
    /// write its credentials for the server's config. --server is the
    /// server's public URL, which GitHub sends webhooks to
    Setup(SetupArgs),
}

/// `hod github setup`.
#[derive(Args)]
pub(crate) struct SetupArgs {
    /// The Hod server's public URL, which GitHub sends webhooks to
    /// (HOD_PUBLIC_URL): the global `--server`.
    #[arg(skip)]
    server: String,
    /// The server's org: the global `--org`, what `hod login` saved, or
    /// the server's own. Webhooks go to
    /// <server>/api/v1/orgs/<org>/webhooks/github.
    #[arg(skip)]
    org: String,
    /// Register the App under this GitHub organization [default: your
    /// personal account]
    #[arg(long, value_name = "ORG")]
    github_org: Option<String>,
    /// The App's name, unique on GitHub (you can change it before creating
    /// the App) [default: Hod and the server's host]
    #[arg(long)]
    name: Option<String>,
    /// Send webhooks here instead of to the server, such as a relay that
    /// forwards them to a server GitHub can't reach
    #[arg(long, value_name = "URL")]
    webhook_url: Option<String>,
    /// GitHub's URL (a GitHub Enterprise Server's, untested)
    #[arg(long, default_value = "https://github.com")]
    github_url: String,
    /// GitHub's API URL [default: from --github-url]
    #[arg(long, hide = true)]
    github_api_url: Option<String>,
    /// Where to write github-app.pem and github-app.env
    #[arg(long, value_name = "DIR", default_value = ".")]
    out: PathBuf,
    /// Don't open a browser; print the URL to open instead
    #[arg(long)]
    no_browser: bool,
}

/// Runs `hod github`.
pub(crate) fn run(
    cmd: GithubCmd,
    server: &crate::api::ServerArgs,
) -> Result<std::process::ExitCode> {
    match cmd {
        GithubCmd::Setup(mut args) => {
            // The webhook URL names the org: `--org`, `HOD_ORG` or what
            // `hod login` saved, else the server's, which needs the token.
            // Never a guess: a wrong org's URL answers every delivery 404.
            let resolved = server.resolve_without_token()?;
            args.org = match (&resolved.org, &resolved.token) {
                (Some(org), _) => org.clone(),
                (None, Some(token)) => {
                    crate::api::Api::with_token(&resolved, token.clone())?
                        .info()?
                        .org
                }
                (None, None) => {
                    return Err(anyhow::anyhow!(
                        "which org do the webhooks go to? Pass --org (the server's HOD_ORG), or run `hod login {}` first",
                        resolved.url
                    ));
                }
            };
            args.server = resolved.url;
            let no_browser = args.no_browser;
            setup(&args, |url| {
                eprintln!("Open {url} to create the GitHub App.");
                if !no_browser {
                    open_browser(url);
                }
            })?;
            Ok(std::process::ExitCode::SUCCESS)
        }
    }
}

/// The App's settings, as GitHub's manifest format has them.
fn manifest(args: &SetupArgs, redirect: &str) -> Result<serde_json::Value> {
    let server = args.server.trim_end_matches('/');
    let parsed = url::Url::parse(server).with_context(|| format!("--server {server}"))?;
    let webhook = match &args.webhook_url {
        Some(u) => u.clone(),
        None => format!("{server}/api/v1/orgs/{}/webhooks/github", args.org),
    };
    let name = args.name.clone().unwrap_or_else(|| {
        // GitHub allows 34 characters.
        let n = format!("Hod {}", parsed.host_str().unwrap_or("server"));
        n.chars().take(34).collect()
    });
    Ok(serde_json::json!({
        "name": name,
        "url": server,
        "description": "Hod CI: builds pushes and pull requests and reports them as check runs.",
        "public": false,
        "hook_attributes": {"url": webhook, "active": true},
        "redirect_url": redirect,
        // After an install, and after repositories are added or removed,
        // GitHub sends people back to the org page's "Add repository"
        // (design/connect-repository.md, section 5).
        "setup_url": format!("{server}/{}?add=github", args.org),
        "setup_on_update": true,
        // Signing people in through the App (design/auth.md, section 5).
        "callback_urls": [format!("{server}/login/github/callback")],
        "default_permissions": {
            // Clones, and pushes from steps with a push: grant (ADR-0014).
            "contents": "write",
            "checks": "write",
            "pull_requests": "read",
            "metadata": "read",
            // Teams, for org role rules that read `claims.teams`.
            "members": "read",
        },
        "default_events": ["push", "pull_request", "check_run", "check_suite"],
    }))
}

/// What GitHub returns for a manifest's code.
#[derive(Deserialize)]
struct Conversion {
    id: u64,
    slug: String,
    #[serde(default)]
    client_id: String,
    /// For signing people in through the App.
    #[serde(default)]
    client_secret: String,
    webhook_secret: String,
    pem: String,
    #[serde(default)]
    html_url: String,
}

/// Registers the App: `open` is given the local URL that starts it.
fn setup(args: &SetupArgs, open: impl FnOnce(&str)) -> Result<()> {
    let github = args.github_url.trim_end_matches('/').to_string();
    let api = args.github_api_url.clone().unwrap_or_else(|| {
        if github == "https://github.com" {
            "https://api.github.com".into()
        } else {
            format!("{github}/api/v3")
        }
    });
    let pem_path = args.out.join("github-app.pem");
    let env_path = args.out.join("github-app.env");
    for p in [&pem_path, &env_path] {
        if p.exists() {
            return Err(anyhow::anyhow!(
                "{} exists: move it away, or pass --out",
                p.display()
            ));
        }
    }
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let local = format!("http://{}", listener.local_addr()?);
    let mut state = [0u8; 16];
    getrandom::fill(&mut state).map_err(|e| anyhow::anyhow!("random: {e}"))?;
    let state = hex::encode(state);
    let manifest = manifest(args, &format!("{local}/callback"))?;
    let new_app = match &args.github_org {
        Some(org) => format!("{github}/organizations/{org}/settings/apps/new"),
        None => format!("{github}/settings/apps/new"),
    };
    let page = format!(
        "<!doctype html><meta charset=utf-8><title>Hod: create the GitHub App</title>\
         <body onload=\"document.forms[0].submit()\">\
         <form method=post action=\"{action}\">\
         <input type=hidden name=manifest value=\"{manifest}\">\
         <p>Sending Hod's App settings to GitHub… \
         <button type=submit>Continue on GitHub</button></p></form>",
        action = html_escape(&format!("{new_app}?state={state}")),
        manifest = html_escape(&manifest.to_string()),
    );

    open(&format!("{local}/"));
    let code = loop {
        let (stream, _) = listener.accept()?;
        match serve(stream, &page, &state) {
            Ok(Some(code)) => break code,
            Ok(None) => {}
            Err(e) => eprintln!("hod: a request to the setup page: {e}"),
        }
    };

    let r = hod_tls::blocking_http(None)?
        .timeout(Duration::from_secs(30))
        .build()?
        .post(format!("{api}/app-manifests/{code}/conversions"))
        .header("accept", "application/vnd.github+json")
        .header("x-github-api-version", "2022-11-28")
        .send()
        .context("asking GitHub for the App's credentials")?;
    if !r.status().is_success() {
        let status = r.status();
        let text = r.text().unwrap_or_default();
        return Err(anyhow::anyhow!(
            "GitHub refused the App's code ({status}): {} (codes last an hour; run setup again)",
            text.trim()
        ));
    }
    let app: Conversion = r.json().context("GitHub's answer isn't an App")?;

    write_secret(&pem_path, &app.pem)?;
    let pem_abs = std::fs::canonicalize(&pem_path)?;
    let mut env = format!(
        "HOD_GITHUB_APP_ID={}\nHOD_GITHUB_CLIENT_ID={}\nHOD_GITHUB_PRIVATE_KEY_FILE={}\n\
         HOD_GITHUB_WEBHOOK_SECRET={}\n",
        app.id,
        app.client_id,
        pem_abs.display(),
        app.webhook_secret
    );
    if !app.client_secret.is_empty() {
        env.push_str(&format!("HOD_GITHUB_CLIENT_SECRET={}\n", app.client_secret));
    }
    if github != "https://github.com" {
        env.push_str(&format!("HOD_GITHUB_URL={github}\n"));
    }
    if let Err(e) = write_secret(&env_path, &env) {
        // The code is spent: say where the key is rather than leave a
        // half-written setup that a second run refuses to touch.
        return Err(anyhow::anyhow!(
            "{e} (the App {} was created; its key is in {}, and its webhook secret \
             can be regenerated in its settings)",
            app.slug,
            pem_abs.display()
        ));
    }

    println!(
        "Created the GitHub App {}{}.",
        app.slug,
        if app.html_url.is_empty() {
            String::new()
        } else {
            format!(" ({})", app.html_url)
        }
    );
    println!();
    println!(
        "Its private key is in {}, and the server's",
        pem_abs.display()
    );
    println!(
        "settings are in {} (only you can read either):",
        env_path.display()
    );
    println!();
    println!("  HOD_GITHUB_APP_ID={}", app.id);
    println!("  HOD_GITHUB_CLIENT_ID={}", app.client_id);
    println!("  HOD_GITHUB_PRIVATE_KEY_FILE={}", pem_abs.display());
    println!("  HOD_GITHUB_WEBHOOK_SECRET=(in {})", env_path.display());
    if !app.client_secret.is_empty() {
        println!(
            "  HOD_GITHUB_CLIENT_SECRET=(in {}: people sign in with GitHub)",
            env_path.display()
        );
    }
    println!();
    println!("Restart the server with them, then install the App on the repositories Hod builds:");
    println!("  {github}/apps/{}/installations/new", app.slug);
    Ok(())
}

/// Answers one request to the setup page. Returns GitHub's code when this
/// was GitHub's redirect back, with the right state.
fn serve(stream: TcpStream, page: &str, state: &str) -> Result<Option<String>> {
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    // The rest of the request: headers only, since only GETs are answered.
    let mut header = String::new();
    while reader.read_line(&mut header)? > 2 {
        header.clear();
    }
    let mut parts = line.split_whitespace();
    let (method, target) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    let url = url::Url::parse(&format!("http://localhost{target}"))?;
    let reply = |code: &str, body: &str| -> Result<()> {
        let mut s = &stream;
        write!(
            s,
            "HTTP/1.1 {code}\r\ncontent-type: text/html; charset=utf-8\r\n\
             content-length: {}\r\ncache-control: no-store\r\nconnection: close\r\n\r\n{body}",
            body.len()
        )?;
        Ok(())
    };
    match (method, url.path()) {
        ("GET", "/") => {
            reply("200 OK", page)?;
            Ok(None)
        }
        ("GET", "/callback") => {
            let get = |k: &str| {
                url.query_pairs()
                    .find(|(n, _)| n == k)
                    .map(|(_, v)| v.into_owned())
                    .unwrap_or_default()
            };
            let code = get("code");
            let ok_code = !code.is_empty()
                && code.len() <= 200
                && code
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
            if get("state") != state || !ok_code {
                reply(
                    "400 Bad Request",
                    "<!doctype html><p>This isn't the redirect Hod is waiting for.",
                )?;
                return Ok(None);
            }
            reply(
                "200 OK",
                "<!doctype html><meta charset=utf-8><title>Hod</title>\
                 <p>GitHub created the App. Go back to the terminal to finish.",
            )?;
            Ok(Some(code))
        }
        _ => {
            reply("404 Not Found", "")?;
            Ok(None)
        }
    }
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Writes a new file only its owner can read.
fn write_secret(path: &Path, contents: &str) -> Result<()> {
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts
        .open(path)
        .with_context(|| path.display().to_string())?;
    f.write_all(contents.as_bytes())?;
    Ok(())
}

/// Opens `url` in the desktop's browser, if there is one.
pub(crate) fn open_browser(url: &str) {
    let cmd = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let _ = std::process::Command::new(cmd)
        .arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

#[cfg(test)]
mod tests;
