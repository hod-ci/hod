//! [`GitLabServer`]: a real GitLab for tests (design/testing.md,
//! section 3).

use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use uuid::Uuid;

use super::{GitRepo, docker, hod_executor_available, short_id};

/// The shared test GitLab, `hod-test-gitlab` (dev/start-test-services.sh),
/// on the host's network so its webhooks reach test servers on localhost.
/// It is started before the tests build and kept between runs: its first
/// start takes minutes. Each test gets users of its own, `hod-<id>` and
/// `other-<id>`, deleted when it ends.
pub struct GitLabServer {
    /// Its URL, `http://127.0.0.1:54332`.
    pub url: String,
    /// The test user's API token (scopes `api`, `read_repository`,
    /// `write_repository`).
    pub token: String,
    /// The test user's username, which owns the projects this makes.
    pub owner: String,
    /// Appended to user names: `-<id>`.
    suffix: String,
    /// Users created (ID), deleted when dropped.
    users: std::sync::Mutex<Vec<i64>>,
    http: reqwest::Client,
}

/// The port of the shared test GitLab.
pub const GITLAB_PORT: u16 = 54332;
const GITLAB_CONTAINER: &str = "hod-test-gitlab";
/// The root user's API token, seeded once per container. A throwaway
/// container on 127.0.0.1 only.
const ROOT_TOKEN: &str = "hod-test-root-token-0123456789";
/// GitLab's first start: reconfigure and migrations.
const START_LIMIT: Duration = Duration::from_secs(15 * 60);

