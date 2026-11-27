//! Rotating KEKs (ADR-0018). The admin makes the new key the primary
//! (`secrets.key_file`), moves the old one to `secrets.old_key_files` and
//! restarts every server, then runs `kiln-server rotate-key`: it rewraps
//! each data key the old keys wrapped with the primary. Values aren't
//! re-encrypted. When no data key is left under an old key, the old key can
//! be removed. Until then the server warns at startup.
//!
//! Rotation is a command, not something the server does when it starts:
//! with several servers, the first to start would rewrap with a key the
//! others don't have yet.
//!
//! The private halves of OIDC signing keys (phase S6) are sealed the same
//! way, and are rewrapped with them.
//!
//! Rotating doesn't undo a leak: a stolen old key still opens old backups.
//! After a key leaks, change the secrets themselves too.

use kiln_store::Store;

use super::{Context, Keyring, SecretContext};

/// How many rows rotation reads at a time.
const BATCH: u32 = 100;

/// What [`rotate`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Report {
    /// Data keys rewrapped with the primary key.
    pub rewrapped: u64,
    /// Rows whose value changed while rotating; a new value is sealed with
    /// the primary key already.
    pub changed: u64,
    /// Rows that couldn't be rewrapped, and why.
    pub failed: Vec<String>,
    /// Data keys still wrapped by another key afterwards.
    pub left: u64,
}

/// Rewraps every data key not wrapped by the primary key.
pub async fn rotate(store: &Store, keys: &Keyring) -> Result<Report, kiln_store::Error> {
    let primary = keys.primary_id().to_string();
    let mut report = Report::default();
    let mut after = None;
    loop {
        let batch = store.secrets_not_under(&primary, after, BATCH).await?;
        let Some(last) = batch.last() else {
            break;
        };
        after = Some((last.org, last.id));
        for row in &batch {
            match keys.rewrap(SecretContext::of(row), &row.sealed).await {
                Ok((kek_id, wrapped)) => {
                    if store.rewrap_secret(row, &kek_id, &wrapped).await? {
                        report.rewrapped += 1;
                    } else {
                        report.changed += 1;
                    }
                }
                Err(e) => report.failed.push(format!(
                    "secret {} ({}, org {}, version {}, key {}): {e}",
                    row.name,
                    row.project_id
                        .map_or_else(|| "org-wide".to_string(), |p| format!("project {p}")),
                    row.org,
                    row.version,
                    row.sealed.kek_id
                )),
            }
        }
    }
    for key in store.oidc_keys().await? {
        // One under a key the server doesn't have was replaced when it
        // started (oidc::Issuer::ensure_key); it retires by itself.
        if key.sealed.kek_id == primary || !keys.knows(&key.sealed.kek_id) {
            continue;
        }
        match keys.rewrap(Context::OidcKey(&key.kid), &key.sealed).await {
            Ok((kek_id, wrapped)) => {
                if store
                    .rewrap_oidc_key(&key.kid, &key.sealed.kek_id, &kek_id, &wrapped)
                    .await?
                {
                    report.rewrapped += 1;
                } else {
                    report.changed += 1;
                }
            }
            Err(e) => report.failed.push(format!(
                "OIDC signing key {} (key {}): {e}",
                key.kid, key.sealed.kek_id
            )),
        }
    }
    report.left = kek_counts(store)
        .await?
        .into_iter()
        .filter(|(id, _)| *id != primary)
        .map(|(_, n)| n)
        .sum();
    Ok(report)
}

/// How many data keys each KEK wrapped: secrets' and published OIDC
/// signing keys'.
async fn kek_counts(store: &Store) -> Result<Vec<(String, u64)>, kiln_store::Error> {
    let mut counts = store.secret_kek_counts().await?;
    for (id, n) in store.oidc_kek_counts().await? {
        match counts.iter_mut().find(|(i, _)| *i == id) {
            Some((_, m)) => *m += n,
            None => counts.push((id, n)),
        }
    }
    Ok(counts)
}

/// "1 OIDC signing key", "2 OIDC signing keys".
fn signing_keys(n: u64) -> String {
    if n == 1 {
        "1 OIDC signing key".into()
    } else {
        format!("{n} OIDC signing keys")
    }
}

/// What the server checks when it starts: every stored secret must be
/// wrapped by a key it has. Returns warnings for data keys still under old
/// keys; an error if a secret is under a key it doesn't have, or if
/// secrets exist and no key is configured. OIDC signing keys never stop
/// the server: one under a key it doesn't have is replaced
/// ([`crate::oidc::Issuer::ensure_key`]), with a warning.
pub async fn check_keys(store: &Store, keys: Option<&Keyring>) -> Result<Vec<String>, String> {
    let checking =
        |e: kiln_store::Error| format!("checking stored secrets: {}", kiln_api::Chain(&e));
    let secrets = store.secret_kek_counts().await.map_err(checking)?;
    let signing = store.oidc_kek_counts().await.map_err(checking)?;
    let total: u64 = secrets.iter().map(|(_, n)| n).sum();
    let Some(keys) = keys else {
        if total > 0 {
            return Err(format!(
                "{total} secrets are stored, but no key opens them: set \
                 KILN_SECRETS_KEY_FILE or secrets.key_file to the key they were stored with"
            ));
        }
        return Ok(Vec::new());
    };
    let mut warnings = Vec::new();
    for (kek_id, n) in &secrets {
        if !keys.knows(kek_id) {
            return Err(format!(
                "{n} secrets are wrapped by key {kek_id}, which isn't in secrets.key_file or \
                 secrets.old_key_files: add that key file back"
            ));
        }
        if kek_id != keys.primary_id() {
            warnings.push(format!(
                "{n} secrets are still wrapped by old key {kek_id}: run kiln-server rotate-key"
            ));
        }
    }
    for (kek_id, n) in &signing {
        if !keys.knows(kek_id) {
            warnings.push(format!(
                "{} wrapped by key {kek_id}, which isn't configured, can't sign: a new \
                 signing key replaces them, so update keys pasted into Vault or uploaded to GCP",
                signing_keys(*n)
            ));
        } else if kek_id != keys.primary_id() {
            warnings.push(format!(
                "{} still wrapped by old key {kek_id}: run kiln-server rotate-key",
                signing_keys(*n)
            ));
        }
    }
    for old in keys.old_ids() {
        if !warnings.iter().any(|w| w.contains(old)) {
            warnings.push(format!(
                "old key {old} wraps no secrets any more: remove it from secrets.old_key_files"
            ));
        }
    }
    Ok(warnings)
}
