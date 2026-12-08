//! A GitHub App's `installation` and `installation_repositories` events
//! through the server (design/connect-repository.md, section 7): one test
//! per row of its table, against the fake forge with GitHub's webhooks.

use std::sync::Arc;
use std::time::{Duration, Instant};

use hod_api::{Delivery, DeliveryList, DeliveryStatus, Project, ProjectList};
use hod_forge::StatusError;
use hod_server::testing::{
    GitRepo, TEST_TOKEN, TestForge, TestOptions, TestServer, deliver_github,
};
use serde_json::{Value, json};
use uuid::Uuid;

const PIPELINE: &str = r#"
version: 0
on:
  push: {}
jobs:
  build:
    steps: [{run: make}]
"#;

struct Fixture {
    s: TestServer,
    forge: Arc<TestForge>,
    repos: Vec<GitRepo>,
}

impl Fixture {
    /// A server whose GitHub has `hod/app`, `hod/site` and `other/lib`.
    async fn new() -> Option<Fixture> {
        Fixture::with_retries(TestOptions::default().forge_settings.fetch_retries).await
    }

    async fn with_retries(fetch_retries: Vec<Duration>) -> Option<Fixture> {
        let forge = TestForge::github();
        let s = TestServer::start_opts(TestOptions {
            forge: Some(forge.clone()),
            forge_settings: hod_server::forges::ForgeSettings {
                fetch_retries,
                ..TestOptions::default().forge_settings
            },
            ..Default::default()
        })
        .await?;
        let files = [(".hod/pipeline.yaml", PIPELINE)];
        let repos = vec![
            forge.repo("hod", "app", &files),
            forge.repo("hod", "site", &files),
            forge.repo("other", "lib", &files),
        ];
        Some(Fixture { s, forge, repos })
    }

    /// A repository as installation events name it.
    fn short(&self, full_name: &str) -> Value {
        let (owner, name) = full_name.split_once('/').unwrap();
        json!({
            "id": self.forge.repo_id(owner, name),
            "node_id": "R_test",
            "name": name,
            "full_name": full_name,
            "private": true,
        })
    }

    fn installation_body(&self, account: &str, selection: &str) -> Value {
        json!({
            "id": 7,
            "account": {"login": account, "id": 1, "type": "Organization"},
            "repository_selection": selection,
        })
    }

    /// An `installation` event, naming `repos` (`None`: no `repositories`,
    /// as `suspend` and `unsuspend` send).
    fn installation(&self, action: &str, selection: &str, repos: Option<&[&str]>) -> Value {
        let mut p = json!({
            "action": action,
            "installation": self.installation_body("hod", selection),
            "sender": {"login": "itay", "id": 2},
        });
        if let Some(repos) = repos {
            p["repositories"] = repos.iter().map(|r| self.short(r)).collect();
        }
        p
    }

    /// An `installation_repositories` event.
    fn changed(&self, action: &str, selection: &str, added: &[&str], removed: &[&str]) -> Value {
        json!({
            "action": action,
            "installation": self.installation_body("hod", selection),
            "repository_selection": selection,
            "repositories_added": added.iter().map(|r| self.short(r)).collect::<Vec<_>>(),
            "repositories_removed": removed.iter().map(|r| self.short(r)).collect::<Vec<_>>(),
            "requester": null,
            "sender": {"login": "itay", "id": 2},
        })
    }

    /// Delivers `payload` as `event` with `id`, and waits until it is
    /// processed.
    async fn deliver_as(&self, event: &str, id: &str, payload: &Value) -> Delivery {
        let r = deliver_github(&self.s, event, id, payload).await;
        assert!(r.status().is_success(), "{}", r.text().await.unwrap());
        let d: Delivery = r.json().await.unwrap();
        self.processed(&d.id).await
    }

    async fn deliver(&self, event: &str, payload: &Value) -> Delivery {
        self.deliver_as(event, &Uuid::now_v7().to_string(), payload)
            .await
    }

