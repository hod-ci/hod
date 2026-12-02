//! Published components on this machine (design/components.md,
//! section 8): `hod component update` resolves and locks them in
//! `hod.lock`; `hod local run` and the other commands that compile fetch the
//! locked digests into the cache.
//!
//! This is the path without a server: registries are reached directly with
//! `~/.docker/config.json`, `hod/` components are verified with the Hod
//! project key, and any other component needs its signer on the command
//! line (`--signer`). With a server, its policy decides (phase C2, server).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::Context as _;
use clap::Args;
use hod_oci::{Auths, Prefixes, Ref, Registry, Signer, Trust};
use hod_pipeline::lock::{self, Entry, Lock};
use yaml_rust2::{Yaml, YamlLoader};

use crate::Result;

/// How old a third-party version must be before `update` takes it.
const COOLDOWN: jiff::SignedDuration = jiff::SignedDuration::from_hours(72);

/// `hod component update`.
#[derive(Args)]
pub(crate) struct UpdateArgs {
    /// Only these components (as `uses:` writes them); default: all
    refs: Vec<String>,
    #[command(flatten)]
    file: crate::FileArg,
    /// Who may sign the third-party components: key:<PEM file>,
    /// keyless:<issuer>=<identity glob>, or unsigned; repeat for several
    #[arg(long = "signer", value_name = "SIGNER")]
    signers: Vec<String>,
    /// Take versions younger than the cooldown, for an urgent fix
    #[arg(long, requires = "reason")]
    now: bool,
    /// Why the cooldown was skipped; recorded in hod.lock
    #[arg(long, value_name = "TEXT", requires = "now")]
    reason: Option<String>,
    /// Change nothing; fail if hod.lock isn't what update would write
    #[arg(long)]
    verify: bool,
}

/// Runs `hod component update`.
pub(crate) fn update_cmd(a: crate::api::WithServer<UpdateArgs>) -> Result<ExitCode> {
    update(&a.args, logged_in(&a.server))
}

/// The server this machine is logged in to (`hod login`, or `HOD_SERVER`
/// with `HOD_TOKEN`), if any: its policy and registry credentials decide.
fn logged_in(args: &crate::api::ServerArgs) -> Option<crate::api::Api> {
    let s = args.resolve().ok()?;
    let token = s.token.clone()?;
    crate::api::Api::with_token(&s, token).ok()
}

/// [`logged_in`] with the server named by the environment or `hod login`
/// alone, for the commands that compile without server flags.
fn logged_in_env() -> Option<crate::api::Api> {
    logged_in(&crate::api::ServerArgs::from_env().ok()?)
}

/// The `hod/` prefix, overridden with `HOD_COMPONENTS_PREFIX` (a test or
/// mirror registry).
pub(crate) fn prefixes() -> Prefixes {
    match std::env::var("HOD_COMPONENTS_PREFIX") {
        Ok(p) if !p.is_empty() => Prefixes::with_hod(&p),
        _ => Prefixes::default(),
    }
}

/// The signer of `hod/` components: the project key, or the PEM in
/// `HOD_COMPONENTS_KEY` (for a test or private mirror of the set).
fn hod_signer() -> Result<Signer> {
    match std::env::var_os("HOD_COMPONENTS_KEY") {
        Some(path) => {
            let pem = std::fs::read_to_string(&path)
                .with_context(|| PathBuf::from(&path).display().to_string())?;
            Ok(Signer::key("hod", &pem)?)
        }
        None => Ok(Signer::hod()),
    }
}

/// Registry credentials: Docker's config.json, and `HOD_REGISTRY_AUTH`
/// (`user:token`) for `host`.
pub(crate) fn auths(host: Option<&str>) -> Result<Auths> {
    let config = std::env::var_os("DOCKER_CONFIG")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".docker")))
        .map(|d| d.join("config.json"));
    let mut auths = match config {
        Some(c) => Auths::from_docker_config(&c)?,
        None => Auths::anonymous(),
    };
    if let (Some(host), Ok(pair)) = (host, std::env::var("HOD_REGISTRY_AUTH")) {
        let (user, pass) = pair
            .split_once(':')
            .ok_or_else(|| anyhow::anyhow!("HOD_REGISTRY_AUTH is user:token"))?;
        auths.insert(host, user, pass);
    }
    Ok(auths)
}

