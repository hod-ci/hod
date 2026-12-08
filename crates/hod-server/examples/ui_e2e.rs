//! A server for the web UI's end-to-end tests (ui/e2e, `just ui-e2e`) and
//! for trying the UI by hand: a [`TestServer`] with a fresh test database
//! on `HOD_E2E_PORT`, org `acme`, the test admin token, and two
//! repositories. The first has a one-job pipeline no runner takes, for
//! tests that trigger runs themselves. The second's pipeline runs on a
//! fake runner (over the runner protocol, no Docker, label `fake`) that
//! plays a script for every job: `it` fails with tagged errors, `test (3)`
//! keeps printing for ten minutes, `bulk` prints 200,000 lines, the rest
//! pass, with colours, groups and a progress bar. It triggers one run of
//! the second, writes `{url, token, repo_url, sha, project, run}` to
//! `HOD_E2E_INFO` (the first repository; the demo run), then serves until
//! killed. Build it with the `ui` feature to serve the UI.
//!
//! A fake GitHub App sees `acme/site`, `acme/docs` and the archived
//! `acme/old`, none of them projects yet, for "Add repository". Project
//! `infra`, of `acme/infra`, is Not connected: the App lost it. Project
//! `blog`, of `acme/blog`, has no runs yet, for the checklist; its
//! pipeline's job asks for a label no runner offers.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use buffa::MessageField;
use connectrpc::client::{ClientConfig, HttpClient};
use hod_pipeline::ir;
use hod_runner_proto::connect::hod::runner::v1::RunnerServiceClient;
use hod_runner_proto::hod::runner::v1 as rp;
use hod_server::testing::{
    FakeIdp, GitRepo, TEST_RUNNER_TOKEN, TEST_RUNNER_TOKEN_UNPROTECTED, TEST_TOKEN, TestForge,
    TestOptions, TestServer,
};
use rp::__buffa::oneof::{job_event, log_chunk, runner_action};

const PIPELINE: &str = r#"version: 0
on: [push]
jobs:
  lint:
    runs-on: [fake]
    steps:
      - name: fmt
        run: cargo fmt --check
      - name: clippy
        run: cargo clippy --workspace -- -D warnings
  build:
    runs-on: [fake]
    steps:
      - name: compile
        run: cargo build --workspace
  test:
    runs-on: [fake]
    needs: [build]
    matrix:
      shard: ['1', '2', '3', '4', '5', '6', '7', '8']
    steps:
      - name: nextest
        env:
          SHARD: "${{ matrix.shard }}"
        run: cargo nextest run --partition count:$SHARD/8
  it:
    runs-on: [fake]
    needs: [build]
    steps:
      - name: start postgres
        run: docker compose up -d postgres
      - name: integration tests
        run: cargo test --test it
  bulk:
    runs-on: [fake]
    steps:
      - name: print a lot
        run: ./print-a-lot.sh
  publish:
    runs-on: [fake]
    needs: [test, it, lint]
    steps:
      - name: publish
        run: ./publish.sh
"#;

type Client = RunnerServiceClient<HttpClient>;

fn client(url: &str, token: Option<&str>) -> Client {
    let mut config = ClientConfig::new(url.parse().expect("server URL"));
    if let Some(t) = token {
        config = config.with_default_header("authorization", format!("Bearer {t}"));
    }
    RunnerServiceClient::new(HttpClient::plaintext(), config)
}

