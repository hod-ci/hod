//! Registries for tests: a zot container, which has the referrers API, and
//! the `registry:3` that `dev/start-test-services.sh` runs, which doesn't
//! (GHCR's case). Both on the host's network, plain HTTP on 127.0.0.1.

use std::process::Command;
use std::time::{Duration, Instant};

/// zot's image, pinned.
pub const ZOT_IMAGE: &str = "ghcr.io/project-zot/zot-minimal:v2.1.5";
const ZOT_NAME: &str = "kiln-test-zot";
/// Where zot listens.
pub const ZOT: &str = "127.0.0.1:54347";
/// Where `dev/start-test-services.sh` runs registry:3.
pub const DISTRIBUTION: &str = "127.0.0.1:54333";

/// Whether Docker is there; panics when `KILN_REQUIRE_DOCKER` is set and it
/// isn't, so CI can't skip these tests silently.
pub fn docker_available() -> bool {
    let ok = Command::new("docker")
        .args(["version", "--format", "{{.Server.Version}}"])
        .output()
        .is_ok_and(|o| o.status.success());
    if !ok && std::env::var_os("KILN_REQUIRE_DOCKER").is_some() {
        panic!("KILN_REQUIRE_DOCKER is set but docker isn't available");
    }
    ok
}

fn docker(args: &[&str]) -> Option<String> {
    let o = Command::new("docker").args(args).output().ok()?;
    o.status
        .success()
        .then(|| String::from_utf8_lossy(&o.stdout).trim().to_owned())
}

/// Starts zot if it isn't running, and waits until it answers. `None`
/// without Docker.
pub fn zot() -> Option<&'static str> {
    if !docker_available() {
        return None;
    }
    let label = "{{index .Config.Labels \"dev.kiln.zot-image\"}}";
    match docker(&[
        "inspect",
        "--format",
        &format!("{label} {{{{.State.Running}}}}"),
        ZOT_NAME,
    ])
    .as_deref()
    {
        Some(s) if s == format!("{ZOT_IMAGE} true") => {}
        Some(s) if s.starts_with(ZOT_IMAGE) => {
            docker(&["start", ZOT_NAME]);
        }
        found => {
            if found.is_some() {
                docker(&["rm", "-f", ZOT_NAME]);
            }
            let config = format!(
                r#"{{"storage":{{"rootDirectory":"/var/lib/registry"}},"http":{{"address":"127.0.0.1","port":"{}"}},"log":{{"level":"warn"}}}}"#,
                ZOT.rsplit_once(':').map_or("", |(_, p)| p)
            );
            // The image has no shell: the config goes in as a file.
            let file = std::env::temp_dir().join("kiln-test-zot.json");
            if std::fs::write(&file, config).is_err() {
                return None;
            }
            // A race with another test process ends with one container;
            // the loser's name clash is fine.
            docker(&[
                "run",
                "--detach",
                "--name",
                ZOT_NAME,
                "--network",
                "host",
                "--label",
                "dev.kiln.test=true",
                "--label",
                &format!("dev.kiln.zot-image={ZOT_IMAGE}"),
                "-v",
                &format!("{}:/etc/zot/config.json:ro", file.display()),
                ZOT_IMAGE,
            ]);
        }
    }
    wait(ZOT).then_some(ZOT)
}

/// The registry:3 of `dev/start-test-services.sh`, if it answers.
pub fn distribution() -> Option<&'static str> {
    if !docker_available() {
        return None;
    }
    let up = wait(DISTRIBUTION);
    if !up && std::env::var_os("KILN_REQUIRE_DOCKER").is_some() {
        panic!("registry:3 isn't running on {DISTRIBUTION}: run dev/start-test-services.sh");
    }
    up.then_some(DISTRIBUTION)
}

fn wait(addr: &str) -> bool {
    let deadline = Instant::now() + Duration::from_secs(60);
    while Instant::now() < deadline {
        // Something answering /v2/ with 200 or 401 is a registry.
        if registry_answers(addr) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    false
}

fn registry_answers(addr: &str) -> bool {
    use std::io::{Read, Write};
    let Ok(mut c) = std::net::TcpStream::connect(addr) else {
        return false;
    };
    let _ = c.set_read_timeout(Some(Duration::from_secs(2)));
    if c.write_all(format!("GET /v2/ HTTP/1.0\r\nHost: {addr}\r\n\r\n").as_bytes())
        .is_err()
    {
        return false;
    }
    let mut buf = [0u8; 16];
    let n = c.read(&mut buf).unwrap_or(0);
    let head = String::from_utf8_lossy(&buf[..n]);
    head.starts_with("HTTP/1.1 200") || head.starts_with("HTTP/1.0 200") || head.contains(" 401")
}

/// A repository name no other test uses.
pub fn unique(name: &str) -> String {
    use std::sync::atomic::{AtomicU32, Ordering};
    static N: AtomicU32 = AtomicU32::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    format!(
        "test/{name}-{}-{nanos}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    )
}