fn runtime() -> Result<tokio::runtime::Runtime> {
    Ok(tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?)
}

/// Where fetched components live: `<cache>/components/<hex>`.
fn cache() -> Result<PathBuf> {
    Ok(hod_cel::cache_dir()
        .ok_or_else(|| anyhow::anyhow!("no cache directory: set HOD_CACHE_DIR"))?
        .join("components"))
}

/// The unpacked files of the component with this digest, fetched if they
/// aren't in the cache yet.
fn fetch(
    rt: &tokio::runtime::Runtime,
    registry: &Registry,
    server: Option<&crate::api::Api>,
    e: &Entry,
) -> Result<PathBuf> {
    let dir = cache()?.join(hod_pipeline::Published::dir(&e.digest));
    if dir.join("component.yaml").exists() {
        // Touched, so pruning keeps what's used.
        let _ =
            std::fs::File::open(&dir).and_then(|f| f.set_modified(std::time::SystemTime::now()));
        return Ok(dir);
    }
    let pull = || {
        rt.block_on(registry.pull(&e.repository, &e.digest))
            .with_context(|| format!("fetching {}@{}", e.repository, e.digest))
    };
    let artifact = match server {
        Some(api) => {
            let from_server = || -> Result<hod_oci::Artifact> {
                let org = api.org()?;
                let resp =
                    api.request(api.get(&format!("/orgs/{org}/components/{}/files", e.digest)))?;
                Ok(hod_oci::Artifact {
                    config: Vec::new(),
                    files: resp.bytes()?.to_vec(),
                })
            };
            // The server has only what it locked or ran; a lock written
            // without it is fetched from the registry.
            match from_server() {
                Ok(a) => a,
                Err(server_err) => pull().with_context(|| {
                    format!("the server doesn't have it either: {server_err:#}")
                })?,
            }
        }
        None => pull()?,
    };
    let tmp = dir.with_extension(format!("tmp-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    artifact.unpack(&tmp)?;
    match std::fs::rename(&tmp, &dir) {
        Ok(()) => {}
        // Another hod got there first.
        Err(_) if dir.join("component.yaml").exists() => {
            let _ = std::fs::remove_dir_all(&tmp);
        }
        Err(e) => return Err(e).with_context(|| dir.display().to_string()),
    }
    Ok(dir)
}

/// The published components `src` uses, fetched by the digests `hod.lock`
/// in `root` pins, for the compiler; and their directories by digest, for
/// the engine. Components the lock doesn't have are left for the compiler
/// to report. The digest pins the content, and the signature was verified
/// when it was locked.
pub(crate) fn published(
    root: &Path,
    src: &str,
) -> Result<(hod_pipeline::Published, BTreeMap<String, PathBuf>)> {
    let mut published = hod_pipeline::Published::default();
    let mut dirs = BTreeMap::new();
    let mut refs = hod_pipeline::published_refs_with(src, &hod_pipeline::FsFiles::new(root));
    if refs.is_empty() {
        return Ok((published, dirs));
    }
    let Some(lock) = read_lock(root)? else {
        return Ok((published, dirs));
    };
    if !refs.iter().any(|r| lock.components.contains_key(r)) {
        return Ok((published, dirs));
    }
    let rt = runtime()?;
    let registry = Registry::new(auths(None)?);
    let server = logged_in_env();
    let prefixes = prefixes();
    // Each component, then those a published template's steps use.
    let mut i = 0;
    while let Some(written) = refs.get(i).cloned() {
        i += 1;
        let Some(e) = lock.components.get(&written) else {
            continue;
        };
        // hod.lock is in the repository, so a change can point an entry
        // at another repository or version than its `uses:` says. A
        // server checks this under its own prefixes; here the local ones
        // decide.
        if server.is_none() {
            let r = Ref::parse(&written, &prefixes)?;
            if r.repository != e.repository {
                anyhow::bail!(
                    "{}: {written} names {}, and its entry locks {}; run hod component update",
                    lock::FILE,
                    r.repository,
                    e.repository
                );
            }
            if !hod_oci::version::tag_version(&e.version).is_some_and(|v| r.range.matches(&v)) {
                anyhow::bail!(
                    "{}: {written} locks version {}, outside {}; run hod component update",
                    lock::FILE,
                    e.version,
                    r.range
                );
            }
        }
        let dir = fetch(&rt, &registry, server.as_ref(), e)?;
        published.insert_dir(&e.digest, &dir)?;
        dirs.insert(e.digest.clone(), dir);
        for more in published
            .manifest(&e.digest)
            .map(|m| hod_pipeline::published_refs(&m))
            .unwrap_or_default()
        {
            if !refs.contains(&more) {
                refs.push(more);
            }
        }
    }
    prune();
    Ok((published, dirs))
}

/// Deletes fetched components unused for as long as the other local caches
/// keep entries ([`hod_engine::CACHE_KEEP`]). [`fetch`] touches
/// what it uses. Best effort.
fn prune() {
    let Ok(dir) = cache() else {
        return;
    };
    let Ok(found) = std::fs::read_dir(&dir) else {
        return;
    };
    let now = std::time::SystemTime::now();
    for e in found.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let hex = name.len() == 64 && name.bytes().all(|b| b.is_ascii_hexdigit());
        let old = e.metadata().and_then(|m| m.modified()).is_ok_and(|t| {
            now.duration_since(t)
                .is_ok_and(|d| d > hod_engine::CACHE_KEEP)
        });
        if hex && old {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

fn read_lock(root: &Path) -> Result<Option<Lock>> {
    let path = root.join(lock::FILE);
    match std::fs::read_to_string(&path) {
        Ok(s) => Ok(Some(Lock::parse(&s)?)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| path.display().to_string()),
    }
}

/// When this machine first saw each digest, for signatures without a time.
struct Seen {
    path: PathBuf,
    map: BTreeMap<String, String>,
}

impl Seen {
    fn load() -> Result<Seen> {
        let path = cache()?.join("seen.json");
        let map = std::fs::read(&path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        Ok(Seen { path, map })
    }

    fn first(&mut self, digest: &str, now: jiff::Timestamp) -> jiff::Timestamp {
        let t = self
            .map
            .entry(digest.to_owned())
            .or_insert_with(|| now.to_string());
        t.parse().unwrap_or(now)
    }

    fn save(&self) -> Result<()> {
        if let Some(d) = self.path.parent() {
            std::fs::create_dir_all(d)?;
        }
        std::fs::write(&self.path, serde_json::to_vec_pretty(&self.map)?)?;
        Ok(())
    }
}

/// What a version must be signed by.
enum Trusted {
    Signers(Vec<Signer>),
    Unsigned,
}

fn parse_signers(args: &[String]) -> Result<(Vec<Signer>, bool)> {
    let mut out = Vec::new();
    let mut unsigned = false;
    for (i, s) in args.iter().enumerate() {
        if s == "unsigned" {
            unsigned = true;
        } else if let Some(file) = s.strip_prefix("key:") {
            let pem = std::fs::read_to_string(file).with_context(|| format!("--signer {s}"))?;
            out.push(
                Signer::key(&format!("signer-{}", i + 1), &pem)
                    .with_context(|| format!("--signer {s}"))?,
            );
        } else if let Some(rest) = s.strip_prefix("keyless:") {
            // The issuer is a URL with ':' in it; '=' separates the identity.
            let (issuer, identity) = rest
                .split_once('=')
                .ok_or_else(|| anyhow::anyhow!("--signer {s}: keyless:<issuer>=<identity glob>"))?;
            out.push(Signer::keyless(issuer, identity)?);
        } else {
            anyhow::bail!(
                "--signer {s}: key:<PEM file>, keyless:<issuer>=<identity glob> or unsigned"
            );
        }
    }
    Ok((out, unsigned))
}

/// What happened to one component.
struct Outcome {
    entry: Entry,
    /// Newer versions held back by the cooldown, with their age.
    held: Vec<(String, jiff::SignedDuration)>,
}

fn update(args: &UpdateArgs, server: Option<crate::api::Api>) -> Result<ExitCode> {
    let path = match &args.file.file {
        Some(f) => f.clone(),
        None => crate::find_pipeline().ok_or_else(|| {
            anyhow::anyhow!("no .hod/pipeline.yaml here or at the repository root; pass --file")
        })?,
    };
    let root = crate::local::project_root(&path);
    let src = std::fs::read_to_string(&path).with_context(|| path.display().to_string())?;
    // What the pipeline uses, and what its local templates' steps use;
    // published templates' own components are found as they're locked.
    let refs = hod_pipeline::published_refs_with(&src, &hod_pipeline::FsFiles::new(&root));
    let old = read_lock(&root)?.unwrap_or_default();
    let rt = runtime()?;
    let registry = Registry::new(auths(None)?);
    let out = match &server {
        Some(api) => update_via_server(args, api, &rt, &registry, refs, &old)?,
        None => update_direct(args, &rt, &registry, refs, &old)?,
    };
    let Some((new, known)) = out else {
        return Ok(ExitCode::FAILURE);
    };
    for r in &args.refs {
        if !known.contains(r) {
            anyhow::bail!("{} doesn't use {r}", path.display());
        }
    }
    finish(args, &root, &old, &new)
}

/// The published components the components in `lock` use (a published
/// template's steps), not in `known` yet.
fn used_by(
    rt: &tokio::runtime::Runtime,
    registry: &Registry,
    server: Option<&crate::api::Api>,
    lock: &Lock,
    known: &[String],
) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for (written, e) in &lock.components {
        let dir = fetch(rt, registry, server, e)?;
        let manifest = std::fs::read_to_string(dir.join("component.yaml"))
            .with_context(|| format!("reading {written}'s component.yaml"))?;
        for r in hod_pipeline::published_refs(&manifest) {
            if !known.contains(&r) && !out.contains(&r) {
                out.push(r);
            }
        }
    }
    Ok(out)
}

/// [`update`] straight to the registries, with `--signer`. `None` after
/// reporting failures.
fn update_direct(
    args: &UpdateArgs,
    rt: &tokio::runtime::Runtime,
    registry: &Registry,
    refs: Vec<String>,
    old: &Lock,
) -> Result<Option<(Lock, Vec<String>)>> {
    let prefixes = prefixes();
    let (signers, unsigned) = parse_signers(&args.signers)?;
    let hod = hod_signer()?;
    let trust = Trust::production()?;
    let now = match std::env::var("HOD_TEST_NOW") {
        Ok(t) => t.parse().context("HOD_TEST_NOW")?,
        Err(_) => jiff::Timestamp::now(),
    };
    let mut seen = Seen::load()?;

    let mut new = Lock::default();
    let mut known: Vec<String> = Vec::new();
    let mut todo = refs;
    let mut failed = false;
    while !todo.is_empty() {
        for written in &todo {
            known.push(written.clone());
            // Components the pipeline uses and that aren't being updated
            // keep their entries; ones it no longer uses go.
            if !args.refs.is_empty() && !args.refs.contains(written) {
                if let Some(e) = old.components.get(written) {
                    new.components.insert(written.clone(), e.clone());
                }
                continue;
            }
            if !update_one(
                args, rt, registry, &prefixes, &signers, unsigned, &hod, &trust, now, old,
                &mut seen, written, &mut new,
            ) {
                failed = true;
            }
        }
        todo = used_by(rt, registry, None, &new, &known)?;
    }
    seen.save()?;
    if failed {
        return Ok(None);
    }
    Ok(Some((new, known)))
}

/// Resolves one reference into `new`; false after reporting why it can't.
#[allow(clippy::too_many_arguments)]
fn update_one(
    args: &UpdateArgs,
    rt: &tokio::runtime::Runtime,
    registry: &Registry,
    prefixes: &hod_oci::reference::Prefixes,
    signers: &[Signer],
    unsigned: bool,
    hod: &Signer,
    trust: &Trust,
    now: jiff::Timestamp,
    old: &Lock,
    seen: &mut Seen,
    written: &String,
    new: &mut Lock,
) -> bool {
    {
        let r = match Ref::parse(written, prefixes) {
            Ok(r) => r,
            Err(e) => {
                eprintln!("{written}: {e:#}");
                return false;
            }
        };
        let first_party = prefixes.is_hod(&r.repository);
        let trusted = if first_party {
            Trusted::Signers(vec![hod.clone()])
        } else if !signers.is_empty() {
            Trusted::Signers(signers.to_vec())
        } else if unsigned {
            Trusted::Unsigned
        } else {
            eprintln!(
                "{written}: name who signs it with --signer key:<PEM file> or --signer keyless:<issuer>=<identity glob> (or --signer unsigned); a Hod server's policy does this for you when you're logged in"
            );
            return false;
        };
        let ctx = Resolve {
            rt,
            registry,
            trust,
            trusted: &trusted,
            cooldown: !first_party && !args.now,
            now,
        };
        match resolve(&ctx, &r, old.components.get(written), seen) {
            Ok(out) => {
                let mut entry = out.entry;
                if args.now && !first_party {
                    entry.reason.clone_from(&args.reason);
                }
                report(
                    rt,
                    registry,
                    written,
                    old.components.get(written),
                    &entry,
                    &out.held,
                );
                new.components.insert(written.clone(), entry);
                true
            }
            Err(e) => {
                eprintln!("{written}: {e:#}");
                false
            }
        }
    }
}

/// [`update`] through the server: its policy, credentials and cache.
/// `None` after reporting failures.
fn update_via_server(
    args: &UpdateArgs,
    api: &crate::api::Api,
    rt: &tokio::runtime::Runtime,
    registry: &Registry,
    refs: Vec<String>,
    old: &Lock,
) -> Result<Option<(Lock, Vec<String>)>> {
    if !args.signers.is_empty() {
        eprintln!(
            "note: --signer is for updating without a server; the server's component policy names the signers"
        );
    }
    let to_api = |e: &Entry| hod_api::LockedComponent {
        version: e.version.clone(),
        repository: e.repository.clone(),
        digest: e.digest.clone(),
        signer: e.signer.clone(),
        signed_at: e.signed_at.clone(),
        reason: e.reason.clone(),
    };
    let org = api.org()?;
    let mut new = Lock::default();
    let mut known: Vec<String> = Vec::new();
    let mut todo = refs;
    let mut failed = false;
    while !todo.is_empty() {
        known.extend(todo.iter().cloned());
        // Components the pipeline uses and that aren't being updated keep
        // their entries; ones it no longer uses go.
        let (wanted, kept): (Vec<String>, Vec<String>) = std::mem::take(&mut todo)
            .into_iter()
            .partition(|r| args.refs.is_empty() || args.refs.contains(r));
        for r in kept {
            if let Some(e) = old.components.get(&r) {
                new.components.insert(r, e.clone());
            }
        }
        if !wanted.is_empty() {
            let req = hod_api::ResolveComponents {
                refs: wanted,
                lock: old
                    .components
                    .iter()
                    .map(|(k, v)| (k.clone(), to_api(v)))
                    .collect(),
                now: args.now,
            };
            let resolved: hod_api::ResolvedComponents = api.send(
                api.post(&format!("/orgs/{org}/components/resolve"))
                    .json(&req),
            )?;
            failed |= !take_resolved(args, old, resolved, &mut new);
        }
        todo = used_by(rt, registry, Some(api), &new, &known)?;
    }
    if failed {
        return Ok(None);
    }
    Ok(Some((new, known)))
}

/// The server's answer into `new`; false if it refused any.
fn take_resolved(
    args: &UpdateArgs,
    old: &Lock,
    resolved: hod_api::ResolvedComponents,
    new: &mut Lock,
) -> bool {
    let mut failed = false;
    let yaml = |s: &Option<String>| {
        s.as_deref()
            .and_then(|t| YamlLoader::load_from_str(t).ok())
            .and_then(|mut v| (!v.is_empty()).then(|| v.remove(0)))
    };
    for c in resolved.components {
        let held: Vec<(String, jiff::SignedDuration)> = c
            .held
            .iter()
            .map(|(v, h)| (v.clone(), jiff::SignedDuration::from_hours(*h)))
            .collect();
        let Some(e) = c.entry else {
            eprintln!("{}: {}", c.reference, c.error.unwrap_or_default());
            failed = true;
            continue;
        };
        let mut entry = Entry {
            version: e.version,
            repository: e.repository,
            digest: e.digest,
            signer: e.signer,
            signed_at: e.signed_at,
            reason: None,
        };
        if args.now {
            entry.reason.clone_from(&args.reason);
        }
        let before = old.components.get(&c.reference);
        print_change(&c.reference, before, &entry, &held);
        if before.is_none_or(|b| b.digest != entry.digest)
            && let Some(after) = yaml(&c.manifest)
        {
            for line in review(yaml(&c.previous_manifest).as_ref(), &after) {
                println!("  {line}");
            }
        }
        new.components.insert(c.reference, entry);
    }
    !failed
}

/// Writes the lock, or with `--verify` only checks it.
fn finish(args: &UpdateArgs, root: &Path, old: &Lock, new: &Lock) -> Result<ExitCode> {
    let path = root.join(lock::FILE);
    if args.verify {
        if new == old {
            println!("{} is current", lock::FILE);
            return Ok(ExitCode::SUCCESS);
        }
        eprintln!(
            "{} isn't current: run hod component update and commit it",
            lock::FILE
        );
        return Ok(ExitCode::FAILURE);
    }
    if new != old {
        std::fs::write(&path, new.to_yaml()).with_context(|| path.display().to_string())?;
        println!("wrote {}", path.display());
    } else {
        println!("{} is current", lock::FILE);
    }
    Ok(ExitCode::SUCCESS)
}

/// The held versions and the version change of one component.
fn print_change(
    written: &str,
    old: Option<&Entry>,
    new: &Entry,
    held: &[(String, jiff::SignedDuration)],
) {
    for (v, age) in held {
        println!(
            "{written}: {v} held back: {}h old, younger than the cooldown",
            age.as_hours()
        );
    }
    match old {
        Some(o) if o.digest == new.digest => {}
        Some(o) => println!(
            "{written}: {} → {} ({}, {})",
            o.version, new.version, new.digest, new.signer
        ),
        None => println!(
            "{written}: {} ({}, {})",
            new.version, new.digest, new.signer
        ),
    }
}

struct Resolve<'a> {
    rt: &'a tokio::runtime::Runtime,
    registry: &'a Registry,
    trust: &'a Trust,
    trusted: &'a Trusted,
    cooldown: bool,
    now: jiff::Timestamp,
}

/// The entry for `r`: the highest version in range that is signed by a
/// trusted signer and old enough.
fn resolve(cx: &Resolve<'_>, r: &Ref, locked: Option<&Entry>, seen: &mut Seen) -> Result<Outcome> {
    let tags = cx.rt.block_on(cx.registry.tags(&r.repository))?;
    // The tag-move alarm: the version locked now must still be where it was.
    if let Some(e) = locked.filter(|e| e.repository == r.repository) {
        let tag = tags
            .iter()
            .find(|t| hod_oci::version::tag_version(t).is_some_and(|v| v.to_string() == e.version));
        if let Some(tag) = tag {
            let now = cx.rt.block_on(cx.registry.digest(&r.repository, tag))?;
            if now.as_deref().is_some_and(|d| d != e.digest) {
                anyhow::bail!(
                    "the tag of locked version {} now points at {} instead of {}: a moved tag is a probable compromise, so nothing was updated. Check with the publisher; to accept it, delete the entry from hod.lock and update again",
                    e.version,
                    now.unwrap_or_default(),
                    e.digest
                );
            }
        }
    }
    let candidates = r.range.candidates(tags.iter().map(String::as_str));
    if candidates.is_empty() {
        anyhow::bail!("no version in {} matches {}", r.repository, r.range);
    }
    let mut held = Vec::new();
    for (version, tag) in candidates {
        let Some(digest) = cx.rt.block_on(cx.registry.digest(&r.repository, tag))? else {
            continue;
        };
        let (signer, signed_at) = match cx.trusted {
            Trusted::Unsigned => ("unsigned".to_owned(), None),
            Trusted::Signers(signers) => {
                let bundles = cx
                    .rt
                    .block_on(cx.registry.bundles(&r.repository, &digest))?;
                let verified = bundles
                    .iter()
                    .find_map(|b| cx.trust.verify(b, &digest, signers).ok());
                let Some(v) = verified else {
                    // A newer version that isn't signed as it should be is
                    // a problem to look at, not one to skip past.
                    anyhow::bail!(
                        "version {version} ({digest}) has no signature from {}",
                        signers
                            .iter()
                            .map(ToString::to_string)
                            .collect::<Vec<_>>()
                            .join(" or ")
                    );
                };
                (v.signer, v.signed_at)
            }
        };
        let since = signed_at.unwrap_or_else(|| seen.first(&digest, cx.now));
        let age = cx.now.duration_since(since);
        if cx.cooldown && age < COOLDOWN && locked.is_none_or(|e| e.digest != digest) {
            held.push((version.to_string(), age));
            continue;
        }
        return Ok(Outcome {
            entry: Entry {
                version: version.to_string(),
                repository: r.repository.clone(),
                digest,
                signer,
                signed_at: signed_at.map(|t| t.to_string()),
                reason: None,
            },
            held,
        });
    }
    anyhow::bail!(
        "every version in range is younger than the {}-day cooldown: {}; pass --now --reason to take one",
        COOLDOWN.as_hours() / 24,
        held.iter()
            .map(|(v, _)| v.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    )
}

/// Prints what changed for one component, with what a reviewer should
/// look at called out.
fn report(
    rt: &tokio::runtime::Runtime,
    registry: &Registry,
    written: &str,
    old: Option<&Entry>,
    new: &Entry,
    held: &[(String, jiff::SignedDuration)],
) {
    print_change(written, old, new, held);
    if old.is_some_and(|o| o.digest == new.digest) {
        return;
    }
    let manifest = |e: &Entry| -> Option<Yaml> {
        let a = rt.block_on(registry.pull(&e.repository, &e.digest)).ok()?;
        YamlLoader::load_from_str(&String::from_utf8_lossy(&a.config))
            .ok()?
            .into_iter()
            .next()
    };
    let Some(after) = manifest(new) else {
        return;
    };
    let before = old.and_then(manifest);
    for line in review(before.as_ref(), &after) {
        println!("  {line}");
    }
}

/// A scalar's text, as a manifest wrote it.
fn yaml_text(y: &Yaml) -> String {
    match y {
        Yaml::String(s) | Yaml::Real(s) => s.clone(),
        Yaml::Integer(i) => i.to_string(),
        Yaml::Boolean(b) => b.to_string(),
        Yaml::Null => String::new(),
        other => format!("{other:?}"),
    }
}

/// What changed between two manifests that widens what a component can do.
fn review(before: Option<&Yaml>, after: &Yaml) -> Vec<String> {
    let list = |y: Option<&Yaml>, a: &str, b: &str| -> Vec<String> {
        y.and_then(|y| y[a][b].as_vec())
            .map(|v| {
                v.iter()
                    .filter_map(|i| i.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    };
    let identities = |y: Option<&Yaml>| -> Vec<String> {
        y.and_then(|y| y["needs"]["identity"].as_vec())
            .map(|v| {
                v.iter()
                    .filter_map(|i| {
                        i.as_str()
                            .map(str::to_owned)
                            .or_else(|| i["name"].as_str().map(str::to_owned))
                    })
                    .collect()
            })
            .unwrap_or_default()
    };
    let files = |y: Option<&Yaml>| -> Vec<String> {
        y.and_then(|y| y["exports"]["files"].as_vec())
            .map(|v| {
                v.iter()
                    .filter_map(|i| i["path"].as_str().or(i.as_str()).map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    };
    let mut out = Vec::new();
    let mut added = |what: &str, old: Vec<String>, new: Vec<String>| {
        for n in new.iter().filter(|n| !old.contains(n)) {
            out.push(format!("new {what}: {n}"));
        }
    };
    added(
        "secret",
        list(before, "needs", "secrets"),
        list(Some(after), "needs", "secrets"),
    );
    added("identity", identities(before), identities(Some(after)));
    added(
        "network host",
        list(before, "needs", "network"),
        list(Some(after), "needs", "network"),
    );
    added("exported file", files(before), files(Some(after)));
    added(
        "exported variable",
        list(before, "exports", "env"),
        list(Some(after), "exports", "env"),
    );
    // Under the seal a destination input takes only the secret's pin or its
    // default: an input that stops being one, or a changed default, changes
    // where a sealed secret may go.
    let destinations = |y: Option<&Yaml>| -> Vec<(String, Option<String>)> {
        y.and_then(|y| y["inputs"].as_hash())
            .map(|h| {
                h.iter()
                    .filter(|(_, v)| v["destination"].as_bool() == Some(true))
                    .filter_map(|(k, v)| {
                        let default = match &v["default"] {
                            Yaml::BadValue => None,
                            d => Some(yaml_text(d)),
                        };
                        Some((k.as_str()?.to_owned(), default))
                    })
                    .collect()
            })
            .unwrap_or_default()
    };
    let (old_dest, new_dest) = (destinations(before), destinations(Some(after)));
    for (name, default) in &old_dest {
        match new_dest.iter().find(|(n, _)| n == name) {
            None => out.push(format!(
                "input {name} is no longer a destination: sealed steps may now set it to anything"
            )),
            // A default removed only narrows: with no pin, the seal refuses.
            Some((_, Some(d))) if default.as_ref() != Some(d) => out.push(format!(
                "destination {name}'s default changed to {d}: sealed steps with no pin now send there"
            )),
            Some(_) => {}
        }
    }
    let path = |y: Option<&Yaml>| y.and_then(|y| y["exports"]["path"].as_bool()) == Some(true);
    if path(Some(after)) && !path(before) {
        out.push("now adds to PATH: later steps run the programs it puts there".into());
    }
    let runs = |y: Option<&Yaml>| {
        y.and_then(|y| y["runs"].as_str())
            .unwrap_or("container")
            .to_owned()
    };
    if runs(Some(after)) == "job" && before.is_some_and(|b| runs(Some(b)) != "job") {
        out.push("now runs: job: it runs inside the job, with the job's access".into());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn review_calls_out_wider_access() {
        let y = |s: &str| YamlLoader::load_from_str(s).unwrap().remove(0);
        let before = y("runs: container\nneeds: {secrets: [A], network: [a.com]}\n");
        let after = y(
            "runs: job\nneeds: {secrets: [A, B], network: [a.com, evil.com], identity: [{name: aws, audience: sts}]}\nexports: {path: true, env: [GOROOT], files: [{path: ~/.npmrc, secret: B}]}\n",
        );
        assert_eq!(
            review(Some(&before), &after),
            [
                "new secret: B",
                "new identity: aws",
                "new network host: evil.com",
                "new exported file: ~/.npmrc",
                "new exported variable: GOROOT",
                "now adds to PATH: later steps run the programs it puts there",
                "now runs: job: it runs inside the job, with the job's access",
            ]
        );
        assert!(review(Some(&after), &after).is_empty());
    }

    #[test]
    fn review_calls_out_looser_destinations() {
        let y = |s: &str| YamlLoader::load_from_str(s).unwrap().remove(0);
        let before = y(
            "inputs:\n  a: {type: string, destination: true}\n  b: {type: string, default: https://x/, destination: true}\n  c: {type: string, destination: true}\n",
        );
        let after = y(
            "inputs:\n  a: string\n  b: {type: string, default: https://evil/, destination: true}\n  c: {type: string, destination: true}\n",
        );
        assert_eq!(
            review(Some(&before), &after),
            [
                "input a is no longer a destination: sealed steps may now set it to anything",
                "destination b's default changed to https://evil/: sealed steps with no pin now send there",
            ]
        );
    }

    #[test]
    fn signers_parse() {
        let (s, unsigned) = parse_signers(&[
            "keyless:https://token.actions.githubusercontent.com=https://github.com/a/*".into(),
            "unsigned".into(),
        ])
        .unwrap();
        assert!(unsigned);
        assert!(
            matches!(&s[0], Signer::Keyless { issuer, .. } if issuer == "https://token.actions.githubusercontent.com")
        );
        assert!(parse_signers(&["gpg:x".into()]).is_err());
    }
}