impl GitLabServer {
    /// Joins the shared GitLab, starting it if it isn't running, or returns
    /// `None` when Docker isn't available (panicking instead if
    /// `HOD_REQUIRE_DOCKER` is set).
    pub async fn start() -> Option<GitLabServer> {
        if !hod_executor_available() {
            return None;
        }
        let url = format!("http://127.0.0.1:{GITLAB_PORT}");
        let http = hod_tls::client();
        {
            // One test process at a time starts and seeds it.
            let lock =
                std::fs::File::create(std::env::temp_dir().join("hod-test-gitlab.lock")).unwrap();
            lock.lock().unwrap();
            let running = docker([
                "inspect",
                "--format",
                "{{.State.Running}}",
                GITLAB_CONTAINER,
            ])
            .is_ok_and(|r| r.trim() == "true");
            if !running {
                let script = concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/../../dev/start-test-services.sh"
                );
                let ok = std::process::Command::new(script)
                    .arg("gitlab")
                    .status()
                    .is_ok_and(|s| s.success());
                assert!(ok, "starting GitLab: {script} gitlab");
            }
            wait_ready(&http, &url).await;
            seed(&http, &url).await;
        }
        let mut server = GitLabServer {
            url,
            token: String::new(),
            owner: String::new(),
            suffix: format!("-{}", short_id()),
            users: Default::default(),
            http,
        };
        (server.owner, server.token) = server.create_user("hod").await;
        Some(server)
    }

    /// Creates a user `<name>-<id>`; returns its username and an API token
    /// for it.
    pub async fn create_user(&self, name: &str) -> (String, String) {
        let username = format!("{name}{}", self.suffix);
        let user = self
            .api_as(
                ROOT_TOKEN,
                reqwest::Method::POST,
                "/users",
                Some(serde_json::json!({
                    "username": username,
                    "name": username,
                    "email": format!("{username}@hod.invalid"),
                    "password": format!("{}-Aa1!", Uuid::now_v7().simple()),
                    "skip_confirmation": true,
                })),
            )
            .await;
        let id = user["id"].as_i64().unwrap();
        self.users.lock().unwrap().push(id);
        let expires = time::OffsetDateTime::now_utc().date() + time::Duration::days(7);
        let token = self
            .api_as(
                ROOT_TOKEN,
                reqwest::Method::POST,
                &format!("/users/{id}/personal_access_tokens"),
                Some(serde_json::json!({
                    "name": "hod-test",
                    "scopes": ["api", "read_repository", "write_repository"],
                    "expires_at": expires.to_string(),
                })),
            )
            .await;
        (username, token["token"].as_str().unwrap().to_string())
    }

    /// Calls the API (`/api/v4<path>`) with `token`.
    pub async fn api_as(
        &self,
        token: &str,
        method: reqwest::Method,
        path: &str,
        body: Option<serde_json::Value>,
    ) -> serde_json::Value {
        api(&self.http, &self.url, token, method, path, body)
            .await
            .unwrap_or_else(|e| panic!("{e}"))
    }

    /// Calls the API (`/api/v4<path>`) with `token`; the error says what
    /// GitLab answered.
    pub async fn try_api_as(
        &self,
        token: &str,
        method: reqwest::Method,
        path: &str,
        body: Option<serde_json::Value>,
    ) -> Result<serde_json::Value, String> {
        api(&self.http, &self.url, token, method, path, body).await
    }

    /// Calls the API as the test user.
    pub async fn api(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<serde_json::Value>,
    ) -> serde_json::Value {
        self.api_as(&self.token, method, path, body).await
    }

    /// Creates the empty public project `<owner>/<name>`; returns its clone
    /// URL. The first branch pushed becomes its default branch.
    pub async fn create_project(&self, name: &str) -> String {
        self.new_project(name, "public").await
    }

    /// Creates the empty private project `<owner>/<name>`; returns its
    /// clone URL.
    pub async fn create_private_project(&self, name: &str) -> String {
        self.new_project(name, "private").await
    }

    async fn new_project(&self, name: &str, visibility: &str) -> String {
        let p = self
            .api(
                reqwest::Method::POST,
                "/projects",
                Some(serde_json::json!({"name": name, "path": name, "visibility": visibility})),
            )
            .await;
        p["http_url_to_repo"].as_str().unwrap().to_string()
    }

    /// Adds a webhook to the project `owner/name` for push, tag push and
    /// merge request events, with a secret token and a signing token;
    /// returns the webhook's ID.
    pub async fn add_webhook(
        &self,
        project: &str,
        url: &str,
        secret: &str,
        signing_token: &str,
    ) -> i64 {
        let hook = self
            .api(
                reqwest::Method::POST,
                &format!("/projects/{}/hooks", encode(project)),
                Some(serde_json::json!({
                    "url": url,
                    "token": secret,
                    "signing_token": signing_token,
                    "push_events": true,
                    "tag_push_events": true,
                    "merge_requests_events": true,
                    "enable_ssl_verification": false,
                })),
            )
            .await;
        hook["id"].as_i64().unwrap()
    }

    /// The events the webhook `hook` of the project `owner/name` sent in
    /// the past week, in no particular order (GitLab 17.3 and later). Each
    /// has `trigger` (`push_hooks`, `merge_request_hooks`, ...),
    /// `request_data` (the payload) and `response_status`.
    pub async fn hook_events(&self, project: &str, hook: i64) -> Vec<serde_json::Value> {
        let mut events = Vec::new();
        for page in 1.. {
            // GitLab refuses pages over 20 here.
            let list = self
                .api(
                    reqwest::Method::GET,
                    &format!(
                        "/projects/{}/hooks/{hook}/events?per_page=20&page={page}",
                        encode(project)
                    ),
                    None,
                )
                .await;
            let list = list.as_array().cloned().unwrap_or_default();
            if list.is_empty() {
                break;
            }
            events.extend(list);
        }
        events
    }

    /// Pushes `refspec` from the local repository `repo` to `url` as
    /// `token`.
    pub fn push(&self, repo: &GitRepo, url: &str, token: &str, refspec: &str) {
        let basic = BASE64.encode(format!("hod:{token}"));
        repo.git(&[
            "-c",
            &format!("http.extraHeader=Authorization: Basic {basic}"),
            "push",
            "--quiet",
            "--force",
            url,
            refspec,
        ]);
    }

    /// The latest commit status of each name on `sha` in `owner/name`:
    /// name, state and description.
    pub async fn statuses(&self, project: &str, sha: &str) -> Vec<(String, String, String)> {
        let r = self
            .api(
                reqwest::Method::GET,
                &format!(
                    "/projects/{}/repository/commits/{sha}/statuses?per_page=100",
                    encode(project)
                ),
                None,
            )
            .await;
        r.as_array()
            .unwrap()
            .iter()
            .map(|s| {
                (
                    s["name"].as_str().unwrap_or_default().to_string(),
                    s["status"].as_str().unwrap_or_default().to_string(),
                    s["description"].as_str().unwrap_or_default().to_string(),
                )
            })
            .collect()
    }
}

