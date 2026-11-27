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
        for g in self.own.iter().chain(&self.runs_job).chain(&self.blocked) {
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

/// Whether the signer recorded for a component is one `signers` allows.
fn still_allowed(signer: &str, signers: &[Signer]) -> bool {
    if signers.is_empty() {
        return signer == "unsigned";
    }
    signers.iter().any(|s| match s {
        Signer::Key { name, .. } => signer == format!("key:{name}"),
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
/// manifest digest for the assignment. A component the lock lacks is left
/// to the compiler to report.
pub async fn prepare(
    app: &App,
    org: OrgId,
    pipeline: &str,
    files: &kiln_pipeline::MapFiles,
) -> Result<(kiln_pipeline::Published, BTreeMap<String, Fetched>), ComponentError> {
    use kiln_pipeline::Files as _;
    let mut published = kiln_pipeline::Published::default();
    let mut fetched = BTreeMap::new();
    let refs = kiln_pipeline::published_refs(pipeline);
    if refs.is_empty() {
        return Ok((published, fetched));
    }
    let Ok(Some(bytes)) = files.read(kiln_pipeline::lock::FILE) else {
        return Ok((published, fetched));
    };
    let lock = Lock::parse(&String::from_utf8_lossy(&bytes)).map_err(|e| e.to_string())?;
    let policy = policy(app, org).await?;
    for r in &refs {
        let Some(e) = lock.components.get(r) else {
            continue;
        };
        let (files_tar, f) = ensure(app, org, &policy, r, e).await?;
        let tmp = std::env::temp_dir().join(format!(
            "kiln-component-{}-{}",
            std::process::id(),
            kiln_pipeline::Published::dir(&e.digest)
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        let unpacked = kiln_oci::Artifact {
            config: Vec::new(),
            files: files_tar,
        }
        .unpack(&tmp)
        .map_err(|e| ComponentError(format!("{r}: {}", kiln_api::Chain(&e))))
        .and_then(|()| {
            published
                .insert_dir(&e.digest, &tmp)
                .map_err(|e| ComponentError(format!("{r}: {e}")))
        });
        let _ = std::fs::remove_dir_all(&tmp);
        unpacked?;
        fetched.insert(e.digest.clone(), f);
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
            let files_digest = kiln_oci::artifact::digest(&a.files);
            let size = i64::try_from(a.files.len()).unwrap_or(i64::MAX);
            app.blobs
                .put(&key, a.files.clone())
                .await
                .map_err(|x| x.to_string())?;
            let row = app
                .store
                .put_component_artifact(org, &e.digest, &e.repository, &files_digest, size)
                .await
                .map_err(|x| chain(&x))?;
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
            let v = bundles
                .iter()
                .find_map(|b| trust.verify(b, &e.digest, &signers).ok())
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
                signer: v.signer,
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

/// Refuses a compiled pipeline whose third-party `runs: job` components the
/// policy doesn't allow to run inside the job.
pub fn check_runs_job(
    policy: &Policy,
    p: &kiln_pipeline::ir::Pipeline,
) -> Result<(), ComponentError> {
    for job in &p.jobs {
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
    }

    #[test]
    fn a_source_has_one_kind_of_signer() {
        let mut p = policy();
        p.sources[0].unsigned = true;
        assert!(p.load().unwrap_err().0.contains("give one of"));
    }
}
