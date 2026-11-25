//! `kiln schedules` against an in-process kiln-server. Skipped when no
//! Postgres is available.

use std::process::Output;

use kiln_server::testing::{GitRepo, TEST_TOKEN, TestServer};

async fn kiln(server: &str, args: &[&str]) -> Output {
    let server = server.to_string();
    let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
    tokio::task::spawn_blocking(move || {
        crate::kiln_cmd()
            .arg("schedules")
            .args(&args)
            .env("KILN_SERVER", server)
            .env("KILN_TOKEN", TEST_TOKEN)
            .output()
            .unwrap()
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
async fn create_list_pause_and_delete() {
    let Some(s) = TestServer::start().await else {
        return;
    };
    let repo = GitRepo::new(
        "cli-sched",
        &[(
            ".kiln/pipeline.yaml",
            "version: 0\njobs: {a: {steps: [{run: x}]}}\n",
        )],
    );
    s.app
        .store
        .ensure_project(s.app.org, &repo.url(), "app", "trunk")
        .await
        .unwrap();
    let p = ["--project", "app"];

    let out = kiln(
        &s.url,
        &[
            &[
                "create",
                "nightly",
                "--cron",
                "0 3 * * *",
                "--timezone",
                "Europe/Berlin",
                "--catch-up",
                "30m",
            ][..],
            &p,
        ]
        .concat(),
    )
    .await;
    assert!(out.status.success(), "{}", text(&out));
    let shown = text(&out);
    assert!(shown.contains("schedule app/nightly"), "{shown}");
    assert!(shown.contains("0 3 * * * (Europe/Berlin)"), "{shown}");
    assert!(shown.contains("catch up        30m00s"), "{shown}");

    let out = kiln(&s.url, &[&["list"][..], &p].concat()).await;
    let listed = text(&out);
    assert!(listed.starts_with("SCHEDULE  CRON"), "{listed}");
    assert!(
        listed.contains("nightly   0 3 * * * (Europe/Berlin)  (default)  in "),
        "{listed}"
    );

    let out = kiln(
        &s.url,
        &[&["pause", "nightly", "-o", "json"][..], &p].concat(),
    )
    .await;
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(json["paused_at"].is_string() && json["next"] == serde_json::json!([]));

    let out = kiln(
        &s.url,
        &[&["create", "nightly", "--cron", "@daily"][..], &p].concat(),
    )
    .await;
    assert!(!out.status.success());
    assert!(
        text(&out).contains("already has a schedule \"nightly\""),
        "{}",
        text(&out)
    );
    let out = kiln(
        &s.url,
        &[
            &["create", "x", "--cron", "@daily", "--overlap", "never"][..],
            &p,
        ]
        .concat(),
    )
    .await;
    assert!(
        text(&out).contains("want one of skip, buffer_one, buffer_all, cancel_other, allow"),
        "{}",
        text(&out)
    );

    let out = kiln(&s.url, &[&["delete", "nightly"][..], &p].concat()).await;
    assert!(out.status.success(), "{}", text(&out));
    let out = kiln(&s.url, &[&["list"][..], &p].concat()).await;
    assert_eq!(text(&out), "no schedules\n");
}
