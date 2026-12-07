//! `hod trigger` against an in-process hod-server and a local git
//! repository holding Hod's own pipeline. Skipped when no Postgres is
//! available.

use std::process::Output;

use hod_server::testing::{GitRepo, TEST_TOKEN, TestServer};

fn hod(server: &str, token: Option<&str>, args: &[&str]) -> Output {
    let mut c = crate::hod_cmd();
    c.args(["run", "trigger"])
        .args(args)
        .env("HOD_SERVER", server);
    match token {
        Some(t) => c.env("HOD_TOKEN", t),
        None => c.env_remove("HOD_TOKEN"),
    };
    c.output().unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn trigger_queues_the_first_jobs() {
    let Some(s) = TestServer::start().await else {
        return;
    };
    let pipeline = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../.hod/pipeline.yaml"
    ))
    .unwrap();
    // With the local components it uses.
    let paths = [
        ".hod/components/install-squawk/component.yaml",
        ".hod/components/install-squawk/install.sh",
        "components/oci-login/component.yaml",
        "components/oci-login/login.sh",
    ];
    let files: Vec<(&str, String)> = std::iter::once((".hod/pipeline.yaml", pipeline))
        .chain(paths.iter().map(|p| {
            let path = format!("{}/../../{p}", env!("CARGO_MANIFEST_DIR"));
            (*p, std::fs::read_to_string(path).unwrap())
        }))
        .collect();
    let files: Vec<(&str, &str)> = files.iter().map(|(p, c)| (*p, c.as_str())).collect();
    let repo = GitRepo::new("cli", &files);
    let sha = repo.git(&["rev-parse", "HEAD"]);
    let url = repo.url();

    let server = s.url.clone();
    let out = tokio::task::spawn_blocking(move || {
        hod(&server, Some(TEST_TOKEN), &["--repo", &url, "--sha", &sha])
    })
    .await
    .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{stdout}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(stdout.contains("#1 queued: refs/heads/trunk"), "{stdout}");
    for (job, status) in [
        ("celcheck", "queued"),
        ("protos", "queued"),
        ("lint", "pending"),
        ("test", "pending"),
        ("build", "pending"),
        ("dist", "pending"),
    ] {
        assert!(
            stdout
                .lines()
                .any(|l| l.split_whitespace().take(2).eq([job, status])),
            "{job} {status}:\n{stdout}"
        );
    }

    let server = s.url.clone();
    let out = tokio::task::spawn_blocking(move || {
        hod(
            &server,
            None,
            &["--repo", "https://x.test/a", "--sha", "abc"],
        )
    })
    .await
    .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("HOD_TOKEN"));
}
