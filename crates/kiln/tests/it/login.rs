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

/// Reads `kiln login`'s stderr until it prints the address to open.
fn approval_url(
    stderr: std::process::ChildStderr,
) -> (url::Url, std::sync::mpsc::Receiver<String>) {
    use std::io::BufRead;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in std::io::BufReader::new(stderr).lines() {
            let Ok(line) = line else { break };
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    loop {
        let line = rx
            .recv_timeout(std::time::Duration::from_secs(60))
            .expect("kiln login prints the address");
        if let Some(u) = line.trim().strip_prefix("http") {
            return (url::Url::parse(&format!("http{u}")).unwrap(), rx);
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn login_through_the_browser_saves_a_personal_token() {
    let Some(s) = TestServer::start().await else {
        return;
    };
    let org = s.app.store.ensure_org("acme").await.unwrap();
    let user = s
        .app
        .store
        .create_user("olive", None, false)
        .await
        .unwrap()
        .id;
    let r = kiln_tls::client()
        .put(format!("{}/api/v1/orgs/acme/members/{user}", s.url))
        .bearer_auth(TEST_TOKEN)
        .json(&serde_json::json!({"role": "owner"}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), reqwest::StatusCode::NO_CONTENT);
    let cookie = s.session_for(user).await;
    let dir: PathBuf = std::env::temp_dir().join(format!("kiln-login-web-{}", uuid_ish()));
    std::fs::create_dir_all(&dir).unwrap();

    let mut child = crate::kiln_cmd()
        .args([
            "login",
            &s.url,
            "--web",
            "--no-open",
            "--role",
            "manage",
            "--days",
            "7",
        ])
        .env("KILN_CONFIG_DIR", &dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let stderr = child.stderr.take().unwrap();
    let (page, lines) = tokio::task::spawn_blocking(move || approval_url(stderr))
        .await
        .unwrap();
    assert_eq!(page.path(), "/cli-login");
    let q: std::collections::HashMap<_, _> = page.query_pairs().into_owned().collect();
    assert_eq!(q["role"], "manage");
    assert_eq!(q["days"], "7");
    assert!(q["name"].starts_with("kiln on "), "{q:?}");

    // The browser: the consent page approves, then follows the redirect.
    let c = kiln_tls::client();
    let r = c
        .post(format!("{}/api/v1/orgs/acme/tokens/cli-codes", s.url))
        .header("cookie", &cookie)
        .header("sec-fetch-site", "same-origin")
        .json(&serde_json::json!({
            "port": q["port"].parse::<u16>().unwrap(),
            "state": q["state"],
            "code_challenge": q["code_challenge"],
            "name": q["name"],
            "role": q["role"],
            "days": 7,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), reqwest::StatusCode::CREATED);
    let to: kiln_api::CliCodeRedirect = r.json().await.unwrap();
    let page = c.get(&to.redirect).send().await.unwrap();
    assert!(page.text().await.unwrap().contains("approved"));

    let out = tokio::task::spawn_blocking(move || child.wait_with_output())
        .await
        .unwrap()
        .unwrap();
    let said: Vec<String> = lines.try_iter().collect();
    assert!(out.status.success(), "{said:?}");
    assert!(
        said.iter()
            .any(|l| l.contains("as olive in org acme, with a manage token")),
        "{said:?}"
    );
    let saved = std::fs::read_to_string(dir.join("hosts.yaml")).unwrap();
    assert!(
        saved.contains("kiln_pat_") && saved.contains("acme"),
        "{saved}"
    );

    let d = dir.clone();
    let url = s.url.clone();
    tokio::task::spawn_blocking(move || {
        // Other commands use the token.
        let out = kiln(&d, &["token", "list"], "");
        assert!(out.status.success(), "{}", text(&out));
        assert!(text(&out).contains("manage"), "{}", text(&out));
        // Logging out revokes it on the server.
        let out = kiln(&d, &["logout"], "");
        assert!(out.status.success(), "{}", text(&out));
        assert!(!text(&out).contains("warning"), "{}", text(&out));
        let out = kiln(&d, &["token", "list", "--server", &url], "");
        assert!(!out.status.success());
    })
    .await
    .unwrap();
    let left = s.app.store.list_tokens(org, None).await.unwrap();
    assert!(left.is_empty(), "{left:?}");
    let _ = std::fs::remove_dir_all(&dir);
}
