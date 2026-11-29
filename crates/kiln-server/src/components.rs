//! Published components on the server (docs/design/components.md,
//! section 8): each org's policy, fetching the locked components with the
//! server's registry credentials, caching them by digest, and verifying
//! them under the policy of the day before a run compiles.
//!
//! The lock was written by `kiln components update`; here every locked
//! digest is checked again on every run, so a version blocked after it was
//! locked, or a source or signer the policy no longer allows, stops the
//! next run. Runners get the files from blob storage, through the
//! assignment, never from the registry.

use std::collections::BTreeMap;
use std::path::PathBuf;

use kiln_oci::{Auths, Prefixes, Registry, Signer, Trust};
use kiln_pipeline::lock::{Entry, Lock};
use kiln_store::OrgId;
use kiln_store::components::Verification;
use serde::{Deserialize, Serialize};
use sha2::Digest as _;

use crate::App;

/// Why a component can't be used: the message a run that uses it fails
/// with, or a startup error for the policy, so it is the text itself.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct ComponentError(pub String);

impl From<String> for ComponentError {
    fn from(s: String) -> Self {
        ComponentError(s)
    }
}

impl From<ComponentError> for String {
    fn from(e: ComponentError) -> Self {
        e.0
    }
}

/// An org's component policy: `[components]` in the server's TOML, seeded
/// into Postgres per org (ADR-0011).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Policy {
    /// Days a third-party version must be old before `update` takes it
    /// (3 when unset).
    pub cooldown_days: Option<u64>,
    /// Short names: `acme/` → `registry.acme.com/ci/`.
    pub prefixes: BTreeMap<String, String>,
    /// The org's own repositories (globs): no cooldown, `runs: job` allowed.
    pub own: Vec<String>,
    /// Third-party repositories (globs) allowed to ship `runs: job`.
    pub runs_job: Vec<String>,
    /// Guards allowed to be a job's gateway (`needs: {gateway: true}`)
    /// besides `kiln/*`: repository globs, or a local guard's path
    /// (`./.kiln/components/<name>`).
    pub gateway: Vec<String>,
    /// Refused: `repository@version`, a digest, or a repository glob.
    pub blocked: Vec<String>,
    /// Where components may come from, and who must sign them; the first
    /// matching entry decides.
    pub sources: Vec<Source>,
    /// Where `kiln/` points instead of the first-party registry (a mirror,
    /// or a test registry).
    pub kiln_prefix: Option<String>,
    /// The `kiln/` signer's public key (PEM) instead of the project key,
    /// for a mirror signed again; set from `kiln_key_file`.
    pub kiln_key: Option<String>,
    /// Read into `kiln_key` when the config loads.
    #[serde(skip_serializing)]
    pub kiln_key_file: Option<PathBuf>,
    /// The server's registry credentials: server-wide, taken out of the
    /// policy when the config loads, never stored with it.
    #[serde(skip_serializing)]
    pub registries: Vec<RegistryFile>,
}

/// A source components may come from.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Source {
    /// Repositories, a glob: `ghcr.io/vendor/**`.
    pub repository: String,
    /// What the lock and messages call its key.
    pub name: Option<String>,
    /// Keyless signatures from this issuer and identity glob.
    pub keyless: Option<Keyless>,
    /// A P-256 public key (PEM); set from `key_file`.
    pub key: Option<String>,
    /// Read into `key` when the config loads.
    #[serde(skip_serializing)]
    pub key_file: Option<PathBuf>,
    /// Signatures aren't required.
    pub unsigned: bool,
}

/// A keyless signer.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Keyless {
    /// The OIDC issuer, exactly.
    pub issuer: String,
    /// The certificate identity, an anchored glob.
    pub identity: String,
}

/// Credentials the server uses for one registry host.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegistryFile {
    /// `registry.acme.com`.
    pub host: String,
    /// The user name.
    pub username: String,
    /// A file holding the password or token.
    pub password_file: PathBuf,
}

impl Policy {
    /// Reads the key files, and checks globs, keys and prefixes.
    pub fn load(mut self) -> Result<Policy, ComponentError> {
        if let Some(f) = self.kiln_key_file.take() {
            self.kiln_key = Some(std::fs::read_to_string(&f).map_err(|e| {
                ComponentError(format!("components.kiln_key_file {}: {e}", f.display()))
            })?);
        }
        for (i, s) in self.sources.iter_mut().enumerate() {
            if let Some(f) = s.key_file.take() {
                s.key = Some(std::fs::read_to_string(&f).map_err(|e| {
                    format!("components.sources[{i}].key_file {}: {e}", f.display())
                })?);
            }
            let kinds = usize::from(s.keyless.is_some())
                + usize::from(s.key.is_some())
                + usize::from(s.unsigned);
            if kinds != 1 {
                return Err(ComponentError(format!(
                    "components.sources[{i}] ({}): give one of keyless, key_file or unsigned = true",
                    s.repository
                )));
            }
        }
        self.signers_check()
            .map_err(|e| ComponentError(format!("components: {e}")))?;
        Ok(self)
    }

