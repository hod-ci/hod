//! The GitLab commit status client against a fake GitLab (wiremock).

use kiln_forge::{CommitStatus, Forge, GitLab, RepoRef, StatusState};
use serde_json::json;
use wiremock::matchers::{body_json, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const SHA: &str = "2222222222222222222222222222222222222222";

fn status(state: StatusState, started: bool) -> CommitStatus {
    CommitStatus {
        context: "kiln/test".into(),
        state,
        description: "d".into(),
        target_url: "http://kiln.test/x".into(),
        external_id: String::new(),
        started_at: started.then(time::OffsetDateTime::now_utc),
        completed_at: None,
    }
}

fn gitlab(url: &str) -> GitLab {
    GitLab::new(url, "tok", Some("secret"), None).unwrap()
}

/// A project in a subgroup: its path is URL-encoded in the API's URLs.
fn repo() -> RepoRef {
    RepoRef {
        owner: "group/sub".into(),
        name: "app".into(),
    }
}

#[tokio::test]
async fn states_map_to_gitlabs() {
    for (state, started, want) in [
        (StatusState::Pending, false, "pending"),
        (StatusState::Pending, true, "running"),
        (StatusState::Success, true, "success"),
        (StatusState::Failure, true, "failed"),
        (StatusState::Error, true, "failed"),
        (StatusState::TimedOut, true, "failed"),
        (StatusState::Cancelled, true, "canceled"),
        (StatusState::Skipped, false, "skipped"),
    ] {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(format!(
                "/api/v4/projects/group%2Fsub%2Fapp/statuses/{SHA}"
            )))
            .and(header("private-token", "tok"))
            .and(body_json(json!({
                "state": want,
                "name": "kiln/test",
                "description": "d",
                "target_url": "http://kiln.test/x"
            })))
            .respond_with(ResponseTemplate::new(201))
            .expect(1)
            .mount(&server)
            .await;
        gitlab(&server.uri())
            .set_status(&repo(), SHA, &status(state, started), None)
            .await
            .unwrap_or_else(|e| panic!("{state:?}: {e}"));
    }
}

#[tokio::test]
async fn the_same_state_again_is_not_an_error() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(400).set_body_json(
                json!({"message": "Cannot transition status via :run from :running"}),
            ),
        )
        .mount(&server)
        .await;
    gitlab(&server.uri())
        .set_status(&repo(), SHA, &status(StatusState::Pending, true), None)
        .await
        .unwrap();
}

#[tokio::test]
async fn errors_say_whether_to_retry() {
    for (code, retryable) in [
        (500, true),
        (429, true),
        (409, true),
        (401, true),
        (400, false),
        (404, false),
        (422, false),
    ] {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(code).set_body_string("nope"))
            .mount(&server)
            .await;
        let e = gitlab(&server.uri())
            .set_status(&repo(), SHA, &status(StatusState::Success, true), None)
            .await
            .unwrap_err();
        assert_eq!(e.retryable, retryable, "{code}: {e}");
    }
}

#[tokio::test]
async fn probe_reads_the_version_and_the_tokens_user() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v4/version"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"version": "19.6.2"})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v4/user"))
        .and(header("private-token", "tok"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"username": "kiln"})))
        .mount(&server)
        .await;
    let info = gitlab(&server.uri()).probe().await.unwrap();
    assert_eq!(
        (info.version.as_str(), info.user.as_str()),
        ("19.6.2", "kiln")
    );
}
