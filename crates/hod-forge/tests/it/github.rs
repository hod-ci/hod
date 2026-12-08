//! The GitHub App client against a fake GitHub (wiremock): JWTs,
//! installation tokens, check runs, and webhook parsing.

use std::path::PathBuf;

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use hod_forge::{
    CommitStatus, DiffBase, Forge, GitHub, GitHubApp, HeaderMap, Hook, RepoRef, RerunTarget,
    StatusState, check_run_body, github_signature,
};
use serde_json::{Value, json};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use wiremock::matchers::{body_partial_json, header, method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

use crate::recorded::test_github;

const SHA: &str = "2222222222222222222222222222222222222222";

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/github")
        .join(name)
}

fn repo() -> RepoRef {
    RepoRef::parse("acme/app").unwrap()
}

fn token_answer(expires_in: time::Duration) -> Value {
    json!({
        "token": "ghs_test",
        "expires_at": (OffsetDateTime::now_utc() + expires_in).format(&Rfc3339).unwrap(),
        "permissions": {"checks": "write", "contents": "write"},
    })
}

/// A fake GitHub where the App is installed on acme/app as installation 42,
/// minting tokens that expire after `expires_in`; `mints` tokens are expected.
async fn github(expires_in: time::Duration, mints: u64) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/repos/acme/app/installation"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id": 42})))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/app/installations/42/access_tokens"))
        .respond_with(ResponseTemplate::new(201).set_body_json(token_answer(expires_in)))
        .expect(mints)
        .mount(&server)
        .await;
    server
}

fn status(state: StatusState) -> CommitStatus {
    CommitStatus {
        context: "hod/test (push)".into(),
        state,
        description: "running".into(),
        target_url: "https://hod.example.com/api/v1/orgs/acme/projects/app/runs/1/jobs/test".into(),
        external_id: "01a2-run/test".into(),
        started_at: None,
        completed_at: None,
    }
}

#[test]
fn the_jwt_is_rs256_signed_by_the_apps_key() {
    let f = test_github("http://127.0.0.1:1");
    let jwt = f.jwt();
    let parts: Vec<&str> = jwt.split('.').collect();
    assert_eq!(parts.len(), 3);
    let header: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[0]).unwrap()).unwrap();
    assert_eq!(header["alg"], "RS256");
    let claims: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[1]).unwrap()).unwrap();
    assert_eq!(
        claims["iss"], "Iv1.test",
        "the client ID, as GitHub recommends"
    );
    let now = OffsetDateTime::now_utc().unix_timestamp();
    let (iat, exp) = (
        claims["iat"].as_i64().unwrap(),
        claims["exp"].as_i64().unwrap(),
    );
    assert!(
        iat <= now - 59 && iat >= now - 65,
        "issued a minute ago: {iat} vs {now}"
    );
    assert!(
        exp > now && exp - now <= 600,
        "GitHub allows at most ten minutes: {exp}"
    );

    let public = std::fs::read(fixture("test-app-key.pub.der")).unwrap();
    aws_lc_rs::signature::UnparsedPublicKey::new(
        &aws_lc_rs::signature::RSA_PKCS1_2048_8192_SHA256,
        public,
    )
    .verify(
        format!("{}.{}", parts[0], parts[1]).as_bytes(),
        &URL_SAFE_NO_PAD.decode(parts[2]).unwrap(),
    )
    .expect("a valid signature");
}

#[test]
fn repos_on_this_forge() {
    let f = test_github("http://127.0.0.1:1");
    let r = f.repo_for_url("https://github.com/acme/app.git").unwrap();
    assert_eq!(r, repo());
    assert_eq!(f.repo_for_url("https://github.com/acme/app"), Some(repo()));
    assert!(
        f.repo_for_url("https://github.com.evil/acme/app.git")
            .is_none()
    );
    assert!(f.repo_for_url("https://gitlab.com/acme/app.git").is_none());
    assert!(f.repo_for_url("https://github.com/a/b/c.git").is_none());
    assert!(f.repo_for_url("https://github.com/../x.git").is_none());
    assert!(f.repo_for_url("https://github.com/acme/").is_none());
}