    fn signers_check(&self) -> Result<(), ComponentError> {
        self.prefixes().map_err(|e| e.to_string())?;
        for s in &self.sources {
            glob(&s.repository)?;
            source_signer(s).map_err(|e| ComponentError(format!("{}: {e}", s.repository)))?;
        }
        for g in self
            .own
            .iter()
            .chain(&self.runs_job)
            .chain(&self.blocked)
            .chain(self.gateway.iter().filter(|g| !g.starts_with("./")))
        {
            glob(g.split('@').next().unwrap_or(g))?;
        }
        if let Some(k) = &self.kiln_key {
            Signer::key("kiln", k).map_err(|e| ComponentError(format!("kiln_key: {e}")))?;
        }
        Ok(())
    }

    /// The short names, `kiln/` included.
    pub fn prefixes(&self) -> Result<Prefixes, kiln_oci::RefError> {
        let mut p = match &self.kiln_prefix {
            Some(k) => Prefixes::with_kiln(k),
            None => Prefixes::default(),
        };
        for (short, to) in &self.prefixes {
            p.add(short, to)?;
        }
        Ok(p)
    }

    /// Days a third-party version waits.
    pub fn cooldown(&self) -> u64 {
        self.cooldown_days.unwrap_or(3)
    }

    /// Whether `repository` is the org's own.
    pub fn is_own(&self, repository: &str) -> bool {
        self.own.iter().any(|g| matches(g, repository))
    }

    /// Why `e` is blocked, if it is.
    pub fn blocked(&self, e: &Entry) -> Option<&str> {
        self.blocked.iter().map(String::as_str).find(|b| {
            *b == e.digest
                || *b == format!("{}@{}", e.repository, e.version)
                || (!b.contains('@') && !b.starts_with("sha256:") && matches(b, &e.repository))
        })
    }

    /// Who must sign components from `repository`: `None` for a source the
    /// policy doesn't allow, an empty list for unsigned.
    pub fn signers(&self, repository: &str) -> Result<Option<Vec<Signer>>, ComponentError> {
        let prefixes = self.prefixes().map_err(|e| e.to_string())?;
        if prefixes.is_kiln(repository) {
            let kiln = match &self.kiln_key {
                Some(k) => Signer::key("kiln", k).map_err(|e| e.to_string())?,
                None => Signer::kiln(),
            };
            return Ok(Some(vec![kiln]));
        }
        let Some(s) = self
            .sources
            .iter()
            .find(|s| matches(&s.repository, repository))
        else {
            return Ok(None);
        };
        Ok(Some(source_signer(s)?.into_iter().collect()))
    }

    /// Whether a third-party `runs: job` component from `repository` may
    /// run: first-party, the org's own, and the allowlist may.
    pub fn may_run_in_job(&self, repository: &str) -> bool {
        self.prefixes().is_ok_and(|p| p.is_kiln(repository))
            || self.is_own(repository)
            || self.runs_job.iter().any(|g| matches(g, repository))
    }
}

fn source_signer(s: &Source) -> Result<Option<Signer>, ComponentError> {
    let name = s.name.clone().unwrap_or_else(|| s.repository.clone());
    if let Some(k) = &s.keyless {
        return Signer::keyless(&k.issuer, &k.identity)
            .map(Some)
            .map_err(|e| ComponentError(e.to_string()));
    }
    if let Some(pem) = &s.key {
        return Signer::key(&name, pem)
            .map(Some)
            .map_err(|e| ComponentError(e.to_string()));
    }
    Ok(None)
}

fn glob(g: &str) -> Result<globset::GlobMatcher, ComponentError> {
    globset::GlobBuilder::new(g)
        .literal_separator(true)
        .build()
        .map(|g| g.compile_matcher())
        .map_err(|e| ComponentError(format!("pattern {g:?}: {e}")))
}

fn matches(g: &str, s: &str) -> bool {
    glob(g).is_ok_and(|m| m.is_match(s))
}

