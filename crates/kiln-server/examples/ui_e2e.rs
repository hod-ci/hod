//! A server for the web UI's end-to-end tests (ui/e2e, `just ui-e2e`): a
//! [`TestServer`] with a fresh test database on `KILN_E2E_PORT`, org
//! `acme`, the test admin token, and a git repository with a pipeline to
//! trigger. It writes `{url, token, repo_url, sha}` to `KILN_E2E_INFO`,
//! then serves until killed. Build it with the `ui` feature to serve the UI.

use kiln_server::testing::{GitRepo, TEST_TOKEN, TestOptions, TestServer};

#[tokio::main]
async fn main() {
    let port = std::env::var("KILN_E2E_PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(0);
    let Some(server) = TestServer::start_opts(TestOptions {
        port,
        ..Default::default()
    })
    .await
    else {
        eprintln!("ui_e2e: no Postgres for tests (see CONTRIBUTING.md, Tests)");
        std::process::exit(1);
    };
    let repo = GitRepo::new(
        "ui-e2e",
        &[(
            ".kiln/pipeline.yaml",
            "version: 0\non: [push]\njobs:\n  build:\n    steps: [{run: echo hi}]\n",
        )],
    );
    let sha = repo.git(&["rev-parse", "HEAD"]).trim().to_string();
    let info = serde_json::json!({
        "url": server.url,
        "token": TEST_TOKEN,
        "repo_url": repo.url(),
        "sha": sha,
    });
    if let Ok(path) = std::env::var("KILN_E2E_INFO") {
        let path = std::path::Path::new(&path);
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).expect("making KILN_E2E_INFO's directory");
        }
        std::fs::write(path, info.to_string()).expect("writing KILN_E2E_INFO");
    }
    println!("{info}");
    // Serves until killed; the repository and the database go with it.
    std::future::pending::<()>().await;
    drop((server, repo));
}
