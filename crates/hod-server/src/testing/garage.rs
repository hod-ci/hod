//! A Garage for tests of `s3://` storage: an S3-compatible store that checks
//! a signed `x-amz-checksum-sha256` (since 1.0), as S3 does, so upload URLs
//! are held to their content (design/research/server-hardening.md).

use std::time::{Duration, Instant};

use super::{Container, docker, hod_executor_available, shared_container};

/// The Garage image tests use.
pub const GARAGE_IMAGE: &str = "dxflrs/garage:v2.6.0";

/// The S3 port of the shared test Garage, clear of the other test services;
/// its RPC port is the next one. Below Linux's ephemeral range (32768 and
/// up): Garage starts with the first test that needs it, and in CI the
/// job's network is shared by everything the tests start, so a port in the
/// range can already be taken by then (in CI, one was).
pub const GARAGE_PORT: u16 = 31348;
const GARAGE_CONTAINER: &str = "hod-test-garage";
const GARAGE_IMAGE_LABEL: &str = "sh.hod.garage-image";
/// The bucket the store starts with.
pub const GARAGE_BUCKET: &str = "hod-test";
const ACCESS_KEY: &str = "GKhodtest0001";
const SECRET_KEY: &str = "hod-test-secret-key-0001";

/// The shared test Garage, `hod-test-garage` on [`GARAGE_PORT`], on the
/// host's network: a single node with one bucket and one key, started by
/// the first test that needs it. Tests keep apart by key prefix.
pub struct Garage {
    /// Its S3 endpoint, `http://127.0.0.1:<port>`.
    pub endpoint: String,
}

impl Garage {
    /// Starts the shared Garage or reuses it, and waits until it answers.
    /// `None` when Docker isn't available (panicking instead if
    /// `HOD_REQUIRE_DOCKER` is set).
    pub fn start() -> Option<Garage> {
        if !hod_executor_available() {
            return None;
        }
        let started = shared_garage();
        let deadline = Instant::now() + Duration::from_secs(60);
        while std::net::TcpStream::connect(("127.0.0.1", GARAGE_PORT)).is_err() {
            assert!(Instant::now() < deadline, "{}", not_started(&started));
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

/// Why the shared Garage isn't answering, for the test's failure. In CI its
/// container lives in the job's own Docker daemon, which is gone by the time
/// anyone could run `docker logs`.
fn not_started(started: &Result<(), String>) -> String {
    let mut out = String::from("Garage didn't start");
    if let Err(e) = started {
        // A test that lost the race to create it fails on the name: that is
        // harmless, and the container's state below tells.
        out.push_str(&format!("\nstarting it: {e}"));
    }
    match docker([
        "inspect",
        "--format",
        "{{.State.Status}}, exit code {{.State.ExitCode}} {{.State.Error}}",
        GARAGE_CONTAINER,
    ]) {
        Ok(state) => out.push_str(&format!("\ncontainer: {}", state.trim())),
        Err(e) => out.push_str(&format!("\nno container: {e}")),
    }
    // Garage logs to stderr, which `docker()` leaves out on success.
    if let Ok(logs) = std::process::Command::new("docker")
        .args(["logs", "--tail", "30", GARAGE_CONTAINER])
        .output()
    {
        out.push_str("\nits last log lines:\n");
        out.push_str(&String::from_utf8_lossy(&logs.stdout));
        out.push_str(&String::from_utf8_lossy(&logs.stderr));
    }
    out
}

/// Makes sure the shared test Garage is running, from [`GARAGE_IMAGE`]: an
/// error says why it couldn't be started.
fn shared_garage() -> Result<(), String> {
    // The image has no shell: the config goes in as a file, copied into the
    // container before it starts. Copied, not bind-mounted: in CI the
    // Docker daemon is the job's dind sidecar, which can't see this
    // container's files, so a mount would give Garage an empty directory
    // and its default ports.
    let config = std::env::temp_dir().join("hod-test-garage.toml");
    let copy_config = || {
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
        std::fs::write(&config, text).map_err(|e| format!("writing {}: {e}", config.display()))?;
        let from = config.display().to_string();
        let to = format!("{GARAGE_CONTAINER}:/etc/garage.toml");
        docker(["cp", from.as_str(), to.as_str()]).map(drop)
    };
    // The label names the port too, so a Garage made with another port is
    // replaced rather than reused.
    let made_from = format!("{GARAGE_IMAGE} on port {GARAGE_PORT}");
    match shared_container(GARAGE_CONTAINER, &made_from, GARAGE_IMAGE_LABEL) {
        Container::Running => Ok(()),
        Container::Stopped => {
            copy_config()?;
            docker(["start", GARAGE_CONTAINER]).map(drop)
        }
        // Another test may create it at the same moment: then this fails
        // on the name, and the container is there anyway.
        Container::Missing => {
            let label = format!("{GARAGE_IMAGE_LABEL}={made_from}");
            let access_key = format!("GARAGE_DEFAULT_ACCESS_KEY={ACCESS_KEY}");
            let secret_key = format!("GARAGE_DEFAULT_SECRET_KEY={SECRET_KEY}");
            let bucket = format!("GARAGE_DEFAULT_BUCKET={GARAGE_BUCKET}");
            docker([
                "create",
                "--name",
                GARAGE_CONTAINER,
                "--label",
                "sh.hod.test=true",
                "--network",
                "host",
                "--label",
                &label,
                "--env",
                &access_key,
                "--env",
                &secret_key,
                "--env",
                &bucket,
                GARAGE_IMAGE,
                "/garage",
                "server",
                "--single-node",
                "--default-bucket",
            ])?;
            copy_config()?;
            docker(["start", GARAGE_CONTAINER]).map(drop)
        }
    }
}