/// What the server records for a signature `signer` verified: a key
/// signer with its key's fingerprint, so a key the policy replaces under
/// the same name doesn't keep vouching for what it signed.
fn recorded(signer: &Signer, verified: &str) -> String {
    match signer {
        Signer::Key { public, .. } => format!(
            "{verified}@sha256:{}",
            hex::encode(sha2::Sha256::digest(public))
        ),
        Signer::Keyless { .. } => verified.to_owned(),
    }
}

/// Whether the signer recorded for a component is one `signers` allows.
fn still_allowed(signer: &str, signers: &[Signer]) -> bool {
    if signers.is_empty() {
        return signer == "unsigned";
    }
    signers.iter().any(|s| match s {
        Signer::Key { name, .. } => signer == recorded(s, &format!("key:{name}")),
        Signer::Keyless { issuer, identity } => signer
            .strip_prefix("keyless:")
            .and_then(|r| r.strip_prefix(issuer.as_str()))
            .and_then(|r| r.strip_prefix(':'))
            .is_some_and(|id| matches(identity, id)),
    })
}

/// The server's side of components.
pub struct Components {
    registry: Registry,
    trust: Option<Trust>,
}

impl std::fmt::Debug for Components {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Components")
    }
}

impl Components {
    /// With the server's registry credentials.
    pub fn new(registries: &[RegistryFile]) -> Result<Components, ComponentError> {
        let mut auths = Auths::anonymous();
        for r in registries {
            let pass = std::fs::read_to_string(&r.password_file).map_err(|e| {
                format!(
                    "components.registries {}: {}: {e}",
                    r.host,
                    r.password_file.display()
                )
            })?;
            auths.insert(&r.host, &r.username, pass.trim());
        }
        let trust = Trust::production()
            .map_err(|e| tracing::warn!(error = %kiln_api::Chain(&e), "no Sigstore trusted root: keyless signatures can't be verified"))
            .ok();
        Ok(Components {
            registry: Registry::new(auths),
            trust,
        })
    }

    /// The registry client.
    pub fn registry(&self) -> &Registry {
        &self.registry
    }

    /// The trusted root.
    pub fn trust(&self) -> Option<&Trust> {
        self.trust.as_ref()
    }
}

/// `org`'s policy: the stored one, else the default (only `kiln/`).
pub async fn policy(app: &App, org: OrgId) -> Result<Policy, ComponentError> {
    match app
        .store
        .component_policy(org)
        .await
        .map_err(|e| kiln_api::Chain(&e).to_string())?
    {
        Some(json) => serde_json::from_str(&json)
            .map_err(|e| ComponentError(format!("the stored component policy: {e}"))),
        None => Ok(Policy::default()),
    }
}

/// A locked component's files: where the runner fetches them, and their
/// digest and size.
#[derive(Debug, Clone)]
pub struct Fetched {
    /// The blob key.
    pub key: String,
    /// The files layer's digest.
    pub files_digest: String,
    /// Its size.
    pub size: u64,
}

/// The published components `pipeline` uses, from the lock in `files`, each
/// fetched and verified under `org`'s policy; for the compiler, and by
/// manifest digest for the assignment. Those its templates' steps use
/// too: local templates' from `files`, published ones' once fetched. A
/// component the lock lacks is left to the compiler to report.
pub async fn prepare(
    app: &App,
    org: OrgId,
    pipeline: &str,
    files: &kiln_pipeline::MapFiles,
) -> Result<(kiln_pipeline::Published, BTreeMap<String, Fetched>), ComponentError> {
    use kiln_pipeline::Files as _;
    let mut published = kiln_pipeline::Published::default();
    let mut fetched = BTreeMap::new();
    let mut refs = kiln_pipeline::published_refs_with(pipeline, files);
    if refs.is_empty() {
        return Ok((published, fetched));
    }
    let Ok(Some(bytes)) = files.read(kiln_pipeline::lock::FILE) else {
        return Ok((published, fetched));
    };
    let lock = Lock::parse(&String::from_utf8_lossy(&bytes)).map_err(|e| e.to_string())?;
    let policy = policy(app, org).await?;
    let mut i = 0;
    while let Some(r) = refs.get(i).cloned() {
        i += 1;
        let r = &r;
        let Some(e) = lock.components.get(r) else {
            continue;
        };
        let (files_tar, f) = ensure(app, org, &policy, r, e).await?;
        // Its own directory: triggers run at once, often with the same
        // component.
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let tmp = std::env::temp_dir().join(format!(
            "kiln-component-{}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            kiln_pipeline::Published::dir(&e.digest)
        ));
        let (digest, written) = (e.digest.clone(), r.clone());
        let mut one = std::mem::take(&mut published);
        let (one, unpacked) = tokio::task::spawn_blocking(move || {
            let _ = std::fs::remove_dir_all(&tmp);
            let unpacked = kiln_oci::Artifact {
                config: Vec::new(),
                files: files_tar,
            }
            .unpack(&tmp)
            .map_err(|e| ComponentError(format!("{written}: {}", kiln_api::Chain(&e))))
            .and_then(|()| {
                one.insert_dir(&digest, &tmp)
                    .map_err(|e| ComponentError(format!("{written}: {e}")))
            });
            let _ = std::fs::remove_dir_all(&tmp);
            (one, unpacked)
        })
        .await
        .map_err(|e| ComponentError(format!("{r}: {e}")))?;
        published = one;
        unpacked?;
        fetched.insert(e.digest.clone(), f);
        // A published template's steps use components of their own.
        for more in published
            .manifest(&e.digest)
            .map(|m| kiln_pipeline::published_refs(&m))
            .unwrap_or_default()
        {
            if !refs.contains(&more) {
                refs.push(more);
            }
        }
    }
    Ok((published, fetched))
}

