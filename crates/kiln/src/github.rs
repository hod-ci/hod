//! `kiln github setup`: registers a GitHub App for a Kiln server with
//! GitHub's manifest flow, from the admin's machine (ADR-0015,
//! docs/design/forges.md section 8).
//!
//! It listens on 127.0.0.1, opens the browser on a page that posts the
//! App's manifest to GitHub, and waits for GitHub to redirect back with a
//! code. It exchanges the code for the App's ID, private key and webhook
//! secret, writes them to files only the admin can read, and prints the
//! server's config and the link that installs the App.

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

use clap::{Args, Subcommand};
use serde::Deserialize;

use crate::Result;

/// `kiln github`.
#[derive(Subcommand)]
pub(crate) enum GithubCmd {
    /// Register a GitHub App for a Kiln server (GitHub's manifest flow) and
    /// write its credentials for the server's config. --server is the
    /// server's public URL, which GitHub sends webhooks to
    Setup(SetupArgs),
}

/// `kiln github setup`.
#[derive(Args)]
pub(crate) struct SetupArgs {
    /// The Kiln server's public URL, which GitHub sends webhooks to
    /// (KILN_PUBLIC_URL): the global `--server`.
    #[arg(skip)]
    server: String,
    /// The server's org, the global `--org` or `default`: webhooks go to
    /// <server>/api/v1/orgs/<org>/webhooks/github.
    #[arg(skip)]
    org: String,
    /// Register the App under this GitHub organization [default: your
    /// personal account]
    #[arg(long, value_name = "ORG")]
    github_org: Option<String>,
    /// The App's name, unique on GitHub (you can change it before creating
    /// the App) [default: Kiln and the server's host]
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

/// Runs `kiln github`.
pub(crate) fn run(
    cmd: GithubCmd,
    server: &crate::client::ServerArgs,
) -> Result<std::process::ExitCode> {
    match cmd {
        GithubCmd::Setup(mut args) => {
            args.server = server.url()?;
            args.org = server.org.clone().unwrap_or_else(|| "default".into());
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
    let parsed = url::Url::parse(server).map_err(|e| format!("--server {server}: {e}"))?;
    let webhook = match &args.webhook_url {
        Some(u) => u.clone(),
        None => format!("{server}/api/v1/orgs/{}/webhooks/github", args.org),
    };
    let name = args.name.clone().unwrap_or_else(|| {
        // GitHub allows 34 characters.
        let n = format!("Kiln {}", parsed.host_str().unwrap_or("server"));
        n.chars().take(34).collect()
    });
    Ok(serde_json::json!({
        "name": name,
        "url": server,
        "description": "Kiln CI: builds pushes and pull requests and reports them as check runs.",
        "public": false,
        "hook_attributes": {"url": webhook, "active": true},
        "redirect_url": redirect,
        "default_permissions": {
            // Clones, and pushes from steps with a push: grant (ADR-0014).
            "contents": "write",
            "checks": "write",
            "pull_requests": "read",
            "metadata": "read",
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
            return Err(format!("{} exists: move it away, or pass --out", p.display()).into());
        }
    }
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let local = format!("http://{}", listener.local_addr()?);
    let mut state = [0u8; 16];
    getrandom::fill(&mut state).map_err(|e| format!("random: {e}"))?;
    let state = hex::encode(state);
    let manifest = manifest(args, &format!("{local}/callback"))?;
    let new_app = match &args.github_org {
        Some(org) => format!("{github}/organizations/{org}/settings/apps/new"),
        None => format!("{github}/settings/apps/new"),
    };
    let page = format!(
        "<!doctype html><meta charset=utf-8><title>Kiln: create the GitHub App</title>\
         <body onload=\"document.forms[0].submit()\">\
         <form method=post action=\"{action}\">\
         <input type=hidden name=manifest value=\"{manifest}\">\
         <p>Sending Kiln's App settings to GitHub… \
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
            Err(e) => eprintln!("kiln: a request to the setup page: {e}"),
        }
    };

    let r = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(30))
        .user_agent(concat!("kiln/", env!("CARGO_PKG_VERSION")))
        .build()?
        .post(format!("{api}/app-manifests/{code}/conversions"))
        .header("accept", "application/vnd.github+json")
        .header("x-github-api-version", "2022-11-28")
        .send()
        .map_err(|e| format!("asking GitHub for the App's credentials: {e}"))?;
    if !r.status().is_success() {
        let status = r.status();
        let text = r.text().unwrap_or_default();
        return Err(format!(
            "GitHub refused the App's code ({status}): {} (codes last an hour; run setup again)",
            text.trim()
        )
        .into());
    }
    let app: Conversion = r
        .json()
        .map_err(|e| format!("GitHub's answer isn't an App: {e}"))?;

    write_secret(&pem_path, &app.pem)?;
    let pem_abs = std::fs::canonicalize(&pem_path)?;
    let mut env = format!(
        "KILN_GITHUB_APP_ID={}\nKILN_GITHUB_CLIENT_ID={}\nKILN_GITHUB_PRIVATE_KEY_FILE={}\n\
         KILN_GITHUB_WEBHOOK_SECRET={}\n",
        app.id,
        app.client_id,
        pem_abs.display(),
        app.webhook_secret
    );
    if github != "https://github.com" {
        env.push_str(&format!("KILN_GITHUB_URL={github}\n"));
    }
    if let Err(e) = write_secret(&env_path, &env) {
        // The code is spent: say where the key is rather than leave a
        // half-written setup that a second run refuses to touch.
        return Err(format!(
            "{e} (the App {} was created; its key is in {}, and its webhook secret \
             can be regenerated in its settings)",
            app.slug,
            pem_abs.display()
        )
        .into());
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
    println!("  KILN_GITHUB_APP_ID={}", app.id);
    println!("  KILN_GITHUB_CLIENT_ID={}", app.client_id);
    println!("  KILN_GITHUB_PRIVATE_KEY_FILE={}", pem_abs.display());
    println!("  KILN_GITHUB_WEBHOOK_SECRET=(in {})", env_path.display());
    println!();
    println!("Restart the server with them, then install the App on the repositories Kiln builds:");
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
                    "<!doctype html><p>This isn't the redirect Kiln is waiting for.",
                )?;
                return Ok(None);
            }
            reply(
                "200 OK",
                "<!doctype html><meta charset=utf-8><title>Kiln</title>\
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
        .map_err(|e| format!("{}: {e}", path.display()))?;
    f.write_all(contents.as_bytes())?;
    Ok(())
}

/// Opens `url` in the desktop's browser, if there is one.
fn open_browser(url: &str) {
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
mod tests {
    use super::*;
    use std::io::Read;

    fn args(out: &Path, api: &str) -> SetupArgs {
        SetupArgs {
            server: "https://ci.example.com/".into(),
            org: "acme".into(),
            github_org: Some("acme-gh".into()),
            name: None,
            webhook_url: None,
            github_url: "https://github.com".into(),
            github_api_url: Some(api.into()),
            out: out.to_path_buf(),
            no_browser: true,
        }
    }

    /// A fake GitHub API that answers one manifest conversion for `code`.
    fn fake_github(code: &'static str) -> (String, std::thread::JoinHandle<String>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        let t = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let mut buf = [0u8; 4096];
            let n = s.read(&mut buf).unwrap();
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            assert!(
                req.starts_with(&format!("POST /app-manifests/{code}/conversions ")),
                "{req}"
            );
            let body = serde_json::json!({
                "id": 123, "slug": "kiln-ci-example-com", "client_id": "Iv1.abc",
                "client_secret": "not-written", "webhook_secret": "whsec-0123456789abcdef0123",
                "pem": "-----BEGIN RSA PRIVATE KEY-----\nMII\n-----END RSA PRIVATE KEY-----\n",
                "html_url": "https://github.com/apps/kiln-ci-example-com",
            })
            .to_string();
            write!(
                s,
                "HTTP/1.1 201 Created\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
            req
        });
        (url, t)
    }

    #[test]
    fn the_manifest_flow_writes_the_apps_credentials() {
        let out = std::env::temp_dir().join(format!("kiln-gh-setup-{}", std::process::id()));
        std::fs::create_dir_all(&out).unwrap();
        let (api, github) = fake_github("abc123");
        let browser = std::sync::Mutex::new(None);
        setup(&args(&out, &api), |local| {
            let local = local.to_string();
            *browser.lock().unwrap() = Some(std::thread::spawn(move || {
                let http = reqwest::blocking::Client::new();
                let page = http.get(&local).send().unwrap().text().unwrap();
                assert!(
                    page.contains(
                        "https://github.com/organizations/acme-gh/settings/apps/new?state="
                    ),
                    "{page}"
                );
                assert!(
                    page.contains("https://ci.example.com/api/v1/orgs/acme/webhooks/github"),
                    "{page}"
                );
                assert!(
                    page.contains("&quot;checks&quot;:&quot;write&quot;"),
                    "{page}"
                );
                let state = page
                    .split("state=")
                    .nth(1)
                    .unwrap()
                    .split('"')
                    .next()
                    .unwrap()
                    .to_string();
                // A wrong state is refused; the real redirect finishes.
                let bad = http
                    .get(format!("{local}callback?code=abc123&state=nope"))
                    .send()
                    .unwrap();
                assert_eq!(bad.status(), 400);
                let done = http
                    .get(format!("{local}callback?code=abc123&state={state}"))
                    .send()
                    .unwrap();
                assert_eq!(done.status(), 200);
            }));
        })
        .unwrap();
        browser.lock().unwrap().take().unwrap().join().unwrap();
        github.join().unwrap();

        let env = std::fs::read_to_string(out.join("github-app.env")).unwrap();
        assert!(env.contains("KILN_GITHUB_APP_ID=123\n"), "{env}");
        assert!(env.contains("KILN_GITHUB_CLIENT_ID=Iv1.abc\n"), "{env}");
        assert!(
            env.contains("KILN_GITHUB_WEBHOOK_SECRET=whsec-0123456789abcdef0123\n"),
            "{env}"
        );
        assert!(!env.contains("not-written"), "{env}");
        let pem = std::fs::read_to_string(out.join("github-app.pem")).unwrap();
        assert!(pem.starts_with("-----BEGIN RSA PRIVATE KEY-----"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for f in ["github-app.env", "github-app.pem"] {
                let mode = std::fs::metadata(out.join(f)).unwrap().permissions().mode();
                assert_eq!(mode & 0o777, 0o600, "{f}");
            }
        }
        // Run again: the files are there, so it stops before anything else.
        let e = setup(&args(&out, &api), |_| panic!("no browser")).unwrap_err();
        assert!(e.to_string().contains("exists"), "{e}");
        std::fs::remove_dir_all(&out).unwrap();
    }

    #[test]
    fn the_app_is_named_after_the_server() {
        let a = args(Path::new("."), "http://x");
        let m = manifest(&a, "http://127.0.0.1:1/callback").unwrap();
        assert_eq!(m["name"], "Kiln ci.example.com");
        assert_eq!(m["public"], false);
        let a = SetupArgs {
            webhook_url: Some("https://smee.io/abc".into()),
            ..a
        };
        let m = manifest(&a, "x").unwrap();
        assert_eq!(m["hook_attributes"]["url"], "https://smee.io/abc");
    }
}
