//! The Forgejo commit status client against a fake Forgejo (wiremock).

use hod_forge::{CommitStatus, Forge, Forgejo, RepoRef, StatusState};
use serde_json::json;
use wiremock::matchers::{body_json, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const SHA: &str = "2222222222222222222222222222222222222222";

fn status(state: StatusState) -> CommitStatus {
    CommitStatus {
        context: "hod/test".into(),
        state,
        description: "running".into(),
        target_url: "http://hod.test/x".into(),
        external_id: String::new(),
        started_at: None,
        completed_at: None,
    }
}

fn repo() -> RepoRef {
    RepoRef::parse("hod/hod").unwrap()
}

async fn mock_version(server: &MockServer, version: &str) {
    Mock::given(method("GET"))
        .and(path("/api/v1/version"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"version": version})))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/user"))
        .and(header("authorization", "token tok"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"login": "hod"})))
        .mount(server)
        .await;
}

#[tokio::test]
async fn posts_a_status() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(format!("/api/v1/repos/hod/hod/statuses/{SHA}")))
        .and(header("authorization", "token tok"))
        .and(body_json(json!({
            "context": "hod/test",
            "state": "pending",
            "description": "running",
            "target_url": "http://hod.test/x"
        })))
        .respond_with(ResponseTemplate::new(201))
        .expect(1)
        .mount(&server)
        .await;
    let f = Forgejo::new(&server.uri(), "tok", "secret");
    f.set_status(&repo(), SHA, &status(StatusState::Pending), None)
        .await
        .unwrap();
}

#[tokio::test]
async fn errors_say_whether_to_retry() {
    for (code, retryable) in [
        (500, true),
        (502, true),
        (429, true),
        (401, true),
        (404, false),
        (422, false),
    ] {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(code).set_body_string("nope"))
            .mount(&server)
            .await;
        let f = Forgejo::new(&server.uri(), "tok", "secret");
        let e = f
            .set_status(&repo(), SHA, &status(StatusState::Success), None)
            .await
            .unwrap_err();
        assert_eq!(e.retryable, retryable, "{code}: {e}");
        assert!(e.message.starts_with(&code.to_string()), "{e}");
    }
    // Nothing listening: retry.
    let f = Forgejo::new("http://127.0.0.1:9", "tok", "secret");
    let e = f
        .set_status(&repo(), SHA, &status(StatusState::Success), None)
        .await
        .unwrap_err();
    assert!(e.retryable, "{e}");
}

#[tokio::test]
async fn skipped_becomes_success_before_forgejo_16() {
    for (version, want) in [
        ("17.0.1+gitea-1.22.0", "skipped"),
        ("15.0.0+gitea-1.22.0", "success"),
    ] {
        let server = MockServer::start().await;
        mock_version(&server, version).await;
        Mock::given(method("POST"))
            .and(body_json(json!({
                "context": "hod/test",
                "state": want,
                "description": "running",
                "target_url": "http://hod.test/x"
            })))
            .respond_with(ResponseTemplate::new(201))
            .expect(1)
            .mount(&server)
            .await;
        let f = Forgejo::new(&server.uri(), "tok", "secret");
        let info = f.probe().await.unwrap();
        assert_eq!(
            (info.version.as_str(), info.user.as_str()),
            (version, "hod")
        );
        f.set_status(&repo(), SHA, &status(StatusState::Skipped), None)
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn cancelled_and_timed_out_are_failures_on_forgejo() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(body_json(json!({
            "context": "hod/test",
            "state": "failure",
            "description": "running",
            "target_url": "http://hod.test/x"
        })))
        .respond_with(ResponseTemplate::new(201))
        .expect(2)
        .mount(&server)
        .await;
    let f = Forgejo::new(&server.uri(), "tok", "secret");
    for state in [StatusState::Cancelled, StatusState::TimedOut] {
        let posted = f.set_status(&repo(), SHA, &status(state), None).await;
        assert_eq!(posted, Ok(None), "commit statuses have no ID to keep");
    }
}

#[tokio::test]
async fn probe_reports_a_refused_token() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/version"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"version": "17.0.0"})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/user"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&server)
        .await;
    let f = Forgejo::new(&server.uri(), "tok", "secret");
    let e = f.probe().await.unwrap_err();
    assert!(e.message.contains("HOD_FORGEJO_TOKEN"), "{e}");
}

#[tokio::test]
async fn the_setup_names_the_webhooks_events() {
    let f = Forgejo::new("https://forge.test", "tok", "secret");
    assert_eq!(
        f.setup().await.unwrap(),
        hod_forge::ForgeSetup::Webhook {
            url: "https://forge.test".into(),
            events: vec!["push", "pull_request"],
            auth: Vec::new(),
        }
    );
}