/// One locked component: allowed by the policy, fetched (from the cache or
/// the registry) and signed by a signer the policy names.
async fn ensure(
    app: &App,
    org: OrgId,
    policy: &Policy,
    written: &str,
    e: &Entry,
) -> Result<(Vec<u8>, Fetched), ComponentError> {
    let refuse =
        |why: String| ComponentError(format!("{written} ({} {}): {why}", e.repository, e.version));
    let prefixes = policy
        .prefixes()
        .map_err(|x| ComponentError(x.to_string()))?;
    if let Some(why) = lock_mismatch(written, e, &prefixes) {
        return Err(refuse(why));
    }
    if let Some(b) = policy.blocked(e) {
        return Err(refuse(format!(
            "blocked by the org's component policy ({b})"
        )));
    }
    let Some(signers) = policy.signers(&e.repository)? else {
        return Err(refuse(
            "the org's component policy has no source for this repository".into(),
        ));
    };
    let chain = |e: &dyn std::error::Error| kiln_api::Chain(e).to_string();
    // The lock's version must be its digest's, or editing the version alone
    // would pass a version block or the `uses:` range. Checked against the
    // registry once per version: tags don't move.
    let tagged = match app
        .store
        .component_tag(org, &e.repository, &e.version)
        .await
        .map_err(|x| chain(&x))?
    {
        Some(d) => d,
        None => {
            let d = tag_digest(app.components.registry(), &e.repository, &e.version)
                .await
                .map_err(|x| refuse(format!("checking its version's tag: {}", chain(&x))))?
                .ok_or_else(|| {
                    refuse(format!("the registry has no tag for version {}", e.version))
                })?;
            app.store
                .put_component_tag(org, &e.repository, &e.version, &d)
                .await
                .map_err(|x| chain(&x))?
        }
    };
    if tagged != e.digest {
        return Err(refuse(format!(
            "version {} is {tagged}, not {}: {} pairs a version with another version's digest",
            e.version,
            e.digest,
            kiln_pipeline::lock::FILE
        )));
    }
    let hex = kiln_pipeline::Published::dir(&e.digest);
    let key =
        crate::blobs::Blobs::key(org, &format!("components/{hex}")).map_err(|e| e.to_string())?;
    let row = app
        .store
        .component_artifact(org, &e.digest)
        .await
        .map_err(|x| chain(&x))?;
    let cached = match &row {
        Some(_) => app.blobs.read(&key).await.map_err(|x| x.to_string())?,
        None => None,
    };
    let (files, row) = match (cached, row) {
        (Some(b), Some(row)) if row.repository == e.repository => (b.to_vec(), row),
        _ => {
            let a = app
                .components
                .registry()
                .pull(&e.repository, &e.digest)
                .await
                .map_err(|x| refuse(format!("fetching it: {}", chain(&x))))?;
            let row = store_artifact(app, org, &e.repository, &e.digest, &a).await?;
            (a.files, row)
        }
    };
    if format!("sha256:{}", hex::encode(sha2::Sha256::digest(&files))) != row.files_digest {
        return Err(refuse("the cached files don't match their digest".into()));
    }
    let accepted = app
        .store
        .component_verification(org, &e.digest)
        .await
        .map_err(|x| chain(&x))?;
    if !accepted
        .as_ref()
        .is_some_and(|v| still_allowed(&v.signer, &signers))
    {
        let v = if signers.is_empty() {
            Verification {
                signer: "unsigned".into(),
                signed_at: None,
            }
        } else {
            let trust = app
                .components
                .trust()
                .ok_or_else(|| refuse("the server has no Sigstore trusted root".into()))?;
            let bundles = app
                .components
                .registry()
                .bundles(&e.repository, &e.digest)
                .await
                .map_err(|x| refuse(format!("fetching its signatures: {}", chain(&x))))?;
            // One signer at a time, to record which key it was.
            let (s, v) = signers
                .iter()
                .find_map(|s| {
                    bundles
                        .iter()
                        .find_map(|b| trust.verify(b, &e.digest, std::slice::from_ref(s)).ok())
                        .map(|v| (s, v))
                })
                .ok_or_else(|| {
                    refuse(format!(
                        "not signed by {}",
                        signers
                            .iter()
                            .map(ToString::to_string)
                            .collect::<Vec<_>>()
                            .join(" or ")
                    ))
                })?;
            Verification {
                signer: recorded(s, &v.signer),
                signed_at: v
                    .signed_at
                    .and_then(|t| time::OffsetDateTime::from_unix_timestamp(t.as_second()).ok()),
            }
        };
        app.store
            .put_component_verification(org, &e.digest, &v)
            .await
            .map_err(|x| chain(&x))?;
    }
    let size = u64::try_from(row.files_size).unwrap_or_default();
    Ok((
        files,
        Fetched {
            key,
            files_digest: row.files_digest,
            size,
        },
    ))
}