    async fn processed(&self, id: &str) -> Delivery {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let list: DeliveryList = hod_tls::client()
                .get(format!(
                    "{}/api/v1/orgs/acme/webhooks/deliveries",
                    self.s.url
                ))
                .bearer_auth(TEST_TOKEN)
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            let d = list
                .deliveries
                .into_iter()
                .find(|d| d.id == id)
                .expect("the delivery is listed");
            if d.status != DeliveryStatus::Pending {
                return d;
            }
            assert!(Instant::now() < deadline, "still pending: {d:?}");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    async fn projects(&self) -> Vec<Project> {
        let list: ProjectList = hod_tls::client()
            .get(format!("{}/api/v1/orgs/acme/projects", self.s.url))
            .bearer_auth(TEST_TOKEN)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        list.projects
    }

    async fn project(&self, name: &str) -> Project {
        self.projects()
            .await
            .into_iter()
            .find(|p| p.name == name)
            .unwrap_or_else(|| panic!("no project {name}"))
    }

    async fn names(&self) -> Vec<String> {
        self.projects().await.into_iter().map(|p| p.name).collect()
    }

    /// Adds `full_name` as a project by hand.
    async fn add(&self, full_name: &str) {
        let (owner, name) = full_name.split_once('/').unwrap();
        let r = hod_tls::client()
            .post(format!("{}/api/v1/orgs/acme/projects", self.s.url))
            .bearer_auth(TEST_TOKEN)
            .json(&json!({"repo_url": self.forge.clone_url(owner, name)}))
            .send()
            .await
            .unwrap();
        assert!(r.status().is_success(), "{}", r.text().await.unwrap());
    }

    /// Removes `repos` from the App's selection: they become Not connected.
    async fn remove(&self, repos: &[&str]) {
        let d = self
            .deliver(
                "installation_repositories",
                &self.changed("removed", "selected", &[], repos),
            )
            .await;
        assert_eq!(d.status, DeliveryStatus::Done, "{d:?}");
    }
}

#[tokio::test]
async fn installed_on_picked_repositories_creates_their_projects() {
    let Some(f) = Fixture::new().await else {
        return;
    };
    let d = f
        .deliver(
            "installation",
            &f.installation("created", "selected", Some(&["hod/app", "hod/site"])),
        )
        .await;
    assert_eq!(d.status, DeliveryStatus::Done, "{d:?}");
    assert_eq!(d.reason, "created: app, site");
    assert!(d.run.is_none());
    let app = f.project("app").await;
    // Private, connected, and the repository as the forge has it.
    assert!(!app.public && app.connected);
    assert_eq!(app.repo_url, f.forge.clone_url("hod", "app"));
    assert_eq!(
        app.forge.unwrap().repo_id,
        f.forge.repo_id("hod", "app").to_string()
    );
    // Again: nothing new.
    let d = f
        .deliver(
            "installation",
            &f.installation("created", "selected", Some(&["hod/app"])),
        )
        .await;
    assert_eq!(d.status, DeliveryStatus::Ignored, "{d:?}");
    assert_eq!(f.names().await, ["app", "site"]);
}

#[tokio::test]
async fn installed_on_all_repositories_creates_nothing() {
    let Some(f) = Fixture::new().await else {
        return;
    };
    let d = f
        .deliver(
            "installation",
            &f.installation("created", "all", Some(&["hod/app", "hod/site"])),
        )
        .await;
    assert_eq!(d.status, DeliveryStatus::Ignored, "{d:?}");
    assert!(d.reason.contains("Add repository"), "{}", d.reason);
    assert!(f.names().await.is_empty());
}

#[tokio::test]
async fn repositories_added_to_a_selection_become_projects() {
    let Some(f) = Fixture::new().await else {
        return;
    };
    let d = f
        .deliver(
            "installation_repositories",
            &f.changed("added", "selected", &["hod/site"], &[]),
        )
        .await;
    assert_eq!(
        (d.status, d.reason.as_str()),
        (DeliveryStatus::Done, "created: site")
    );
    assert_eq!(f.names().await, ["site"]);
}

#[tokio::test]
async fn repositories_added_to_all_reconnect_but_create_nothing() {
    let Some(f) = Fixture::new().await else {
        return;
    };
    f.add("hod/app").await;
    f.remove(&["hod/app"]).await;
    assert!(!f.project("app").await.connected);
    let d = f
        .deliver(
            "installation_repositories",
            &f.changed("added", "all", &["hod/app", "hod/site"], &[]),
        )
        .await;
    assert_eq!(
        (d.status, d.reason.as_str()),
        (DeliveryStatus::Done, "connected again: app")
    );
    let app = f.project("app").await;
    assert!(app.connected && app.disconnected_reason.is_none() && app.disconnected_at.is_none());
    assert_eq!(f.names().await, ["app"], "site isn't created");
}

#[tokio::test]
async fn removed_repositories_leave_not_connected_projects() {
    let Some(f) = Fixture::new().await else {
        return;
    };
    f.add("hod/app").await;
    f.add("hod/site").await;
    let d = f
        .deliver(
            "installation_repositories",
            &f.changed("removed", "selected", &[], &["hod/app"]),
        )
        .await;
    assert_eq!(d.status, DeliveryStatus::Done, "{d:?}");
    assert_eq!(
        d.reason,
        "not connected (removed from the GitHub App's repositories): app"
    );
    let app = f.project("app").await;
    assert!(!app.connected);
    assert_eq!(
        app.disconnected_reason.as_deref(),
        Some("removed from the GitHub App's repositories")
    );
    assert!(app.disconnected_at.is_some());
    // The others are untouched, and the project is kept.
    assert!(f.project("site").await.connected);

    // Added back: connected again.
    let d = f
        .deliver(
            "installation_repositories",
            &f.changed("added", "selected", &["hod/app"], &[]),
        )
        .await;
    assert_eq!(d.reason, "connected again: app");
    assert!(f.project("app").await.connected);
}

#[tokio::test]
async fn an_uninstalled_or_suspended_app_disconnects_every_project_of_its_account() {
    let Some(f) = Fixture::new().await else {
        return;
    };
    f.add("hod/app").await;
    f.add("hod/site").await;
    f.add("other/lib").await;
    // Named or not, every project of the account goes.
    let d = f
        .deliver(
            "installation",
            &f.installation("deleted", "selected", Some(&["hod/app"])),
        )
        .await;
    assert_eq!(d.status, DeliveryStatus::Done, "{d:?}");
    for name in ["app", "site"] {
        let p = f.project(name).await;
        assert!(!p.connected, "{name}");
        assert_eq!(
            p.disconnected_reason.as_deref(),
            Some("the GitHub App was uninstalled from hod")
        );
    }
    assert!(f.project("lib").await.connected, "another account's");

    // Suspended: the projects Not connected already keep their reason.
    let d = f
        .deliver("installation", &f.installation("suspend", "all", None))
        .await;
    assert_eq!(d.status, DeliveryStatus::Ignored, "{d:?}");
    assert_eq!(
        f.project("app").await.disconnected_reason.as_deref(),
        Some("the GitHub App was uninstalled from hod")
    );
}

#[tokio::test]
async fn unsuspending_reconnects_what_the_suspension_disconnected() {
    let Some(f) = Fixture::new().await else {
        return;
    };
    f.add("hod/app").await;
    f.add("hod/site").await;
    f.remove(&["hod/site"]).await;
    let d = f
        .deliver("installation", &f.installation("suspend", "all", None))
        .await;
    assert_eq!(d.status, DeliveryStatus::Done, "{d:?}");
    assert_eq!(
        f.project("app").await.disconnected_reason.as_deref(),
        Some("the GitHub App's installation on hod is suspended")
    );
    let d = f
        .deliver("installation", &f.installation("unsuspend", "all", None))
        .await;
    assert_eq!(
        (d.status, d.reason.as_str()),
        (DeliveryStatus::Done, "connected again: app")
    );
    assert!(f.project("app").await.connected);
    // Removed before the suspension: still Not connected.
    assert!(!f.project("site").await.connected);
}

#[tokio::test]
async fn new_permissions_are_ignored_with_the_reason() {
    let Some(f) = Fixture::new().await else {
        return;
    };
    let d = f
        .deliver(
            "installation",
            &f.installation("new_permissions_accepted", "selected", Some(&["hod/app"])),
        )
        .await;
    assert_eq!(d.status, DeliveryStatus::Ignored, "{d:?}");
    assert!(d.reason.contains("new permissions"), "{}", d.reason);
    assert!(f.names().await.is_empty());
}

#[tokio::test]
async fn a_change_from_all_to_a_selection_changes_nothing() {
    let Some(f) = Fixture::new().await else {
        return;
    };
    f.add("hod/app").await;
    let d = f
        .deliver(
            "installation_repositories",
            &f.changed("removed", "selected", &[], &[]),
        )
        .await;
    assert_eq!(d.status, DeliveryStatus::Ignored, "{d:?}");
    assert!(f.project("app").await.connected);
}

#[tokio::test]
async fn a_failed_lookup_fails_the_delivery_until_it_is_redelivered() {
    let Some(f) = Fixture::with_retries(Vec::new()).await else {
        return;
    };
    f.forge.lookup_failures.lock().unwrap().push(StatusError {
        retryable: true,
        message: "502 Bad Gateway".into(),
    });
    let id = Uuid::now_v7().to_string();
    let payload = f.changed("added", "selected", &["hod/app"], &[]);
    let d = f
        .deliver_as("installation_repositories", &id, &payload)
        .await;
    assert_eq!(d.status, DeliveryStatus::Failed, "{d:?}");
    assert!(d.reason.contains("502 Bad Gateway"), "{}", d.reason);
    assert!(f.names().await.is_empty());
    // GitHub's "Redeliver" keeps the ID: processed again.
    let d = f
        .deliver_as("installation_repositories", &id, &payload)
        .await;
    assert_eq!(d.status, DeliveryStatus::Done, "{d:?}");
    assert_eq!(f.names().await, ["app"]);
}

#[tokio::test]
async fn an_event_or_a_lookup_through_the_app_reconnects() {
    let Some(f) = Fixture::new().await else {
        return;
    };
    f.add("hod/app").await;
    f.add("hod/site").await;
    f.remove(&["hod/app", "hod/site"]).await;

    // A push from the repository.
    let sha = f.repos[0].git(&["rev-parse", "HEAD"]);
    let push = json!({
        "ref": "refs/heads/trunk",
        "before": "0".repeat(40),
        "after": sha,
        "created": true,
        "repository": {
            "id": f.forge.repo_id("hod", "app"),
            "full_name": "hod/app",
            "default_branch": "trunk",
            "clone_url": f.forge.clone_url("hod", "app"),
        },
    });
    let d = f.deliver("push", &push).await;
    assert!(d.run.is_some(), "{d:?}");
    assert!(f.project("app").await.connected);

    // Adding it by hand looks it up through the App.
    assert!(!f.project("site").await.connected);
    f.add("hod/site").await;
    assert!(f.project("site").await.connected);
}

#[tokio::test]
async fn a_lookup_without_the_app_leaves_it_not_connected() {
    let Some(f) = Fixture::new().await else {
        return;
    };
    f.add("hod/app").await;
    f.remove(&["hod/app"]).await;
    // A public repository is read without the App: still Not connected.
    f.forge
        .no_installation
        .store(true, std::sync::atomic::Ordering::Relaxed);
    f.add("hod/app").await;
    assert!(!f.project("app").await.connected);
}
