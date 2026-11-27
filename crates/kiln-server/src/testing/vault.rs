//! A Vault for tests of OIDC identity (docs/design/secrets.md, phase S6):
//! the end-to-end check is that a step logs in to Vault's JWT auth with its
//! token, as a deploy job would.

use std::time::{Duration, Instant};

use serde_json::{Value, json};
use uuid::Uuid;

use super::{docker, kiln_executor_available};

/// The Vault image tests use.
pub const VAULT_IMAGE: &str = "hashicorp/vault:1.21";

/// The port of the shared test Vault, clear of the other test services.
pub const VAULT_PORT: u16 = 54337;
const VAULT_CONTAINER: &str = "kiln-test-vault";
const VAULT_IMAGE_LABEL: &str = "dev.kiln.vault-image";
const ROOT_TOKEN: &str = "kiln-test-root";

/// A dev-mode Vault in a container on the host's network on 127.0.0.1, so
/// it reaches a [`super::TestServer`]'s issuer and job containers on the
/// host network reach it. Tests share one, `kiln-test-vault` on
/// [`VAULT_PORT`], started by the first test that needs it: dev mode keeps
/// everything in memory. Each test gets a JWT auth mount of its own,
/// disabled when it is dropped.
pub struct VaultServer {
    /// Its URL, `http://127.0.0.1:<port>`.
    pub url: String,
    /// The test's JWT auth mount, such as `jwt-1a2b3c4d`.
    pub mount: String,
    http: reqwest::Client,
}

impl VaultServer {
    /// Starts the shared Vault or reuses it, and enables a JWT auth mount
    /// that trusts `issuer` (fetching its discovery document). `None` when
    /// Docker isn't available (panicking instead if `KILN_REQUIRE_DOCKER`
    /// is set).
    pub async fn start(issuer: &str) -> Option<VaultServer> {
        if !kiln_executor_available() {
            return None;
        }
        shared_vault();
        let id = Uuid::now_v7().simple().to_string();
        let server = VaultServer {
            url: format!("http://127.0.0.1:{VAULT_PORT}"),
            mount: format!("jwt-{}", &id[id.len() - 8..]),
            http: reqwest::Client::new(),
        };
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let ok = server
                .http
                .get(format!("{}/v1/sys/health", server.url))
                .send()
                .await
                .is_ok_and(|r| r.status().is_success());
            if ok {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "Vault didn't start: docker logs {VAULT_CONTAINER}"
            );
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        server
            .call(
                &format!("sys/auth/{}", server.mount),
                json!({"type": "jwt"}),
            )
            .await;
        server
            .call(
                &format!("auth/{}/config", server.mount),
                json!({"oidc_discovery_url": issuer, "bound_issuer": issuer}),
            )
            .await;
        Some(server)
    }

    /// Adds a role that lets a token for `audience` with exactly `subject`
    /// log in.
    pub async fn role(&self, name: &str, audience: &str, subject: &str) {
        self.call(
            &format!("auth/{}/role/{name}", self.mount),
            json!({
                "role_type": "jwt",
                "bound_audiences": [audience],
                "bound_subject": subject,
                "user_claim": "sub",
                "token_policies": ["default"],
                "token_ttl": "1m",
            }),
        )
        .await;
    }

    async fn call(&self, path: &str, body: Value) {
        let r = self
            .http
            .post(format!("{}/v1/{path}", self.url))
            .header("X-Vault-Token", ROOT_TOKEN)
            .json(&body)
            .send()
            .await
            .unwrap();
        let status = r.status();
        assert!(
            status.is_success(),
            "Vault {path}: {status} {}",
            r.text().await.unwrap_or_default()
        );
    }
}

impl Drop for VaultServer {
    fn drop(&mut self) {
        let _ = docker(&[
            "exec".into(),
            "--env".into(),
            format!("VAULT_ADDR={}", self.url),
            "--env".into(),
            format!("VAULT_TOKEN={ROOT_TOKEN}"),
            VAULT_CONTAINER.into(),
            "vault".into(),
            "auth".into(),
            "disable".into(),
            self.mount.clone(),
        ]);
    }
}

/// Makes sure the shared test Vault is running, from [`VAULT_IMAGE`].
fn shared_vault() {
    let inspect = |format: &str| {
        docker(&[
            "inspect".into(),
            "--format".into(),
            format.into(),
            VAULT_CONTAINER.into(),
        ])
        .ok()
        .map(|s| s.trim().to_string())
    };
    let image = inspect(&format!(
        "{{{{index .Config.Labels \"{VAULT_IMAGE_LABEL}\"}}}}"
    ));
    if image.as_deref().is_some_and(|i| i != VAULT_IMAGE) {
        let _ = docker(&[
            "rm".into(),
            "--force".into(),
            "--volumes".into(),
            VAULT_CONTAINER.into(),
        ]);
    }
    match inspect("{{.State.Running}}").as_deref() {
        Some("true") => {}
        Some(_) => {
            let _ = docker(&["start".into(), VAULT_CONTAINER.into()]);
        }
        // Another test may create it at the same moment: then this fails
        // on the name, and the container is there anyway.
        None => {
            let args = [
                "run",
                "--detach",
                "--name",
                VAULT_CONTAINER,
                "--label",
                "dev.kiln.test=true",
                "--network",
                "host",
                "--cap-add",
                "IPC_LOCK",
                "--env",
            ];
            let mut args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
            args.extend([
                format!("VAULT_DEV_ROOT_TOKEN_ID={ROOT_TOKEN}"),
                "--env".into(),
                format!("VAULT_DEV_LISTEN_ADDRESS=127.0.0.1:{VAULT_PORT}"),
                "--label".into(),
                format!("{VAULT_IMAGE_LABEL}={VAULT_IMAGE}"),
                VAULT_IMAGE.into(),
            ]);
            let _ = docker(&args);
        }
    }
}