#[tokio::main]
async fn main() {
    let port = std::env::var("HOD_E2E_PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(0);
    // People sign in through a fake OIDC provider named `idp`; Playwright
    // picks who with its `/next` (design/auth.md, phase A4). `ada` is a
    // server admin with no role in acme.
    let idp = FakeIdp::start().await;
    let github = TestForge::github();
    let mut app_repos: Vec<GitRepo> = ["site", "docs", "old", "infra"]
        .into_iter()
        .map(|name| github.repo("acme", name, &[("README", "hi")]))
        .collect();
    // A pipeline no runner takes: its run stays queued.
    app_repos.push(github.repo(
        "acme",
        "blog",
        &[(
            ".hod/pipeline.yaml",
            "version: 0\non: [push]\njobs:\n  build:\n    runs-on: [linux]\n    steps: [{run: echo hi}]\n",
        )],
    ));
    github
        .archived
        .lock()
        .expect("the archived list")
        .push("acme/old".into());
    let Some(server) = TestServer::start_opts(TestOptions {
        port,
        forge: Some(github.clone()),
        auth: hod_server::config::AuthConfig {
            providers: vec![idp.provider("idp")],
            server_admins: vec![hod_server::config::IdentityRef {
                issuer: idp.issuer(),
                subject: "ada".into(),
            }],
        },
        ..Default::default()
    })
    .await
    else {
        eprintln!("ui_e2e: no Postgres for tests (see CONTRIBUTING.md, Tests)");
        std::process::exit(1);
    };
    let repo = GitRepo::new(
        "ui-e2e",
        &[(
            ".hod/pipeline.yaml",
            "version: 0\non: [push]\njobs:\n  build:\n    runs-on: [linux]\n    steps: [{run: echo hi}]\n",
        )],
    );
    let sha = repo.git(&["rev-parse", "HEAD"]).trim().to_string();
    let demo = GitRepo::new("demo", &[(".hod/pipeline.yaml", PIPELINE)]);
    let demo_sha = demo.git(&["rev-parse", "HEAD"]).trim().to_string();

    // One of each trust: the seeded branches' runs go to the unprotected
    // one (KIL-198).
    for token in [TEST_RUNNER_TOKEN, TEST_RUNNER_TOKEN_UNPROTECTED] {
        let url = server.url.clone();
        tokio::spawn(async move { run_fake_runner(url, token).await });
    }
    // Projects with some history, for the lists and the history bars.
    let seeded = seed(&server.url).await;

    // One run to look at straight away.
    let run: serde_json::Value = hod_tls::client()
        .post(format!("{}/api/v1/orgs/acme/runs", server.url))
        .bearer_auth(TEST_TOKEN)
        .json(&serde_json::json!({ "repo_url": demo.url(), "sha": demo_sha }))
        .send()
        .await
        .expect("triggering a run")
        .json()
        .await
        .expect("the run");

    // olga owns acme and vic views it, by the role rule; anyone else signs
    // in with no role (and can join through an invite). `web` is public.
    let http = hod_tls::client();
    let r = http
        .patch(format!("{}/api/v1/orgs/acme", server.url))
        .bearer_auth(TEST_TOKEN)
        .json(&serde_json::json!({
            "role_rule": r#"claims.sub == "olga" ? "owner" : claims.sub == "vic" ? "viewer" : """#
        }))
        .send()
        .await
        .expect("setting the role rule");
    assert!(r.status().is_success(), "the role rule: {}", r.status());
    let r = http
        .patch(format!("{}/api/v1/orgs/acme/projects/web", server.url))
        .bearer_auth(TEST_TOKEN)
        .json(&serde_json::json!({ "public": true }))
        .send()
        .await
        .expect("making web public");
    assert!(r.status().is_success(), "making web public: {}", r.status());

    disconnect_infra(&server, &github).await;
    add_project(&server, &github.clone_url("acme", "blog")).await;

    let info = serde_json::json!({
        "idp": idp.issuer(),
        "url": server.url,
        "token": TEST_TOKEN,
        "repo_url": repo.url(),
        "sha": sha,
        "project": run["project"],
        "run": run["number"],
    });
    if let Ok(path) = std::env::var("HOD_E2E_INFO") {
        let path = std::path::Path::new(&path);
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).expect("making HOD_E2E_INFO's directory");
        }
        std::fs::write(path, info.to_string()).expect("writing HOD_E2E_INFO");
    }
    println!("{info}");
    // Serves until killed; the repository and the database go with it.
    std::future::pending::<()>().await;
    drop((server, repo, demo, seeded, idp, app_repos, github));
}

/// A small pipeline the fake runner plays: `build` and `lint` pass, `it`
/// fails.
const SMALL: &str = "version: 0\non: [push]\njobs:\n  build:\n    runs-on: [fake]\n    steps: [{run: make}]\n  lint:\n    runs-on: [fake]\n    steps: [{run: make lint}]\n";
const FAILING: &str = "version: 0\non: [push]\njobs:\n  build:\n    runs-on: [fake]\n    steps: [{run: make}]\n  it:\n    runs-on: [fake]\n    needs: [build]\n    steps: [{run: make it}]\n";

