//! The kiln-runner builds the server hands out (ADR-0007): `kiln runner
//! start` installs the one for its machine from here, so a runner is the
//! server's own version, with no release host to reach or log in to. The
//! directory (`KILN_RUNNER_DOWNLOADS`) holds `<target>/kiln-runner`, such as
//! `x86_64-unknown-linux-musl/kiln-runner`; the image ships both Linux
//! architectures there.

use std::io::Read;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

/// The runner's file name in each target's directory.
pub const BINARY: &str = "kiln-runner";

/// The builds found at start.
#[derive(Debug, Clone, Default)]
pub struct RunnerDownloads {
    builds: Vec<Build>,
}

/// One build.
#[derive(Debug, Clone)]
pub struct Build {
    /// Its target triple: the directory's name.
    pub target: String,
    /// Where the binary is.
    pub path: PathBuf,
    /// SHA-256 of the binary, in hex.
    pub sha256: String,
    /// Its size in bytes.
    pub size: u64,
}

impl RunnerDownloads {
    /// Reads `dir` and hashes every build in it. A missing directory means
    /// none, as on a server built without them; any other error is one.
    pub fn scan(dir: &Path) -> Result<RunnerDownloads, String> {
        let entries = match std::fs::read_dir(dir) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(RunnerDownloads::default());
            }
            Err(e) => return Err(format!("{}: {e}", dir.display())),
        };
        let mut builds = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|e| format!("{}: {e}", dir.display()))?;
            let Some(target) = entry.file_name().to_str().map(str::to_string) else {
                continue;
            };
            let path = entry.path().join(BINARY);
            if !is_target(&target) || !path.is_file() {
                continue;
            }
            let (sha256, size) = hash(&path)?;
            builds.push(Build {
                target,
                path,
                sha256,
                size,
            });
        }
        builds.sort_by(|a, b| a.target.cmp(&b.target));
        Ok(RunnerDownloads { builds })
    }

    /// Every build, by target.
    pub fn builds(&self) -> &[Build] {
        &self.builds
    }

    /// The build for `target`, if there is one.
    pub fn get(&self, target: &str) -> Option<&Build> {
        self.builds.iter().find(|b| b.target == target)
    }
}

/// Whether `name` looks like a target triple: lowercase letters, digits,
/// `_` and at least one `-`.
fn is_target(name: &str) -> bool {
    name.contains('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

/// The file's SHA-256, in hex, and its size.
fn hash(path: &Path) -> Result<(String, u64), String> {
    let mut file = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0; 1 << 16];
    let mut size = 0u64;
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        size += n as u64;
    }
    Ok((hex::encode(hasher.finalize()), size))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scan_finds_builds_and_skips_the_rest() {
        let dir =
            std::env::temp_dir().join(format!("kiln-runner-downloads-{}", uuid::Uuid::now_v7()));
        for target in [
            "x86_64-unknown-linux-musl",
            "aarch64-unknown-linux-musl",
            "notes",
        ] {
            std::fs::create_dir_all(dir.join(target)).unwrap();
            std::fs::write(dir.join(target).join(BINARY), target).unwrap();
        }
        std::fs::create_dir_all(dir.join("empty-target")).unwrap();
        let d = RunnerDownloads::scan(&dir).unwrap();
        let targets: Vec<&str> = d.builds().iter().map(|b| b.target.as_str()).collect();
        assert_eq!(
            targets,
            ["aarch64-unknown-linux-musl", "x86_64-unknown-linux-musl"]
        );
        let b = d.get("x86_64-unknown-linux-musl").unwrap();
        assert_eq!(b.size, 25);
        assert_eq!(
            b.sha256,
            hex::encode(Sha256::digest(b"x86_64-unknown-linux-musl"))
        );
        assert!(d.get("../etc").is_none());
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(RunnerDownloads::scan(&dir).unwrap().builds().is_empty());
    }
}
