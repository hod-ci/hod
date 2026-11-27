//! Encrypting stored secrets (docs/design/secrets.md, section 4; ADR-0018).
//!
//! Envelope encryption, in the server process, so Postgres only ever holds
//! ciphertext:
//! - each value gets a fresh random 256-bit data key, which encrypts it
//!   once with AES-256-GCM;
//! - a key-encryption key (KEK) wraps the data key, also with AES-256-GCM
//!   (not AES Key Wrap, which takes no associated data);
//! - the value's associated data binds it to its org, project, name and
//!   version ([`SecretContext`]), and the wrap's binds the data key to the
//!   same plus the KEK's ID. Both are built from what the caller asked for,
//!   never from the row read back, so a ciphertext moved to another row
//!   fails to open.
//!
//! KEKs sit behind [`KeyWrap`], so a KMS can hold one later; v1 reads them
//! from key files ([`keyfile`]). A [`Keyring`] seals with its primary key
//! and opens with any of its keys, old ones included, until
//! `kiln-server rotate-key` has rewrapped every data key ([`rotate`]).
//!
//! AES-GCM doesn't commit to its key: one ciphertext can be built to open
//! under two keys ("invisible salamanders"). That takes someone who knows
//! both keys; here every data key is random and only ever seen wrapped, so
//! no key commitment is added.

use std::sync::Arc;

use aws_lc_rs::aead::{AES_256_GCM, Aad, NONCE_LEN, Nonce, RandomizedNonceKey};
use futures_util::future::BoxFuture;
use kiln_store::OrgId;
use kiln_store::secrets::{Sealed, SealedRow};
use secrecy::SecretSlice;
use uuid::Uuid;
use zeroize::Zeroizing;

pub mod keyfile;
pub mod rotate;

/// The only format so far: a random data key per value, AES-256-GCM, the
/// data key wrapped with AES-256-GCM by the KEK.
pub const FORMAT: i16 = 1;

/// The largest value, in bytes, as on GitHub.
pub const MAX_VALUE: usize = 48 * 1024;

/// A data key, wiped when dropped.
pub type DataKey = Zeroizing<[u8; 32]>;

/// Sealing or opening failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CryptoError {
    /// No key in the keyring has this ID.
    UnknownKey(String),
    /// The row's format isn't one this server knows.
    UnknownFormat(i16),
    /// The ciphertext or the wrapped key doesn't open: a wrong key, or it
    /// was changed or moved to another secret.
    Open,
    /// Encrypting or getting random bytes failed.
    Seal,
}

impl std::fmt::Display for CryptoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CryptoError::UnknownKey(id) => write!(
                f,
                "no key with ID {id} in secrets.key_file or secrets.old_key_files"
            ),
            CryptoError::UnknownFormat(v) => write!(f, "unknown secret format {v}"),
            CryptoError::Open => f.write_str(
                "the value doesn't decrypt: a wrong key, or the row was changed or moved",
            ),
            CryptoError::Seal => f.write_str("encrypting the value failed"),
        }
    }
}

impl std::error::Error for CryptoError {}

/// What a value is bound to: built from the request, not from the row.
#[derive(Debug, Clone, Copy)]
pub struct SecretContext<'a> {
    /// The secret's org.
    pub org: OrgId,
    /// Its project; `None` for an org-wide secret.
    pub project: Option<Uuid>,
    /// Its name.
    pub name: &'a str,
    /// The version the value is sealed for.
    pub version: i32,
}

