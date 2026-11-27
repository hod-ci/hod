//! Talking to OCI registries through `oci-client`: tags, pushing and pulling
//! components, Sigstore bundles as referrers, and pinning images.
//!
//! Every blob and manifest read is checked against its digest and capped in
//! size here, whatever the registry or the client library does.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::{Arc, Mutex};

use base64::Engine;
use futures_util::StreamExt;
use oci_client::errors::{OciDistributionError, OciErrorCode};
use oci_client::secrets::RegistryAuth;
use oci_client::{Client, Reference, RegistryOperation};

use crate::artifact::{self, Artifact, Descriptor, MANIFEST_TYPE, Manifest, digest};
use crate::reference::split;

/// Media type of a Sigstore bundle, as cosign v3 stores it.
pub const BUNDLE_TYPE: &str = "application/vnd.dev.sigstore.bundle.v0.3+json";
/// Media type of an OCI image index.
pub const INDEX_TYPE: &str = "application/vnd.oci.image.index.v1+json";
const EMPTY_TYPE: &str = "application/vnd.oci.empty.v1+json";
const EMPTY: &[u8] = b"{}";
/// The most bundles read for one digest.
const MAX_BUNDLES: usize = 16;
/// The largest bundle or referrers index read.
const MAX_BUNDLE: u64 = 1 << 20;

/// Credentials per registry host.
#[derive(Clone, Default)]
pub struct Auths {
    hosts: BTreeMap<String, (String, String)>,
}

impl std::fmt::Debug for Auths {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.hosts.keys()).finish()
    }
}

impl Auths {
    /// No credentials: every registry anonymously.
    pub fn anonymous() -> Auths {
        Auths::default()
    }

    /// A user name and password (or token) for `host`.
    pub fn insert(&mut self, host: &str, username: &str, password: &str) {
        self.hosts
            .insert(host.to_owned(), (username.to_owned(), password.to_owned()));
    }

    /// The `auths` of a Docker `config.json`. Credential helpers
    /// (`credsStore`, `credHelpers`) aren't run; hosts that use them get no
    /// credentials. A missing file is no credentials.
    pub fn from_docker_config(path: &Path) -> Result<Auths, RegistryError> {
        #[derive(serde::Deserialize)]
        struct Config {
            #[serde(default)]
            auths: BTreeMap<String, Entry>,
        }
        #[derive(serde::Deserialize)]
        struct Entry {
            #[serde(default)]
            auth: String,
        }
        let bytes = match std::fs::read(path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Auths::default()),
            Err(e) => return Err(RegistryError::DockerConfig(path.to_owned(), Box::new(e))),
        };
        let config: Config = serde_json::from_slice(&bytes)
            .map_err(|e| RegistryError::DockerConfig(path.to_owned(), Box::new(e)))?;
        let mut out = Auths::default();
        for (host, entry) in config.auths {
            let Ok(raw) = base64::engine::general_purpose::STANDARD.decode(entry.auth.trim())
            else {
                continue;
            };
            let Some((user, pass)) = String::from_utf8_lossy(&raw)
                .split_once(':')
                .map(|(u, p)| (u.to_owned(), p.to_owned()))
            else {
                continue;
            };
            // Docker Hub's key is a URL.
            let host = host
                .trim_start_matches("https://")
                .trim_start_matches("http://")
                .split('/')
                .next()
                .unwrap_or_default()
                .replace("index.docker.io", "docker.io");
            out.insert(&host, &user, &pass);
        }
        Ok(out)
    }

    fn get(&self, host: &str) -> RegistryAuth {
        match self.hosts.get(host) {
            Some((u, p)) => RegistryAuth::Basic(u.clone(), p.clone()),
            None => RegistryAuth::Anonymous,
        }
    }
}

/// Whether `host` is this machine, reached over plain HTTP: local test
/// registries. Everything else is HTTPS.
fn loopback(host: &str) -> bool {
    let name = host.rsplit_once(':').map_or(host, |(h, _)| h);
    name == "localhost" || name == "127.0.0.1" || name == "[::1]"
}

/// A registry client for any number of registries.
#[derive(Clone)]
pub struct Registry {
    auths: Auths,
    clients: Arc<Mutex<HashMap<String, Client>>>,
}

