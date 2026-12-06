//! `hod secret` against an in-process hod-server: values go in from
//! stdin or a file and never come back out. Skipped when no Postgres is
//! available.

use std::io::Write;
use std::process::{Output, Stdio};

use hod_server::testing::{TEST_TOKEN, TestServer};

/// Runs `hod secret ARGS`, with `stdin` piped in.
async fn hod(server: &str, args: &[&str], stdin: &str) -> Output {
    let server = server.to_string();
    let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
    let stdin = stdin.to_string();
    tokio::task::spawn_blocking(move || {
        let mut child = crate::hod_cmd()
            .arg("secret")
            .args(&args)
            .env("HOD_SERVER", server)
            .env("HOD_TOKEN", TEST_TOKEN)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(stdin.as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    })
    .await
    .unwrap()
}

fn text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn set_list_edit_and_delete() {
    let Some(s) = TestServer::start().await else {
        return;
    };
    let org = s.app.org;
    let project = s
        .app
        .store
        .ensure_project(
            org,
            hod_store::RepoIdentity::Url("https://git.test/acme/app"),
            "app",
            "main",
        )
        .await
        .unwrap()
        .0
        .id;
    let value = "npm_cli-secret-0123456789";
    let mut outputs = Vec::new();

    let out = hod(
        &s.url,
        &["set", "NPM_TOKEN", "--project", "app"],
        &format!("{value}\n"),
    )
    .await;
    assert!(out.status.success(), "{}", text(&out));
    assert!(
        text(&out).contains("stored secret app/NPM_TOKEN (version 1)"),
        "{}",
        text(&out)
    );
    outputs.push(text(&out));
    // One trailing newline from stdin is dropped.
    let row = s
        .app
        .store
        .sealed_secret(org, Some(project), "NPM_TOKEN")
        .await
        .unwrap()
        .unwrap();
    let ctx = hod_server::secrets::SecretContext {
        org,
        project: Some(project),
        name: "NPM_TOKEN",
        version: 1,
    };
    let plain = s.app.secrets.as_ref().unwrap().open(ctx, &row.sealed).await;
    assert_eq!(
        secrecy::ExposeSecret::expose_secret(&plain.unwrap()),
        value.as_bytes()
    );

    // From a file, as it is, org-wide, with a rule.
    let file = crate::tmp("secret-value.txt");
    std::fs::write(&file, "org-wide-value-0123\n").unwrap();
    let out = hod(
        &s.url,
        &[
            "set",
            "NPM_TOKEN",
            "--org-wide",
            "--file",
            file.to_str().unwrap(),
            "--rule",
            "event.is_default_branch",
        ],
        "",
    )
    .await;
    std::fs::remove_file(&file).unwrap();
    assert!(out.status.success(), "{}", text(&out));
    outputs.push(text(&out));

    let out = hod(&s.url, &["list", "--project", "app"], "").await;
    let listed = text(&out);
    assert!(listed.starts_with("SECRET     SCOPE"), "{listed}");
    assert!(
        listed.contains("(org, hidden by the project's)"),
        "{listed}"
    );
    assert!(listed.contains("event.is_default_branch"), "{listed}");
    outputs.push(listed);
    let out = hod(&s.url, &["list", "--all", "--output", "json"], "").await;
    let list: hod_api::SecretList = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(list.secrets.len(), 2);
    outputs.push(text(&out));

    let out = hod(
        &s.url,
        &["edit", "NPM_TOKEN", "--org-wide", "--no-rule"],
        "",
    )
    .await;
    assert!(text(&out).contains("has no rule now"), "{}", text(&out));
    let out = hod(&s.url, &["edit", "NPM_TOKEN", "--org-wide"], "").await;
    assert!(!out.status.success());

    // Refused before anything is stored, without quoting the value.
    let out = hod(&s.url, &["set", "SHORT", "--org-wide"], "abc\n").await;
    assert!(!out.status.success());
    assert!(
        text(&out).contains("SHORT can't be stored: it is 3 bytes"),
        "{}",
        text(&out)
    );
    // Not in a checkout, without --project or --org.
    let out = hod(&s.url, &["set", "X_TOKEN"], "0123456789").await;
    assert!(
        text(&out).contains("pass --project, or --org-wide"),
        "{}",
        text(&out)
    );

    let out = hod(&s.url, &["delete", "NPM_TOKEN", "--project", "app"], "").await;
    assert!(out.status.success(), "{}", text(&out));
    let out = hod(&s.url, &["delete", "NPM_TOKEN", "--project", "app"], "").await;
    assert!(!out.status.success());

    for o in &outputs {
        assert!(!o.contains(value), "{o}");
        assert!(!o.contains("org-wide-value"), "{o}");
    }
}
