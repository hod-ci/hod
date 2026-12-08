use super::*;
use std::io::Read;

fn args(out: &Path, api: &str) -> SetupArgs {
    SetupArgs {
        server: "https://ci.example.com/".into(),
        org: "acme".into(),
        github_org: Some("acme-gh".into()),
        name: None,
        webhook_url: None,
        github_url: "https://github.com".into(),
        github_api_url: Some(api.into()),
        out: out.to_path_buf(),
        no_browser: true,
    }
}

/// A fake GitHub API that answers one manifest conversion for `code`.
fn fake_github(code: &'static str) -> (String, std::thread::JoinHandle<String>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    let t = std::thread::spawn(move || {
        let (mut s, _) = l.accept().unwrap();
        let mut buf = [0u8; 4096];
        let n = s.read(&mut buf).unwrap();
        let req = String::from_utf8_lossy(&buf[..n]).to_string();
        assert!(
            req.starts_with(&format!("POST /app-manifests/{code}/conversions ")),
            "{req}"
        );
        let body = serde_json::json!({
            "id": 123, "slug": "hod-ci-example-com", "client_id": "Iv1.abc",
            "client_secret": "gh-client-secret", "webhook_secret": "whsec-0123456789abcdef0123", // gitleaks:allow
            "pem": "-----BEGIN RSA PRIVATE KEY-----\nMII\n-----END RSA PRIVATE KEY-----\n", // gitleaks:allow
            "html_url": "https://github.com/apps/hod-ci-example-com",
        })
        .to_string();
        write!(
            s,
            "HTTP/1.1 201 Created\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        req
    });
    (url, t)
}

#[test]
fn the_manifest_flow_writes_the_apps_credentials() {
    let out = std::env::temp_dir().join(format!("hod-gh-setup-{}", std::process::id()));
    std::fs::create_dir_all(&out).unwrap();
    let (api, github) = fake_github("abc123");
    let browser = std::sync::Mutex::new(None);
    setup(&args(&out, &api), |local| {
        let local = local.to_string();
        *browser.lock().unwrap() = Some(std::thread::spawn(move || {
            let http = hod_tls::blocking_client();
            let page = http.get(&local).send().unwrap().text().unwrap();
            assert!(
                page.contains("https://github.com/organizations/acme-gh/settings/apps/new?state="),
                "{page}"
            );
            assert!(
                page.contains("https://ci.example.com/api/v1/orgs/acme/webhooks/github"),
                "{page}"
            );
            assert!(
                page.contains("&quot;checks&quot;:&quot;write&quot;"),
                "{page}"
            );
            let state = page
                .split("state=")
                .nth(1)
                .unwrap()
                .split('"')
                .next()
                .unwrap()
                .to_string();
            // A wrong state is refused; the real redirect finishes.
            let bad = http
                .get(format!("{local}callback?code=abc123&state=nope"))
                .send()
                .unwrap();
            assert_eq!(bad.status(), 400);
            let done = http
                .get(format!("{local}callback?code=abc123&state={state}"))
                .send()
                .unwrap();
            assert_eq!(done.status(), 200);
        }));
    })
    .unwrap();
    browser.lock().unwrap().take().unwrap().join().unwrap();
    github.join().unwrap();

    let env = std::fs::read_to_string(out.join("github-app.env")).unwrap();
    assert!(env.contains("HOD_GITHUB_APP_ID=123\n"), "{env}");
    assert!(env.contains("HOD_GITHUB_CLIENT_ID=Iv1.abc\n"), "{env}");
    assert!(
        env.contains("HOD_GITHUB_WEBHOOK_SECRET=whsec-0123456789abcdef0123\n"), // gitleaks:allow
        "{env}"
    );
    assert!(
        env.contains("HOD_GITHUB_CLIENT_SECRET=gh-client-secret\n"),
        "{env}"
    );
    let pem = std::fs::read_to_string(out.join("github-app.pem")).unwrap();
    assert!(pem.starts_with("-----BEGIN RSA PRIVATE KEY-----"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for f in ["github-app.env", "github-app.pem"] {
            let mode = std::fs::metadata(out.join(f)).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "{f}");
        }
    }
    // Run again: the files are there, so it stops before anything else.
    let e = setup(&args(&out, &api), |_| panic!("no browser")).unwrap_err();
    assert!(e.to_string().contains("exists"), "{e}");
    std::fs::remove_dir_all(&out).unwrap();
}

#[test]
fn the_app_is_named_after_the_server() {
    let a = args(Path::new("."), "http://x");
    let m = manifest(&a, "http://127.0.0.1:1/callback").unwrap();
    assert_eq!(m["name"], "Hod ci.example.com");
    assert_eq!(m["public"], false);
    // People come back to "Add repository" after installing and after
    // adding repositories.
    assert_eq!(m["setup_url"], "https://ci.example.com/acme?add=github");
    assert_eq!(m["setup_on_update"], true);
    let a = SetupArgs {
        webhook_url: Some("https://smee.io/abc".into()),
        ..a
    };
    let m = manifest(&a, "x").unwrap();
    assert_eq!(m["hook_attributes"]["url"], "https://smee.io/abc");
}