impl Registry {
    /// A client with these credentials. Installs ring as the process's
    /// rustls provider if none is set: Kiln's other TLS uses ring, and
    /// oci-client's reqwest takes the process default.
    pub fn new(auths: Auths) -> Registry {
        let _ = rustls::crypto::ring::default_provider().install_default();
        Registry {
            auths,
            clients: Arc::default(),
        }
    }

    /// One client per host: plain HTTP for loopback hosts only.
    fn client(&self, host: &str) -> Client {
        let mut clients = self.clients.lock().unwrap_or_else(|p| p.into_inner());
        clients
            .entry(host.to_owned())
            .or_insert_with(|| {
                let protocol = if loopback(host) {
                    oci_client::client::ClientProtocol::Http
                } else {
                    oci_client::client::ClientProtocol::Https
                };
                Client::new(oci_client::client::ClientConfig {
                    protocol,
                    // One request per blob; zot answers the two-step
                    // upload's POST with 200, which oci-client refuses.
                    use_monolithic_push: true,
                    connect_timeout: Some(std::time::Duration::from_secs(10)),
                    read_timeout: Some(std::time::Duration::from_secs(120)),
                    user_agent: concat!("kiln/", env!("CARGO_PKG_VERSION")),
                    ..Default::default()
                })
            })
            .clone()
    }

    /// The client and credentials for `repository`, authenticated for `op`.
    async fn open(
        &self,
        reference: &Reference,
        op: RegistryOperation,
    ) -> Result<Client, RegistryError> {
        let client = self.client(reference.registry());
        let auth = self.auths.get(reference.registry());
        client
            .auth(reference, &auth, op)
            .await
            .map_err(|e| fail(reference, e))?;
        Ok(client)
    }

    /// Every tag of `repository`, following pages. A repository that
    /// doesn't exist has none.
    pub async fn tags(&self, repository: &str) -> Result<Vec<String>, RegistryError> {
        const PAGE: usize = 1000;
        let r = reference(repository, Some("latest"), None);
        let client = self.open(&r, RegistryOperation::Pull).await?;
        let auth = self.auths.get(r.registry());
        let mut tags: Vec<String> = Vec::new();
        loop {
            let last = tags.last().cloned();
            let page = match client
                .list_tags(&r, &auth, Some(PAGE), last.as_deref())
                .await
            {
                Ok(p) => p,
                Err(e) if not_found(&e) && tags.is_empty() => return Ok(Vec::new()),
                Err(e) => return Err(fail(&r, e)),
            };
            let n = page.tags.len();
            // A registry that ignores `last` would loop forever.
            let before = tags.len();
            tags.extend(
                page.tags
                    .into_iter()
                    .filter(|t| last.as_deref().is_none_or(|l| t.as_str() > l)),
            );
            if n < PAGE || tags.len() == before || tags.len() > 100_000 {
                break;
            }
        }
        Ok(tags)
    }

    /// The digest `repository:tag` points at, or `None` if there's no such
    /// tag.
    pub async fn digest(
        &self,
        repository: &str,
        tag: &str,
    ) -> Result<Option<String>, RegistryError> {
        let r = reference(repository, Some(tag), None);
        let client = self.open(&r, RegistryOperation::Pull).await?;
        match client
            .fetch_manifest_digest(&r, &self.auths.get(r.registry()))
            .await
        {
            Ok(d) => Ok(Some(d)),
            Err(e) if not_found(&e) => Ok(None),
            Err(e) => Err(fail(&r, e)),
        }
    }

    /// Pushes a component and tags it. Returns the manifest's digest.
    pub async fn push(
        &self,
        repository: &str,
        tag: &str,
        a: &Artifact,
    ) -> Result<String, RegistryError> {
        let r = reference(repository, Some(tag), None);
        let client = self.open(&r, RegistryOperation::Push).await?;
        for blob in [&a.config, &a.files] {
            client
                .push_blob(&r, blob.clone(), &digest(blob))
                .await
                .map_err(|e| fail(&r, e))?;
        }
        let (manifest, d) = a.manifest();
        client
            .push_manifest_raw(&r, manifest, http_type(MANIFEST_TYPE))
            .await
            .map_err(|e| fail(&r, e))?;
        Ok(d)
    }