#[test]
fn a_key_that_isnt_rsa_is_refused() {
    let app = GitHubApp {
        client_secret: None,
        app_id: "1".into(),
        client_id: String::new(),
        private_key: "not a key".into(),
        webhook_secret: "hush-hush".into(),
        url: "https://github.com".into(),
    };
    let e = GitHub::new(&app).err().unwrap();
    assert!(e.contains("private key"), "{e}");
    let debug = format!("{app:?}");
    assert!(
        !debug.contains("not a key") && !debug.contains("hush-hush"),
        "{debug}"
    );
}

#[tokio::test]
async fn tokens_are_minted_once_and_reused() {
    let server = github(time::Duration::hours(1), 1).await;
    let f = test_github(&server.uri());
    assert_eq!(f.token(&repo()).await.unwrap(), "ghs_test");
    assert_eq!(f.token(&repo()).await.unwrap(), "ghs_test");
    // Both calls to GitHub authenticated as the App, with a JWT.
    for r in server.received_requests().await.unwrap() {
        let auth = r.headers.get("authorization").unwrap().to_str().unwrap();
        assert!(auth.starts_with("Bearer ey"), "{auth}");
        assert_eq!(r.headers.get("x-github-api-version").unwrap(), "2022-11-28");
        assert!(
            r.headers.get("user-agent").is_some(),
            "GitHub refuses requests without one"
        );
    }
}

#[tokio::test]
async fn a_token_about_to_expire_is_replaced() {
    let server = github(time::Duration::minutes(2), 2).await;
    let f = test_github(&server.uri());
    f.token(&repo()).await.unwrap();
    f.token(&repo()).await.unwrap();
}

#[tokio::test]
async fn a_repository_without_the_app_is_a_permanent_error() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/repos/acme/app/installation"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;
    let f = test_github(&server.uri());
    let e = f.token(&repo()).await.unwrap_err();
    assert!(!e.retryable);
    assert!(e.message.contains("isn't installed on acme/app"), "{e}");
}

#[tokio::test]
async fn a_repository_without_the_app_is_read_without_a_credential() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/repos/acme/app/installation"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;
    let f = test_github(&server.uri());
    assert_eq!(
        f.git_auth(&repo()).await.unwrap(),
        None,
        "public repositories still work"
    );
}

fn repository_answer(id: i64, full_name: &str) -> Value {
    json!({
        "id": id,
        "full_name": full_name,
        "default_branch": "main",
        "clone_url": format!("https://github.com/{full_name}.git"),
    })
}

/// Where the App is installed, the lookup uses its token; by ID, it finds a
/// renamed repository; the answer isn't kept, as a kept name may be one a
/// new repository has taken since.
#[tokio::test]
async fn repositories_are_looked_up_with_the_apps_token() {
    let server = github(time::Duration::hours(1), 1).await;
    Mock::given(method("GET"))
        .and(path("/repositories/7"))
        .and(header("authorization", "Bearer ghs_test"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(repository_answer(7, "acme/renamed")),
        )
        .expect(2)
        .mount(&server)
        .await;
    let f = test_github(&server.uri());
    for _ in 0..2 {
        let r = f.repository(&repo(), Some(7)).await.unwrap().unwrap();
        assert_eq!((r.id, r.name.to_string()), (7, "acme/renamed".into()));
        assert_eq!(r.clone_url, "https://github.com/acme/renamed.git");
        assert_eq!(r.default_branch, "main");
    }
}

/// Without the App, the lookup goes without a credential, as anyone can
/// read a public repository, and the answer is kept for a while, within
/// GitHub's unauthenticated rate limit; a repository GitHub doesn't show is
/// `None`.
#[tokio::test]
async fn a_repository_without_the_app_is_looked_up_without_a_credential() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/repos/acme/app/installation"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/acme/app"))
        .respond_with(|r: &Request| {
            assert!(!r.headers.contains_key("authorization"), "{:?}", r.headers);
            ResponseTemplate::new(200).set_body_json(repository_answer(9, "acme/app"))
        })
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/acme/gone"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;
    let f = test_github(&server.uri());
    for _ in 0..2 {
        let r = f.repository(&repo(), None).await.unwrap().unwrap();
        assert_eq!((r.id, r.name.to_string()), (9, "acme/app".into()));
    }
    let gone = RepoRef::parse("acme/gone").unwrap();
    assert_eq!(f.repository(&gone, None).await.unwrap(), None);
}