/// Two more projects with runs on their default branch and on others:
/// `web`, whose runs pass, and `api`, whose newest runs fail.
/// Adds `acme/infra` as project `infra`, then removes it from the fake
/// App's repositories with a signed `installation_repositories` webhook,
/// and waits until it is Not connected.
async fn disconnect_infra(server: &TestServer, github: &TestForge) {
    let http = hod_tls::client();
    let r = http
        .post(format!("{}/api/v1/orgs/acme/projects", server.url))
        .bearer_auth(TEST_TOKEN)
        .json(&serde_json::json!({ "repo_url": github.clone_url("acme", "infra") }))
        .send()
        .await
        .expect("adding infra");
    assert!(r.status().is_success(), "adding infra: {}", r.status());
    let removed = serde_json::json!({
        "action": "removed",
        "installation": {"id": 1, "account": {"login": "acme"}, "repository_selection": "selected"},
        "repository_selection": "selected",
        "repositories_added": [],
        "repositories_removed": [{
            "id": github.repo_id("acme", "infra"),
            "node_id": "R_infra",
            "name": "infra",
            "full_name": "acme/infra",
            "private": true,
        }],
        "requester": null,
    });
    let r = hod_server::testing::deliver_github(
        server,
        "installation_repositories",
        "infra-removed",
        &removed,
    )
    .await;
    assert!(r.status().is_success(), "removing infra: {}", r.status());
    for _ in 0..200 {
        let list: serde_json::Value = http
            .get(format!("{}/api/v1/orgs/acme/projects", server.url))
            .bearer_auth(TEST_TOKEN)
            .send()
            .await
            .expect("listing projects")
            .json()
            .await
            .expect("the projects");
        let connected = list["projects"]
            .as_array()
            .and_then(|ps| ps.iter().find(|p| p["name"] == "infra"))
            .and_then(|p| p["connected"].as_bool());
        if connected == Some(false) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("infra didn't become Not connected");
}

/// Adds a repository as a project with no runs, for the checklist.
async fn add_project(server: &TestServer, repo_url: &str) {
    let r = hod_tls::client()
        .post(format!("{}/api/v1/orgs/acme/projects", server.url))
        .bearer_auth(TEST_TOKEN)
        .json(&serde_json::json!({ "repo_url": repo_url }))
        .send()
        .await
        .expect("adding a project");
    assert!(r.status().is_success(), "adding {repo_url}: {}", r.status());
}

async fn seed(url: &str) -> Vec<GitRepo> {
    let http = hod_tls::client();
    let trigger = async |repo: &GitRepo, git_ref: &str| {
        let r = http
            .post(format!("{url}/api/v1/orgs/acme/runs"))
            .bearer_auth(TEST_TOKEN)
            .json(&serde_json::json!({ "repo_url": repo.url(), "ref": git_ref }))
            .send()
            .await
            .expect("triggering a run");
        assert!(
            r.status().is_success(),
            "seeding: {}",
            r.text().await.unwrap_or_default()
        );
    };
    // Short directory names, as projects are named after them.
    let dir = std::env::temp_dir().join(format!(
        "hod-ui-e2e-{}-{}",
        std::process::id(),
        uuid::Uuid::now_v7()
    ));
    let web = GitRepo::at(dir.join("web"), &[(".hod/pipeline.yaml", SMALL)]);
    for title in [
        "Move checkout to the new pricing API",
        "Fix the cart badge on Safari",
        "Lazy-load the product images",
    ] {
        web.commit_with(title, &[]);
        trigger(&web, "").await;
    }
    // Branches, without checking them out: the default stays trunk.
    web.git(&["branch", "renovate/tokio"]);
    trigger(&web, "renovate/tokio").await;
    web.git(&["branch", "itay/log-sse"]);
    trigger(&web, "itay/log-sse").await;

    let api = GitRepo::at(dir.join("api"), &[(".hod/pipeline.yaml", SMALL)]);
    api.commit_with("Bump tokio to 1.48", &[]);
    trigger(&api, "").await;
    api.commit_with(
        "Retry webhook deliveries on 502",
        &[(".hod/pipeline.yaml", FAILING)],
    );
    trigger(&api, "").await;
    vec![web, api]
}

/// Registers with `token`, then syncs every half second: takes what it's
/// given, plays each job's script in a task of its own, and reports running
/// jobs so their leases are renewed.
async fn run_fake_runner(url: String, token: &'static str) {
    let key = hod_runner_proto::identity::generate().expect("a key");
    let reg = client(&url, None)
        .register_runner(rp::RegisterRunnerRequest {
            registration_token: token.into(),
            public_key: key.verifying_key().to_bytes().to_vec(),
            info: MessageField::some(rp::RunnerInfo {
                name: "ui-e2e".into(),
                // Only the demo pipeline's jobs ask for it: runs the
                // tests trigger themselves stay queued.
                labels: vec!["fake".into()],
                capabilities: vec!["docker".into()],
                slots: 16,
                ..Default::default()
            }),
            ..Default::default()
        })
        .await
        .expect("registering the fake runner")
        .into_owned();
    let c = client(&url, Some(&reg.credential.token));
    // Running jobs: their lease, their script's task, and their token.
    let running = Arc::new(Mutex::new(HashMap::<String, Running>::new()));
    loop {
        let now: Vec<(String, u64)> = running
            .lock()
            .expect("lock")
            .iter()
            .map(|(k, v)| (k.clone(), v.lease))
            .collect();
        let free = 16u32.saturating_sub(u32::try_from(now.len()).unwrap_or(16));
        let r = c
            .sync(rp::SyncRequest {
                runner_id: reg.runner_id.clone(),
                free_slots: free,
                running: now
                    .iter()
                    .map(|(j, lease)| rp::RunningJob {
                        job_id: j.clone(),
                        lease: *lease,
                        ..Default::default()
                    })
                    .collect(),
                ..Default::default()
            })
            .await
            .map(|r| r.into_owned());
        if let Ok(r) = r {
            for action in &r.actions {
                match &action.action {
                    Some(runner_action::Action::RunJob(a)) => {
                        let a = (**a).clone();
                        // Holds the map until the job is in it, so a script
                        // that ends at once can't be removed first.
                        let mut held = running.lock().expect("lock");
                        let (url2, running2) = (url.clone(), running.clone());
                        let job = a.job_id.clone();
                        let (lease, token) = (a.lease, a.job_token.clone());
                        let task = tokio::spawn(async move {
                            play(&url2, &a).await;
                            running2.lock().expect("lock").remove(&a.job_id);
                        });
                        held.insert(
                            job,
                            Running {
                                lease,
                                task: task.abort_handle(),
                                token,
                            },
                        );
                    }
                    // Cancelled on the server: the script stops, and the
                    // job ends as cancelled, as a real runner's would.
                    Some(runner_action::Action::CancelJob(c)) => {
                        let gone = running.lock().expect("lock").remove(&c.job_id);
                        if let Some(job) = gone {
                            job.task.abort();
                            let jc = client(&url, Some(&job.token));
                            let id = c.job_id.clone();
                            tokio::spawn(async move {
                                let _ = jc
                                    .complete_job(rp::CompleteJobRequest {
                                        job_id: id,
                                        outcome: rp::JobOutcome::JOB_OUTCOME_CANCELLED.into(),
                                        reason: "cancelled".into(),
                                        ..Default::default()
                                    })
                                    .await;
                            });
                        }
                    }
                    _ => {}
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

/// A job the fake runner is playing.
struct Running {
    lease: u64,
    task: tokio::task::AbortHandle,
    token: String,
}

/// Pushes a job's events in order: steps, their output and how they ended.
struct Player {
    c: Client,
    job: String,
    seq: u64,
    /// Bytes sent so far: offsets count across the job's whole log.
    offset: u64,
}

impl Player {
    async fn send(&mut self, events: Vec<job_event::Event>) {
        let events = events
            .into_iter()
            .map(|e| {
                self.seq += 1;
                rp::JobEvent {
                    seq: self.seq,
                    time_ms: now_ms(),
                    event: Some(e),
                    ..Default::default()
                }
            })
            .collect();
        let _ = self
            .c
            .push_job_events(rp::PushJobEventsRequest {
                job_id: self.job.clone(),
                events,
                ..Default::default()
            })
            .await;
    }

    /// Output of `step` (`None`: the setup); `hod` for Hod's own messages.
    async fn out(&mut self, step: Option<u32>, text: &str, hod: bool) {
        let offset = &mut self.offset;
        let chunk = rp::LogChunk {
            stream: Some(match step {
                Some(i) => log_chunk::Stream::Step(i),
                None => log_chunk::Stream::Setup(true),
            }),
            offset: *offset,
            data: text.as_bytes().to_vec(),
            hod,
            ..Default::default()
        };
        *offset += text.len() as u64;
        self.send(vec![chunk.into()]).await;
    }

    async fn start(&mut self, step: u32) {
        self.send(vec![
            ir::StepStarted {
                step,
                ..Default::default()
            }
            .into(),
        ])
        .await;
    }

    async fn finish(&mut self, step: u32, outcome: ir::StepOutcome, ms: u64) {
        let exit_code = match outcome {
            ir::StepOutcome::STEP_OUTCOME_SUCCESS => Some(0),
            ir::StepOutcome::STEP_OUTCOME_FAILURE => Some(101),
            _ => None,
        };
        self.send(vec![
            ir::StepFinished {
                step,
                outcome: outcome.into(),
                exit_code,
                duration_ms: ms,
                ..Default::default()
            }
            .into(),
        ])
        .await;
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or_default())
        .unwrap_or_default()
}

const GREEN: &str = "\x1b[32m";
const RED: &str = "\x1b[1;31m";
const DIM: &str = "\x1b[2m";
const CYAN: &str = "\x1b[36m";
const RESET: &str = "\x1b[0m";

/// Plays `a`'s script and completes it.
async fn play(url: &str, a: &rp::JobAssignment) {
    use ir::StepOutcome as S;
    let jc = client(url, Some(&a.job_token));
    let mut p = Player {
        c: jc.clone(),
        job: a.job_id.clone(),
        seq: 0,
        offset: 0,
    };
    let name = a.job.name.clone();
    let pause = |ms| tokio::time::sleep(Duration::from_millis(ms));

    p.out(None, "pulling image rust:1.99\n", true).await;
    p.out(None, "image rust:1.99 is up to date\n", true).await;
    p.out(None, "checking out 3f1c2ab\n", true).await;
    pause(300).await;

    let ok = match name.as_str() {
        "lint" => {
            p.start(0).await;
            p.out(Some(0), "cargo fmt --check\n", false).await;
            p.finish(0, S::STEP_OUTCOME_SUCCESS, 1200).await;
            p.start(1).await;
            p.out(
                Some(1),
                &format!("{GREEN}    Checking{RESET} hod-api v0.0.0\n"),
                false,
            )
            .await;
            p.out(
                Some(1),
                "::warning file=crates/hod-api/src/lib.rs,line=88::unused import `fmt`\n",
                false,
            )
            .await;
            p.out(
                Some(1),
                &format!("{GREEN}    Finished{RESET} `dev` profile in 41.2s\n"),
                false,
            )
            .await;
            p.finish(1, S::STEP_OUTCOME_SUCCESS, 41_200).await;
            true
        }
        "build" => {
            p.start(0).await;
            p.out(Some(0), "::group::Downloading crates\n", false).await;
            for i in 0..40 {
                p.out(
                    Some(0),
                    &format!("{DIM}  Downloaded{RESET} crate-{i:02} v1.{i}.0\n"),
                    false,
                )
                .await;
            }
            p.out(Some(0), "::endgroup::\n", false).await;
            // A progress bar: one row once the terminal model is done with it.
            for pct in (0..=100).step_by(10) {
                let bar = "#".repeat(pct / 5);
                p.out(Some(0), &format!("\r[{bar:<20}] {pct:>3}%"), false)
                    .await;
            }
            p.out(Some(0), "\n", false).await;
            for i in 0..120 {
                p.out(
                    Some(0),
                    &format!("{GREEN}   Compiling{RESET} dep-{i:03} v0.{i}.0\n"),
                    false,
                )
                .await;
            }
            p.out(
                Some(0),
                &format!(
                    "{GREEN}    Finished{RESET} `dev` profile [unoptimized + debuginfo] in 1m 48s\n"
                ),
                false,
            )
            .await;
            p.finish(0, S::STEP_OUTCOME_SUCCESS, 108_000).await;
            true
        }
        "it" => {
            p.start(0).await;
            p.out(Some(0), "Container hod-postgres  Started\n", false)
                .await;
            p.finish(0, S::STEP_OUTCOME_SUCCESS, 3100).await;
            p.start(1).await;
            p.out(Some(1), "::group::Compiling\n", false).await;
            for i in 0..30 {
                p.out(
                    Some(1),
                    &format!("{GREEN}   Compiling{RESET} hod-{i:02} v0.0.0\n"),
                    false,
                )
                .await;
            }
            p.out(Some(1), "::endgroup::\n", false).await;
            p.out(Some(1), "running 48 tests\n", false).await;
            for i in 0..45 {
                p.out(
                    Some(1),
                    &format!("test github::case_{i:02} ... {GREEN}ok{RESET}\n"),
                    false,
                )
                .await;
            }
            p.out(
                Some(1),
                &format!("test github::git_credential_scope ... {RED}FAILED{RESET}\n"),
                false,
            )
            .await;
            p.out(
                Some(1),
                "\n---- github::git_credential_scope stdout ----\n",
                false,
            )
            .await;
            p.out(
                Some(1),
                "thread 'github::git_credential_scope' panicked at crates/hod-forge/tests/it/github.rs:412:5:\n",
                false,
            )
            .await;
            p.out(
                Some(1),
                "::error file=crates/hod-forge/tests/it/github.rs,line=412,col=5,title=git_credential_scope::assertion `left == right` failed\n",
                false,
            )
            .await;
            p.out(
                Some(1),
                &format!(
                    "  left: {RED}\"acme-bot\"{RESET}\n right: {GREEN}\"x-access-token\"{RESET}\n"
                ),
                false,
            )
            .await;
            p.out(
                Some(1),
                "see https://docs.example.com/hod/credentials for details\n",
                false,
            )
            .await;
            p.out(
                Some(1),
                &format!("\ntest result: {RED}FAILED{RESET}. 47 passed; 1 failed; 0 ignored\n"),
                false,
            )
            .await;
            p.out(Some(1), "::error::test run failed (exit 101)\n", false)
                .await;
            p.finish(1, S::STEP_OUTCOME_FAILURE, 63_000).await;
            false
        }
        "bulk" => {
            p.start(0).await;
            let mut text = String::new();
            for i in 1..=200_000u32 {
                if i % 10_000 == 1 {
                    text.push_str(&format!("::group::Batch {}\n", i / 10_000 + 1));
                }
                text.push_str(&format!(
                    "{DIM}{i:>6}{RESET} processed item-{i:06} in {}ms\n",
                    i % 97
                ));
                if i % 10_000 == 0 {
                    text.push_str("::endgroup::\n");
                }
                if i % 2_000 == 0 {
                    p.out(Some(0), &text, false).await;
                    text.clear();
                }
            }
            p.finish(0, S::STEP_OUTCOME_SUCCESS, 95_000).await;
            true
        }
        n if n.starts_with("test") => {
            p.start(0).await;
            let long = n.contains("(3)");
            let lines = if long { 1200 } else { 60 };
            for i in 0..lines {
                p.out(
                    Some(0),
                    &format!(
                        "{CYAN}        PASS{RESET} [   0.{:03}s] hod-engine tests::case_{i:04}\n",
                        i % 1000
                    ),
                    false,
                )
                .await;
                if long {
                    pause(500).await;
                }
            }
            p.finish(
                0,
                S::STEP_OUTCOME_SUCCESS,
                if long { 600_000 } else { 41_000 },
            )
            .await;
            true
        }
        _ => {
            p.start(0).await;
            p.out(Some(0), "publishing\n", false).await;
            p.finish(0, S::STEP_OUTCOME_SUCCESS, 2_000).await;
            true
        }
    };
    use rp::JobOutcome as O;
    let _ = jc
        .complete_job(rp::CompleteJobRequest {
            job_id: a.job_id.clone(),
            outcome: if ok {
                O::JOB_OUTCOME_SUCCESS
            } else {
                O::JOB_OUTCOME_SCRIPT
            }
            .into(),
            reason: if ok {
                String::new()
            } else {
                "integration tests failed (exit 101)".into()
            },
            ..Default::default()
        })
        .await;
}
