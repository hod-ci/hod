//! `kiln ui` against an in-process kiln-server. Skipped when no Postgres
//! is available.

use std::os::unix::fs::PermissionsExt;
use std::process::Output;

use kiln_server::testing::{TEST_TOKEN, TestServer};

async fn kiln_ui(server: &str, args: &[&str], browser: Option<&str>) -> Output {
    let server = server.to_string();
    let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
    let browser = browser.map(str::to_string);
    tokio::task::spawn_blocking(move || {
        let mut c = crate::kiln_cmd();
        c.arg("ui")
            .args(&args)
            .env("KILN_SERVER", server)
            .env("KILN_TOKEN", TEST_TOKEN);
        if let Some(b) = browser {
            c.env("BROWSER", b);
        }
        c.output().unwrap()
    })
    .await
    .unwrap()
}

/// Whether the browser signs in with `link`'s code.
async fn signs_in(s: &TestServer, link: &str) -> bool {
    let code = link
        .strip_prefix(&format!("{}/login?code=", s.url))
        .unwrap_or_else(|| panic!("{link}"));
    kiln_tls::client()
        .post(format!("{}/api/v1/sessions", s.url))
        .header("sec-fetch-site", "same-origin")
        .json(&serde_json::json!({ "code": code }))
        .send()
        .await
        .unwrap()
        .status()
        == 204
}

#[tokio::test(flavor = "multi_thread")]
async fn prints_or_opens_a_link_that_signs_in_once() {
    let Some(s) = TestServer::start().await else {
        return;
    };
    let out = kiln_ui(&s.url, &["--no-open"], None).await;
    assert!(out.status.success(), "{out:?}");
    let link = String::from_utf8(out.stdout).unwrap().trim().to_string();
    assert!(signs_in(&s, &link).await, "{link}");
    assert!(!signs_in(&s, &link).await, "a second time: {link}");

    // $BROWSER gets the link.
    let dir = crate::tmp("ui-browser");
    std::fs::create_dir_all(&dir).unwrap();
    let opened = dir.join("opened");
    let browser = dir.join("browser.sh");
    std::fs::write(
        &browser,
        format!("#!/bin/sh\nprintf %s \"$1\" > {}\n", opened.display()),
    )
    .unwrap();
    std::fs::set_permissions(&browser, std::fs::Permissions::from_mode(0o755)).unwrap();
    let out = kiln_ui(&s.url, &[], Some(browser.to_str().unwrap())).await;
    assert!(out.status.success(), "{out:?}");
    assert!(out.stdout.is_empty(), "{out:?}");
    let link = std::fs::read_to_string(&opened).unwrap();
    assert!(signs_in(&s, &link).await, "{link}");

    // A browser that fails: the link is printed instead.
    let out = kiln_ui(&s.url, &[], Some("/bin/false")).await;
    assert!(out.status.success(), "{out:?}");
    let link = String::from_utf8(out.stdout).unwrap().trim().to_string();
    assert!(signs_in(&s, &link).await, "{link}");
}