#[tokio::test]
async fn a_reinstalled_app_is_found_again() {
    let server = MockServer::start().await;
    // The first lookup finds installation 42, which is gone by the time a
    // token is minted; the second finds the new one, 43.
    Mock::given(method("GET"))
        .and(path("/repos/acme/app/installation"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id": 42})))
        .up_to_n_times(1)
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/acme/app/installation"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id": 43})))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/app/installations/42/access_tokens"))
        .respond_with(ResponseTemplate::new(404))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/app/installations/43/access_tokens"))
        .respond_with(
            ResponseTemplate::new(201).set_body_json(token_answer(time::Duration::hours(1))),
        )
        .expect(1)
        .mount(&server)
        .await;
    let f = test_github(&server.uri());
    assert_eq!(f.token(&repo()).await.unwrap(), "ghs_test");
}

#[tokio::test]
async fn git_authenticates_as_the_installation_for_that_account_only() {
    let server = github(time::Duration::hours(1), 1).await;
    let f = test_github(&server.uri());
    assert!(f.proxies_git());
    let auth = f.git_auth(&repo()).await.unwrap().unwrap();
    assert_eq!(auth.url, "https://github.com/acme");
    let basic = auth.authorization.strip_prefix("Basic ").unwrap();
    assert_eq!(STANDARD.decode(basic).unwrap(), b"x-access-token:ghs_test");
}

#[tokio::test]
async fn the_credential_goes_to_the_accounts_clone_urls_only() {
    let server = github(time::Duration::hours(1), 1).await;
    let f = test_github(&server.uri());
    let auth = f.git_auth(&repo()).await.unwrap().unwrap();
    let want = Some(format!("Authorization: {}", auth.authorization));
    // The forms clone URLs come in: from payloads (`.git`), and typed.
    for url in [
        "https://github.com/acme/app.git",
        "https://github.com/acme/app",
        "https://github.com/acme/app.git/info/refs?service=git-upload-pack",
    ] {
        assert_eq!(auth.header_for(url), want, "{url}");
    }
    for url in [
        "https://github.com/acme-evil/app.git",
        "https://github.com/other/app.git",
        "https://gist.github.com/acme/app.git",
        "http://github.com/acme/app.git",
    ] {
        assert_eq!(auth.header_for(url), None, "{url}");
    }
}

