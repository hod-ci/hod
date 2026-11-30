//! A Garage for tests of `s3://` storage: an S3-compatible store that checks
//! a signed `x-amz-checksum-sha256` (since 1.0), as S3 does, so upload URLs
//! are held to their content (design/research/server-hardening.md).

use std::time::{Duration, Instant};

use super::{docker, kiln_executor_available};

/// The Garage image tests use.
pub const GARAGE_IMAGE: &str = "dxflrs/garage:v2.6.0";

/// The S3 port of the shared test Garage, clear of the other test services;
/// its RPC port is the next one.
pub const GARAGE_PORT: u16 = 54348;
const GARAGE_CONTAINER: &str = "kiln-test-garage";
const GARAGE_IMAGE_LABEL: &str = "dev.kiln.garage-image";
/// The bucket the store starts with.
pub const GARAGE_BUCKET: &str = "kiln-test";
const ACCESS_KEY: &str = "GKkilntest0001";
const SECRET_KEY: &str = "kiln-test-secret-key-0001";

/// The shared test Garage, `kiln-test-garage` on [`GARAGE_PORT`], on the
/// host's network: a single node with one bucket and one key, started by
/// the first test that needs it. Tests keep apart by key prefix.
pub struct Garage {
    /// Its S3 endpoint, `http://127.0.0.1:<port>`.
    pub endpoint: String,
}

impl Garage {
    /// Starts the shared Garage or reuses it, and waits until it answers.
    /// `None` when Docker isn't available (panicking instead if
    /// `KILN_REQUIRE_DOCKER` is set).
    pub fn start() -> Option<Garage> {
        if !kiln_executor_available() {
            return None;
        }
        shared_garage();
        let deadline = Instant::now() + Duration::from_secs(60);
        while std::net::TcpStream::connect(("127.0.0.1", GARAGE_PORT)).is_err() {
            assert!(
                Instant::now() < deadline,
                "Garage didn't start: docker logs {GARAGE_CONTAINER}"
            );
            std::thread::sleep(Duration::from_millis(200));
        }
        Some(Garage {
            endpoint: format!("http://127.0.0.1:{GARAGE_PORT}"),
        })
    }

    /// The `object_store` S3 options that reach it, over the environment's.
    pub fn s3_options(&self) -> Vec<(String, String)> {
        [
            ("aws_endpoint", self.endpoint.as_str()),
            ("aws_access_key_id", ACCESS_KEY),
            ("aws_secret_access_key", SECRET_KEY),
            ("aws_region", "garage"),
            ("aws_allow_http", "true"),
            ("aws_virtual_hosted_style_request", "false"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
    }
}

/// Makes sure the shared test Garage is running, from [`GARAGE_IMAGE`].
fn shared_garage() {
    let inspect = |format: &str| {
        docker(&[
            "inspect".into(),
            "--format".into(),
            format.into(),
            GARAGE_CONTAINER.into(),
        ])
        .ok()
        .map(|s| s.trim().to_string())
    };
    let image = inspect(&format!(
        "{{{{index .Config.Labels \"{GARAGE_IMAGE_LABEL}\"}}}}"
    ));
    if image.as_deref().is_some_and(|i| i != GARAGE_IMAGE) {
        let _ = docker(&[
            "rm".into(),
            "--force".into(),
            "--volumes".into(),
            GARAGE_CONTAINER.into(),
        ]);
    }
    // The image has no shell: the config goes in as a file, written again
    // before a start too, since a reboot clears the temporary directory a
    // stopped container still mounts it from.
    let config = std::env::temp_dir().join("kiln-test-garage.toml");
    let write_config = || {
        let rpc = GARAGE_PORT + 1;
        let text = format!(
            r#"metadata_dir = "/var/lib/garage/meta"
data_dir = "/var/lib/garage/data"
db_engine = "sqlite"
replication_factor = 1
rpc_bind_addr = "127.0.0.1:{rpc}"
rpc_public_addr = "127.0.0.1:{rpc}"
rpc_secret = "{secret}"

[s3_api]
s3_region = "garage"
api_bind_addr = "127.0.0.1:{GARAGE_PORT}"
"#,
            secret = "0".repeat(63) + "1",
        );
        std::fs::write(&config, text).is_ok()
    };
    match inspect("{{.State.Running}}").as_deref() {
        Some("true") => {}
        Some(_) => {
            if write_config() {
                let _ = docker(&["start".into(), GARAGE_CONTAINER.into()]);
            }
        }
        // Another test may create it at the same moment: then this fails
        // on the name, and the container is there anyway.
        None => {
            if !write_config() {
                return;
            }
            let args: Vec<String> = [
                "run",
                "--detach",
                "--name",
                GARAGE_CONTAINER,
                "--label",
                "dev.kiln.test=true",
                "--network",
                "host",
            ]
            .iter()
            .map(|a| a.to_string())
            .chain([
                "--label".into(),
                format!("{GARAGE_IMAGE_LABEL}={GARAGE_IMAGE}"),
                "--env".into(),
                format!("GARAGE_DEFAULT_ACCESS_KEY={ACCESS_KEY}"),
                "--env".into(),
                format!("GARAGE_DEFAULT_SECRET_KEY={SECRET_KEY}"),
                "--env".into(),
                format!("GARAGE_DEFAULT_BUCKET={GARAGE_BUCKET}"),
                "-v".into(),
                format!("{}:/etc/garage.toml:ro", config.display()),
                GARAGE_IMAGE.into(),
                "/garage".into(),
                "server".into(),
                "--single-node".into(),
                "--default-bucket".into(),
            ])
            .collect();
            let _ = docker(&args);
        }
    }
}
