//! Finding and installing kiln-runner for `kiln runner start` and
//! `kiln runner install`. The server hands out the build of its own version
//! (`GET /api/v1/runner-downloads`, ADR-0007), so the runner matches the
//! server with no release host to reach or log in to.
//!
//! An install goes into `$XDG_DATA_HOME/kiln/runners/<version>-<sha>/`,
//! named by its checksum as well, since development builds all have one
//! version. It is downloaded next to its final place, checked against the
//! size and SHA-256 the server listed, made executable, and then renamed
//! into place, so a half-written runner is never run.

use anyhow::Context as _;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use kiln_api::{PREFIX, RunnerDownload, RunnerDownloads};
use sha2::{Digest, Sha256};

use crate::Result;
use crate::api::Server;

/// The runner's binary name.
pub(crate) const RUNNER: &str = "kiln-runner";

/// Says yes to installing without asking: for scripts and services.
const YES_VAR: &str = "KILN_RUNNER_INSTALL";

/// A runner ready to run.
pub(crate) struct Found {
    pub(crate) path: PathBuf,
}

/// The runner, without asking the server: `KILN_RUNNER_BIN`, `kiln-runner`
/// on `PATH`, else the newest one installed. For `--help`, which must work
/// offline.
pub(crate) fn find_local() -> Option<PathBuf> {
    find_given().or_else(newest_installed)
}

/// `KILN_RUNNER_BIN`, else `kiln-runner` on `PATH`: a runner someone put
/// there, used as it is.
fn find_given() -> Option<PathBuf> {
    if let Some(bin) = std::env::var_os("KILN_RUNNER_BIN").filter(|b| !b.is_empty()) {
        return Some(PathBuf::from(bin));
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(RUNNER))
        .find(|p| is_executable(p))
}

/// How `ensure` may install a missing runner.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Consent {
    /// `kiln runner install`: it was asked for.
    Given,
    /// `kiln runner start`: ask on a terminal, or take `KILN_RUNNER_INSTALL`.
    Ask,
}

/// The runner for `server`: one given (`KILN_RUNNER_BIN`, `PATH`), else the
/// installed build of the server's version, else that build installed now.
/// When the server can't be reached, the newest installed runner, with a
/// warning: the runner keeps trying the server itself.
pub(crate) fn ensure(server: &Server, consent: Consent) -> Result<Found> {
    if consent == Consent::Ask
        && let Some(path) = find_given()
    {
        return Ok(Found { path });
    }
    let target = target()?;
    let listing = match list(server) {
        Ok(l) => l,
        Err(e) => {
            if consent == Consent::Ask
                && let Some(path) = newest_installed()
            {
                eprintln!(
                    "warning: {e}; starting the newest installed runner, {}",
                    path.display()
                );
                return Ok(Found { path });
            }
            return Err(e);
        }
    };
    let Some(build) = listing.downloads.iter().find(|d| d.target == target) else {
        return Err(anyhow::anyhow!(
            "{} has no {RUNNER} for {target}: install it yourself from the release archives, and put it on PATH",
            server.url
        ));
    };
    let path = install_path(&listing.version, build)?;
    if path.is_file() {
        return Ok(Found { path });
    }
    if consent == Consent::Ask && !may_install(server, &listing.version)? {
        return Err(anyhow::anyhow!(
            "{RUNNER} {} isn't installed: run `kiln runner install` first, or set {YES_VAR}=yes",
            listing.version
        ));
    }
    eprintln!(
        "kiln: installing {RUNNER} {} for {target} from {}",
        listing.version, server.url
    );
    download(server, build, &path)?;
    Ok(Found { path })
}

/// Whether to install now: `KILN_RUNNER_INSTALL`, else the answer on a
/// terminal. Never asks when piped or in CI (docs/design/cli.md).
fn may_install(server: &Server, version: &str) -> Result<bool> {
    if let Some(v) = std::env::var_os(YES_VAR) {
        let v = v.to_string_lossy().to_ascii_lowercase();
        return Ok(matches!(v.as_str(), "1" | "yes" | "true"));
    }
    if !crate::context::interactive() {
        return Ok(false);
    }
    Ok(dialoguer::Confirm::new()
        .with_prompt(format!(
            "kiln runner needs {RUNNER} {version} from {}. Install it now?",
            server.url
        ))
        .default(true)
        .interact()?)
}

/// The builds the server hands out.
fn list(server: &Server) -> Result<RunnerDownloads> {
    let url = format!("{}{PREFIX}/runner-downloads", server.url);
    let resp = server
        .public_client(Duration::from_secs(30))?
        .get(&url)
        .send()
        .with_context(|| format!("asking {} for its {RUNNER}", server.url))?;
    if !resp.status().is_success() {
        return Err(anyhow::anyhow!(
            "asking {} for its {RUNNER}: {}",
            server.url,
            resp.status()
        ));
    }
    Ok(resp.json()?)
}

