//! Adding repositories as projects before their first run
//! (`POST /orgs/{org}/projects`, design/connect-repository.md section 3),
//! against the fake forge. Skipped when no Postgres is available.

use std::sync::Arc;

use hod_api::{AuditPage, CreatedProject, Problem};
use hod_server::testing::{
    GitRepo, TEST_INSTALL_URL, TEST_TOKEN, TestForge, TestOptions, TestServer,
};
use reqwest::StatusCode;
use serde_json::json;

async fn add(s: &TestServer, body: serde_json::Value) -> reqwest::Response {
    hod_tls::client()
        .post(format!("{}/api/v1/orgs/acme/projects", s.url))
        .bearer_auth(TEST_TOKEN)
        .json(&body)
        .send()
        .await
        .unwrap()
}

/// `r`'s project, checking it answered `status`.
async fn added(r: reqwest::Response, status: StatusCode) -> CreatedProject {
    let got = r.status();
    let text = r.text().await.unwrap();
    assert_eq!(got, status, "{text}");
    serde_json::from_str(&text).unwrap()
}

async fn on(forge: Arc<TestForge>) -> Option<TestServer> {
    TestServer::start_opts(TestOptions {
        forge: Some(forge),
        ..Default::default()
    })
    .await
}

#[tokio::test]
async fn a_forge_repository_becomes_a_project_once() {
    let forge = TestForge::new();
    let Some(s) = on(forge.clone()).await else {
        return;
    };
    // No pipeline file yet: the project comes first.
    let _repo = forge.repo("acme", "site", &[("README", "hi")]);
    let url = forge.clone_url("acme", "site");

    let r = add(&s, json!({"repo_url": url, "public": true})).await;
    assert_eq!(
        r.headers()["location"],
        "/api/v1/orgs/acme/projects/site",
        "{r:?}"
    );
    let first = added(r, StatusCode::CREATED).await;
    assert!(first.created);
    assert_eq!(
        first.webhook_url,
        Some(format!("{}/api/v1/orgs/acme/webhooks/forgejo", s.url))
    );
    let p = &first.project;
    assert_eq!(
        (p.name.as_str(), p.default_branch.as_str(), p.public),
        ("site", "trunk", true)
    );
    let f = p.forge.as_ref().unwrap();
    assert_eq!(
        (f.kind.as_str(), f.repo.as_str(), f.repo_id.clone()),
        (
            "forgejo",
            "acme/site",
            forge.repo_id("acme", "site").to_string()
        )
    );

    // Again, by another URL of it and asking for private: the same project,
    // left public.
    let again = add(
        &s,
        json!({"repo_url": url.strip_suffix(".git").unwrap(), "public": false}),
    )
    .await;
    let again = added(again, StatusCode::OK).await;
    assert!(!again.created);
    assert_eq!(
        (again.project.name.as_str(), again.project.public),
        ("site", true)
    );

    // One audit row, for the one that made it.
    let audit: AuditPage = hod_tls::client()
        .get(format!(
            "{}/api/v1/orgs/acme/audit?action=ProjectAdd",
            s.url
        ))
        .bearer_auth(TEST_TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(audit.events.len(), 1);
    assert_eq!(audit.events[0].target, "site");
    assert_eq!(audit.events[0].details["public"], true);

    // Its secrets can be stored before any run.
    let r = hod_tls::client()
        .put(format!(
            "{}/api/v1/orgs/acme/projects/site/secrets/DEPLOY_TOKEN",
            s.url
        ))
        .bearer_auth(TEST_TOKEN)
        .json(&json!({"value": "deploy-value-0123456789"}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::CREATED);
}

#[tokio::test]
async fn a_url_on_no_forge_is_found_by_its_url() {
    let Some(s) = TestServer::start().await else {
        return;
    };
    let repo = GitRepo::new("plain", &[("README", "hi")]);
    let first = added(
        add(&s, json!({"repo_url": repo.url()})).await,
        StatusCode::CREATED,
    )
    .await;
    assert!(first.created && !first.project.public);
    assert_eq!(first.project.default_branch, "trunk");
    assert!(first.project.forge.is_none() && first.webhook_url.is_none());
    let again = added(
        add(&s, json!({"repo_url": repo.url()})).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(
        (again.created, again.project.name),
        (false, first.project.name)
    );

    // One that can't be read isn't added.
    let r = add(&s, json!({"repo_url": "file:///nonexistent/hod-repo"})).await;
    assert_eq!(r.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let r = add(&s, json!({"repo_url": "  "})).await;
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn a_github_repository_the_app_cant_see_gets_the_install_link() {
    let forge = TestForge::github();
    let Some(s) = on(forge.clone()).await else {
        return;
    };
    let r = add(&s, json!({"repo_url": forge.clone_url("acme", "hidden")})).await;
    assert_eq!(r.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let p: Problem = r.json().await.unwrap();
    assert_eq!(p.code.as_deref(), Some("not_installed"));
    assert_eq!(p.install_url.as_deref(), Some(TEST_INSTALL_URL));
    assert!(
        p.detail.contains("the GitHub App can't see acme/hidden"),
        "{}",
        p.detail
    );
    let projects: hod_api::ProjectList = hod_tls::client()
        .get(format!("{}/api/v1/orgs/acme/projects", s.url))
        .bearer_auth(TEST_TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(projects.projects.is_empty());

    // Once the App can see it, it is added.
    let _repo = forge.repo("acme", "hidden", &[("README", "hi")]);
    let r = add(&s, json!({"repo_url": forge.clone_url("acme", "hidden")})).await;
    let p = added(r, StatusCode::CREATED).await;
    assert_eq!(p.project.forge.unwrap().kind, "github");
    assert_eq!((p.install_url, p.webhook_url), (None, None));

    // A public repository the App isn't installed on is read without it:
    // it is added, with the install page, since its pushes reach nobody.
    let _public = forge.repo("acme", "public", &[("README", "hi")]);
    forge
        .no_installation
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let r = add(&s, json!({"repo_url": forge.clone_url("acme", "public")})).await;
    let p = added(r, StatusCode::CREATED).await;
    assert_eq!(p.install_url.as_deref(), Some(TEST_INSTALL_URL));
}

async fn get<T: serde::de::DeserializeOwned>(s: &TestServer, path: &str) -> T {
    let r = hod_tls::client()
        .get(format!("{}/api/v1{path}", s.url))
        .bearer_auth(TEST_TOKEN)
        .send()
        .await
        .unwrap();
    let status = r.status();
    let text = r.text().await.unwrap();
    assert_eq!(status, StatusCode::OK, "GET {path}: {text}");
    serde_json::from_str(&text).unwrap()
}

#[tokio::test]
async fn the_forges_say_how_to_connect_a_repository() {
    let github = TestForge::github();
    let forgejo = TestForge::new();
    let Some(s) = TestServer::start_opts(TestOptions {
        forge: Some(github.clone()),
        more_forges: vec![forgejo.clone()],
        ..Default::default()
    })
    .await
    else {
        return;
    };
    let forges: hod_api::OrgForges = get(&s, "/orgs/acme/forges").await;
    assert_eq!(
        forges.github,
        Some(hod_api::GitHubForge {
            app_slug: Some("hod-test".into()),
            install_url: Some(TEST_INSTALL_URL.into()),
            webhook_url: format!("{}/api/v1/orgs/acme/webhooks/github", s.url),
            note: None,
        })
    );
    let f = forges.forgejo.unwrap();
    assert_eq!(
        (f.webhook_url, f.events),
        (
            format!("{}/api/v1/orgs/acme/webhooks/forgejo", s.url),
            vec!["push".to_string(), "pull_request".to_string()]
        )
    );
    assert!(forges.gitlab.is_none());

    // GitHub doesn't say what the App is called: the others still answer,
    // and GitHub's entry says why it has no install page.
    github
        .setup_fails
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let forges: hod_api::OrgForges = get(&s, "/orgs/acme/forges").await;
    let gh = forges.github.unwrap();
    assert_eq!((gh.app_slug, gh.install_url), (None, None));
    assert_eq!(
        gh.webhook_url,
        format!("{}/api/v1/orgs/acme/webhooks/github", s.url)
    );
    assert!(gh.note.unwrap().contains("401 Unauthorized"));
    assert!(forges.forgejo.is_some());

    // No forges: an empty answer, and no GitHub repositories to list.
    let Some(bare) = TestServer::start().await else {
        return;
    };
    let none: hod_api::OrgForges = get(&bare, "/orgs/acme/forges").await;
    assert_eq!(none, hod_api::OrgForges::default());
    let r = hod_tls::client()
        .get(format!(
            "{}/api/v1/orgs/acme/forges/github/repositories",
            bare.url
        ))
        .bearer_auth(TEST_TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn the_apps_repositories_name_their_projects() {
    let forge = TestForge::github();
    let Some(s) = on(forge.clone()).await else {
        return;
    };
    let _site = forge.repo("acme", "site", &[("README", "hi")]);
    let _api = forge.repo("acme", "api", &[("README", "hi")]);
    let _old = forge.repo("acme", "old", &[("README", "hi")]);
    forge.archived.lock().unwrap().push("acme/old".into());
    let r = add(&s, json!({"repo_url": forge.clone_url("acme", "site")})).await;
    added(r, StatusCode::CREATED).await;

    let list: hod_api::GitHubRepositories =
        get(&s, "/orgs/acme/forges/github/repositories?refresh=true").await;
    let got: Vec<(&str, bool, Option<&str>)> = list
        .repositories
        .iter()
        .map(|r| (r.full_name.as_str(), r.archived, r.project.as_deref()))
        .collect();
    assert_eq!(
        got,
        [
            ("acme/api", false, None),
            ("acme/old", true, None),
            ("acme/site", false, Some("site")),
        ]
    );
    let api = &list.repositories[0];
    assert_eq!(api.id, forge.repo_id("acme", "api").to_string());
    // Its URL adds it.
    let r = add(&s, json!({"repo_url": api.url})).await;
    assert_eq!(added(r, StatusCode::CREATED).await.project.name, "api");
}

#[tokio::test]
async fn an_installation_that_fails_is_named_beside_the_others() {
    let forge = TestForge::github();
    let Some(s) = on(forge.clone()).await else {
        return;
    };
    let _site = forge.repo("acme", "site", &[("README", "hi")]);
    forge
        .failed_installations
        .lock()
        .unwrap()
        .push(hod_forge::FailedInstallation {
            account: "other".into(),
            reason: "minting an installation token: 403 Forbidden".into(),
        });
    let list: hod_api::GitHubRepositories =
        get(&s, "/orgs/acme/forges/github/repositories?refresh=true").await;
    assert_eq!(list.repositories.len(), 1);
    assert_eq!(
        list.failed,
        [hod_api::FailedInstallation {
            account: "other".into(),
            reason: "minting an installation token: 403 Forbidden".into(),
        }]
    );
}
