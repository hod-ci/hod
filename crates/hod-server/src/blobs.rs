//! Blob storage (ADR-0009): logs, job files and step-cache entries.
//!
//! Runners only ever `GET` or `PUT` a short-lived URL the server hands out.
//! With `file://` storage the server signs its own URLs (HMAC-SHA256 with a
//! key kept in the database, so every server shares it) and serves them on
//! `/blobs/{key}`. With `s3://` storage, the URLs are S3's own presigned
//! URLs and the bytes never pass through the server.
//!
//! A `PUT` URL accepts exactly one content: the size and SHA-256 the runner
//! declared. The server's own URLs sign both and the server checks them as
//! the bytes arrive; S3's sign `x-amz-checksum-sha256`, which S3 (and Garage
//! 1.0+, MinIO) check before storing anything. Using a URL again can only
//! write the same bytes.
//!
//! Keys always start with the org's ID (ADR-0011) and only use
//! `[A-Za-z0-9._-]` segments separated by `/`.

use hod_api::Chain;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::body::Body;
use axum::extract::{Path as UrlPath, Query, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use futures_util::StreamExt;
use hmac::{Hmac, KeyInit, Mac};
use hod_store::{OrgId, Store};
use object_store::aws::AmazonS3Builder;
use object_store::buffered::BufWriter;
use object_store::local::LocalFileSystem;
use object_store::path::Path;
use object_store::signer::{SignedUrlOptions, Signer};
use object_store::{ObjectStore, ObjectStoreExt};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio::io::AsyncWriteExt;

use crate::{App, Error};

/// Name of the URL signing key in `server_keys`.
const SIGNING_KEY: &str = "blob-urls";

/// Blob storage and the URLs runners use to reach it.
pub struct Blobs {
    store: Arc<dyn ObjectStore>,
    /// Prepended to every key, from the storage URL's path (`s3://b/prefix`).
    prefix: String,
    signing: Signing,
}

enum Signing {
    /// The server signs URLs to its own `/blobs/` endpoint.
    Local { key: Vec<u8>, public_url: String },
    /// The backend signs its own URLs.
    Backend(Arc<dyn Signer>),
}

/// A URL to upload one blob to, and the headers the upload must send.
#[derive(Debug, Clone)]
pub struct SignedPut {
    /// The URL to `PUT` the content to.
    pub url: String,
    /// Headers to send with it (S3's checksum); none for the server's own
    /// URLs.
    pub headers: Vec<(String, String)>,
}

impl Blobs {
    /// Opens the storage at `url`: `file:///path` or `s3://bucket[/prefix]`
    /// (credentials and region from the usual `AWS_*` variables, then
    /// `s3_options`, `object_store` option names such as `aws_endpoint`).
    pub async fn open(
        url: &str,
        public_url: &str,
        db: &Store,
        s3_options: &[(String, String)],
    ) -> Result<Blobs, Error> {
        let parsed = url::Url::parse(url).map_err(|e| format!("storage URL {url:?}: {e}"))?;
        match parsed.scheme() {
            "file" => {
                let dir = parsed
                    .to_file_path()
                    .map_err(|()| format!("storage URL {url:?}: not a local path"))?;
                std::fs::create_dir_all(&dir)
                    .map_err(|e| format!("storage directory {}: {e}", dir.display()))?;
                let store = LocalFileSystem::new_with_prefix(&dir)?;
                Ok(Blobs {
                    store: Arc::new(store),
                    prefix: String::new(),
                    signing: Signing::Local {
                        key: db.server_key(SIGNING_KEY).await?,
                        public_url: public_url.to_string(),
                    },
                })
            }
            "s3" => {
                let mut builder = AmazonS3Builder::from_env().with_url(url);
                for (name, value) in s3_options {
                    builder = builder.with_config(name.parse()?, value);
                }
                let s3 = Arc::new(builder.build()?);
                Ok(Blobs {
                    store: s3.clone(),
                    prefix: parsed.path().trim_matches('/').to_string(),
                    signing: Signing::Backend(s3),
                })
            }
            other => Err(format!(
                "storage URL {url:?}: unsupported scheme {other:?} (use file:// or s3://)"
            )
            .into()),
        }
    }

    /// The key for `name` in `org`'s part of the store.
    pub fn key(org: OrgId, name: &str) -> Result<String, Error> {
        let key = format!("{org}/{name}");
        if !valid_key(&key) {
            return Err(format!("invalid blob name {name:?}").into());
        }
        Ok(key)
    }

    /// A signed URL to `GET` `key`. It can be used any number of times
    /// until it expires, after `ttl`.
    pub async fn get_url(&self, key: &str, ttl: Duration) -> Result<String, Error> {
        if !valid_key(key) {
            return Err(format!("invalid blob key {key:?}").into());
        }
        match &self.signing {
            Signing::Local {
                key: secret,
                public_url,
            } => {
                let exp = now_secs() + ttl.as_secs();
                let sig = sign(secret, &["GET", key, &exp.to_string()]);
                Ok(format!("{public_url}/blobs/{key}?exp={exp}&sig={sig}"))
            }
            Signing::Backend(signer) => {
                let url = signer.signed_url(Method::GET, &self.path(key), ttl).await?;
                Ok(url.to_string())
            }
        }
    }

    /// A signed URL to `PUT` exactly `size` bytes whose SHA-256 is `sha256`
    /// (hex) at `key`, until it expires after `ttl`, and the headers the
    /// `PUT` must send.
    pub async fn put_url(
        &self,
        key: &str,
        ttl: Duration,
        size: u64,
        sha256: &str,
    ) -> Result<SignedPut, Error> {
        if !valid_key(key) {
            return Err(format!("invalid blob key {key:?}").into());
        }
        // Lowercase only: the server's own URLs compare it with the
        // received bytes' hash as written.
        if !crate::cache::hex64(sha256) {
            return Err(format!("invalid SHA-256 {sha256:?}: want lowercase hex").into());
        }
        let mut digest = [0u8; 32];
        hex::decode_to_slice(sha256, &mut digest)?;
        match &self.signing {
            Signing::Local {
                key: secret,
                public_url,
            } => {
                let exp = now_secs() + ttl.as_secs();
                let sig = sign_put(secret, key, exp, size, sha256);
                Ok(SignedPut {
                    url: format!(
                        "{public_url}/blobs/{key}?exp={exp}&size={size}&sha256={sha256}&sig={sig}"
                    ),
                    headers: Vec::new(),
                })
            }
            Signing::Backend(signer) => {
                use base64::Engine;
                let checksum = base64::engine::general_purpose::STANDARD.encode(digest);
                let name = HeaderName::from_static("x-amz-checksum-sha256");
                let value = HeaderValue::from_str(&checksum)?;
                let opts = SignedUrlOptions::new().with_signed_header(name.clone(), value);
                let url = signer
                    .signed_url_opts(Method::PUT, &self.path(key), ttl, &opts)
                    .await?;
                Ok(SignedPut {
                    url: url.to_string(),
                    headers: vec![(name.to_string(), checksum)],
                })
            }
        }
    }

    /// Stores `data` at `key`, replacing what was there.
    pub async fn put(&self, key: &str, data: Vec<u8>) -> Result<(), Error> {
        if !valid_key(key) {
            return Err(format!("invalid blob key {key:?}").into());
        }
        self.store.put(&self.path(key), data.into()).await?;
        Ok(())
    }

    /// The blob at `key`, or `None` if there is none.
    pub async fn read(&self, key: &str) -> Result<Option<bytes::Bytes>, Error> {
        if !valid_key(key) {
            return Err(format!("invalid blob key {key:?}").into());
        }
        match self.store.get(&self.path(key)).await {
            Ok(found) => Ok(Some(found.bytes().await?)),
            Err(object_store::Error::NotFound { .. }) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// Bytes `range` of the blob at `key`, or `None` if there is none.
    pub async fn read_range(
        &self,
        key: &str,
        range: std::ops::Range<u64>,
    ) -> Result<Option<bytes::Bytes>, Error> {
        if !valid_key(key) {
            return Err(format!("invalid blob key {key:?}").into());
        }
        match self.store.get_range(&self.path(key), range).await {
            Ok(b) => Ok(Some(b)),
            Err(object_store::Error::NotFound { .. }) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// The size of the blob at `key`, or `None` if there is none.
    pub async fn size(&self, key: &str) -> Result<Option<u64>, Error> {
        if !valid_key(key) {
            return Err(format!("invalid blob key {key:?}").into());
        }
        match self.store.head(&self.path(key)).await {
            Ok(meta) => Ok(Some(meta.size)),
            Err(object_store::Error::NotFound { .. }) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// Deletes the blob at `key`; a missing blob is not an error.
    pub async fn delete(&self, key: &str) -> Result<(), Error> {
        if !valid_key(key) {
            return Err(format!("invalid blob key {key:?}").into());
        }
        match self.store.delete(&self.path(key)).await {
            Ok(()) | Err(object_store::Error::NotFound { .. }) => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    /// The blobs whose keys start with `prefix` (whole segments, such as
    /// `<org>/cache`), with when each was last written.
    pub async fn list(&self, prefix: &str) -> Result<Vec<(String, SystemTime)>, Error> {
        if !valid_key(prefix) {
            return Err(format!("invalid blob prefix {prefix:?}").into());
        }
        let strip = if self.prefix.is_empty() {
            String::new()
        } else {
            format!("{}/", self.prefix)
        };
        let mut out = Vec::new();
        let mut items = self.store.list(Some(&self.path(prefix)));
        while let Some(item) = items.next().await {
            let meta = match item {
                Ok(m) => m,
                Err(object_store::Error::NotFound { .. }) => continue,
                Err(e) => return Err(e.into()),
            };
            let full = meta.location.to_string();
            let key = full.strip_prefix(&strip).unwrap_or(&full).to_string();
            out.push((key, meta.last_modified.into()));
        }
        Ok(out)
    }

    /// The total size of the blobs whose keys start with `prefix` (whole
    /// segments, such as `<org>/files/<job>`).
    pub async fn total_size(&self, prefix: &str) -> Result<u64, Error> {
        if !valid_key(prefix) {
            return Err(format!("invalid blob prefix {prefix:?}").into());
        }
        let mut total = 0;
        let mut items = self.store.list(Some(&self.path(prefix)));
        while let Some(item) = items.next().await {
            match item {
                Ok(meta) => total += meta.size,
                Err(object_store::Error::NotFound { .. }) => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok(total)
    }

    fn path(&self, key: &str) -> Path {
        if self.prefix.is_empty() {
            Path::from(key)
        } else {
            Path::from(format!("{}/{key}", self.prefix))
        }
    }

    /// Whether a local `GET` URL's signature is valid and unexpired.
    fn verify_get(&self, key: &str, exp: u64, sig: &str) -> bool {
        self.verify(key, exp, sig, |secret| {
            sign(secret, &["GET", key, &exp.to_string()])
        })
    }

    /// Whether a local `PUT` URL's signature is valid and unexpired.
    fn verify_put(&self, key: &str, exp: u64, size: u64, sha256: &str, sig: &str) -> bool {
        self.verify(key, exp, sig, |secret| {
            sign_put(secret, key, exp, size, sha256)
        })
    }

    fn verify(&self, key: &str, exp: u64, sig: &str, want: impl Fn(&[u8]) -> String) -> bool {
        let Signing::Local { key: secret, .. } = &self.signing else {
            return false;
        };
        if exp < now_secs() || !valid_key(key) {
            return false;
        }
        want(secret).as_bytes().ct_eq(sig.as_bytes()).into()
    }
}

/// Keys are `/`-separated segments of `[A-Za-z0-9._-]`, never `.` or `..`.
fn valid_key(key: &str) -> bool {
    !key.is_empty()
        && key.split('/').all(|seg| {
            !seg.is_empty()
                && seg != "."
                && seg != ".."
                && seg
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        })
}

/// HMAC-SHA256 of `parts`, one per line, in hex.
fn sign(secret: &[u8], parts: &[&str]) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret).expect("HMAC takes any key length");
    mac.update(parts.join("\n").as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

/// The signature of a `PUT` URL: the method, key and expiry, and the one
/// content it accepts.
fn sign_put(secret: &[u8], key: &str, exp: u64, size: u64, sha256: &str) -> String {
    sign(
        secret,
        &["PUT", key, &exp.to_string(), &size.to_string(), sha256],
    )
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// The query string of a local blob URL.
#[derive(Deserialize)]
pub(crate) struct Signed {
    exp: u64,
    sig: String,
    /// A `PUT` URL's size and SHA-256 (hex).
    size: Option<u64>,
    sha256: Option<String>,
}

/// `GET /blobs/{key}`: streams a blob out, as a download a browser won't
/// sniff, show or run (design/public-exposure.md, section 6).
pub(crate) async fn get(
    State(app): State<Arc<App>>,
    UrlPath(key): UrlPath<String>,
    Query(q): Query<Signed>,
) -> Response {
    if !app.blobs.verify_get(&key, q.exp, &q.sig) {
        return StatusCode::FORBIDDEN.into_response();
    }
    match app.blobs.store.get(&app.blobs.path(&key)).await {
        Ok(found) => {
            let size = found.meta.size;
            let body = Body::from_stream(found.into_stream());
            (
                [
                    (header::CONTENT_LENGTH, size.to_string()),
                    (header::CONTENT_TYPE, "application/octet-stream".into()),
                    (header::CONTENT_DISPOSITION, "attachment".into()),
                    (
                        header::CONTENT_SECURITY_POLICY,
                        format!("sandbox; {}", crate::headers::CSP),
                    ),
                    // Signed for one caller, for a short while.
                    (header::CACHE_CONTROL, "private, no-store".into()),
                ],
                body,
            )
                .into_response()
        }
        Err(object_store::Error::NotFound { .. }) => StatusCode::NOT_FOUND.into_response(),
        Err(e) => {
            tracing::error!(error = %Chain(&e), "reading a blob");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

/// `PUT /blobs/{key}`: streams a blob in, without holding it in memory.
/// Only the size and SHA-256 the URL was signed for are stored: more bytes
/// than that is 413, other bytes 400, and either leaves nothing behind.
pub(crate) async fn put(
    State(app): State<Arc<App>>,
    UrlPath(key): UrlPath<String>,
    Query(q): Query<Signed>,
    headers: HeaderMap,
    body: Body,
) -> StatusCode {
    let (Some(size), Some(sha256)) = (q.size, q.sha256.as_deref()) else {
        return StatusCode::FORBIDDEN;
    };
    if !app.blobs.verify_put(&key, q.exp, size, sha256, &q.sig) {
        return StatusCode::FORBIDDEN;
    }
    let declared = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());
    if declared.is_some_and(|n| n > size) {
        return StatusCode::PAYLOAD_TOO_LARGE;
    }
    let mut writer = BufWriter::new(app.blobs.store.clone(), app.blobs.path(&key));
    let mut hash = Sha256::new();
    let mut received: u64 = 0;
    let mut stream = body.into_data_stream();
    while let Some(chunk) = stream.next().await {
        let bytes = match chunk {
            Ok(bytes) => bytes,
            Err(e) => {
                tracing::warn!(error = %e, "receiving a blob");
                let _ = writer.abort().await;
                return StatusCode::BAD_REQUEST;
            }
        };
        received += bytes.len() as u64;
        if received > size {
            let _ = writer.abort().await;
            return StatusCode::PAYLOAD_TOO_LARGE;
        }
        hash.update(&bytes);
        if let Err(e) = writer.put(bytes).await {
            tracing::warn!(error = %Chain(&e), "receiving a blob");
            let _ = writer.abort().await;
            return StatusCode::BAD_REQUEST;
        }
    }
    if received != size || hex::encode(hash.finalize()) != sha256 {
        tracing::warn!(%key, received, size, "a blob upload didn't match its URL");
        let _ = writer.abort().await;
        return StatusCode::BAD_REQUEST;
    }
    match writer.shutdown().await {
        Ok(()) => StatusCode::CREATED,
        Err(e) => {
            tracing::error!(error = %Chain(&e), "storing a blob");
            StatusCode::INTERNAL_SERVER_ERROR
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_stay_inside_their_segments() {
        assert!(valid_key("0192a/files/build.tar"));
        for bad in [
            "", "/a", "a/", "a//b", "a/../b", "./a", "a b", "a?b", "a%2e",
        ] {
            assert!(!valid_key(bad), "{bad:?}");
        }
    }

    #[test]
    fn signatures_bind_method_key_and_expiry() {
        let get = |secret: &[u8], key, exp: u64| sign(secret, &["GET", key, &exp.to_string()]);
        let s = get(b"k", "o/a", 10);
        assert_eq!(s, get(b"k", "o/a", 10));
        assert_ne!(s, get(b"k", "o/b", 10));
        assert_ne!(s, get(b"k", "o/a", 11));
        assert_ne!(s, get(b"other", "o/a", 10));
        let sha = "ab".repeat(32);
        let put = sign_put(b"k", "o/a", 10, 5, &sha);
        assert_ne!(put, s, "a GET URL isn't a PUT URL");
        assert_ne!(
            put,
            sign_put(b"k", "o/a", 10, 6, &sha),
            "the size is signed"
        );
        let other = "cd".repeat(32);
        assert_ne!(
            put,
            sign_put(b"k", "o/a", 10, 5, &other),
            "the hash is signed"
        );
    }
}