#[tokio::test]
async fn check_runs_are_created_then_updated() {
    let server = github(time::Duration::hours(1), 1).await;
    Mock::given(method("POST"))
        .and(path("/repos/acme/app/check-runs"))
        .and(header("authorization", "Bearer ghs_test"))
        .and(body_partial_json(json!({
            "name": "test (push)",
            "head_sha": SHA,
            "status": "queued",
            "external_id": "01a2-run/test",
        })))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({"id": 7})))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("PATCH"))
        .and(path("/repos/acme/app/check-runs/7"))
        .and(body_partial_json(
            json!({"status": "completed", "conclusion": "failure"}),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id": 7})))
        .expect(1)
        .mount(&server)
        .await;
    let f = test_github(&server.uri());
    let id = f
        .set_status(&repo(), SHA, &status(StatusState::Pending), None)
        .await
        .unwrap();
    assert_eq!(id.as_deref(), Some("7"));
    let id = f
        .set_status(&repo(), SHA, &status(StatusState::Failure), Some("7"))
        .await
        .unwrap();
    assert_eq!(id.as_deref(), Some("7"));
}

#[tokio::test]
async fn a_check_run_that_is_gone_is_made_again() {
    let server = github(time::Duration::hours(1), 1).await;
    Mock::given(method("PATCH"))
        .and(path("/repos/acme/app/check-runs/7"))
        .respond_with(ResponseTemplate::new(404))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/repos/acme/app/check-runs"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({"id": 8})))
        .expect(1)
        .mount(&server)
        .await;
    let f = test_github(&server.uri());
    let id = f
        .set_status(&repo(), SHA, &status(StatusState::Success), Some("7"))
        .await
        .unwrap();
    assert_eq!(id.as_deref(), Some("8"));
}

#[tokio::test]
async fn refused_check_runs_say_whether_to_retry() {
    for (code, retryable) in [(422, false), (403, true), (502, true)] {
        let server = github(time::Duration::hours(1), 1).await;
        Mock::given(method("POST"))
            .and(path("/repos/acme/app/check-runs"))
            .respond_with(ResponseTemplate::new(code).set_body_string("nope"))
            .mount(&server)
            .await;
        let f = test_github(&server.uri());
        let e = f
            .set_status(&repo(), SHA, &status(StatusState::Success), None)
            .await
            .unwrap_err();
        assert_eq!(e.retryable, retryable, "{code}: {e}");
    }
}

#[test]
fn check_run_bodies() {
    let t = |s: &str| OffsetDateTime::parse(s, &Rfc3339).unwrap();
    let running = CommitStatus {
        started_at: Some(t("2026-11-23T10:00:00.123Z")),
        ..status(StatusState::Pending)
    };
    insta::assert_json_snapshot!(check_run_body(SHA, &running), @r#"
    {
      "details_url": "https://hod.example.com/api/v1/orgs/acme/projects/app/runs/1/jobs/test",
      "external_id": "01a2-run/test",
      "head_sha": "2222222222222222222222222222222222222222",
      "name": "test (push)",
      "output": {
        "summary": "running\n\nhttps://hod.example.com/api/v1/orgs/acme/projects/app/runs/1/jobs/test",
        "title": "running"
      },
      "started_at": "2026-11-23T10:00:00Z",
      "status": "in_progress"
    }
    "#);
    let cancelled = CommitStatus {
        description: "cancelled".into(),
        target_url: "http://localhost:8090/x".into(),
        started_at: Some(t("2026-11-23T10:00:00Z")),
        completed_at: Some(t("2026-11-23T10:03:12Z")),
        ..status(StatusState::Cancelled)
    };
    insta::assert_json_snapshot!(check_run_body(SHA, &cancelled), @r#"
    {
      "completed_at": "2026-11-23T10:03:12Z",
      "conclusion": "cancelled",
      "external_id": "01a2-run/test",
      "head_sha": "2222222222222222222222222222222222222222",
      "name": "test (push)",
      "output": {
        "summary": "cancelled\n\nhttp://localhost:8090/x",
        "title": "cancelled"
      },
      "started_at": "2026-11-23T10:00:00Z",
      "status": "completed"
    }
    "#);
    for (state, conclusion) in [
        (StatusState::Success, "success"),
        (StatusState::Failure, "failure"),
        (StatusState::Error, "failure"),
        (StatusState::Skipped, "skipped"),
        (StatusState::TimedOut, "timed_out"),
    ] {
        assert_eq!(
            check_run_body(SHA, &status(state))["conclusion"],
            conclusion
        );
    }
    let pipeline = CommitStatus {
        context: "hod".into(),
        ..status(StatusState::Failure)
    };
    assert_eq!(check_run_body(SHA, &pipeline)["name"], "pipeline");
}

#[tokio::test]
async fn probe_names_the_app() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/app"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"slug": "hod-acme", "owner": {"login": "acme"}})),
        )
        .mount(&server)
        .await;
    let info = test_github(&server.uri()).probe().await.unwrap();
    assert_eq!(
        (info.version.as_str(), info.user.as_str()),
        ("App hod-acme", "acme")
    );
    let jwt = |r: &Request| {
        r.headers
            .get("authorization")
            .unwrap()
            .to_str()
            .unwrap()
            .to_string()
    };
    assert!(jwt(&server.received_requests().await.unwrap()[0]).starts_with("Bearer ey"));
}

#[tokio::test]
async fn the_install_link_names_the_apps_slug_asked_once() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/app"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"slug": "hod-acme", "owner": {"login": "acme"}})),
        )
        .expect(1)
        .mount(&server)
        .await;
    let gh = test_github(&server.uri());
    gh.probe().await.unwrap();
    // The probe at startup said the slug: no second GET /app.
    for _ in 0..2 {
        assert_eq!(
            gh.install_url().await.unwrap().as_deref(),
            Some("https://github.com/apps/hod-acme/installations/new")
        );
    }
}

