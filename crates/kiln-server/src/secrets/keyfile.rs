//! Key files: a KEK as one line of base64 (32 bytes), readable by the
//! server's user only. `kiln-server generate-key FILE` writes one.
//!
//! The file is named in the config (`secrets.key_file`,
//! `KILN_SECRETS_KEY_FILE`), never given as a value, so it can come from
//! systemd's `LoadCredential=` or a mounted Kubernetes Secret (with
//! `defaultMode: 0400`). The server refuses a file that its group or others
//! can read, as OpenSSH does for private keys.

use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use zeroize::Zeroizing;

use super::FileKey;

/// A KEK's ID: the first 8 bytes of a SHA-256 over a label and the key, in
/// hex. It names the key in rows and messages without revealing it.
pub fn kek_id(key: &[u8; 32]) -> String {
    let mut input = Zeroizing::new(Vec::with_capacity(48));
    input.extend_from_slice(b"kiln-kek-id-v1\0");
    input.extend_from_slice(key);
    let digest = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, &input);
    hex::encode(&digest.as_ref()[..8])
}

/// Reads a key file: refuses one others can read, or that isn't one line
/// of base64 holding 32 bytes.
pub fn read(path: &Path) -> Result<FileKey, String> {
    let shown = path.display();
    let meta = std::fs::metadata(path).map_err(|e| format!("secrets key file {shown}: {e}"))?;
    let mode = meta.permissions().mode();
    if mode & 0o077 != 0 {
        return Err(format!(
            "secrets key file {shown} is readable by others (mode {:o}): \
             chmod 600 it, or 400",
            mode & 0o777
        ));
    }
    let text = Zeroizing::new(
        std::fs::read_to_string(path).map_err(|e| format!("secrets key file {shown}: {e}"))?,
    );
    let bytes = Zeroizing::new(BASE64.decode(text.trim()).map_err(|_| {
        format!("secrets key file {shown}: want one line of base64 (kiln-server generate-key)")
    })?);
    let key: Zeroizing<[u8; 32]> = Zeroizing::new(bytes.as_slice().try_into().map_err(|_| {
        format!(
            "secrets key file {shown}: want 32 bytes, found {}",
            bytes.len()
        )
    })?);
    Ok(FileKey::new(&key))
}

/// Writes a new random key to `path`, mode 0600, and returns its ID. Never
/// replaces a file.
pub fn generate(path: &Path) -> Result<String, String> {
    let shown = path.display();
    let mut key = Zeroizing::new([0u8; 32]);
    aws_lc_rs::rand::fill(&mut key[..]).map_err(|_| "getting random bytes failed".to_string())?;
    let text = Zeroizing::new(format!("{}\n", BASE64.encode(&key[..])));
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::AlreadyExists => {
                format!("{shown} exists; a key file is never replaced")
            }
            _ => format!("{shown}: {e}"),
        })?;
    f.write_all(text.as_bytes())
        .and_then(|()| f.sync_all())
        .map_err(|e| format!("{shown}: {e}"))?;
    Ok(kek_id(&key))
}
