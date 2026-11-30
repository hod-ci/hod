//! `kiln login` and `kiln logout` against an in-process kiln-server: the
//! saved server and token stand in for `--server` and `KILN_TOKEN`.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};

use kiln_server::testing::{TEST_TOKEN, TestServer};

/// Runs kiln with `dir` as its config directory, `stdin` piped in.
fn kiln(dir: &Path, args: &[&str], stdin: &str) -> Output {
    let mut c = crate::kiln_cmd();
    c.args(args)
        .env("KILN_CONFIG_DIR", dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = c.spawn().unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stdin.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

fn text(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn login_saves_the_server_for_other_commands() {
    let Some(s) = TestServer::start().await else {
        return;
    };
    let dir: PathBuf = std::env::temp_dir().join(format!("kiln-login-{}", uuid_ish()));
    let url = s.url.clone();
    let d = dir.clone();
    tokio::task::spawn_blocking(move || {
        // Nothing saved: commands say how to log in.
        let out = kiln(&d, &["run", "list"], "");
        assert!(!out.status.success());
        assert!(text(&out).contains("kiln login"), "{}", text(&out));

        // A wrong token is refused and nothing is saved.
        let out = kiln(&d, &["login", &url, "--with-token"], "wrong\n");
        assert!(!out.status.success());
        assert!(!d.join("hosts.yaml").exists());

        // Piped commands never prompt: no token, no prompt, an error.
        let out = kiln(&d, &["login", &url], "");
        assert!(!out.status.success());
        assert!(text(&out).contains("--with-token"), "{}", text(&out));

        let out = kiln(
            &d,
            &["login", &url, "--with-token"],
            &format!("{TEST_TOKEN}\n"),
        );
        assert!(out.status.success(), "{}", text(&out));
        assert!(text(&out).contains("logged in to"), "{}", text(&out));
        let file = d.join("hosts.yaml");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&file).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let saved = std::fs::read_to_string(&file).unwrap();
        assert!(
            saved.contains(TEST_TOKEN) && saved.contains("org"),
            "{saved}"
        );

        // With neither --server nor KILN_TOKEN, the saved server is used.
        let out = kiln(&d, &["run", "list"], "");
        assert!(out.status.success(), "{}", text(&out));

        // A broken file stops commands that need it, and says how to
        // recover; with the server and token given, it is only a warning.
        let saved = std::fs::read_to_string(&file).unwrap();
        std::fs::write(&file, "hosts: [").unwrap();
        let out = kiln(&d, &["run", "list", "--all"], "");
        assert!(!out.status.success());
        assert!(text(&out).contains("delete it"), "{}", text(&out));
        let mut c = crate::kiln_cmd();
        let out = c
            .args(["run", "list", "--all"])
            .env("KILN_CONFIG_DIR", &d)
            .env("KILN_SERVER", &url)
            .env("KILN_TOKEN", TEST_TOKEN)
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", text(&out));
        assert!(
            text(&out).contains("warning: ignoring saved servers"),
            "{}",
            text(&out)
        );
        std::fs::write(&file, saved).unwrap();

        let out = kiln(&d, &["logout"], "");
        assert!(out.status.success(), "{}", text(&out));
        let out = kiln(&d, &["run", "list"], "");
        assert!(!out.status.success());
        let out = kiln(&d, &["logout"], "");
        assert!(!out.status.success());
    })
    .await
    .unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A name unique to this test run.
fn uuid_ish() -> String {
    format!(
        "{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    )
}