#[tokio::test]
async fn the_apps_owner_and_its_installation_on_an_org() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/app"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "slug": "hod-acme",
            "owner": {"login": "acme", "id": 77, "type": "Organization"}
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/orgs/acme/installation"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id": 9})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/orgs/other/installation"))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({"message": "Not Found"})))
        .mount(&server)
        .await;
    let gh = test_github(&server.uri());
    assert_eq!(
        gh.app_owner().await.unwrap(),
        hod_forge::AppOwner {
            slug: "hod-acme".into(),
            login: "acme".into(),
            id: 77,
            organization: true,
        }
    );
    assert!(gh.installed_on_org("acme").await.unwrap());
    assert!(!gh.installed_on_org("other").await.unwrap());
}

#[tokio::test]
async fn an_app_a_user_owns_is_not_an_orgs() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/app"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "slug": "mine",
            "owner": {"login": "octo", "id": 4242, "type": "User"}
        })))
        .mount(&server)
        .await;
    let owner = test_github(&server.uri()).app_owner().await.unwrap();
    assert!(!owner.organization);
    assert_eq!(owner.id, 4242);
}

// --- Webhooks ---

fn headers(event: &str, body: &[u8], secret: &str) -> HeaderMap {
    let mut h = HeaderMap::new();
    h.insert("x-github-event", event.parse().unwrap());
    h.insert(
        "x-github-delivery",
        "72d3162e-cc78-11e3-81ab-4c9367dc0958".parse().unwrap(),
    );
    h.insert(
        "x-hub-signature-256",
        github_signature(secret, body).parse().unwrap(),
    );
    h
}

fn payload(name: &str) -> Value {
    serde_json::from_slice(&std::fs::read(fixture(&format!("{name}.json"))).unwrap()).unwrap()
}

fn parse(event: &str, p: &Value) -> Hook {
    let f = test_github("http://127.0.0.1:1");
    f.parse(event, &serde_json::to_vec(p).unwrap()).unwrap()
}

fn ignored(h: Hook) -> String {
    match h {
        Hook::Ignore(why) => why,
        other => panic!("not ignored: {other:?}"),
    }
}

