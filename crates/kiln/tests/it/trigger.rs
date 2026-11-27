//! `kiln trigger` against an in-process kiln-server and a local git
//! repository holding Kiln's own pipeline. Skipped when no Postgres is
//! available.

use std::process::Output;

use kiln_server::testing::{GitRepo, TEST_TOKEN, TestServer};

fn kiln(server: &str, token: Option<&str>, args: &[&str]) -> Output {
    let mut c = crate::kiln_cmd();
    c.args(["runs", "trigger"])
        .args(args)
        .env("KILN_SERVER", server);
    match token {
        Some(t) => c.env("KILN_TOKEN", t),
        None => c.env_remove("KILN_TOKEN"),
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
        "/../../.kiln/pipeline.yaml"
    ))
    .unwrap();
    // With the local components it uses.
    let component = |f: &str| {
        std::fs::read_to_string(format!(
            "{}/../../.kiln/components/install-squawk/{f}",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap()
    };
    let (manifest, script) = (component("component.yaml"), component("install.sh"));
    let repo = GitRepo::new(
        "cli",
        &[
            (".kiln/pipeline.yaml", &pipeline),
            (".kiln/components/install-squawk/component.yaml", &manifest),
            (".kiln/components/install-squawk/install.sh", &script),
        ],
    );
    let sha = repo.git(&["rev-parse", "HEAD"]);
    let url = repo.url();

    let server = s.url.clone();
    let out = tokio::task::spawn_blocking(move || {
        kiln(&server, Some(TEST_TOKEN), &["--repo", &url, "--sha", &sha])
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
        kiln(
            &server,
            None,
            &["--repo", "https://x.test/a", "--sha", "abc"],
        )
    })
    .await
    .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("KILN_TOKEN"));
}
