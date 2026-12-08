//! `hod project` against an in-process hod-server and its fake forge: a
//! repository added before its first run takes secrets at once. Skipped
//! when no Postgres is available.

use std::io::Write;
use std::process::{Output, Stdio};
use std::sync::Arc;

use hod_server::testing::{TEST_INSTALL_URL, TEST_TOKEN, TestForge, TestOptions, TestServer};

/// Runs `hod ARGS` against `server`, with `stdin` piped in.
async fn hod(server: &str, args: &[&str], stdin: &str) -> Output {
    let server = server.to_string();
    let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
    let stdin = stdin.to_string();
    tokio::task::spawn_blocking(move || {
        let mut child = crate::hod_cmd()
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

async fn on(forge: Arc<TestForge>) -> Option<TestServer> {
    TestServer::start_opts(TestOptions {
        forge: Some(forge),
        ..Default::default()
    })
    .await
}

#[tokio::test(flavor = "multi_thread")]
async fn secrets_can_be_set_right_after_project_add() {
    let forge = TestForge::new();
    let Some(s) = on(forge.clone()).await else {
        return;
    };
    let _repo = forge.repo("acme", "site", &[("README", "hi")]);
    let url = forge.clone_url("acme", "site");

    let out = hod(&s.url, &["project", "add", &url], "").await;
    assert!(out.status.success(), "{}", text(&out));
    let shown = text(&out);
    assert!(
        shown.starts_with(&format!("Created project site: {}/acme/site\n", s.url)),
        "{shown}"
    );
    assert!(
        shown.contains(&format!(
            "URL     {}/api/v1/orgs/acme/webhooks/forgejo",
            s.url
        )),
        "{shown}"
    );

    let out = hod(
        &s.url,
        &["secret", "set", "DEPLOY_TOKEN", "--project", "site"],
        "deploy-value-0123456789\n",
    )
    .await;
    assert!(out.status.success(), "{}", text(&out));
    assert!(
        text(&out).contains("stored secret site/DEPLOY_TOKEN (version 1)"),
        "{}",
        text(&out)
    );

    // Again: the same project, as JSON for scripts.
    let out = hod(&s.url, &["project", "add", &url, "-o", "json"], "").await;
    assert!(out.status.success(), "{}", text(&out));
    let again: hod_api::CreatedProject = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        (again.created, again.project.name.as_str()),
        (false, "site")
    );

    let out = hod(&s.url, &["project", "list"], "").await;
    let listed = text(&out);
    assert!(listed.starts_with("PROJECT"), "{listed}");
    assert!(listed.contains("forgejo acme/site"), "{listed}");
    assert!(listed.contains("private"), "{listed}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_repository_the_github_app_cant_see_prints_the_install_link() {
    let forge = TestForge::github();
    let Some(s) = on(forge.clone()).await else {
        return;
    };
    let url = forge.clone_url("acme", "hidden");
    let out = hod(&s.url, &["project", "add", &url], "").await;
    assert!(!out.status.success(), "{}", text(&out));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("can't see") && err.contains(&format!("  {TEST_INSTALL_URL}\n")),
        "{err}"
    );
    assert!(err.ends_with("Then run this command again.\n"), "{err}");
}