impl<'a> SecretContext<'a> {
    /// The context a stored row claims. Rotation uses it: a row moved to
    /// another secret then fails to open, and is reported.
    pub fn of(row: &'a SealedRow) -> SecretContext<'a> {
        SecretContext {
            org: row.org,
            project: row.project_id,
            name: &row.name,
            version: row.version,
        }
    }

    /// Fixed-width fields and a length-prefixed name, behind `label`, so
    /// two contexts never encode alike.
    fn encode(&self, label: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(label.len() + 64 + self.name.len());
        out.extend_from_slice(label);
        out.extend_from_slice(self.org.as_uuid().as_bytes());
        match self.project {
            Some(p) => {
                out.push(1);
                out.extend_from_slice(p.as_bytes());
            }
            None => {
                out.push(0);
                out.extend_from_slice(&[0; 16]);
            }
        }
        out.extend_from_slice(&self.version.to_be_bytes());
        push_bytes(&mut out, self.name.as_bytes());
        out
    }

    /// The value's associated data.
    fn value_aad(&self) -> Vec<u8> {
        self.encode(b"kiln-secret-value-v1\0")
    }

    /// The wrapped data key's associated data: the same, plus the KEK.
    fn wrap_aad(&self, kek_id: &str) -> Vec<u8> {
        let mut out = self.encode(b"kiln-secret-key-v1\0");
        push_bytes(&mut out, kek_id.as_bytes());
        out
    }
}

/// What a sealed value belongs to: a secret's value, or an OIDC signing
/// key (phase S6). Each binds the value to where it is stored under a label
/// of its own, so one can't be opened as the other.
#[derive(Debug, Clone, Copy)]
pub enum Context<'a> {
    /// A stored secret's value.
    Secret(SecretContext<'a>),
    /// An OIDC signing key's private half, by its `kid`.
    OidcKey(&'a str),
}

impl<'a> From<SecretContext<'a>> for Context<'a> {
    fn from(c: SecretContext<'a>) -> Context<'a> {
        Context::Secret(c)
    }
}

impl Context<'_> {
    fn value_aad(&self) -> Vec<u8> {
        match self {
            Context::Secret(c) => c.value_aad(),
            Context::OidcKey(kid) => {
                let mut out = b"kiln-oidc-key-v1\0".to_vec();
                push_bytes(&mut out, kid.as_bytes());
                out
            }
        }
    }

    fn wrap_aad(&self, kek_id: &str) -> Vec<u8> {
        match self {
            Context::Secret(c) => c.wrap_aad(kek_id),
            Context::OidcKey(kid) => {
                let mut out = b"kiln-oidc-wrap-v1\0".to_vec();
                push_bytes(&mut out, kid.as_bytes());
                push_bytes(&mut out, kek_id.as_bytes());
                out
            }
        }
    }
}

fn push_bytes(out: &mut Vec<u8>, b: &[u8]) {
    let len = u32::try_from(b.len()).unwrap_or(u32::MAX);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(b);
}

/// A key-encryption key: wraps and unwraps data keys. A key file now; a KMS
/// later, which is why it is async.
pub trait KeyWrap: Send + Sync {
    /// Its ID, stored with every data key it wrapped. Not secret.
    fn id(&self) -> &str;
    /// Wraps a data key, bound to `aad`.
    fn wrap<'a>(
        &'a self,
        key: &'a DataKey,
        aad: &'a [u8],
    ) -> BoxFuture<'a, Result<Vec<u8>, CryptoError>>;
    /// Unwraps a data key wrapped with the same `aad`.
    fn unwrap<'a>(
        &'a self,
        wrapped: &'a [u8],
        aad: &'a [u8],
    ) -> BoxFuture<'a, Result<DataKey, CryptoError>>;
}

/// Encrypts `plain` under `key`: the nonce, then the ciphertext and tag.
fn seal_with(key: &RandomizedNonceKey, aad: &[u8], plain: &[u8]) -> Result<Vec<u8>, CryptoError> {
    // Room for the tag up front: growing the buffer would leave a copy of
    // the plaintext in freed memory, which Zeroizing never sees.
    let mut buf = Zeroizing::new(Vec::with_capacity(plain.len() + AES_256_GCM.tag_len()));
    buf.extend_from_slice(plain);
    let nonce = key
        .seal_in_place_append_tag(Aad::from(aad), &mut *buf)
        .map_err(|_| CryptoError::Seal)?;
    let mut out = Vec::with_capacity(NONCE_LEN + buf.len());
    out.extend_from_slice(nonce.as_ref());
    out.extend_from_slice(&buf);
    Ok(out)
}