/// Why the lock's entry for `written` isn't one `written` could resolve to:
/// another repository, or a version outside its range. `kiln.lock` is in
/// the repository, so a change can edit it without touching the `uses:`
/// that a reviewer reads.
pub fn lock_mismatch(written: &str, e: &Entry, prefixes: &Prefixes) -> Option<String> {
    let r = match kiln_oci::Ref::parse(written, prefixes) {
        Ok(r) => r,
        Err(x) => return Some(x.to_string()),
    };
    if r.repository != e.repository {
        return Some(format!(
            "{} locks repository {}, and {written} names {}",
            kiln_pipeline::lock::FILE,
            e.repository,
            r.repository
        ));
    }
    // As `kiln components update` writes it: a `v` would slip past a
    // policy block of the version.
    if kiln_oci::version::tag_version(&e.version).is_none_or(|v| v.to_string() != e.version) {
        return Some(format!(
            "{} locks version {:?}, which isn't a version as `kiln components update` writes one",
            kiln_pipeline::lock::FILE,
            e.version
        ));
    }
    if !kiln_oci::version::tag_version(&e.version).is_some_and(|v| r.range.matches(&v)) {
        return Some(format!(
            "{} locks version {}, outside {}",
            kiln_pipeline::lock::FILE,
            e.version,
            r.range
        ));
    }
    None
}

/// The digest `repository`'s tag for `version` points at: the tag is
/// `v<version>` or `version`, as published tags are written either way:
/// `v<version>` first, as `kiln components update` picks it when both
/// exist (`Range::candidates`). `None` if neither exists.
pub(crate) async fn tag_digest(
    reg: &kiln_oci::Registry,
    repository: &str,
    version: &str,
) -> Result<Option<String>, kiln_oci::RegistryError> {
    for tag in [format!("v{version}"), version.to_string()] {
        if let Some(d) = reg.digest(repository, &tag).await? {
            return Ok(Some(d));
        }
    }
    Ok(None)
}

/// Caches a fetched component's files and records it: its first sight is
/// the cooldown's clock when its signature carries no time.
async fn store_artifact(
    app: &App,
    org: OrgId,
    repository: &str,
    digest: &str,
    a: &kiln_oci::Artifact,
) -> Result<kiln_store::components::Artifact, ComponentError> {
    let chain = |e: &dyn std::error::Error| ComponentError(kiln_api::Chain(e).to_string());
    let key = crate::blobs::Blobs::key(
        org,
        &format!("components/{}", kiln_pipeline::Published::dir(digest)),
    )
    .map_err(|e| ComponentError(e.to_string()))?;
    app.blobs
        .put(&key, a.files.clone())
        .await
        .map_err(|e| ComponentError(e.to_string()))?;
    let size = i64::try_from(a.files.len()).unwrap_or(i64::MAX);
    app.store
        .put_component_artifact(
            org,
            digest,
            repository,
            &kiln_oci::artifact::digest(&a.files),
            size,
        )
        .await
        .map_err(|e| chain(&e))
}