/// Downloads `build` to `path`, checking its size and SHA-256.
fn download(server: &Server, build: &RunnerDownload, path: &Path) -> Result<()> {
    let dir = path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("an install path has a directory"))?;
    std::fs::create_dir_all(dir).with_context(|| dir.display().to_string())?;
    let url = format!("{}{PREFIX}/runner-downloads/{}", server.url, build.target);
    let mut resp = server
        .public_client(Duration::from_secs(600))?
        .get(&url)
        .send()
        .and_then(reqwest::blocking::Response::error_for_status)
        .with_context(|| format!("downloading {url}"))?;
    // Its own name per process: two installs at once (runners started
    // together) never write the same file, and the last rename wins with the
    // same bytes.
    let partial = dir.join(format!(".{RUNNER}.{}.partial", std::process::id()));
    let result = (|| -> Result<()> {
        let mut out =
            std::fs::File::create(&partial).with_context(|| partial.display().to_string())?;
        let mut hasher = Sha256::new();
        let mut size = 0u64;
        let mut buf = vec![0; 1 << 16];
        loop {
            let n = resp
                .read(&mut buf)
                .with_context(|| format!("downloading {url}"))?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            out.write_all(&buf[..n])
                .with_context(|| partial.display().to_string())?;
            size += n as u64;
        }
        out.sync_all()
            .with_context(|| partial.display().to_string())?;
        let sha256 = hex::encode(hasher.finalize());
        if size != build.size || sha256 != build.sha256 {
            return Err(anyhow::anyhow!(
                "the {RUNNER} from {url} isn't the one the server listed ({size} bytes, SHA-256 {sha256}; want {} bytes, {}): not installed",
                build.size,
                build.sha256
            ));
        }
        set_executable(&partial)?;
        std::fs::rename(&partial, path).with_context(|| path.display().to_string())?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&partial);
    }
    result
}

/// This machine's runner target. Runners run on Linux only, as static musl
/// binaries.
fn target() -> Result<String> {
    if std::env::consts::OS != "linux" {
        return Err(anyhow::anyhow!(
            "runners run on Linux; this is {}",
            std::env::consts::OS
        ));
    }
    Ok(format!("{}-unknown-linux-musl", std::env::consts::ARCH))
}

/// Where runners are installed: `$XDG_DATA_HOME/kiln/runners`, or
/// `~/.local/share/kiln/runners`.
fn runners_dir() -> Result<PathBuf> {
    let data = match std::env::var_os("XDG_DATA_HOME").filter(|d| !d.is_empty()) {
        Some(d) => PathBuf::from(d),
        None => {
            let home = std::env::var_os("HOME")
                .filter(|h| !h.is_empty())
                .ok_or_else(|| {
                    anyhow::anyhow!("no HOME or XDG_DATA_HOME to install kiln-runner into")
                })?;
            PathBuf::from(home).join(".local").join("share")
        }
    };
    Ok(data.join("kiln").join("runners"))
}

/// Where `build` of `version` goes.
fn install_path(version: &str, build: &RunnerDownload) -> Result<PathBuf> {
    // The checksum comes from the server too, and names the directory.
    if build.sha256.len() != 64 || !build.sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(anyhow::anyhow!(
            "the server listed {RUNNER} with SHA-256 {:?}, which isn't one",
            build.sha256
        ));
    }
    let sha = &build.sha256[..12];
    // The version comes from the server: keep it to a plain directory name.
    let version: String = version
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    Ok(runners_dir()?.join(format!("{version}-{sha}")).join(RUNNER))
}

/// The most recently installed runner, if any.
fn newest_installed() -> Option<PathBuf> {
    let dir = runners_dir().ok()?;
    std::fs::read_dir(dir)
        .ok()?
        .filter_map(|e| e.ok())
        .map(|e| e.path().join(RUNNER))
        .filter(|p| is_executable(p))
        .max_by_key(|p| p.metadata().and_then(|m| m.modified()).ok())
}

fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

fn set_executable(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
        .map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_paths_name_the_version_and_checksum() {
        let build = RunnerDownload {
            target: "x86_64-unknown-linux-musl".into(),
            sha256: "0123456789abcdef".repeat(4),
            size: 1,
        };
        let p = install_path("1.2.0-rc.1/../x", &build).unwrap();
        let dir = p.parent().unwrap().file_name().unwrap().to_str().unwrap();
        assert_eq!(dir, "1.2.0-rc.1_.._x-0123456789ab");
        assert_eq!(p.file_name().unwrap(), RUNNER);
        let bad = RunnerDownload {
            sha256: "../../../..".into(),
            ..build
        };
        assert!(install_path("1.0.0", &bad).is_err());
    }
}
