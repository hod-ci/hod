//! `kiln ui`: opens the server's web UI, already signed in. The server
//! hands out a one-time code (`POST /sessions/codes`), and the browser
//! trades it for a session cookie on `/login`, like Jupyter's `?token=`
//! links (design/rest-api.md, section 7).

use std::process::{Command, ExitCode, Stdio};
use std::time::{Duration, Instant};

use clap::Args;
use kiln_api::LoginCode;

use crate::Result;
use crate::api::{Api, ServerArgs};

/// `kiln ui`.
#[derive(Args)]
pub(crate) struct UiArgs {
    /// Print the sign-in link instead of opening a browser: it works once,
    /// within a minute
    #[arg(long)]
    no_open: bool,
}

/// Opens the web UI in a browser, signed in.
pub(crate) fn ui(args: UiArgs, server: &ServerArgs) -> Result<ExitCode> {
    let api = Api::new(server)?;
    let code: LoginCode = api.send(api.post("/sessions/codes"))?;
    let url = format!("{}/login?code={}", api.server_url(), code.code);
    if args.no_open {
        println!("{url}");
        return Ok(ExitCode::SUCCESS);
    }
    match open(&url) {
        Ok(()) => eprintln!("opened {} in the browser", api.server_url()),
        Err(e) => {
            eprintln!(
                "kiln ui: couldn't open a browser ({e}); open this link, which works once, within a minute:"
            );
            println!("{url}");
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// How long an opener may run before it counts as opened: `$BROWSER` may be
/// the browser itself, which runs until it's closed.
const OPENER_WAIT: Duration = Duration::from_secs(3);

/// Opens `url` in `$BROWSER` (its first entry, as in `firefox:chromium`,
/// with any arguments, as in `firefox --new-window`), else the system's
/// browser.
pub(crate) fn open(url: &str) -> std::io::Result<()> {
    let browser = std::env::var("BROWSER").ok();
    let browser = browser
        .as_deref()
        .and_then(|b| b.split(':').map(str::trim).find(|b| !b.is_empty()));
    let mut cmd = match browser.map(|b| b.split_whitespace().collect::<Vec<_>>()) {
        Some(words) if !words.is_empty() => {
            let mut c = Command::new(words[0]);
            c.args(&words[1..]);
            c
        }
        _ if cfg!(target_os = "macos") => Command::new("open"),
        _ if cfg!(windows) => {
            let mut c = Command::new("cmd");
            // `start` takes its first quoted argument as a window title.
            c.args(["/C", "start", ""]);
            c
        }
        _ => Command::new("xdg-open"),
    };
    let mut child = cmd
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    // An opener (xdg-open, open) exits at once, with whether it worked; a
    // browser started directly keeps running, and isn't waited for.
    let started = Instant::now();
    while started.elapsed() < OPENER_WAIT {
        if let Some(status) = child.try_wait()? {
            return if status.success() {
                Ok(())
            } else {
                Err(std::io::Error::other(format!(
                    "the opener exited with {status}"
                )))
            };
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(())
}