    /// Pulls the component at `repository@digest`, checking every digest.
    pub async fn pull(
        &self,
        repository: &str,
        manifest_digest: &str,
    ) -> Result<Artifact, RegistryError> {
        let r = reference(repository, None, Some(manifest_digest));
        let client = self.open(&r, RegistryOperation::Pull).await?;
        let manifest = self
            .manifest(&client, &r, MANIFEST_TYPE, manifest_digest)
            .await?;
        let (config, files) =
            Artifact::descriptors(&manifest).map_err(|e| RegistryError::Artifact(r.whole(), e))?;
        let config = blob(&client, &r, &config).await?;
        let files = blob(&client, &r, &files).await?;
        Ok(Artifact { config, files })
    }

    /// The manifest at `r` (by digest), checked against `want`.
    async fn manifest(
        &self,
        client: &Client,
        r: &Reference,
        media_type: &str,
        want: &str,
    ) -> Result<Vec<u8>, RegistryError> {
        let (bytes, _) = client
            .pull_manifest_raw(r, &self.auths.get(r.registry()), &[media_type])
            .await
            .map_err(|e| fail(r, e))?;
        if bytes.len() as u64 > artifact::MAX_CONFIG {
            return Err(RegistryError::TooLarge(r.whole()));
        }
        if digest(&bytes) != want {
            return Err(RegistryError::Digest(r.whole()));
        }
        Ok(bytes.to_vec())
    }

    /// Stores `bundle` as a referrer of `repository@subject` (`size` is the
    /// subject manifest's size). On registries without the referrers API
    /// (GHCR), also adds it to the referrers tag `sha256-<hex>`, as the
    /// distribution spec asks of the client that pushed it.
    pub async fn attach(
        &self,
        repository: &str,
        subject: &str,
        size: u64,
        bundle: &[u8],
    ) -> Result<(), RegistryError> {
        let r = reference(repository, None, Some(subject));
        let client = self.open(&r, RegistryOperation::Push).await?;
        for b in [EMPTY, bundle] {
            client
                .push_blob(&r, b.to_vec(), &digest(b))
                .await
                .map_err(|e| fail(&r, e))?;
        }
        let mut bundle_layer = Descriptor::of(BUNDLE_TYPE, bundle);
        bundle_layer.annotations.insert(
            "dev.sigstore.bundle.content".to_owned(),
            "dsse-envelope".to_owned(),
        );
        let m = Manifest {
            schema_version: 2,
            media_type: MANIFEST_TYPE.to_owned(),
            artifact_type: Some(BUNDLE_TYPE.to_owned()),
            config: Descriptor::of(EMPTY_TYPE, EMPTY),
            layers: vec![bundle_layer],
            subject: Some(Descriptor {
                media_type: MANIFEST_TYPE.to_owned(),
                digest: subject.to_owned(),
                size,
                artifact_type: None,
                annotations: BTreeMap::new(),
            }),
            annotations: BTreeMap::from([(
                "dev.sigstore.bundle.predicateType".to_owned(),
                crate::signature::PREDICATE_TYPE.to_owned(),
            )]),
        };
        let bytes = serde_json::to_vec(&m).map_err(RegistryError::Json)?;
        let d = digest(&bytes);
        let at = reference(repository, None, Some(&d));
        client
            .push_manifest_raw(&at, bytes.clone(), http_type(MANIFEST_TYPE))
            .await
            .map_err(|e| fail(&at, e))?;

        // The registry lists it if it has the referrers API (or this
        // client's fallback already found it in the tag).
        let listed = client
            .pull_referrers(&r, Some(BUNDLE_TYPE))
            .await
            .map_err(|e| fail(&r, e))?;
        if listed.manifests.iter().any(|m| m.digest == d) {
            return Ok(());
        }
        let tag = reference(repository, Some(&subject.replace(':', "-")), None);
        let mut index = match client
            .pull_manifest_raw(&tag, &self.auths.get(tag.registry()), &[INDEX_TYPE])
            .await
        {
            Ok((b, _)) if b.len() as u64 <= MAX_BUNDLE => {
                serde_json::from_slice::<Index>(&b).unwrap_or_default()
            }
            Ok(_) => return Err(RegistryError::TooLarge(tag.whole())),
            Err(e) if not_found(&e) => Index::default(),
            Err(e) => return Err(fail(&tag, e)),
        };
        index.schema_version = 2;
        index.media_type = INDEX_TYPE.to_owned();
        index.manifests.push(Descriptor {
            media_type: MANIFEST_TYPE.to_owned(),
            digest: d,
            size: bytes.len() as u64,
            artifact_type: Some(BUNDLE_TYPE.to_owned()),
            annotations: m.annotations,
        });
        let body = serde_json::to_vec(&index).map_err(RegistryError::Json)?;
        client
            .push_manifest_raw(&tag, body, http_type(INDEX_TYPE))
            .await
            .map_err(|e| fail(&tag, e))?;
        Ok(())
    }