/// Resolves `refs` under `org`'s policy for `kiln components update`, as
/// the CLI does without a server: the highest version in range signed by
/// the source's signer, held back by the cooldown unless first-party, the
/// org's own or `now`; a locked version whose tag moved is refused.
pub async fn resolve(
    app: &App,
    org: OrgId,
    req: &kiln_api::ResolveComponents,
) -> Result<kiln_api::ResolvedComponents, ComponentError> {
    let policy = policy(app, org).await?;
    let prefixes = policy
        .prefixes()
        .map_err(|e| ComponentError(e.to_string()))?;
    let now = app.clock.now();
    let mut out = Vec::new();
    for written in &req.refs {
        let locked = req.lock.get(written);
        let mut r = kiln_api::ResolvedComponent {
            reference: written.clone(),
            ..Default::default()
        };
        match resolve_one(
            app, org, &policy, &prefixes, written, locked, req.now, now, &mut r,
        )
        .await
        {
            Ok(entry) => {
                if let Some(l) = locked.filter(|l| l.digest != entry.digest)
                    && let Ok(a) = app
                        .components
                        .registry()
                        .pull(&l.repository, &l.digest)
                        .await
                {
                    r.previous_manifest = Some(String::from_utf8_lossy(&a.config).into_owned());
                }
                r.entry = Some(entry);
            }
            Err(e) => r.error = Some(e.0),
        }
        out.push(r);
    }
    Ok(kiln_api::ResolvedComponents { components: out })
}

