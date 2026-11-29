//! A runner's identity (ADR-0013, runner-protocol.md section 2): its ID on
//! one server, the audience its assertions name, and its Ed25519 key.
//!
//! A runner keeps them in its state directory, so a restarted runner is the
//! same runner and needs no registration token:
//! - `runner.json`: the server URL, the runner ID and the audience;
//! - `runner.key`: the private key's seed, in hex, readable only by its
//!   owner.

use anyhow::Context as _;
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use kiln_runner_proto::identity::{self, SigningKey};
use serde::{Deserialize, Serialize};

use crate::Result;

/// How long an assertion lives: long enough for a slow network, far under
/// the server's 5-minute limit.
const ASSERTION_TTL_SECS: i64 = 120;

/// Who this runner is on its server.
pub(crate) struct Identity {
    /// Runner ID.
    pub(crate) runner_id: String,
    /// What assertions name as `aud`: the server's public URL.
    pub(crate) audience: String,
    key: SigningKey,
}

#[derive(Serialize, Deserialize)]
struct State {
    server: String,
    runner_id: String,
    audience: String,
}

impl Identity {
    /// A new key, for registering.
    pub(crate) fn new_key() -> Result<SigningKey> {
        identity::generate().map_err(|e| anyhow::anyhow!("generating a key: {e}"))
    }

    /// The identity `key` got when it registered.
    pub(crate) fn new(runner_id: String, audience: String, key: SigningKey) -> Identity {
        Identity {
            runner_id,
            audience,
            key,
        }
    }

    /// The identity saved in `dir` for `server`, if there is one. Fails if
    /// `dir` belongs to a runner of another server.
    pub(crate) fn load(dir: &Path, server: &str) -> Result<Option<Identity>> {
        let state_file = dir.join("runner.json");
        let state = match std::fs::read(&state_file) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(anyhow::anyhow!("{}: {e}", state_file.display())),
        };
        let state: State =
            serde_json::from_slice(&state).with_context(|| state_file.display().to_string())?;
        if state.server != server {
            return Err(anyhow::anyhow!(
                "{} is the state directory of a runner of {}, not {server}; pass another --state-dir",
                dir.display(),
                state.server
            ));
        }
        let key_file = dir.join("runner.key");
        let meta = std::fs::metadata(&key_file).with_context(|| key_file.display().to_string())?;
        if meta.permissions().mode() & 0o077 != 0 {
            return Err(anyhow::anyhow!(
                "{} can be read by other users; chmod 600 it, or delete the state directory to register again",
                key_file.display()
            ));
        }
        let hex_seed =
            std::fs::read_to_string(&key_file).with_context(|| key_file.display().to_string())?;
        let seed: [u8; 32] = hex::decode(hex_seed.trim())
            .ok()
            .and_then(|b| b.try_into().ok())
            .ok_or_else(|| anyhow::anyhow!("{}: not a key", key_file.display()))?;
        Ok(Some(Identity {
            runner_id: state.runner_id,
            audience: state.audience,
            key: SigningKey::from_bytes(&seed),
        }))
    }

    /// Saves the identity in `dir`, for `server`: the key first, readable
    /// only by its owner, then the state file.
    pub(crate) fn save(&self, dir: &Path, server: &str) -> Result<()> {
        // Created private, so there's no moment it is readable by others;
        // then made private in case it already existed.
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .with_context(|| dir.display().to_string())?;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
            .with_context(|| dir.display().to_string())?;
        write_new(
            &dir.join("runner.key"),
            hex::encode(self.key.to_bytes()).as_bytes(),
        )?;
        let state = serde_json::to_vec_pretty(&State {
            server: server.into(),
            runner_id: self.runner_id.clone(),
            audience: self.audience.clone(),
        })?;
        write_new(&dir.join("runner.json"), &state)
    }

    /// Forgets the saved identity. The runner never does this itself: a
    /// new registration replaces it ([`Identity::save`]).
    #[cfg(test)]
    pub(crate) fn forget(dir: &Path) {
        let _ = std::fs::remove_file(dir.join("runner.json"));
        let _ = std::fs::remove_file(dir.join("runner.key"));
    }

    /// A fresh assertion that this runner holds its key.
    pub(crate) fn assertion(&self) -> Result<String> {
        let mut jti = [0u8; 16];
        getrandom::fill(&mut jti).map_err(|e| anyhow::anyhow!("random: {e}"))?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .context("the clock is before 1970")?
            .as_secs();
        Ok(identity::sign(
            &self.key,
            &self.runner_id,
            &self.audience,
            i64::try_from(now).unwrap_or(i64::MAX),
            ASSERTION_TTL_SECS,
            &hex::encode(jti),
        ))
    }
}

/// Writes `data` to `path` through a temporary file readable only by its
/// owner, then renames it into place.
fn write_new(path: &Path, data: &[u8]) -> Result<()> {
    let tmp: PathBuf = path.with_extension("tmp");
    let _ = std::fs::remove_file(&tmp);
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .with_context(|| tmp.display().to_string())?;
    f.write_all(data)
        .and_then(|()| f.sync_all())
        .with_context(|| tmp.display().to_string())?;
    std::fs::rename(&tmp, path).with_context(|| path.display().to_string())?;
    Ok(())
}

/// The default state directory: `$XDG_STATE_HOME/kiln/runner`, or
/// `~/.local/state/kiln/runner`.
pub(crate) fn default_state_dir() -> Result<PathBuf> {
    if let Some(d) = std::env::var_os("XDG_STATE_HOME").filter(|d| !d.is_empty()) {
        return Ok(PathBuf::from(d).join("kiln/runner"));
    }
    let home = std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .ok_or_else(|| anyhow::anyhow!("no HOME or XDG_STATE_HOME: pass --state-dir"))?;
    Ok(PathBuf::from(home).join(".local/state/kiln/runner"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir() -> PathBuf {
        let d = std::env::temp_dir().join(format!("kiln-identity-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn identities_are_saved_and_loaded() {
        let d = dir();
        assert!(Identity::load(&d, "http://a").unwrap().is_none());
        let id = Identity::new(
            "r1".into(),
            "http://a".into(),
            SigningKey::from_bytes(&[3; 32]),
        );
        id.save(&d, "http://a").unwrap();
        let mode = std::fs::metadata(d.join("runner.key"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        let back = Identity::load(&d, "http://a").unwrap().unwrap();
        assert_eq!(
            (back.runner_id.as_str(), back.audience.as_str()),
            ("r1", "http://a")
        );
        let t = back.assertion().unwrap();
        let now = i64::try_from(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs(),
        )
        .unwrap();
        let claims = identity::verify(&t, &id.key.verifying_key(), "http://a", now).unwrap();
        assert_eq!(claims.runner_id, "r1");
        assert_ne!(
            back.assertion().unwrap(),
            t,
            "each assertion has its own jti"
        );

        // Another server's directory, or a key others can read, is refused.
        assert!(Identity::load(&d, "http://b").is_err());
        std::fs::set_permissions(d.join("runner.key"), std::fs::Permissions::from_mode(0o644))
            .unwrap();
        assert!(Identity::load(&d, "http://a").is_err());
        Identity::forget(&d);
        assert!(Identity::load(&d, "http://a").unwrap().is_none());
        let _ = std::fs::remove_dir_all(&d);
    }
}
