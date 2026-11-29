//! `kiln ui`: opens the server's web UI, already signed in. The server
//! hands out a one-time code (`POST /sessions/codes`), and the browser
//! trades it for a session cookie on `/login`, like Jupyter's `?token=`
//! links (docs/design/rest-api.md, section 7).

use std::process::{Command, ExitCode, Stdio};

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

/// Opens `url` in `$BROWSER`, else the system's browser.
fn open(url: &str) -> std::io::Result<()> {
    let mut cmd = match std::env::var("BROWSER") {
        Ok(b) if !b.trim().is_empty() => Command::new(b.trim()),
        _ if cfg!(target_os = "macos") => Command::new("open"),
        _ if cfg!(windows) => {
            let mut c = Command::new("cmd");
            // `start` takes its first quoted argument as a window title.
            c.args(["/C", "start", ""]);
            c
        }
        _ => Command::new("xdg-open"),
    };
    let status = cmd
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(std::io::Error::other(format!(
            "the opener exited with {status}"
        )))
    }
}