    /// The Sigstore bundles stored as referrers of `repository@digest`,
    /// through the referrers API or the referrers tag.
    pub async fn bundles(
        &self,
        repository: &str,
        subject: &str,
    ) -> Result<Vec<Vec<u8>>, RegistryError> {
        let r = reference(repository, None, Some(subject));
        let client = self.open(&r, RegistryOperation::Pull).await?;
        let index = client
            .pull_referrers(&r, Some(BUNDLE_TYPE))
            .await
            .map_err(|e| fail(&r, e))?;
        let mut out = Vec::new();
        for m in index
            .manifests
            .iter()
            .filter(|m| m.artifact_type.as_deref() == Some(BUNDLE_TYPE))
            .take(MAX_BUNDLES)
        {
            let at = reference(repository, None, Some(&m.digest));
            let bytes = self
                .manifest(&client, &at, MANIFEST_TYPE, &m.digest)
                .await?;
            let Ok(manifest) = serde_json::from_slice::<Manifest>(&bytes) else {
                continue;
            };
            // Only referrers of this subject: the tag fallback is a plain
            // index anyone with push access can write.
            if manifest.subject.as_ref().map(|s| s.digest.as_str()) != Some(subject) {
                continue;
            }
            let Some(layer) = manifest.layers.iter().find(|l| l.media_type == BUNDLE_TYPE) else {
                continue;
            };
            if layer.size > MAX_BUNDLE {
                continue;
            }
            out.push(blob(&client, &at, layer).await?);
        }
        Ok(out)
    }

    /// `image` pinned to the digest its tag points at now:
    /// `debian:12@sha256:…`. An image already pinned is returned as it is.
    pub async fn pin_image(&self, image: &str) -> Result<String, RegistryError> {
        if image.contains('@') {
            return Ok(image.to_owned());
        }
        let r: Reference = image
            .parse()
            .map_err(|e| RegistryError::Image(image.to_owned(), e))?;
        let client = self.open(&r, RegistryOperation::Pull).await?;
        let d = client
            .fetch_manifest_digest(&r, &self.auths.get(r.registry()))
            .await
            .map_err(|e| fail(&r, e))?;
        Ok(format!("{image}@{d}"))
    }
}

#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Index {
    #[serde(default)]
    schema_version: u32,
    #[serde(default)]
    media_type: String,
    #[serde(default)]
    manifests: Vec<Descriptor>,
}

/// Reads a blob, refusing more than its descriptor's size or a different
/// digest.
async fn blob(client: &Client, r: &Reference, d: &Descriptor) -> Result<Vec<u8>, RegistryError> {
    let mut stream = client
        .pull_blob_stream(r, d.digest.as_str())
        .await
        .map_err(|e| fail(r, e))?;
    let mut out = Vec::with_capacity(usize::try_from(d.size.min(artifact::MAX_FILES)).unwrap_or(0));
    while let Some(chunk) = stream.stream.next().await {
        let chunk = chunk.map_err(|e| RegistryError::Read(r.whole(), e))?;
        out.extend_from_slice(&chunk);
        if out.len() as u64 > d.size {
            return Err(RegistryError::TooLarge(r.whole()));
        }
    }
    if out.len() as u64 != d.size || digest(&out) != d.digest {
        return Err(RegistryError::Digest(format!(
            "{}@{}",
            r.repository(),
            d.digest
        )));
    }
    Ok(out)
}