#[test]
fn signatures() {
    let f = test_github("http://127.0.0.1:1");
    let body = br#"{"zen":"Keep it logically awesome."}"#;
    f.verify(&headers("ping", body, "secret"), body).unwrap();
    assert_eq!(
        f.event_name(&headers("ping", body, "secret")).unwrap(),
        "ping"
    );
    assert_eq!(
        f.delivery_id(&headers("ping", body, "secret")).unwrap(),
        "72d3162e-cc78-11e3-81ab-4c9367dc0958"
    );
    assert!(
        f.verify(&headers("ping", body, "other secret"), body)
            .is_err()
    );
    assert!(
        f.verify(&headers("ping", body, "secret"), b"{}").is_err(),
        "another body"
    );
    let mut h = headers("ping", body, "secret");
    let short = github_signature("secret", body)[..39].to_string();
    h.insert("x-hub-signature-256", short.parse().unwrap());
    assert!(
        f.verify(&h, body).is_err(),
        "the right signature, cut short"
    );
    h.remove("x-hub-signature-256");
    assert!(f.verify(&h, body).is_err(), "unsigned");
    // The legacy SHA-1 header alone isn't enough.
    h.insert("x-hub-signature", "sha1=0000".parse().unwrap());
    assert!(f.verify(&h, body).is_err());
}