impl Drop for GitLabServer {
    fn drop(&mut self) {
        // Blocking, as drop must be: a thread of its own, since a test's
        // runtime may be the current thread.
        let users = std::mem::take(&mut *self.users.lock().unwrap());
        let url = self.url.clone();
        let _ = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async {
                let http = hod_tls::client();
                // Newest first: a fork goes before the project it came from.
                for id in users.iter().rev() {
                    let _ = http
                        .delete(format!("{url}/api/v4/users/{id}?hard_delete=true"))
                        .header("private-token", ROOT_TOKEN)
                        .send()
                        .await;
                }
            });
        })
        .join();
    }
}

/// A project path in API URLs.
fn encode(project: &str) -> String {
    project.replace('/', "%2F")
}

async fn api(
    http: &reqwest::Client,
    url: &str,
    token: &str,
    method: reqwest::Method,
    path: &str,
    body: Option<serde_json::Value>,
) -> Result<serde_json::Value, String> {
    let mut r = http
        .request(method.clone(), format!("{url}/api/v4{path}"))
        .header("private-token", token);
    if let Some(b) = body {
        r = r.json(&b);
    }
    let r = r
        .send()
        .await
        .map_err(|e| format!("{method} {path}: {e}"))?;
    let status = r.status();
    let text = r.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(format!("{method} {path}: {status} {text}"));
    }
    Ok(if text.trim().is_empty() {
        serde_json::Value::Null
    } else {
        serde_json::from_str(&text).unwrap()
    })
}

/// Waits until GitLab answers `/-/readiness`, which takes minutes after its
/// container first starts.
async fn wait_ready(http: &reqwest::Client, url: &str) {
    let start = Instant::now();
    loop {
        let ready = http
            .get(format!("{url}/-/readiness"))
            .send()
            .await
            .is_ok_and(|r| r.status().is_success());
        if ready {
            return;
        }
        assert!(
            start.elapsed() < START_LIMIT,
            "GitLab didn't get ready in {START_LIMIT:?}: docker logs {GITLAB_CONTAINER}"
        );
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

/// Gives root its API token, once per container (`gitlab-rails runner`
/// takes most of a minute), and lets webhooks call local addresses.
async fn seed(http: &reqwest::Client, url: &str) {
    let get = |path: &'static str| api(http, url, ROOT_TOKEN, reqwest::Method::GET, path, None);
    if get("/user").await.is_err() {
        let ruby = format!(
            "u = User.find_by_username('root'); \
             u.personal_access_tokens.where(name: 'hod-test').each(&:revoke!); \
             t = u.personal_access_tokens.create!(name: 'hod-test', \
                 scopes: [:api, :admin_mode, :sudo], expires_at: 365.days.from_now); \
             t.set_token('{ROOT_TOKEN}'); t.save!"
        );
        docker(["exec", GITLAB_CONTAINER, "gitlab-rails", "runner", &ruby])
            .unwrap_or_else(|e| panic!("seeding GitLab's root token: {e}"));
        get("/user")
            .await
            .unwrap_or_else(|e| panic!("GitLab's root token doesn't work: {e}"));
    }
    let settings = get("/application/settings").await.unwrap();
    if settings["allow_local_requests_from_web_hooks_and_services"] != true {
        api(
            http,
            url,
            ROOT_TOKEN,
            reqwest::Method::PUT,
            "/application/settings?allow_local_requests_from_web_hooks_and_services=true&signup_enabled=false",
            None,
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    }
}