/// Decrypts what [`seal_with`] made.
fn open_with(
    key: &RandomizedNonceKey,
    aad: &[u8],
    sealed: &[u8],
) -> Result<Zeroizing<Vec<u8>>, CryptoError> {
    let (nonce, ct) = sealed
        .split_at_checked(NONCE_LEN)
        .ok_or(CryptoError::Open)?;
    let nonce = Nonce::try_assume_unique_for_key(nonce).map_err(|_| CryptoError::Open)?;
    let mut buf = Zeroizing::new(ct.to_vec());
    let n = key
        .open_in_place(nonce, Aad::from(aad), &mut buf)
        .map_err(|_| CryptoError::Open)?
        .len();
    buf.truncate(n);
    Ok(buf)
}

fn aes_key(bytes: &[u8; 32]) -> Result<RandomizedNonceKey, CryptoError> {
    RandomizedNonceKey::new(&AES_256_GCM, bytes).map_err(|_| CryptoError::Seal)
}

/// A KEK held in memory, read from a key file ([`keyfile::read`]).
pub struct FileKey {
    id: String,
    key: RandomizedNonceKey,
}

impl FileKey {
    /// A KEK from its 32 bytes.
    pub fn new(bytes: &[u8; 32]) -> FileKey {
        FileKey {
            id: keyfile::kek_id(bytes),
            // AES-256-GCM takes any 32 bytes.
            key: aes_key(bytes).unwrap_or_else(|_| unreachable!("a 32-byte AES-256 key")),
        }
    }
}

impl std::fmt::Debug for FileKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FileKey")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

impl KeyWrap for FileKey {
    fn id(&self) -> &str {
        &self.id
    }

    fn wrap<'a>(
        &'a self,
        key: &'a DataKey,
        aad: &'a [u8],
    ) -> BoxFuture<'a, Result<Vec<u8>, CryptoError>> {
        Box::pin(async move { seal_with(&self.key, aad, &key[..]) })
    }

    fn unwrap<'a>(
        &'a self,
        wrapped: &'a [u8],
        aad: &'a [u8],
    ) -> BoxFuture<'a, Result<DataKey, CryptoError>> {
        Box::pin(async move {
            let plain = open_with(&self.key, aad, wrapped)?;
            let mut key = Zeroizing::new([0u8; 32]);
            if plain.len() != key.len() {
                return Err(CryptoError::Open);
            }
            key.copy_from_slice(&plain);
            Ok(key)
        })
    }
}

/// The server's KEKs: one primary that seals, and old ones that only open
/// until rotation has moved their data keys to the primary.
#[derive(Clone)]
pub struct Keyring {
    primary: Arc<dyn KeyWrap>,
    old: Vec<Arc<dyn KeyWrap>>,
}

impl std::fmt::Debug for Keyring {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Keyring")
            .field("primary", &self.primary.id())
            .field("old", &self.old.iter().map(|k| k.id()).collect::<Vec<_>>())
            .finish()
    }
}

impl Keyring {
    /// A keyring. Two keys with the same ID (the same key twice) are an
    /// error.
    pub fn new(primary: Arc<dyn KeyWrap>, old: Vec<Arc<dyn KeyWrap>>) -> Result<Keyring, String> {
        let mut ids = vec![primary.id()];
        for k in &old {
            if ids.contains(&k.id()) {
                return Err(format!(
                    "secrets: key {} is given twice (key_file and old_key_files)",
                    k.id()
                ));
            }
            ids.push(k.id());
        }
        Ok(Keyring { primary, old })
    }

    /// The primary key's ID: the one new values are sealed with.
    pub fn primary_id(&self) -> &str {
        self.primary.id()
    }

    /// Whether a key with this ID is in the keyring.
    pub fn knows(&self, kek_id: &str) -> bool {
        self.key(kek_id).is_some()
    }

    /// The old keys' IDs.
    pub fn old_ids(&self) -> Vec<&str> {
        self.old.iter().map(|k| k.id()).collect()
    }