#[test]
fn pushes() {
    let mut p = payload("push-new-branch");
    // A branch that already existed: compared with the commit before.
    p["created"] = false.into();
    p["before"] = "1".repeat(40).into();
    let Hook::Run(r) = parse("push", &p) else {
        panic!("not a run")
    };
    assert_eq!(r.diff, DiffBase::Before("1".repeat(40)));
    assert_eq!(r.event.before_sha, "1".repeat(40));
    assert!(!r.peel_tag);

    // A tag: peeled, since an annotated tag's ref names the tag object.
    p["ref"] = "refs/tags/v1.0.0".into();
    let Hook::Run(r) = parse("push", &p) else {
        panic!("not a run")
    };
    assert_eq!(
        (r.event.r#type.as_str(), r.event.tag.as_str()),
        ("tag", "v1.0.0")
    );
    assert!(r.peel_tag);
    assert_eq!(r.diff, DiffBase::None);

    p["ref"] = "refs/heads/gone".into();
    p["deleted"] = true.into();
    assert_eq!(ignored(parse("push", &p)), "refs/heads/gone was deleted");
}

#[test]
fn pull_requests_from_forks_are_ignored() {
    let mut p = payload("pull-request-opened");
    p["pull_request"]["head"]["repo"]["id"] = 1.into();
    assert!(ignored(parse("pull_request", &p)).contains("forks"));
    // The fork was deleted.
    p["pull_request"]["head"]["repo"] = Value::Null;
    assert!(ignored(parse("pull_request", &p)).contains("forks"));
}

#[test]
fn rerunning_one_of_hods_check_runs() {
    let mut p = payload("check-run-rerequested");
    p["check_run"]["external_id"] = "01a2-run/build".into();
    let Hook::Rerun(r) = parse("check_run", &p) else {
        panic!("not a rerun")
    };
    assert_eq!(r.repo.name.to_string(), "github/hello-world");
    assert_eq!(
        r.target,
        RerunTarget::Job {
            run: "01a2-run".into(),
            job: "build".into()
        }
    );
}

/// `n` repositories of installation `owner`, from the recorded entry:
/// `owner/repo-<first>` onward, IDs from `first`; every tenth archived
/// and every third private.
fn repository_page(owner: &str, first: i64, n: i64, total: i64) -> Value {
    let entry: Value = serde_json::from_str(
        &std::fs::read_to_string(fixture("api/installation-repository.json")).unwrap(),
    )
    .unwrap();
    let repositories: Vec<Value> = (first..first + n)
        .map(|i| {
            let mut r = entry.clone();
            r["id"] = i.into();
            r["name"] = format!("repo-{i:03}").into();
            r["full_name"] = format!("{owner}/repo-{i:03}").into();
            r["clone_url"] = format!("https://github.com/{owner}/repo-{i:03}.git").into();
            r["private"] = (i % 3 == 0).into();
            r["archived"] = (i % 10 == 0).into();
            r
        })
        .collect();
    json!({
        "total_count": total,
        "repository_selection": "selected",
        "repositories": repositories,
    })
}

/// A fake GitHub with the recorded installations (42 active, 43
/// suspended), installation 42 seeing 150 repositories over two pages.
async fn app_with_repositories() -> MockServer {
    let server = MockServer::start().await;
    let installations: Value = serde_json::from_str(
        &std::fs::read_to_string(fixture("api/app-installations.json")).unwrap(),
    )
    .unwrap();
    Mock::given(method("GET"))
        .and(path("/app/installations"))
        .and(wiremock::matchers::query_param("per_page", "100"))
        .respond_with(ResponseTemplate::new(200).set_body_json(installations))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/app/installations/42/access_tokens"))
        .respond_with(
            ResponseTemplate::new(201).set_body_json(token_answer(time::Duration::hours(1))),
        )
        .mount(&server)
        .await;
    // A suspended installation's tokens are refused: never asked for.
    Mock::given(method("POST"))
        .and(path("/app/installations/43/access_tokens"))
        .respond_with(ResponseTemplate::new(403))
        .expect(0)
        .mount(&server)
        .await;
    for (page, first, n) in [("1", 1, 100), ("2", 101, 50)] {
        Mock::given(method("GET"))
            .and(path("/installation/repositories"))
            .and(wiremock::matchers::query_param("per_page", "100"))
            .and(wiremock::matchers::query_param("page", page))
            .and(header("authorization", "Bearer ghs_test"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(repository_page("acme", first, n, 150)),
            )
            .mount(&server)
            .await;
    }
    server
}

/// How many requests went to `p`.
async fn asked(server: &MockServer, p: &str) -> usize {
    server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|r| r.url.path() == p)
        .count()
}

#[tokio::test]
async fn the_apps_repositories_are_listed_page_by_page() {
    let server = app_with_repositories().await;
    let gh = test_github(&server.uri());
    let listed = gh.app_repositories(false).await.unwrap();
    assert!(listed.failed.is_empty());
    let repos = listed.repos;
    assert_eq!(repos.len(), 150);
    // Sorted by name, with what the recorded entries say.
    let first = &repos[0];
    assert_eq!(
        (first.id, first.full_name.as_str(), first.clone_url.as_str()),
        (1, "acme/repo-001", "https://github.com/acme/repo-001.git")
    );
    let r30 = repos.iter().find(|r| r.id == 30).unwrap();
    assert!(r30.private && r30.archived);
    assert!(!repos[0].private && !repos[0].archived);
    assert_eq!(asked(&server, "/installation/repositories").await, 2);

    // Kept for a minute: no more requests.
    assert_eq!(gh.app_repositories(false).await.unwrap().repos, repos);
    assert_eq!(asked(&server, "/app/installations").await, 1);
    // Fresh asks again.
    gh.app_repositories(true).await.unwrap();
    assert_eq!(asked(&server, "/app/installations").await, 2);
    assert_eq!(asked(&server, "/installation/repositories").await, 4);
    // One token, reused.
    assert_eq!(
        asked(&server, "/app/installations/42/access_tokens").await,
        1
    );
}

#[tokio::test]
async fn a_listed_repositorys_installation_is_remembered() {
    let server = app_with_repositories().await;
    let gh = test_github(&server.uri());
    gh.app_repositories(false).await.unwrap();
    // Its token comes without GET /repos/{owner}/{name}/installation.
    let token = gh
        .token(&RepoRef::parse("acme/repo-007").unwrap())
        .await
        .unwrap();
    assert_eq!(token, "ghs_test");
    assert_eq!(asked(&server, "/repos/acme/repo-007/installation").await, 0);
}

#[tokio::test]
async fn an_installation_gone_since_it_was_listed_is_left_out() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/app/installations"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([{"id": 42}])))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/app/installations/42/access_tokens"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;
    let gh = test_github(&server.uri());
    assert_eq!(
        gh.app_repositories(false).await.unwrap(),
        hod_forge::AppRepos::default()
    );
}

