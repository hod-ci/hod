//! `kiln runner install` and `kiln runner start` installing the server's
//! own kiln-runner (ADR-0007), with a fake runner that writes down its
//! arguments. Skipped when no Postgres is available.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use kiln_server::testing::{TestOptions, TestServer};

/// A fake kiln-runner: writes its arguments, one per line, to
/// `$KILN_TEST_ARGS`.
const FAKE: &str = "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$KILN_TEST_ARGS\"\n";

/// This machine's runner target, as the CLI picks it.
fn target() -> String {
    format!("{}-unknown-linux-musl", std::env::consts::ARCH)
}

struct Fixture {
    server: TestServer,
    /// The server's downloads directory.
    downloads: PathBuf,
    /// Where the fake runner writes its arguments.
    args: PathBuf,
}

async fn fixture(name: &str) -> Option<Fixture> {
    let downloads = crate::tmp(&format!("runner-downloads-{name}"));
    let _ = std::fs::remove_dir_all(&downloads);
    std::fs::create_dir_all(downloads.join(target())).unwrap();
    std::fs::write(downloads.join(target()).join("kiln-runner"), FAKE).unwrap();
    let server = TestServer::start_opts(TestOptions {
        runner_downloads: Some(downloads.clone()),
        ..Default::default()
    })
    .await?;
    Some(Fixture {
        server,
        args: crate::tmp(&format!("runner-args-{name}")),
        downloads,
    })
}

impl Fixture {
    /// `kiln` with no runner of the developer's or of this build: only an
    /// installed one, or the server's.
    fn kiln(&self, args: &[&str]) -> Command {
        let mut c = crate::kiln_cmd();
        c.env_remove("KILN_RUNNER_BIN")
            .env_remove("KILN_RUNNER_INSTALL")
            .env("PATH", "/usr/bin:/bin")
            .env("KILN_TEST_ARGS", &self.args)
            .args(args);
        c
    }

    async fn run(&self, c: Command) -> Output {
        let mut c = c;
        tokio::task::spawn_blocking(move || c.output().unwrap())
            .await
            .unwrap()
    }

    /// The arguments the fake runner got.
    fn runner_args(&self) -> Vec<String> {
        std::fs::read_to_string(&self.args)
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    /// The installed runners.
    fn installed(&self) -> Vec<PathBuf> {
        let dir = crate::tmp("").join("data").join("kiln").join("runners");
        let Ok(entries) = std::fs::read_dir(dir) else {
            return Vec::new();
        };
        entries
            .map(|e| e.unwrap().path().join("kiln-runner"))
            .filter(|p| p.exists())
            .collect()
    }
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[tokio::test(flavor = "multi_thread")]
async fn install_then_start_runs_the_servers_runner_with_its_url() {
    let Some(f) = fixture("install").await else {
        return;
    };
    let url = f.server.url.clone();
    let out = f
        .run(f.kiln(&["runner", "install", "--server", &url]))
        .await;
    assert!(out.status.success(), "{}", stderr(&out));
    let installed = f.installed();
    assert_eq!(installed.len(), 1, "{installed:?}");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        installed[0].display().to_string()
    );
    assert_eq!(std::fs::read_to_string(&installed[0]).unwrap(), FAKE);

    // Piped, with the runner installed: no question, and the server and
    // the user's flags, even a --server after a runner flag, reach it.
    let out = f
        .run(f.kiln(&[
            "runner", "start", "--name", "box", "--server", &url, "--slots", "2",
        ]))
        .await;
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(
        f.runner_args(),
        [
            "start",
            "--server",
            url.as_str(),
            "--name",
            "box",
            "--slots",
            "2"
        ]
    );

    // The server's build is installed already: nothing is downloaded again,
    // even when the server no longer has the file.
    std::fs::remove_dir_all(&f.downloads).unwrap();
    std::fs::remove_file(&f.args).unwrap();
    let out = f.run(f.kiln(&["runner", "start", "--server", &url])).await;
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(f.runner_args(), ["start", "--server", url.as_str()]);

    // A server that can't be reached: the newest installed runner, with a
    // warning.
    std::fs::remove_file(&f.args).unwrap();
    let out = f
        .run(f.kiln(&["runner", "start", "--server", "http://127.0.0.1:9"]))
        .await;
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(
        stderr(&out).contains("starting the newest installed runner"),
        "{}",
        stderr(&out)
    );
    assert_eq!(f.runner_args(), ["start", "--server", "http://127.0.0.1:9"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn start_installs_only_when_told_to_when_piped() {
    let Some(f) = fixture("piped").await else {
        return;
    };
    let url = f.server.url.clone();
    let out = f.run(f.kiln(&["runner", "start", "--server", &url])).await;
    assert!(!out.status.success());
    let err = stderr(&out);
    assert!(
        err.contains("kiln runner install") && err.contains("KILN_RUNNER_INSTALL=yes"),
        "{err}"
    );
    assert!(f.installed().is_empty());

    let mut c = f.kiln(&["runner", "start", "--server", &url]);
    c.env("KILN_RUNNER_INSTALL", "yes");
    let out = f.run(c).await;
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(
        stderr(&out).contains("installing kiln-runner"),
        "{}",
        stderr(&out)
    );
    assert_eq!(f.installed().len(), 1);
    assert_eq!(f.runner_args(), ["start", "--server", url.as_str()]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_download_that_doesnt_match_its_checksum_isnt_installed() {
    let Some(f) = fixture("mismatch").await else {
        return;
    };
    // Changed after the server hashed it.
    let bin: &Path = &f.downloads.join(target()).join("kiln-runner");
    std::fs::write(bin, FAKE.replace("printf", "echo   ")).unwrap();
    let out = f
        .run(f.kiln(&["runner", "install", "--server", &f.server.url]))
        .await;
    assert!(!out.status.success());
    assert!(
        stderr(&out).contains("isn't the one the server listed"),
        "{}",
        stderr(&out)
    );
    assert!(f.installed().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn start_help_without_a_runner_needs_no_server() {
    let Some(f) = fixture("help").await else {
        return;
    };
    let out = f.run(f.kiln(&["runner", "start", "--help"])).await;
    assert!(out.status.success(), "{}", stderr(&out));
    let help = String::from_utf8_lossy(&out.stdout);
    assert!(help.contains("kiln runner install"), "{help}");
    assert!(f.installed().is_empty());
}