    fn key(&self, kek_id: &str) -> Option<&Arc<dyn KeyWrap>> {
        std::iter::once(&self.primary)
            .chain(&self.old)
            .find(|k| k.id() == kek_id)
    }

    /// Seals a value for `ctx` with a fresh data key, wrapped by the
    /// primary key.
    pub async fn seal<'a>(
        &self,
        ctx: impl Into<Context<'a>>,
        value: &[u8],
    ) -> Result<Sealed, CryptoError> {
        let ctx = ctx.into();
        let mut dek = Zeroizing::new([0u8; 32]);
        aws_lc_rs::rand::fill(&mut dek[..]).map_err(|_| CryptoError::Seal)?;
        let ciphertext = seal_with(&aes_key(&dek)?, &ctx.value_aad(), value)?;
        let kek_id = self.primary.id().to_string();
        let wrapped_key = self.primary.wrap(&dek, &ctx.wrap_aad(&kek_id)).await?;
        Ok(Sealed {
            format: FORMAT,
            kek_id,
            wrapped_key,
            ciphertext,
        })
    }

    async fn unwrap(&self, ctx: Context<'_>, sealed: &Sealed) -> Result<DataKey, CryptoError> {
        if sealed.format != FORMAT {
            return Err(CryptoError::UnknownFormat(sealed.format));
        }
        let kek = self
            .key(&sealed.kek_id)
            .ok_or_else(|| CryptoError::UnknownKey(sealed.kek_id.clone()))?;
        kek.unwrap(&sealed.wrapped_key, &ctx.wrap_aad(&sealed.kek_id))
            .await
    }

    /// Opens a value sealed for `ctx`.
    pub async fn open<'a>(
        &self,
        ctx: impl Into<Context<'a>>,
        sealed: &Sealed,
    ) -> Result<SecretSlice<u8>, CryptoError> {
        let ctx = ctx.into();
        let dek = self.unwrap(ctx, sealed).await?;
        let plain = open_with(&aes_key(&dek)?, &ctx.value_aad(), &sealed.ciphertext)?;
        // A copy of exactly its length: boxing the truncated buffer itself
        // would reallocate and leave the plaintext in freed memory. `plain`
        // is wiped when dropped.
        Ok(SecretSlice::from(plain.as_slice().to_vec()))
    }

    /// The data key unwrapped with whichever key wrapped it, and wrapped
    /// again with the primary: the new `kek_id` and wrapped key. The value's
    /// ciphertext doesn't change.
    pub async fn rewrap<'a>(
        &self,
        ctx: impl Into<Context<'a>>,
        sealed: &Sealed,
    ) -> Result<(String, Vec<u8>), CryptoError> {
        let ctx = ctx.into();
        let dek = self.unwrap(ctx, sealed).await?;
        let kek_id = self.primary.id().to_string();
        let wrapped = self.primary.wrap(&dek, &ctx.wrap_aad(&kek_id)).await?;
        Ok((kek_id, wrapped))
    }
}

/// The keyring the config names: `None` without a key file.
pub fn load(config: &crate::Config) -> Result<Option<Keyring>, String> {
    let Some(path) = &config.secrets_key_file else {
        return Ok(None);
    };
    let primary: Arc<dyn KeyWrap> = Arc::new(keyfile::read(path)?);
    let old = config
        .secrets_old_key_files
        .iter()
        .map(|p| keyfile::read(p).map(|k| Arc::new(k) as Arc<dyn KeyWrap>))
        .collect::<Result<Vec<_>, _>>()?;
    Keyring::new(primary, old).map(Some)
}

/// Stops the process dumping core and other processes of the same user
/// attaching to it or reading its memory (`PR_SET_DUMPABLE`): it holds
/// keys and plaintext. Linux only; elsewhere it does nothing.
pub fn disable_core_dumps() -> std::io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        // SAFETY: prctl with PR_SET_DUMPABLE takes one integer argument and
        // touches no memory of ours.
        let r = unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) };
        if r != 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