#[tokio::test]
async fn an_installation_that_fails_is_named_and_the_others_listed() {
    let server = app_with_repositories().await;
    // Another installation, whose token GitHub refuses.
    Mock::given(method("GET"))
        .and(path("/app/installations"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {"id": 42, "account": {"login": "acme"}},
            {"id": 44, "account": {"login": "other"}},
        ])))
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/app/installations/44/access_tokens"))
        .respond_with(ResponseTemplate::new(403).set_body_string("no"))
        .mount(&server)
        .await;
    let gh = test_github(&server.uri());
    let listed = gh.app_repositories(false).await.unwrap();
    assert_eq!(listed.repos.len(), 150);
    assert_eq!(listed.failed.len(), 1);
    assert_eq!(listed.failed[0].account, "other");
    assert!(
        listed.failed[0].reason.contains("403 Forbidden"),
        "{}",
        listed.failed[0].reason
    );
}

#[tokio::test]
async fn nothing_listed_is_an_error() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/app/installations"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!([{"id": 44, "account": {"login": "other"}}])),
        )
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/app/installations/44/access_tokens"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;
    let gh = test_github(&server.uri());
    let e = gh.app_repositories(false).await.unwrap_err();
    assert!(e.message.contains("500"), "{}", e.message);
}

#[tokio::test]
async fn a_refused_list_says_why() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/app/installations"))
        .respond_with(ResponseTemplate::new(401).set_body_string("bad JWT"))
        .mount(&server)
        .await;
    let gh = test_github(&server.uri());
    let e = gh.app_repositories(false).await.unwrap_err();
    assert!(e.retryable);
    assert!(
        e.message
            .starts_with("listing the GitHub App's installations: 401 Unauthorized: bad JWT"),
        "{}",
        e.message
    );
}

#[tokio::test]
async fn the_setup_names_the_app() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/app"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"slug": "hod-acme"})))
        .mount(&server)
        .await;
    let gh = test_github(&server.uri());
    assert_eq!(
        gh.setup().await.unwrap(),
        hod_forge::ForgeSetup::App {
            slug: "hod-acme".into(),
            install_url: "https://github.com/apps/hod-acme/installations/new".into(),
        }
    );
}

#[test]
fn installation_events_name_their_repositories() {
    let mut p = payload("installation-repositories-added");
    p["repository_selection"] = "all".into();
    let Hook::Repositories(r) = parse("installation_repositories", &p) else {
        panic!("not repositories")
    };
    assert_eq!(r.selection, hod_forge::Selection::All);
    assert_eq!(r.added[0].name.to_string(), "Codertocat/Space");
    // Other actions need nothing.
    p["action"] = "renamed".into();
    assert!(ignored(parse("installation_repositories", &p)).contains("renamed"));
    let mut p = payload("installation-created");
    p["action"] = "transferred".into();
    assert!(ignored(parse("installation", &p)).contains("transferred"));
}

#[tokio::test]
async fn a_lost_repository_is_looked_up_again() {
    let server = app_with_repositories().await;
    Mock::given(method("GET"))
        .and(path("/repos/acme/repo-007/installation"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;
    let gh = test_github(&server.uri());
    gh.app_repositories(false).await.unwrap();
    let repo = RepoRef::parse("acme/repo-007").unwrap();
    gh.token(&repo).await.unwrap();
    // GitHub said the App lost it: its installation is asked for again.
    gh.forget(std::slice::from_ref(&repo), None);
    assert!(gh.token(&repo).await.is_err());
    assert_eq!(asked(&server, "/repos/acme/repo-007/installation").await, 1);
    // An uninstalled account: all its repositories, and the listed ones.
    gh.forget(&[], Some("ACME"));
    let other = RepoRef::parse("acme/repo-008").unwrap();
    assert!(gh.token(&other).await.is_err());
}