fn reference(repository: &str, tag: Option<&str>, digest: Option<&str>) -> Reference {
    let (host, path) = split(repository);
    match (tag, digest) {
        (_, Some(d)) => Reference::with_digest(host.to_owned(), path.to_owned(), d.to_owned()),
        (Some(t), None) => Reference::with_tag(host.to_owned(), path.to_owned(), t.to_owned()),
        (None, None) => Reference::with_tag(host.to_owned(), path.to_owned(), "latest".to_owned()),
    }
}

fn http_type(media_type: &'static str) -> http::HeaderValue {
    http::HeaderValue::from_static(media_type)
}

/// Whether the registry said the repository, tag or manifest doesn't exist.
fn not_found(e: &OciDistributionError) -> bool {
    match e {
        OciDistributionError::ImageManifestNotFoundError(_) => true,
        OciDistributionError::ServerError { code, .. } => *code == 404,
        OciDistributionError::RegistryError { envelope, .. } => envelope.errors.iter().any(|e| {
            matches!(
                e.code,
                OciErrorCode::ManifestUnknown | OciErrorCode::NameUnknown | OciErrorCode::NotFound
            )
        }),
        _ => false,
    }
}

fn fail(r: &Reference, e: OciDistributionError) -> RegistryError {
    RegistryError::Registry(r.whole(), Box::new(e))
}

/// A registry call that failed.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum RegistryError {
    /// The registry refused or couldn't be reached.
    #[error("{0}")]
    Registry(String, #[source] Box<OciDistributionError>),
    /// A blob or manifest didn't match its digest.
    #[error("{0} doesn't match its digest")]
    Digest(String),
    /// A blob or manifest was larger than allowed.
    #[error("{0} is too large")]
    TooLarge(String),
    /// Reading a blob.
    #[error("reading {0}")]
    Read(String, #[source] std::io::Error),
    /// Not a component artifact.
    #[error("{0}")]
    Artifact(String, #[source] crate::artifact::ArtifactError),
    /// An image reference that can't be parsed.
    #[error("image {0:?}")]
    Image(String, #[source] oci_client::ParseError),
    /// Docker's config.json can't be read.
    #[error("reading {}", .0.display())]
    DockerConfig(
        std::path::PathBuf,
        #[source] Box<dyn std::error::Error + Send + Sync>,
    ),
    /// Serializing a manifest.
    #[error("writing a manifest")]
    Json(#[source] serde_json::Error),
}

impl RegistryError {
    /// Whether the registry refused the credentials (or their absence).
    pub fn unauthorized(&self) -> bool {
        match self {
            RegistryError::Registry(_, e) => match e.as_ref() {
                OciDistributionError::UnauthorizedError { .. }
                | OciDistributionError::AuthenticationFailure(_) => true,
                OciDistributionError::ServerError { code, .. } => *code == 401 || *code == 403,
                OciDistributionError::RegistryError { envelope, .. } => envelope
                    .errors
                    .iter()
                    .any(|e| matches!(e.code, OciErrorCode::Unauthorized | OciErrorCode::Denied)),
                _ => false,
            },
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn docker_config_auths() {
        let dir = std::env::temp_dir().join(format!("kiln-oci-docker-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");
        let b64 = base64::engine::general_purpose::STANDARD.encode("me:secret");
        std::fs::write(
            &path,
            format!(r#"{{"auths":{{"ghcr.io":{{"auth":"{b64}"}},"https://index.docker.io/v1/":{{"auth":"{b64}"}},"bad":{{"auth":"!!"}}}},"credsStore":"desktop"}}"#),
        )
        .unwrap();
        let a = Auths::from_docker_config(&path).unwrap();
        assert!(
            matches!(a.get("ghcr.io"), RegistryAuth::Basic(u, p) if u == "me" && p == "secret")
        );
        assert!(matches!(a.get("docker.io"), RegistryAuth::Basic(..)));
        assert!(matches!(a.get("quay.io"), RegistryAuth::Anonymous));
        assert!(
            Auths::from_docker_config(&dir.join("none.json"))
                .unwrap()
                .hosts
                .is_empty()
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn only_loopback_is_plain_http() {
        assert!(loopback("localhost:5000"));
        assert!(loopback("127.0.0.1:54333"));
        assert!(!loopback("ghcr.io"));
        assert!(!loopback("localhost.evil.com"));
    }
}
