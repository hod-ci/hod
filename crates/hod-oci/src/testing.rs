//! Registries for tests: a zot container, which has the referrers API, and
//! the `registry:3` that `dev/start-test-services.sh` runs, which doesn't
//! (GHCR's case). Both on the host's network, plain HTTP on 127.0.0.1.

use std::process::Command;
use std::time::{Duration, Instant};

/// zot's image, pinned.
pub const ZOT_IMAGE: &str = "ghcr.io/project-zot/zot-minimal:v2.1.5";
const ZOT_NAME: &str = "hod-test-zot";
/// Where zot listens.
pub const ZOT: &str = "127.0.0.1:54347";
/// Where `dev/start-test-services.sh` runs registry:3.
pub const DISTRIBUTION: &str = "127.0.0.1:54333";

/// Whether Docker is there; panics when `HOD_REQUIRE_DOCKER` is set and it
/// isn't, so CI can't skip these tests silently.
pub fn docker_available() -> bool {
    let ok = Command::new("docker")
        .args(["version", "--format", "{{.Server.Version}}"])
        .output()
        .is_ok_and(|o| o.status.success());
    if !ok && std::env::var_os("HOD_REQUIRE_DOCKER").is_some() {
        panic!("HOD_REQUIRE_DOCKER is set but docker isn't available");
    }
    ok
}

fn docker(args: &[&str]) -> Option<String> {
    let o = Command::new("docker").args(args).output().ok()?;
    o.status
        .success()
        .then(|| String::from_utf8_lossy(&o.stdout).trim().to_owned())
}

/// The zot container's settings, in its `sh.hod.test.config` label: a
/// container with another value (or none) was made by older code, and is
/// replaced. Bump it when the container's arguments or config change.
const ZOT_CONFIG: &str = "2";

/// Starts zot if it isn't running, and waits until it answers. `None`
/// without Docker. A zot that has stopped is made again, once; if it still
/// doesn't answer, this panics when `HOD_REQUIRE_DOCKER` is set, so CI can't
/// skip the registry tests silently.
pub fn zot() -> Option<&'static str> {
    if !docker_available() {
        return None;
    }
    // One test process at a time starts or replaces the container: without
    // the lock, one could remove it while another waits for it.
    let path = std::env::temp_dir().join("hod-test-zot.lock");
    let lock = std::fs::File::create(&path).and_then(|f| f.lock().map(|()| f));
    let _lock = match lock {
        Ok(f) => f,
        Err(e) if std::env::var_os("HOD_REQUIRE_DOCKER").is_some() => {
            panic!("locking {}: {e}", path.display())
        }
        Err(_) => return None,
    };
    if start_zot() && wait(ZOT) {
        return Some(ZOT);
    }
    // Made again only when it has stopped (a broken config, an exit at
    // start): one still running is only slow, and other test processes
    // may be pushing to it.
    let running = docker(&["inspect", "--format", "{{.State.Running}}", ZOT_NAME]);
    if running.as_deref() != Some("true") {
        docker(&["rm", "--force", ZOT_NAME]);
        if start_zot() && wait(ZOT) {
            return Some(ZOT);
        }
    }
    if std::env::var_os("HOD_REQUIRE_DOCKER").is_some() {
        let logs = Command::new("docker")
            .args(["logs", "--tail", "5", ZOT_NAME])
            .output()
            .map(|o| {
                String::from_utf8_lossy(&o.stdout).into_owned()
                    + &String::from_utf8_lossy(&o.stderr)
            })
            .unwrap_or_default();
        panic!("zot doesn't answer on {ZOT}: {}", logs.trim());
    }
    None
}

/// Starts the zot container, making it if it's missing or was made by
/// older code; returns whether it started.
fn start_zot() -> bool {
    let labels = r#"{{index .Config.Labels "sh.hod.zot-image"}} {{index .Config.Labels "sh.hod.test.config"}}"#;
    let wanted = format!("{ZOT_IMAGE} {ZOT_CONFIG}");
    match docker(&[
        "inspect",
        "--format",
        &format!("{labels} {{{{.State.Running}}}}"),
        ZOT_NAME,
    ]) {
        Some(s) if s == format!("{wanted} true") => return true,
        Some(s) if s == format!("{wanted} false") => {}
        found => {
            if found.is_some() {
                docker(&["rm", "--force", ZOT_NAME]);
            }
            let made = docker(&[
                "create",
                "--name",
                ZOT_NAME,
                "--network",
                "host",
                "--label",
                "sh.hod.test=true",
                "--label",
                &format!("sh.hod.zot-image={ZOT_IMAGE}"),
                "--label",
                &format!("sh.hod.test.config={ZOT_CONFIG}"),
                ZOT_IMAGE,
            ]);
            if made.is_none() {
                return false;
            }
        }
    }
    copy_zot_config() && docker(&["start", ZOT_NAME]).is_some()
}

/// Copies zot's config into its container. The image has no shell, so the
/// config goes in as a file. It's copied, not bind-mounted: in CI the
/// Docker daemon is the job's dind sidecar, which can't see this
/// container's files, and a mount from a temporary directory breaks once
/// the directory is cleared.
fn copy_zot_config() -> bool {
    let config = format!(
        r#"{{"storage":{{"rootDirectory":"/var/lib/registry"}},"http":{{"address":"127.0.0.1","port":"{}"}},"log":{{"level":"warn"}}}}"#,
        ZOT.rsplit_once(':').map_or("", |(_, p)| p)
    );
    let file = std::env::temp_dir().join(format!("hod-test-zot-{}.json", std::process::id()));
    if std::fs::write(&file, config).is_err() {
        return false;
    }
    let copied = docker(&[
        "cp",
        &file.display().to_string(),
        &format!("{ZOT_NAME}:/etc/zot/config.json"),
    ]);
    let _ = std::fs::remove_file(&file);
    copied.is_some()
}

/// The registry:3 of `dev/start-test-services.sh`, if it answers.
pub fn distribution() -> Option<&'static str> {
    if !docker_available() {
        return None;
    }
    let up = wait(DISTRIBUTION);
    if !up && std::env::var_os("HOD_REQUIRE_DOCKER").is_some() {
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
