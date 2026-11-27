//! Blob storage (ADR-0009): logs, job files and step-cache entries.
//!
//! Runners only ever `GET` or `PUT` a short-lived URL the server hands out.
//! With `file://` storage the server signs its own URLs (HMAC-SHA256 with a
//! key kept in the database, so every server shares it) and serves them on
//! `/blobs/{key}`. With `s3://` storage, the URLs are S3's own presigned
//! URLs and the bytes never pass through the server.
//!
//! Keys always start with the org's ID (ADR-0011) and only use
//! `[A-Za-z0-9._-]` segments separated by `/`.

use kiln_api::Chain;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::body::Body;
use axum::extract::{Path as UrlPath, Query, State};
use axum::http::{Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use futures_util::StreamExt;
use hmac::{Hmac, KeyInit, Mac};
use kiln_store::{OrgId, Store};
use object_store::aws::AmazonS3Builder;
use object_store::buffered::BufWriter;
use object_store::local::LocalFileSystem;
use object_store::path::Path;
use object_store::signer::Signer;
use object_store::{ObjectStore, ObjectStoreExt};
use serde::Deserialize;
use sha2::Sha256;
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

impl Blobs {
    /// Opens the storage at `url`: `file:///path` or `s3://bucket[/prefix]`
    /// (credentials and region from the usual `AWS_*` variables).
    pub async fn open(url: &str, public_url: &str, db: &Store) -> Result<Blobs, Error> {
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
                let s3 = Arc::new(AmazonS3Builder::from_env().with_url(url).build()?);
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

    /// A signed URL for `GET` or `PUT` (`method`) of `key`. It can be used
    /// any number of times until it expires, after `ttl`.
    pub async fn url(&self, method: Method, key: &str, ttl: Duration) -> Result<String, Error> {
        if !valid_key(key) {
            return Err(format!("invalid blob key {key:?}").into());
        }
        match &self.signing {
            Signing::Local {
                key: secret,
                public_url,
            } => {
                let exp = now_secs() + ttl.as_secs();
                let sig = sign(secret, method.as_str(), key, exp);
                Ok(format!("{public_url}/blobs/{key}?exp={exp}&sig={sig}"))
            }
            Signing::Backend(signer) => {
                let url = signer.signed_url(method, &self.path(key), ttl).await?;
                Ok(url.to_string())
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

    fn path(&self, key: &str) -> Path {
        if self.prefix.is_empty() {
            Path::from(key)
        } else {
            Path::from(format!("{}/{key}", self.prefix))
        }
    }

    /// Whether a local URL's signature is valid and unexpired.
    fn verify(&self, method: &Method, key: &str, exp: u64, sig: &str) -> bool {
        let Signing::Local { key: secret, .. } = &self.signing else {
            return false;
        };
        if exp < now_secs() || !valid_key(key) {
            return false;
        }
        let want = sign(secret, method.as_str(), key, exp);
        want.as_bytes().ct_eq(sig.as_bytes()).into()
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

fn sign(secret: &[u8], method: &str, key: &str, exp: u64) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret).expect("HMAC takes any key length");
    mac.update(format!("{method}\n{key}\n{exp}").as_bytes());
    hex::encode(mac.finalize().into_bytes())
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
}

/// `GET /blobs/{key}`: streams a blob out.
pub(crate) async fn get(
    State(app): State<Arc<App>>,
    UrlPath(key): UrlPath<String>,
    Query(q): Query<Signed>,
) -> Response {
    if !app.blobs.verify(&Method::GET, &key, q.exp, &q.sig) {
        return StatusCode::FORBIDDEN.into_response();
    }
    match app.blobs.store.get(&app.blobs.path(&key)).await {
        Ok(found) => {
            let size = found.meta.size;
            let body = Body::from_stream(found.into_stream());
            ([(header::CONTENT_LENGTH, size.to_string())], body).into_response()
        }
        Err(object_store::Error::NotFound { .. }) => StatusCode::NOT_FOUND.into_response(),
        Err(e) => {
            tracing::error!(error = %Chain(&e), "reading a blob");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

/// `PUT /blobs/{key}`: streams a blob in, without holding it in memory.
pub(crate) async fn put(
    State(app): State<Arc<App>>,
    UrlPath(key): UrlPath<String>,
    Query(q): Query<Signed>,
    body: Body,
) -> StatusCode {
    if !app.blobs.verify(&Method::PUT, &key, q.exp, &q.sig) {
        return StatusCode::FORBIDDEN;
    }
    let mut writer = BufWriter::new(app.blobs.store.clone(), app.blobs.path(&key));
    let mut stream = body.into_data_stream();
    while let Some(chunk) = stream.next().await {
        let written = match chunk {
            Ok(bytes) => writer.put(bytes).await.map_err(|e| e.to_string()),
            Err(e) => Err(e.to_string()),
        };
        if let Err(e) = written {
            tracing::warn!(error = %e, "receiving a blob");
            let _ = writer.abort().await;
            return StatusCode::BAD_REQUEST;
        }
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
        let s = sign(b"k", "GET", "o/a", 10);
        assert_eq!(s, sign(b"k", "GET", "o/a", 10));
        assert_ne!(s, sign(b"k", "PUT", "o/a", 10));
        assert_ne!(s, sign(b"k", "GET", "o/b", 10));
        assert_ne!(s, sign(b"k", "GET", "o/a", 11));
        assert_ne!(s, sign(b"other", "GET", "o/a", 10));
    }
}