#[allow(clippy::too_many_arguments)]
async fn resolve_one(
    app: &App,
    org: OrgId,
    policy: &Policy,
    prefixes: &Prefixes,
    written: &str,
    locked: Option<&kiln_api::LockedComponent>,
    skip_cooldown: bool,
    now: time::OffsetDateTime,
    out: &mut kiln_api::ResolvedComponent,
) -> Result<kiln_api::LockedComponent, ComponentError> {
    let chain = |e: &dyn std::error::Error| ComponentError(kiln_api::Chain(e).to_string());
    let reg = app.components.registry();
    let r = kiln_oci::Ref::parse(written, prefixes).map_err(|e| ComponentError(e.to_string()))?;
    let Some(signers) = policy.signers(&r.repository)? else {
        return Err(ComponentError(format!(
            "the org's component policy has no source for {}",
            r.repository
        )));
    };
    let tags = reg.tags(&r.repository).await.map_err(|e| chain(&e))?;
    if let Some(l) = locked.filter(|l| l.repository == r.repository)
        && let Some(d) = tag_digest(reg, &r.repository, &l.version)
            .await
            .map_err(|e| chain(&e))?
        && d != l.digest
    {
        return Err(ComponentError(format!(
            "the tag of locked version {} now points at {d} instead of {}: a moved tag is a probable compromise, so nothing was updated",
            l.version, l.digest
        )));
    }
    let cooldown_applies =
        !skip_cooldown && !prefixes.is_kiln(&r.repository) && !policy.is_own(&r.repository);
    let cooldown = time::Duration::days(i64::try_from(policy.cooldown()).unwrap_or(3));
    let candidates = r.range.candidates(tags.iter().map(String::as_str));
    if candidates.is_empty() {
        return Err(ComponentError(format!(
            "no version in {} matches {}",
            r.repository, r.range
        )));
    }
    for (version, tag) in candidates {
        let Some(digest) = reg
            .digest(&r.repository, tag)
            .await
            .map_err(|e| chain(&e))?
        else {
            continue;
        };
        let entry = kiln_pipeline::lock::Entry {
            version: version.to_string(),
            repository: r.repository.clone(),
            digest: digest.clone(),
            ..Default::default()
        };
        if let Some(b) = policy.blocked(&entry) {
            return Err(ComponentError(format!(
                "version {version} is blocked by the org's component policy ({b})"
            )));
        }
        let (signer, signed_at) = if signers.is_empty() {
            ("unsigned".to_owned(), None)
        } else {
            let trust = app
                .components
                .trust()
                .ok_or_else(|| ComponentError("the server has no Sigstore trusted root".into()))?;
            let bundles = reg
                .bundles(&r.repository, &digest)
                .await
                .map_err(|e| chain(&e))?;
            let v = bundles
                .iter()
                .find_map(|b| trust.verify(b, &digest, &signers).ok())
                .ok_or_else(|| {
                    ComponentError(format!(
                        "version {version} ({digest}) has no signature from {}",
                        signers
                            .iter()
                            .map(ToString::to_string)
                            .collect::<Vec<_>>()
                            .join(" or ")
                    ))
                })?;
            (v.signer, v.signed_at)
        };
        let a = reg
            .pull(&r.repository, &digest)
            .await
            .map_err(|e| chain(&e))?;
        let row = match app
            .store
            .component_artifact(org, &digest)
            .await
            .map_err(|e| chain(&e))?
        {
            Some(row) => row,
            None => store_artifact(app, org, &r.repository, &digest, &a).await?,
        };
        let since = signed_at
            .and_then(|t| time::OffsetDateTime::from_unix_timestamp(t.as_second()).ok())
            .unwrap_or(row.first_seen);
        let age = now - since;
        if cooldown_applies && age < cooldown && locked.is_none_or(|l| l.digest != digest) {
            out.held.push((version.to_string(), age.whole_hours()));
            continue;
        }
        out.manifest = Some(String::from_utf8_lossy(&a.config).into_owned());
        return Ok(kiln_api::LockedComponent {
            version: version.to_string(),
            repository: r.repository.clone(),
            digest,
            signer,
            signed_at: signed_at.map(|t| t.to_string()),
            reason: None,
        });
    }
    Err(ComponentError(format!(
        "every version in range is younger than the {}-day cooldown: {}; pass --now --reason to take one",
        policy.cooldown(),
        out.held
            .iter()
            .map(|(v, _)| v.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    )))
}

/// Refuses a compiled pipeline whose third-party `runs: job` components the
/// policy doesn't allow to run inside the job, or whose gateway guards it
/// doesn't allow: a gateway sees all of a job's traffic.
pub fn check_runs_job(
    policy: &Policy,
    p: &kiln_pipeline::ir::Pipeline,
) -> Result<(), ComponentError> {
    for job in &p.jobs {
        for g in &job.guards {
            let Some(c) = g.component.as_option().filter(|c| c.gateway) else {
                continue;
            };
            let allowed = match c.published.as_option() {
                Some(pc) => {
                    policy.prefixes().is_ok_and(|p| p.is_kiln(&pc.repository))
                        || policy.gateway.iter().any(|g| matches(g, &pc.repository))
                }
                None => policy.gateway.contains(&c.origin),
            };
            if !allowed {
                return Err(ComponentError(format!(
                    "job {}: guards: {} would be the job's gateway, which sees all its traffic; only kiln/* guards may, unless the org's component policy names it (gateway)",
                    job.name, c.origin
                )));
            }
        }
        for step in &job.steps {
            let Some(c) = step.component.as_option() else {
                continue;
            };
            let Some(pc) = c.published.as_option() else {
                continue;
            };
            if c.runs.as_known() == Some(kiln_pipeline::ir::ComponentRuns::COMPONENT_RUNS_JOB)
                && !policy.may_run_in_job(&pc.repository)
            {
                return Err(ComponentError(format!(
                    "{}: a third-party runs: job component runs inside the job with all its access; the org's component policy must allow {} (runs_job)",
                    c.origin, pc.repository
                )));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy() -> Policy {
        Policy {
            own: vec!["registry.acme.com/ci/**".into()],
            runs_job: vec!["ghcr.io/vendor/setup-*".into()],
            blocked: vec!["ghcr.io/vendor/tool@1.2.3".into(), "ghcr.io/evil/**".into()],
            sources: vec![Source {
                repository: "ghcr.io/vendor/**".into(),
                keyless: Some(Keyless {
                    issuer: "https://token.actions.githubusercontent.com".into(),
                    identity:
                        "https://github.com/vendor/*/.github/workflows/release.yml@refs/tags/*"
                            .into(),
                }),
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    fn entry(repository: &str, version: &str) -> Entry {
        Entry {
            repository: repository.into(),
            version: version.into(),
            digest: format!("sha256:{}", "a".repeat(64)),
            signer: "x".into(),
            ..Default::default()
        }
    }

    #[test]
    fn blocks_and_sources() {
        let p = policy();
        assert!(p.blocked(&entry("ghcr.io/vendor/tool", "1.2.3")).is_some());
        assert!(p.blocked(&entry("ghcr.io/vendor/tool", "1.2.4")).is_none());
        assert!(p.blocked(&entry("ghcr.io/evil/x", "1.0.0")).is_some());
        assert!(p.signers("ghcr.io/vendor/tool").unwrap().is_some());
        assert!(p.signers("ghcr.io/other/tool").unwrap().is_none());
        assert!(
            matches!(p.signers(&format!("{}x", kiln_oci::KILN_PREFIX)).unwrap().as_deref(), Some([Signer::Key { name, .. }]) if name == "kiln")
        );
    }

    #[test]
    fn runs_job_needs_an_entry() {
        let p = policy();
        assert!(p.may_run_in_job("ghcr.io/vendor/setup-foo"));
        assert!(!p.may_run_in_job("ghcr.io/vendor/tool"));
        assert!(p.may_run_in_job("registry.acme.com/ci/a/b"));
        assert!(p.may_run_in_job(&format!("{}setup-go", kiln_oci::KILN_PREFIX)));
    }

    #[test]
    fn a_gateway_guard_needs_kiln_or_an_entry() {
        use kiln_pipeline::ir;
        let pipeline = |origin: &str, repository: Option<&str>| ir::Pipeline {
            jobs: vec![ir::Job {
                name: "a".into(),
                guards: vec![ir::Guard {
                    component: buffa::MessageField::some(ir::Component {
                        origin: origin.into(),
                        gateway: true,
                        lifetime: "job".into(),
                        published: repository
                            .map(|r| ir::PublishedComponent {
                                repository: r.into(),
                                ..Default::default()
                            })
                            .into(),
                        ..Default::default()
                    }),
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut p = policy();
        let kiln = format!("{}egress-guard", kiln_oci::KILN_PREFIX);
        assert!(check_runs_job(&p, &pipeline("kiln/egress-guard@v1", Some(&kiln))).is_ok());
        let vendor = pipeline("ghcr.io/vendor/guard@v1", Some("ghcr.io/vendor/guard"));
        let local = pipeline("./.kiln/components/guard", None);
        let e = check_runs_job(&p, &vendor).unwrap_err();
        assert!(e.0.contains("only kiln/* guards may"), "{}", e.0);
        assert!(check_runs_job(&p, &local).is_err());
        p.gateway = vec!["ghcr.io/vendor/*".into(), "./.kiln/components/guard".into()];
        assert!(check_runs_job(&p, &vendor).is_ok());
        assert!(check_runs_job(&p, &local).is_ok());
    }

    #[test]
    fn recorded_signers_are_checked_against_todays_policy() {
        let p = policy();
        let s = p.signers("ghcr.io/vendor/tool").unwrap().unwrap();
        let gh = "https://token.actions.githubusercontent.com";
        assert!(still_allowed(
            &format!(
                "keyless:{gh}:https://github.com/vendor/x/.github/workflows/release.yml@refs/tags/v1"
            ),
            &s
        ));
        assert!(!still_allowed(
            &format!(
                "keyless:{gh}:https://github.com/other/x/.github/workflows/release.yml@refs/tags/v1"
            ),
            &s
        ));
        assert!(!still_allowed("unsigned", &s));
        assert!(still_allowed("unsigned", &[]));
        // A key replaced under the same name doesn't vouch for the old one.
        let old = Signer::Key {
            name: "acme".into(),
            public: vec![1],
        };
        let new = Signer::Key {
            name: "acme".into(),
            public: vec![2],
        };
        let was = recorded(&old, "key:acme");
        assert!(still_allowed(&was, std::slice::from_ref(&old)));
        assert!(!still_allowed(&was, &[new]));
        assert!(!still_allowed("key:acme", &[old]));
    }

    #[test]
    fn a_lock_entry_must_match_its_uses() {
        let p = Prefixes::default();
        let ok = entry("ghcr.io/vendor/tool", "1.4.2");
        assert_eq!(lock_mismatch("ghcr.io/vendor/tool@v1", &ok, &p), None);
        assert!(
            lock_mismatch("ghcr.io/vendor/other@v1", &ok, &p)
                .unwrap()
                .contains("locks repository")
        );
        assert!(
            lock_mismatch("ghcr.io/vendor/tool@v2", &ok, &p)
                .unwrap()
                .contains("outside")
        );
        // A version spelt otherwise would slip past a block of `@1.4.2`.
        for odd in ["v1.4.2", "1.4.2+build", "latest"] {
            assert!(
                lock_mismatch(
                    "ghcr.io/vendor/tool@v1",
                    &entry("ghcr.io/vendor/tool", odd),
                    &p
                )
                .unwrap()
                .contains("isn't a version"),
                "{odd}"
            );
        }
    }

    #[test]
    fn a_source_has_one_kind_of_signer() {
        let mut p = policy();
        p.sources[0].unsigned = true;
        assert!(p.load().unwrap_err().0.contains("give one of"));
    }
}
